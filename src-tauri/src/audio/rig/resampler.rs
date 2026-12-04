//! Streaming windowed-sinc resampling so a NAM capture runs at the rate it was trained at
//! (usually 48 kHz) when the interface runs at another (e.g. 44.1 kHz), as the NAM plugin does.
//!
//! `RateBridge` converts a block up to the model rate, lets the caller process it, and converts it
//! back, returning exactly as many samples as it was given. Cost: two 32-tap kernels per sample.
//! Latency: `HALF_TAPS` samples each way plus a few samples of alignment (about 0.8 ms total).

const HALF_TAPS: usize = 16;
const TAPS: usize = HALF_TAPS * 2;
const PHASES: usize = 512;
const KAISER_BETA: f64 = 8.0;
/// Output samples held back so variable per-block counts never run short.
const ALIGN_SAMPLES: usize = 4;

fn bessel_i0(x: f64) -> f64 {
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

/// Approximate added latency of a `RateBridge`, in outer-rate samples: look-ahead both ways
/// plus the alignment cushion.
pub const BRIDGE_LATENCY_SAMPLES: usize = HALF_TAPS * 2 + ALIGN_SAMPLES;

/// Fixed-ratio resampler. Allocates only in `new`.
pub struct Resampler {
    /// Input samples advanced per output sample.
    step: f64,
    /// `PHASES + 1` rows of `TAPS` coefficients (last row duplicates phase 1.0 for interpolation).
    table: Vec<f32>,
    buf: Vec<f32>,
    pos: f64,
}

impl Resampler {
    pub fn new(in_rate: f64, out_rate: f64, max_block: usize) -> Self {
        let ratio = out_rate / in_rate;
        // Cutoff in cycles per input sample, below the lower of the two Nyquists.
        let fc = 0.5 * ratio.min(1.0) * 0.92;
        let i0_beta = bessel_i0(KAISER_BETA);
        let mut table = vec![0.0f32; (PHASES + 1) * TAPS];
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let row = &mut table[p * TAPS..(p + 1) * TAPS];
            let mut sum = 0.0;
            for (tap_idx, coef) in row.iter_mut().enumerate() {
                // Tap `tap_idx` multiplies buf[i + tap_idx - (HALF_TAPS - 1)]; its distance from pos is dist.
                let dist = frac - (tap_idx as f64 - (HALF_TAPS as f64 - 1.0));
                let scaled = 2.0 * fc * dist;
                let sinc = if scaled.abs() < 1e-12 {
                    1.0
                } else {
                    (std::f64::consts::PI * scaled).sin() / (std::f64::consts::PI * scaled)
                };
                let norm_r = dist / HALF_TAPS as f64;
                let window = if norm_r.abs() >= 1.0 {
                    0.0
                } else {
                    bessel_i0(KAISER_BETA * (1.0 - norm_r * norm_r).sqrt()) / i0_beta
                };
                let tap_val = 2.0 * fc * sinc * window;
                *coef = tap_val as f32;
                sum += tap_val;
            }
            // Unity DC gain for every phase.
            for coef in row.iter_mut() {
                *coef = (f64::from(*coef) / sum) as f32;
            }
        }
        let mut buf = Vec::with_capacity(TAPS * 2 + max_block * 2);
        buf.resize(HALF_TAPS - 1, 0.0);
        Self {
            step: in_rate / out_rate,
            table,
            buf,
            pos: (HALF_TAPS - 1) as f64,
        }
    }

    /// Most outputs a call with `n` inputs can produce.
    pub fn max_output(&self, n: usize) -> usize {
        (n as f64 / self.step).ceil() as usize + 2
    }

    /// Consumes `input`, writes outputs to the front of `out`, returns how many.
    pub fn process(&mut self, input: &[f32], out: &mut [f32]) -> usize {
        self.buf.extend_from_slice(input);
        let mut produced = 0;
        while produced < out.len() {
            let i = self.pos.floor() as usize;
            if i + HALF_TAPS >= self.buf.len() {
                break;
            }
            let frac = self.pos - i as f64;
            let phase = frac * PHASES as f64;
            let p = phase.floor() as usize;
            let mix = (phase - p as f64) as f32;
            let row_a = &self.table[p * TAPS..(p + 1) * TAPS];
            let row_b = &self.table[(p + 1) * TAPS..(p + 2) * TAPS];
            let window = &self.buf[i + 1 - HALF_TAPS..i + 1 + HALF_TAPS];
            let mut acc = 0.0f32;
            for t in 0..TAPS {
                let coef = row_a[t] + (row_b[t] - row_a[t]) * mix;
                acc += window[t] * coef;
            }
            out[produced] = acc;
            produced += 1;
            self.pos += self.step;
        }
        // Drop history no later output can reach.
        let keep_from = (self.pos.floor() as usize + 1).saturating_sub(HALF_TAPS);
        if keep_from > 0 {
            self.buf.drain(..keep_from);
            self.pos -= keep_from as f64;
        }
        produced
    }
}

/// Runs a processor at `inner_rate` inside a stream at `outer_rate`.
pub struct RateBridge {
    up: Resampler,
    down: Resampler,
    inner: Vec<f32>,
    back: Vec<f32>,
    fifo: Vec<f32>,
}

