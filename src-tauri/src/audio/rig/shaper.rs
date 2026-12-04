//! Drive-pedal clipping, matching the browser chain's `WaveShaperNode`s:
//! the same 2048-point curve (`makeClippingCurve` in `pedalboardGraph.ts`), the Web Audio curve
//! lookup (linear interpolation, clamped ends), and 2× / 4× oversampling to keep aliasing down.

const CURVE_LEN: usize = 2048;

/// Port of `makeClippingCurve(drive, asymmetry, hardClip)`.
pub fn clipping_curve(drive: f64, asymmetry: f64, hard_clip: bool) -> Vec<f32> {
    let n = CURVE_LEN;
    if drive <= 0.05 {
        return (0..n)
            .map(|i| ((i * 2) as f64 / n as f64 - 1.0) as f32)
            .collect();
    }
    let shape = |v: f64| -> f64 {
        if hard_clip {
            ((v * drive * 1.45).tanh() * 1.15).clamp(-0.82, 0.82)
        } else {
            (v * drive).tanh()
        }
    };
    let dc_zero = shape(asymmetry * 0.14);
    (0..n)
        .map(|i| {
            let x = (i * 2) as f64 / n as f64 - 1.0;
            (shape(x + asymmetry * 0.14) - dc_zero) as f32
        })
        .collect()
}

/// Web Audio's curve lookup: input -1…1 spans the curve, with linear interpolation.
#[inline]
pub fn apply_curve(curve: &[f32], x: f32) -> f32 {
    let last = curve.len() - 1;
    let v = (last as f32) * 0.5 * (x + 1.0);
    if v <= 0.0 {
        return curve[0];
    }
    if v >= last as f32 {
        return curve[last];
    }
    let k = v as usize;
    let f = v - k as f32;
    curve[k] + (curve[k + 1] - curve[k]) * f
}

/// Half-band low-pass for 2× up/down sampling: 31-tap Kaiser-windowed sinc at a quarter of the
/// oversampled rate.
const HB_TAPS: usize = 31;

fn halfband_kernel() -> [f32; HB_TAPS] {
    fn i0(x: f64) -> f64 {
        let (mut sum, mut term) = (1.0, 1.0);
        for k in 1_u32..100 {
            if term <= 1e-12 * sum {
                break;
            }
            term *= (x / (2.0 * f64::from(k))).powi(2);
            sum += term;
        }
        sum
    }
    let beta = 7.0;
    let mid = (HB_TAPS / 2) as f64;
    let mut kernel = [0.0f32; HB_TAPS];
    let mut sum = 0.0;
    for (idx, coef) in kernel.iter_mut().enumerate() {
        let offset = idx as f64 - mid;
        let sinc = if offset == 0.0 {
            0.5
        } else {
            (std::f64::consts::PI * offset * 0.5).sin() / (std::f64::consts::PI * offset)
        };
        let norm_r = offset / mid;
        let window = i0(beta * (1.0 - norm_r * norm_r).max(0.0).sqrt()) / i0(beta);
        let tap = sinc * window;
        *coef = tap as f32;
        sum += tap;
    }
    for coef in &mut kernel {
        *coef = (f64::from(*coef) / sum) as f32;
    }
    kernel
}

/// One 2× stage: `up` turns one sample into two, `down` turns two into one.
struct Stage2x {
    h: [f32; HB_TAPS],
    up_hist: [f32; HB_TAPS * 2],
    up_pos: usize,
    down_hist: [f32; HB_TAPS * 2],
    down_pos: usize,
}

impl Stage2x {
    fn new() -> Self {
        Self {
            h: halfband_kernel(),
            up_hist: [0.0; HB_TAPS * 2],
            up_pos: 0,
            down_hist: [0.0; HB_TAPS * 2],
            down_pos: 0,
        }
    }

