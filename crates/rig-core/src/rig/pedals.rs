//! The 14 stompboxes, ported from `buildPedalNodes` in `src/audio/pedalboardGraph.ts`: same
//! parameter defaults, formulas and node order. Keep the two in step when either changes.
//!
//! Signal layout follows the browser chain. Pre-amp pedals are mono (NAM keeps only the left
//! channel, so a pre-amp reverb is heard through its left IR). Post-amp pedals are mono up to the
//! first reverb, whose two-channel IR makes the signal stereo; pedals after it run per channel.

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::compressor::{Compressor, CompressorSettings};
use super::convolver::{Convolver, IrPartitions, web_audio_normalization_scale};
use super::filters::{Biquad, BiquadKind};
use super::modulation::{Chorus, DelayLine, FeedbackDelay, Phaser, TempoContext, Tremolo};
use super::plugin_host::HostedPlugin;
use super::shaper::{WaveShaper, clipping_curve};
use crate::metronome::{MetronomeConfig, NoteDuration};

/// Instrument voicing for amp/cab polish and drive pedal pre-filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RigVoicing {
    #[default]
    Guitar,
    Bass,
}

/// An enabled pedal as the UI sends it, in signal-chain order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PedalSpec {
    #[serde(rename = "type")]
    pub kind: String,
    /// "pre" (before the amp) or "post" (effects loop).
    pub position: String,
    #[serde(default)]
    pub params: HashMap<String, f64>,
    #[serde(default)]
    pub voicing: RigVoicing,
}

impl PedalSpec {
    /// `(p.name ?? default) / 100`
    fn knob(&self, name: &str, default: f64) -> f64 {
        self.params
            .get(name)
            .copied()
            .filter(|v| v.is_finite())
            .unwrap_or(default)
            / 100.0
    }

    fn raw(&self, name: &str, default: f64) -> f64 {
        self.params
            .get(name)
            .copied()
            .filter(|v| v.is_finite())
            .unwrap_or(default)
    }

    fn is_pre(&self) -> bool {
        self.position == "pre"
    }

    fn sync_duration(&self, default_div: NoteDuration) -> Option<NoteDuration> {
        if self.raw("sync", 0.0) >= 0.5 {
            let idx = self
                .raw("syncDiv", default_div.as_index() as f64)
                .round()
                .max(0.0) as usize;
            Some(NoteDuration::from_index(idx))
        } else {
            None
        }
    }
}

/// Web Audio's default `Q` for filters the browser chain leaves unset (1, i.e. 1 dB for LP/HP).
const DEFAULT_Q: f64 = 1.0;

/// Filters → gain → waveshaper → filters → gain: the shape of every drive pedal but the Klon.
pub struct Drive {
    pre: Vec<Biquad>,
    pre_gain: f32,
    shaper: WaveShaper,
    post: Vec<Biquad>,
    out_gain: f32,
}

impl Drive {
    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let mut y = x;
        for f in &mut self.pre {
            y = f.process(y);
        }
        y = self.shaper.process(y * self.pre_gain);
        for f in &mut self.post {
            y = f.process(y);
        }
        y * self.out_gain
    }
}

/// Klon: clean blend + soft-clipped wet → treble shelf → output.
///
/// The clean path is delayed by the oversampler's latency so the two paths sum in phase, as in
/// the real circuit. (In the browser, Web Audio delays only the oversampled path, ~2.4 ms, which
/// comb-filters the blend; that's not copied here.)
pub struct Klon {
    dry_line: DelayLine,
    dry_delay: f32,
    dry: f32,
    wet_drive: f32,
    shaper: WaveShaper,
    wet_mix: f32,
    shelf: Biquad,
    out_gain: f32,
}

pub struct ReverbChannel {
    conv: Convolver,
    dry: f32,
    wet: f32,
}

impl ReverbChannel {
    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        x * self.dry + self.conv.process(x) * self.wet
    }
}

