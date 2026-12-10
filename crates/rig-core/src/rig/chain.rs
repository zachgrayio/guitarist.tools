//! The live rig's DSP, mirroring the browser chain (`src/audio/pedalboardGraph.ts` and
//! `src/audio/namWorklet.ts`) for amp + NAM + cab:
//!
//!   trim → input noise gate → pre-amp pedals
//!   → [NAM on: input gain → gate → NAM → ×output gain×loudness → clamp → DC block → fade-in
//!      → post-EQ → cab IR + polish (or a 5.2 kHz safety low-pass while no IR)]
//!     [NAM off: 7.2 kHz low-pass]
//!   → post-amp pedals (stereo from the first reverb on) → limiter → volume → output gate
//!
//! `process_block` never allocates, locks or makes system calls. Models and IRs are built
//! elsewhere and handed in whole; what they replace is handed back to be dropped elsewhere.

use serde::{Deserialize, Serialize};

use super::compressor::{Compressor, CompressorSettings};
use super::convolver::Convolver;
use super::filters::{Biquad, BiquadKind, DcBlocker};
use super::gate::{DEFAULT_INPUT_GATE_DB, INPUT_GATE_MIN_DB, InputNoiseGate};
use super::pedals::{PedalChain, RigVoicing};
use super::plugin_host::{HostTransport, HostedPlugin};
use super::resampler::RateBridge;
use crate::metronome::{MetronomeConfig, MetronomeEngine, MetronomeStatus};

const fn default_input_gate_db_off() -> f32 {
    INPUT_GATE_MIN_DB
}

/// Mirrors `NamConfig` plus the live trim, front-end input noise gate, and volume. Sent from the
/// UI whenever the rig changes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "IPC DTO mirrors independent frontend NamConfig enable toggles"
)]
pub struct RigParams {
    pub trim_db: f32,
    /// Front-of-chain input noise gate threshold in dBFS (`<= -89` = Off).
    #[serde(default = "default_input_gate_db_off")]
    pub input_gate_db: f32,
    pub nam_enabled: bool,
    pub input_db: f32,
    pub output_db: f32,
    pub normalize: bool,
    pub gate_threshold_db: f32,
    pub eq_enabled: bool,
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub cab_enabled: bool,
    pub volume: f32,
    #[serde(default)]
    pub voicing: RigVoicing,
}

impl Default for RigParams {
    fn default() -> Self {
        Self {
            trim_db: 0.0,
            input_gate_db: DEFAULT_INPUT_GATE_DB,
            nam_enabled: true,
            input_db: 0.0,
            output_db: 0.0,
            normalize: true,
            gate_threshold_db: -80.0,
            eq_enabled: false,
            bass: 50.0,
            mid: 50.0,
            treble: 50.0,
            cab_enabled: true,
            volume: 0.80,
            voicing: RigVoicing::Guitar,
        }
    }
}

/// A NAM model ready for the audio thread.
pub struct LoadedModel {
    pub model: nam_rs::Model,
    /// Brings the capture to the NAM plugin's -18 dB reference when `normalize` is on.
    pub loudness_gain: f32,
    /// Runs the model at its trained rate when the device runs at another (e.g. 44.1 vs 48 kHz).
    bridge: Option<RateBridge>,
}

impl LoadedModel {
    /// Parses and builds a model for a stream at `device_rate`. Allocates and can take a while:
    /// call off the audio thread.
    pub fn from_json(json: &str, device_rate: f64) -> Result<Self, String> {
        let file = nam_rs::NamModel::from_json_str(json)
            .map_err(|e| format!("Not a valid .nam file: {e}"))?;
        let mut model =
            nam_rs::Model::from_nam(&file).map_err(|e| format!("Unsupported .nam model: {e}"))?;
        // A2 slimmable captures hold several sizes; run the full-quality one.
        if let Some(slim) = model.as_slimmable_mut() {
            let last = slim.len().saturating_sub(1);
            slim.select_and_reset(last);
        }
        let model_rate = model.expected_sample_rate();
        let bridge = ((model_rate - device_rate).abs() > 1.0)
            .then(|| RateBridge::new(device_rate, model_rate, MAX_BLOCK));
        Ok(Self {
            loudness_gain: loudness_gain(model.loudness()),
            model,
            bridge,
        })
    }

    pub fn expected_sample_rate(&self) -> f64 {
        self.model.expected_sample_rate()
    }

    pub const fn is_resampled(&self) -> bool {
        self.bridge.is_some()
    }
}

/// Same rule as the worklet: -18 dB reference, clamped to 0.12–8×; 1× without loudness data.
pub fn loudness_gain(loudness_db: Option<f32>) -> f32 {
    match loudness_db {
        Some(db) if db.is_finite() => db_to_gain(-18.0 - db).clamp(0.12, 8.0),
        _ => 1.0,
    }
}

