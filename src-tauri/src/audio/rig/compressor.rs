//! Compressor modelled on Web Audio's `DynamicsCompressorNode` as Chromium implements it
//! (`DynamicsCompressorKernel`): the same static curve, which is linear up to the threshold, then
//! an exponential knee from the threshold to threshold + knee (in linear amplitude), then a
//! constant ratio, and the same automatic makeup gain, (1 / curve gain at 0 dBFS)^0.6. The
//! detector is a simpler peak envelope, and Chromium's 6 ms look-ahead is left out to keep live
//! latency down, so attacks are a little less tamed than in the browser.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorSettings {
    pub threshold_db: f32,
    pub knee_db: f32,
    pub ratio: f32,
    pub attack_sec: f32,
    pub release_sec: f32,
}

impl CompressorSettings {
    /// The browser chain's output safety limiter.
    pub const LIMITER: Self = Self {
        threshold_db: -3.0,
        knee_db: 6.0,
        ratio: 12.0,
        attack_sec: 0.002,
        release_sec: 0.08,
    };
}

fn db_to_lin(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

fn lin_to_db(x: f64) -> f64 {
    20.0 * x.max(1e-12).log10()
}

/// Chromium's static compression curve for one setting.
#[derive(Debug, Clone, Copy)]
pub struct Curve {
    linear_threshold: f64,
    knee_threshold_db: f64,
    y_knee_threshold_db: f64,
    slope: f64,
    k: f64,
}

impl Curve {
    pub fn new(s: &CompressorSettings) -> Self {
        let threshold_db = f64::from(s.threshold_db);
        let knee_db = f64::from(s.knee_db).max(0.0);
        let slope = 1.0 / f64::from(s.ratio).max(1.0);
        let mut c = Self {
            linear_threshold: db_to_lin(threshold_db),
            knee_threshold_db: threshold_db + knee_db,
            y_knee_threshold_db: 0.0,
            slope,
            k: 5.0,
        };
        c.k = c.k_at_slope(slope);
        c.y_knee_threshold_db = lin_to_db(c.knee_curve(db_to_lin(c.knee_threshold_db)));
        c
    }

    /// Linear up to the threshold, then an exponential approach (Chromium `KneeCurve`).
    fn knee_curve(&self, x: f64) -> f64 {
        if x < self.linear_threshold {
            return x;
        }
        self.linear_threshold + (1.0 - (-self.k * (x - self.linear_threshold)).exp()) / self.k
    }

    /// dB-domain slope of the knee curve at `x` (Chromium `SlopeAt`).
    fn slope_at(&self, x: f64) -> f64 {
        if x < self.linear_threshold {
            return 1.0;
        }
        let x_next = x * 1.001;
        let (in_db, in_next_db) = (lin_to_db(x), lin_to_db(x_next));
        let (out_db, out_next_db) = (
            lin_to_db(self.knee_curve(x)),
            lin_to_db(self.knee_curve(x_next)),
        );
        (out_next_db - out_db) / (in_next_db - in_db)
    }

    /// The knee sharpness whose slope at the end of the knee is `1 / ratio` (Chromium `KAtSlope`).
    fn k_at_slope(&mut self, desired: f64) -> f64 {
        let x = db_to_lin(self.knee_threshold_db);
        let (mut min_k, mut max_k, mut k) = (0.1f64, 10_000.0f64, 5.0f64);
        for _ in 0..15 {
            self.k = k;
            if self.slope_at(x) < desired {
                max_k = k;
            } else {
                min_k = k;
            }
            k = (min_k * max_k).sqrt();
        }
        k
    }

    /// Output amplitude for input amplitude `x` (Chromium `Saturate`).
    pub fn saturate(&self, x: f64) -> f64 {
        if lin_to_db(x) < self.knee_threshold_db {
            self.knee_curve(x)
        } else {
            db_to_lin(
                self.y_knee_threshold_db + self.slope * (lin_to_db(x) - self.knee_threshold_db),
            )
        }
    }

    /// Gain (≤ 1) for an input amplitude, before makeup.
    pub fn gain(&self, x: f64) -> f64 {
        if x <= self.linear_threshold {
            1.0
        } else {
            self.saturate(x) / x
        }
    }

    /// Chromium's automatic makeup gain: (1 / curve gain at full scale)^0.6.
    pub fn makeup_gain(&self) -> f64 {
        (1.0 / self.saturate(1.0)).powf(0.6)
    }
}

pub struct Compressor {
    curve: Curve,
    attack_coef: f32,
    release_coef: f32,
    makeup: f32,
    env: f32,
}

impl Compressor {
    pub fn new(sample_rate: f32, settings: CompressorSettings) -> Self {
        let sr = sample_rate.max(8000.0);
        let curve = Curve::new(&settings);
        Self {
            attack_coef: (-1.0 / (settings.attack_sec.max(1e-4) * sr)).exp(),
            release_coef: (-1.0 / (settings.release_sec.max(1e-3) * sr)).exp(),
            makeup: curve.makeup_gain() as f32,
            curve,
            env: 0.0,
        }
    }

    /// Mono in, mono out.
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        x * self.gain_for(x.abs())
    }

    /// Stereo-linked: both channels get the gain of the louder one.
    #[inline]
    pub fn process_stereo(&mut self, l: f32, r: f32) -> (f32, f32) {
        let g = self.gain_for(l.abs().max(r.abs()));
        (l * g, r * g)
    }

    #[inline]
    fn gain_for(&mut self, level: f32) -> f32 {
        let coef = if level > self.env {
            self.attack_coef
        } else {
            self.release_coef
        };
        self.env = level + coef * (self.env - level);
        self.curve.gain(f64::from(self.env)) as f32 * self.makeup
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIM: CompressorSettings = CompressorSettings::LIMITER;

    fn sine_peak_after(comp: &mut Compressor, amp: f32) -> f32 {
        let mut peak = 0.0f32;
        for i in 0..48_000 {
            let x = amp * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / 48_000.0).sin();
            let y = comp.process(x);
            if i > 24_000 {
                peak = peak.max(y.abs());
            }
        }
        peak
    }

    #[test]
    fn curve_is_linear_below_threshold_and_follows_the_ratio_above_the_knee() {
        let c = Curve::new(&LIM);
        assert_eq!(c.gain(db_to_lin(-20.0)), 1.0);
        assert_eq!(
            c.gain(db_to_lin(-3.0)),
            1.0,
            "Chromium's knee starts at the threshold"
        );
        // Past threshold + knee each extra dB in adds 1/ratio dB out.
        let (a, b) = (
            lin_to_db(c.saturate(db_to_lin(6.0))),
            lin_to_db(c.saturate(db_to_lin(18.0))),
        );
        assert!(((b - a) - 12.0 / 12.0).abs() < 1e-3, "{a} -> {b}");
    }

    #[test]
    fn knee_meets_the_ratio_slope_smoothly() {
        let c = Curve::new(&LIM);
        let x = db_to_lin(c.knee_threshold_db);
        assert!(
            (c.slope_at(x) - 1.0 / 12.0).abs() < 0.01,
            "slope {}",
            c.slope_at(x)
        );
    }

    #[test]
    fn makeup_is_smaller_than_a_centred_knee_would_give() {
        // 0 dBFS sits half-way into Chromium's knee, so it is reduced well under 2.75 dB.
        let db = lin_to_db(Curve::new(&LIM).makeup_gain());
        assert!(db > 0.1 && db < 1.0, "makeup {db} dB");
        let none = CompressorSettings {
            threshold_db: 0.0,
            knee_db: 0.0,
            ratio: 1.0,
            ..LIM
        };
        assert!((Curve::new(&none).makeup_gain() - 1.0).abs() < 1e-3);
    }

    #[test]
    fn quiet_signal_gets_only_makeup() {
        let mut c = Compressor::new(48_000.0, LIM);
        let makeup = Curve::new(&LIM).makeup_gain() as f32;
        let peak = sine_peak_after(&mut c, 0.05);
        assert!((peak - 0.05 * makeup).abs() < 1e-3, "peak {peak}");
    }

    #[test]
    fn loud_signal_is_held_down() {
        // +6 dBFS sustained: the curve's static output plus makeup, within the envelope's ripple.
        let curve = Curve::new(&LIM);
        let expected = (curve.saturate(2.0) * curve.makeup_gain()) as f32;
        let mut c = Compressor::new(48_000.0, LIM);
        let peak = sine_peak_after(&mut c, 2.0);
        assert!(peak < 2.0 * 0.6, "well below the input, peak {peak}");
        assert!(
            (peak - expected).abs() < 0.15 * expected,
            "peak {peak} vs curve {expected}"
        );
    }

    #[test]
    fn stereo_link_uses_the_louder_channel() {
        let mut c = Compressor::new(48_000.0, LIM);
        let mut last = (0.0, 0.0);
        for _ in 0..4800 {
            last = c.process_stereo(2.0, 0.1);
        }
        assert!(
            (last.0 / 2.0 - last.1 / 0.1).abs() < 1e-4,
            "same gain on both channels"
        );
    }
}