pub enum Pedal {
    Comp {
        comp: Compressor,
        out_gain: f32,
    },
    Drive(Drive),
    Klon(Klon),
    Eq([Biquad; 3]),
    Chorus(Chorus),
    Delay(FeedbackDelay),
    Phaser(Phaser),
    Tremolo(Tremolo),
    Reverb(ReverbChannel),
    /// Reference to a hosted external VST3/AU plugin owned by `RigChain` (processed block-wise).
    ExternalPlugin(u64),
}

impl Pedal {
    #[inline]
    pub fn process(&mut self, x: f32, tempo: TempoContext) -> f32 {
        match self {
            Self::Comp { comp, out_gain } => comp.process(x) * *out_gain,
            Self::Drive(d) => d.process(x),
            Self::Klon(k) => {
                let wet = k.shaper.process(x * k.wet_drive) * k.wet_mix;
                k.dry_line.write(x);
                let dry = k.dry_line.read(k.dry_delay + 1.0);
                k.shelf.process(dry * k.dry + wet) * k.out_gain
            }
            Self::Eq([b, m, t]) => t.process(m.process(b.process(x))),
            Self::Chorus(c) => c.process(x, tempo),
            Self::Delay(d) => d.process(x, tempo),
            Self::Phaser(p) => p.process(x, tempo),
            Self::Tremolo(t) => t.process(x, tempo),
            Self::Reverb(r) => r.process(x),
            Self::ExternalPlugin(_) => x,
        }
    }
}

/// A reverb's prepared stereo IR plus its mix, shared by the per-channel convolvers.
pub struct ReverbIr {
    left: Arc<IrPartitions>,
    right: Arc<IrPartitions>,
    dry: f32,
    wet: f32,
}

impl ReverbIr {
    fn channel(&self, right: bool) -> ReverbChannel {
        let ir = if right { &self.right } else { &self.left };
        ReverbChannel {
            conv: Convolver::from_partitions(Arc::clone(ir)),
            dry: self.dry,
            wet: self.wet,
        }
    }
}

/// Port of `createReverbImpulse`: two channels of one-pole-filtered noise under a (1 − t)^2.6
/// envelope. A fixed seed keeps the room the same each time the chain is rebuilt.
pub fn reverb_impulse(sample_rate: f64, decay_sec: f64, tone01: f64) -> [Vec<f32>; 2] {
    let length = ((sample_rate * decay_sec.clamp(0.35, 3.5)).floor() as usize).max(1024);
    let lp_alpha = (0.12 + tone01 * 0.55) as f32;
    let mut seed: u32 = 0x9E37_79B9;
    let mut white = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed as f32 / u32::MAX as f32) * 2.0 - 1.0
    };
    let mut make = || {
        let mut lp = 0.0f32;
        (0..length)
            .map(|i| {
                let t = i as f64 / length as f64;
                let env = (1.0 - t).powf(2.6) as f32;
                lp += lp_alpha * (white() - lp);
                lp * env
            })
            .collect::<Vec<f32>>()
    };
    let left = make();
    let right = make();
    [left, right]
}

/// One pedal ready to be instantiated per channel.
enum Stage {
    Mono(Box<dyn Fn() -> Pedal + Send>),
    Reverb(ReverbIr),
    ExternalPlugin(u64),
}

fn drive_shaper(drive: f64, asym: f64, hard: bool, oversample: u8) -> WaveShaper {
    WaveShaper::new(clipping_curve(drive, asym, hard), oversample)
}

fn bq(kind: BiquadKind, sr: f64, f: f64, q: f64, g: f64) -> Biquad {
    Biquad::new(kind, sr, f, q, g)
}