#[inline]
pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Largest block processed in one pass; longer callbacks are split.
pub const MAX_BLOCK: usize = 4096;
const FADE_IN_SEC: f32 = 0.014;
const OUTPUT_GATE_SEC: f32 = 0.03;
/// Like the browser's rebuild: dip the output, swap the pedals, ramp back up.
const SWAP_DOWN_SEC: f32 = 0.004;
const SWAP_UP_SEC: f32 = 0.012;

struct CabFilters {
    hp: Biquad,
    mud: Biquad,
    presence: Biquad,
    lp: Biquad,
    safety_lp: Biquad,
}

pub struct RigChain {
    sample_rate: f32,
    params: RigParams,
    model: Option<Box<LoadedModel>>,
    ir: Option<Box<Convolver>>,
    trim: f32,
    input_gate: InputNoiseGate,
    input_gain: f32,
    output_gain: f32,
    gate_threshold: f32,
    gate_env: f32,
    dc: DcBlocker,
    fade_len: usize,
    fade_pos: usize,
    eq: [Biquad; 3],
    cab: CabFilters,
    nam_off_lp: Biquad,
    limiter: Compressor,
    master: f32,
    gate_gain: f32,
    gate_target: f32,
    gate_coef: f32,
    scratch: Vec<f32>,
    pedals: Box<PedalChain>,
    pending_pedals: Option<Box<PedalChain>>,
    retired_pedals: Option<Box<PedalChain>>,
    /// Live hosted external plugins (VST3/AU), pre-reserved so inserts never allocate on RT thread.
    #[expect(
        clippy::vec_box,
        reason = "HostedPlugin is transferred as Box<HostedPlugin> across RT command/garbage channels without copying large scratch buffers or allocating during retirement"
    )]
    plugins: Vec<Box<HostedPlugin>>,
    swap_gain: f32,
    swap_down: f32,
    swap_up: f32,
    metronome: MetronomeEngine,
    project_time_samples: i64,
    #[cfg(test)]
    test_right: Vec<f32>,
}

impl RigChain {
    pub fn new(sample_rate: f32) -> Self {
        let sr = f64::from(sample_rate);
        let mut chain = Self {
            sample_rate,
            params: RigParams::default(),
            model: None,
            ir: None,
            trim: 1.0,
            input_gate: InputNoiseGate::new(sample_rate),
            input_gain: 1.0,
            output_gain: 1.0,
            gate_threshold: 0.0,
            gate_env: 0.0,
            dc: DcBlocker::default(),
            fade_len: ((sample_rate * FADE_IN_SEC).round() as usize).max(64),
            fade_pos: 0,
            eq: [Biquad::identity(); 3],
            cab: CabFilters {
                hp: Biquad::new(BiquadKind::Highpass, sr, 82.0, 0.71, 0.0),
                mud: Biquad::new(BiquadKind::Peaking, sr, 250.0, 1.05, -1.6),
                presence: Biquad::new(BiquadKind::Peaking, sr, 3000.0, 0.85, 1.2),
                lp: Biquad::new(BiquadKind::Lowpass, sr, 8600.0, 0.71, 0.0),
                // Web Audio default Q (1 dB) for filters the browser chain leaves at default.
                safety_lp: Biquad::new(BiquadKind::Lowpass, sr, 5200.0, 1.0, 0.0),
            },
            nam_off_lp: Biquad::new(BiquadKind::Lowpass, sr, 7200.0, 1.0, 0.0),
            limiter: Compressor::new(sample_rate, CompressorSettings::LIMITER),
            master: 0.0,
            gate_gain: 0.0,
            gate_target: 0.0,
            gate_coef: 1.0 - (-1.0 / (OUTPUT_GATE_SEC / 4.0 * sample_rate.max(8000.0))).exp(),
            scratch: vec![0.0; MAX_BLOCK],
            pedals: Box::new(PedalChain::empty()),
            pending_pedals: None,
            retired_pedals: None,
            plugins: Vec::with_capacity(16),
            swap_gain: 1.0,
            swap_down: 1.0 / (SWAP_DOWN_SEC * sample_rate.max(8000.0)),
            swap_up: 1.0 / (SWAP_UP_SEC * sample_rate.max(8000.0)),
            metronome: MetronomeEngine::new(sr),
            project_time_samples: 0,
            #[cfg(test)]
            test_right: vec![0.0; MAX_BLOCK],
        };
        chain.set_params(RigParams::default());
        chain
    }

