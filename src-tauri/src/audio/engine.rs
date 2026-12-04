use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, Stream, StreamConfig};
use crossbeam_channel::{Receiver, Sender, bounded};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::audio::clock::{now_secs, stream_instant_to_secs};
use crate::audio::devices::{
    is_fractal_device, is_guitar_interface_or_modeler, resolve_stream_spec, select_device,
};
use crate::audio::diagnostics::{
    DetectorTracePoint, DiagnosticRecorder, RhythmDiagnosticConfig, RhythmDiagnosticSummary,
};
use crate::audio::dsp::{
    ChannelSelect, ClickVoice, OnsetDetector, click_tier_for_slot, summarize_latency_ms,
    write_stereo_monitor_frame,
};
use crate::audio::hal::{
    HalLatencyReport, device_nominal_sample_rate, native_driver_name, query_hal_latency,
};
use crate::audio::loopback::LoopbackTestResult;
use crate::audio::pitch::{NativePitchEvent, detect_guitar_pitch};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub name: String,
    pub channels: u16,
    pub is_default: bool,
    pub is_audio_interface: bool,
    pub is_fractal: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceList {
    pub driver_backend: String,
    pub inputs: Vec<AudioDeviceInfo>,
    pub outputs: Vec<AudioDeviceInfo>,
    pub recommended_input: Option<String>,
    pub recommended_output: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStartConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub buffer_frames: u32,
    pub channel_mode: String,
    pub bpm: u32,
    pub threshold: f32,
    pub sound_type: String,
    pub fine_trim_ms: f64,
    #[serde(default)]
    pub click_subdivision: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineParamPatch {
    pub bpm: Option<u32>,
    pub threshold: Option<f32>,
    pub channel_mode: Option<String>,
    pub sound_type: Option<String>,
    pub fine_trim_ms: Option<f64>,
    pub click_subdivision: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeFrameEvent {
    pub rms: f32,
    pub peak: f32,
    pub channel_peaks: [f32; 4],
    pub audio_time: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeAttackEvent {
    pub audio_time: f64,
    pub raw_audio_time: f64,
    pub strength: f32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeStepEvent {
    pub slot_in_bar: u32,
    pub bar_index: u32,
    pub audio_time: f64,
    pub bar_start_time: f64,
    pub bar_duration_sec: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatusSnapshot {
    pub running: bool,
    pub metronome_playing: bool,
    pub channel_mode: String,
    pub fine_trim_ms: f64,
    pub hal: Option<HalLatencyReport>,
}

enum AudioEvent {
    Frame(NativeFrameEvent),
    Attack(NativeAttackEvent),
    Step(NativeStepEvent),
    Pitch(Option<NativePitchEvent>),
    LoopbackEmit(f64),
    LoopbackArrive(f64),
    DiagAudio(Vec<[f32; 4]>),
    DiagTrace(DetectorTracePoint),
}

struct SharedParams {
    metronome_playing: AtomicBool,
    bpm: AtomicU32,
    threshold_milli: AtomicU32,
    channel_mode_code: AtomicU8, // 0=auto, 1=ch1-2, 2=ch3-4, 3=ch1, 4=ch2, 5=ch3, 6=ch4
    sound_kind: AtomicU8,        // 0=wood, 1=synth, 2=bell
    click_subdivision_code: AtomicU8, // 0=1/2, 1=1/4, 2=1/8, 3=1/16
    fine_trim_micros: AtomicI32,
    min_debounce_ms: AtomicU32,
    loopback_trigger_seq: AtomicU32,
    loopback_active: AtomicBool,
    diag_recording: AtomicBool,
    /// Extra hardware latency (`input_dev` + `input_stream`) in microseconds for capture timestamping.
    input_hw_latency_us: AtomicU64,
    /// Extra hardware latency (`output_dev` + `output_stream`) in microseconds for playback timestamping.
    output_hw_latency_us: AtomicU64,
}

impl SharedParams {
    const fn new() -> Self {
        Self {
            metronome_playing: AtomicBool::new(false),
            bpm: AtomicU32::new(135),
            threshold_milli: AtomicU32::new(45),
            channel_mode_code: AtomicU8::new(0), // Default Auto (works on any 1–8ch interface/modeler)
            sound_kind: AtomicU8::new(0),
            click_subdivision_code: AtomicU8::new(1), // Default 1/4 quarter notes
            fine_trim_micros: AtomicI32::new(0),
            min_debounce_ms: AtomicU32::new(45),
            loopback_trigger_seq: AtomicU32::new(0),
            loopback_active: AtomicBool::new(false),
            diag_recording: AtomicBool::new(false),
            input_hw_latency_us: AtomicU64::new(0),
            output_hw_latency_us: AtomicU64::new(0),
        }
    }

    fn channel_select(&self) -> ChannelSelect {
        match self.channel_mode_code.load(Ordering::Relaxed) {
            1 => ChannelSelect::Ch12,
            2 => ChannelSelect::Ch34,
            3 => ChannelSelect::Single(0),
            4 => ChannelSelect::Single(1),
            5 => ChannelSelect::Single(2),
            6 => ChannelSelect::Single(3),
            7 => ChannelSelect::Ch56,
            8 => ChannelSelect::Ch78,
            9 => ChannelSelect::Single(4),
            10 => ChannelSelect::Single(5),
            11 => ChannelSelect::Single(6),
            12 => ChannelSelect::Single(7),
            _ => ChannelSelect::Auto,
        }
    }

    fn set_channel_mode_str(&self, mode: &str) {
        let code = match mode {
            "ch1-2" => 1,
            "ch3-4" => 2,
            "ch1" => 3,
            "ch2" => 4,
            "ch3" => 5,
            "ch4" => 6,
            "ch5-6" => 7,
            "ch7-8" => 8,
            "ch5" => 9,
            "ch6" => 10,
            "ch7" => 11,
            "ch8" => 12,
            _ => 0,
        };
        self.channel_mode_code.store(code, Ordering::Relaxed);
    }

    fn set_sound_str(&self, sound: &str) {
        let code = match sound {
            "synth" => 1,
            "cowbell" => 2,
            _ => 0,
        };
        self.sound_kind.store(code, Ordering::Relaxed);
    }

    fn set_click_subdivision_str(&self, sub: &str) {
        let code = match sub {
            "1/2" => 0,
            "1/8" => 2,
            "1/16" => 3,
            _ => 1, // "1/4"
        };
        self.click_subdivision_code.store(code, Ordering::Relaxed);
    }
}

fn compute_debounce_ms(bpm: u32) -> u32 {
    let sixteenth_ms = 60_000.0 / f64::from(bpm.max(30)) / 4.0;
    (sixteenth_ms * 0.50).clamp(28.0, 75.0).round() as u32
}

struct RunningStreams {
    _input: Stream,
    _output: Stream,
    stop_dispatcher: Arc<AtomicBool>,
}

struct ActiveMeta {
    hal: HalLatencyReport,
    channel_mode: String,
}

enum StreamCommand {
    Start {
        app: AppHandle,
        cfg: Box<EngineStartConfig>,
        reply: Sender<Result<EngineStatusSnapshot, String>>,
    },
    Stop {
        reply: Sender<()>,
    },
}

struct LoopbackState {
    emitted: Vec<f64>,
    arrivals: Vec<f64>,
}

/// Thread-safe handle to the dual-stream CoreAudio engine (streams live on a dedicated owner thread).
pub struct CoreAudioEngine {
    params: Arc<SharedParams>,
    meta: Arc<Mutex<Option<ActiveMeta>>>,
    loopback: Arc<Mutex<LoopbackState>>,
    diagnostics: Arc<Mutex<DiagnosticRecorder>>,
    cmd_tx: Sender<StreamCommand>,
}

impl CoreAudioEngine {
    pub fn new() -> Self {
        let params = Arc::new(SharedParams::new());
        let meta = Arc::new(Mutex::new(None));
        let loopback = Arc::new(Mutex::new(LoopbackState {
            emitted: Vec::new(),
            arrivals: Vec::new(),
        }));
        let diagnostics = Arc::new(Mutex::new(DiagnosticRecorder::new()));
        let (cmd_tx, cmd_rx) = bounded::<StreamCommand>(16);

        let thread_params = Arc::clone(&params);
        let thread_meta = Arc::clone(&meta);
        let thread_loopback = Arc::clone(&loopback);
        let thread_diag = Arc::clone(&diagnostics);

        thread::spawn(move || {
            let mut active_streams: Option<RunningStreams> = None;
            while let Ok(cmd) = cmd_rx.recv() {
                match cmd {
                    StreamCommand::Stop { reply } => {
                        if let Some(running) = active_streams.take() {
                            running.stop_dispatcher.store(true, Ordering::Relaxed);
                        }
                        if let Ok(mut guard) = thread_meta.lock() {
                            *guard = None;
                        }
                        let _ = reply.send(());
                    }
                    StreamCommand::Start { app, cfg, reply } => {
                        if let Some(running) = active_streams.take() {
                            running.stop_dispatcher.store(true, Ordering::Relaxed);
                        }
                        match open_streams(
                            app,
                            *cfg,
                            &thread_params,
                            &thread_loopback,
                            &thread_diag,
                        ) {
                            Ok((streams, active_meta, snapshot)) => {
                                active_streams = Some(streams);
                                if let Ok(mut guard) = thread_meta.lock() {
                                    *guard = Some(active_meta);
                                }
                                let _ = reply.send(Ok(snapshot));
                            }
                            Err(err) => {
                                if let Ok(mut guard) = thread_meta.lock() {
                                    *guard = None;
                                }
                                let _ = reply.send(Err(err));
                            }
                        }
                    }
                }
            }
        });

        Self {
            params,
            meta,
            loopback,
            diagnostics,
            cmd_tx,
        }
    }

    pub fn list_devices() -> AudioDeviceList {
        let host = cpal::default_host();
        let default_in = host
            .default_input_device()
            .and_then(|d| d.description().ok().map(|desc| desc.name().to_string()));
        let default_out = host
            .default_output_device()
            .and_then(|d| d.description().ok().map(|desc| desc.name().to_string()));

        let mut inputs = Vec::new();
        if let Ok(devs) = host.input_devices() {
            for dev in devs {
                if let Ok(desc) = dev.description() {
                    let name = desc.name().to_string();
                    let channels = dev.default_input_config().map_or(1, |c| c.channels());
                    let is_fractal = is_fractal_device(&name);
                    let is_audio_interface = is_guitar_interface_or_modeler(&name);
                    inputs.push(AudioDeviceInfo {
                        is_default: default_in.as_deref() == Some(name.as_str()),
                        is_audio_interface,
                        is_fractal,
                        name,
                        channels,
                    });
                }
            }
        }

        let mut outputs = Vec::new();
        if let Ok(devs) = host.output_devices() {
            for dev in devs {
                if let Ok(desc) = dev.description() {
                    let name = desc.name().to_string();
                    let channels = dev.default_output_config().map_or(2, |c| c.channels());
                    let is_fractal = is_fractal_device(&name);
                    let is_audio_interface = is_guitar_interface_or_modeler(&name);
                    outputs.push(AudioDeviceInfo {
                        is_default: default_out.as_deref() == Some(name.as_str()),
                        is_audio_interface,
                        is_fractal,
                        name,
                        channels,
                    });
                }
            }
        }

        let recommended_input = inputs
            .iter()
            .find(|d| d.is_audio_interface)
            .or_else(|| inputs.iter().find(|d| d.is_default))
            .or_else(|| inputs.first())
            .map(|d| d.name.clone());

        let recommended_output = outputs
            .iter()
            .find(|d| d.is_audio_interface)
            .or_else(|| outputs.iter().find(|d| d.is_default))
            .or_else(|| outputs.first())
            .map(|d| d.name.clone());

        AudioDeviceList {
            driver_backend: native_driver_name().to_string(),
            inputs,
            outputs,
            recommended_input,
            recommended_output,
        }
    }

    pub fn start(
        &self,
        app: AppHandle,
        cfg: EngineStartConfig,
    ) -> Result<EngineStatusSnapshot, String> {
        let (reply_tx, reply_rx) = bounded(1);
        self.cmd_tx
            .send(StreamCommand::Start {
                app,
                cfg: Box::new(cfg),
                reply: reply_tx,
            })
            .map_err(|_| "Audio owner thread is unavailable.".to_string())?;
        reply_rx
            .recv()
            .map_err(|_| "Audio engine failed to reply.".to_string())?
    }

    pub fn stop(&self) {
        self.params
            .metronome_playing
            .store(false, Ordering::Relaxed);
        self.params.loopback_active.store(false, Ordering::Relaxed);
        self.params.diag_recording.store(false, Ordering::Relaxed);
        let (reply_tx, reply_rx) = bounded(1);
        if self
            .cmd_tx
            .send(StreamCommand::Stop { reply: reply_tx })
            .is_ok()
        {
            let _ = reply_rx.recv_timeout(Duration::from_secs(2));
        }
    }

    pub fn start_diagnostics(&self, pattern_id: String, max_secs: f64) -> Result<(), String> {
        let (hal, channel_mode) = {
            let guard = self
                .meta
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(ref running) = *guard else {
                return Err("Start the native audio engine before capturing diagnostics.".into());
            };
            (running.hal.clone(), running.channel_mode.clone())
        };
        let cfg = RhythmDiagnosticConfig {
            sample_rate: hal.sample_rate,
            bpm: self.params.bpm.load(Ordering::Relaxed),
            threshold: self.params.threshold_milli.load(Ordering::Relaxed) as f32 / 1000.0,
            channel_mode,
            fine_trim_ms: f64::from(self.params.fine_trim_micros.load(Ordering::Relaxed)) / 1000.0,
            min_debounce_ms: self.params.min_debounce_ms.load(Ordering::Relaxed),
            pattern_id,
            hal: Some(hal),
        };
        {
            let mut rec = self
                .diagnostics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rec.start(cfg, max_secs);
        }
        self.params.diag_recording.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn stop_diagnostics(&self, out_dir: &Path) -> Result<RhythmDiagnosticSummary, String> {
        self.params.diag_recording.store(false, Ordering::Relaxed);
        // Let any in-flight channel packets drain into the recorder before flushing
        thread::sleep(Duration::from_millis(60));
        let mut rec = self
            .diagnostics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rec.stop_and_save(out_dir)
    }

    pub fn set_metronome_playing(&self, playing: bool) {
        self.params
            .metronome_playing
            .store(playing, Ordering::Relaxed);
    }

    pub fn update_params(&self, patch: EngineParamPatch) {
        if let Some(bpm) = patch.bpm {
            let clamped = bpm.clamp(30, 300);
            self.params.bpm.store(clamped, Ordering::Relaxed);
            self.params
                .min_debounce_ms
                .store(compute_debounce_ms(clamped), Ordering::Relaxed);
        }
        if let Some(threshold) = patch.threshold {
            self.params.threshold_milli.store(
                (threshold.clamp(0.005, 0.30) * 1000.0).round() as u32,
                Ordering::Relaxed,
            );
        }
        if let Some(ref mode) = patch.channel_mode {
            self.params.set_channel_mode_str(mode);
            if let Ok(mut guard) = self.meta.lock()
                && let Some(ref mut running) = *guard
            {
                running.channel_mode.clone_from(mode);
            }
        }
        if let Some(ref sound) = patch.sound_type {
            self.params.set_sound_str(sound);
        }
        if let Some(ref sub) = patch.click_subdivision {
            self.params.set_click_subdivision_str(sub);
        }
        if let Some(trim_ms) = patch.fine_trim_ms {
            self.params.fine_trim_micros.store(
                (trim_ms.clamp(-100.0, 100.0) * 1000.0).round() as i32,
                Ordering::Relaxed,
            );
        }
    }

    pub fn status(&self) -> EngineStatusSnapshot {
        let guard = self
            .meta
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_ref().map_or_else(
            || EngineStatusSnapshot {
                running: false,
                metronome_playing: false,
                channel_mode: "auto".into(),
                fine_trim_ms: f64::from(self.params.fine_trim_micros.load(Ordering::Relaxed))
                    / 1000.0,
                hal: None,
            },
            |r| EngineStatusSnapshot {
                running: true,
                metronome_playing: self.params.metronome_playing.load(Ordering::Relaxed),
                channel_mode: r.channel_mode.clone(),
                fine_trim_ms: f64::from(self.params.fine_trim_micros.load(Ordering::Relaxed))
                    / 1000.0,
                hal: Some(r.hal.clone()),
            },
        )
    }

    /// Fires 5 crisp hardware impulse pings and measures exact physical round-trip latency + jitter.
    pub fn run_loopback_test(&self) -> Result<LoopbackTestResult, String> {
        let hal_rtt = {
            let guard = self
                .meta
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(ref running) = *guard else {
                return Err(
                    "Start the native audio engine first before running the latency test.".into(),
                );
            };
            running.hal.round_trip_hardware_ms
        };

        let was_playing = self.params.metronome_playing.swap(false, Ordering::Relaxed);
        {
            let mut lb = self
                .loopback
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lb.emitted.clear();
            lb.arrivals.clear();
        }
        self.params.loopback_active.store(true, Ordering::Relaxed);

        // Emit 5 sharp pings spaced 280ms apart
        for _ in 0..5 {
            self.params
                .loopback_trigger_seq
                .fetch_add(1, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(280));
        }
        thread::sleep(Duration::from_millis(120));

        self.params.loopback_active.store(false, Ordering::Relaxed);
        if was_playing {
            self.params.metronome_playing.store(true, Ordering::Relaxed);
        }

        let (emitted, arrivals) = {
            let lb = self
                .loopback
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (lb.emitted.clone(), lb.arrivals.clone())
        };

        let mut residual_pings_ms = Vec::new();
        for &t_emit in &emitted {
            // Find the first returning spike within [-15ms .. +140ms] of the hardware-compensated emit time
            if let Some(&t_arr) = arrivals
                .iter()
                .find(|&&a| a >= t_emit - 0.015 && a <= t_emit + 0.140)
            {
                let diff_ms = ((t_arr - t_emit) * 1000.0 * 100.0).round() / 100.0;
                residual_pings_ms.push(diff_ms);
            }
        }

        if residual_pings_ms.is_empty() {
            return Ok(LoopbackTestResult {
                success: false,
                message: "No returning ping detected. Hold your guitar pickups near your speaker/headphones (or patch a loopback on your audio interface) and lower the Pick Gate slightly.".into(),
                pings_ms: vec![],
                median_rtt_ms: hal_rtt,
                jitter_ms: 0.0,
                hal_reported_rtt_ms: hal_rtt,
                residual_trim_ms: 0.0,
            });
        }

        let (median_residual_ms, jitter_ms) = summarize_latency_ms(&residual_pings_ms);
        let total_measured_rtt = ((hal_rtt + median_residual_ms) * 100.0).round() / 100.0;

        Ok(LoopbackTestResult {
            success: true,
            message: format!(
                "Captured {}/5 loopback pings · Residual after {} driver compensation: {:+.2} ms (jitter {:.2} ms).",
                residual_pings_ms.len(),
                native_driver_name(),
                median_residual_ms,
                jitter_ms
            ),
            pings_ms: residual_pings_ms,
            median_rtt_ms: total_measured_rtt,
            jitter_ms,
            hal_reported_rtt_ms: hal_rtt,
            residual_trim_ms: median_residual_ms,
        })
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Sequential audio device discovery, config negotiation, and dual-stream startup"
)]
fn open_streams(
    app: AppHandle,
    cfg: EngineStartConfig,
    params: &Arc<SharedParams>,
    loopback: &Arc<Mutex<LoopbackState>>,
    diagnostics: &Arc<Mutex<DiagnosticRecorder>>,
) -> Result<(RunningStreams, ActiveMeta, EngineStatusSnapshot), String> {
    let host = cpal::default_host();
    let input_device = select_device(
        host.input_devices().map_err(|e| e.to_string())?,
        cfg.input_device.as_deref(),
        host.default_input_device(),
    )
    .ok_or_else(|| format!("No {} audio input device found.", native_driver_name()))?;

    let output_device = select_device(
        host.output_devices().map_err(|e| e.to_string())?,
        cfg.output_device.as_deref(),
        host.default_output_device(),
    )
    .ok_or_else(|| format!("No {} audio output device found.", native_driver_name()))?;

    let in_name = input_device
        .description()
        .map_or_else(|_| "Input".into(), |d| d.name().to_string());
    let out_name = output_device
        .description()
        .map_or_else(|_| "Output".into(), |d| d.name().to_string());

    let mut in_spec = resolve_stream_spec(&input_device, true, cfg.buffer_frames)?;
    let mut out_spec = resolve_stream_spec(&output_device, false, cfg.buffer_frames)?;
    // Open at the interface's current clock; another rate makes CoreAudio re-clock it system-wide.
    if let Some(rate) = device_nominal_sample_rate(&in_name) {
        in_spec.config.sample_rate = rate;
    }
    if let Some(rate) = device_nominal_sample_rate(&out_name) {
        out_spec.config.sample_rate = rate;
    }

    let sample_rate = in_spec.config.sample_rate.max(out_spec.config.sample_rate);
    let buffer_frames = in_spec
        .effective_buffer_frames
        .max(out_spec.effective_buffer_frames);
    let in_channels = in_spec.config.channels;
    let out_channels = out_spec.config.channels;

    // Always start new streams with metronome & loopback disarmed so stale state from a previous
    // tab or device restart can never play a ghost or overlapping click.
    params.metronome_playing.store(false, Ordering::Relaxed);
    params.loopback_active.store(false, Ordering::Relaxed);
    params.bpm.store(cfg.bpm.clamp(30, 300), Ordering::Relaxed);
    params
        .min_debounce_ms
        .store(compute_debounce_ms(cfg.bpm), Ordering::Relaxed);
    params.threshold_milli.store(
        (cfg.threshold.clamp(0.005, 0.30) * 1000.0).round() as u32,
        Ordering::Relaxed,
    );
    params.set_channel_mode_str(&cfg.channel_mode);
    params.set_sound_str(&cfg.sound_type);
    if let Some(ref sub) = cfg.click_subdivision {
        params.set_click_subdivision_str(sub);
    }
    params.fine_trim_micros.store(
        (cfg.fine_trim_ms * 1000.0).round() as i32,
        Ordering::Relaxed,
    );

    let (tx, rx): (Sender<AudioEvent>, Receiver<AudioEvent>) = bounded(2048);

    let input_stream = open_input_stream_with_fallback(
        &input_device,
        &in_spec.config,
        in_spec.sample_format,
        Arc::clone(params),
        tx.clone(),
    )?;
    let output_stream = open_output_stream_with_fallback(
        &output_device,
        &out_spec.config,
        out_spec.sample_format,
        Arc::clone(params),
        tx,
    )?;

    input_stream
        .play()
        .map_err(|e| format!("Failed to start input stream: {e}"))?;
    output_stream
        .play()
        .map_err(|e| format!("Failed to start output stream: {e}"))?;

    let hal = query_hal_latency(
        &in_name,
        &out_name,
        sample_rate,
        buffer_frames,
        in_channels,
        out_channels,
    );

    let sr_f64 = f64::from(sample_rate);
    let in_hw_us = ((f64::from(hal.input_device_latency_frames + hal.input_stream_latency_frames)
        / sr_f64)
        * 1_000_000.0)
        .round() as u64;
    let out_hw_us =
        ((f64::from(hal.output_device_latency_frames + hal.output_stream_latency_frames) / sr_f64)
            * 1_000_000.0)
            .round() as u64;
    params
        .input_hw_latency_us
        .store(in_hw_us, Ordering::Relaxed);
    params
        .output_hw_latency_us
        .store(out_hw_us, Ordering::Relaxed);

    let stop_dispatcher = Arc::new(AtomicBool::new(false));
    spawn_event_dispatcher(
        app,
        rx,
        Arc::clone(&stop_dispatcher),
        Arc::clone(loopback),
        Arc::clone(diagnostics),
    );

    let snapshot = EngineStatusSnapshot {
        running: true,
        metronome_playing: params.metronome_playing.load(Ordering::Relaxed),
        channel_mode: cfg.channel_mode.clone(),
        fine_trim_ms: cfg.fine_trim_ms,
        hal: Some(hal.clone()),
    };

    Ok((
        RunningStreams {
            _input: input_stream,
            _output: output_stream,
            stop_dispatcher,
        },
        ActiveMeta {
            hal,
            channel_mode: cfg.channel_mode,
        },
        snapshot,
    ))
}

fn open_input_stream_with_fallback(
    device: &cpal::Device,
    config: &StreamConfig,
    sample_format: SampleFormat,
    params: Arc<SharedParams>,
    tx: Sender<AudioEvent>,
) -> Result<Stream, String> {
    match build_input_stream_for_format(
        device,
        config,
        sample_format,
        Arc::clone(&params),
        tx.clone(),
    ) {
        Ok(stream) => Ok(stream),
        Err(first_err) if matches!(config.buffer_size, BufferSize::Fixed(_)) => {
            // Windows WASAPI shared mode & some Linux ALSA backends reject fixed buffer sizes; retry Default
            let fallback_cfg = StreamConfig {
                buffer_size: BufferSize::Default,
                ..*config
            };
            build_input_stream_for_format(device, &fallback_cfg, sample_format, params, tx)
                .map_err(|e| format!("{first_err} (fallback Default buffer also failed: {e})"))
        }
        Err(err) => Err(err),
    }
}

fn open_output_stream_with_fallback(
    device: &cpal::Device,
    config: &StreamConfig,
    sample_format: SampleFormat,
    params: Arc<SharedParams>,
    tx: Sender<AudioEvent>,
) -> Result<Stream, String> {
    match build_output_stream_for_format(
        device,
        config,
        sample_format,
        Arc::clone(&params),
        tx.clone(),
    ) {
        Ok(stream) => Ok(stream),
        Err(first_err) if matches!(config.buffer_size, BufferSize::Fixed(_)) => {
            let fallback_cfg = StreamConfig {
                buffer_size: BufferSize::Default,
                ..*config
            };
            build_output_stream_for_format(device, &fallback_cfg, sample_format, params, tx)
                .map_err(|e| format!("{first_err} (fallback Default buffer also failed: {e})"))
        }
        Err(err) => Err(err),
    }
}

fn build_input_stream_for_format(
    device: &cpal::Device,
    config: &StreamConfig,
    sample_format: SampleFormat,
    params: Arc<SharedParams>,
    tx: Sender<AudioEvent>,
) -> Result<Stream, String> {
    match sample_format {
        SampleFormat::F32 => build_input_stream_typed::<f32>(device, config, params, tx),
        SampleFormat::I32 => build_input_stream_typed::<i32>(device, config, params, tx),
        SampleFormat::I16 => build_input_stream_typed::<i16>(device, config, params, tx),
        SampleFormat::U16 => build_input_stream_typed::<u16>(device, config, params, tx),
        other => Err(format!("Unsupported input sample format: {other:?}")),
    }
}

fn build_output_stream_for_format(
    device: &cpal::Device,
    config: &StreamConfig,
    sample_format: SampleFormat,
    params: Arc<SharedParams>,
    tx: Sender<AudioEvent>,
) -> Result<Stream, String> {
    match sample_format {
        SampleFormat::F32 => build_output_stream_typed::<f32>(device, config, params, tx),
        SampleFormat::I32 => build_output_stream_typed::<i32>(device, config, params, tx),
        SampleFormat::I16 => build_output_stream_typed::<i16>(device, config, params, tx),
        SampleFormat::U16 => build_output_stream_typed::<u16>(device, config, params, tx),
        other => Err(format!("Unsupported output sample format: {other:?}")),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Real-time audio input callback keeps onset, pitch, and diagnostics state together to avoid extra indirection"
)]
fn build_input_stream_typed<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    params: Arc<SharedParams>,
    tx: Sender<AudioEvent>,
) -> Result<Stream, String>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = config.channels.max(1) as usize;
    let sr = f64::from(config.sample_rate.max(8000));
    let mut detector = OnsetDetector::new(sr);
    let mut acc_sum_sq: f64 = 0.0;
    let mut acc_peak: f32 = 0.0;
    let mut ch_peaks = [0.0_f32; 4];
    let mut acc_samples: u32 = 0;
    let frame_emit_interval = ((sr / 75.0).round() as u32).max(1); // ~75Hz smooth waveform stream
    // Dedicated ring buffer for decimated 8 kHz YIN pitch tracking (100Hz hop, 80ms window, off audio thread).
    // 80ms spans >2.4 full periods down to 30 Hz (7-string B1, 8-string F#1 / Drop E1, 5-string bass)
    // while decimation keeps YIN O(N^2) cost tiny. Sticky RMS-winning channel avoids stereo phase corruption.
    let pitch_win: usize = ((sr * 0.080).round() as usize).clamp(3072, 8192);
    let mut pitch_ring = vec![0.0_f32; pitch_win];
    let mut pitch_pos: usize = 0;
    let mut pitch_hop: usize = 0;
    let pitch_hop_size: usize = ((sr / 100.0).round() as usize).max(1);
    let mut pitch_ch_energy = vec![0.0_f64; channels];
    let mut pitch_ch_samples: u32 = 0;
    let pitch_ch_eval_interval = ((sr / 40.0).round() as u32).max(1);
    let mut sticky_pitch_ch: usize = 0;
    let (pitch_tx, pitch_rx) = bounded::<Vec<f32>>(4);
    let pitch_event_tx = tx.clone();
    thread::spawn(move || {
        let mut last_had_pitch = false;
        while let Ok(buf) = pitch_rx.recv() {
            let detected = detect_guitar_pitch(&buf, sr, 0.0025);
            if detected.is_some() || last_had_pitch {
                last_had_pitch = detected.is_some();
                let _ = pitch_event_tx.try_send(AudioEvent::Pitch(detected));
            }
        }
    });

    let mut frame_f32 = vec![0.0_f32; channels];
    let mut diag_audio_buf: Vec<[f32; 4]> = Vec::with_capacity(256);
    let mut diag_trace_acc: u32 = 0;
    let mut diag_sel_peak: f32 = 0.0;
    let mut diag_ch_peaks = [0.0_f32; 4];
    let mut diag_max_fast: f32 = 0.0;
    let diag_trace_interval = ((sr / 200.0).round() as u32).max(1);

    device
        .build_input_stream(
            *config,
            move |data: &[T], info: &cpal::InputCallbackInfo| {
                let cb_now = now_secs();
                let ts = info.timestamp();
                let capture_start = stream_instant_to_secs(ts.capture, ts.callback, cb_now);
                let hw_in_sec =
                    params.input_hw_latency_us.load(Ordering::Relaxed) as f64 / 1_000_000.0;
                let fine_trim_sec =
                    f64::from(params.fine_trim_micros.load(Ordering::Relaxed)) / 1_000_000.0;

                let channel_sel = params.channel_select();
                let is_loopback = params.loopback_active.load(Ordering::Relaxed);
                let is_diag = params.diag_recording.load(Ordering::Relaxed);
                let threshold = if is_loopback {
                    (params.threshold_milli.load(Ordering::Relaxed) as f32 / 1000.0).min(0.018)
                } else {
                    params.threshold_milli.load(Ordering::Relaxed) as f32 / 1000.0
                };
                let debounce_sec = if is_loopback {
                    0.15
                } else {
                    f64::from(params.min_debounce_ms.load(Ordering::Relaxed)) / 1000.0
                };

                for (frame_idx, raw_frame) in data.chunks_exact(channels).enumerate() {
                    for (ch, &raw_sample) in raw_frame.iter().enumerate() {
                        let val: f32 = raw_sample.to_sample::<f32>();
                        frame_f32[ch] = val;
                        pitch_ch_energy[ch] += f64::from(val) * f64::from(val);
                        if ch < 4 {
                            let a = val.abs();
                            if a > ch_peaks[ch] {
                                ch_peaks[ch] = a;
                            }
                            if is_diag && a > diag_ch_peaks[ch] {
                                diag_ch_peaks[ch] = a;
                            }
                        }
                    }

                    pitch_ch_samples += 1;
                    if pitch_ch_samples >= pitch_ch_eval_interval {
                        let (lo_ch, hi_ch) = match channel_sel {
                            ChannelSelect::Single(idx) if idx < channels => (idx, idx),
                            ChannelSelect::Ch12 if channels >= 2 => (0, 1),
                            ChannelSelect::Ch34 if channels >= 3 => (2, (channels - 1).min(3)),
                            ChannelSelect::Ch56 if channels >= 5 => (4, (channels - 1).min(5)),
                            ChannelSelect::Ch78 if channels >= 7 => (6, (channels - 1).min(7)),
                            _ => (0, channels.saturating_sub(1)),
                        };
                        if sticky_pitch_ch < lo_ch || sticky_pitch_ch > hi_ch {
                            sticky_pitch_ch = lo_ch;
                        }
                        let mut best_ch = sticky_pitch_ch;
                        let mut best_e = pitch_ch_energy[sticky_pitch_ch] * 1.18; // hysteresis prevents stereo chatter
                        for (ch, &energy) in pitch_ch_energy
                            .iter()
                            .enumerate()
                            .take(hi_ch + 1)
                            .skip(lo_ch)
                        {
                            if energy > best_e {
                                best_e = energy;
                                best_ch = ch;
                            }
                        }
                        sticky_pitch_ch = best_ch;
                        pitch_ch_energy.fill(0.0);
                        pitch_ch_samples = 0;
                    }

                    let s = channel_sel.extract(&frame_f32);
                    let pitch_sample = match channel_sel {
                        ChannelSelect::Single(idx) if idx < channels => frame_f32[idx],
                        _ => frame_f32.get(sticky_pitch_ch).copied().unwrap_or(s),
                    };
                    pitch_ring[pitch_pos] = pitch_sample;
                    pitch_pos = (pitch_pos + 1) % pitch_win;
                    pitch_hop += 1;
                    if pitch_hop >= pitch_hop_size {
                        pitch_hop = 0;
                        if !pitch_tx.is_full() {
                            let mut linear = Vec::with_capacity(pitch_win);
                            linear.extend_from_slice(&pitch_ring[pitch_pos..]);
                            linear.extend_from_slice(&pitch_ring[..pitch_pos]);
                            let _ = pitch_tx.try_send(linear);
                        }
                    }

                    let abs_s = s.abs();
                    acc_sum_sq += f64::from(s) * f64::from(s);
                    if abs_s > acc_peak {
                        acc_peak = abs_s;
                    }
                    acc_samples += 1;

                    if let Some(strength) = detector.process_sample(s, threshold, debounce_sec) {
                        // Exact physical ADC capture time on monotonic clock
                        let physical_capture = capture_start + (frame_idx as f64 / sr) - hw_in_sec;
                        if is_loopback {
                            let _ = tx.try_send(AudioEvent::LoopbackArrive(physical_capture));
                        } else {
                            let _ = tx.try_send(AudioEvent::Attack(NativeAttackEvent {
                                audio_time: physical_capture - fine_trim_sec,
                                raw_audio_time: physical_capture,
                                strength,
                            }));
                        }
                    }

                    if is_diag {
                        let c0 = frame_f32.first().copied().unwrap_or(0.0);
                        let c1 = frame_f32.get(1).copied().unwrap_or(0.0);
                        let c2 = frame_f32.get(2).copied().unwrap_or(0.0);
                        let c3 = frame_f32.get(3).copied().unwrap_or(0.0);
                        diag_audio_buf.push([c0, c1, c2, c3]);
                        if diag_audio_buf.len() >= 256 {
                            let chunk =
                                std::mem::replace(&mut diag_audio_buf, Vec::with_capacity(256));
                            let _ = tx.try_send(AudioEvent::DiagAudio(chunk));
                        }
                        if abs_s > diag_sel_peak {
                            diag_sel_peak = abs_s;
                        }
                        let (fe, se, armed) = detector.telemetry();
                        if fe > diag_max_fast {
                            diag_max_fast = fe;
                        }
                        diag_trace_acc += 1;
                        if diag_trace_acc >= diag_trace_interval {
                            let physical_t = capture_start + (frame_idx as f64 / sr) - hw_in_sec;
                            let ratio = if se > 1e-6 { diag_max_fast / se } else { 0.0 };
                            let _ = tx.try_send(AudioEvent::DiagTrace(DetectorTracePoint {
                                audio_time: physical_t - fine_trim_sec,
                                selected_peak: diag_sel_peak,
                                channel_peaks: diag_ch_peaks,
                                fast_env: diag_max_fast,
                                slow_env: se,
                                ratio,
                                armed,
                                threshold,
                            }));
                            diag_trace_acc = 0;
                            diag_sel_peak = 0.0;
                            diag_ch_peaks = [0.0; 4];
                            diag_max_fast = 0.0;
                        }
                    } else if !diag_audio_buf.is_empty() {
                        diag_audio_buf.clear();
                        diag_trace_acc = 0;
                        diag_sel_peak = 0.0;
                        diag_ch_peaks = [0.0; 4];
                        diag_max_fast = 0.0;
                    }

                    if acc_samples >= frame_emit_interval {
                        let rms = (acc_sum_sq / f64::from(acc_samples)).sqrt() as f32;
                        let physical_t = capture_start + (frame_idx as f64 / sr) - hw_in_sec;
                        let _ = tx.try_send(AudioEvent::Frame(NativeFrameEvent {
                            rms,
                            peak: acc_peak,
                            channel_peaks: ch_peaks,
                            audio_time: physical_t - fine_trim_sec,
                        }));
                        acc_sum_sq = 0.0;
                        acc_peak = 0.0;
                        ch_peaks = [0.0; 4];
                        acc_samples = 0;
                    }
                }
            },
            |err| eprintln!("Native audio input stream error: {err}"),
            None,
        )
        .map_err(|e| format!("Failed to open input stream: {e}"))
}

fn build_output_stream_typed<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    params: Arc<SharedParams>,
    tx: Sender<AudioEvent>,
) -> Result<Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = config.channels.max(1) as usize;
    let sr = f64::from(config.sample_rate);
    let sr_f32 = config.sample_rate as f32;

    let mut click_voice = ClickVoice::new();
    let mut was_playing = false;
    let mut samples_until_next_slot: f64 = 0.0;
    let mut slot_in_bar: u32 = 0;
    let mut bar_index: u32 = 0;
    let mut bar_start_time: f64 = 0.0;
    let mut last_bpm: f64 = 0.0;
    let mut last_ping_seq: u32 = params.loopback_trigger_seq.load(Ordering::Relaxed);

    device
        .build_output_stream(
            *config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                let cb_now = now_secs();
                let ts = info.timestamp();
                let playback_start = stream_instant_to_secs(ts.playback, ts.callback, cb_now);
                let hw_out_sec =
                    params.output_hw_latency_us.load(Ordering::Relaxed) as f64 / 1_000_000.0;

                let playing = params.metronome_playing.load(Ordering::Relaxed);
                let bpm = f64::from(params.bpm.load(Ordering::Relaxed).max(30));
                let sound_kind = params.sound_kind.load(Ordering::Relaxed);
                let click_sub_code = params.click_subdivision_code.load(Ordering::Relaxed);
                let samples_per_slot = (60.0 / bpm / 4.0) * sr; // 16th-note grid
                let bar_dur_sec = (60.0 / bpm) * 4.0;

                // Check for loopback ping request
                let ping_seq = params.loopback_trigger_seq.load(Ordering::Relaxed);
                let mut fire_ping_at_start = if ping_seq == last_ping_seq {
                    false
                } else {
                    last_ping_seq = ping_seq;
                    true
                };

                if playing && !was_playing {
                    samples_until_next_slot = 0.0;
                    slot_in_bar = 0;
                    bar_index = 0;
                }
                was_playing = playing;

                for (frame_idx, frame) in data.chunks_exact_mut(channels).enumerate() {
                    if fire_ping_at_start && frame_idx == 0 {
                        click_voice.trigger_loopback_ping(sr_f32);
                        let physical_emit = playback_start + hw_out_sec;
                        let _ = tx.try_send(AudioEvent::LoopbackEmit(physical_emit));
                        fire_ping_at_start = false;
                    }

                    if playing {
                        if samples_until_next_slot <= 0.0 {
                            let exact_audio_time =
                                playback_start + (frame_idx as f64 / sr) + hw_out_sec;
                            if slot_in_bar == 0 {
                                bar_start_time = exact_audio_time;
                                last_bpm = bpm;
                            } else if (bpm - last_bpm).abs() > 0.1 {
                                bar_start_time = exact_audio_time
                                    - f64::from(slot_in_bar) * (bar_dur_sec / 16.0);
                                last_bpm = bpm;
                            }
                            if let Some(tier) = click_tier_for_slot(slot_in_bar, click_sub_code) {
                                click_voice.trigger_click(sr_f32, tier, sound_kind);
                            }
                            let _ = tx.try_send(AudioEvent::Step(NativeStepEvent {
                                slot_in_bar,
                                bar_index,
                                audio_time: exact_audio_time,
                                bar_start_time,
                                bar_duration_sec: bar_dur_sec,
                            }));

                            slot_in_bar += 1;
                            if slot_in_bar >= 16 {
                                slot_in_bar = 0;
                                bar_index += 1;
                            }
                            samples_until_next_slot += samples_per_slot;
                        }
                        samples_until_next_slot -= 1.0;
                    }

                    let out = T::from_sample(click_voice.next_sample(sr_f32));
                    let silence = T::from_sample(0.0_f32);
                    write_stereo_monitor_frame(frame, out, silence);
                }
            },
            |err| eprintln!("Native audio output stream error: {err}"),
            None,
        )
        .map_err(|e| format!("Failed to open output stream: {e}"))
}

fn spawn_event_dispatcher(
    app: AppHandle,
    rx: Receiver<AudioEvent>,
    stop_flag: Arc<AtomicBool>,
    loopback: Arc<Mutex<LoopbackState>>,
    diagnostics: Arc<Mutex<DiagnosticRecorder>>,
) {
    thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(AudioEvent::Frame(payload)) => {
                    let _ = app.emit("rhythm:frame", payload);
                }
                Ok(AudioEvent::Attack(payload)) => {
                    if let Ok(mut rec) = diagnostics.lock() {
                        rec.push_attack(payload.clone());
                    }
                    let _ = app.emit("rhythm:attack", payload);
                }
                Ok(AudioEvent::Step(payload)) => {
                    if let Ok(mut rec) = diagnostics.lock() {
                        rec.push_step(payload.clone());
                    }
                    let _ = app.emit("rhythm:step", payload);
                }
                Ok(AudioEvent::Pitch(payload)) => {
                    let _ = app.emit("rhythm:pitch", payload);
                }
                Ok(AudioEvent::LoopbackEmit(t)) => {
                    if let Ok(mut lb) = loopback.lock() {
                        lb.emitted.push(t);
                    }
                }
                Ok(AudioEvent::LoopbackArrive(t)) => {
                    if let Ok(mut lb) = loopback.lock() {
                        lb.arrivals.push(t);
                    }
                }
                Ok(AudioEvent::DiagAudio(chunk)) => {
                    if let Ok(mut rec) = diagnostics.lock() {
                        rec.push_audio_chunk(&chunk);
                    }
                }
                Ok(AudioEvent::DiagTrace(point)) => {
                    if let Ok(mut rec) = diagnostics.lock() {
                        rec.push_trace(point);
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}