/// Prepares a pedal (allocating, including any reverb IR FFTs). `None` for unknown types.
#[expect(
    clippy::too_many_lines,
    reason = "Flat dispatch table mapping each pedal kind to its DSP topology"
)]
fn prepare(spec: &PedalSpec, sr: f64) -> Option<Stage> {
    use BiquadKind::{Highpass, Highshelf, Lowpass, Lowshelf, Peaking};
    let s = spec.clone();
    let mono = |f: Box<dyn Fn() -> Pedal + Send>| Some(Stage::Mono(f));
    match spec.kind.as_str() {
        "comp" => mono(Box::new(move || {
            let sustain = s.knob("sustain", 55.0);
            let level = s.knob("level", 65.0);
            let settings = CompressorSettings {
                threshold_db: (-8.0 - sustain * 30.0) as f32,
                knee_db: 14.0,
                ratio: (2.5 + sustain * 6.5) as f32,
                attack_sec: 0.004,
                release_sec: 0.16,
            };
            Pedal::Comp {
                comp: Compressor::new(sr as f32, settings),
                out_gain: (0.65 + level * 1.1) as f32,
            }
        })),
        "ts808" => mono(Box::new(move || {
            let (drive, tone, level) = (
                s.knob("drive", 25.0),
                s.knob("tone", 65.0),
                s.knob("level", 70.0),
            );
            let is_bass = s.voicing == RigVoicing::Bass;
            Pedal::Drive(Drive {
                pre: vec![
                    bq(Highpass, sr, if is_bass { 28.0 } else { 85.0 }, 0.71, 0.0),
                    bq(
                        Lowshelf,
                        sr,
                        if is_bass { 120.0 } else { 220.0 },
                        DEFAULT_Q,
                        if is_bass { -1.2 } else { -4.2 },
                    ),
                    bq(Peaking, sr, 740.0, 1.05, 3.2 + drive * 2.8),
                ],
                pre_gain: (0.95 + drive * 2.4) as f32,
                shaper: drive_shaper(0.65 + drive * 8.0, 0.08, false, 2),
                post: vec![bq(Lowpass, sr, 2800.0 + tone * 5200.0, DEFAULT_Q, 0.0)],
                out_gain: (0.62 + level * 0.68) as f32,
            })
        })),
        "klon" => mono(Box::new(move || {
            let (gain, treble, output) = (
                s.knob("gain", 40.0),
                s.knob("treble", 58.0),
                s.knob("output", 70.0),
            );
            let shaper = drive_shaper(1.8 + gain * 8.0, 0.18, false, 2);
            Pedal::Klon(Klon {
                dry_line: DelayLine::new(sr, 0.002),
                // Whole samples: the half-sample left over only matters near the sample rate.
                dry_delay: shaper.latency_samples().round(),
                dry: (0.72 - gain * 0.48).max(0.15) as f32,
                wet_drive: (1.0 + gain * 4.2) as f32,
                shaper,
                wet_mix: (0.45 + gain * 0.55) as f32,
                shelf: bq(Highshelf, sr, 2600.0, DEFAULT_Q, (treble - 0.5) * 12.0),
                out_gain: (0.55 + output * 1.25) as f32,
            })
        })),
        "ds1" | "rat" | "metal-dist" => mono(Box::new(move || {
            let kind = s.kind.as_str();
            let metal = kind == "metal-dist";
            let drive = match kind {
                "ds1" => s.knob("dist", 65.0),
                "rat" => s.knob("distortion", 70.0),
                _ => s.knob("gain", 80.0),
            };
            let level = if kind == "rat" {
                s.knob("volume", 68.0)
            } else {
                s.knob("level", 65.0)
            };
            let eq = match kind {
                "metal-dist" => bq(Peaking, sr, 820.0, 1.2, -s.knob("scoop", 65.0) * 11.0),
                // The Rat's filter works in reverse: higher = darker.
                "rat" => bq(
                    Lowpass,
                    sr,
                    5600.0 - s.knob("filter", 45.0) * 3900.0,
                    DEFAULT_Q,
                    0.0,
                ),
                _ => bq(
                    Lowpass,
                    sr,
                    1900.0 + s.knob("tone", 50.0) * 4400.0,
                    DEFAULT_Q,
                    0.0,
                ),
            };
            let is_bass = s.voicing == RigVoicing::Bass;
            let pre_hp_hz = match (is_bass, metal) {
                (true, true) => 30.0,
                (true, false) => 25.0,
                (false, true) => 115.0,
                (false, false) => 95.0,
            };
            Pedal::Drive(Drive {
                pre: vec![bq(Highpass, sr, pre_hp_hz, DEFAULT_Q, 0.0)],
                pre_gain: (1.6 + drive * if metal { 8.5 } else { 6.0 }) as f32,
                shaper: drive_shaper(
                    4.0 + drive * if metal { 28.0 } else { 18.0 },
                    if kind == "rat" { 0.25 } else { 0.14 },
                    true,
                    2,
                ),
                post: vec![eq],
                out_gain: (0.35 + level * 0.9) as f32,
            })
        })),
        "eq7" => mono(Box::new(move || {
            let band = |name: &str, default: f64| ((s.raw(name, default) - 50.0) / 50.0) * 10.0;
            let low_hz = if s.voicing == RigVoicing::Bass {
                80.0
            } else {
                140.0
            };
            Pedal::Eq([
                bq(Lowshelf, sr, low_hz, DEFAULT_Q, band("bass", 55.0)),
                bq(Peaking, sr, 850.0, 1.0, band("mid", 45.0)),
                bq(Highshelf, sr, 2800.0, DEFAULT_Q, band("treble", 60.0)),
            ])
        })),
        "chorus" => mono(Box::new(move || {
            Pedal::Chorus(Chorus::new(
                sr,
                0.25 + s.knob("rate", 35.0) * 3.8,
                0.001 + s.knob("depth", 55.0) * 0.0055,
                s.knob("mix", 45.0),
                s.sync_duration(NoteDuration::Bar),
            ))
        })),
        "delay" => mono(Box::new(move || {
            Pedal::Delay(FeedbackDelay::new(
                sr,
                (s.raw("time", 320.0) / 1000.0).clamp(0.06, 2.0),
                s.knob("feedback", 35.0).min(0.82),
                s.knob("mix", 28.0),
                s.sync_duration(NoteDuration::EighthDotted),
            ))
        })),
        "blues-driver" => mono(Box::new(move || {
            let (gain, tone, level) = (
                s.knob("gain", 48.0),
                s.knob("tone", 55.0),
                s.knob("level", 68.0),
            );
            let hp_hz = if s.voicing == RigVoicing::Bass {
                24.0
            } else {
                72.0
            };
            Pedal::Drive(Drive {
                pre: vec![bq(Highpass, sr, hp_hz, DEFAULT_Q, 0.0)],
                pre_gain: (1.1 + gain * 4.4) as f32,
                shaper: drive_shaper(1.4 + gain * 10.5, 0.22, false, 2),
                post: vec![bq(Highshelf, sr, 1800.0, DEFAULT_Q, (tone - 0.5) * 14.0)],
                out_gain: (0.52 + level * 0.9) as f32,
            })
        })),
        "fuzz" => mono(Box::new(move || {
            let (sustain, tone, volume) = (
                s.knob("sustain", 75.0),
                s.knob("tone", 50.0),
                s.knob("volume", 65.0),
            );
            Pedal::Drive(Drive {
                pre: Vec::new(),
                pre_gain: (2.4 + sustain * 12.0) as f32,
                shaper: drive_shaper(8.0 + sustain * 32.0, 0.06, true, 4),
                post: vec![
                    bq(Peaking, sr, 950.0, 0.85, -7.5),
                    bq(Lowpass, sr, 1400.0 + tone * 5400.0, DEFAULT_Q, 0.0),
                ],
                out_gain: (0.34 + volume * 0.72) as f32,
            })
        })),
        "phaser" => mono(Box::new(move || {
            Pedal::Phaser(Phaser::new(
                sr,
                s.knob("speed", 35.0),
                s.knob("depth", 70.0),
                s.sync_duration(NoteDuration::Half),
            ))
        })),
        "tremolo" => mono(Box::new(move || {
            Pedal::Tremolo(Tremolo::new(
                sr,
                s.knob("rate", 45.0),
                s.knob("depth", 55.0),
                s.sync_duration(NoteDuration::Eighth),
            ))
        })),
        "reverb" => {
            let decay = 0.4 + spec.knob("decay", 45.0) * 2.4;
            let mix = spec.knob("mix", 26.0);
            let [l, r] = reverb_impulse(sr, decay, spec.knob("tone", 60.0));
            // ConvolverNode normalises over both channels of the IR together.
            let scale = web_audio_normalization_scale(&[&l, &r], sr);
            Some(Stage::Reverb(ReverbIr {
                left: Arc::new(IrPartitions::new(&l, scale)),
                right: Arc::new(IrPartitions::new(&r, scale)),
                dry: (1.0 - mix * 0.3) as f32,
                wet: (mix * 0.9) as f32,
            }))
        }
        "plugin" => {
            let slot_id = spec.raw("slotId", 0.0).round().max(0.0) as u64;
            (slot_id > 0).then_some(Stage::ExternalPlugin(slot_id))
        }
        _ => None,
    }
}

