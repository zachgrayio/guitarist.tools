//! Zero-latency partitioned convolution for cab and reverb IRs.
//!
//! The first `BLOCK` taps run in direct form, so output is never delayed. The remaining taps are
//! split into `BLOCK`-sized partitions convolved by FFT (uniformly partitioned overlap-save with a
//! frequency-domain delay line). A partition's contribution is computed once per block, one block
//! ahead of when it is needed, which works because those taps are themselves at least one block
//! late. This is the same structure Chromium's `ConvolverNode` uses, and it handles reverb IRs of
//! a few seconds at a few percent of one core.
//!
//! Level matches `ConvolverNode` with `normalize = true` (see `web_audio_normalization_scale`).

use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

const GAIN_CALIBRATION: f64 = 0.00125;
const GAIN_CALIBRATION_SAMPLE_RATE: f64 = 44_100.0;
const MIN_POWER: f64 = 0.000_125;

/// Partition size. Also the direct-form head length.
pub const BLOCK: usize = 128;
const FFT_LEN: usize = BLOCK * 2;
const BINS: usize = BLOCK + 1;

/// Web Audio's `normalize = true` scale over all channels of an IR:
/// 1 / RMS × 0.00125 × (44100 / sampleRate), RMS floored at 0.000125.
pub fn web_audio_normalization_scale(channels: &[&[f32]], sample_rate: f64) -> f32 {
    let total: usize = channels.iter().map(|c| c.len()).sum();
    if total == 0 {
        return 0.0;
    }
    let power_sum: f64 = channels
        .iter()
        .flat_map(|c| c.iter())
        .map(|&s| f64::from(s) * f64::from(s))
        .sum();
    let mut power = (power_sum / total as f64).sqrt();
    if !power.is_finite() || power < MIN_POWER {
        power = MIN_POWER;
    }
    let mut scale = 1.0 / power * GAIN_CALIBRATION;
    if sample_rate > 0.0 {
        scale *= GAIN_CALIBRATION_SAMPLE_RATE / sample_rate;
    }
    scale as f32
}

/// Frequency-domain partitions of one IR, shareable between convolvers fed different inputs.
pub struct IrPartitions {
    head_rev: Vec<f32>,
    tail: Vec<Vec<Complex32>>,
}

impl IrPartitions {
    /// Prepares `ir × scale`. Allocates and runs FFTs: call off the audio thread.
    pub fn new(ir: &[f32], scale: f32) -> Self {
        let head_len = ir.len().min(BLOCK);
        let mut head_rev: Vec<f32> = ir[..head_len].iter().map(|&s| s * scale).collect();
        head_rev.resize(BLOCK, 0.0);
        head_rev.reverse();

        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_LEN);
        let tail = ir[head_len..]
            .chunks(BLOCK)
            .map(|chunk| {
                let mut time = vec![0.0f32; FFT_LEN];
                for (dst, &s) in time.iter_mut().zip(chunk) {
                    *dst = s * scale;
                }
                let mut spec = fft.make_output_vec();
                if fft.process(&mut time, &mut spec).is_err() {
                    spec.fill(Complex32::default());
                }
                spec
            })
            .collect();
        Self { head_rev, tail }
    }
}

pub struct Convolver {
    ir: Arc<IrPartitions>,
    fft: Arc<dyn RealToComplex<f32>>,
    ifft: Arc<dyn ComplexToReal<f32>>,
    /// Head history, each sample written twice so the window is contiguous.
    history: Vec<f32>,
    hist_pos: usize,
    /// Previous and current input blocks back to back (overlap-save frame).
    frame: Vec<f32>,
    fill: usize,
    /// Spectra of past input frames, newest at `fdl_pos`.
    fdl: Vec<Vec<Complex32>>,
    fdl_pos: usize,
    acc: Vec<Complex32>,
    time: Vec<f32>,
    fft_scratch: Vec<Complex32>,
    ifft_scratch: Vec<Complex32>,
    /// Tail contributions for the current block of outputs.
    tail_out: Vec<f32>,
}

