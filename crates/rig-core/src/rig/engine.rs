//! Owns the live rig's input/output streams.
//!
//! Streams live on a dedicated owner thread (`cpal` streams are not `Send` on every platform);
//! the audio callbacks talk to the rest of the app only through atomics and lock-free channels.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(not(target_os = "windows"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(not(target_os = "windows"))]
use cpal::{SampleFormat, Stream, StreamConfig};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use serde::{Deserialize, Serialize};

#[cfg(target_os = "windows")]
use super::asio::{AsioStream, try_open_asio_rig_stream};
#[cfg(not(target_os = "windows"))]
use super::chain::MAX_BLOCK;
use super::chain::{LoadedModel, RigChain, RigParams};
use super::convolver::Convolver;
use super::pedals::{PedalChain, PedalSpec};
use super::plugin_host::{
    ExternalPluginGuiHandle, ExternalPluginMeta, ExternalPluginSpec, HostedPlugin,
};
use super::resampler::BRIDGE_LATENCY_SAMPLES;
use super::ring::{DriftPolicy, SampleRing};
#[cfg(target_os = "windows")]
use super::wasapi::{WasapiStreams, open_wasapi_rig_streams};
use crate::devices::next_safer_buffer_frames;
#[cfg(not(target_os = "windows"))]
use crate::devices::{
    buffer_fallback_candidates, is_guitar_interface_or_modeler, resolve_stream_spec, select_device,
};
#[cfg(not(target_os = "windows"))]
use crate::hal::{device_nominal_sample_rate, native_driver_name, query_hal_latency};
use crate::metronome::{MetronomeConfig, MetronomeStatus};
use crate::pitch::{NativePitchEvent, detect_guitar_pitch};

/// Number of `cpal` stream errors (e.g. ALSA XRUNs) on a single running stream before
/// triggering automatic recovery at the next safer buffer size.
#[cfg(not(target_os = "windows"))]
const INSTABILITY_ERROR_THRESHOLD: u64 = 6;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveRigStartConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub buffer_frames: u32,
    /// Zero-based interface channel the guitar is plugged into.
    pub input_channel: u32,
    /// Zero-based stereo output pair (`0` = Out 1–2, `1` = Out 3–4, etc.).
    #[serde(default)]
    pub output_pair: u32,
    /// Optional driver override: `"auto"` (default), `"wasapi"`, or `"asio:<DriverName>"`.
    #[serde(default)]
    pub driver: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveRigDriverOption {
    pub id: String,
    pub label: String,
}

/// Lists the live-rig audio drivers available on this machine (ASIO drivers + WASAPI on Windows).
pub fn list_live_rig_drivers() -> Vec<LiveRigDriverOption> {
    #[cfg(target_os = "windows")]
    {
        let mut opts = Vec::new();
        for drv in super::asio::list_asio_drivers() {
            opts.push(LiveRigDriverOption {
                id: format!("asio:{}", drv.name),
                label: format!("{} (ASIO)", drv.name),
            });
        }
        opts.push(LiveRigDriverOption {
            id: "wasapi".into(),
            label: "WASAPI (Windows Audio)".into(),
        });
        opts
    }
    #[cfg(not(target_os = "windows"))]
    {
        vec![LiveRigDriverOption {
            id: "native".into(),
            label: native_driver_name().into(),
        }]
    }
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "IPC status DTO mirrors independent frontend live-rig state flags"
)]
pub struct LiveRigStatus {
    pub running: bool,
    /// Active driver identifier matching `LiveRigDriverOption.id` (e.g. `"asio:Universal Audio Volt"`, `"wasapi"`).
    pub driver_id: String,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    /// False when the input looks like a built-in or generic mic (feedback risk into speakers).
    pub input_is_interface: bool,
    pub sample_rate: u32,
    pub buffer_frames: u32,
    /// Everything between string and speaker, in ms: interface round trip + cushion + resampling.
    pub latency_ms: f64,
    /// The interface's own round trip (buffers, converters, driver), in ms.
    pub hardware_latency_ms: f64,
    /// Audio held between input and output to ride out callback timing, in ms.
    pub cushion_ms: f64,
    /// Added by resampling the amp model to its capture rate, in ms.
    pub resample_ms: f64,
    /// Peak input level since the last status read, 0–1 of full scale.
    pub input_peak: f32,
    /// Zero-based interface channel the guitar is being read from.
    pub input_channel: u32,
    pub input_channels: u16,
    /// Human-readable input channel names reported by the driver (ASIO), if available.
    pub input_channel_names: Vec<String>,
    /// Zero-based stereo output pair (`0` = Out 1–2, `1` = Out 3–4, etc.).
    pub output_pair: u32,
    pub output_channels: u16,
    /// Human-readable output channel names reported by the driver (ASIO), if available.
    pub output_channel_names: Vec<String>,
    pub output_open: bool,
    /// True while the front-of-chain input noise gate is actively clamping noise.
    pub input_gate_clamping: bool,
    pub model_loaded: bool,
    /// The model's capture rate, when it differs from the device rate and is being resampled.
    pub model_sample_rate: Option<f64>,
    pub underruns: u64,
    /// Smoothed real-time DSP callback load (% of buffer period budget; >=100% risks underruns).
    pub dsp_cpu_percent: f32,
    /// Peak real-time DSP callback load (%) since the last status read.
    pub dsp_cpu_peak_percent: f32,
    /// Pedal types the native rig doesn't implement; they're skipped.
    pub unsupported_pedals: Vec<String>,
    /// Populated when a fatal audio stream error stops the live rig unexpectedly.
    pub stream_error: Option<String>,
    /// Live metronome beat/bar telemetry for UI LEDs.
    pub metronome: MetronomeStatus,
    /// Latest detected raw-DI guitar pitch when tuner tracking is active.
    pub pitch: Option<NativePitchEvent>,
}

pub(super) enum RigCommand {
    Params(RigParams),
    Model(Option<Box<LoadedModel>>),
    Ir(Option<Box<Convolver>>),
    Pedals(Box<PedalChain>),
    InstallPlugin(Box<HostedPlugin>),
    RemovePlugin(u64),
    PluginParam {
        slot_id: u64,
        param_index: usize,
        value: f32,
    },
    PluginPreset {
        slot_id: u64,
        preset_number: i32,
    },
    OutputOpen(bool),
    Metronome(MetronomeConfig),
}

/// Replaced models/IRs/plugins, sent off the audio thread to be freed.
pub(super) enum Garbage {
    #[allow(dead_code)]
    Model(Box<LoadedModel>),
    #[allow(dead_code)]
    Ir(Box<Convolver>),
    #[allow(dead_code)]
    Pedals(Box<PedalChain>),
    #[allow(dead_code)]
    Plugin(Box<HostedPlugin>),
}

enum OwnerCommand {
    Start {
        cfg: LiveRigStartConfig,
        reply: Sender<Result<(LiveRigStatus, Sender<RigCommand>), String>>,
    },
    Stop {
        reply: Sender<()>,
    },
}

