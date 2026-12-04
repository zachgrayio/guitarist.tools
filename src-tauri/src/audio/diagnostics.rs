use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use serde::Serialize;

use crate::audio::engine::{NativeAttackEvent, NativeStepEvent};
use crate::audio::hal::HalLatencyReport;

const MAX_DIAG_SECONDS: usize = 20;
const DIAG_CHANNELS: usize = 4;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectorTracePoint {
    pub audio_time: f64,
    pub selected_peak: f32,
    pub channel_peaks: [f32; 4],
    pub fast_env: f32,
    pub slow_env: f32,
    pub ratio: f32,
    pub armed: bool,
    pub threshold: f32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RhythmDiagnosticConfig {
    pub sample_rate: u32,
    pub bpm: u32,
    pub threshold: f32,
    pub channel_mode: String,
    pub fine_trim_ms: f64,
    pub min_debounce_ms: u32,
    pub pattern_id: String,
    pub hal: Option<HalLatencyReport>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RhythmDiagnosticSummary {
    pub wav_path: String,
    pub json_path: String,
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub step_count: usize,
    pub attack_count: usize,
    pub trace_points: usize,
    pub max_channel_peaks: [f32; 4],
    pub max_selected_peak: f32,
    pub max_fast_env: f32,
    pub threshold: f32,
    pub bpm: u32,
    pub channel_mode: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RhythmDiagnosticDump<'a> {
    config: &'a RhythmDiagnosticConfig,
    summary: &'a RhythmDiagnosticSummary,
    steps: &'a [NativeStepEvent],
    attacks: &'a [NativeAttackEvent],
    detector_trace: &'a [DetectorTracePoint],
}

/// Accumulates raw 4-channel audio frames and onset-detector telemetry off the audio thread.
pub struct DiagnosticRecorder {
    active: bool,
    config: Option<RhythmDiagnosticConfig>,
    max_frames: usize,
    audio_frames: Vec<[f32; 4]>,
    steps: Vec<NativeStepEvent>,
    attacks: Vec<NativeAttackEvent>,
    trace: Vec<DetectorTracePoint>,
}

impl DiagnosticRecorder {
    pub const fn new() -> Self {
        Self {
            active: false,
            config: None,
            max_frames: 48_000 * 12,
            audio_frames: Vec::new(),
            steps: Vec::new(),
            attacks: Vec::new(),
            trace: Vec::new(),
        }
    }

    pub fn start(&mut self, config: RhythmDiagnosticConfig, max_secs: f64) {
        let clamped_secs = max_secs.clamp(2.0, MAX_DIAG_SECONDS as f64);
        let max_frames = (f64::from(config.sample_rate.max(8000)) * clamped_secs).round() as usize;
        self.active = true;
        self.config = Some(config);
        self.max_frames = max_frames;
        self.audio_frames.clear();
        self.audio_frames.reserve(max_frames.min(48_000 * 12));
        self.steps.clear();
        self.attacks.clear();
        self.trace.clear();
    }

    pub fn push_audio_chunk(&mut self, chunk: &[[f32; 4]]) {
        if !self.active {
            return;
        }
        let remaining = self.max_frames.saturating_sub(self.audio_frames.len());
        if remaining == 0 {
            return;
        }
        let take = chunk.len().min(remaining);
        self.audio_frames.extend_from_slice(&chunk[..take]);
    }

    pub fn push_step(&mut self, step: NativeStepEvent) {
        if self.active {
            self.steps.push(step);
        }
    }

    pub fn push_attack(&mut self, attack: NativeAttackEvent) {
        if self.active {
            self.attacks.push(attack);
        }
    }

    pub fn push_trace(&mut self, point: DetectorTracePoint) {
        if self.active {
            self.trace.push(point);
        }
    }

    pub fn stop_and_save(&mut self, out_dir: &Path) -> Result<RhythmDiagnosticSummary, String> {
        self.active = false;
        let config = self
            .config
            .clone()
            .ok_or_else(|| "No rhythm diagnostic capture is active.".to_string())?;

        fs::create_dir_all(out_dir)
            .map_err(|e| format!("Failed to create diagnostics directory: {e}"))?;

        let wav_path = out_dir.join("rhythm-debug-latest.wav");
        let json_path = out_dir.join("rhythm-debug-latest.json");

        write_float32_wav(&wav_path, config.sample_rate.max(8000), &self.audio_frames)?;

        let mut max_ch = [0.0_f32; 4];
        let mut max_selected = 0.0_f32;
        let mut max_fast_env = 0.0_f32;
        for pt in &self.trace {
            for ch in 0..4 {
                if pt.channel_peaks[ch] > max_ch[ch] {
                    max_ch[ch] = pt.channel_peaks[ch];
                }
            }
            if pt.selected_peak > max_selected {
                max_selected = pt.selected_peak;
            }
            if pt.fast_env > max_fast_env {
                max_fast_env = pt.fast_env;
            }
        }

        let duration_secs =
            ((self.audio_frames.len() as f64 / f64::from(config.sample_rate.max(8000))) * 100.0)
                .round()
                / 100.0;

        let summary = RhythmDiagnosticSummary {
            wav_path: wav_path.to_string_lossy().to_string(),
            json_path: json_path.to_string_lossy().to_string(),
            duration_secs,
            sample_rate: config.sample_rate,
            step_count: self.steps.len(),
            attack_count: self.attacks.len(),
            trace_points: self.trace.len(),
            max_channel_peaks: max_ch,
            max_selected_peak: max_selected,
            max_fast_env,
            threshold: config.threshold,
            bpm: config.bpm,
            channel_mode: config.channel_mode.clone(),
        };

        let dump = RhythmDiagnosticDump {
            config: &config,
            summary: &summary,
            steps: &self.steps,
            attacks: &self.attacks,
            detector_trace: &self.trace,
        };
        let serialized = serde_json::to_string_pretty(&dump)
            .map_err(|e| format!("Failed to serialize rhythm diagnostics JSON: {e}"))?;
        fs::write(&json_path, serialized)
            .map_err(|e| format!("Failed to write rhythm diagnostics JSON: {e}"))?;

        self.audio_frames.clear();
        self.audio_frames.shrink_to_fit();
        Ok(summary)
    }
}

/// Writes an uncompressed 4-channel 32-bit IEEE float WAV file (format code 3) with zero quantization loss.
pub fn write_float32_wav(path: &Path, sample_rate: u32, frames: &[[f32; 4]]) -> Result<(), String> {
    let channels = DIAG_CHANNELS as u16;
    let bits_per_sample: u16 = 32;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data_bytes = (frames.len() * (block_align as usize)) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);

    let mut file = File::create(path).map_err(|e| format!("Failed to create WAV file: {e}"))?;
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&riff_size.to_le_bytes());
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    header.extend_from_slice(&channels.to_le_bytes());
    header.extend_from_slice(&sample_rate.to_le_bytes());
    header.extend_from_slice(&byte_rate.to_le_bytes());
    header.extend_from_slice(&block_align.to_le_bytes());
    header.extend_from_slice(&bits_per_sample.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_bytes.to_le_bytes());
    file.write_all(&header)
        .map_err(|e| format!("Failed to write WAV header: {e}"))?;

    let mut bytes = Vec::with_capacity(frames.len() * 16);
    for frame in frames {
        for &sample in frame {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
    }
    file.write_all(&bytes)
        .map_err(|e| format!("Failed to write WAV audio data: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_valid_4ch_float32_wav_and_json_dump() {
        let dir = std::env::temp_dir().join("guitarist_tools_diag_test");
        let _ = fs::remove_dir_all(&dir);

        let mut rec = DiagnosticRecorder::new();
        rec.start(
            RhythmDiagnosticConfig {
                sample_rate: 48_000,
                bpm: 45,
                threshold: 0.015,
                channel_mode: "ch3-4".into(),
                fine_trim_ms: 0.0,
                min_debounce_ms: 75,
                pattern_id: "gallop".into(),
                hal: None,
            },
            5.0,
        );
        rec.push_audio_chunk(&[[0.5, 0.4, 0.02, 0.01]; 128]);
        rec.push_trace(DetectorTracePoint {
            audio_time: 1.0,
            selected_peak: 0.02,
            channel_peaks: [0.5, 0.4, 0.02, 0.01],
            fast_env: 0.008,
            slow_env: 0.005,
            ratio: 1.6,
            armed: true,
            threshold: 0.015,
        });

        let summary = rec.stop_and_save(&dir).expect("saves diagnostics");
        assert_eq!(summary.trace_points, 1);
        assert!(Path::new(&summary.wav_path).is_file());
        assert!(Path::new(&summary.json_path).is_file());
        let wav_len = fs::metadata(&summary.wav_path).unwrap().len();
        assert_eq!(wav_len, 44 + 128 * 16);

        let _ = fs::remove_dir_all(&dir);
    }
}
