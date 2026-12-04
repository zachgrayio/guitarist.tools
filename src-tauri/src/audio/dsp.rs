use std::f32::consts::TAU;

/// Channel selector for any single- or multi-channel USB audio interface or guitar amp modeler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelSelect {
    Auto,
    Ch12,
    Ch34,
    Ch56,
    Ch78,
    Single(usize),
}

impl ChannelSelect {
    /// Extracts the active audio sample without halving mono DI signals when a paired channel is silent.
    /// In `Auto` mode, scans every active channel in the frame and picks the strongest signal so any
    /// interface or modeler (Ch 1, Ch 2 Hi-Z, Ch 3-4 DI, Ch 5-6, Ch 7-8) works out of the box.
    pub fn extract(&self, frame: &[f32]) -> f32 {
        let len = frame.len();
        if len == 0 {
            return 0.0;
        }
        match *self {
            Self::Auto => frame
                .iter()
                .copied()
                .max_by(|a, b| a.abs().total_cmp(&b.abs()))
                .unwrap_or(0.0),
            Self::Ch78 if len >= 8 => pick_stronger(frame[6], frame[7]),
            Self::Ch78 if len >= 7 => frame[6],
            Self::Ch56 if len >= 6 => pick_stronger(frame[4], frame[5]),
            Self::Ch56 if len >= 5 => frame[4],
            Self::Ch34 if len >= 4 => pick_stronger(frame[2], frame[3]),
            Self::Ch34 if len >= 3 => frame[2],
            Self::Ch12 if len >= 2 => pick_stronger(frame[0], frame[1]),
            Self::Single(idx) if idx < len => frame[idx],
            _ => frame
                .iter()
                .copied()
                .max_by(|a, b| a.abs().total_cmp(&b.abs()))
                .unwrap_or(0.0),
        }
    }
}

#[inline]
fn pick_stronger(a: f32, b: f32) -> f32 {
    if a.abs() >= b.abs() { a } else { b }
}

/// Asymmetric peak-tracking envelope state for one onset detection band.
struct BandEnvelope {
    fast: f32,
    slow: f32,
    peak_since_attack: f32,
    valley_since_peak: f32,
    armed: bool,
}

impl BandEnvelope {
    const fn new() -> Self {
        Self {
            fast: 0.0,
            slow: 0.0,
            peak_since_attack: 0.0,
            valley_since_peak: 0.0,
            armed: true,
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        input: f32,
        fast_atk: f32,
        fast_rel: f32,
        slow_atk: f32,
        slow_rel: f32,
        rearm_ratio: f32,
        threshold: f32,
        can_rearm: bool,
    ) {
        self.fast = if input > self.fast {
            fast_atk * self.fast + (1.0 - fast_atk) * input
        } else {
            fast_rel * self.fast + (1.0 - fast_rel) * input
        };
        // Track `self.fast` (not raw rectified input) so fast/slow converges to ~1.0 during steady sustain
        // while fast downward release (4ms) lets slow drop cleanly into palm-mute dips before soft upstrokes.
        self.slow = if self.fast > self.slow {
            slow_atk * self.slow + (1.0 - slow_atk) * self.fast
        } else {
            slow_rel * self.slow + (1.0 - slow_rel) * self.fast
        };

        if !self.armed {
            if self.fast > self.peak_since_attack {
                self.peak_since_attack = self.fast;
            }
            if can_rearm
                && (self.fast < self.peak_since_attack * rearm_ratio
                    || self.fast < threshold * 0.50)
            {
                self.armed = true;
                self.valley_since_peak = self.fast;
            }
        } else if self.fast < self.valley_since_peak {
            self.valley_since_peak = self.fast;
        }
    }

    #[inline]
    fn is_onset(&self, threshold: f32, rise_ratio: f32, valley_mult: f32) -> bool {
        self.armed
            && self.fast >= threshold
            && self.fast > self.slow * rise_ratio
            && self.fast > self.valley_since_peak * valley_mult + threshold * 0.20
    }

    #[inline]
    const fn disarm(&mut self) {
        self.peak_since_attack = self.fast;
        self.valley_since_peak = self.fast;
        self.armed = false;
    }
}

/// Real-time, zero-allocation dual-band pick-attack onset detector tuned from 40 to 220 BPM.
/// - Band 1 (2nd-order ~1.4 kHz high-pass): catches soft rapid 16th-note upstrokes over ringing low-E sustain.
/// - Band 2 (full-band asymmetric 0.8ms attack / 18ms release): matches UI peak scale while eliminating
///   82 Hz low-E cycle ripple (12.1 ms period) so sustained notes never double-trigger on sustain tails.
pub struct OnsetDetector {
    sample_rate: f64,
    hp1_prev_x: f32,
    hp1_prev_y: f32,
    hp2_prev_x: f32,
    hp2_prev_y: f32,
    hf_band: BandEnvelope,
    fb_band: BandEnvelope,
    sample_counter: u64,
    last_attack_sample: i64,
}

impl OnsetDetector {
    pub const fn new(sample_rate: f64) -> Self {
        Self {
            sample_rate: sample_rate.max(8000.0),
            hp1_prev_x: 0.0,
            hp1_prev_y: 0.0,
            hp2_prev_x: 0.0,
            hp2_prev_y: 0.0,
            hf_band: BandEnvelope::new(),
            fb_band: BandEnvelope::new(),
            sample_counter: 0,
            last_attack_sample: -1_000_000,
        }
    }

