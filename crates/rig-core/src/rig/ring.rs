//! Lock-free single-producer / single-consumer sample FIFO between the input and output callbacks.
//!
//! Samples are stored as `f32` bits in `AtomicU32` slots so the buffer needs no `unsafe`. One
//! side only ever writes `write_pos`, the other only `read_pos`; both are monotonically
//! increasing counters, so `write_pos - read_pos` is the fill level without wrap ambiguity.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub struct SampleRing {
    slots: Box<[AtomicU32]>,
    write_pos: AtomicUsize,
    read_pos: AtomicUsize,
}

impl SampleRing {
    pub fn new(capacity: usize) -> Arc<Self> {
        let capacity = capacity.max(2);
        Arc::new(Self {
            slots: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
            write_pos: AtomicUsize::new(0),
            read_pos: AtomicUsize::new(0),
        })
    }

    /// Samples waiting to be read.
    pub fn len(&self) -> usize {
        let w = self.write_pos.load(Ordering::Acquire);
        let r = self.read_pos.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Producer: appends one sample. Returns false (dropping it) when the ring is full.
    pub fn push(&self, sample: f32) -> bool {
        let w = self.write_pos.load(Ordering::Relaxed);
        let r = self.read_pos.load(Ordering::Acquire);
        if w.wrapping_sub(r) >= self.slots.len() {
            return false;
        }
        self.slots[w % self.slots.len()].store(sample.to_bits(), Ordering::Relaxed);
        self.write_pos.store(w.wrapping_add(1), Ordering::Release);
        true
    }

    /// Consumer: takes one sample, or `None` when empty.
    pub fn pop(&self) -> Option<f32> {
        let r = self.read_pos.load(Ordering::Relaxed);
        let w = self.write_pos.load(Ordering::Acquire);
        if w == r {
            return None;
        }
        let bits = self.slots[r % self.slots.len()].load(Ordering::Relaxed);
        self.read_pos.store(r.wrapping_add(1), Ordering::Release);
        Some(f32::from_bits(bits))
    }

    /// Consumer: discards up to `n` of the oldest samples (clock-drift catch-up).
    pub fn skip(&self, n: usize) -> usize {
        let r = self.read_pos.load(Ordering::Relaxed);
        let w = self.write_pos.load(Ordering::Acquire);
        let n = n.min(w.wrapping_sub(r));
        self.read_pos.store(r.wrapping_add(n), Ordering::Release);
        n
    }
}

/// How much audio the FIFO holds back between input and output.
///
/// It starts with one buffer. If the output callback still runs dry (the two callbacks run on
/// separate threads and their timing varies by device), each underrun after warm-up adds one
/// buffer of cushion, up to `MAX_EXTRA_BUFFERS`, and the stream settles. Above
/// `ceiling` (clock drift between two devices) the oldest samples are dropped back to `target`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriftPolicy {
    buffer: usize,
    /// Fill to wait for before starting, and to return to after an underrun.
    pub target: usize,
    pub ceiling: usize,
}

const MAX_EXTRA_BUFFERS: usize = 2;

impl DriftPolicy {
    pub fn for_buffer(buffer_frames: usize) -> Self {
        let buffer = buffer_frames.max(8);
        Self {
            buffer,
            target: buffer,
            ceiling: buffer * 3,
        }
    }

    /// One more buffer of cushion after an underrun, until the maximum.
    #[must_use]
    pub fn grown(self) -> Self {
        let target = (self.target + self.buffer).min(self.buffer * (1 + MAX_EXTRA_BUFFERS));
        Self {
            target,
            ceiling: target + self.buffer * 2,
            ..self
        }
    }

    /// Raises the base buffer size when the OS driver actually delivers larger callbacks than
    /// requested (e.g. WASAPI shared-mode fallback or ALSA period rounding). Returns true if raised.
    pub fn adapt_buffer(&mut self, actual_buffer: usize) -> bool {
        let actual = actual_buffer.max(8);
        if actual <= self.buffer {
            return false;
        }
        let extra = (self.target / self.buffer)
            .saturating_sub(1)
            .min(MAX_EXTRA_BUFFERS);
        self.buffer = actual;
        self.target = actual * (1 + extra);
        self.ceiling = self.target + actual * 2;
        true
    }

    /// Samples to drop given the current fill.
    #[cfg(test)]
    pub const fn excess(&self, fill: usize) -> usize {
        if fill > self.ceiling {
            fill - self.target
        } else {
            0
        }
    }

    /// Samples to drop while guaranteeing at least `block_frames` remain for the active render pass.
    pub fn excess_for_block(&self, fill: usize, block_frames: usize) -> usize {
        let keep = self.target.max(block_frames);
        let limit = self.ceiling.max(keep + self.buffer);
        if fill > limit { fill - keep } else { 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_order_and_full_empty() {
        let ring = SampleRing::new(4);
        assert_eq!(ring.pop(), None);
        for i in 0..4 {
            assert!(ring.push(i as f32));
        }
        assert!(!ring.push(9.0), "full ring drops new samples");
        assert_eq!(ring.len(), 4);
        for i in 0..4 {
            assert_eq!(ring.pop(), Some(i as f32));
        }
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn wraps_around_many_times() {
        let ring = SampleRing::new(3);
        for i in 0..1000 {
            assert!(ring.push(i as f32));
            assert_eq!(ring.pop(), Some(i as f32));
        }
    }

    #[test]
    fn skip_is_bounded_by_fill() {
        let ring = SampleRing::new(8);
        for i in 0..5 {
            ring.push(i as f32);
        }
        assert_eq!(ring.skip(3), 3);
        assert_eq!(ring.pop(), Some(3.0));
        assert_eq!(ring.skip(10), 1);
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn works_across_threads() {
        let ring = SampleRing::new(64);
        let producer = Arc::clone(&ring);
        let handle = std::thread::spawn(move || {
            let mut i = 0;
            while i < 10_000 {
                if producer.push(i as f32) {
                    i += 1;
                }
            }
        });
        let mut expected = 0;
        while expected < 10_000 {
            if let Some(v) = ring.pop() {
                assert_eq!(v, expected as f32);
                expected += 1;
            }
        }
        handle.join().unwrap();
    }

    #[test]
    fn drift_policy_trims_back_to_target() {
        let p = DriftPolicy::for_buffer(64);
        assert_eq!(p.excess(64), 0);
        assert_eq!(p.excess(192), 0);
        assert_eq!(p.excess(200), 136);
    }

    #[test]
    fn drift_policy_grows_cushion_up_to_three_buffers() {
        let p = DriftPolicy::for_buffer(128);
        assert_eq!(p.target, 128);
        let p = p.grown();
        assert_eq!((p.target, p.ceiling), (256, 512));
        let p = p.grown().grown().grown();
        assert_eq!((p.target, p.ceiling), (384, 640));
        assert_eq!(p.excess(640), 0);
        assert_eq!(p.excess(700), 700 - 384);
    }

    #[test]
    fn drift_policy_adapts_to_larger_actual_callbacks_and_preserves_block() {
        let mut p = DriftPolicy::for_buffer(64);
        assert!(!p.adapt_buffer(64));
        assert!(p.adapt_buffer(441));
        assert_eq!((p.target, p.ceiling), (441, 441 * 3));
        // Even with a single-period fill, excess_for_block never trims below the active block.
        assert_eq!(p.excess_for_block(441, 441), 0);
        assert_eq!(p.excess_for_block(900, 882), 0);
        assert_eq!(p.excess_for_block(2000, 441), 2000 - 441);
    }
}
