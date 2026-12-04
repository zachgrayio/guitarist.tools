//! Neural DSP-style front-of-chain guitar input noise gate.
//!
//! Runs right after input trim and before all pre-amp pedals and the NAM amp model so pickup hum
//! and interface hiss are silenced before compressors, overdrives, or high-gain captures can
//! amplify them.
//!
//! Uses a sample-rate-independent peak envelope detector, 6 dB Schmitt-trigger hysteresis, a short
//! hold stage, and fast-attack / musical-release gain smoothing to preserve pick transients while
//! preventing chatter on decaying notes and low guitar strings.

use super::chain::db_to_gain;

/// Minimum threshold on the UI slider (at or below `INPUT_GATE_OFF_DB` bypasses the gate).
pub const INPUT_GATE_MIN_DB: f32 = -90.0;
/// Maximum threshold on the UI slider.
pub const INPUT_GATE_MAX_DB: f32 = -20.0;
/// Thresholds at or below this value bypass the gate completely.
pub const INPUT_GATE_OFF_DB: f32 = -89.0;
/// Sane default for -12 dBFS guitar DI inputs: silences typical interface and pickup hum
/// (-75 to -60 dBFS) without choking soft clean picking or natural note sustain.
pub const DEFAULT_INPUT_GATE_DB: f32 = -56.0;

const HYSTERESIS_DB: f32 = 6.0;
const ENV_ATTACK_SEC: f32 = 0.0003;
const ENV_RELEASE_SEC: f32 = 0.018;
const HOLD_SEC: f32 = 0.035;
const GAIN_ATTACK_SEC: f32 = 0.0004;
const GAIN_RELEASE_SEC: f32 = 0.055;
const FLOOR_GAIN: f32 = 1e-5;

fn one_pole_coef(time_sec: f32, sample_rate: f32) -> f32 {
    let sr = sample_rate.max(8000.0);
    1.0 - (-1.0 / (time_sec * sr)).exp()
}

/// Real-time, zero-allocation input noise gate.
pub struct InputNoiseGate {
    enabled: bool,
    open_threshold: f32,
    close_threshold: f32,
    env: f32,
    is_open: bool,
    hold_samples: u32,
    hold_remaining: u32,
    gain: f32,
    env_attack_coef: f32,
    env_release_coef: f32,
    gain_attack_coef: f32,
    gain_release_coef: f32,
}