enum PostNode {
    Mono(Box<Pedal>),
    Stereo(Box<Pedal>, Box<Pedal>),
    Reverb(Box<ReverbChannel>, Box<ReverbChannel>),
    ExternalPlugin(u64),
}

/// The pedals around the amp, built off the audio thread and swapped in whole.
pub struct PedalChain {
    pre: Vec<Pedal>,
    post: Vec<PostNode>,
    /// Types the native rig doesn't know (from a newer UI); they're skipped.
    pub unknown: Vec<String>,
}

impl PedalChain {
    pub const fn empty() -> Self {
        Self {
            pre: Vec::new(),
            post: Vec::new(),
            unknown: Vec::new(),
        }
    }

    /// Builds the chain for `specs` (enabled pedals in order). Allocates: off the audio thread.
    pub fn build(specs: &[PedalSpec], sample_rate: f64) -> Self {
        let mut chain = Self::empty();
        let mut post_is_stereo = false;
        for spec in specs {
            let Some(stage) = prepare(spec, sample_rate) else {
                chain.unknown.push(spec.kind.clone());
                continue;
            };
            match (spec.is_pre(), stage) {
                (true, Stage::Mono(make)) => chain.pre.push(make()),
                (true, Stage::Reverb(ir)) => chain.pre.push(Pedal::Reverb(ir.channel(false))),
                (true, Stage::ExternalPlugin(id)) => chain.pre.push(Pedal::ExternalPlugin(id)),
                (false, Stage::Mono(make)) => {
                    if post_is_stereo {
                        chain
                            .post
                            .push(PostNode::Stereo(Box::new(make()), Box::new(make())));
                    } else {
                        chain.post.push(PostNode::Mono(Box::new(make())));
                    }
                }
                (false, Stage::Reverb(ir)) => {
                    post_is_stereo = true;
                    chain.post.push(PostNode::Reverb(
                        Box::new(ir.channel(false)),
                        Box::new(ir.channel(true)),
                    ));
                }
                (false, Stage::ExternalPlugin(id)) => {
                    post_is_stereo = true;
                    chain.post.push(PostNode::ExternalPlugin(id));
                }
            }
        }
        chain
    }

