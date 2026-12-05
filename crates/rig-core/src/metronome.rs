//! Shared zero-allocation metronome click synthesizer, master tempo clock, and musical note
//! durations for BPM-synced effects.
//!
//! Used by both `rig-core` (standalone `rig-egui` / native live rig) and `src-tauri`'s rhythm
//! engine so the click voice and tempo math have a single source of truth.

use std::f32::consts::TAU;

use serde::{Deserialize, Serialize};

pub const MIN_BPM: f64 = 30.0;
pub const MAX_BPM: f64 = 300.0;
pub const DEFAULT_BPM: f64 = 120.0;

/// Click timbre options matching the desktop and web metronome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClickSound {
    #[default]
    Wood,
    Synth,
    Cowbell,
}

impl ClickSound {
    pub const ALL: &'static [Self] = &[Self::Wood, Self::Synth, Self::Cowbell];

    pub const fn as_code(self) -> u8 {
        match self {
            Self::Wood => 0,
            Self::Synth => 1,
            Self::Cowbell => 2,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Wood => "Wood",
            Self::Synth => "Synth",
            Self::Cowbell => "Cowbell",
        }
    }
}

/// Musical time signature (e.g. `4/4`, `3/4`, `6/8`, `5/4`, `7/8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSignature {
    pub numerator: u8,
    pub denominator: u8,
}

impl Default for TimeSignature {
    fn default() -> Self {
        Self::FOUR_FOUR
    }
}

impl TimeSignature {
    pub const TWO_FOUR: Self = Self {
        numerator: 2,
        denominator: 4,
    };
    pub const THREE_FOUR: Self = Self {
        numerator: 3,
        denominator: 4,
    };
    pub const FOUR_FOUR: Self = Self {
        numerator: 4,
        denominator: 4,
    };
    pub const FIVE_FOUR: Self = Self {
        numerator: 5,
        denominator: 4,
    };
    pub const SIX_EIGHT: Self = Self {
        numerator: 6,
        denominator: 8,
    };
    pub const SEVEN_EIGHT: Self = Self {
        numerator: 7,
        denominator: 8,
    };
    pub const NINE_EIGHT: Self = Self {
        numerator: 9,
        denominator: 8,
    };
    pub const TWELVE_EIGHT: Self = Self {
        numerator: 12,
        denominator: 8,
    };

    pub const PRESETS: &'static [Self] = &[
        Self::TWO_FOUR,
        Self::THREE_FOUR,
        Self::FOUR_FOUR,
        Self::FIVE_FOUR,
        Self::SIX_EIGHT,
        Self::SEVEN_EIGHT,
        Self::NINE_EIGHT,
        Self::TWELVE_EIGHT,
    ];

    pub const fn new(numerator: u8, denominator: u8) -> Self {
        let num = if numerator < 1 {
            1
        } else if numerator > 16 {
            16
        } else {
            numerator
        };
        let den = match denominator {
            2 | 4 | 8 | 16 => denominator,
            _ => 4,
        };
        Self {
            numerator: num,
            denominator: den,
        }
    }

    /// Length of one beat (denominator unit) in quarter notes (`1.0` for x/4, `0.5` for x/8).
    pub fn beat_quarters(self) -> f64 {
        4.0 / f64::from(self.denominator.max(1))
    }

    /// Length of one full bar in quarter notes (e.g. `4.0` for 4/4, `3.0` for 3/4 or 6/8).
    pub fn bar_quarters(self) -> f64 {
        f64::from(self.numerator.max(1)) * self.beat_quarters()
    }

    /// True for compound eighth-note meters (`6/8`, `9/8`, `12/8`) where beats group in threes.
    pub const fn is_compound_eighth(self) -> bool {
        self.denominator == 8 && self.numerator >= 6 && self.numerator.is_multiple_of(3)
    }

    pub const fn label(self) -> &'static str {
        match (self.numerator, self.denominator) {
            (2, 4) => "2/4",
            (3, 4) => "3/4",
            (4, 4) => "4/4",
            (5, 4) => "5/4",
            (6, 8) => "6/8",
            (7, 8) => "7/8",
            (9, 8) => "9/8",
            (12, 8) => "12/8",
            _ => "Custom",
        }
    }
}

/// Click subdivision per beat for the metronome click track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MetronomeSubdivision {
    #[default]
    Beat,
    Eighth,
    Triplet,
    Sixteenth,
}