impl InputNoiseGate {
    #[must_use]
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "HOLD_SEC * sr is a small positive sample count well within u32"
        )]
        let hold_samples = (HOLD_SEC * sr).round() as u32;
        let mut gate = Self {
            enabled: false,
            open_threshold: 0.0,
            close_threshold: 0.0,
            env: 0.0,
            is_open: false,
            hold_samples,
            hold_remaining: 0,
            gain: 1.0,
            env_attack_coef: one_pole_coef(ENV_ATTACK_SEC, sr),
            env_release_coef: one_pole_coef(ENV_RELEASE_SEC, sr),
            gain_attack_coef: one_pole_coef(GAIN_ATTACK_SEC, sr),
            gain_release_coef: one_pole_coef(GAIN_RELEASE_SEC, sr),
        };
        gate.set_threshold_db(DEFAULT_INPUT_GATE_DB);
        gate
    }

    pub fn set_threshold_db(&mut self, threshold_db: f32) {
        let db = if threshold_db.is_finite() {
            threshold_db.clamp(INPUT_GATE_MIN_DB, INPUT_GATE_MAX_DB)
        } else {
            DEFAULT_INPUT_GATE_DB
        };
        if db <= INPUT_GATE_OFF_DB {
            self.enabled = false;
            self.open_threshold = 0.0;
            self.close_threshold = 0.0;
        } else {
            self.enabled = true;
            self.open_threshold = db_to_gain(db);
            self.close_threshold = db_to_gain(db - HYSTERESIS_DB);
        }
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        if !self.enabled {
            self.is_open = true;
            if self.gain < 1.0 {
                self.gain += (1.0 - self.gain) * self.gain_attack_coef;
                if self.gain > 0.9999 {
                    self.gain = 1.0;
                }
            }
            return x * self.gain;
        }

        let abs = if x.is_finite() { x.abs() } else { 0.0 };
        let env_coef = if abs > self.env {
            self.env_attack_coef
        } else {
            self.env_release_coef
        };
        self.env += (abs - self.env) * env_coef;
        if self.env < FLOOR_GAIN {
            self.env = 0.0;
        }

        if self.is_open {
            if self.env >= self.close_threshold {
                self.hold_remaining = self.hold_samples;
            } else if self.hold_remaining > 0 {
                self.hold_remaining -= 1;
            } else {
                self.is_open = false;
            }
        } else if self.env >= self.open_threshold {
            self.is_open = true;
            self.hold_remaining = self.hold_samples;
        }

        let target = if self.is_open { 1.0 } else { 0.0 };
        let gain_coef = if target > self.gain {
            self.gain_attack_coef
        } else {
            self.gain_release_coef
        };
        self.gain += (target - self.gain) * gain_coef;
        if !self.is_open && self.gain < FLOOR_GAIN {
            self.gain = 0.0;
        } else if self.is_open && self.gain > 0.9999 {
            self.gain = 1.0;
        }

        x * self.gain
    }

    /// True while the gate is enabled and actively attenuating the input signal.
    #[must_use]
    pub const fn is_clamping(&self) -> bool {
        self.enabled && self.gain < 0.95
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn sine_sample(freq: f32, amp: f32, i: usize) -> f32 {
        amp * (2.0 * std::f32::consts::PI * freq * i as f32 / SR).sin()
    }

    #[test]
    fn bypassed_at_min_threshold_passes_quiet_signal_unchanged() {
        let mut gate = InputNoiseGate::new(SR);
        gate.set_threshold_db(INPUT_GATE_MIN_DB);
        let tiny = db_to_gain(-72.0);
        for i in 0..4800 {
            let x = sine_sample(110.0, tiny, i);
            let y = gate.process(x);
            assert!((y - x).abs() < 1e-6);
        }
        assert!(!gate.is_clamping());
    }

    #[test]
    fn silences_noise_floor_below_default_threshold() {
        let mut gate = InputNoiseGate::new(SR);
        gate.set_threshold_db(DEFAULT_INPUT_GATE_DB);
        let hum = db_to_gain(-66.0);
        let mut peak_after_settle = 0.0f32;
        for i in 0..24_000 {
            let y = gate.process(sine_sample(60.0, hum, i));
            if i > 18_000 {
                peak_after_settle = peak_after_settle.max(y.abs());
            }
        }
        assert!(
            peak_after_settle < 1e-4,
            "expected -66 dBFS hum to be silenced by -56 dB gate, got peak {peak_after_settle}"
        );
        assert!(gate.is_clamping());
    }

    #[test]
    fn opens_quickly_on_guitar_transient_and_stays_open_on_low_e() {
        let mut gate = InputNoiseGate::new(SR);
        gate.set_threshold_db(-50.0);
        // Settle closed first.
        for _ in 0..24_000 {
            gate.process(0.0);
        }
        assert!(gate.is_clamping());

        // Hit a low E (82.4 Hz) at -18 dBFS — must open within ~2 ms and stay open without chatter.
        let note_amp = db_to_gain(-18.0);
        for i in 0..4800 {
            let x = sine_sample(82.41, note_amp, i);
            let y = gate.process(x);
            if i > 200 {
                assert!(
                    !gate.is_clamping(),
                    "gate chattered closed during 82 Hz note at sample {i}"
                );
                assert!((y - x).abs() < 0.02);
            }
        }
    }

    #[test]
    fn hysteresis_holds_decaying_note_between_open_and_close_thresholds() {
        let mut gate = InputNoiseGate::new(SR);
        gate.set_threshold_db(-48.0);
        // Open gate with a loud note (-16 dBFS).
        let loud = db_to_gain(-16.0);
        for i in 0..2400 {
            gate.process(sine_sample(220.0, loud, i));
        }
        assert!(!gate.is_clamping());

        // Drop into the hysteresis band (-51 dBFS: below -48 dB open, above -54 dB close).
        let mid = db_to_gain(-51.0);
        for i in 0..9600 {
            gate.process(sine_sample(220.0, mid, i));
        }
        assert!(
            !gate.is_clamping(),
            "gate should remain open inside the 6 dB hysteresis band"
        );

        // Drop well below close threshold (-70 dBFS) — gate must close smoothly after hold+release.
        let floor = db_to_gain(-70.0);
        for i in 0..24_000 {
            gate.process(sine_sample(220.0, floor, i));
        }
        assert!(
            gate.is_clamping(),
            "gate should close once signal falls below hysteresis band"
        );
    }
}