impl Convolver {
    /// A convolver for a mono IR with Web Audio normalisation. `None` for empty or invalid IRs.
    pub fn new(ir: &[f32], sample_rate: f64) -> Option<Self> {
        if ir.is_empty() || ir.iter().any(|s| !s.is_finite()) {
            return None;
        }
        let scale = web_audio_normalization_scale(&[ir], sample_rate);
        Some(Self::from_partitions(Arc::new(IrPartitions::new(
            ir, scale,
        ))))
    }

    /// Allocates: call off the audio thread.
    pub fn from_partitions(ir: Arc<IrPartitions>) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_LEN);
        let ifft = planner.plan_fft_inverse(FFT_LEN);
        let parts = ir.tail.len();
        Self {
            fft_scratch: fft.make_scratch_vec(),
            ifft_scratch: ifft.make_scratch_vec(),
            fft,
            ifft,
            history: vec![0.0; BLOCK * 2],
            hist_pos: 0,
            frame: vec![0.0; FFT_LEN],
            fill: 0,
            fdl: vec![vec![Complex32::new(0.0, 0.0); BINS]; parts.max(1)],
            fdl_pos: 0,
            acc: vec![Complex32::new(0.0, 0.0); BINS],
            time: vec![0.0; FFT_LEN],
            tail_out: vec![0.0; BLOCK],
            ir,
        }
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        self.history[self.hist_pos] = x;
        self.history[self.hist_pos + BLOCK] = x;
        self.hist_pos = (self.hist_pos + 1) % BLOCK;
        let head = dot(
            &self.history[self.hist_pos..self.hist_pos + BLOCK],
            &self.ir.head_rev,
        );

        let y = head + self.tail_out[self.fill];
        self.frame[BLOCK + self.fill] = x;
        self.fill += 1;
        if self.fill == BLOCK {
            self.fill = 0;
            self.run_tail_block();
        }
        y
    }

    #[cfg(test)]
    pub fn process_block(&mut self, block: &mut [f32]) {
        for s in block.iter_mut() {
            *s = self.process(*s);
        }
    }

    /// Computes the tail's output for the next block from all buffered input frames.
    fn run_tail_block(&mut self) {
        let parts = self.ir.tail.len();
        if parts == 0 {
            return;
        }
        self.fdl_pos = (self.fdl_pos + parts - 1) % parts;
        self.time.copy_from_slice(&self.frame);
        let spec = &mut self.fdl[self.fdl_pos];
        let _ = self
            .fft
            .process_with_scratch(&mut self.time, spec, &mut self.fft_scratch);
        // Slide the frame: the current block becomes the previous one.
        self.frame.copy_within(BLOCK.., 0);

        self.acc
            .iter_mut()
            .for_each(|c| *c = Complex32::new(0.0, 0.0));
        for p in 0..parts {
            let x = &self.fdl[(self.fdl_pos + p) % parts];
            let h = &self.ir.tail[p];
            for ((a, &xv), &hv) in self.acc.iter_mut().zip(x.iter()).zip(h.iter()) {
                *a += xv * hv;
            }
        }
        // The real inverse needs purely real DC and Nyquist bins.
        self.acc[0].im = 0.0;
        self.acc[BINS - 1].im = 0.0;
        let _ =
            self.ifft
                .process_with_scratch(&mut self.acc, &mut self.time, &mut self.ifft_scratch);
        let norm = 1.0 / FFT_LEN as f32;
        for (dst, &s) in self.tail_out.iter_mut().zip(&self.time[BLOCK..]) {
            *dst = s * norm;
        }
    }
}