    /// Processes a single sample. Returns `Some(strength)` on the exact sample of a pick onset.
    pub fn process_sample(&mut self, x: f32, threshold: f32, min_debounce_sec: f64) -> Option<f32> {
        let sr = self.sample_rate;
        let hf_atk = (-1.0 / (sr * 0.0008)).exp() as f32;
        let hf_rel = (-1.0 / (sr * 0.018)).exp() as f32;
        let hf_slow_atk = (-1.0 / (sr * 0.024)).exp() as f32;
        let hf_slow_rel = (-1.0 / (sr * 0.004)).exp() as f32;

        let fb_atk = (-1.0 / (sr * 0.0008)).exp() as f32;
        let fb_rel = (-1.0 / (sr * 0.028)).exp() as f32;
        let fb_slow_atk = (-1.0 / (sr * 0.028)).exp() as f32;
        let fb_slow_rel = (-1.0 / (sr * 0.004)).exp() as f32;

        let debounce_samples = (min_debounce_sec * sr).round() as i64;
        let idx = self.sample_counter.cast_signed();
        self.sample_counter += 1;
        let is_debounced = idx - self.last_attack_sample >= debounce_samples;

        let hp_alpha = 0.84_f32;
        let hp1 = hp_alpha * (self.hp1_prev_y + x - self.hp1_prev_x);
        self.hp1_prev_x = x;
        self.hp1_prev_y = hp1;

        let hp2 = hp_alpha * (self.hp2_prev_y + hp1 - self.hp2_prev_x);
        self.hp2_prev_x = hp1;
        self.hp2_prev_y = hp2;

        self.hf_band.update(
            hp2.abs() * 1.6,
            hf_atk,
            hf_rel,
            hf_slow_atk,
            hf_slow_rel,
            0.62,
            threshold,
            is_debounced,
        );
        self.fb_band.update(
            x.abs(),
            fb_atk,
            fb_rel,
            fb_slow_atk,
            fb_slow_rel,
            0.60,
            threshold,
            is_debounced,
        );

        let hf_hit = self.hf_band.is_onset(threshold, 1.38, 1.50);
        let fb_hit = self.fb_band.is_onset(threshold, 1.38, 1.55);

        if (hf_hit || fb_hit) && is_debounced {
            self.last_attack_sample = idx;
            let env = self.fb_band.fast.max(self.hf_band.fast);
            self.hf_band.disarm();
            self.fb_band.disarm();
            let strength = (env / (threshold * 3.0).max(0.05)).min(1.0);
            Some(strength)
        } else {
            None
        }
    }