pub(super) struct Meters {
    pub(super) input_peak_bits: AtomicU32,
    pub(super) input_channel: AtomicU32,
    pub(super) output_pair: AtomicU32,
    /// Actual running callback block size in frames (may exceed requested on WASAPI/ALSA).
    pub(super) buffer_frames: AtomicU32,
    /// Last input callback frame count, used to adapt drift policy if the driver ignores requests.
    pub(super) observed_in_frames: AtomicU32,
    /// Current input→output cushion in frames (grows after underruns).
    pub(super) cushion_frames: AtomicU32,
    pub(super) underruns: AtomicU64,
    /// Cumulative `cpal` stream errors (including ALSA XRUNs) on the active stream pair.
    #[cfg(not(target_os = "windows"))]
    pub(super) stream_errors: AtomicU64,
    /// Tripped when a stream terminates fatally or hits an XRUN instability storm.
    pub(super) stream_failed: AtomicBool,
    pub(super) last_stream_error: Mutex<Option<String>>,
    pub(super) dsp_cpu_bits: AtomicU32,
    pub(super) dsp_cpu_peak_bits: AtomicU32,
    pub(super) model_loaded: AtomicBool,
    pub(super) output_open: AtomicBool,
    pub(super) input_gate_clamping: AtomicBool,
    pub(super) metronome_playing: AtomicBool,
    pub(super) metronome_beat_in_bar: AtomicU8,
    pub(super) metronome_beats_per_bar: AtomicU8,
    pub(super) metronome_bar_index: AtomicU32,
    pub(super) metronome_beat_phase_bits: AtomicU32,
    pub(super) metronome_bpm_bits: AtomicU64,
    pub(super) tuner_active: AtomicBool,
    pub(super) tuner_sample_rate: AtomicU32,
    pub(super) pitch_ring: Arc<SampleRing>,
    pub(super) pitch_valid: AtomicBool,
    pub(super) pitch_midi: AtomicI32,
    pub(super) pitch_freq_bits: AtomicU64,
    pub(super) pitch_cents_bits: AtomicU64,
    pub(super) pitch_clarity_bits: AtomicU64,
}

impl Default for Meters {
    fn default() -> Self {
        Self {
            input_peak_bits: AtomicU32::new(0),
            input_channel: AtomicU32::new(0),
            output_pair: AtomicU32::new(0),
            buffer_frames: AtomicU32::new(0),
            observed_in_frames: AtomicU32::new(0),
            cushion_frames: AtomicU32::new(0),
            underruns: AtomicU64::new(0),
            #[cfg(not(target_os = "windows"))]
            stream_errors: AtomicU64::new(0),
            stream_failed: AtomicBool::new(false),
            last_stream_error: Mutex::new(None),
            dsp_cpu_bits: AtomicU32::new(0),
            dsp_cpu_peak_bits: AtomicU32::new(0),
            model_loaded: AtomicBool::new(false),
            output_open: AtomicBool::new(false),
            input_gate_clamping: AtomicBool::new(false),
            metronome_playing: AtomicBool::new(false),
            metronome_beat_in_bar: AtomicU8::new(0),
            metronome_beats_per_bar: AtomicU8::new(4),
            metronome_bar_index: AtomicU32::new(0),
            metronome_beat_phase_bits: AtomicU32::new(0),
            metronome_bpm_bits: AtomicU64::new(0),
            tuner_active: AtomicBool::new(false),
            tuner_sample_rate: AtomicU32::new(0),
            pitch_ring: SampleRing::new(16_384),
            pitch_valid: AtomicBool::new(false),
            pitch_midi: AtomicI32::new(0),
            pitch_freq_bits: AtomicU64::new(0),
            pitch_cents_bits: AtomicU64::new(0),
            pitch_clarity_bits: AtomicU64::new(0),
        }
    }
}

impl Meters {
    pub(super) fn push_pitch_samples(&self, samples: &[f32]) {
        if self.tuner_active.load(Ordering::Relaxed) {
            for &s in samples {
                let _ = self.pitch_ring.push(s);
            }
        }
    }

    pub(super) fn publish_pitch(&self, event: Option<NativePitchEvent>) {
        match event {
            Some(ev) => {
                self.pitch_midi.store(ev.midi_note, Ordering::Relaxed);
                self.pitch_freq_bits
                    .store(ev.frequency.to_bits(), Ordering::Relaxed);
                self.pitch_cents_bits
                    .store(ev.cents.to_bits(), Ordering::Relaxed);
                self.pitch_clarity_bits
                    .store(ev.clarity.to_bits(), Ordering::Relaxed);
                self.pitch_valid.store(true, Ordering::Release);
            }
            None => {
                self.pitch_valid.store(false, Ordering::Release);
            }
        }
    }

    pub(super) fn read_pitch(&self) -> Option<NativePitchEvent> {
        if !self.pitch_valid.load(Ordering::Acquire) {
            return None;
        }
        Some(NativePitchEvent {
            midi_note: self.pitch_midi.load(Ordering::Relaxed),
            frequency: f64::from_bits(self.pitch_freq_bits.load(Ordering::Relaxed)),
            cents: f64::from_bits(self.pitch_cents_bits.load(Ordering::Relaxed)),
            clarity: f64::from_bits(self.pitch_clarity_bits.load(Ordering::Relaxed)),
        })
    }
    pub(super) fn publish_metronome(&self, status: MetronomeStatus) {
        self.metronome_playing
            .store(status.playing, Ordering::Relaxed);
        self.metronome_beat_in_bar
            .store(status.beat_in_bar, Ordering::Relaxed);
        self.metronome_beats_per_bar
            .store(status.beats_per_bar, Ordering::Relaxed);
        self.metronome_bar_index
            .store(status.bar_index, Ordering::Relaxed);
        self.metronome_beat_phase_bits
            .store(status.beat_phase.to_bits(), Ordering::Relaxed);
        self.metronome_bpm_bits
            .store(status.bpm.to_bits(), Ordering::Relaxed);
    }