    pub fn set_params(&mut self, p: RigParams) {
        let sr = f64::from(self.sample_rate);
        self.trim = db_to_gain(p.trim_db.clamp(-12.0, 12.0));
        self.input_gate.set_threshold_db(p.input_gate_db);
        self.input_gain = db_to_gain(p.input_db.clamp(-24.0, 24.0));
        self.output_gain = db_to_gain(p.output_db.clamp(-24.0, 24.0));
        self.gate_threshold = if p.gate_threshold_db <= -79.0 {
            0.0
        } else {
            db_to_gain(p.gate_threshold_db)
        };
        let is_bass = p.voicing == RigVoicing::Bass;
        let eq_db = |v: f32, range: f64| ((f64::from(v) - 50.0) / 50.0) * range;
        self.eq[0].retune(Biquad::new(
            BiquadKind::Lowshelf,
            sr,
            if is_bass { 85.0 } else { 135.0 },
            1.0,
            eq_db(p.bass, 9.0),
        ));
        self.eq[1].retune(Biquad::new(
            BiquadKind::Peaking,
            sr,
            820.0,
            1.05,
            eq_db(p.mid, 10.0),
        ));
        self.eq[2].retune(Biquad::new(
            BiquadKind::Highshelf,
            sr,
            2600.0,
            1.0,
            eq_db(p.treble, 9.0),
        ));
        self.cab.hp.retune(Biquad::new(
            BiquadKind::Highpass,
            sr,
            if is_bass { 25.0 } else { 82.0 },
            0.71,
            0.0,
        ));
        self.cab.mud.retune(Biquad::new(
            BiquadKind::Peaking,
            sr,
            if is_bass { 180.0 } else { 250.0 },
            1.05,
            if is_bass { -1.0 } else { -1.6 },
        ));
        self.master = p.volume.clamp(0.0, 1.5) * 0.9;
        self.params = p;
    }

    /// Installs a model, returning the one it replaces so the caller can drop it off-thread.
    pub fn set_model(&mut self, model: Option<Box<LoadedModel>>) -> Option<Box<LoadedModel>> {
        self.dc.reset();
        self.gate_env = 0.0;
        self.fade_pos = 0;
        std::mem::replace(&mut self.model, model)
    }

    pub const fn set_ir(&mut self, ir: Option<Box<Convolver>>) -> Option<Box<Convolver>> {
        std::mem::replace(&mut self.ir, ir)
    }

    /// Queues a new pedal chain; it goes in at the bottom of a short output dip. Returns a queued
    /// chain it displaces, for the caller to drop off-thread.
    pub const fn set_pedals(&mut self, pedals: Box<PedalChain>) -> Option<Box<PedalChain>> {
        self.pending_pedals.replace(pedals)
    }

    /// A chain swapped out during the last block, for the caller to drop off-thread.
    pub const fn take_retired_pedals(&mut self) -> Option<Box<PedalChain>> {
        self.retired_pedals.take()
    }

    /// Installs or replaces a hosted external plugin by `slot_id`, returning any displaced
    /// instance so the caller can drop it off the audio thread.
    pub fn install_plugin(&mut self, plugin: Box<HostedPlugin>) -> Option<Box<HostedPlugin>> {
        let id = plugin.slot_id();
        if let Some(existing) = self.plugins.iter_mut().find(|p| p.slot_id() == id) {
            return Some(std::mem::replace(existing, plugin));
        }
        if self.plugins.len() < self.plugins.capacity() {
            self.plugins.push(plugin);
            None
        } else {
            // Avoid reallocating on the audio thread if >16 simultaneous plugins are somehow added.
            Some(plugin)
        }
    }

    /// Removes a hosted external plugin by `slot_id`, returning it to drop off the audio thread.
    pub fn remove_plugin(&mut self, slot_id: u64) -> Option<Box<HostedPlugin>> {
        self.plugins
            .iter()
            .position(|p| p.slot_id() == slot_id)
            .map(|idx| self.plugins.swap_remove(idx))
    }

    /// Updates one normalized parameter on an installed plugin instance (real-time safe).
    pub fn set_plugin_param(&mut self, slot_id: u64, param_index: usize, value: f32) {
        if let Some(plugin) = self.plugins.iter_mut().find(|p| p.slot_id() == slot_id) {
            plugin.set_parameter(param_index, value);
        }
    }

    /// Loads a factory preset on an installed plugin instance.
    pub fn load_plugin_preset(&mut self, slot_id: u64, preset_number: i32) {
        if let Some(plugin) = self.plugins.iter_mut().find(|p| p.slot_id() == slot_id) {
            plugin.load_preset(preset_number);
        }
    }

    pub const fn set_output_open(&mut self, open: bool) {
        self.gate_target = if open { 1.0 } else { 0.0 };
    }

    pub fn set_metronome(&mut self, config: MetronomeConfig) {
        self.metronome.set_config(config);
    }