    /// Returns `(fast_env, slow_env, armed)` snapshot for offline onset diagnostics.
    #[inline]
    pub const fn telemetry(&self) -> (f32, f32, bool) {
        (
            self.fb_band.fast.max(self.hf_band.fast),
            self.fb_band.slow.max(self.hf_band.slow),
            self.fb_band.armed || self.hf_band.armed,
        )
    }
}

/// Zero-allocation woodblock/click oscillator rendered directly inside the CoreAudio output callback.
pub struct ClickVoice {
    remaining_samples: u32,
    total_samples: u32,
    phase: f32,
    start_freq: f32,
    end_freq: f32,
    gain: f32,
    is_chirp: bool,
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

/// Writes the metronome click strictly to the primary stereo monitoring pair (Ch 1–2)
/// and silences auxiliary output channels (Ch 3–4, Ch 5–8) so multi-channel USB guitar
/// modelers (e.g. Fractal AM4 / FM3 / FM9, Line 6 Helix, Quad Cortex) never receive
/// metronome audio on their USB Reamp / amp-input channels.
#[inline]
pub fn write_stereo_monitor_frame<T: Copy>(frame: &mut [T], signal: T, silence: T) {
    for (ch_idx, ch_sample) in frame.iter_mut().enumerate() {
        *ch_sample = if ch_idx < 2 { signal } else { silence };
    }
}

/// Computes median and sample standard deviation (jitter) for a slice of millisecond readings.
pub fn summarize_latency_ms(readings: &[f64]) -> (f64, f64) {
    if readings.is_empty() {
        return (0.0, 0.0);
    }
    let mut sorted = readings.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    let median = if sorted.len().is_multiple_of(2) {
        f64::midpoint(sorted[mid - 1], sorted[mid])
    } else {
        sorted[mid]
    };

    let mean = readings.iter().sum::<f64>() / readings.len() as f64;
    let variance = readings
        .iter()
        .map(|v| {
            let d = v - mean;
            d * d
        })
        .sum::<f64>()
        / readings.len() as f64;

    (
        (median * 100.0).round() / 100.0,
        (variance.sqrt() * 100.0).round() / 100.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_am4_mono_di_without_halving_amplitude() {
        // Mono Dry DI on Ch 3 while Ch 4 is silent
        let frame = [0.6_f32, 0.5, -0.18, 0.0];
        assert!((ChannelSelect::Ch34.extract(&frame) - (-0.18)).abs() < 1e-6);
        assert!((ChannelSelect::Ch12.extract(&frame) - 0.6).abs() < 1e-6);

        // Auto picks active guitar channel across any 2ch/4ch/8ch interface (e.g. Focusrite Ch 2, Helix Ch 7)
        let focusrite_ch2 = [0.001_f32, -0.42];
        assert!((ChannelSelect::Auto.extract(&focusrite_ch2) - (-0.42)).abs() < 1e-6);
        let helix_ch7 = [0.0_f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.31, 0.0];
        assert!((ChannelSelect::Auto.extract(&helix_ch7) - 0.31).abs() < 1e-6);
        assert!((ChannelSelect::Ch78.extract(&helix_ch7) - 0.31).abs() < 1e-6);
    }

    #[test]
    fn detects_all_three_hits_of_165bpm_palm_muted_gallop_with_ringing_low_e() {
        let sr = 48_000.0;
        let mut det = OnsetDetector::new(sr);
        // 165 BPM gallop: D at 0.050s, D at 0.232s (+182ms), softer U at 0.323s (+91ms)
        let strike_times = [0.050_f64, 0.232, 0.323];
        let strike_gains = [0.14_f32, 0.13, 0.085]; // Upstroke 35% softer on Dry DI!
        let mut detected_times = Vec::new();

        for i in 0..24_000 {
            let t = f64::from(i) / sr;
            let mut sample = 0.0_f32;
            for (&st, &gain) in strike_times.iter().zip(strike_gains.iter()) {
                if t >= st {
                    let dt = (t - st) as f32;
                    // Ringing palm-muted 82.4 Hz low-E body + short 2.4kHz pick attack burst
                    let body = (TAU * 82.4 * dt).sin() * (-dt * 12.0).exp() * gain * 0.9;
                    let pick = (TAU * 2400.0 * dt).sin() * (-dt * 280.0).exp() * gain * 0.85;
                    sample += body + pick;
                }
            }
            if det.process_sample(sample, 0.015, 0.045).is_some() {
                detected_times.push(t);
            }
        }

        assert_eq!(
            detected_times.len(),
            3,
            "Expected all 3 gallop strikes, got {detected_times:?}"
        );
        for (got, expected) in detected_times.iter().zip(strike_times.iter()) {
            let err_ms = ((got - expected) * 1000.0).abs();
            assert!(err_ms < 2.5, "Onset error too high: {err_ms:.2}ms");
        }
    }

    #[test]
    fn never_false_triggers_on_45bpm_ringing_low_e_sustain_or_swallows_soft_upstroke() {
        let sr = 48_000.0;
        let mut det = OnsetDetector::new(sr);
        // Reproduces real Fractal AM4 45 BPM Dry DI recording:
        // loud 82.4 Hz low-E ringing for 220ms -> palm mute -> soft upstroke -> loud downstroke
        let strike_times = [0.100_f64, 0.340, 0.590];
        let strike_gains = [0.14_f32, 0.06, 0.14];
        let mut detected_times = Vec::new();

        for i in 0..48_000 {
            let t = f64::from(i) / sr;
            let mut sample = 0.0_f32;
            for (idx, (&st, &gain)) in strike_times.iter().zip(strike_gains.iter()).enumerate() {
                if t >= st {
                    let dt = (t - st) as f32;
                    // Mute first note cleanly right before the soft upstroke at 0.340s
                    let mute = if idx == 0 && t >= 0.300 { 0.0 } else { 1.0 };
                    let body = (TAU * 82.4 * dt).sin() * (-dt * 4.5).exp() * gain * mute;
                    let pick = (TAU * 2200.0 * dt).sin() * (-dt * 260.0).exp() * gain * 0.45 * mute;
                    sample += body + pick;
                }
            }
            if det.process_sample(sample, 0.015, 0.075).is_some() {
                detected_times.push(t);
            }
        }

        assert_eq!(
            detected_times.len(),
            3,
            "Expected exactly 3 attacks with zero sustain double-triggers, got {detected_times:?}"
        );
        for (got, expected) in detected_times.iter().zip(strike_times.iter()) {
            let err_ms = ((got - expected) * 1000.0).abs();
            assert!(err_ms < 3.0, "Onset error too high: {err_ms:.2}ms");
        }
    }

    #[test]
    fn never_double_triggers_on_ringing_drop_d_power_chord_or_delayed_hf_sustain() {
        let sr = 48_000.0;
        let mut det = OnsetDetector::new(sr);
        let mut detected = Vec::new();

        // 2 seconds of ringing Drop-D power chord (73.42 Hz + 110 Hz + 146.83 Hz) with 36.6 Hz beating
        // plus high-frequency string harmonic sustain starting 5ms after the fundamental.
        for i in 0..96_000 {
            let t = f64::from(i) / sr;
            let sample = if t >= 0.1 {
                let dt = (t - 0.1) as f32;
                let decay = (-dt / 0.8).exp();
                let chord = 0.18
                    * decay
                    * (0.50 * (TAU * 73.42 * dt).sin()
                        + 0.35 * (TAU * 110.0 * dt).sin()
                        + 0.25 * (TAU * 146.83 * dt).sin());
                let hf_sustain = if dt >= 0.005 {
                    0.015 * (-dt / 0.3).exp() * (TAU * 2100.0 * dt).sin()
                } else {
                    0.0
                };
                chord + hf_sustain
            } else {
                0.0
            };
            if det.process_sample(sample, 0.015, 0.075).is_some() {
                detected.push(t);
            }
        }

        assert_eq!(
            detected.len(),
            1,
            "Expected exactly 1 attack on a sustained ringing power chord, got {detected:?}"
        );
    }

    #[test]
    fn summarizes_loopback_median_and_jitter() {
        let (med, jitter) = summarize_latency_ms(&[4.2, 4.4, 4.3, 4.5, 4.3]);
        assert!((med - 4.3).abs() < 0.01);
        assert!(jitter < 0.15);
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

    #[test]
    fn routes_click_only_to_stereo_ch1_2_and_silences_reamp_channels() {
        let mut mono = [0.0_f32; 1];
        write_stereo_monitor_frame(&mut mono, 0.5, 0.0);
        assert_eq!(mono, [0.5]);

        let mut stereo = [0.0_f32; 2];
        write_stereo_monitor_frame(&mut stereo, 0.5, 0.0);
        assert_eq!(stereo, [0.5, 0.5]);

        // Fractal AM4 4-channel USB output: Ch 1-2 = Main Out, Ch 3-4 = USB Reamp (must stay silent)
        let mut am4_4ch = [9.0_f32; 4];
        write_stereo_monitor_frame(&mut am4_4ch, 0.5, 0.0);
        assert_eq!(am4_4ch, [0.5, 0.5, 0.0, 0.0]);

        // 8-channel modeler output (e.g. Helix / Axe-Fx): Ch 3-8 must stay silent
        let mut helix_8ch = [9.0_f32; 8];
        write_stereo_monitor_frame(&mut helix_8ch, -0.25, 0.0);
        assert_eq!(helix_8ch, [-0.25, -0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    }
}