impl MetronomeSubdivision {
    pub const ALL: &'static [Self] = &[Self::Beat, Self::Eighth, Self::Triplet, Self::Sixteenth];

    pub const fn clicks_per_beat(self) -> u8 {
        match self {
            Self::Beat => 1,
            Self::Eighth => 2,
            Self::Triplet => 3,
            Self::Sixteenth => 4,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Beat => "1x",
            Self::Eighth => "2x",
            Self::Triplet => "3x (T)",
            Self::Sixteenth => "4x",
        }
    }
}

/// Musical note durations from 1/16th up to 1 bar, including straight, dotted, and triplet values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum NoteDuration {
    SixteenthTriplet,
    Sixteenth,
    SixteenthDotted,
    EighthTriplet,
    Eighth,
    EighthDotted,
    QuarterTriplet,
    #[default]
    Quarter,
    QuarterDotted,
    HalfTriplet,
    Half,
    HalfDotted,
    Bar,
}

impl NoteDuration {
    pub const ALL: &'static [Self] = &[
        Self::SixteenthTriplet,
        Self::Sixteenth,
        Self::SixteenthDotted,
        Self::EighthTriplet,
        Self::Eighth,
        Self::EighthDotted,
        Self::QuarterTriplet,
        Self::Quarter,
        Self::QuarterDotted,
        Self::HalfTriplet,
        Self::Half,
        Self::HalfDotted,
        Self::Bar,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::SixteenthTriplet => "1/16 T",
            Self::Sixteenth => "1/16",
            Self::SixteenthDotted => "1/16 .",
            Self::EighthTriplet => "1/8 T",
            Self::Eighth => "1/8",
            Self::EighthDotted => "1/8 .",
            Self::QuarterTriplet => "1/4 T",
            Self::Quarter => "1/4",
            Self::QuarterDotted => "1/4 .",
            Self::HalfTriplet => "1/2 T",
            Self::Half => "1/2",
            Self::HalfDotted => "1/2 .",
            Self::Bar => "1 Bar",
        }
    }

    pub const fn as_index(self) -> usize {
        match self {
            Self::SixteenthTriplet => 0,
            Self::Sixteenth => 1,
            Self::SixteenthDotted => 2,
            Self::EighthTriplet => 3,
            Self::Eighth => 4,
            Self::EighthDotted => 5,
            Self::QuarterTriplet => 6,
            Self::Quarter => 7,
            Self::QuarterDotted => 8,
            Self::HalfTriplet => 9,
            Self::Half => 10,
            Self::HalfDotted => 11,
            Self::Bar => 12,
        }
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or(Self::Quarter)
    }

    /// Duration expressed in quarter notes. `Bar` adapts to the active `TimeSignature`.
    pub fn quarters(self, time_sig: TimeSignature) -> f64 {
        match self {
            Self::SixteenthTriplet => 1.0 / 6.0,
            Self::Sixteenth => 0.25,
            Self::SixteenthDotted => 0.375,
            Self::EighthTriplet => 1.0 / 3.0,
            Self::Eighth => 0.5,
            Self::EighthDotted => 0.75,
            Self::QuarterTriplet => 2.0 / 3.0,
            Self::Quarter => 1.0,
            Self::QuarterDotted => 1.5,
            Self::HalfTriplet => 4.0 / 3.0,
            Self::Half => 2.0,
            Self::HalfDotted => 3.0,
            Self::Bar => time_sig.bar_quarters(),
        }
    }

    /// Duration in seconds at the given `bpm` and `time_sig`.
    pub fn seconds(self, bpm: f64, time_sig: TimeSignature) -> f64 {
        let clamped_bpm = bpm.clamp(MIN_BPM, MAX_BPM);
        (60.0 / clamped_bpm) * self.quarters(time_sig)
    }

    /// LFO frequency in Hz whose cycle period equals this note duration.
    pub fn hz(self, bpm: f64, time_sig: TimeSignature) -> f64 {
        1.0 / self.seconds(bpm, time_sig).max(1e-6)
    }
}

/// Complete metronome & master tempo configuration sent from the UI to the audio thread.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetronomeConfig {
    pub playing: bool,
    pub bpm: f64,
    pub time_sig: TimeSignature,
    pub subdivision: MetronomeSubdivision,
    pub volume: f32,
    pub sound: ClickSound,
}

impl Default for MetronomeConfig {
    fn default() -> Self {
        Self {
            playing: false,
            bpm: DEFAULT_BPM,
            time_sig: TimeSignature::FOUR_FOUR,
            subdivision: MetronomeSubdivision::Beat,
            volume: 0.7,
            sound: ClickSound::Wood,
        }
    }
}