    pub(super) fn read_metronome(&self) -> MetronomeStatus {
        MetronomeStatus {
            playing: self.metronome_playing.load(Ordering::Relaxed),
            bpm: f64::from_bits(self.metronome_bpm_bits.load(Ordering::Relaxed)),
            beat_in_bar: self.metronome_beat_in_bar.load(Ordering::Relaxed),
            beats_per_bar: self.metronome_beats_per_bar.load(Ordering::Relaxed),
            bar_index: self.metronome_bar_index.load(Ordering::Relaxed),
            beat_phase: f32::from_bits(self.metronome_beat_phase_bits.load(Ordering::Relaxed)),
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn record_stream_error(meters: &Meters, side: &str, err: &cpal::Error) {
    eprintln!("live rig {side} stream error: {err}");
    let kind = err.kind();
    if matches!(
        kind,
        cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::RealtimeDenied
    ) {
        return;
    }
    meters.underruns.fetch_add(1, Ordering::Relaxed);
    let count = meters.stream_errors.fetch_add(1, Ordering::Relaxed) + 1;
    let is_fatal = matches!(
        kind,
        cpal::ErrorKind::DeviceNotAvailable
            | cpal::ErrorKind::StreamInvalidated
            | cpal::ErrorKind::HostUnavailable
    );
    if is_fatal || count >= INSTABILITY_ERROR_THRESHOLD {
        if let Ok(mut slot) = meters.last_stream_error.lock() {
            *slot = Some(format!("Audio {side} stream error: {err}"));
        }
        meters.stream_failed.store(true, Ordering::Release);
    }
}

impl Meters {
    /// Records one audio callback's DSP processing time as a percentage of the buffer period.
    pub(super) fn record_dsp_load(&self, elapsed: Duration, frames: usize, sample_rate: f32) {
        if frames == 0 {
            return;
        }
        let budget_sec = frames as f32 / sample_rate.max(8_000.0);
        let pct = (elapsed.as_secs_f32() / budget_sec * 100.0).clamp(0.0, 999.0);
        let prev = f32::from_bits(self.dsp_cpu_bits.load(Ordering::Relaxed));
        let smoothed = if prev <= 0.0 || !prev.is_finite() {
            pct
        } else {
            prev * 0.85 + pct * 0.15
        };
        self.dsp_cpu_bits
            .store(smoothed.to_bits(), Ordering::Relaxed);
        let prev_peak = f32::from_bits(self.dsp_cpu_peak_bits.load(Ordering::Relaxed));
        if pct > prev_peak {
            self.dsp_cpu_peak_bits
                .store(pct.to_bits(), Ordering::Relaxed);
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(dead_code)]
enum Running {
    Asio(AsioStream),
    Wasapi(WasapiStreams),
}

#[cfg(not(target_os = "windows"))]
struct Running {
    _input: Stream,
    _output: Stream,
}

/// What the UI last sent, replayed into each new stream so restarts keep the rig.
#[derive(Default)]
struct RigState {
    params: Option<RigParams>,
    model_json: Option<Arc<String>>,
    ir: Option<(Arc<Vec<f32>>, f64)>,
    pedals: Vec<PedalSpec>,
    plugins: Vec<ExternalPluginSpec>,
    /// Loaded plugin instances kept alive while the audio stream is stopped so Open UI works in standby.
    standby_plugins: HashMap<u64, Box<HostedPlugin>>,
    metronome: MetronomeConfig,
}

struct EngineInner {
    owner_tx: Sender<OwnerCommand>,
    rig_tx: Mutex<Option<Sender<RigCommand>>>,
    status: Arc<Mutex<LiveRigStatus>>,
    meters: Arc<Meters>,
    state: Mutex<RigState>,
    #[cfg_attr(
        not(all(feature = "plugins", not(target_vendor = "apple"))),
        expect(
            clippy::zero_sized_map_values,
            reason = "ExternalPluginGuiHandle carries a VST3 handle when plugins are enabled on non-Apple targets"
        )
    )]
    plugin_guis: Mutex<HashMap<u64, ExternalPluginGuiHandle>>,
    last_start_cfg: Mutex<Option<LiveRigStartConfig>>,
    /// Serializes `start`, `stop`, and background recovery so a stale recovery can never resurrect
    /// streams after a newer `stop()` or `start()`.
    lifecycle_lock: Mutex<()>,
    lifecycle_gen: AtomicU64,
    recovery_in_progress: AtomicBool,
}

impl EngineInner {
    fn start_locked(&self, cfg: LiveRigStartConfig) -> Result<LiveRigStatus, String> {
        let (reply_tx, reply_rx) = bounded(1);
        self.owner_tx
            .send(OwnerCommand::Start {
                cfg: cfg.clone(),
                reply: reply_tx,
            })
            .map_err(|_| "Live rig audio thread is unavailable.".to_string())?;
        let (status, rig_tx) = match reply_rx.recv() {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err("Live rig audio thread did not reply.".into()),
        };
        if let Ok(mut saved) = self.last_start_cfg.lock() {
            *saved = Some(LiveRigStartConfig {
                buffer_frames: status.buffer_frames,
                ..cfg
            });
        }
        *self.rig_tx.lock().map_err(|_| "lock poisoned")? = Some(rig_tx);
        self.meters
            .tuner_sample_rate
            .store(status.sample_rate, Ordering::Relaxed);
        *self.status.lock().map_err(|_| "lock poisoned")? = status;
        self.replay_state()?;
        Ok(self.snapshot_status())
    }

    fn stop_locked(&self, error: Option<String>) {
        if let Ok(mut saved) = self.last_start_cfg.lock() {
            *saved = None;
        }
        if let Ok(mut slot) = self.rig_tx.lock() {
            *slot = None;
        }
        let (reply_tx, reply_rx) = bounded(1);
        if self
            .owner_tx
            .send(OwnerCommand::Stop { reply: reply_tx })
            .is_ok()
        {
            let _ = reply_rx.recv();
        }
        if let Ok(mut status) = self.status.lock() {
            *status = LiveRigStatus {
                stream_error: error,
                ..LiveRigStatus::default()
            };
        }
        self.meters.output_open.store(false, Ordering::Relaxed);
        self.meters.model_loaded.store(false, Ordering::Relaxed);
        self.meters.stream_failed.store(false, Ordering::Relaxed);
        self.meters.tuner_sample_rate.store(0, Ordering::Relaxed);
        self.meters.publish_pitch(None);
        self.meters.dsp_cpu_bits.store(0, Ordering::Relaxed);
        self.meters.dsp_cpu_peak_bits.store(0, Ordering::Relaxed);
    }

    fn set_output_open(&self, open: bool) {
        self.send(RigCommand::OutputOpen(open));
        self.meters.output_open.store(open, Ordering::Relaxed);
    }

    fn snapshot_status(&self) -> LiveRigStatus {
        let mut s = self.status.lock().map_or_default(|g| g.clone());
        if s.running {
            s.input_peak = f32::from_bits(self.meters.input_peak_bits.swap(0, Ordering::Relaxed));
            s.input_channel = self.meters.input_channel.load(Ordering::Relaxed);
            s.output_pair = self.meters.output_pair.load(Ordering::Relaxed);
            let actual_buf = self.meters.buffer_frames.load(Ordering::Relaxed);
            if actual_buf > 0 {
                s.buffer_frames = actual_buf;
            }
            let cushion = f64::from(self.meters.cushion_frames.load(Ordering::Relaxed));
            s.cushion_ms = cushion / f64::from(s.sample_rate.max(1)) * 1000.0;
            s.latency_ms =
                ((s.hardware_latency_ms + s.cushion_ms + s.resample_ms) * 10.0).round() / 10.0;
            s.underruns = self.meters.underruns.load(Ordering::Relaxed);
            s.dsp_cpu_percent = f32::from_bits(self.meters.dsp_cpu_bits.load(Ordering::Relaxed));
            s.dsp_cpu_peak_percent =
                f32::from_bits(self.meters.dsp_cpu_peak_bits.swap(0, Ordering::Relaxed));
            s.output_open = self.meters.output_open.load(Ordering::Relaxed);
            s.input_gate_clamping = self.meters.input_gate_clamping.load(Ordering::Relaxed);
            s.model_loaded = self.meters.model_loaded.load(Ordering::Relaxed);
            s.metronome = self.meters.read_metronome();
            s.pitch = self.meters.read_pitch();
        }
        s
    }

    fn replay_state(&self) -> Result<(), String> {
        // Snapshot live plugin binary states BEFORE dropping standby/running instances so any
        // knobs or internal presets edited inside the native VST3 window survive audio restarts.
        let gui_handles: Vec<(u64, ExternalPluginGuiHandle)> = self
            .plugin_guis
            .lock()
            .ok()
            .map_or_default(|m| m.iter().map(|(&id, g)| (id, g.clone())).collect());
        let mut live_states: HashMap<u64, Vec<u8>> = HashMap::new();
        for (id, gui) in gui_handles {
            if let Ok(bytes) = gui.get_state() {
                live_states.insert(id, bytes);
            }
        }

        let (params, model, ir, pedals, plugins, metronome) = {
            let mut st = self.state.lock().map_err(|_| "lock poisoned")?;
            for spec in &mut st.plugins {
                if let Some(bytes) = live_states.remove(&spec.slot_id) {
                    spec.state_bytes = Some(bytes);
                }
            }
            // Close/drop standby plugin instances before re-initializing them at the live device rate.
            st.standby_plugins.clear();
            (
                st.params,
                st.model_json.clone(),
                st.ir.clone(),
                st.pedals.clone(),
                st.plugins.clone(),
                st.metronome,
            )
        };
        if let Some(p) = params {
            self.send(RigCommand::Params(p));
        }
        self.send(RigCommand::Metronome(metronome));
        let sr = self.snapshot_status().sample_rate;
        for spec in &plugins {
            if let Ok((hosted, _meta)) = HostedPlugin::load(spec, f64::from(sr.max(48_000))) {
                if let Some(gui) = hosted.gui_handle()
                    && let Ok(mut map) = self.plugin_guis.lock()
                {
                    map.insert(spec.slot_id, gui);
                }
                self.send(RigCommand::InstallPlugin(Box::new(hosted)));
            }
        }
        self.install_pedals(&pedals);
        self.install_model(model.as_deref().map(String::as_str), sr)?;
        self.install_ir(ir.as_ref().map(|(s, sr)| (s.as_slice(), *sr)))
    }

    fn install_model(&self, json: Option<&str>, device_sr: u32) -> Result<(), String> {
        if device_sr == 0 {
            // Not running: the saved JSON is built when streams start and the rate is known.
            return Ok(());
        }
        let loaded = match json {
            Some(j) => Some(Box::new(LoadedModel::from_json(j, f64::from(device_sr))?)),
            None => None,
        };
        if let Ok(mut st) = self.status.lock() {
            st.model_sample_rate = loaded
                .as_ref()
                .filter(|m| m.is_resampled())
                .map(|m| m.expected_sample_rate());
            st.resample_ms = if st.model_sample_rate.is_some() {
                BRIDGE_LATENCY_SAMPLES as f64 / f64::from(device_sr) * 1000.0
            } else {
                0.0
            };
        }
        self.send(RigCommand::Model(loaded));
        Ok(())
    }

    fn install_pedals(&self, specs: &[PedalSpec]) {
        let sr = self.snapshot_status().sample_rate;
        if sr == 0 {
            return;
        }
        let chain = PedalChain::build(specs, f64::from(sr));
        if let Ok(mut st) = self.status.lock() {
            st.unsupported_pedals.clone_from(&chain.unknown);
        }
        self.send(RigCommand::Pedals(Box::new(chain)));
    }

    fn install_ir(&self, ir: Option<(&[f32], f64)>) -> Result<(), String> {
        let device_sr = f64::from(self.snapshot_status().sample_rate);
        let conv = match ir {
            Some((samples, sr)) => {
                if device_sr > 0.0 && (sr - device_sr).abs() > 1.0 {
                    // The UI decodes IRs at the running rate; a stale one waits for a resend.
                    return Ok(());
                }
                Some(Box::new(
                    Convolver::new(samples, sr).ok_or("The cabinet IR has no usable audio.")?,
                ))
            }
            None => None,
        };
        self.send(RigCommand::Ir(conv));
        Ok(())
    }

    fn send(&self, cmd: RigCommand) {
        if let Ok(slot) = self.rig_tx.lock()
            && let Some(tx) = slot.as_ref()
        {
            let _ = tx.try_send(cmd);
        }
    }
}

pub struct LiveRigEngine {
    inner: Arc<EngineInner>,
}

impl LiveRigEngine {
    pub fn new() -> Self {
        let (owner_tx, owner_rx) = bounded::<OwnerCommand>(8);
        let meters = Arc::new(Meters::default());
        let inner = Arc::new(EngineInner {
            owner_tx,
            rig_tx: Mutex::new(None),
            status: Arc::new(Mutex::new(LiveRigStatus::default())),
            meters: Arc::clone(&meters),
            state: Mutex::new(RigState::default()),
            #[cfg_attr(
                not(all(feature = "plugins", not(target_vendor = "apple"))),
                expect(
                    clippy::zero_sized_map_values,
                    reason = "ExternalPluginGuiHandle carries a VST3 handle when plugins are enabled on non-Apple targets"
                )
            )]
            plugin_guis: Mutex::new(HashMap::new()),
            last_start_cfg: Mutex::new(None),
            lifecycle_lock: Mutex::new(()),
            lifecycle_gen: AtomicU64::new(0),
            recovery_in_progress: AtomicBool::new(false),
        });
        let pitch_meters = Arc::downgrade(&meters);
        let (garbage_tx, garbage_rx) = bounded::<Garbage>(64);
        thread::spawn(move || while garbage_rx.recv().is_ok() {});
        thread::spawn(move || pitch_worker_loop(&pitch_meters));
        thread::spawn(move || owner_loop(owner_rx, meters, garbage_tx));
        Self { inner }
    }

    pub fn set_metronome(&self, config: MetronomeConfig) -> Result<(), String> {
        let sanitized = config.sanitized();
        self.inner
            .state
            .lock()
            .map_err(|_| "lock poisoned")?
            .metronome = sanitized;
        self.inner.send(RigCommand::Metronome(sanitized));
        Ok(())
    }

    /// Enables or disables background raw-DI pitch detection for the tuner.
    pub fn set_tuner_active(&self, active: bool) {
        self.inner
            .meters
            .tuner_active
            .store(active, Ordering::Relaxed);
        if !active {
            self.inner.meters.publish_pitch(None);
        }
    }

    pub fn start(&self, cfg: LiveRigStartConfig) -> Result<LiveRigStatus, String> {
        self.inner.lifecycle_gen.fetch_add(1, Ordering::AcqRel);
        let _lifecycle = self
            .inner
            .lifecycle_lock
            .lock()
            .map_err(|_| "lock poisoned")?;
        self.inner.start_locked(cfg)
    }

    pub fn stop(&self) {
        self.inner.lifecycle_gen.fetch_add(1, Ordering::AcqRel);
        let _lifecycle = self
            .inner
            .lifecycle_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.inner.stop_locked(None);
    }

    pub fn set_params(&self, params: RigParams) -> Result<(), String> {
        self.inner.state.lock().map_err(|_| "lock poisoned")?.params = Some(params);
        self.inner.send(RigCommand::Params(params));
        Ok(())
    }

    /// Parses and builds the model on the calling (command) thread, then hands it to audio.
    pub fn load_model(&self, json: Option<String>) -> Result<(), String> {
        let json = json.map(Arc::new);
        self.inner
            .state
            .lock()
            .map_err(|_| "lock poisoned")?
            .model_json
            .clone_from(&json);
        let sr = self.inner.snapshot_status().sample_rate;
        self.inner
            .install_model(json.as_deref().map(String::as_str), sr)
    }

    pub fn set_ir(&self, samples: Option<Vec<f32>>, sample_rate: f64) -> Result<(), String> {
        let ir = samples.map(|s| (Arc::new(s), sample_rate));
        self.inner
            .state
            .lock()
            .map_err(|_| "lock poisoned")?
            .ir
            .clone_from(&ir);
        self.inner
            .install_ir(ir.as_ref().map(|(s, sr)| (s.as_slice(), *sr)))
    }

    /// Switches the input channel without restarting the streams.
    pub fn set_input_channel(&self, channel: u32) {
        self.inner
            .meters
            .input_channel
            .store(channel, Ordering::Relaxed);
    }

    /// Switches the stereo output pair (`0` = Out 1–2, `1` = Out 3–4, ...) without restarting.
    pub fn set_output_pair(&self, pair: u32) {
        self.inner.meters.output_pair.store(pair, Ordering::Relaxed);
    }

    /// Builds the pedal chain on the calling (command) thread, then hands it to audio.
    pub fn set_pedals(&self, specs: Vec<PedalSpec>) -> Result<(), String> {
        self.inner
            .state
            .lock()
            .map_err(|_| "lock poisoned")?
            .pedals
            .clone_from(&specs);
        self.inner.install_pedals(&specs);
        Ok(())
    }

    /// Loads and initializes an external VST3/AU plugin off the audio thread, installs it into
    /// the live rig (if running), and returns its discovered parameters and factory presets.
    pub fn load_external_plugin(
        &self,
        spec: ExternalPluginSpec,
    ) -> Result<ExternalPluginMeta, String> {
        let sr = self.inner.snapshot_status().sample_rate;
        let load_sr = if sr > 0 { f64::from(sr) } else { 48_000.0 };
        let (hosted, meta) = HostedPlugin::load(&spec, load_sr)?;
        if let Some(gui) = hosted.gui_handle()
            && let Ok(mut map) = self.inner.plugin_guis.lock()
        {
            map.insert(spec.slot_id, gui);
        }
        let slot_id = spec.slot_id;
        {
            let mut st = self.inner.state.lock().map_err(|_| "lock poisoned")?;
            if let Some(existing) = st.plugins.iter_mut().find(|p| p.slot_id == slot_id) {
                *existing = spec;
            } else {
                st.plugins.push(spec);
            }
            if sr == 0 {
                st.standby_plugins.insert(slot_id, Box::new(hosted));
                return Ok(meta);
            }
        }
        self.inner.send(RigCommand::InstallPlugin(Box::new(hosted)));
        Ok(meta)
    }

    /// Opens (or brings to front) the native editor UI window for a hosted plugin slot.
    pub fn open_external_plugin_ui(&self, slot_id: u64) -> Result<(), String> {
        let handle = self
            .inner
            .plugin_guis
            .lock()
            .map_err(|_| "lock poisoned")?
            .get(&slot_id)
            .cloned()
            .ok_or_else(|| "Plugin UI is not available for this slot yet.".to_string())?;
        handle.open()
    }

    /// Closes the native editor UI window for a hosted plugin slot if open.
    pub fn close_external_plugin_ui(&self, slot_id: u64) {
        if let Ok(map) = self.inner.plugin_guis.lock()
            && let Some(handle) = map.get(&slot_id)
        {
            handle.close();
        }
    }

    /// Returns `true` if the native editor UI window for `slot_id` is currently open.
    #[must_use]
    pub fn is_external_plugin_ui_open(&self, slot_id: u64) -> bool {
        self.inner
            .plugin_guis
            .lock()
            .ok()
            .and_then(|map| map.get(&slot_id).map(ExternalPluginGuiHandle::is_open))
            .unwrap_or(false)
    }

    /// Drains normalized parameter edits made inside open native VST3 editor windows for all slots
    /// and updates the saved replay state so audio restarts preserve them.
    #[must_use]
    pub fn drain_external_plugin_param_updates(&self) -> Vec<(u64, Vec<(usize, f32)>)> {
        let mut out = Vec::new();
        if let Ok(map) = self.inner.plugin_guis.lock() {
            for (&slot_id, handle) in map.iter() {
                let updates = handle.drain_param_updates();
                if !updates.is_empty() {
                    out.push((slot_id, updates));
                }
            }
        }
        if !out.is_empty()
            && let Ok(mut st) = self.inner.state.lock()
        {
            for (slot_id, updates) in &out {
                if let Some(spec) = st.plugins.iter_mut().find(|p| p.slot_id == *slot_id) {
                    for &(idx, val) in updates {
                        if let Some(entry) = spec.params.iter_mut().find(|(i, _)| *i == idx) {
                            entry.1 = val;
                        } else {
                            spec.params.push((idx, val));
                        }
                    }
                }
            }
        }
        out
    }

    /// Snapshots a hosted plugin's full binary state (component + controller) for preset saving.
    #[must_use]
    pub fn snapshot_external_plugin_state(&self, slot_id: u64) -> Option<Vec<u8>> {
        let handle = self
            .inner
            .plugin_guis
            .lock()
            .ok()
            .and_then(|map| map.get(&slot_id).cloned())?;
        handle.get_state().ok()
    }

    /// Removes a hosted external plugin slot from the rig (dropping it off the audio thread).
    pub fn remove_external_plugin(&self, slot_id: u64) -> Result<(), String> {
        if let Ok(mut map) = self.inner.plugin_guis.lock()
            && let Some(gui) = map.remove(&slot_id)
        {
            gui.close();
        }
        {
            let mut st = self.inner.state.lock().map_err(|_| "lock poisoned")?;
            st.plugins.retain(|p| p.slot_id != slot_id);
            st.standby_plugins.remove(&slot_id);
        }
        self.inner.send(RigCommand::RemovePlugin(slot_id));
        Ok(())
    }

    /// Updates a single normalized (`0.0..=1.0`) parameter on a hosted external plugin in real time.
    pub fn set_external_plugin_param(
        &self,
        slot_id: u64,
        param_index: usize,
        value: f32,
    ) -> Result<(), String> {
        let clamped = value.clamp(0.0, 1.0);
        {
            let mut st = self.inner.state.lock().map_err(|_| "lock poisoned")?;
            if let Some(spec) = st.plugins.iter_mut().find(|p| p.slot_id == slot_id) {
                if let Some(entry) = spec.params.iter_mut().find(|(idx, _)| *idx == param_index) {
                    entry.1 = clamped;
                } else {
                    spec.params.push((param_index, clamped));
                }
            }
        }
        self.inner.send(RigCommand::PluginParam {
            slot_id,
            param_index,
            value: clamped,
        });
        Ok(())
    }

    /// Loads a factory preset on a hosted external plugin.
    pub fn load_external_plugin_preset(
        &self,
        slot_id: u64,
        preset_number: i32,
    ) -> Result<(), String> {
        {
            let mut st = self.inner.state.lock().map_err(|_| "lock poisoned")?;
            if let Some(spec) = st.plugins.iter_mut().find(|p| p.slot_id == slot_id) {
                spec.preset_number = Some(preset_number);
                spec.params.clear();
            }
        }
        self.inner.send(RigCommand::PluginPreset {
            slot_id,
            preset_number,
        });
        Ok(())
    }

    pub fn set_output_open(&self, open: bool) {
        self.inner.set_output_open(open);
    }

    pub fn status(&self) -> LiveRigStatus {
        let s = self.inner.snapshot_status();
        if s.running
            && self
                .inner
                .meters
                .stream_failed
                .swap(false, Ordering::AcqRel)
        {
            self.spawn_stream_recovery(s.buffer_frames);
        }
        s
    }

    fn spawn_stream_recovery(&self, current_buffer_frames: u32) {
        if self
            .inner
            .recovery_in_progress
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let inner = Arc::clone(&self.inner);
        let expected_gen = inner.lifecycle_gen.load(Ordering::Acquire);

        thread::spawn(move || {
            let _lifecycle = inner
                .lifecycle_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if inner.lifecycle_gen.load(Ordering::Acquire) != expected_gen {
                inner.recovery_in_progress.store(false, Ordering::Release);
                return;
            }
            let was_output_open = inner.meters.output_open.load(Ordering::Relaxed);
            let err_detail = inner
                .meters
                .last_stream_error
                .lock()
                .ok()
                .and_then(|mut g| g.take());
            let saved_cfg = inner.last_start_cfg.lock().ok().and_then(|g| g.clone());

            if let (Some(mut cfg), Some(next_buf)) =
                (saved_cfg, next_safer_buffer_frames(current_buffer_frames))
            {
                eprintln!(
                    "live rig stream unstable at {current_buffer_frames} frames; \
                     reopening at {next_buf} frames"
                );
                cfg.buffer_frames = next_buf;
                match inner.start_locked(cfg) {
                    Ok(_) => {
                        if was_output_open
                            && inner.lifecycle_gen.load(Ordering::Acquire) == expected_gen
                        {
                            inner.set_output_open(true);
                        }
                    }
                    Err(err) => {
                        inner.stop_locked(Some(format!(
                            "Audio stream became unstable at {current_buffer_frames} frames and \
                             could not reopen at {next_buf} frames: {err}"
                        )));
                    }
                }
            } else {
                let msg = err_detail.unwrap_or_else(|| {
                    "Audio stream became unstable and stopped. Try selecting a larger buffer or \
                     different audio device."
                        .to_string()
                });
                inner.stop_locked(Some(msg));
            }
            inner.recovery_in_progress.store(false, Ordering::Release);
        });
    }
}

impl Default for LiveRigEngine {
    fn default() -> Self {
        Self::new()
    }
}

fn pitch_worker_loop(weak_meters: &Weak<Meters>) {
    let mut ring_buf: Vec<f32> = Vec::new();
    let mut write_pos = 0usize;
    let mut ordered: Vec<f32> = Vec::new();

    while let Some(meters) = weak_meters.upgrade() {
        let active = meters.tuner_active.load(Ordering::Relaxed);
        let sr = meters.tuner_sample_rate.load(Ordering::Relaxed);
        if !active || sr < 8_000 {
            // Drain any stale samples while inactive.
            meters.pitch_ring.skip(meters.pitch_ring.len());
            meters.publish_pitch(None);
            drop(meters);
            thread::sleep(Duration::from_millis(35));
            continue;
        }

        let target_win = ((f64::from(sr) * 0.080).round() as usize).clamp(3072, 8192);
        if ring_buf.len() != target_win {
            ring_buf.clear();
            ring_buf.resize(target_win, 0.0);
            ordered.clear();
            ordered.resize(target_win, 0.0);
            write_pos = 0;
        }

        let mut drained = 0usize;
        while let Some(s) = meters.pitch_ring.pop() {
            ring_buf[write_pos] = s;
            write_pos = (write_pos + 1) % target_win;
            drained += 1;
        }

        if drained > 0 {
            let tail = target_win - write_pos;
            ordered[..tail].copy_from_slice(&ring_buf[write_pos..]);
            ordered[tail..].copy_from_slice(&ring_buf[..write_pos]);
            let detected = detect_guitar_pitch(&ordered, f64::from(sr), 0.0025);
            meters.publish_pitch(detected);
        }

        drop(meters);
        thread::sleep(Duration::from_millis(12));
    }
}

fn owner_loop(rx: Receiver<OwnerCommand>, meters: Arc<Meters>, garbage_tx: Sender<Garbage>) {
    #[cfg(target_os = "windows")]
    let _com = super::wasapi::ComGuard::init_mta();
    let mut running: Option<Running> = None;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            OwnerCommand::Stop { reply } => {
                drop(running.take());
                let _ = reply.send(());
            }
            OwnerCommand::Start { cfg, reply } => {
                drop(running.take());
                match open_rig_streams(&cfg, &meters, garbage_tx.clone()) {
                    Ok((streams, status, rig_tx)) => {
                        running = Some(streams);
                        let _ = reply.send(Ok((status, rig_tx)));
                    }
                    Err(e) => {
                        let _ = reply.send(Err(e));
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn open_rig_streams(
    cfg: &LiveRigStartConfig,
    meters: &Arc<Meters>,
    garbage_tx: Sender<Garbage>,
) -> Result<(Running, LiveRigStatus, Sender<RigCommand>), String> {
    let driver = cfg.driver.as_deref().unwrap_or("auto");
    if driver == "wasapi" {
        let (streams, status, rig_tx) = open_wasapi_rig_streams(cfg, meters, garbage_tx)?;
        return Ok((Running::Wasapi(streams), status, rig_tx));
    }
    if let Some(asio_name) = driver.strip_prefix("asio:") {
        let (stream, status, rig_tx) =
            try_open_asio_rig_stream(cfg, Some(asio_name), meters, garbage_tx)?;
        return Ok((Running::Asio(stream), status, rig_tx));
    }
    // Auto: prefer native full-duplex ASIO when a matching hardware driver is connected (zero ring
    // cushion, 48 kHz native clock, ~3–5 ms round-trip); fall back seamlessly to low-latency WASAPI.
    match try_open_asio_rig_stream(cfg, None, meters, garbage_tx.clone()) {
        Ok((stream, status, rig_tx)) => return Ok((Running::Asio(stream), status, rig_tx)),
        Err(asio_err) => {
            eprintln!("live rig ASIO unavailable ({asio_err}); falling back to WASAPI");
        }
    }
    let (streams, status, rig_tx) = open_wasapi_rig_streams(cfg, meters, garbage_tx)?;
    Ok((Running::Wasapi(streams), status, rig_tx))
}

#[cfg(not(target_os = "windows"))]
fn open_rig_streams(
    cfg: &LiveRigStartConfig,
    meters: &Arc<Meters>,
    garbage_tx: Sender<Garbage>,
) -> Result<(Running, LiveRigStatus, Sender<RigCommand>), String> {
    let host = cpal::default_host();
    let input = select_device(
        host.input_devices().map_err(|e| e.to_string())?,
        cfg.input_device.as_deref(),
        host.default_input_device(),
    )
    .ok_or_else(|| format!("No {} audio input found.", native_driver_name()))?;
    let output = select_device(
        host.output_devices().map_err(|e| e.to_string())?,
        cfg.output_device.as_deref(),
        host.default_output_device(),
    )
    .ok_or_else(|| format!("No {} audio output found.", native_driver_name()))?;
    let in_name = input
        .description()
        .map_or_else(|_| "Input".into(), |d| d.name().to_string());
    let out_name = output
        .description()
        .map_or_else(|_| "Output".into(), |d| d.name().to_string());

    let mut in_spec = resolve_stream_spec(&input, true, cfg.buffer_frames)?;
    let mut out_spec = resolve_stream_spec(&output, false, cfg.buffer_frames)?;
    // Run at whatever rate the interface is set to; never re-clock it for the whole system.
    if let Some(rate) = device_nominal_sample_rate(&in_name) {
        in_spec.config.sample_rate = rate;
    }
    if let Some(rate) = device_nominal_sample_rate(&out_name) {
        out_spec.config.sample_rate = rate;
    }
    let sr = in_spec.config.sample_rate;
    if out_spec.config.sample_rate != sr {
        #[cfg(target_os = "macos")]
        let hint = " (Audio MIDI Setup on macOS)";
        #[cfg(not(target_os = "macos"))]
        let hint = "";
        return Err(format!(
            "{in_name} runs at {:.1} kHz but {out_name} runs at {:.1} kHz. Set both to the same \
             rate{hint}, or use the same device for input and output.",
            f64::from(sr) / 1000.0,
            f64::from(out_spec.config.sample_rate) / 1000.0
        ));
    }

    let initial_frames = in_spec
        .effective_buffer_frames
        .max(out_spec.effective_buffer_frames);
    let initial_buf_size = match (in_spec.config.buffer_size, out_spec.config.buffer_size) {
        (cpal::BufferSize::Default, _) | (_, cpal::BufferSize::Default) => {
            cpal::BufferSize::Default
        }
        _ => cpal::BufferSize::Fixed(initial_frames),
    };
    let candidates = buffer_fallback_candidates(initial_buf_size, initial_frames);

    let mut last_err = String::from("Could not open audio streams.");
    for (buf_size, buffer_frames) in candidates {
        match try_open_stream_pair(
            &input,
            &output,
            &in_name,
            &out_name,
            &in_spec,
            &out_spec,
            buf_size,
            buffer_frames,
            cfg,
            meters,
            garbage_tx.clone(),
        ) {
            Ok(result) => return Ok(result),
            Err(err) => {
                eprintln!("live rig failed at {buf_size:?}: {err}");
                last_err = err;
            }
        }
    }

    Err(last_err)
}

#[cfg(not(target_os = "windows"))]
#[expect(
    clippy::too_many_arguments,
    reason = "Coordinates input/output device specs, buffer candidate, and shared meters during stream startup"
)]
fn try_open_stream_pair(
    input: &cpal::Device,
    output: &cpal::Device,
    in_name: &str,
    out_name: &str,
    in_spec: &crate::devices::ResolvedStreamSpec,
    out_spec: &crate::devices::ResolvedStreamSpec,
    buf_size: cpal::BufferSize,
    buffer_frames: u32,
    cfg: &LiveRigStartConfig,
    meters: &Arc<Meters>,
    garbage_tx: Sender<Garbage>,
) -> Result<(Running, LiveRigStatus, Sender<RigCommand>), String> {
    let sr = in_spec.config.sample_rate;
    let in_cfg = StreamConfig {
        buffer_size: buf_size,
        ..in_spec.config
    };
    let out_cfg = StreamConfig {
        buffer_size: buf_size,
        ..out_spec.config
    };
    let policy = DriftPolicy::for_buffer(buffer_frames as usize);
    let ring = SampleRing::new((policy.ceiling * 4).max(16_384));

    reset_meters_for_start(meters, buffer_frames, policy.target as u32, cfg);

    let (rig_tx, rig_rx) = bounded::<RigCommand>(32);
    let input_stream = build_input(
        input,
        &in_cfg,
        in_spec.sample_format,
        Arc::clone(&ring),
        Arc::clone(meters),
    )?;
    let output_stream = build_output(
        output,
        &out_cfg,
        out_spec.sample_format,
        OutputState {
            ring,
            policy,
            chain: RigChain::new(sr as f32),
            rig_rx,
            garbage_tx,
            meters: Arc::clone(meters),
            started: false,
            rendered: 0,
            // The first callbacks after opening a device often arrive unevenly.
            warmup_frames: u64::from(sr) / 2,
            left: vec![0.0; MAX_BLOCK],
            right: vec![0.0; MAX_BLOCK],
        },
    )?;
    input_stream
        .play()
        .map_err(|e| format!("Could not start {in_name}: {e}"))?;
    output_stream
        .play()
        .map_err(|e| format!("Could not start {out_name}: {e}"))?;

    let hal = query_hal_latency(
        in_name,
        out_name,
        sr,
        buffer_frames,
        in_cfg.channels,
        out_cfg.channels,
    );
    let in_selection =
        crate::device_catalog::device_selection_id(input).unwrap_or_else(|| in_name.to_string());
    let out_selection =
        crate::device_catalog::device_selection_id(output).unwrap_or_else(|| out_name.to_string());
    let status = LiveRigStatus {
        running: true,
        driver_id: "native".into(),
        input_is_interface: is_guitar_interface_or_modeler(in_name),
        input_device: Some(in_selection),
        output_device: Some(out_selection),
        sample_rate: sr,
        buffer_frames,
        input_channels: in_cfg.channels,
        output_channels: out_cfg.channels,
        hardware_latency_ms: hal.round_trip_hardware_ms,
        ..LiveRigStatus::default()
    };
    Ok((
        Running {
            _input: input_stream,
            _output: output_stream,
        },
        status,
        rig_tx,
    ))
}

#[cfg(not(target_os = "windows"))]
fn reset_meters_for_start(
    meters: &Meters,
    buffer_frames: u32,
    cushion_target: u32,
    cfg: &LiveRigStartConfig,
) {
    meters.underruns.store(0, Ordering::Relaxed);
    meters.stream_errors.store(0, Ordering::Relaxed);
    meters.stream_failed.store(false, Ordering::Relaxed);
    if let Ok(mut slot) = meters.last_stream_error.lock() {
        *slot = None;
    }
    meters.buffer_frames.store(buffer_frames, Ordering::Relaxed);
    meters
        .observed_in_frames
        .store(buffer_frames, Ordering::Relaxed);
    meters
        .cushion_frames
        .store(cushion_target, Ordering::Relaxed);
    meters.input_peak_bits.store(0, Ordering::Relaxed);
    meters.output_open.store(false, Ordering::Relaxed);
    meters.input_gate_clamping.store(false, Ordering::Relaxed);
    meters.model_loaded.store(false, Ordering::Relaxed);
    meters
        .input_channel
        .store(cfg.input_channel, Ordering::Relaxed);
    meters.output_pair.store(cfg.output_pair, Ordering::Relaxed);
}

#[cfg(not(target_os = "windows"))]
fn build_input(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    ring: Arc<SampleRing>,
    meters: Arc<Meters>,
) -> Result<Stream, String> {
    macro_rules! typed {
        ($t:ty) => {
            build_input_typed::<$t>(device, config, ring, meters)
        };
    }
    match format {
        SampleFormat::F32 => typed!(f32),
        SampleFormat::I32 => typed!(i32),
        SampleFormat::I16 => typed!(i16),
        SampleFormat::U16 => typed!(u16),
        other => Err(format!("Unsupported input sample format: {other:?}")),
    }
}

#[cfg(not(target_os = "windows"))]
fn build_input_typed<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    ring: Arc<SampleRing>,
    meters: Arc<Meters>,
) -> Result<Stream, String>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = config.channels.max(1) as usize;
    let err_meters = Arc::clone(&meters);
    device
        .build_input_stream(
            *config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let frames = (data.len() / channels) as u32;
                if frames > 0 {
                    meters.observed_in_frames.store(frames, Ordering::Relaxed);
                }
                let ch = (meters.input_channel.load(Ordering::Relaxed) as usize).min(channels - 1);
                let mut peak = 0.0f32;
                for raw in data.chunks_exact(channels) {
                    let x = raw[ch].to_sample::<f32>();
                    peak = peak.max(x.abs());
                    ring.push(x);
                }
                let prev = f32::from_bits(meters.input_peak_bits.load(Ordering::Relaxed));
                if peak > prev {
                    meters
                        .input_peak_bits
                        .store(peak.to_bits(), Ordering::Relaxed);
                }
            },
            move |err| record_stream_error(&err_meters, "input", &err),
            None,
        )
        .map_err(|e| format!("Could not open the audio input: {e}"))
}

