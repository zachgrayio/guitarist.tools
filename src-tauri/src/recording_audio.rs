use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::thread;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use crossbeam_channel::{Receiver, Sender, bounded};
use serde::Serialize;
use tauri::ipc::{Channel, InvokeResponseBody};

use crate::audio::devices::{resolve_stream_spec, select_device};
use crate::audio::hal::device_nominal_sample_rate;

/// Binary packet header layout (16 bytes, little-endian):
/// - [0..4]   u32 magic (`0x4754_4132` = "GTA2")
/// - [4..8]   u32 `sample_rate`
/// - [8..12]  f32 peak (0..1)
/// - [12..16] f32 rms  (0..1)
///
/// Followed by `frame_count * 2` little-endian `f32` interleaved stereo PCM samples
/// (lossless 32-bit float from CoreAudio/WASAPI/ALSA; empty when `streaming_pcm == false`,
/// so preview mode sends only 16 bytes at ~20 Hz).
const PACKET_MAGIC: u32 = 0x4754_4132;
const PACKET_HEADER_BYTES: usize = 16;
const METER_INTERVAL_MS: u32 = 50;
const PCM_BATCH_MS: u32 = 8;
const INPUT_BUFFER_FRAMES: u32 = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingChannelMode {
    Ch12 = 0,
    Ch1Mono = 1,
    Ch2Mono = 2,
    Ch34 = 3,
}

impl RecordingChannelMode {
    pub fn from_str(mode: &str) -> Self {
        match mode {
            "ch1-mono" => Self::Ch1Mono,
            "ch2-mono" => Self::Ch2Mono,
            "ch3-4" => Self::Ch34,
            _ => Self::Ch12,
        }
    }

    pub const fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Ch1Mono,
            2 => Self::Ch2Mono,
            3 => Self::Ch34,
            _ => Self::Ch12,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayAlongCaptureInfo {
    pub device_name: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub buffer_frames: u32,
}

enum CaptureCommand {
    Start {
        device_name: Option<String>,
        channel_mode: RecordingChannelMode,
        on_packet: Channel<InvokeResponseBody>,
        reply: Sender<Result<PlayAlongCaptureInfo, String>>,
    },
    Stop {
        reply: Sender<()>,
    },
}

struct RunningCapture {
    _stream: Stream,
    stop_forwarder: Arc<AtomicBool>,
}

struct CaptureSharedState {
    channel_mode: AtomicU8,
    streaming_pcm: AtomicBool,
}

/// Manages an input-only native CoreAudio / WASAPI / ALSA capture stream for Play-Along Video
/// Recording. Because it opens ONLY the selected input device via `cpal` (never `WebKit`'s
/// `CoreAudioSharedUnit` / `VoiceProcessingIO`), opening the Video Recorder panel while a song
/// plays through `MacBook` speakers causes zero speaker dropout while keeping guitar/mic meters
/// and recording audio live immediately.
pub struct PlayAlongAudioCapture {
    cmd_tx: Sender<CaptureCommand>,
    shared: Arc<CaptureSharedState>,
}

impl PlayAlongAudioCapture {
    pub fn new() -> Self {
        let shared = Arc::new(CaptureSharedState {
            channel_mode: AtomicU8::new(RecordingChannelMode::Ch12 as u8),
            streaming_pcm: AtomicBool::new(false),
        });
        let (cmd_tx, cmd_rx) = bounded::<CaptureCommand>(16);
        let worker_shared = Arc::clone(&shared);

        thread::spawn(move || {
            run_capture_owner_loop(cmd_rx, worker_shared);
        });

        Self { cmd_tx, shared }
    }

    pub fn start(
        &self,
        device_name: Option<String>,
        channel_mode: &str,
        on_packet: Channel<InvokeResponseBody>,
    ) -> Result<PlayAlongCaptureInfo, String> {
        let mode = RecordingChannelMode::from_str(channel_mode);
        self.shared
            .channel_mode
            .store(mode as u8, Ordering::Relaxed);
        let (reply_tx, reply_rx) = bounded(1);
        self.cmd_tx
            .send(CaptureCommand::Start {
                device_name,
                channel_mode: mode,
                on_packet,
                reply: reply_tx,
            })
            .map_err(|_| "Native audio capture worker is unavailable.".to_string())?;
        reply_rx
            .recv()
            .map_err(|_| "Native audio capture worker closed unexpectedly.".to_string())?
    }