    #[inline]
    pub fn process_pre(&mut self, x: f32, tempo: TempoContext) -> f32 {
        self.pre.iter_mut().fold(x, |y, p| p.process(y, tempo))
    }

    /// Block-wise pre-amp processing supporting both built-in pedals and hosted VST3/AU plugins.
    pub fn process_pre_block(
        &mut self,
        io: &mut [f32],
        start_q: f64,
        q_step: f64,
        met_cfg: MetronomeConfig,
        plugins: &mut [Box<HostedPlugin>],
    ) {
        for pedal in &mut self.pre {
            if let Pedal::ExternalPlugin(slot_id) = pedal {
                if let Some(host) = plugins.iter_mut().find(|p| p.slot_id() == *slot_id) {
                    host.process_mono(io);
                }
            } else {
                for (i, s) in io.iter_mut().enumerate() {
                    let tempo = TempoContext {
                        bpm: met_cfg.bpm,
                        time_sig: met_cfg.time_sig,
                        quarter_pos: start_q + (i as f64) * q_step,
                    };
                    *s = pedal.process(*s, tempo);
                }
            }
        }
    }

    /// Post-amp pedals: mono in, stereo out (single-sample helper for unit tests).
    #[inline]
    pub fn process_post(&mut self, x: f32, tempo: TempoContext) -> (f32, f32) {
        let mut l = x;
        let mut r = x;
        let mut split = false;
        for node in &mut self.post {
            match node {
                PostNode::Mono(p) => {
                    l = p.process(l, tempo);
                    r = l;
                }
                PostNode::Stereo(pl, pr) => {
                    l = pl.process(l, tempo);
                    r = pr.process(r, tempo);
                }
                PostNode::Reverb(rl, rr) => {
                    if !split {
                        r = l;
                        split = true;
                    }
                    l = rl.process(l);
                    r = rr.process(r);
                }
                PostNode::ExternalPlugin(_) => {
                    split = true;
                }
            }
        }
        (l, r)
    }