    #[inline]
    const fn push(hist: &mut [f32; HB_TAPS * 2], pos: &mut usize, x: f32) {
        hist[*pos] = x;
        hist[*pos + HB_TAPS] = x;
        *pos = (*pos + 1) % HB_TAPS;
    }

    #[inline]
    fn fir(h: &[f32; HB_TAPS], hist: &[f32; HB_TAPS * 2], pos: usize) -> f32 {
        // Window holds the last HB_TAPS inputs oldest-first; the kernel is symmetric.
        hist[pos..pos + HB_TAPS]
            .iter()
            .zip(h)
            .map(|(a, b)| a * b)
            .sum()
    }

    #[inline]
    fn up(&mut self, x: f32) -> [f32; 2] {
        // Zero-stuffing halves the level, so scale by 2.
        Self::push(&mut self.up_hist, &mut self.up_pos, 2.0 * x);
        let a = Self::fir(&self.h, &self.up_hist, self.up_pos);
        Self::push(&mut self.up_hist, &mut self.up_pos, 0.0);
        let b = Self::fir(&self.h, &self.up_hist, self.up_pos);
        [a, b]
    }

    #[inline]
    fn down(&mut self, pair: [f32; 2]) -> f32 {
        Self::push(&mut self.down_hist, &mut self.down_pos, pair[0]);
        Self::push(&mut self.down_hist, &mut self.down_pos, pair[1]);
        Self::fir(&self.h, &self.down_hist, self.down_pos)
    }
}

/// Delay of one 2× stage in samples at its *own* input rate: half the kernel each way at the
/// doubled rate, minus the half sample that keeping every second output takes back.
const STAGE_LATENCY: f32 = (2 * (HB_TAPS / 2)) as f32 / 2.0 - 0.5;

pub struct WaveShaper {
    curve: Vec<f32>,
    /// 1, 2 or 4.
    factor: u8,
    s1: Stage2x,
    s2: Stage2x,
}

impl WaveShaper {
    pub fn new(curve: Vec<f32>, oversample: u8) -> Self {
        Self {
            curve,
            factor: match oversample {
                4 => 4,
                2 => 2,
                _ => 1,
            },
            s1: Stage2x::new(),
            s2: Stage2x::new(),
        }
    }