    pub fn stop(&self) {
        self.shared.streaming_pcm.store(false, Ordering::Relaxed);
        let (reply_tx, reply_rx) = bounded(1);
        if self
            .cmd_tx
            .send(CaptureCommand::Stop { reply: reply_tx })
            .is_ok()
        {
            let _ = reply_rx.recv();
        }
    }

    pub fn set_channel_mode(&self, channel_mode: &str) {
        let mode = RecordingChannelMode::from_str(channel_mode);
        self.shared
            .channel_mode
            .store(mode as u8, Ordering::Relaxed);
    }

    pub fn set_streaming(&self, enabled: bool) {
        self.shared.streaming_pcm.store(enabled, Ordering::Relaxed);
    }
}

fn run_capture_owner_loop(cmd_rx: Receiver<CaptureCommand>, shared: Arc<CaptureSharedState>) {
    let mut active: Option<RunningCapture> = None;

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            CaptureCommand::Stop { reply } => {
                if let Some(prev) = active.take() {
                    prev.stop_forwarder.store(true, Ordering::Relaxed);
                }
                let _ = reply.send(());
            }
            CaptureCommand::Start {
                device_name,
                channel_mode,
                on_packet,
                reply,
            } => {
                if let Some(prev) = active.take() {
                    prev.stop_forwarder.store(true, Ordering::Relaxed);
                }
                shared
                    .channel_mode
                    .store(channel_mode as u8, Ordering::Relaxed);
                match open_input_only_stream(device_name.as_deref(), Arc::clone(&shared), on_packet)
                {
                    Ok((running, info)) => {
                        active = Some(running);
                        let _ = reply.send(Ok(info));
                    }
                    Err(err) => {
                        let _ = reply.send(Err(err));
                    }
                }
            }
        }
    }

    if let Some(prev) = active.take() {
        prev.stop_forwarder.store(true, Ordering::Relaxed);
    }
}

fn resolve_channel_indices(mode: RecordingChannelMode, channels: usize) -> (usize, usize) {
    let max_idx = channels.saturating_sub(1);
    let clamp = |idx: usize| idx.min(max_idx);
    match mode {
        RecordingChannelMode::Ch1Mono => (0, 0),
        RecordingChannelMode::Ch2Mono => {
            let ch = clamp(1);
            (ch, ch)
        }
        RecordingChannelMode::Ch34 => {
            if channels >= 4 {
                (2, 3)
            } else if channels >= 3 {
                (2, 2)
            } else {
                (0, clamp(1))
            }
        }
        RecordingChannelMode::Ch12 => (0, clamp(1)),
    }
}