#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    // Independent accumulators let LLVM vectorise without reassociation flags.
    let mut acc = [0.0f32; 8];
    for (ca, cb) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0.iter()) {
        for k in 0..8 {
            acc[k] += ca[k] * cb[k];
        }
    }
    acc.iter().sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive(input: &[f32], ir: &[f32], scale: f32) -> Vec<f32> {
        let mut out = vec![0.0f32; input.len()];
        for n in 0..input.len() {
            let mut acc = 0.0f64;
            for k in 0..ir.len().min(n + 1) {
                acc += f64::from(input[n - k]) * f64::from(ir[k]);
            }
            out[n] = (acc * f64::from(scale)) as f32;
        }
        out
    }

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s as f32 / u32::MAX as f32) - 0.5
            })
            .collect()
    }

    #[test]
    fn normalization_matches_web_audio_formula() {
        let s = web_audio_normalization_scale(&[&[1.0]], 48_000.0);
        assert!((s - 0.00125 * 44_100.0 / 48_000.0).abs() < 1e-9);
        let silent = web_audio_normalization_scale(&[&[0.0; 16]], 44_100.0);
        assert!((silent - (1.0 / 0.000_125 * 0.00125) as f32).abs() < 1e-3);
        // Stereo IRs pool both channels' power.
        let l = [1.0f32, 0.0];
        let r = [0.0f32, 1.0];
        let stereo = web_audio_normalization_scale(&[&l, &r], 44_100.0);
        assert!((stereo - (1.0 / 0.5f64.sqrt() * 0.00125) as f32).abs() < 1e-6);
    }

    #[test]
    fn short_ir_matches_naive_with_no_delay() {
        let ir = noise(37, 7);
        let input = noise(700, 9);
        let mut conv = Convolver::new(&ir, 48_000.0).unwrap();
        let scale = web_audio_normalization_scale(&[&ir], 48_000.0);
        let mut out = input.clone();
        conv.process_block(&mut out);
        for (a, b) in out.iter().zip(naive(&input, &ir, scale)) {
            assert!((a - b).abs() < 1e-4);
        }
    }

    #[test]
    fn long_ir_matches_naive_across_partitions() {
        let ir = noise(BLOCK * 9 + 53, 3);
        let input = noise(BLOCK * 30 + 17, 5);
        let mut conv = Convolver::new(&ir, 48_000.0).unwrap();
        let scale = web_audio_normalization_scale(&[&ir], 48_000.0);
        let mut out = input.clone();
        for chunk in out.chunks_mut(61) {
            conv.process_block(chunk);
        }
        let expected = naive(&input, &ir, scale);
        let peak = expected.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        for (i, (a, b)) in out.iter().zip(&expected).enumerate() {
            assert!(
                (a - b).abs() < 1e-4 * peak.max(1.0),
                "sample {i}: {a} vs {b}"
            );
        }
    }

    #[test]
    fn impulse_reproduces_scaled_ir_without_latency() {
        let ir = noise(BLOCK * 3, 11);
        let scale = web_audio_normalization_scale(&[&ir], 48_000.0);
        let mut conv = Convolver::new(&ir, 48_000.0).unwrap();
        let mut out = vec![0.0f32; ir.len() + 10];
        out[0] = 1.0;
        conv.process_block(&mut out);
        for (i, &tap) in ir.iter().enumerate() {
            assert!((out[i] - tap * scale).abs() < 1e-5, "tap {i}");
        }
    }

    #[test]
    fn rejects_empty_or_non_finite_irs() {
        assert!(Convolver::new(&[], 48_000.0).is_none());
        assert!(Convolver::new(&[f32::NAN, 1.0], 48_000.0).is_none());
    }

    /// `cargo test --release -- --ignored convolver_budget --nocapture`
    #[test]
    #[ignore = "Manual performance benchmark; run with --ignored"]
    fn convolver_budget() {
        let ir = noise(48_000 * 3, 1); // a 3 s reverb
        let mut conv = Convolver::new(&ir, 48_000.0).unwrap();
        let mut audio = noise(48_000 * 10, 2);
        let start = std::time::Instant::now();
        for chunk in audio.chunks_mut(64) {
            conv.process_block(chunk);
        }
        let secs = start.elapsed().as_secs_f64();
        println!(
            "3 s IR: 10 s of audio in {secs:.3} s ({:.1}% of one core)",
            secs * 10.0
        );
    }
}
