//! High-precision decimated YIN pitch detector for 6/7/8-string guitar & bass Dry DI.
//!
//! Shared between `rig-core` (standalone `rig-egui` live tuner) and `src-tauri` (desktop rhythm
//! & chromatic tuner) so pitch detection has a single source of truth.

use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

/// Detected guitar pitch emitted from the native audio input stream.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePitchEvent {
    pub midi_note: i32,
    pub frequency: f64,
    pub cents: f64,
    pub clarity: f64,
}

const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

/// Formats a MIDI note number as a pitch class name (`"C"`, `"Eb"`, `"Ab"`, etc.).
pub const fn midi_note_name(midi_note: i32) -> &'static str {
    let idx = midi_note.rem_euclid(12) as usize;
    NOTE_NAMES[idx]
}

/// Computes `(midi_note, cents_offset, target_hz)` for a detected `frequency` relative to `a4_hz`.
pub fn pitch_relative_to_a4(frequency: f64, a4_hz: f64) -> (i32, f64, f64) {
    let a4 = if a4_hz.is_finite() {
        a4_hz.clamp(400.0, 480.0)
    } else {
        440.0
    };
    let midi_float = 69.0 + 12.0 * (frequency / a4).log2();
    let midi_note = midi_float.round() as i32;
    let target_hz = a4 * 2.0_f64.powf(f64::from(midi_note - 69) / 12.0);
    let cents = 1200.0 * (frequency / target_hz).log2();
    (midi_note, cents, target_hz)
}

/// Supports 6-, 7-, and 8-string guitars (down to Drop E1 = 41.2 Hz) and 5-string bass (B0 = 30.87 Hz).
const MIN_FREQ_HZ: f64 = 30.0;
const MAX_FREQ_HZ: f64 = 1400.0; // High E fret 24 (1318.5 Hz) + full-step bend headroom
const MIN_CLARITY: f64 = 0.65; // Rejects transient noise while tracking soft legato hammer-ons & pull-offs
const YIN_THRESHOLD: f64 = 0.25;
const TARGET_INTERNAL_RATE_HZ: f64 = 16000.0;
const AA_CUTOFF_HZ: f64 = 2200.0;
// 4th-order Butterworth cascade section Q factors
const BUTTERWORTH_Q1: f64 = 0.541_196_10;
const BUTTERWORTH_Q2: f64 = 1.306_562_96;