fn encode_packet(sample_rate: u32, peak: f32, rms: f32, stereo_f32: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(PACKET_HEADER_BYTES + stereo_f32.len() * 4);
    bytes.extend_from_slice(&PACKET_MAGIC.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&peak.clamp(0.0, 1.0).to_le_bytes());
    bytes.extend_from_slice(&rms.clamp(0.0, 1.0).to_le_bytes());
    for &s in stereo_f32 {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    bytes
}

struct InputAccumulator {
    sample_rate: u32,
    channels: usize,
    shared: Arc<CaptureSharedState>,
    pkt_tx: Sender<Vec<u8>>,
    meter_frames_target: usize,
    pcm_frames_target: usize,
    frames_since_meter: usize,
    meter_peak: f32,
    meter_sum_sq: f64,
    meter_samples: usize,
    pcm_buf: Vec<f32>,
    pcm_peak: f32,
    pcm_sum_sq: f64,
}

impl InputAccumulator {
    fn new(
        sample_rate: u32,
        channels: usize,
        shared: Arc<CaptureSharedState>,
        pkt_tx: Sender<Vec<u8>>,
    ) -> Self {
        let meter_frames_target =
            ((u64::from(sample_rate) * u64::from(METER_INTERVAL_MS)) / 1000).max(256) as usize;
        let pcm_frames_target =
            ((u64::from(sample_rate) * u64::from(PCM_BATCH_MS)) / 1000).max(256) as usize;
        Self {
            sample_rate,
            channels: channels.max(1),
            shared,
            pkt_tx,
            meter_frames_target,
            pcm_frames_target,
            frames_since_meter: 0,
            meter_peak: 0.0,
            meter_sum_sq: 0.0,
            meter_samples: 0,
            pcm_buf: Vec::with_capacity(pcm_frames_target * 2 + 128),
            pcm_peak: 0.0,
            pcm_sum_sq: 0.0,
        }
    }

    fn process_interleaved_f32(&mut self, samples: &[f32]) {
        let ch = self.channels;
        let mode =
            RecordingChannelMode::from_code(self.shared.channel_mode.load(Ordering::Relaxed));
        let (left_idx, right_idx) = resolve_channel_indices(mode, ch);
        let streaming = self.shared.streaming_pcm.load(Ordering::Relaxed);

        if !streaming && !self.pcm_buf.is_empty() {
            self.pcm_buf.clear();
            self.pcm_peak = 0.0;
            self.pcm_sum_sq = 0.0;
        }

        for frame in samples.chunks_exact(ch) {
            let l = frame[left_idx].clamp(-1.0, 1.0);
            let r = frame[right_idx].clamp(-1.0, 1.0);
            let abs_max = l.abs().max(r.abs());
            let energy = f64::midpoint(f64::from(l) * f64::from(l), f64::from(r) * f64::from(r));

            if streaming {
                if abs_max > self.pcm_peak {
                    self.pcm_peak = abs_max;
                }
                self.pcm_sum_sq += energy;
                self.pcm_buf.push(l);
                self.pcm_buf.push(r);

                if self.pcm_buf.len() >= self.pcm_frames_target * 2 {
                    let frame_count = self.pcm_buf.len() / 2;
                    let rms = (self.pcm_sum_sq / frame_count.max(1) as f64).sqrt() as f32;
                    let packet = encode_packet(self.sample_rate, self.pcm_peak, rms, &self.pcm_buf);
                    let _ = self.pkt_tx.try_send(packet);
                    self.pcm_buf.clear();
                    self.pcm_peak = 0.0;
                    self.pcm_sum_sq = 0.0;
                }
            } else {
                if abs_max > self.meter_peak {
                    self.meter_peak = abs_max;
                }
                self.meter_sum_sq += energy;
                self.meter_samples += 1;
                self.frames_since_meter += 1;

                if self.frames_since_meter >= self.meter_frames_target {
                    let rms = (self.meter_sum_sq / self.meter_samples.max(1) as f64).sqrt() as f32;
                    let packet = encode_packet(self.sample_rate, self.meter_peak, rms, &[]);
                    let _ = self.pkt_tx.try_send(packet);
                    self.frames_since_meter = 0;
                    self.meter_peak = 0.0;
                    self.meter_sum_sq = 0.0;
                    self.meter_samples = 0;
                }
            }
        }
    }
}

fn open_input_only_stream(
    device_name: Option<&str>,
    shared: Arc<CaptureSharedState>,
    on_packet: Channel<InvokeResponseBody>,
) -> Result<(RunningCapture, PlayAlongCaptureInfo), String> {
    let host = cpal::default_host();
    let inputs = host
        .input_devices()
        .map_err(|e| format!("Could not enumerate audio inputs: {e}"))?;
    let device = select_device(inputs, device_name, host.default_input_device())
        .ok_or_else(|| "No audio input device found.".to_string())?;
    let actual_name = device
        .description()
        .map_or_else(|_| "Audio Input".to_string(), |d| d.name().to_string());
    let mut spec = resolve_stream_spec(&device, true, INPUT_BUFFER_FRAMES)?;
    // Open at the interface's current clock so CoreAudio never re-clocks the device system-wide.
    if let Some(rate) = device_nominal_sample_rate(&actual_name) {
        spec.config.sample_rate = rate;
    }

    let sample_rate = spec.config.sample_rate;
    let (pkt_tx, pkt_rx) = bounded::<Vec<u8>>(64);
    let stop_forwarder = Arc::new(AtomicBool::new(false));
    let forwarder_stop = Arc::clone(&stop_forwarder);

    thread::spawn(move || {
        while !forwarder_stop.load(Ordering::Relaxed) {
            match pkt_rx.recv_timeout(std::time::Duration::from_millis(120)) {
                Ok(packet) => {
                    if on_packet.send(InvokeResponseBody::Raw(packet)).is_err() {
                        break;
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let stream =
        build_typed_input_stream(&device, &spec.config, spec.sample_format, shared, pkt_tx)?;
    stream
        .play()
        .map_err(|e| format!("Failed starting native audio input stream: {e}"))?;

    let info = PlayAlongCaptureInfo {
        device_name: actual_name,
        channels: spec.config.channels,
        sample_rate,
        buffer_frames: spec.effective_buffer_frames,
    };
    Ok((
        RunningCapture {
            _stream: stream,
            stop_forwarder,
        },
        info,
    ))
}

fn build_typed_input_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    sample_format: SampleFormat,
    shared: Arc<CaptureSharedState>,
    pkt_tx: Sender<Vec<u8>>,
) -> Result<Stream, String> {
    let channels = config.channels as usize;
    let sample_rate = config.sample_rate;
    let err_fn = |err| {
        eprintln!("[play-along-audio] input stream error: {err}");
    };

    match sample_format {
        SampleFormat::F32 => {
            let mut acc = InputAccumulator::new(sample_rate, channels, shared, pkt_tx);
            device
                .build_input_stream(
                    *config,
                    move |data: &[f32], _| acc.process_interleaved_f32(data),
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed opening f32 input stream: {e}"))
        }
        SampleFormat::I16 => {
            let mut acc = InputAccumulator::new(sample_rate, channels, shared, pkt_tx);
            let mut scratch = Vec::with_capacity(2048);
            device
                .build_input_stream(
                    *config,
                    move |data: &[i16], _| {
                        scratch.clear();
                        scratch.extend(data.iter().map(|&s| f32::from(s) / 32768.0));
                        acc.process_interleaved_f32(&scratch);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed opening i16 input stream: {e}"))
        }
        SampleFormat::U16 => {
            let mut acc = InputAccumulator::new(sample_rate, channels, shared, pkt_tx);
            let mut scratch = Vec::with_capacity(2048);
            device
                .build_input_stream(
                    *config,
                    move |data: &[u16], _| {
                        scratch.clear();
                        scratch.extend(data.iter().map(|&s| (f32::from(s) / 32768.0) - 1.0));
                        acc.process_interleaved_f32(&scratch);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed opening u16 input stream: {e}"))
        }
        SampleFormat::I32 => {
            let mut acc = InputAccumulator::new(sample_rate, channels, shared, pkt_tx);
            let mut scratch = Vec::with_capacity(2048);
            device
                .build_input_stream(
                    *config,
                    move |data: &[i32], _| {
                        scratch.clear();
                        scratch.extend(
                            data.iter()
                                .map(|&s| (f64::from(s) / 2_147_483_648.0) as f32),
                        );
                        acc.process_interleaved_f32(&scratch);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed opening i32 input stream: {e}"))
        }
        other => Err(format!("Unsupported audio input sample format: {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_channel_modes_with_graceful_clamping() {
        assert_eq!(
            resolve_channel_indices(RecordingChannelMode::Ch12, 4),
            (0, 1)
        );
        assert_eq!(
            resolve_channel_indices(RecordingChannelMode::Ch1Mono, 4),
            (0, 0)
        );
        assert_eq!(
            resolve_channel_indices(RecordingChannelMode::Ch2Mono, 4),
            (1, 1)
        );
        assert_eq!(
            resolve_channel_indices(RecordingChannelMode::Ch34, 4),
            (2, 3)
        );
        assert_eq!(
            resolve_channel_indices(RecordingChannelMode::Ch34, 2),
            (0, 1)
        );
        assert_eq!(
            resolve_channel_indices(RecordingChannelMode::Ch12, 1),
            (0, 0)
        );
    }

    #[test]
    fn encodes_meter_only_and_pcm_packets_with_exact_binary_header() {
        let meter_only = encode_packet(48_000, 0.5, 0.25, &[]);
        assert_eq!(meter_only.len(), PACKET_HEADER_BYTES);
        assert_eq!(
            u32::from_le_bytes(meter_only[0..4].try_into().unwrap()),
            PACKET_MAGIC
        );
        assert_eq!(
            u32::from_le_bytes(meter_only[4..8].try_into().unwrap()),
            48_000
        );
        assert!((f32::from_le_bytes(meter_only[8..12].try_into().unwrap()) - 0.5).abs() < 1e-6);
        assert!((f32::from_le_bytes(meter_only[12..16].try_into().unwrap()) - 0.25).abs() < 1e-6);

        let with_pcm = encode_packet(44_100, 0.8, 0.4, &[0.5, -0.5]);
        assert_eq!(with_pcm.len(), PACKET_HEADER_BYTES + 8);
        assert!((f32::from_le_bytes(with_pcm[16..20].try_into().unwrap()) - 0.5).abs() < 1e-6);
        assert!((f32::from_le_bytes(with_pcm[20..24].try_into().unwrap()) + 0.5).abs() < 1e-6);
    }
}