pub(super) struct OutputState {
    pub(super) ring: Arc<SampleRing>,
    pub(super) policy: DriftPolicy,
    pub(super) chain: RigChain,
    pub(super) rig_rx: Receiver<RigCommand>,
    pub(super) garbage_tx: Sender<Garbage>,
    pub(super) meters: Arc<Meters>,
    pub(super) started: bool,
    /// Frames rendered since the streams opened; early hiccups don't grow the cushion.
    pub(super) rendered: u64,
    pub(super) warmup_frames: u64,
    pub(super) left: Vec<f32>,
    pub(super) right: Vec<f32>,
}

pub(super) fn apply_rig_command(
    chain: &mut RigChain,
    meters: &Meters,
    garbage_tx: &Sender<Garbage>,
    cmd: RigCommand,
) {
    match cmd {
        RigCommand::Params(p) => chain.set_params(p),
        RigCommand::OutputOpen(open) => chain.set_output_open(open),
        RigCommand::Metronome(m) => chain.set_metronome(m),
        RigCommand::Model(m) => {
            meters.model_loaded.store(m.is_some(), Ordering::Relaxed);
            if let Some(old) = chain.set_model(m) {
                retire(garbage_tx, Garbage::Model(old));
            }
        }
        RigCommand::Ir(ir) => {
            if let Some(old) = chain.set_ir(ir) {
                retire(garbage_tx, Garbage::Ir(old));
            }
        }
        RigCommand::Pedals(p) => {
            if let Some(displaced) = chain.set_pedals(p) {
                retire(garbage_tx, Garbage::Pedals(displaced));
            }
        }
        RigCommand::InstallPlugin(plugin) => {
            if let Some(old) = chain.install_plugin(plugin) {
                retire(garbage_tx, Garbage::Plugin(old));
            }
        }
        RigCommand::RemovePlugin(slot_id) => {
            if let Some(old) = chain.remove_plugin(slot_id) {
                retire(garbage_tx, Garbage::Plugin(old));
            }
        }
        RigCommand::PluginParam {
            slot_id,
            param_index,
            value,
        } => chain.set_plugin_param(slot_id, param_index, value),
        RigCommand::PluginPreset {
            slot_id,
            preset_number,
        } => chain.load_plugin_preset(slot_id, preset_number),
    }
}