    #[must_use]
    pub const fn metronome_status(&self) -> MetronomeStatus {
        self.metronome.status()
    }

    #[must_use]
    pub const fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    /// True while the front-of-chain input noise gate is actively attenuating the input.
    #[must_use]
    pub const fn is_input_gate_clamping(&self) -> bool {
        self.input_gate.is_clamping()
    }

    /// Processes mono input in `left` (at most `MAX_BLOCK` samples); writes the stereo result to
    /// `left` and `right`.
    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        debug_assert!(left.len() <= MAX_BLOCK && right.len() >= left.len());
        let n = left.len();
        let met_cfg = self.metronome.config();
        let start_q = self.metronome.quarter_pos();
        let q_step = (met_cfg.bpm / 60.0) / f64::from(self.sample_rate.max(8_000.0));
        if !self.plugins.is_empty() {
            let bar_q = met_cfg.time_sig.bar_quarters().max(0.25);
            let bar_position_music = (start_q / bar_q).floor() * bar_q;
            let transport = HostTransport {
                tempo_bpm: met_cfg.bpm,
                time_sig_num: i32::from(met_cfg.time_sig.numerator),
                time_sig_den: i32::from(met_cfg.time_sig.denominator),
                playing: true,
                project_time_samples: self.project_time_samples,
                project_time_music: start_q,
                bar_position_music,
            };
            for plugin in &mut self.plugins {
                plugin.set_transport(transport);
            }
        }
        self.project_time_samples = self
            .project_time_samples
            .saturating_add(i64::try_from(n).unwrap_or(i64::MAX));
        self.process_mono_section(left, start_q, q_step);
        self.pedals.process_post_block(
            left,
            &mut right[..n],
            start_q,
            q_step,
            met_cfg,
            &mut self.plugins,
        );
        for (l, r) in left.iter_mut().zip(right[..n].iter_mut()) {
            self.advance_swap();
            let (ll, lr) = self.limiter.process_stereo(*l, *r);
            self.gate_gain += (self.gate_target - self.gate_gain) * self.gate_coef;
            let g = self.master * self.gate_gain * self.swap_gain;
            let click = self.metronome.next_sample();
            *l = (ll * g + click).clamp(-1.0, 1.0);
            *r = (lr * g + click).clamp(-1.0, 1.0);
        }
    }

    /// Mono convenience for tests: the left channel only.
    #[cfg(test)]
    pub fn process_block(&mut self, block: &mut [f32]) {
        let mut right = std::mem::take(&mut self.test_right);
        for chunk in block.chunks_mut(MAX_BLOCK) {
            self.process_stereo(chunk, &mut right[..chunk.len()]);
        }
        self.test_right = right;
    }

    #[inline]
    fn advance_swap(&mut self) {
        if self.pending_pedals.is_some() {
            self.swap_gain -= self.swap_down;
            if self.swap_gain <= 0.0 {
                self.swap_gain = 0.0;
                if let Some(next) = self.pending_pedals.take() {
                    let old = std::mem::replace(&mut self.pedals, next);
                    // The caller collects retired chains after every block. A second swap inside
                    // one block can't happen (the dip takes milliseconds), but if it did, leaking
                    // beats freeing memory on the audio thread.
                    if self.retired_pedals.is_none() {
                        self.retired_pedals = Some(old);
                    } else {
                        #[expect(
                            clippy::mem_forget,
                            reason = "Intentional leak on overflow to avoid deallocating on the real-time audio thread"
                        )]
                        std::mem::forget(old);
                    }
                }
            }
        } else if self.swap_gain < 1.0 {
            self.swap_gain = (self.swap_gain + self.swap_up).min(1.0);
        }
    }

    fn process_mono_section(&mut self, io: &mut [f32], start_q: f64, q_step: f64) {
        let p = self.params;
        let met_cfg = self.metronome.config();
        for s in io.iter_mut() {
            *s = self.input_gate.process(*s * self.trim);
        }
        self.pedals
            .process_pre_block(io, start_q, q_step, met_cfg, &mut self.plugins);

        if p.nam_enabled {
            self.run_nam(io);
            if p.eq_enabled {
                let [bass, mid, treble] = &mut self.eq;
                for s in io.iter_mut() {
                    *s = treble.process(mid.process(bass.process(*s)));
                }
            }
            if p.cab_enabled {
                self.run_cab(io);
            }
        } else {
            for s in io.iter_mut() {
                *s = self.nam_off_lp.process(*s);
            }
        }
    }

    fn run_nam(&mut self, io: &mut [f32]) {
        let Some(loaded) = self.model.as_mut() else {
            // The worklet passes the raw signal through until a model is loaded.
            return;
        };
        let n = io.len();
        let scratch = &mut self.scratch[..n];
        let thr = self.gate_threshold;
        for (dst, &x) in scratch.iter_mut().zip(io.iter()) {
            let mut s = x * self.input_gain;
            if thr > 0.0 {
                let a = s.abs();
                self.gate_env = if a > self.gate_env {
                    0.25 * a + 0.75 * self.gate_env
                } else {
                    0.996 * self.gate_env
                };
                if self.gate_env < thr {
                    let r = self.gate_env / thr;
                    s *= r * r;
                }
            }
            *dst = s;
        }
        let LoadedModel {
            model,
            bridge,
            loudness_gain,
        } = loaded.as_mut();
        match bridge {
            Some(bridge) => bridge.process(scratch, |inner| model.process_buffer(inner)),
            None => model.process_buffer(scratch),
        }
        let loudness_gain = *loudness_gain;
        let total = self.output_gain
            * if self.params.normalize {
                loudness_gain
            } else {
                1.0
            };
        for (out, &y) in io.iter_mut().zip(scratch.iter()) {
            let raw = y * total;
            let clamped = if raw.is_finite() {
                raw.clamp(-2.5, 2.5)
            } else {
                0.0
            };
            let blocked = self.dc.process(clamped);
            let fade = if self.fade_pos < self.fade_len {
                self.fade_pos as f32 / self.fade_len as f32
            } else {
                1.0
            };
            if self.fade_pos < self.fade_len {
                self.fade_pos += 1;
            }
            *out = blocked * fade;
        }
    }

    fn run_cab(&mut self, io: &mut [f32]) {
        let cab = &mut self.cab;
        match self.ir.as_mut() {
            Some(conv) => {
                for s in io.iter_mut() {
                    let wet = conv.process(*s);
                    *s = cab
                        .lp
                        .process(cab.presence.process(cab.mud.process(cab.hp.process(wet))));
                }
            }
            None => {
                for s in io.iter_mut() {
                    *s = cab.safety_lp.process(*s);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn bundled_model_json(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../public/nam/models")
            .join(format!("{name}.nam"));
        std::fs::read_to_string(path).expect("bundled .nam model")
    }

    fn sine(freq: f32, amp: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / SR).sin())
            .collect()
    }

    fn open_chain(params: RigParams) -> RigChain {
        let mut chain = RigChain::new(SR);
        chain.set_params(params);
        chain.set_output_open(true);
        chain
    }

    #[test]
    fn loudness_gain_matches_worklet_rule() {
        assert_eq!(loudness_gain(None), 1.0);
        assert!((loudness_gain(Some(-18.0)) - 1.0).abs() < 1e-6);
        assert!((loudness_gain(Some(-24.0)) - db_to_gain(6.0)).abs() < 1e-5);
        assert_eq!(loudness_gain(Some(40.0)), 0.12);
        assert_eq!(loudness_gain(Some(-80.0)), 8.0);
    }

    #[test]
    fn output_stays_silent_until_opened() {
        let mut chain = RigChain::new(SR);
        let mut block = sine(220.0, 0.3, 2048);
        chain.process_block(&mut block);
        assert!(block.iter().all(|s| s.abs() < 1e-9));
    }

    #[test]
    fn nam_off_is_a_gentle_lowpass_through_the_limiter() {
        let mut chain = open_chain(RigParams {
            nam_enabled: false,
            ..RigParams::default()
        });
        let mut block = sine(220.0, 0.2, 48_000);
        chain.process_block(&mut block);
        let peak = block[24_000..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let expected = 0.2
            * 0.85
            * 0.9
            * crate::rig::compressor::Curve::new(&CompressorSettings::LIMITER).makeup_gain() as f32;
        assert!((peak - expected).abs() < 0.01, "peak {peak} vs {expected}");
    }

    #[test]
    fn loads_every_bundled_capture_and_produces_bounded_audio() {
        for name in ["5153", "ac10", "deluxe-a2", "dumble", "jc", "jcm"] {
            let model = LoadedModel::from_json(&bundled_model_json(name), 48_000.0).expect(name);
            assert!(!model.is_resampled());
            assert_eq!(model.expected_sample_rate(), 48_000.0, "{name}");
            let mut chain = open_chain(RigParams::default());
            assert!(chain.set_model(Some(Box::new(model))).is_none());
            let mut audio = sine(110.0, 0.25, 24_000);
            for block in audio.chunks_mut(64) {
                chain.process_block(block);
            }
            let tail = &audio[12_000..];
            let peak = tail.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(tail.iter().all(|s| s.is_finite()), "{name}");
            assert!(peak > 0.01, "{name} should make sound, peak {peak}");
            assert!(
                peak <= 1.0,
                "{name} must stay below full scale, peak {peak}"
            );
        }
    }

    /// At 44.1 kHz a 48 kHz capture is resampled, and should sound like the same amp: the output
    /// spectrum's strongest partial stays on the played note instead of shifting by 48/44.1.
    #[test]
    fn mismatched_rate_is_resampled_and_keeps_pitch() {
        let rate = 44_100.0f32;
        let model = LoadedModel::from_json(&bundled_model_json("jc"), f64::from(rate)).unwrap();
        assert!(model.is_resampled());
        let mut chain = RigChain::new(rate);
        chain.set_params(RigParams {
            cab_enabled: false,
            ..RigParams::default()
        });
        chain.set_output_open(true);
        chain.set_model(Some(Box::new(model)));
        let f0 = 196.0f32;
        let mut audio: Vec<f32> = (0..44_100)
            .map(|i| 0.2 * (2.0 * std::f32::consts::PI * f0 * i as f32 / rate).sin())
            .collect();
        for block in audio.chunks_mut(64) {
            chain.process_block(block);
        }
        // Goertzel power at f0 vs at the wrongly-scaled frequency.
        let power = |freq: f32| {
            let w = 2.0 * std::f32::consts::PI * freq / rate;
            let (mut s1, mut s2) = (0.0f32, 0.0f32);
            for &x in &audio[22_050..] {
                let s0 = x + 2.0 * w.cos() * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2
        };
        assert!(power(f0) > 50.0 * power(f0 * 48_000.0 / 44_100.0));
    }

    #[expect(
        clippy::unnecessary_box_returns,
        reason = "Test helper passes boxed PedalChain directly into RigChain::set_pedals"
    )]
    fn board(kinds: &[(&str, &str)]) -> Box<PedalChain> {
        let specs: Vec<_> = kinds
            .iter()
            .map(|(k, pos)| crate::rig::pedals::PedalSpec {
                kind: (*k).into(),
                position: (*pos).into(),
                params: std::collections::HashMap::default(),
                voicing: RigVoicing::Guitar,
            })
            .collect();
        Box::new(PedalChain::build(&specs, f64::from(SR)))
    }

    #[test]
    fn bass_voicing_retunes_cab_hpf_live_to_preserve_low_b0() {
        let mut chain = open_chain(RigParams {
            nam_enabled: true,
            cab_enabled: true,
            voicing: RigVoicing::Guitar,
            ..RigParams::default()
        });
        let mut guitar_hp = chain.cab.hp;
        chain.set_params(RigParams {
            nam_enabled: true,
            cab_enabled: true,
            voicing: RigVoicing::Bass,
            ..RigParams::default()
        });
        let mut bass_hp = chain.cab.hp;

        let mut g_sq = 0.0_f64;
        let mut b_sq = 0.0_f64;
        for i in 0..4800 {
            let x = (2.0 * std::f32::consts::PI * 30.87 * i as f32 / SR).sin();
            let g = guitar_hp.process(x);
            let b = bass_hp.process(x);
            if i >= 1600 {
                g_sq += f64::from(g) * f64::from(g);
                b_sq += f64::from(b) * f64::from(b);
            }
        }
        assert!(
            b_sq > g_sq * 5.0,
            "Bass cab HPF (25 Hz) should pass B0 (30.87 Hz) much stronger than Guitar HPF (82 Hz): bass={b_sq:.2}, guitar={g_sq:.2}"
        );
    }

    #[test]
    fn legacy_rig_params_json_without_voicing_defaults_to_guitar() {
        let raw = r#"{
            "trimDb": 0.0,
            "namEnabled": true,
            "inputDb": 0.0,
            "outputDb": 0.0,
            "normalize": true,
            "gateThresholdDb": -80.0,
            "eqEnabled": false,
            "bass": 50.0,
            "mid": 50.0,
            "treble": 50.0,
            "cabEnabled": true,
            "volume": 0.85
        }"#;
        let parsed: RigParams = serde_json::from_str(raw).expect("legacy RigParams JSON");
        assert_eq!(parsed.voicing, RigVoicing::Guitar);
    }

    #[test]
    fn pedal_swap_dips_then_recovers_and_hands_back_the_old_chain() {
        let mut chain = open_chain(RigParams {
            nam_enabled: false,
            ..RigParams::default()
        });
        let mut warm = sine(220.0, 0.2, 4800);
        chain.process_block(&mut warm);
        assert!(chain.set_pedals(board(&[("ts808", "pre")])).is_none());
        let mut audio = sine(220.0, 0.2, 4800);
        chain.process_block(&mut audio);
        let dip = audio[..400]
            .iter()
            .fold(f32::MAX, |m, s| m.min(s.abs().max(1e-9)));
        assert!(dip < 1e-3, "output should dip to silence for the swap");
        let tail_peak = audio[2400..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(tail_peak > 0.05, "and come back, peak {tail_peak}");
        assert!(
            chain.take_retired_pedals().is_some(),
            "the empty chain comes back to be dropped"
        );
    }

    #[test]
    fn post_reverb_makes_the_output_stereo() {
        let mut chain = open_chain(RigParams {
            nam_enabled: false,
            ..RigParams::default()
        });
        chain.set_pedals(board(&[("reverb", "post")]));
        let mut left = sine(330.0, 0.2, MAX_BLOCK);
        let mut right = vec![0.0; MAX_BLOCK];
        for _ in 0..6 {
            chain.process_stereo(&mut left, &mut right);
            left = sine(330.0, 0.2, MAX_BLOCK);
        }
        chain.process_stereo(&mut left, &mut right);
        assert!(left.iter().zip(&right).any(|(l, r)| (l - r).abs() > 1e-4));
    }

    #[test]
    fn rejects_garbage_model_json() {
        assert!(LoadedModel::from_json("{\"nope\":1}", 48_000.0).is_err());
        assert!(LoadedModel::from_json("not json", 48_000.0).is_err());
    }

    #[test]
    fn input_gate_silences_hum_before_pre_amp_pedals() {
        let measure_tail_ac = |input_gate_db: f32| {
            let mut chain = open_chain(RigParams {
                nam_enabled: false,
                input_gate_db,
                ..RigParams::default()
            });
            chain.set_pedals(board(&[("metal-dist", "pre")]));
            let mut hum = sine(60.0, db_to_gain(-64.0), 48_000);
            chain.process_block(&mut hum);
            let tail = &hum[36_000..];
            let (min, max) = tail
                .iter()
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &s| {
                    (lo.min(s), hi.max(s))
                });
            ((max - min) * 0.5, chain.is_input_gate_clamping())
        };

        let (ungated_ac, ungated_clamping) = measure_tail_ac(INPUT_GATE_MIN_DB);
        let (gated_ac, gated_clamping) = measure_tail_ac(-50.0);
        assert!(!ungated_clamping);
        assert!(gated_clamping);
        assert!(
            ungated_ac > 0.01,
            "expected pre-amp distortion to amplify ungated hum, got {ungated_ac}"
        );
        assert!(
            gated_ac < 1e-4,
            "expected input gate to silence hum before pre-amp distortion, got {gated_ac}"
        );
    }

    #[test]
    fn cab_ir_changes_the_signal_and_replaced_parts_come_back() {
        let mut chain = open_chain(RigParams {
            nam_enabled: true,
            cab_enabled: true,
            ..RigParams::default()
        });
        let ir: Vec<f32> = (0..512)
            .map(|i| (-(i as f32) / 60.0).exp() * if i % 2 == 0 { 1.0 } else { -0.6 })
            .collect();
        assert!(
            chain
                .set_ir(Some(Box::new(Convolver::new(&ir, f64::from(SR)).unwrap())))
                .is_none()
        );
        let replaced = chain.set_ir(Some(Box::new(Convolver::new(&ir, f64::from(SR)).unwrap())));
        assert!(replaced.is_some());
        let mut block = sine(440.0, 0.2, 4800);
        chain.process_block(&mut block);
        assert!(block.iter().all(|s| s.is_finite()));
    }

    /// Run with `cargo test --release -- --ignored rig_realtime_budget --nocapture`.
    #[test]
    #[ignore = "Manual real-time performance benchmark; run with --ignored"]
    fn rig_realtime_budget() {
        let rate: f64 = std::env::var("RIG_RATE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(48_000.0);
        let model = LoadedModel::from_json(&bundled_model_json("5153"), rate).unwrap();
        println!("device rate {rate}, resampled: {}", model.is_resampled());
        let mut chain = RigChain::new(rate as f32);
        chain.set_params(RigParams::default());
        chain.set_output_open(true);
        chain.set_model(Some(Box::new(model)));
        let ir: Vec<f32> = (0..24_000)
            .map(|i| (-(i as f32) / 2000.0).exp() * ((i * 7) % 5) as f32 / 5.0)
            .collect();
        chain.set_ir(Some(Box::new(Convolver::new(&ir, f64::from(SR)).unwrap())));
        // A busy board: two drives and a comp before the amp, mod + delay + 3 s reverb after.
        chain.set_pedals(board(&[
            ("comp", "pre"),
            ("ts808", "pre"),
            ("fuzz", "pre"),
            ("phaser", "post"),
            ("chorus", "post"),
            ("delay", "post"),
            ("reverb", "post"),
        ]));
        let mut audio = sine(110.0, 0.25, SR as usize * 10);
        let start = std::time::Instant::now();
        for block in audio.chunks_mut(64) {
            chain.process_block(block);
        }
        let secs = start.elapsed().as_secs_f64();
        println!(
            "10 s of audio in {:.3} s ({:.1}% of one core)",
            secs,
            secs / 10.0 * 100.0
        );
        assert!(secs < 5.0);
    }

    /// Whole-rig check against the browser's `PedalboardAudioChain` on the same DI.
    /// `CHAIN_REF_DIR` holds, per rig name: `meta.json` (`buildRigParams` / `buildPedalSpecs`
    /// output, model id, pickup), `ir_<rig>.f32` (cab IR decoded at 48 kHz), and
    /// `web_<rig>_<level>.f32` renders of `input_<level>.f32` (little-endian f32, 48 kHz).
    /// The browser chain voices a simulated pickup first; that's reproduced here for the comparison
    /// only (the live rig skips it for a real guitar).
    /// `CHAIN_REF_DIR=… cargo test --release -- --ignored rig_parity --nocapture`
    #[test]
    #[ignore = "Requires CHAIN_REF_DIR browser reference captures; run with --ignored"]
    fn rig_parity_with_web_audio() {
        use crate::rig::pedals::PedalSpec;
        let dir = std::env::var("CHAIN_REF_DIR").expect("CHAIN_REF_DIR");
        let read = |name: &str| -> Vec<f32> {
            std::fs::read(format!("{dir}/{name}.f32"))
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()
        };
        let meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(format!("{dir}/meta.json")).unwrap())
                .unwrap();
        let sr = 48_000.0f64;
        let energy = |x: &[f32]| x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>();
        let rms_db = |x: &[f32]| 10.0 * (energy(x) / x.len() as f64).log10();
        let peak_db =
            |x: &[f32]| 20.0 * f64::from(x.iter().fold(0.0f32, |m, v| m.max(v.abs()))).log10();
        for (rig, m) in meta.as_object().unwrap() {
            let params: RigParams = serde_json::from_value(m["params"].clone()).unwrap();
            let pedals: Vec<PedalSpec> = serde_json::from_value(m["pedals"].clone()).unwrap();
            let model_file = match m["model"].as_str().unwrap() {
                "nam-deluxe" => "deluxe-a2",
                "nam-jc120" => "jc",
                other => panic!("map model {other}"),
            };
            let pickup = m["pickup"].as_str().unwrap().to_string();
            for level in ["m12", "m2"] {
                let input = read(&format!("input_{level}"));
                let web = read(&format!("web_{rig}_{level}"));
                let mut chain = RigChain::new(sr as f32);
                chain.set_params(params);
                chain.set_model(Some(Box::new(
                    LoadedModel::from_json(&bundled_model_json(model_file), sr).unwrap(),
                )));
                chain.set_ir(Some(Box::new(
                    Convolver::new(&read(&format!("ir_{rig}")), sr).unwrap(),
                )));
                chain.set_pedals(Box::new(PedalChain::build(&pedals, sr)));
                chain.set_output_open(true);
                // pickupVoicing from pedalboardGraph.ts, for the comparison only.
                let mut voiced: Vec<f32> = match pickup.as_str() {
                    "single-coil" => {
                        let mut f = Biquad::new(BiquadKind::Peaking, sr, 4100.0, 1.1, 1.6);
                        input.iter().map(|&x| f.process(x)).collect()
                    }
                    "humbucker-neck" => {
                        let mut a = Biquad::new(BiquadKind::Peaking, sr, 310.0, 0.85, 2.4);
                        let mut b = Biquad::new(BiquadKind::Lowpass, sr, 2250.0, 1.15, 0.0);
                        input
                            .iter()
                            .map(|&x| b.process(a.process(x)) * 1.24)
                            .collect()
                    }
                    other => panic!("voicing for {other}"),
                };
                for block in voiced.chunks_mut(64) {
                    chain.process_block(block);
                }
                let native = voiced;
                let w = 9_600..native.len() - 1_600;
                let (mut best_lag, mut best_esr) = (0i64, f64::MAX);
                for lag in -800i64..=800 {
                    let err: f64 = w
                        .clone()
                        .map(|i| {
                            let j = i.saturating_add_signed(lag as isize);
                            (f64::from(native[j]) - f64::from(web[i])).powi(2)
                        })
                        .sum();
                    let esr = err / energy(&web[w.clone()]);
                    if esr < best_esr {
                        best_esr = esr;
                        best_lag = lag;
                    }
                }
                println!(
                    "{rig:17} in {level:3}: web rms {:6.1} dB peak {:5.1} | native rms {:6.1} dB peak {:5.1} | ESR {:.2e} @ {:+} smp",
                    rms_db(&web[w.clone()]),
                    peak_db(&web[w.clone()]),
                    rms_db(&native[w.clone()]),
                    peak_db(&native[w]),
                    best_esr,
                    best_lag
                );
            }
        }
    }
}