    /// Block-wise post-amp processing: reads mono input from `left`, writes stereo to `(left, right)`.
    pub fn process_post_block(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        start_q: f64,
        q_step: f64,
        met_cfg: MetronomeConfig,
        plugins: &mut [Box<HostedPlugin>],
    ) {
        let n = left.len().min(right.len());
        let left = &mut left[..n];
        let right = &mut right[..n];
        let mut split = false;
        for node in &mut self.post {
            match node {
                PostNode::Mono(p) => {
                    for (i, s) in left.iter_mut().enumerate() {
                        let tempo = TempoContext {
                            bpm: met_cfg.bpm,
                            time_sig: met_cfg.time_sig,
                            quarter_pos: start_q + (i as f64) * q_step,
                        };
                        *s = p.process(*s, tempo);
                    }
                }
                PostNode::Stereo(pl, pr) => {
                    if !split {
                        right.copy_from_slice(left);
                        split = true;
                    }
                    for (i, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
                        let tempo = TempoContext {
                            bpm: met_cfg.bpm,
                            time_sig: met_cfg.time_sig,
                            quarter_pos: start_q + (i as f64) * q_step,
                        };
                        *l = pl.process(*l, tempo);
                        *r = pr.process(*r, tempo);
                    }
                }
                PostNode::Reverb(rl, rr) => {
                    if !split {
                        right.copy_from_slice(left);
                        split = true;
                    }
                    for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                        *l = rl.process(*l);
                        *r = rr.process(*r);
                    }
                }
                PostNode::ExternalPlugin(slot_id) => {
                    if !split {
                        right.copy_from_slice(left);
                        split = true;
                    }
                    if let Some(host) = plugins.iter_mut().find(|p| p.slot_id() == *slot_id) {
                        host.process_stereo(left, right);
                    }
                }
            }
        }
        if !split {
            right.copy_from_slice(left);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;
    const ALL: [&str; 14] = [
        "comp",
        "ts808",
        "klon",
        "blues-driver",
        "ds1",
        "rat",
        "fuzz",
        "metal-dist",
        "eq7",
        "phaser",
        "chorus",
        "tremolo",
        "delay",
        "reverb",
    ];

    fn spec(kind: &str, position: &str) -> PedalSpec {
        PedalSpec {
            kind: kind.into(),
            position: position.into(),
            params: HashMap::new(),
            voicing: RigVoicing::Guitar,
        }
    }

    #[test]
    fn bass_voicing_preserves_low_e1_energy_in_drive_pedals() {
        for kind in ["ts808", "ds1", "blues-driver"] {
            let mut guitar_spec = spec(kind, "pre");
            guitar_spec.voicing = RigVoicing::Guitar;
            let mut bass_spec = spec(kind, "pre");
            bass_spec.voicing = RigVoicing::Bass;

            let mut guitar_chain = PedalChain::build(&[guitar_spec], SR);
            let mut bass_chain = PedalChain::build(&[bass_spec], SR);

            let n = 4800;
            let mut guitar_sq = 0.0_f64;
            let mut bass_sq = 0.0_f64;
            for i in 0..n {
                // Small-signal 41.2 Hz E1 sine keeps pre-HPF attenuation measurable before clipping saturation
                let x = 0.015 * (2.0 * std::f32::consts::PI * 41.2 * i as f32 / SR as f32).sin();
                let tempo = TempoContext::default();
                let g = guitar_chain.process_pre(x, tempo);
                let b = bass_chain.process_pre(x, tempo);
                if i >= 1200 {
                    guitar_sq += f64::from(g) * f64::from(g);
                    bass_sq += f64::from(b) * f64::from(b);
                }
            }
            assert!(
                bass_sq > guitar_sq * 1.35,
                "{kind}: bass voicing should preserve 41.2 Hz energy (bass={bass_sq:.4}, guitar={guitar_sq:.4})"
            );
        }
    }

    fn run_post(chain: &mut PedalChain, n: usize) -> (Vec<f32>, Vec<f32>) {
        let tempo = TempoContext::default();
        (0..n)
            .map(|i| {
                chain.process_post(
                    0.25 * (2.0 * std::f32::consts::PI * 196.0 * i as f32 / SR as f32).sin(),
                    tempo,
                )
            })
            .unzip()
    }

    #[test]
    fn every_pedal_builds_and_stays_bounded_with_defaults() {
        for kind in ALL {
            let mut chain = PedalChain::build(&[spec(kind, "post")], SR);
            assert!(chain.unknown.is_empty(), "{kind}");
            let (l, r) = run_post(&mut chain, 48_000);
            for (a, b) in l.iter().zip(&r) {
                assert!(
                    a.is_finite() && b.is_finite() && a.abs() < 4.0 && b.abs() < 4.0,
                    "{kind}: {a} {b}"
                );
            }
            let peak = l[24_000..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(peak > 0.01, "{kind} should pass signal, peak {peak}");
        }
    }

    fn goertzel(x: &[f32], freq: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * freq / SR;
        let (mut s1, mut s2) = (0.0f64, 0.0f64);
        for &v in x {
            let s0 = f64::from(v) + 2.0 * w.cos() * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2
    }

    #[test]
    fn drives_add_harmonics_and_clean_pedals_do_not() {
        // 0.5 s of a 196 Hz sine is a whole number of cycles, so harmonic bins are exact.
        let thd = |kind: &str| {
            let mut chain = PedalChain::build(&[spec(kind, "post")], SR);
            let (l, _) = run_post(&mut chain, 48_000);
            let tail = &l[24_000..];
            let h: f64 = (2..=5).map(|k| goertzel(tail, 196.0 * f64::from(k))).sum();
            h / goertzel(tail, 196.0)
        };
        for kind in [
            "ts808",
            "ds1",
            "rat",
            "metal-dist",
            "fuzz",
            "blues-driver",
            "klon",
        ] {
            let r = thd(kind);
            assert!(r > 1e-3, "{kind} harmonic ratio {r:.2e}");
        }
        for kind in ["eq7", "delay"] {
            let r = thd(kind);
            assert!(r < 1e-6, "{kind} should be linear, harmonic ratio {r:.2e}");
        }
    }

    #[test]
    fn mono_until_a_post_reverb_then_stereo() {
        let mut dry = PedalChain::build(&[spec("delay", "post"), spec("chorus", "post")], SR);
        let (l, r) = run_post(&mut dry, 9600);
        assert_eq!(l, r);
        let mut wet = PedalChain::build(&[spec("reverb", "post"), spec("tremolo", "post")], SR);
        let (l, r) = run_post(&mut wet, 24_000);
        assert!(
            l.iter().zip(&r).any(|(a, b)| (a - b).abs() > 1e-4),
            "reverb should decorrelate L and R"
        );
    }

    #[test]
    fn pre_reverb_stays_mono() {
        let chain = PedalChain::build(&[spec("reverb", "pre")], SR);
        assert_eq!(chain.pre.len(), 1);
        assert!(chain.post.is_empty());
    }

    #[test]
    fn unknown_types_are_reported_and_skipped() {
        let chain = PedalChain::build(&[spec("wah", "pre"), spec("ts808", "pre")], SR);
        assert_eq!(chain.unknown, vec!["wah".to_string()]);
        assert_eq!(chain.pre.len(), 1);
    }

    #[test]
    fn params_follow_the_ui_values() {
        let mut quiet = spec("eq7", "post");
        quiet.params.insert("bass".into(), 0.0);
        quiet.params.insert("mid".into(), 0.0);
        quiet.params.insert("treble".into(), 0.0);
        let mut chain = PedalChain::build(&[quiet], SR);
        let (l, _) = run_post(&mut chain, 9600);
        let peak = f64::from(l[4800..].iter().fold(0.0f32, |m, s| m.max(s.abs())));
        let expected = 0.25
            * Biquad::new(BiquadKind::Lowshelf, SR, 140.0, DEFAULT_Q, -10.0)
                .magnitude_at(SR, 196.0)
            * Biquad::new(BiquadKind::Peaking, SR, 850.0, 1.0, -10.0).magnitude_at(SR, 196.0)
            * Biquad::new(BiquadKind::Highshelf, SR, 2800.0, DEFAULT_Q, -10.0)
                .magnitude_at(SR, 196.0);
        assert!(
            (peak - expected).abs() < 0.01 * expected,
            "peak {peak} vs {expected}"
        );
    }

    #[test]
    fn reverb_impulse_matches_the_js_shape() {
        let [l, r] = reverb_impulse(SR, 1.0, 0.6);
        assert_eq!(l.len(), 48_000);
        assert_ne!(l, r);
        let early: f32 = l[..4800].iter().map(|s| s.abs()).sum();
        let late: f32 = l[40_000..44_800].iter().map(|s| s.abs()).sum();
        assert!(late < early * 0.05, "envelope should decay");
        assert_eq!(reverb_impulse(SR, 0.1, 0.5)[0].len(), (SR * 0.35) as usize);
    }

    /// Compares each pedal with the browser's own graph. `PEDAL_REF_DIR` holds little-endian f32
    /// files at 48 kHz: `input.f32`, and for each type `<type>.f32` / `<type>_R.f32`, rendered by
    /// feeding that input through `buildPedalNodes(ctx, createPedalInstance(type, { position:
    /// 'post' }))` in a stereo `OfflineAudioContext` (Chromium). Reports error-to-signal ratio after
    /// alignment (Chromium's oversampling and compressor look-ahead add latency) and level.
    /// `PEDAL_REF_DIR=… cargo test --release -- --ignored pedal_parity --nocapture`
    #[test]
    #[ignore = "Requires PEDAL_REF_DIR browser reference captures; run with --ignored"]
    fn pedal_parity_with_web_audio() {
        let dir = std::env::var("PEDAL_REF_DIR").expect("PEDAL_REF_DIR");
        let read = |name: &str| -> Vec<f32> {
            std::fs::read(format!("{dir}/{name}.f32"))
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()
        };
        let input = read("input");
        let energy = |x: &[f32]| x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>();
        for kind in ALL {
            let reference = read(kind);
            let mut chain = PedalChain::build(&[spec(kind, "post")], SR);
            let tempo = TempoContext::default();
            let (native, native_r): (Vec<f32>, Vec<f32>) =
                input.iter().map(|&x| chain.process_post(x, tempo)).unzip();
            let window = 4_800..input.len() - 800;
            if kind == "reverb" {
                // Different noise, same recipe: compare the level of the wet tail in both channels.
                let reference_r = read("reverb_R");
                let ratio_l = energy(&native[window.clone()]) / energy(&reference[window.clone()]);
                let ratio_r = energy(&native_r[window.clone()]) / energy(&reference_r[window]);
                println!(
                    "{kind:13} level ratio L {:.3} R {:.3} (dB {:+.2} / {:+.2})",
                    ratio_l,
                    ratio_r,
                    10.0 * ratio_l.log10(),
                    10.0 * ratio_r.log10()
                );
                continue;
            }
            let (mut best_lag, mut best_esr) = (0i64, f64::MAX);
            for lag in -400i64..=400 {
                let err: f64 = window
                    .clone()
                    .map(|i| {
                        let j = i.saturating_add_signed(lag as isize);
                        (f64::from(native[j]) - f64::from(reference[i])).powi(2)
                    })
                    .sum();
                let esr = err / energy(&reference[window.clone()]);
                if esr < best_esr {
                    best_esr = esr;
                    best_lag = lag;
                }
            }
            let aligned: Vec<f32> = window
                .clone()
                .map(|i| native[i.saturating_add_signed(best_lag as isize)])
                .collect();
            let level_db = 10.0 * (energy(&aligned) / energy(&reference[window])).log10();
            println!(
                "{kind:13} ESR {best_esr:.2e} at lag {best_lag:+} samples, level {level_db:+.2} dB"
            );
        }
    }
}
