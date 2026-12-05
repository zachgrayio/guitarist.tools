//! Owns the live rig's input/output streams.
//!
//! Streams live on a dedicated owner thread (`cpal` streams are not `Send` on every platform);
//! the audio callbacks talk to the rest of the app only through atomics and lock-free channels.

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
use super::resampler::BRIDGE_LATENCY_SAMPLES;
use super::ring::{DriftPolicy, SampleRing};
#[cfg(target_os = "windows")]
use super::wasapi::{WasapiStreams, open_wasapi_rig_streams};
#[cfg(not(target_os = "windows"))]
use crate::devices::{is_guitar_interface_or_modeler, resolve_stream_spec, select_device};
#[cfg(not(target_os = "windows"))]
use crate::hal::{device_nominal_sample_rate, native_driver_name, query_hal_latency};
use crate::metronome::{MetronomeConfig, MetronomeStatus};
use crate::pitch::{NativePitchEvent, detect_guitar_pitch};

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
    #[cfg_attr(
        not(target_os = "windows"),
        expect(
            dead_code,
            reason = "Driver selection is only consulted on Windows where ASIO and WASAPI coexist"
        )
    )]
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
    OutputOpen(bool),
    Metronome(MetronomeConfig),
}

/// Replaced models/IRs, sent off the audio thread to be freed.
pub(super) enum Garbage {
    #[allow(dead_code)]
    Model(Box<LoadedModel>),
    #[allow(dead_code)]
    Ir(Box<Convolver>),
    #[allow(dead_code)]
    Pedals(Box<PedalChain>),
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
            model_loaded: AtomicBool::new(false),
            output_open: AtomicBool::new(false),
            input_gate_clamping: AtomicBool::new(false),
            dsp_cpu_bits: AtomicU32::new(0),
            dsp_cpu_peak_bits: AtomicU32::new(0),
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
    metronome: MetronomeConfig,
}

pub struct LiveRigEngine {
    owner_tx: Sender<OwnerCommand>,
    rig_tx: Mutex<Option<Sender<RigCommand>>>,
    status: Arc<Mutex<LiveRigStatus>>,
    meters: Arc<Meters>,
    state: Mutex<RigState>,
}

impl LiveRigEngine {
    pub fn new() -> Self {
        let (owner_tx, owner_rx) = bounded::<OwnerCommand>(8);
        let engine = Self {
            owner_tx,
            rig_tx: Mutex::new(None),
            status: Arc::new(Mutex::new(LiveRigStatus::default())),
            meters: Arc::new(Meters::default()),
            state: Mutex::new(RigState::default()),
        };
        let meters = Arc::clone(&engine.meters);
        let pitch_meters = Arc::downgrade(&engine.meters);
        let (garbage_tx, garbage_rx) = bounded::<Garbage>(64);
        thread::spawn(move || while garbage_rx.recv().is_ok() {});
        thread::spawn(move || pitch_worker_loop(&pitch_meters));
        thread::spawn(move || owner_loop(owner_rx, meters, garbage_tx));
        engine
    }

    pub fn start(&self, cfg: LiveRigStartConfig) -> Result<LiveRigStatus, String> {
        let (reply_tx, reply_rx) = bounded(1);
        self.owner_tx
            .send(OwnerCommand::Start {
                cfg,
                reply: reply_tx,
            })
            .map_err(|_| "Live rig audio thread is unavailable.".to_string())?;
        let (status, rig_tx) = match reply_rx.recv() {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err("Live rig audio thread did not reply.".into()),
        };
        *self.rig_tx.lock().map_err(|_| "lock poisoned")? = Some(rig_tx);
        self.meters
            .tuner_sample_rate
            .store(status.sample_rate, Ordering::Relaxed);
        *self.status.lock().map_err(|_| "lock poisoned")? = status;
        self.replay_state()?;
        Ok(self.status())
    }

