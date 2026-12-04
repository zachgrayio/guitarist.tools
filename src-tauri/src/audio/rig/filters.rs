//! Biquads computed exactly as the Web Audio spec's `BiquadFilterNode` does, so the desktop live
//! rig sounds like the browser chain it mirrors. Two spec conventions differ from the RBJ cookbook:
//! lowpass/highpass `q` is a resonance in dB (linear Q = 10^(q/20)), and shelves ignore `q`
//! (fixed slope S = 1). Peaking uses a plain linear Q.

use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BiquadKind {
    Lowpass,
    Highpass,
    Peaking,
    Lowshelf,
    Highshelf,
    Allpass,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    /// A pass-through filter (unity, no state).
    pub const fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    pub fn new(kind: BiquadKind, sample_rate: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        let nyquist = sample_rate / 2.0;
        let f = (freq / nyquist).clamp(1e-6, 1.0);
        let w0 = PI * f;
        let (sin, cos) = w0.sin_cos();
        let a = 10f64.powf(gain_db / 40.0);

        let (b0, b1, b2, a0, a1, a2) = match kind {
            BiquadKind::Lowpass | BiquadKind::Highpass => {
                let alpha = sin / (2.0 * 10f64.powf(q / 20.0));
                let (b0, b1) = if kind == BiquadKind::Lowpass {
                    ((1.0 - cos) / 2.0, 1.0 - cos)
                } else {
                    (f64::midpoint(1.0, cos), -(1.0 + cos))
                };
                (b0, b1, b0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
            }
            BiquadKind::Allpass => {
                let alpha = sin / (2.0 * q.max(1e-4));
                (
                    1.0 - alpha,
                    -2.0 * cos,
                    1.0 + alpha,
                    1.0 + alpha,
                    -2.0 * cos,
                    1.0 - alpha,
                )
            }
            BiquadKind::Peaking => {
                let alpha = sin / (2.0 * q.max(1e-4));
                (
                    1.0 + alpha * a,
                    -2.0 * cos,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos,
                    1.0 - alpha / a,
                )
            }
            BiquadKind::Lowshelf | BiquadKind::Highshelf => {
                // S = 1  =>  alpha = sin/2 * sqrt(2)
                let alpha = sin / 2.0 * 2f64.sqrt();
                let k = 2.0 * a.sqrt() * alpha;
                if kind == BiquadKind::Lowshelf {
                    (
                        a * ((a + 1.0) - (a - 1.0) * cos + k),
                        2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                        a * ((a + 1.0) - (a - 1.0) * cos - k),
                        (a + 1.0) + (a - 1.0) * cos + k,
                        -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                        (a + 1.0) + (a - 1.0) * cos - k,
                    )
                } else {
                    (
                        a * ((a + 1.0) + (a - 1.0) * cos + k),
                        -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                        a * ((a + 1.0) + (a - 1.0) * cos - k),
                        (a + 1.0) - (a - 1.0) * cos + k,
                        2.0 * ((a - 1.0) - (a + 1.0) * cos),
                        (a + 1.0) - (a - 1.0) * cos - k,
                    )
                }
            }
        };

        Self {
            b0: (b0 / a0) as f32,
            b1: (b1 / a0) as f32,
            b2: (b2 / a0) as f32,
            a1: (a1 / a0) as f32,
            a2: (a2 / a0) as f32,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    /// Swaps in new coefficients while keeping the filter state, so parameter changes don't click.
    pub const fn retune(&mut self, other: Self) {
        self.b0 = other.b0;
        self.b1 = other.b1;
        self.b2 = other.b2;
        self.a1 = other.a1;
        self.a2 = other.a2;
    }

    /// Direct form I, as Chromium's `Biquad` uses: it stays stable when coefficients change
    /// every sample (the phaser), where transposed form II's state no longer fits the new filter.
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let mut y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        // Flush denormals that build up in long silent tails.
        if y.abs() < 1e-20 {
            y = 0.0;
        }
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    /// Magnitude response at `freq`.
    #[cfg(test)]
    pub fn magnitude_at(&self, sample_rate: f64, freq: f64) -> f64 {
        let w = 2.0 * PI * freq / sample_rate;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let (b0, b1, b2, a1, a2) = (
            f64::from(self.b0),
            f64::from(self.b1),
            f64::from(self.b2),
            f64::from(self.a1),
            f64::from(self.a2),
        );
        let num_re = b0 + b1 * c1 + b2 * c2;
        let num_im = -(b1 * s1 + b2 * s2);
        let den_re = 1.0 + a1 * c1 + a2 * c2;
        let den_im = -(a1 * s1 + a2 * s2);
        ((num_re * num_re + num_im * num_im) / (den_re * den_re + den_im * den_im)).sqrt()
    }
}

/// First-order DC blocker matching the NAM worklet's (`y = x - x1 + 0.996 * y1`).
#[derive(Debug, Clone, Copy, Default)]
pub struct DcBlocker {
    prev_in: f32,
    prev_out: f32,
}

impl DcBlocker {
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = x - self.prev_in + 0.996 * self.prev_out;
        self.prev_in = x;
        self.prev_out = y;
        y
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    fn db(x: f64) -> f64 {
        20.0 * x.log10()
    }

    #[test]
    fn lowpass_q_is_in_db_like_web_audio() {
        // Web Audio: Q=0 dB means the response at the cutoff is 0 dB... of the resonance term,
        // i.e. linear Q = 1, which is -0 dB at fc for a 2nd-order section with Q = 1.
        let lp = Biquad::new(BiquadKind::Lowpass, SR, 1000.0, 0.0, 0.0);
        assert!((db(lp.magnitude_at(SR, 1000.0)) - 0.0).abs() < 0.05);
        // Q = 0.71 dB (what the cab chain passes) → linear 1.085 → about +0.71 dB at fc.
        let cab_lp = Biquad::new(BiquadKind::Lowpass, SR, 8600.0, 0.71, 0.0);
        assert!((db(cab_lp.magnitude_at(SR, 8600.0)) - 0.71).abs() < 0.05);
        assert!(
            (db(cab_lp.magnitude_at(SR, 50.0))).abs() < 0.01,
            "unity in the passband"
        );
    }

    #[test]
    fn highpass_blocks_dc_and_passes_highs() {
        let hp = Biquad::new(BiquadKind::Highpass, SR, 82.0, 0.71, 0.0);
        assert!(hp.magnitude_at(SR, 5.0) < 0.01);
        assert!((db(hp.magnitude_at(SR, 5000.0))).abs() < 0.01);
    }

    #[test]
    fn peaking_hits_its_gain_at_center() {
        let pk = Biquad::new(BiquadKind::Peaking, SR, 250.0, 1.05, -1.6);
        assert!((db(pk.magnitude_at(SR, 250.0)) + 1.6).abs() < 0.01);
        assert!((db(pk.magnitude_at(SR, 15_000.0))).abs() < 0.05);
    }

    #[test]
    fn shelves_reach_full_gain_at_their_ends() {
        let low = Biquad::new(BiquadKind::Lowshelf, SR, 135.0, 1.0, 9.0);
        assert!((db(low.magnitude_at(SR, 5.0)) - 9.0).abs() < 0.05);
        assert!((db(low.magnitude_at(SR, 15_000.0))).abs() < 0.05);
        let high = Biquad::new(BiquadKind::Highshelf, SR, 2600.0, 1.0, -9.0);
        assert!((db(high.magnitude_at(SR, 20_000.0)) + 9.0).abs() < 0.3);
        assert!((db(high.magnitude_at(SR, 20.0))).abs() < 0.05);
    }

    #[test]
    fn allpass_is_flat() {
        let ap = Biquad::new(BiquadKind::Allpass, SR, 920.0, 1.6, 0.0);
        for f in [50.0, 920.0, 5000.0, 18_000.0] {
            assert!((ap.magnitude_at(SR, f) - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn shelf_ignores_q() {
        let a = Biquad::new(BiquadKind::Lowshelf, SR, 135.0, 0.3, 6.0);
        let b = Biquad::new(BiquadKind::Lowshelf, SR, 135.0, 5.0, 6.0);
        assert_eq!(a, b);
    }

    #[test]
    fn time_domain_matches_magnitude() {
        let mut lp = Biquad::new(BiquadKind::Lowpass, SR, 1000.0, 0.0, 0.0);
        let mut peak = 0.0f32;
        for i in 0..48_000 {
            let x = (2.0 * std::f32::consts::PI * 10_000.0 * i as f32 / SR as f32).sin();
            let y = lp.process(x);
            if i > 24_000 {
                peak = peak.max(y.abs());
            }
        }
        let expected = lp.magnitude_at(SR, 10_000.0) as f32;
        assert!((peak - expected).abs() < 0.005, "peak {peak} vs {expected}");
    }

    #[test]
    fn dc_blocker_removes_offset() {
        let mut dc = DcBlocker::default();
        let mut y = 0.0;
        for _ in 0..48_000 {
            y = dc.process(0.5);
        }
        assert!(y.abs() < 1e-4);
    }
}