impl RateBridge {
    pub fn new(outer_rate: f64, inner_rate: f64, max_block: usize) -> Self {
        let up = Resampler::new(outer_rate, inner_rate, max_block);
        let inner_max = up.max_output(max_block);
        let down = Resampler::new(inner_rate, outer_rate, inner_max);
        let back_max = down.max_output(inner_max);
        let mut fifo = Vec::with_capacity(back_max + max_block + ALIGN_SAMPLES * 4);
        fifo.resize(ALIGN_SAMPLES, 0.0);
        Self {
            up,
            down,
            inner: vec![0.0; inner_max],
            back: vec![0.0; back_max],
            fifo,
        }
    }

    /// Processes `io` in place through `f` at the inner rate. `io.len()` must not exceed the
    /// `max_block` given to `new`.
    pub fn process(&mut self, io: &mut [f32], mut f: impl FnMut(&mut [f32])) {
        let m = self.up.process(io, &mut self.inner);
        f(&mut self.inner[..m]);
        let k = self.down.process(&self.inner[..m], &mut self.back);
        self.fifo.extend_from_slice(&self.back[..k]);
        let n = io.len();
        let available = self.fifo.len().min(n);
        io[..available].copy_from_slice(&self.fifo[..available]);
        io[available..].iter_mut().for_each(|s| *s = 0.0);
        self.fifo.drain(..available);
        // Never let rounding build up a backlog (only possible after an underflow).
        let max_backlog = ALIGN_SAMPLES * 2;
        if self.fifo.len() > max_backlog {
            let excess = self.fifo.len() - ALIGN_SAMPLES;
            self.fifo.drain(..excess);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, rate: f64, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / rate).sin() as f32 * 0.5)
            .collect()
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn produces_the_right_number_of_samples() {
        let mut r = Resampler::new(44_100.0, 48_000.0, 64);
        let mut out = vec![0.0; r.max_output(64)];
        let mut total_in = 0;
        let mut total_out = 0;
        for _ in 0..1000 {
            total_out += r.process(&[0.1; 64], &mut out);
            total_in += 64;
        }
        let expected = f64::from(total_in) * 48_000.0 / 44_100.0;
        assert!((total_out as f64 - expected).abs() < (HALF_TAPS + 2) as f64);
    }

    #[test]
    fn upsampled_sine_keeps_frequency_and_level() {
        let input = sine(1000.0, 44_100.0, 44_100);
        let mut r = Resampler::new(44_100.0, 48_000.0, 64);
        let mut out = Vec::new();
        let mut scratch = vec![0.0; r.max_output(64)];
        for chunk in input.chunks(64) {
            let k = r.process(chunk, &mut scratch);
            out.extend_from_slice(&scratch[..k]);
        }
        // Zero-padded history centres output j on input time j / 48000 exactly (no index delay;
        // the cost is look-ahead, which shows up as real-time latency instead).
        let delay = 0.0;
        let mut err = 0.0f64;
        for (j, &y) in out.iter().enumerate().skip(1000).take(40_000) {
            let t = (j as f64 - delay) / 48_000.0;
            let ideal = 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin();
            err = err.max((f64::from(y) - ideal).abs());
        }
        assert!(err < 2e-3, "max error {err}");
    }

    #[test]
    fn bridge_round_trip_is_transparent_with_small_delay() {
        let input = sine(440.0, 44_100.0, 44_100);
        let mut bridge = RateBridge::new(44_100.0, 48_000.0, 64);
        let mut out = input.clone();
        for chunk in out.chunks_mut(64) {
            bridge.process(chunk, |_| {});
        }
        // Find the delay by best match, then check the error.
        let (mut best_d, mut best_e) = (0, f64::MAX);
        for d in 0..80 {
            let e: f64 = (5000..20_000)
                .map(|i| (f64::from(out[i]) - f64::from(input[i - d])).powi(2))
                .sum();
            if e < best_e {
                best_e = e;
                best_d = d;
            }
        }
        let err_rms = (best_e / 15_000.0).sqrt();
        assert!(best_d < 45, "delay {best_d} samples");
        assert!(
            err_rms < 0.01 * rms(&input[5000..20_000]),
            "rms error {err_rms} at delay {best_d}"
        );
    }

    #[test]
    fn bridge_returns_exact_block_sizes_over_time() {
        let mut bridge = RateBridge::new(44_100.0, 48_000.0, 512);
        let mut inner_total = 0usize;
        for i in 0..2000 {
            let n = [64, 128, 37, 512][i % 4];
            let mut block = vec![0.2f32; n];
            bridge.process(&mut block, |inner| inner_total += inner.len());
            assert_eq!(block.len(), n);
        }
        assert!(inner_total > 0);
    }

    #[test]
    fn rejects_content_above_the_lower_nyquist_when_downsampling() {
        // A 23 kHz tone at 48 kHz has no place at 44.1 kHz; it should be strongly attenuated.
        let input = sine(23_000.0, 48_000.0, 48_000);
        let mut r = Resampler::new(48_000.0, 44_100.0, 64);
        let mut out = Vec::new();
        let mut scratch = vec![0.0; r.max_output(64)];
        for chunk in input.chunks(64) {
            let k = r.process(chunk, &mut scratch);
            out.extend_from_slice(&scratch[..k]);
        }
        assert!(
            rms(&out[2000..]) < 0.02 * rms(&input),
            "alias rms {}",
            rms(&out[2000..])
        );
    }
}