impl MetronomeConfig {
    #[must_use]
    pub const fn sanitized(mut self) -> Self {
        self.bpm = if self.bpm.is_finite() {
            self.bpm.clamp(MIN_BPM, MAX_BPM)
        } else {
            DEFAULT_BPM
        };
        self.time_sig = TimeSignature::new(self.time_sig.numerator, self.time_sig.denominator);
        self.volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            0.7
        };
        self
    }
}

/// Lock-free telemetry snapshot exposed from the audio thread to the UI for beat LEDs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetronomeStatus {
    pub playing: bool,
    pub bpm: f64,
    pub beat_in_bar: u8,
    pub beats_per_bar: u8,
    pub bar_index: u32,
    /// `0.0..1.0` progress through the current beat.
    pub beat_phase: f32,
}

/// Zero-allocation woodblock/click oscillator rendered directly inside the audio output callback.
pub struct ClickVoice {
    remaining_samples: u32,
    total_samples: u32,
    phase: f32,
    start_freq: f32,
    end_freq: f32,
    gain: f32,
    is_chirp: bool,
}

impl Default for ClickVoice {
    fn default() -> Self {
        Self::new()
    }
}

impl ClickVoice {
    pub const fn new() -> Self {
        Self {
            remaining_samples: 0,
            total_samples: 1,
            phase: 0.0,
            start_freq: 1100.0,
            end_freq: 550.0,
            gain: 0.0,
            is_chirp: false,
        }
    }

    /// Triggers a click voice with 3-tier dynamic hierarchy: 2 = bar accent, 1 = beat, 0 = subdivision.
    pub fn trigger_click(&mut self, sample_rate: f32, click_tier: u8, sound_kind: u8) {
        let dur_sec = if sound_kind == 2 {
            0.065
        } else if click_tier == 0 {
            0.028
        } else {
            0.042
        };
        self.total_samples = (sample_rate * dur_sec).max(16.0) as u32;
        self.remaining_samples = self.total_samples;
        self.phase = 0.0;
        self.is_chirp = false;
        self.gain = match click_tier {
            2 => 0.68,
            1 => 0.46,
            _ => 0.24,
        };
        match sound_kind {
            1 => {
                self.start_freq = match click_tier {
                    2 => 1120.0,
                    1 => 840.0,
                    _ => 640.0,
                };
                self.end_freq = self.start_freq;
            }
            2 => {
                self.start_freq = match click_tier {
                    2 => 980.0,
                    1 => 780.0,
                    _ => 620.0,
                };
                self.end_freq = self.start_freq * 0.92;
            }
            _ => {
                self.start_freq = match click_tier {
                    2 => 1520.0,
                    1 => 1140.0,
                    _ => 880.0,
                };
                self.end_freq = self.start_freq * 0.5;
            }
        }
    }

    /// Fires a razor-sharp 3ms high-frequency impulse burst used by the loopback ping latency test.
    pub fn trigger_loopback_ping(&mut self, sample_rate: f32) {
        self.total_samples = (sample_rate * 0.003).max(24.0) as u32;
        self.remaining_samples = self.total_samples;
        self.phase = 0.0;
        self.start_freq = 2800.0;
        self.end_freq = 4200.0;
        self.gain = 0.85;
        self.is_chirp = true;
    }

    pub fn next_sample(&mut self, sample_rate: f32) -> f32 {
        if self.remaining_samples == 0 {
            return 0.0;
        }
        let progress = 1.0 - (self.remaining_samples as f32 / self.total_samples as f32);
        let freq = self.start_freq + (self.end_freq - self.start_freq) * progress;
        self.phase = (self.phase + TAU * freq / sample_rate) % TAU;

        let env = if self.is_chirp {
            (1.0 - progress).powf(0.8)
        } else {
            (-progress * 6.0).exp()
        };

        self.remaining_samples -= 1;
        self.phase.sin() * env * self.gain
    }
}

/// Returns the click tier (`Some(2)` downbeat, `Some(1)` beat, `Some(0)` subdivision) for a 16th-note slot.
/// `subdivision_code`: 0 = half (1/2), 1 = quarter (1/4), 2 = eighth (1/8), 3 = sixteenth (1/16).
pub const fn click_tier_for_slot(slot_in_bar: u32, subdivision_code: u8) -> Option<u8> {
    let step: u32 = match subdivision_code {
        0 => 8,
        2 => 2,
        3 => 1,
        _ => 4,
    };
    if !slot_in_bar.is_multiple_of(step) {
        return None;
    }
    if slot_in_bar == 0 {
        Some(2)
    } else if slot_in_bar.is_multiple_of(4) {
        Some(1)
    } else {
        Some(0)
    }
}