impl OutputState {
    pub(super) fn apply_commands(&mut self) {
        while let Ok(cmd) = self.rig_rx.try_recv() {
            apply_rig_command(&mut self.chain, &self.meters, &self.garbage_tx, cmd);
        }
    }

    /// Fills `n` samples from the ring and runs the rig over them into `left` / `right`.
    pub(super) fn render(&mut self, n: usize) {
        let in_frames = self.meters.observed_in_frames.load(Ordering::Relaxed) as usize;
        let actual_block = n.max(in_frames);
        if self.policy.adapt_buffer(actual_block) {
            self.meters
                .buffer_frames
                .store(actual_block as u32, Ordering::Relaxed);
            self.meters
                .cushion_frames
                .store(self.policy.target as u32, Ordering::Relaxed);
        }
        let fill = self.ring.len();
        if !self.started {
            if fill < self.policy.target.max(n) {
                self.left[..n].iter_mut().for_each(|s| *s = 0.0);
                self.right[..n].iter_mut().for_each(|s| *s = 0.0);
                return;
            }
            self.started = true;
        }
        self.ring.skip(self.policy.excess_for_block(fill, n));
        let mut short = false;
        for s in &mut self.left[..n] {
            *s = self.ring.pop().unwrap_or_else(|| {
                short = true;
                0.0
            });
        }
        self.rendered += n as u64;
        if short {
            self.meters.underruns.fetch_add(1, Ordering::Relaxed);
            // Re-buffer instead of crackling sample by sample; after warm-up, with more cushion.
            if self.rendered > self.warmup_frames {
                self.policy = self.policy.grown();
                self.meters
                    .cushion_frames
                    .store(self.policy.target as u32, Ordering::Relaxed);
            }
            self.started = false;
        }
        self.meters.push_pitch_samples(&self.left[..n]);
        let t0 = Instant::now();
        self.chain
            .process_stereo(&mut self.left[..n], &mut self.right[..n]);
        self.meters
            .record_dsp_load(t0.elapsed(), n, self.chain.sample_rate());
        self.meters
            .input_gate_clamping
            .store(self.chain.is_input_gate_clamping(), Ordering::Relaxed);
        self.meters.publish_metronome(self.chain.metronome_status());
        if let Some(old) = self.chain.take_retired_pedals() {
            retire(&self.garbage_tx, Garbage::Pedals(old));
        }
    }
}