    pub fn stop(&self) {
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
            *status = LiveRigStatus::default();
        }
        self.meters.output_open.store(false, Ordering::Relaxed);
        self.meters.model_loaded.store(false, Ordering::Relaxed);
        self.meters.tuner_sample_rate.store(0, Ordering::Relaxed);
        self.meters.publish_pitch(None);
        self.meters.dsp_cpu_bits.store(0, Ordering::Relaxed);
        self.meters.dsp_cpu_peak_bits.store(0, Ordering::Relaxed);
    }

    pub fn set_params(&self, params: RigParams) -> Result<(), String> {
        self.state.lock().map_err(|_| "lock poisoned")?.params = Some(params);
        self.send(RigCommand::Params(params));
        Ok(())
    }

    /// Parses and builds the model on the calling (command) thread, then hands it to audio.
    pub fn load_model(&self, json: Option<String>) -> Result<(), String> {
        let json = json.map(Arc::new);
        self.state
            .lock()
            .map_err(|_| "lock poisoned")?
            .model_json
            .clone_from(&json);
        let sr = self.status().sample_rate;
        self.install_model(json.as_deref().map(String::as_str), sr)
    }

    pub fn set_ir(&self, samples: Option<Vec<f32>>, sample_rate: f64) -> Result<(), String> {
        let ir = samples.map(|s| (Arc::new(s), sample_rate));
        self.state
            .lock()
            .map_err(|_| "lock poisoned")?
            .ir
            .clone_from(&ir);
        self.install_ir(ir.as_ref().map(|(s, sr)| (s.as_slice(), *sr)))
    }

    /// Switches the input channel without restarting the streams.
    pub fn set_input_channel(&self, channel: u32) {
        self.meters.input_channel.store(channel, Ordering::Relaxed);
    }

    /// Switches the stereo output pair (`0` = Out 1–2, `1` = Out 3–4, ...) without restarting.
    pub fn set_output_pair(&self, pair: u32) {
        self.meters.output_pair.store(pair, Ordering::Relaxed);
    }

    /// Builds the pedal chain on the calling (command) thread, then hands it to audio.
    pub fn set_pedals(&self, specs: Vec<PedalSpec>) -> Result<(), String> {
        self.state
            .lock()
            .map_err(|_| "lock poisoned")?
            .pedals
            .clone_from(&specs);
        self.install_pedals(&specs);
        Ok(())
    }

    pub fn set_output_open(&self, open: bool) {
        self.send(RigCommand::OutputOpen(open));
        self.meters.output_open.store(open, Ordering::Relaxed);
    }

    pub fn set_metronome(&self, config: MetronomeConfig) -> Result<(), String> {
        let sanitized = config.sanitized();
        self.state.lock().map_err(|_| "lock poisoned")?.metronome = sanitized;
        self.send(RigCommand::Metronome(sanitized));
        Ok(())
    }

    /// Enables or disables background raw-DI pitch detection for the tuner.
    pub fn set_tuner_active(&self, active: bool) {
        self.meters.tuner_active.store(active, Ordering::Relaxed);
        if !active {
            self.meters.publish_pitch(None);
        }
    }

    pub fn status(&self) -> LiveRigStatus {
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
        let (params, model, ir, pedals, metronome) = {
            let st = self.state.lock().map_err(|_| "lock poisoned")?;
            (
                st.params,
                st.model_json.clone(),
                st.ir.clone(),
                st.pedals.clone(),
                st.metronome,
            )
        };
        if let Some(p) = params {
            self.send(RigCommand::Params(p));
        }
        self.send(RigCommand::Metronome(metronome));
        self.install_pedals(&pedals);
        let sr = self.status().sample_rate;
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
        let sr = self.status().sample_rate;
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
        let device_sr = f64::from(self.status().sample_rate);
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
        return Err(format!(
            "{in_name} runs at {:.1} kHz but {out_name} runs at {:.1} kHz. Set both to the same rate \
             (Audio MIDI Setup on macOS), or use the same device for input and output.",
            f64::from(sr) / 1000.0,
            f64::from(out_spec.config.sample_rate) / 1000.0
        ));
    }
    let buffer_frames = in_spec
        .effective_buffer_frames
        .max(out_spec.effective_buffer_frames);
    let policy = DriftPolicy::for_buffer(buffer_frames as usize);
    let ring = SampleRing::new((policy.ceiling * 4).max(8192));

    meters.underruns.store(0, Ordering::Relaxed);
    meters.buffer_frames.store(buffer_frames, Ordering::Relaxed);
    meters
        .observed_in_frames
        .store(buffer_frames, Ordering::Relaxed);
    meters
        .cushion_frames
        .store(policy.target as u32, Ordering::Relaxed);
    meters.input_peak_bits.store(0, Ordering::Relaxed);
    meters.output_open.store(false, Ordering::Relaxed);
    meters.input_gate_clamping.store(false, Ordering::Relaxed);
    meters.model_loaded.store(false, Ordering::Relaxed);

    let (rig_tx, rig_rx) = bounded::<RigCommand>(32);
    meters
        .input_channel
        .store(cfg.input_channel, Ordering::Relaxed);
    meters.output_pair.store(cfg.output_pair, Ordering::Relaxed);
    let input_stream = build_input(
        &input,
        &in_spec.config,
        in_spec.sample_format,
        Arc::clone(&ring),
        Arc::clone(meters),
    )?;
    let chain = RigChain::new(sr as f32);
    let output_stream = build_output(
        &output,
        &out_spec.config,
        out_spec.sample_format,
        OutputState {
            ring,
            policy,
            chain,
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
        &in_name,
        &out_name,
        sr,
        buffer_frames,
        in_spec.config.channels,
        out_spec.config.channels,
    );
    let status = LiveRigStatus {
        running: true,
        driver_id: "native".into(),
        input_is_interface: is_guitar_interface_or_modeler(&in_name),
        input_device: Some(in_name),
        output_device: Some(out_name),
        sample_rate: sr,
        buffer_frames,
        input_channels: in_spec.config.channels,
        output_channels: out_spec.config.channels,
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
fn build_input(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    ring: Arc<SampleRing>,
    meters: Arc<Meters>,
) -> Result<Stream, String> {
    macro_rules! typed {
        ($t:ty, $cfg:expr) => {
            build_input_typed::<$t>(device, $cfg, Arc::clone(&ring), Arc::clone(&meters))
        };
    }
    let open = |cfg: &StreamConfig| match format {
        SampleFormat::F32 => typed!(f32, cfg),
        SampleFormat::I32 => typed!(i32, cfg),
        SampleFormat::I16 => typed!(i16, cfg),
        SampleFormat::U16 => typed!(u16, cfg),
        other => Err(format!("Unsupported input sample format: {other:?}")),
    };
    match open(config) {
        Ok(stream) => Ok(stream),
        Err(_) if matches!(config.buffer_size, cpal::BufferSize::Fixed(_)) => {
            let fallback = StreamConfig {
                buffer_size: cpal::BufferSize::Default,
                ..*config
            };
            open(&fallback)
        }
        Err(e) => Err(e),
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
            |err| eprintln!("live rig input stream error: {err}"),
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

impl OutputState {
    pub(super) fn apply_commands(&mut self) {
        while let Ok(cmd) = self.rig_rx.try_recv() {
            match cmd {
                RigCommand::Params(p) => self.chain.set_params(p),
                RigCommand::OutputOpen(open) => self.chain.set_output_open(open),
                RigCommand::Metronome(m) => self.chain.set_metronome(m),
                RigCommand::Model(m) => {
                    self.meters
                        .model_loaded
                        .store(m.is_some(), Ordering::Relaxed);
                    if let Some(old) = self.chain.set_model(m) {
                        retire(&self.garbage_tx, Garbage::Model(old));
                    }
                }
                RigCommand::Ir(ir) => {
                    if let Some(old) = self.chain.set_ir(ir) {
                        retire(&self.garbage_tx, Garbage::Ir(old));
                    }
                }
                RigCommand::Pedals(p) => {
                    if let Some(displaced) = self.chain.set_pedals(p) {
                        retire(&self.garbage_tx, Garbage::Pedals(displaced));
                    }
                }
            }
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
            |err| eprintln!("live rig output stream error: {err}"),
            None,
        )
        .map_err(|e| format!("Could not open the audio output: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
            params: std::collections::HashMap::default(),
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
                params: std::collections::HashMap::default(),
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