/// Sample-accurate master tempo clock + click generator for real-time audio callbacks.
///
/// Always advances `quarter_pos` at the active BPM (so tempo-synced LFOs stay locked even when
/// the audible click is stopped). Starting playback resets `quarter_pos` to `0.0` so beat 1
/// and all phase-locked FX align cleanly.
pub struct MetronomeEngine {
    sample_rate: f64,
    config: MetronomeConfig,
    voice: ClickVoice,
    /// Continuous monotonic position in quarter notes.
    quarter_pos: f64,
    /// Index of the last triggered click slot while playing (`None` before the first downbeat).
    last_slot_index: Option<u64>,
    bar_index: u32,
    beat_in_bar: u8,
    beat_phase: f32,
}

impl MetronomeEngine {
    pub fn new(sample_rate: f64) -> Self {
        Self {
            sample_rate: sample_rate.max(8_000.0),
            config: MetronomeConfig::default(),
            voice: ClickVoice::new(),
            quarter_pos: 0.0,
            last_slot_index: None,
            bar_index: 0,
            beat_in_bar: 0,
            beat_phase: 0.0,
        }
    }

    pub const fn config(&self) -> MetronomeConfig {
        self.config
    }

    pub const fn quarter_pos(&self) -> f64 {
        self.quarter_pos
    }

    pub fn set_config(&mut self, next: MetronomeConfig) {
        let next = next.sanitized();
        let was_playing = self.config.playing;
        let time_sig_changed = self.config.time_sig != next.time_sig;
        let sub_changed = self.config.subdivision != next.subdivision;
        self.config = next;

        if next.playing && !was_playing {
            // Align beat 1 and phase-locked FX cleanly on Start.
            self.quarter_pos = 0.0;
            self.last_slot_index = None;
            self.bar_index = 0;
            self.beat_in_bar = 0;
            self.beat_phase = 0.0;
        } else if !next.playing && was_playing {
            self.last_slot_index = None;
            self.beat_in_bar = 0;
            self.beat_phase = 0.0;
        } else if next.playing && (time_sig_changed || sub_changed) {
            // Re-anchor slot index to the current position so changing meter/subdivision mid-bar
            // doesn't fire a burst of catch-up clicks.
            let slot_quarters =
                next.time_sig.beat_quarters() / f64::from(next.subdivision.clicks_per_beat());
            self.last_slot_index = Some((self.quarter_pos / slot_quarters).floor() as u64);
        }
    }

    /// Advances the master clock by one sample and returns the metronome click audio sample.
    #[inline]
    pub fn next_sample(&mut self) -> f32 {
        let quarters_per_sample = (self.config.bpm / 60.0) / self.sample_rate;
        let beat_q = self.config.time_sig.beat_quarters();
        let beats_per_bar = u64::from(self.config.time_sig.numerator.max(1));

        if self.config.playing {
            let subs = u64::from(self.config.subdivision.clicks_per_beat());
            let slot_q = beat_q / (subs as f64);
            let slot_idx = (self.quarter_pos / slot_q).floor() as u64;

            if self.last_slot_index != Some(slot_idx) {
                self.last_slot_index = Some(slot_idx);
                let slots_per_bar = beats_per_bar * subs;
                let slot_in_bar = slot_idx % slots_per_bar;
                let beat_idx = (slot_in_bar / subs) as u8;
                let sub_idx = slot_in_bar % subs;

                let tier = if slot_in_bar == 0 {
                    2
                } else if sub_idx == 0 {
                    u8::from(
                        !self.config.time_sig.is_compound_eighth() || beat_idx.is_multiple_of(3),
                    )
                } else {
                    0
                };
                self.voice.trigger_click(
                    self.sample_rate as f32,
                    tier,
                    self.config.sound.as_code(),
                );
            }

            let total_beats = self.quarter_pos / beat_q;
            let beat_floor = total_beats.floor() as u64;
            self.bar_index = (beat_floor / beats_per_bar) as u32;
            self.beat_in_bar = (beat_floor % beats_per_bar) as u8;
            self.beat_phase = total_beats.fract() as f32;
        }

        self.quarter_pos += quarters_per_sample;
        // Let any in-flight click tail decay smoothly when stopped.
        self.voice.next_sample(self.sample_rate as f32) * self.config.volume
    }