#[derive(Clone, Copy)]
struct LowpassBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl LowpassBiquad {
    fn new(cutoff_hz: f64, sample_rate: f64, q: f64) -> Self {
        let clamped_cutoff = cutoff_hz.clamp(20.0, sample_rate * 0.45);
        let w0 = 2.0 * PI * clamped_cutoff / sample_rate;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w0) * 0.5) / a0,
            b1: (1.0 - cos_w0) / a0,
            b2: ((1.0 - cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

fn parabolic_minimum(arr: &[f64], idx: usize) -> (f64, f64) {
    if idx <= 1 || idx + 1 >= arr.len() {
        return (idx as f64, arr.get(idx).copied().unwrap_or(1.0));
    }
    let s0 = arr[idx - 1];
    let s1 = arr[idx];
    let s2 = arr[idx + 1];
    let denom = s0 - 2.0 * s1 + s2;
    if denom <= 1e-12 {
        return (idx as f64, s1);
    }
    let offset = ((s0 - s2) / (2.0 * denom)).clamp(-0.5, 0.5);
    let value = (s1 - 0.25 * (s0 - s2) * offset).max(0.0);
    (idx as f64 + offset, value)
}

/// Refines a short decimated lag (< 32 samples, i.e. > ~250 Hz) directly on the
/// undecimated full-rate signal in a tiny local window around `approx_raw_tau` so
/// high-fret notes (F5..E6) achieve sub-cent accuracy without 8 kHz parabolic bias.
fn refine_high_freq_lag(
    samples: &[f32],
    mean: f64,
    approx_raw_tau: f64,
    decim_factor: usize,
) -> f64 {
    let raw_half = (samples.len() / 2).min(2048);
    let center = approx_raw_tau.round() as usize;
    let radius = (decim_factor + 1).max(2);
    let lo = center.saturating_sub(radius).max(2);
    let hi = (center + radius).min(raw_half.saturating_sub(2));
    if hi <= lo + 1 {
        return approx_raw_tau;
    }

    let len = hi - lo + 1;
    let mut diff = Vec::with_capacity(len);
    let mut best_local = 0usize;
    let mut best_val = f64::INFINITY;
    for k in 0..len {
        let tau = lo + k;
        let mut d = 0.0_f64;
        for j in 0..raw_half {
            let delta = (f64::from(samples[j]) - mean) - (f64::from(samples[j + tau]) - mean);
            d += delta * delta;
        }
        if d < best_val {
            best_val = d;
            best_local = k;
        }
        diff.push(d);
    }

    if best_local > 0 && best_local + 1 < len {
        let s0 = diff[best_local - 1];
        let s1 = diff[best_local];
        let s2 = diff[best_local + 1];
        let denom = s0 - 2.0 * s1 + s2;
        if denom > 1e-12 {
            let offset = ((s0 - s2) / (2.0 * denom)).clamp(-0.5, 0.5);
            return (lo + best_local) as f64 + offset;
        }
    }
    (lo + best_local) as f64
}

/// High-precision decimated YIN pitch detector for 6/7/8-string guitar & bass Dry DI.
///
/// Applies DC removal, 4th-order Butterworth anti-aliasing low-pass (~2.2 kHz), and
/// decimation down to <= 8 kHz before YIN correlation — cutting O(N^2) CPU cost by ~36x
/// while extending stable low-end tracking down to 30 Hz (8-string F#1 / Drop E1 / bass B0).
#[expect(
    clippy::too_many_lines,
    reason = "Single linear YIN pitch pipeline (DC removal, AA filter, decimation, CMND, octave check)"
)]
pub fn detect_guitar_pitch(
    samples: &[f32],
    sample_rate: f64,
    min_rms: f32,
) -> Option<NativePitchEvent> {
    let raw_n = samples.len();
    if raw_n < 1024 || sample_rate <= 0.0 {
        return None;
    }

    // Remove DC offset so low-level Dry DI legato notes never bias RMS or YIN differences.
    let mut sum = 0.0_f64;
    for &s in samples {
        sum += f64::from(s);
    }
    let mean = sum / raw_n as f64;

    let mut sum_sq = 0.0_f64;
    for &s in samples {
        let c = f64::from(s) - mean;
        sum_sq += c * c;
    }
    let rms = (sum_sq / raw_n as f64).sqrt() as f32;
    if rms < min_rms {
        return None;
    }

    // Decimate to <= 8 kHz after 4th-order Butterworth anti-aliasing low-pass filtering.
    let decim_factor = ((sample_rate / TARGET_INTERNAL_RATE_HZ).ceil() as usize).max(1);
    let internal_sr = sample_rate / decim_factor as f64;
    let cutoff = AA_CUTOFF_HZ.min(internal_sr * 0.45);

    let signal: Vec<f64> = if decim_factor > 1 {
        let mut lp1 = LowpassBiquad::new(cutoff, sample_rate, BUTTERWORTH_Q1);
        let mut lp2 = LowpassBiquad::new(cutoff, sample_rate, BUTTERWORTH_Q2);
        let mut decimated = Vec::with_capacity(raw_n / decim_factor + 1);
        for (idx, &s) in samples.iter().enumerate() {
            let filtered = lp2.process(lp1.process(f64::from(s) - mean));
            if (idx + 1) % decim_factor == 0 {
                decimated.push(filtered);
            }
        }
        // Trim initial filter transient (first ~16 decimated samples) when buffer is long enough.
        if decimated.len() > 256 {
            decimated.drain(0..16);
        }
        decimated
    } else {
        samples.iter().map(|&s| f64::from(s) - mean).collect()
    };

    let n = signal.len();
    let half = n / 2;
    let min_tau = ((internal_sr / MAX_FREQ_HZ).floor() as usize).max(2);
    let max_tau = ((internal_sr / MIN_FREQ_HZ).ceil() as usize).min(half.saturating_sub(2));
    if min_tau >= max_tau {
        return None;
    }

    // Step 1 & 2: Difference function + Cumulative Mean Normalized Difference (CMND)
    let mut cmnd = vec![1.0_f64; max_tau + 1];
    let mut running_sum = 0.0_f64;

    for tau in 1..=max_tau {
        let mut d = 0.0_f64;
        for j in 0..half {
            let delta = signal[j] - signal[j + tau];
            d += delta * delta;
        }
        running_sum += d;
        cmnd[tau] = if running_sum > 1e-12 {
            d * (tau as f64) / running_sum
        } else {
            1.0
        };
    }

    // Step 3: Absolute threshold search for first dip below YIN_THRESHOLD
    let mut best_tau: Option<usize> = None;
    let mut tau = min_tau;
    while tau < max_tau {
        if cmnd[tau] < YIN_THRESHOLD {
            while tau + 1 < max_tau && cmnd[tau + 1] < cmnd[tau] {
                tau += 1;
            }
            best_tau = Some(tau);
            break;
        }
        tau += 1;
    }

    // Fallback to global CMND minimum if a brief legato transition stayed just above YIN_THRESHOLD
    let mut tau_idx = best_tau.unwrap_or_else(|| {
        let mut min_i = min_tau;
        let mut min_v = cmnd[min_tau];
        for (i, &v) in cmnd.iter().enumerate().take(max_tau).skip(min_tau + 1) {
            if v < min_v {
                min_v = v;
                min_i = i;
            }
        }
        min_i
    });

    // Sub-harmonic (octave-down) check: guitar hammer-ons frequently excite a stronger 2nd harmonic
    // than fundamental, causing YIN to trigger at tau/2. Compare parabolically interpolated minima
    // so high notes whose fractional period sits near *.5 at 8 kHz (e.g. F5 = 698.5 Hz, tau = 11.45)
    // never falsely drop an octave when 2*tau lands near an integer sample.
    let (first_lag, first_val) = parabolic_minimum(&cmnd, tau_idx);
    let double_center = (first_lag * 2.0).round() as usize;
    if double_center + 2 < max_tau {
        let lo = double_center.saturating_sub(2).max(min_tau);
        let hi = (double_center + 2).min(max_tau - 1);
        let mut best_2x = double_center;
        let mut best_2x_val = cmnd[double_center];
        for (i, &v) in cmnd.iter().enumerate().take(hi + 1).skip(lo) {
            if v < best_2x_val {
                best_2x_val = v;
                best_2x = i;
            }
        }
        let (_, second_val) = parabolic_minimum(&cmnd, best_2x);
        if second_val < first_val * 0.55 && (first_val - second_val) > 0.05 {
            tau_idx = best_2x;
        }
    }

    let (better_tau, final_val) = parabolic_minimum(&cmnd, tau_idx);
    let clarity = (1.0 - final_val).clamp(0.0, 1.0);
    if clarity < MIN_CLARITY {
        return None;
    }

    // Refine high-fret lags (< 64 decimated samples, i.e. > ~250 Hz) at full sample rate for sub-cent precision.
    let frequency = if decim_factor > 1 && better_tau < 64.0 {
        sample_rate
            / refine_high_freq_lag(
                samples,
                mean,
                better_tau * decim_factor as f64,
                decim_factor,
            )
    } else {
        internal_sr / better_tau
    };
    if !(MIN_FREQ_HZ..=MAX_FREQ_HZ).contains(&frequency) {
        return None;
    }

    let (midi_note, cents, _) = pitch_relative_to_a4(frequency, 440.0);

    Some(NativePitchEvent {
        midi_note,
        frequency: (frequency * 100.0).round() / 100.0,
        cents: (cents * 10.0).round() / 10.0,
        clarity: (clarity * 100.0).round() / 100.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn make_guitar_wave(freq: f32, sr: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = i as f32 / sr;
                0.12 * (TAU * freq * t).sin()
                    + 0.05 * (TAU * freq * 2.0 * t).sin()
                    + 0.02 * (TAU * freq * 3.0 * t).sin()
            })
            .collect()
    }

    #[test]
    fn detects_guitar_low_e_and_a_notes_accurately() {
        let sr = 48_000.0;
        let e2 = detect_guitar_pitch(&make_guitar_wave(82.41, sr as f32, 3840), sr, 0.008)
            .expect("should detect E2");
        assert_eq!(e2.midi_note, 40);
        assert!(e2.cents.abs() < 6.0);

        let a3 = detect_guitar_pitch(&make_guitar_wave(220.0, sr as f32, 3840), sr, 0.008)
            .expect("should detect A3");
        assert_eq!(a3.midi_note, 57);
        assert!(a3.cents.abs() < 6.0);
    }

    #[test]
    fn detects_7_and_8_string_low_notes_with_decimated_yin() {
        let sr = 48_000.0;
        // 7-string B1 = 61.74 Hz (MIDI 35)
        let b1 = detect_guitar_pitch(&make_guitar_wave(61.74, sr as f32, 3840), sr, 0.005)
            .expect("should detect 7-string B1");
        assert_eq!(b1.midi_note, 35);
        assert!(b1.cents.abs() < 8.0);

        // 8-string F#1 = 46.25 Hz (MIDI 30)
        let fs1 = detect_guitar_pitch(&make_guitar_wave(46.25, sr as f32, 3840), sr, 0.005)
            .expect("should detect 8-string F#1");
        assert_eq!(fs1.midi_note, 30);
        assert!(fs1.cents.abs() < 10.0);

        // Drop E1 / 4-string bass E1 = 41.20 Hz (MIDI 28)
        let e1 = detect_guitar_pitch(&make_guitar_wave(41.20, sr as f32, 3840), sr, 0.005)
            .expect("should detect Drop E1");
        assert_eq!(e1.midi_note, 28);
        assert!(e1.cents.abs() < 12.0);
    }

    #[test]
    fn detects_soft_hammer_on_with_dominant_second_harmonic() {
        let sr = 48_000.0;
        let freq = 293.66_f32; // D4 (MIDI 62, G string fret 7)
        let samples: Vec<f32> = (0..3840)
            .map(|i| {
                let t = i as f32 / sr as f32;
                0.004 * (TAU * freq * t).sin()
                    + 0.0085 * (TAU * freq * 2.0 * t).sin()
                    + 0.002 * (TAU * freq * 3.0 * t).sin()
            })
            .collect();

        let detected =
            detect_guitar_pitch(&samples, sr, 0.0025).expect("should detect soft hammer-on D4");
        assert_eq!(detected.midi_note, 62);
    }

    #[test]
    fn tracks_all_high_frets_e2_to_e6_and_f5_unison_bend_without_octave_drop() {
        for sr in [48_000.0_f64, 44_100.0_f64] {
            for midi in 40..=88 {
                let freq = 440.0 * 2.0_f64.powf(f64::from(midi - 69) / 12.0);
                let wave = make_guitar_wave(freq as f32, sr as f32, 3840);
                let detected = detect_guitar_pitch(&wave, sr, 0.004)
                    .unwrap_or_else(|| panic!("should detect midi={midi} at sr={sr}"));
                assert_eq!(detected.midi_note, midi, "midi mismatch at sr={sr}");
                assert!(
                    detected.cents.abs() < 2.5,
                    "cents error too high ({}) for midi={midi} at sr={sr}",
                    detected.cents
                );
            }
        }

        // Regression: Hold e-13 (F5 = 698.46 Hz) + Bend B-16 and Hold B-14 (C#5 = 554.37 Hz) + Bend G-16
        // across both near-unison bends and all 12 relative string phases with bright bridge-humbucker harmonics.
        let sr = 48_000.0_f64;
        let bridge_harms = [0.06_f32, 0.14, 0.12, 0.08, 0.05];
        for (target_midi, base_midi) in [(77_i32, 75_i32), (73_i32, 71_i32)] {
            let f_target = 440.0 * 2.0_f64.powf(f64::from(target_midi - 69) / 12.0);
            let f_base = 440.0 * 2.0_f64.powf(f64::from(base_midi - 69) / 12.0);
            for bend_cents in [185.0_f64, 190.0, 195.0, 200.0, 205.0] {
                let f_bend = f_base * 2.0_f64.powf(bend_cents / 1200.0);
                let a = make_guitar_wave(f_target as f32, sr as f32, 3840);
                let b = make_guitar_wave(f_bend as f32, sr as f32, 3840);
                let mix: Vec<f32> = a.iter().zip(b.iter()).map(|(x, y)| x + y).collect();
                let detected = detect_guitar_pitch(&mix, sr, 0.004).unwrap_or_else(|| {
                    panic!("should detect unison midi={target_midi} at {bend_cents}c")
                });
                assert_eq!(
                    detected.midi_note, target_midi,
                    "octave drop at unison {bend_cents}c"
                );
                assert!(detected.cents.abs() < 12.0);
            }

            let mut exact_locks = 0;
            let mut octave_drops = 0;
            for p in 0..12 {
                let phase = (p as f32 / 12.0) * TAU;
                let mix: Vec<f32> = (0..3840)
                    .map(|i| {
                        let t = i as f32 / sr as f32;
                        let mut s = 0.0_f32;
                        for (idx, &amp) in bridge_harms.iter().enumerate() {
                            let h = (idx + 1) as f32;
                            s += amp * (TAU * f_target as f32 * h * t).sin()
                                + amp * (TAU * f_target as f32 * h * t + phase * h).sin();
                        }
                        s
                    })
                    .collect();
                let detected = detect_guitar_pitch(&mix, sr, 0.004)
                    .unwrap_or_else(|| panic!("should detect unison midi={target_midi} phase={p}"));
                let err_cents = 1200.0 * (detected.frequency / f_target).log2();
                if err_cents.abs() < 10.0 {
                    exact_locks += 1;
                }
                if err_cents < -600.0 {
                    octave_drops += 1;
                }
            }
            assert_eq!(
                octave_drops, 0,
                "octave drops on bright unison midi={target_midi}"
            );
            assert!(
                exact_locks >= 11,
                "expected >=11/12 phase locks on midi={target_midi}, got {exact_locks}"
            );
        }
    }

    #[test]
    fn rejects_silence_and_uncorrelated_noise() {
        let sr = 48_000.0;
        let silence = vec![0.0_f32; 3840];
        assert!(detect_guitar_pitch(&silence, sr, 0.0025).is_none());

        // Deterministic pseudo-random white noise
        let mut seed: u32 = 0x1234_5678;
        let noise: Vec<f32> = (0..3840)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed as f32 / u32::MAX as f32) * 2.0 - 1.0) * 0.08
            })
            .collect();
        assert!(detect_guitar_pitch(&noise, sr, 0.0025).is_none());
    }
}