    /// How many base-rate samples the oversampling delays the signal (0 without oversampling).
    /// The 4× path adds a second stage running at twice the rate, so half as many samples.
    pub fn latency_samples(&self) -> f32 {
        match self.factor {
            1 => 0.0,
            2 => STAGE_LATENCY,
            _ => STAGE_LATENCY * 1.5,
        }
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        match self.factor {
            1 => apply_curve(&self.curve, x),
            2 => {
                let [a, b] = self.s1.up(x);
                self.s1
                    .down([apply_curve(&self.curve, a), apply_curve(&self.curve, b)])
            }
            _ => {
                let [a, b] = self.s1.up(x);
                let [a1, a2] = self.s2.up(a);
                let [b1, b2] = self.s2.up(b);
                let ya = self
                    .s2
                    .down([apply_curve(&self.curve, a1), apply_curve(&self.curve, a2)]);
                let yb = self
                    .s2
                    .down([apply_curve(&self.curve, b1), apply_curve(&self.curve, b2)]);
                self.s1.down([ya, yb])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_matches_the_js_formula() {
        let curve = clipping_curve(5.0, 0.15, false);
        let x = 2.0 * 700.0 / 2048.0 - 1.0;
        let expected = ((x + 0.15 * 0.14) * 5.0f64).tanh() - (0.15 * 0.14 * 5.0f64).tanh();
        assert!((f64::from(curve[700]) - expected).abs() < 1e-6);
        let hard = clipping_curve(20.0, 0.14, true);
        assert!(hard.iter().all(|v| v.abs() <= 0.82 * 2.0 + 1e-6));
    }

    #[test]
    fn low_drive_curve_is_linear() {
        let c = clipping_curve(0.01, 0.2, false);
        assert!((apply_curve(&c, 0.3) - 0.3).abs() < 2e-3);
    }

    #[test]
    fn curve_lookup_follows_web_audio() {
        let c = vec![-1.0, 0.0, 0.5];
        assert_eq!(apply_curve(&c, -2.0), -1.0);
        assert_eq!(apply_curve(&c, 2.0), 0.5);
        assert!((apply_curve(&c, 0.0) - 0.0).abs() < 1e-6);
        assert!((apply_curve(&c, 0.5) - 0.25).abs() < 1e-6);
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn reported_latency_matches_the_measured_impulse_delay() {
        for factor in [1u8, 2, 4] {
            let curve = clipping_curve(0.0, 0.0, false);
            // The browser's "linear" curve maps 0 to -1/2048, not 0; a silent run cancels that.
            let mut ws = WaveShaper::new(curve.clone(), factor);
            let mut silent = WaveShaper::new(curve, factor);
            let out: Vec<f32> = (0..128)
                .map(|i| ws.process(if i == 0 { 0.5 } else { 0.0 }) - silent.process(0.0))
                .collect();
            // Centre of mass of the response (the kernels are symmetric).
            let total: f32 = out.iter().sum();
            let centre: f32 = out
                .iter()
                .enumerate()
                .map(|(i, &v)| i as f32 * v)
                .sum::<f32>()
                / total;
            assert!(
                (centre - ws.latency_samples()).abs() < 0.01,
                "{factor}x: measured {centre}, reported {}",
                ws.latency_samples()
            );
        }
    }

    #[test]
    fn oversampling_is_transparent_for_a_linear_curve() {
        for factor in [2u8, 4] {
            let mut ws = WaveShaper::new(clipping_curve(0.0, 0.0, false), factor);
            let input: Vec<f32> = (0..9600).map(|i| 0.5 * (i as f32 * 0.05).sin()).collect();
            let out: Vec<f32> = input.iter().map(|&x| ws.process(x)).collect();
            assert!(
                (rms(&out[2000..]) - rms(&input[2000..])).abs() < 0.01 * rms(&input),
                "{factor}x level"
            );
        }
    }

    /// Hard-clipping a high note makes harmonics above Nyquist that fold back as inharmonic
    /// aliases. Over exactly one second, every alias of 3.1 kHz at 48 kHz lands on a multiple of
    /// 100 Hz, while real harmonics are multiples of 3.1 kHz, so alias power can be summed exactly.
    #[test]
    fn oversampling_reduces_aliasing() {
        let sr = 48_000usize;
        let f0 = 3_100.0f64;
        let curve = clipping_curve(30.0, 0.06, true);
        let alias_power = |factor: u8| {
            let mut ws = WaveShaper::new(curve.clone(), factor);
            let warm = 4_800;
            let out: Vec<f32> = (0..warm + sr)
                .map(|i| {
                    ws.process(
                        (0.8 * (2.0 * std::f64::consts::PI * f0 * i as f64 / sr as f64).sin())
                            as f32,
                    )
                })
                .collect();
            let window = &out[warm..];
            let mut total = 0.0f64;
            for bin in (100..24_000).step_by(100) {
                if bin % 3_100 == 0 {
                    continue;
                }
                let w = 2.0 * std::f64::consts::PI * f64::from(bin) / sr as f64;
                let (mut s1, mut s2) = (0.0f64, 0.0f64);
                for &x in window {
                    let s0 = f64::from(x) + 2.0 * w.cos() * s1 - s2;
                    s2 = s1;
                    s1 = s0;
                }
                total += s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2;
            }
            total
        };
        let (none, x2, x4) = (alias_power(1), alias_power(2), alias_power(4));
        assert!(x2 < none * 0.5, "2x: {x2:.3e} vs 1x {none:.3e}");
        assert!(x4 < x2, "4x: {x4:.3e} vs 2x {x2:.3e}");
    }
}