/// Hands a replaced object to the drop thread. If that queue is somehow full, leak it rather than
/// free memory on the audio thread.
fn retire(tx: &Sender<Garbage>, item: Garbage) {
    if let Err(TrySendError::Full(item) | TrySendError::Disconnected(item)) = tx.try_send(item) {
        #[expect(
            clippy::mem_forget,
            reason = "Intentional leak on full garbage queue to avoid freeing memory on the real-time audio thread"
        )]
        std::mem::forget(item);
    }
}

#[cfg(not(target_os = "windows"))]
fn build_output(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    state: OutputState,
) -> Result<Stream, String> {
    macro_rules! typed {
        ($t:ty) => {
            build_output_typed::<$t>(device, config, state)
        };
    }
    match format {
        SampleFormat::F32 => typed!(f32),
        SampleFormat::I32 => typed!(i32),
        SampleFormat::I16 => typed!(i16),
        SampleFormat::U16 => typed!(u16),
        other => Err(format!("Unsupported output sample format: {other:?}")),
    }
}

#[cfg(not(target_os = "windows"))]
fn build_output_typed<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut state: OutputState,
) -> Result<Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = config.channels.max(1) as usize;
    let err_meters = Arc::clone(&state.meters);
    device
        .build_output_stream(
            *config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let silence = T::from_sample(0.0f32);
                state.apply_commands();
                for frames in data.chunks_mut(channels * MAX_BLOCK) {
                    let n = frames.len() / channels;
                    state.render(n);
                    let pair = state.meters.output_pair.load(Ordering::Relaxed) as usize;
                    let left_ch = (pair * 2).min(channels.saturating_sub(1));
                    let right_ch = (left_ch + 1).min(channels.saturating_sub(1));
                    for ((frame, &l), &r) in frames
                        .chunks_exact_mut(channels)
                        .zip(&state.left)
                        .zip(&state.right)
                    {
                        frame.fill(silence);
                        if channels == 1 {
                            frame[0] = T::from_sample(f32::midpoint(l, r));
                        } else {
                            frame[left_ch] = T::from_sample(l);
                            frame[right_ch] = T::from_sample(r);
                        }
                    }
                }
            },
            move |err| record_stream_error(&err_meters, "output", &err),
            None,
        )
        .map_err(|e| format!("Could not open the audio output: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn record_stream_error_flags_fatal_and_xrun_storms() {
        let meters = Meters::default();
        let xrun_err = cpal::Error::with_message(cpal::ErrorKind::Xrun, "ALSA XRUN");
        for _ in 0..(INSTABILITY_ERROR_THRESHOLD - 1) {
            record_stream_error(&meters, "output", &xrun_err);
            assert!(!meters.stream_failed.load(Ordering::Acquire));
        }
        record_stream_error(&meters, "output", &xrun_err);
        assert!(meters.stream_failed.load(Ordering::Acquire));
        assert_eq!(
            meters.underruns.load(Ordering::Relaxed),
            INSTABILITY_ERROR_THRESHOLD
        );

        let fatal_meters = Meters::default();
        let fatal_err =
            cpal::Error::with_message(cpal::ErrorKind::DeviceNotAvailable, "disconnected");
        record_stream_error(&fatal_meters, "input", &fatal_err);
        assert!(fatal_meters.stream_failed.load(Ordering::Acquire));
        assert!(
            fatal_meters
                .last_stream_error
                .lock()
                .expect("lock")
                .as_deref()
                .is_some_and(|m| m.contains("input"))
        );

        let info_meters = Meters::default();
        let info_err =
            cpal::Error::with_message(cpal::ErrorKind::RealtimeDenied, "RT priority unavailable");
        record_stream_error(&info_meters, "output", &info_err);
        assert!(!info_meters.stream_failed.load(Ordering::Acquire));
        assert_eq!(info_meters.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn stop_advances_lifecycle_generation_and_clears_last_start_config() {
        let engine = LiveRigEngine::new();
        let gen0 = engine.inner.lifecycle_gen.load(Ordering::Acquire);
        *engine.inner.last_start_cfg.lock().expect("lock") = Some(LiveRigStartConfig {
            input_device: None,
            output_device: None,
            buffer_frames: 128,
            input_channel: 0,
            output_pair: 0,
            driver: None,
        });
        engine.stop();
        assert!(engine.inner.lifecycle_gen.load(Ordering::Acquire) > gen0);
        assert!(engine.inner.last_start_cfg.lock().expect("lock").is_none());
    }

    /// Opens this machine's real devices with the output kept closed (silent).
    /// Run with `cargo test --release -- --ignored live_rig_smoke --nocapture`.
    #[test]
    #[ignore = "Hardware smoke test requiring live audio devices; run with --ignored"]
    fn live_rig_smoke_on_real_devices() {
        let engine = LiveRigEngine::new();
        let models =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../public/nam/models/5153.nam");
        engine.set_params(RigParams::default()).unwrap();
        let pedal = |kind: &str, position: &str| PedalSpec {
            kind: kind.into(),
            position: position.into(),
            params: HashMap::default(),
            voicing: crate::rig::pedals::RigVoicing::Guitar,
        };
        engine
            .set_pedals(vec![
                pedal("ts808", "pre"),
                pedal("delay", "post"),
                pedal("reverb", "post"),
            ])
            .unwrap();
        engine
            .load_model(Some(std::fs::read_to_string(models).unwrap()))
            .unwrap();
        let status = engine
            .start(LiveRigStartConfig {
                input_device: None,
                output_device: None,
                buffer_frames: 64,
                input_channel: 0,
                output_pair: 0,
                driver: None,
            })
            .expect("start");
        println!("started: {status:?}");
        thread::sleep(Duration::from_secs(3));
        let after = engine.status();
        println!("after 3 s: {after:?}");
        assert!(after.running && after.model_loaded && !after.output_open);
        assert!(after.underruns <= 2, "underruns {}", after.underruns);
        engine.stop();
        assert!(!engine.status().running);
    }

    /// Restarts at each buffer size while running, as the UI's Buffer setting does; output kept
    /// closed (silent). `cargo test --release -- --ignored live_rig_buffer_sizes --nocapture`
    #[test]
    #[ignore = "Hardware smoke test requiring live audio devices; run with --ignored"]
    fn live_rig_buffer_sizes_on_real_devices() {
        let engine = LiveRigEngine::new();
        let models =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../public/nam/models/5153.nam");
        engine.set_params(RigParams::default()).unwrap();
        engine
            .load_model(Some(std::fs::read_to_string(models).unwrap()))
            .unwrap();
        engine
            .set_pedals(vec![PedalSpec {
                kind: "reverb".into(),
                position: "post".into(),
                params: HashMap::default(),
                voicing: crate::rig::pedals::RigVoicing::Guitar,
            }])
            .unwrap();
        for frames in [64u32, 32, 16, 8, 128, 256] {
            let started = engine
                .start(LiveRigStartConfig {
                    input_device: None,
                    output_device: None,
                    buffer_frames: frames,
                    input_channel: 0,
                    output_pair: 0,
                    driver: None,
                })
                .expect("start");
            thread::sleep(Duration::from_secs(2));
            let s = engine.status();
            println!(
                "requested {frames:3}: running at {:3} frames, ~{:.1} ms, model {}, underruns {}",
                s.buffer_frames, s.latency_ms, s.model_loaded, s.underruns
            );
            assert!(
                s.underruns <= 2,
                "settles after at most a couple of underruns"
            );
            assert_eq!(started.buffer_frames, s.buffer_frames);
            assert!(s.running && s.model_loaded, "rig state survives a restart");
        }
        engine.stop();
    }
}