    pub const fn status(&self) -> MetronomeStatus {
        MetronomeStatus {
            playing: self.config.playing,
            bpm: self.config.bpm,
            beat_in_bar: self.beat_in_bar,
            beats_per_bar: self.config.time_sig.numerator,
            bar_index: self.bar_index,
            beat_phase: self.beat_phase,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_duration_math_matches_expected_milliseconds_at_120_bpm() {
        let ts44 = TimeSignature::FOUR_FOUR;
        let ts34 = TimeSignature::THREE_FOUR;
        let ms = |d: NoteDuration, ts: TimeSignature| d.seconds(120.0, ts) * 1000.0;

        assert!((ms(NoteDuration::Quarter, ts44) - 500.0).abs() < 1e-6);
        assert!((ms(NoteDuration::Eighth, ts44) - 250.0).abs() < 1e-6);
        assert!((ms(NoteDuration::EighthDotted, ts44) - 375.0).abs() < 1e-6);
        assert!((ms(NoteDuration::EighthTriplet, ts44) - (500.0 / 3.0)).abs() < 1e-6);
        assert!((ms(NoteDuration::Sixteenth, ts44) - 125.0).abs() < 1e-6);
        assert!((ms(NoteDuration::SixteenthDotted, ts44) - 187.5).abs() < 1e-6);
        assert!((ms(NoteDuration::SixteenthTriplet, ts44) - (250.0 / 3.0)).abs() < 1e-6);
        assert!((ms(NoteDuration::QuarterDotted, ts44) - 750.0).abs() < 1e-6);
        assert!((ms(NoteDuration::QuarterTriplet, ts44) - (1000.0 / 3.0)).abs() < 1e-6);
        assert!((ms(NoteDuration::Half, ts44) - 1000.0).abs() < 1e-6);
        assert!((ms(NoteDuration::HalfDotted, ts44) - 1500.0).abs() < 1e-6);
        assert!((ms(NoteDuration::HalfTriplet, ts44) - (2000.0 / 3.0)).abs() < 1e-6);
        assert!((ms(NoteDuration::Bar, ts44) - 2000.0).abs() < 1e-6);
        assert!((ms(NoteDuration::Bar, ts34) - 1500.0).abs() < 1e-6);
    }

    #[test]
    fn metronome_fires_clicks_on_exact_beats_for_3_4_and_4_4() {
        let sr = 48_000.0;
        let mut met = MetronomeEngine::new(sr);
        met.set_config(MetronomeConfig {
            playing: true,
            bpm: 120.0,
            time_sig: TimeSignature::THREE_FOUR,
            subdivision: MetronomeSubdivision::Beat,
            volume: 1.0,
            sound: ClickSound::Wood,
        });

        // 1.5 seconds at 120 BPM in 3/4 = 1 full bar (beats 0, 1, 2) + start of bar 1.
        let mut peaks = Vec::new();
        let mut quiet_samples = 1_000usize;
        for i in 0..72_100 {
            let y = met.next_sample();
            if y.abs() > 0.05 && quiet_samples >= 500 {
                peaks.push(i);
                quiet_samples = 0;
            } else if y.abs() < 0.005 {
                quiet_samples += 1;
            }
        }
        assert!(peaks.len() >= 3, "expected at least 3 beats, got {peaks:?}");
        assert!(peaks[0] < 20, "beat 1 at start: {:?}", peaks[0]);
        assert!(
            (i64::from(peaks[1]) - 24_000).abs() < 20,
            "beat 2 at 0.5s: {:?}",
            peaks[1]
        );
        assert!(
            (i64::from(peaks[2]) - 48_000).abs() < 20,
            "beat 3 at 1.0s: {:?}",
            peaks[2]
        );
        assert_eq!(met.status().bar_index, 1);
        assert_eq!(met.status().beat_in_bar, 0);
    }

    #[test]
    fn maps_click_subdivisions_for_half_quarter_eighth_and_sixteenth() {
        let count_hits = |code: u8| {
            (0..16)
                .filter(|&slot| click_tier_for_slot(slot, code).is_some())
                .count()
        };
        assert_eq!(count_hits(0), 2);
        assert_eq!(count_hits(1), 4);
        assert_eq!(count_hits(2), 8);
        assert_eq!(count_hits(3), 16);
    }
}
