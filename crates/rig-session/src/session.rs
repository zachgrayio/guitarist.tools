//! Shared headless view-model (`RigSession`) driving both `egui` and `ratatui` frontends.
//!
//! When both UIs run in the same process (`rig --both`), they share an `Arc<Mutex<RigSession>>`
//! backed by a single `LiveRigEngine` (one exclusive ASIO/WASAPI handle). Every mutation bumps
//! `revision` so sibling UIs reflect edits immediately on the next frame.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rig_core::devices::list_audio_devices;
use rig_core::metronome::{MAX_BPM, MIN_BPM, MetronomeConfig, NoteDuration};
use rig_core::pitch::{NativePitchEvent, midi_note_name, pitch_relative_to_a4};
use rig_core::rig::chain::RigParams;
use rig_core::rig::engine::{
    LiveRigDriverOption, LiveRigStartConfig, LiveRigStatus, list_live_rig_drivers,
};
use rig_core::rig::gate::{INPUT_GATE_MIN_DB, INPUT_GATE_OFF_DB};
use rig_core::rig::plugin_host::ExternalPluginDescriptor;

use crate::cache::{
    RigSettingsCache, SavedUserPreset, delete_user_preset_in, list_user_presets,
    normalize_asset_key, overwrite_user_preset_in, save_new_user_preset_in, unix_epoch_secs,
    user_presets_dir,
};
use crate::catalog::{
    DiscoveredAsset, PedalPosition, PedalSlot, PluginSlot, RigPresetFile, Tone3000AssetRef,
    discover_bundled_assets, find_asset_by_stem, pedal_sync_meta,
};
use crate::worker::{RigController, WorkerEvent};

pub const BUFFER_SIZES: &[u32] = &[8, 16, 32, 64, 128, 256];
pub const GATE_NODE_ID: u64 = 1;
pub const AMP_NODE_ID: u64 = 2;
pub const CAB_NODE_ID: u64 = 3;
pub const FIRST_PEDAL_ID: u64 = 10;

#[derive(Debug, Clone)]
pub enum ChainBlock {
    Gate,
    NamAmp,
    CabIr,
    Pedal(PedalSlot),
    Plugin(PluginSlot),
}

impl ChainBlock {
    pub const fn id(&self) -> u64 {
        match self {
            Self::Gate => GATE_NODE_ID,
            Self::NamAmp => AMP_NODE_ID,
            Self::CabIr => CAB_NODE_ID,
            Self::Pedal(p) => p.id,
            Self::Plugin(p) => p.id,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TunerReadout {
    pub note_name: &'static str,
    pub frequency: f64,
    pub target_hz: f64,
    pub smoothed_cents: f32,
    pub in_tune: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Headless session tracks independent audio busy, dirty-sync, and tuner flags"
)]
pub struct RigSession {
    pub controller: RigController,
    pub params: RigParams,
    pub chain: Vec<ChainBlock>,
    pub next_pedal_id: u64,
    pub selected_id: u64,
    pub preset_name: String,
    /// When `Some`, points to a user-owned preset inside [`user_presets_dir`] that may be
    /// overwritten. `None` indicates a read-only factory rig or an external/unsaved state.
    pub active_user_preset_path: Option<PathBuf>,
    pub user_presets: Vec<SavedUserPreset>,
    /// Local path -> TONE3000 provenance metadata so saved presets embed tone/model IDs.
    pub tone3000_assets: HashMap<String, Tone3000AssetRef>,
    pub revision: u64,

    // Audio routing
    pub drivers: Vec<LiveRigDriverOption>,
    pub selected_driver: String,
    pub input_devices: Vec<String>,
    pub output_devices: Vec<String>,
    pub selected_input_device: Option<String>,
    pub selected_output_device: Option<String>,
    pub buffer_frames: u32,
    pub input_channel: u32,
    pub output_pair: u32,

    // Bundled & active NAM/IR assets
    pub bundled_models: Vec<DiscoveredAsset>,
    pub bundled_irs: Vec<DiscoveredAsset>,
    pub active_model_path: Option<PathBuf>,
    pub active_ir_path: Option<PathBuf>,

    // Live telemetry & status
    pub status: LiveRigStatus,
    pub peak_smoothed: f32,
    pub cpu_smoothed: f32,
    pub cpu_peak_hold: f32,
    pub last_error: Option<String>,
    pub toast: Option<(String, Instant)>,
    pub busy_audio: bool,
    pub params_dirty: bool,
    pub pedals_dirty: bool,

    // Master metronome & tempo sync
    pub metronome: MetronomeConfig,
    pub metronome_dirty: bool,
    pub tap_times: Vec<Instant>,

    // Native chromatic tuner
    pub live_tuner_enabled: bool,
    pub tuner_modal_open: bool,
    pub tuner_mode_hz: bool,
    pub tuner_a4_hz: f64,
    pub tuner_mute: bool,
    pub tuner_pre_mute_output_open: bool,
    pub tuner_smoothed_cents: f32,
    pub tuner_held_pitch: Option<(NativePitchEvent, Instant)>,

    // External VST3 / AU plugin browser
    pub installed_plugins: Vec<ExternalPluginDescriptor>,
    pub scanning_plugins: bool,
    pub plugins_scanned_once: bool,
    pub plugins_cached_epoch_secs: Option<u64>,
}

impl Default for RigSession {
    fn default() -> Self {
        Self::new()
    }
}

impl RigSession {
    pub fn new() -> Self {
        let controller = RigController::new();
        let drivers = list_live_rig_drivers();
        let (input_devices, output_devices) = list_audio_devices();
        let (bundled_models, bundled_irs) = discover_bundled_assets();

        let default_model = find_asset_by_stem(&bundled_models, "5153")
            .or_else(|| bundled_models.first().map(|a| a.path.clone()));
        let default_ir = find_asset_by_stem(&bundled_irs, "mesa")
            .or_else(|| bundled_irs.first().map(|a| a.path.clone()));

        let chain = vec![
            ChainBlock::Gate,
            ChainBlock::Pedal(PedalSlot::new(
                FIRST_PEDAL_ID,
                "ts808",
                Some(PedalPosition::Pre),
            )),
            ChainBlock::NamAmp,
            ChainBlock::CabIr,
            ChainBlock::Pedal(PedalSlot::new(
                FIRST_PEDAL_ID + 1,
                "delay",
                Some(PedalPosition::Post),
            )),
            ChainBlock::Pedal(PedalSlot::new(
                FIRST_PEDAL_ID + 2,
                "reverb",
                Some(PedalPosition::Post),
            )),
        ];

        if let Some(ref m) = default_model {
            controller.load_model(Some(m.clone()));
        }
        if let Some(ref ir) = default_ir {
            controller.load_ir(Some(ir.clone()));
        }

        let params = RigParams::default();
        controller.set_params(params);
        let metronome = MetronomeConfig::default();
        controller.set_metronome(metronome);
        controller.set_tuner_active(true);

        let cache = RigSettingsCache::load_default();
        let has_cached_plugins =
            !cache.installed_plugins.is_empty() || cache.plugins_scanned_epoch_secs.is_some();
        let selected_driver = cache
            .selected_driver
            .filter(|d| d == "auto" || drivers.iter().any(|opt| &opt.id == d))
            .unwrap_or_else(|| "auto".to_string());
        let selected_input_device = cache
            .selected_input_device
            .filter(|d| input_devices.contains(d));
        let selected_output_device = cache
            .selected_output_device
            .filter(|d| output_devices.contains(d));
        let buffer_frames = cache
            .buffer_frames
            .filter(|b| BUFFER_SIZES.contains(b))
            .unwrap_or(64);

        let mut session = Self {
            controller,
            params,
            chain,
            next_pedal_id: FIRST_PEDAL_ID + 3,
            selected_id: AMP_NODE_ID,
            preset_name: "5153 Modern High-Gain".to_string(),
            active_user_preset_path: None,
            user_presets: list_user_presets(),
            tone3000_assets: cache.tone3000_assets,
            revision: 1,
            drivers,
            selected_driver,
            input_devices,
            output_devices,
            selected_input_device,
            selected_output_device,
            buffer_frames,
            input_channel: cache.input_channel.unwrap_or(0),
            output_pair: cache.output_pair.unwrap_or(0),
            bundled_models,
            bundled_irs,
            active_model_path: default_model,
            active_ir_path: default_ir,
            status: LiveRigStatus::default(),
            peak_smoothed: 0.0,
            cpu_smoothed: 0.0,
            cpu_peak_hold: 0.0,
            last_error: None,
            toast: None,
            busy_audio: false,
            params_dirty: false,
            pedals_dirty: false,
            metronome,
            metronome_dirty: false,
            tap_times: Vec::new(),
            live_tuner_enabled: true,
            tuner_modal_open: false,
            tuner_mode_hz: false,
            tuner_a4_hz: 440.0,
            tuner_mute: false,
            tuner_pre_mute_output_open: false,
            tuner_smoothed_cents: 0.0,
            tuner_held_pitch: None,
            installed_plugins: cache.installed_plugins,
            scanning_plugins: false,
            plugins_scanned_once: has_cached_plugins,
            plugins_cached_epoch_secs: cache.plugins_scanned_epoch_secs,
        };
        session.sync_pedals_to_engine();
        session.pedals_dirty = false;
        session
    }

    pub const fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    pub fn refresh_devices(&mut self) {
        self.drivers = list_live_rig_drivers();
        let (ins, outs) = list_audio_devices();
        self.input_devices = ins;
        self.output_devices = outs;
    }

    pub fn active_model_label(&self) -> String {
        self.active_model_path
            .as_ref()
            .and_then(|p| {
                self.bundled_models
                    .iter()
                    .find(|a| &a.path == p)
                    .map(|a| a.label.clone())
                    .or_else(|| p.file_stem().and_then(|s| s.to_str()).map(String::from))
            })
            .unwrap_or_else(|| "Direct (No Amp)".to_string())
    }

    pub fn active_ir_label(&self) -> String {
        self.active_ir_path
            .as_ref()
            .and_then(|p| {
                self.bundled_irs
                    .iter()
                    .find(|a| &a.path == p)
                    .map(|a| a.label.clone())
                    .or_else(|| p.file_stem().and_then(|s| s.to_str()).map(String::from))
            })
            .unwrap_or_else(|| "Safety LP".to_string())
    }

    /// Recomputes each pedal/plugin's Pre/Post position relative to `NamAmp`, then syncs.
    pub fn sync_pedals_to_engine(&mut self) {
        let amp_idx = self
            .chain
            .iter()
            .position(|b| matches!(b, ChainBlock::NamAmp))
            .unwrap_or(self.chain.len());

        let mut specs = Vec::new();
        for (idx, block) in self.chain.iter_mut().enumerate() {
            let pos = if idx < amp_idx {
                PedalPosition::Pre
            } else {
                PedalPosition::Post
            };
            match block {
                ChainBlock::Pedal(slot) => {
                    slot.position = pos;
                    if slot.enabled {
                        specs.push(slot.to_engine_spec());
                    }
                }
                ChainBlock::Plugin(slot) => {
                    slot.position = pos;
                    if slot.enabled {
                        specs.push(slot.to_engine_spec());
                    }
                }
                ChainBlock::Gate | ChainBlock::NamAmp | ChainBlock::CabIr => {}
            }
        }
        self.controller.set_pedals(specs);
    }

    pub fn save_settings_cache(&self) {
        let cache = RigSettingsCache {
            version: 1,
            plugins_scanned_epoch_secs: self.plugins_cached_epoch_secs,
            installed_plugins: self.installed_plugins.clone(),
            tone3000_assets: self.tone3000_assets.clone(),
            selected_driver: Some(self.selected_driver.clone()),
            selected_input_device: self.selected_input_device.clone(),
            selected_output_device: self.selected_output_device.clone(),
            buffer_frames: Some(self.buffer_frames),
            input_channel: Some(self.input_channel),
            output_pair: Some(self.output_pair),
        };
        let _ = cache.save_default();
    }

    pub fn register_tone3000_asset(&mut self, path: &Path, info: Tone3000AssetRef) {
        let key = normalize_asset_key(path);
        self.tone3000_assets.insert(key, info);
        self.save_settings_cache();
        self.bump_revision();
    }

    #[must_use]
    pub fn lookup_tone3000_asset(&self, path: Option<&Path>) -> Option<Tone3000AssetRef> {
        let path = path?;
        self.tone3000_assets
            .get(&normalize_asset_key(path))
            .cloned()
    }

    pub fn start_audio(&mut self) {
        self.save_settings_cache();
        self.busy_audio = true;
        self.last_error = None;
        let driver = if self.selected_driver == "auto" {
            None
        } else {
            Some(self.selected_driver.clone())
        };
        self.controller.start(LiveRigStartConfig {
            input_device: self.selected_input_device.clone(),
            output_device: self.selected_output_device.clone(),
            buffer_frames: self.buffer_frames,
            input_channel: self.input_channel,
            output_pair: self.output_pair,
            driver,
        });
    }

    pub fn stop_audio(&mut self) {
        self.busy_audio = true;
        self.controller.stop();
    }

    fn handle_worker_event(&mut self, ev: WorkerEvent) {
        match ev {
            WorkerEvent::Started(Ok(st)) => {
                self.busy_audio = false;
                if !st.driver_id.is_empty() {
                    self.selected_driver.clone_from(&st.driver_id);
                }
                self.status = *st;
                self.last_error = None;
                self.set_toast("Live rig audio started");
            }
            WorkerEvent::Started(Err(err)) => {
                self.busy_audio = false;
                self.last_error = Some(err);
            }
            WorkerEvent::Stopped => {
                self.busy_audio = false;
                self.status = LiveRigStatus::default();
                self.set_toast("Live rig stopped");
            }
            WorkerEvent::ModelLoaded { path, result } => match result {
                Ok(()) => {
                    self.active_model_path = path;
                    self.last_error = None;
                    self.bump_revision();
                }
                Err(err) => self.last_error = Some(err),
            },
            WorkerEvent::IrLoaded { path, result } => match result {
                Ok(()) => {
                    self.active_ir_path = path;
                    self.last_error = None;
                    self.bump_revision();
                }
                Err(err) => self.last_error = Some(err),
            },
            WorkerEvent::PedalsUpdated(Err(err)) => self.last_error = Some(err),
            WorkerEvent::PedalsUpdated(Ok(())) => {}
            WorkerEvent::PluginsScanned(res) => {
                self.scanning_plugins = false;
                self.plugins_scanned_once = true;
                match res {
                    Ok(list) => {
                        let count = list.len();
                        self.installed_plugins = list;
                        self.plugins_cached_epoch_secs = Some(unix_epoch_secs());
                        self.save_settings_cache();
                        self.set_toast(format!("Cached {count} installed plugins"));
                    }
                    Err(err) => {
                        self.last_error = Some(err);
                    }
                }
                self.bump_revision();
            }
            WorkerEvent::PluginLoaded { slot_id, result } => {
                match result {
                    Ok(meta) => {
                        if let Some(ChainBlock::Plugin(slot)) =
                            self.chain.iter_mut().find(|b| b.id() == slot_id)
                        {
                            slot.loading = false;
                            slot.load_error = None;
                            slot.input_channels = meta.input_channels;
                            slot.output_channels = meta.output_channels;
                            slot.params = meta.params;
                            slot.presets = meta.presets;
                            let label = slot.name.clone();
                            let pcount = slot.params.len();
                            self.set_toast(format!("Loaded {label} ({pcount} params)"));
                        }
                        self.pedals_dirty = true;
                    }
                    Err(err) => {
                        if let Some(ChainBlock::Plugin(slot)) =
                            self.chain.iter_mut().find(|b| b.id() == slot_id)
                        {
                            slot.loading = false;
                            slot.load_error = Some(err.clone());
                        }
                        self.last_error = Some(err);
                    }
                }
                self.bump_revision();
            }
        }
    }

    pub fn poll(&mut self) {
        for ev in self.controller.drain_events() {
            self.handle_worker_event(ev);
        }

        // Sync edits performed inside native VST3 editor windows back into the shared session
        // so egui/TUI sliders move in real time and saved_params stay accurate.
        let mut plugin_params_changed = false;
        for (slot_id, updates) in self.controller.drain_plugin_param_updates() {
            if let Some(ChainBlock::Plugin(slot)) =
                self.chain.iter_mut().find(|b| b.id() == slot_id)
            {
                for (param_index, raw_value) in updates {
                    let clamped = raw_value.clamp(0.0, 1.0);
                    if let Some(p) = slot.params.iter_mut().find(|p| p.index == param_index)
                        && (p.value - clamped).abs() > 1e-6
                    {
                        p.value = clamped;
                        plugin_params_changed = true;
                    }
                    if let Some(saved) = slot
                        .saved_params
                        .iter_mut()
                        .find(|(idx, _)| *idx == param_index)
                    {
                        if (saved.1 - clamped).abs() > 1e-6 {
                            saved.1 = clamped;
                            plugin_params_changed = true;
                        }
                    } else {
                        slot.saved_params.push((param_index, clamped));
                        plugin_params_changed = true;
                    }
                }
            }
        }
        if plugin_params_changed {
            self.bump_revision();
        }

        let was_running = self.status.running;
        self.status = self.controller.status();
        if was_running
            && !self.status.running
            && let Some(err) = self.status.stream_error.clone()
        {
            self.last_error = Some(err);
        }
        let peak = self.status.input_peak;
        if peak >= self.peak_smoothed {
            self.peak_smoothed = peak;
        } else {
            self.peak_smoothed = (self.peak_smoothed * 0.88).max(peak);
        }

        let cpu = self.status.dsp_cpu_percent;
        self.cpu_smoothed = self.cpu_smoothed * 0.80 + cpu * 0.20;
        let cpu_peak = self.status.dsp_cpu_peak_percent;
        if cpu_peak >= self.cpu_peak_hold {
            self.cpu_peak_hold = cpu_peak;
        } else {
            self.cpu_peak_hold = (self.cpu_peak_hold * 0.96).max(cpu_peak);
        }

        if self.params_dirty {
            self.controller.set_params(self.params);
            self.params_dirty = false;
        }
        if self.pedals_dirty {
            self.sync_pedals_to_engine();
            self.pedals_dirty = false;
        }
        if self.metronome_dirty {
            self.controller.set_metronome(self.metronome);
            self.metronome_dirty = false;
        }

        let now = Instant::now();
        if let Some(p) = self.status.pitch {
            self.tuner_held_pitch = Some((p, now));
            let (_, cents, _) = pitch_relative_to_a4(p.frequency, self.tuner_a4_hz);
            self.tuner_smoothed_cents =
                self.tuner_smoothed_cents * 0.72 + (cents as f32).clamp(-50.0, 50.0) * 0.28;
        } else if let Some((_, held_at)) = self.tuner_held_pitch
            && now.duration_since(held_at) > Duration::from_millis(900)
        {
            self.tuner_held_pitch = None;
            self.tuner_smoothed_cents *= 0.85;
        }
    }

    pub fn toggle_bypass(&mut self, id: u64) {
        match id {
            GATE_NODE_ID => {
                let off = self.params.input_gate_db <= INPUT_GATE_OFF_DB;
                self.params.input_gate_db = if off { -56.0 } else { INPUT_GATE_MIN_DB };
                self.params_dirty = true;
            }
            AMP_NODE_ID => {
                self.params.nam_enabled = !self.params.nam_enabled;
                self.params_dirty = true;
            }
            CAB_NODE_ID => {
                self.params.cab_enabled = !self.params.cab_enabled;
                self.params_dirty = true;
            }
            slot_id => match self.chain.iter_mut().find(|b| b.id() == slot_id) {
                Some(ChainBlock::Pedal(p)) => {
                    p.enabled = !p.enabled;
                    self.pedals_dirty = true;
                }
                Some(ChainBlock::Plugin(p)) => {
                    p.enabled = !p.enabled;
                    self.pedals_dirty = true;
                }
                _ => {}
            },
        }
        self.bump_revision();
    }

    pub fn move_relative(&mut self, dragged_id: u64, target_id: u64, after: bool) {
        if dragged_id == target_id || dragged_id == GATE_NODE_ID {
            return;
        }
        let Some(from) = self.chain.iter().position(|b| b.id() == dragged_id) else {
            return;
        };
        let block = self.chain.remove(from);
        let Some(target_pos) = self.chain.iter().position(|b| b.id() == target_id) else {
            self.chain.insert(from.min(self.chain.len()), block);
            return;
        };
        let mut insert_at = if after { target_pos + 1 } else { target_pos };
        if insert_at == 0 {
            insert_at = 1;
        }
        self.chain.insert(insert_at.min(self.chain.len()), block);
        self.pedals_dirty = true;
        self.bump_revision();
    }

    pub fn step_order(&mut self, id: u64, delta: isize) {
        if id == GATE_NODE_ID {
            return;
        }
        let Some(idx) = self.chain.iter().position(|b| b.id() == id) else {
            return;
        };
        let target = idx.saturating_add_signed(delta);
        if target >= 1 && target < self.chain.len() && target != idx {
            self.chain.swap(idx, target);
            self.pedals_dirty = true;
            self.bump_revision();
        }
    }

    pub fn add_pedal_at(&mut self, kind: &str, insert_index: usize) -> u64 {
        let id = self.next_pedal_id;
        self.next_pedal_id += 1;
        let idx = insert_index.clamp(1, self.chain.len());
        let amp_idx = self
            .chain
            .iter()
            .position(|b| matches!(b, ChainBlock::NamAmp))
            .unwrap_or(self.chain.len());
        let pos = if idx <= amp_idx {
            PedalPosition::Pre
        } else {
            PedalPosition::Post
        };
        self.chain
            .insert(idx, ChainBlock::Pedal(PedalSlot::new(id, kind, Some(pos))));
        self.selected_id = id;
        self.pedals_dirty = true;
        self.bump_revision();
        id
    }

    pub fn scan_installed_plugins(&mut self) {
        if self.scanning_plugins {
            return;
        }
        self.scanning_plugins = true;
        self.controller.scan_plugins();
        self.bump_revision();
    }

    pub fn add_plugin_at(&mut self, desc: &ExternalPluginDescriptor, insert_index: usize) -> u64 {
        let id = self.next_pedal_id;
        self.next_pedal_id += 1;
        let idx = insert_index.clamp(1, self.chain.len());
        let amp_idx = self
            .chain
            .iter()
            .position(|b| matches!(b, ChainBlock::NamAmp))
            .unwrap_or(self.chain.len());
        let pos = if idx <= amp_idx {
            PedalPosition::Pre
        } else {
            PedalPosition::Post
        };
        let slot = PluginSlot::from_descriptor(id, desc, pos);
        let spec = slot.to_external_spec();
        self.chain.insert(idx, ChainBlock::Plugin(slot));
        self.selected_id = id;
        self.controller.load_plugin(spec);
        self.pedals_dirty = true;
        self.set_toast(format!("Loading {}...", desc.name));
        self.bump_revision();
        id
    }

    pub fn set_plugin_param(&mut self, slot_id: u64, param_index: usize, value: f32) {
        let clamped = value.clamp(0.0, 1.0);
        if let Some(ChainBlock::Plugin(slot)) = self.chain.iter_mut().find(|b| b.id() == slot_id) {
            if let Some(p) = slot.params.iter_mut().find(|p| p.index == param_index) {
                p.value = clamped;
            }
            if let Some(saved) = slot
                .saved_params
                .iter_mut()
                .find(|(idx, _)| *idx == param_index)
            {
                saved.1 = clamped;
            } else {
                slot.saved_params.push((param_index, clamped));
            }
            self.controller
                .set_plugin_param(slot_id, param_index, clamped);
            self.bump_revision();
        }
    }

    pub fn load_plugin_preset(&mut self, slot_id: u64, preset_number: i32) {
        if let Some(ChainBlock::Plugin(slot)) = self.chain.iter_mut().find(|b| b.id() == slot_id) {
            slot.preset_number = Some(preset_number);
            slot.saved_params.clear();
            let preset_name = slot
                .presets
                .iter()
                .find(|p| p.preset_number == preset_number)
                .map(|p| p.name.clone());
            self.controller.load_plugin_preset(slot_id, preset_number);
            if let Some(name) = preset_name {
                self.set_toast(format!("Loaded preset: {name}"));
            }
            self.bump_revision();
        }
    }

    pub fn open_plugin_ui(&mut self, slot_id: u64) {
        match self.controller.open_plugin_ui(slot_id) {
            Ok(()) => {
                self.last_error = None;
            }
            Err(err) => {
                self.last_error = Some(err);
            }
        }
        self.bump_revision();
    }

    pub fn close_plugin_ui(&mut self, slot_id: u64) {
        self.controller.close_plugin_ui(slot_id);
        self.bump_revision();
    }

    #[must_use]
    pub fn is_plugin_ui_open(&self, slot_id: u64) -> bool {
        self.controller.is_plugin_ui_open(slot_id)
    }

    pub fn remove_pedal(&mut self, id: u64) {
        if let Some(pos) = self.chain.iter().position(|b| {
            matches!(b, ChainBlock::Pedal(p) if p.id == id)
                || matches!(b, ChainBlock::Plugin(p) if p.id == id)
        }) {
            let removed = self.chain.remove(pos);
            if let ChainBlock::Plugin(p) = removed {
                self.controller.remove_plugin(p.id);
            }
            if self.selected_id == id {
                self.selected_id = AMP_NODE_ID;
            }
            self.pedals_dirty = true;
            self.bump_revision();
        }
    }

    pub fn toggle_pedal_sync(&mut self, id: u64) {
        if let Some(ChainBlock::Pedal(slot)) = self.chain.iter_mut().find(|b| b.id() == id)
            && let Some((_, default_dur)) = pedal_sync_meta(&slot.kind)
        {
            let synced = slot.params.get("sync").copied().unwrap_or(0.0) >= 0.5;
            slot.params
                .insert("sync".to_string(), if synced { 0.0 } else { 1.0 });
            slot.params
                .entry("syncDiv".to_string())
                .or_insert_with(|| default_dur.as_index() as f64);
            self.pedals_dirty = true;
            self.bump_revision();
        }
    }

    pub fn step_pedal_sync_duration(&mut self, id: u64, delta: isize) {
        if let Some(ChainBlock::Pedal(slot)) = self.chain.iter_mut().find(|b| b.id() == id)
            && let Some((_, default_dur)) = pedal_sync_meta(&slot.kind)
        {
            let idx = slot
                .params
                .get("syncDiv")
                .copied()
                .map_or_else(|| default_dur.as_index(), |v| v.round() as usize);
            let cur = NoteDuration::from_index(idx);
            let all = NoteDuration::ALL;
            let pos = all.iter().position(|&d| d == cur).unwrap_or(0);
            let next_idx = pos
                .cast_signed()
                .saturating_add(delta)
                .rem_euclid(all.len().cast_signed()) as usize;
            slot.params
                .insert("syncDiv".to_string(), all[next_idx].as_index() as f64);
            self.pedals_dirty = true;
            self.bump_revision();
        }
    }

    pub fn load_starter_rig(
        &mut self,
        name: &str,
        model_stem: &str,
        ir_stem: &str,
        pre: &[&str],
        post: &[&str],
    ) {
        self.preset_name = name.to_string();
        self.active_user_preset_path = None;
        if let Some(m) = find_asset_by_stem(&self.bundled_models, model_stem) {
            self.controller.load_model(Some(m));
        }
        if let Some(ir) = find_asset_by_stem(&self.bundled_irs, ir_stem) {
            self.controller.load_ir(Some(ir));
        }
        for b in &self.chain {
            if let ChainBlock::Plugin(p) = b {
                self.controller.remove_plugin(p.id);
            }
        }
        self.chain.clear();
        self.chain.push(ChainBlock::Gate);
        for &k in pre {
            let id = self.next_pedal_id;
            self.next_pedal_id += 1;
            self.chain.push(ChainBlock::Pedal(PedalSlot::new(
                id,
                k,
                Some(PedalPosition::Pre),
            )));
        }
        self.chain.push(ChainBlock::NamAmp);
        self.chain.push(ChainBlock::CabIr);
        for &k in post {
            let id = self.next_pedal_id;
            self.next_pedal_id += 1;
            self.chain.push(ChainBlock::Pedal(PedalSlot::new(
                id,
                k,
                Some(PedalPosition::Post),
            )));
        }
        self.selected_id = AMP_NODE_ID;
        self.pedals_dirty = true;
        self.bump_revision();
    }

    pub fn build_preset(&self, name: String) -> RigPresetFile {
        let pedals: Vec<PedalSlot> = self
            .chain
            .iter()
            .filter_map(|b| match b {
                ChainBlock::Pedal(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        let plugins: Vec<PluginSlot> = self
            .chain
            .iter()
            .filter_map(|b| match b {
                ChainBlock::Plugin(p) => {
                    let mut slot = p.clone();
                    if let Some(bytes) = self.controller.snapshot_plugin_state(p.id)
                        && !bytes.is_empty()
                    {
                        slot.state_b64 = Some(PluginSlot::encode_state_bytes(&bytes));
                    }
                    Some(slot)
                }
                _ => None,
            })
            .collect();
        RigPresetFile {
            name,
            params: self.params,
            pedals,
            plugins,
            model_path: self.active_model_path.clone(),
            model_id: None,
            ir_path: self.active_ir_path.clone(),
            ir_id: None,
            model_tone3000: self.lookup_tone3000_asset(self.active_model_path.as_deref()),
            ir_tone3000: self.lookup_tone3000_asset(self.active_ir_path.as_deref()),
            pickup: None,
            double_track: None,
            metronome: MetronomeConfig {
                playing: false,
                ..self.metronome
            },
        }
    }

    pub fn apply_preset(&mut self, preset: RigPresetFile) {
        self.preset_name.clone_from(&preset.name);
        self.active_user_preset_path = None;
        let mut cache_updated = false;
        for (path, info) in [
            (preset.model_path.as_deref(), preset.model_tone3000.as_ref()),
            (preset.ir_path.as_deref(), preset.ir_tone3000.as_ref()),
        ] {
            if let (Some(path), Some(info)) = (path, info) {
                self.tone3000_assets
                    .insert(normalize_asset_key(path), info.clone());
                cache_updated = true;
            }
        }
        if cache_updated {
            self.save_settings_cache();
        }
        self.params = preset.params;
        for b in &self.chain {
            if let ChainBlock::Plugin(p) = b {
                self.controller.remove_plugin(p.id);
            }
        }
        self.chain.clear();
        self.chain.push(ChainBlock::Gate);
        for p in preset
            .pedals
            .iter()
            .filter(|p| p.position == PedalPosition::Pre)
        {
            self.chain.push(ChainBlock::Pedal(p.clone()));
        }
        for p in preset
            .plugins
            .iter()
            .filter(|p| p.position == PedalPosition::Pre)
        {
            let mut slot = p.clone();
            slot.loading = true;
            self.controller.load_plugin(slot.to_external_spec());
            self.chain.push(ChainBlock::Plugin(slot));
        }
        self.chain.push(ChainBlock::NamAmp);
        self.chain.push(ChainBlock::CabIr);
        for p in preset
            .pedals
            .iter()
            .filter(|p| p.position == PedalPosition::Post)
        {
            self.chain.push(ChainBlock::Pedal(p.clone()));
        }
        for p in preset
            .plugins
            .iter()
            .filter(|p| p.position == PedalPosition::Post)
        {
            let mut slot = p.clone();
            slot.loading = true;
            self.controller.load_plugin(slot.to_external_spec());
            self.chain.push(ChainBlock::Plugin(slot));
        }
        self.next_pedal_id = self
            .chain
            .iter()
            .map(ChainBlock::id)
            .max()
            .unwrap_or(FIRST_PEDAL_ID)
            .saturating_add(1);
        self.selected_id = AMP_NODE_ID;
        self.metronome = MetronomeConfig {
            playing: false,
            ..preset.metronome.sanitized()
        };
        self.params_dirty = true;
        self.pedals_dirty = true;
        self.metronome_dirty = true;
        self.controller.load_model(preset.model_path);
        self.controller.load_ir(preset.ir_path);
        self.set_toast(format!("Loaded preset '{}'", preset.name));
        self.bump_revision();
    }

    pub fn refresh_user_presets(&mut self) {
        self.user_presets = list_user_presets();
    }

    /// Saves the current rig as a brand-new JSON file in the user presets directory.
    /// Never overwrites checked-in or factory presets.
    ///
    /// # Errors
    /// Returns an error string if serialization or filesystem I/O fails.
    pub fn save_as_new_user_preset(&mut self, name: String) -> Result<PathBuf, String> {
        let trimmed = name.trim();
        let final_name = if trimmed.is_empty() {
            "Custom Rig".to_string()
        } else {
            trimmed.to_string()
        };
        let preset = self.build_preset(final_name.clone());
        let path = save_new_user_preset_in(&user_presets_dir(), &preset)?;
        self.preset_name = final_name;
        self.active_user_preset_path = Some(path.clone());
        self.refresh_user_presets();
        self.set_toast(format!("Saved new preset '{}'", self.preset_name));
        self.bump_revision();
        Ok(path)
    }

    /// Overwrites the currently active user preset in-place.
    /// Refuses if the active rig is a read-only factory preset or an external file.
    ///
    /// # Errors
    /// Returns an error string if no user preset is active or the write fails.
    pub fn overwrite_active_user_preset(&mut self) -> Result<(), String> {
        let Some(path) = self.active_user_preset_path.clone() else {
            return Err("Factory presets are read-only — use Save As New Preset".to_string());
        };
        let preset = self.build_preset(self.preset_name.clone());
        overwrite_user_preset_in(&user_presets_dir(), &path, &preset)?;
        self.refresh_user_presets();
        self.set_toast(format!("Saved changes to '{}'", self.preset_name));
        self.bump_revision();
        Ok(())
    }

    /// Loads a saved user preset from disk and marks it as the active user preset so
    /// subsequent saves can overwrite it.
    ///
    /// # Errors
    /// Returns an error string if reading or parsing the preset JSON fails.
    pub fn load_user_preset(&mut self, path: &Path) -> Result<(), String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed to read preset {}: {e}", path.display()))?;
        let preset: RigPresetFile = serde_json::from_str(&raw)
            .map_err(|e| format!("Invalid preset JSON {}: {e}", path.display()))?;
        self.apply_preset(preset);
        self.active_user_preset_path = Some(path.to_path_buf());
        self.bump_revision();
        Ok(())
    }

    /// Deletes a user preset inside the user presets directory.
    ///
    /// # Errors
    /// Returns an error string if the path is outside the user presets directory or deletion fails.
    pub fn delete_user_preset(&mut self, path: &Path) -> Result<(), String> {
        delete_user_preset_in(&user_presets_dir(), path)?;
        if self.active_user_preset_path.as_deref() == Some(path) {
            self.active_user_preset_path = None;
        }
        self.refresh_user_presets();
        self.set_toast("Deleted user preset");
        self.bump_revision();
        Ok(())
    }

    pub fn handle_tap_tempo(&mut self) {
        let now = Instant::now();
        if let Some(&last) = self.tap_times.last()
            && now.duration_since(last).as_secs_f64() > 2.0
        {
            self.tap_times.clear();
        }
        self.tap_times.push(now);
        if self.tap_times.len() > 6 {
            self.tap_times.remove(0);
        }
        if self.tap_times.len() >= 2 {
            let intervals: Vec<f64> = self
                .tap_times
                .windows(2)
                .map(|w| w[1].duration_since(w[0]).as_secs_f64())
                .filter(|&d| d > 0.15 && d < 2.2)
                .collect();
            if !intervals.is_empty() {
                let avg = intervals.iter().sum::<f64>() / intervals.len() as f64;
                let bpm = (60.0 / avg).clamp(MIN_BPM, MAX_BPM).round();
                if (bpm - self.metronome.bpm).abs() >= 0.5 {
                    self.metronome.bpm = bpm;
                    self.metronome_dirty = true;
                    self.bump_revision();
                }
            }
        }
    }

    pub fn count_synced_pedals(&self) -> usize {
        self.chain
            .iter()
            .filter(|b| match b {
                ChainBlock::Pedal(slot) => {
                    slot.enabled
                        && pedal_sync_meta(&slot.kind).is_some()
                        && slot.params.get("sync").copied().unwrap_or(0.0) >= 0.5
                }
                _ => false,
            })
            .count()
    }

    pub fn sync_tuner_active(&self) {
        self.controller
            .set_tuner_active(self.live_tuner_enabled || self.tuner_modal_open);
    }

    pub fn set_tuner_mute(&mut self, mute: bool) {
        if mute == self.tuner_mute {
            return;
        }
        self.tuner_mute = mute;
        if mute {
            self.tuner_pre_mute_output_open = self.status.output_open;
            if self.status.running {
                self.controller.set_output_open(false);
            }
        } else if self.status.running && self.tuner_pre_mute_output_open {
            self.controller.set_output_open(true);
        }
    }

    pub fn active_tuner_readout(&self) -> Option<TunerReadout> {
        let (ev, _) = self.tuner_held_pitch?;
        let (midi, cents, target_hz) = pitch_relative_to_a4(ev.frequency, self.tuner_a4_hz);
        let smooth = self.tuner_smoothed_cents.clamp(-50.0, 50.0);
        let in_tune = cents.abs() <= 2.0 && smooth.abs() <= 2.0;
        Some(TunerReadout {
            note_name: midi_note_name(midi),
            frequency: ev.frequency,
            target_hz,
            smoothed_cents: smooth,
            in_tune,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_chain_has_expected_order_and_reorders_cleanly() {
        let mut s = RigSession::new();
        assert_eq!(s.chain.len(), 6);
        assert!(matches!(s.chain[0], ChainBlock::Gate));
        assert!(matches!(s.chain[2], ChainBlock::NamAmp));

        let ts_id = s.chain[1].id();
        s.move_relative(ts_id, CAB_NODE_ID, true);
        let new_idx = s.chain.iter().position(|b| b.id() == ts_id);
        assert!(new_idx.is_some_and(|i| i > 2));
        s.sync_pedals_to_engine();
        if let Some(ChainBlock::Pedal(p)) = s.chain.iter().find(|b| b.id() == ts_id) {
            assert_eq!(p.position, PedalPosition::Post);
        }
    }

    #[test]
    fn pedal_sync_toggle_and_count() {
        let mut s = RigSession::new();
        assert_eq!(s.count_synced_pedals(), 0);
        let delay_id = s
            .chain
            .iter()
            .find_map(|b| match b {
                ChainBlock::Pedal(p) if p.kind == "delay" => Some(p.id),
                _ => None,
            })
            .unwrap_or(0);
        assert_ne!(delay_id, 0);
        s.toggle_pedal_sync(delay_id);
        assert_eq!(s.count_synced_pedals(), 1);
        s.step_pedal_sync_duration(delay_id, 1);
        s.toggle_pedal_sync(delay_id);
        assert_eq!(s.count_synced_pedals(), 0);
    }

    #[test]
    fn preset_round_trip_preserves_chain_and_metronome() {
        let mut s = RigSession::new();
        s.metronome.bpm = 138.0;
        s.metronome.playing = true;
        let preset = s.build_preset("Test Rig".to_string());
        assert!(!preset.metronome.playing);
        assert!((preset.metronome.bpm - 138.0).abs() < 1e-6);

        s.metronome.bpm = 90.0;
        s.apply_preset(preset);
        assert_eq!(s.preset_name, "Test Rig");
        assert!((s.metronome.bpm - 138.0).abs() < 1e-6);
    }

    #[test]
    fn preset_embeds_tone3000_ids_and_protects_factory_presets() {
        let mut s = RigSession::new();
        assert!(s.active_user_preset_path.is_none());
        assert!(s.overwrite_active_user_preset().is_err());

        let fake_nam = PathBuf::from("C:/audio/custom-5153.nam");
        let fake_ir = PathBuf::from("C:/audio/mesa-v30.wav");
        s.active_model_path = Some(fake_nam.clone());
        s.active_ir_path = Some(fake_ir.clone());
        s.tone3000_assets.insert(
            normalize_asset_key(&fake_nam),
            Tone3000AssetRef {
                tone_id: 4201,
                model_id: 9912,
                tone_title: "EVH 5150 III".to_string(),
                model_name: "Red Channel".to_string(),
                creator: "toneguy".to_string(),
                format: "nam".to_string(),
                download_url: Some("https://tone3000.example/9912.nam".to_string()),
            },
        );
        s.tone3000_assets.insert(
            normalize_asset_key(&fake_ir),
            Tone3000AssetRef {
                tone_id: 5100,
                model_id: 7777,
                tone_title: "Mesa 4x12".to_string(),
                model_name: "SM57 Cap Edge".to_string(),
                creator: "cabguy".to_string(),
                format: "ir".to_string(),
                download_url: None,
            },
        );

        let preset = s.build_preset("My T3K Rig".to_string());
        assert_eq!(
            preset.model_tone3000.as_ref().map(|r| r.tone_id),
            Some(4201)
        );
        assert_eq!(
            preset.model_tone3000.as_ref().map(|r| r.model_id),
            Some(9912)
        );
        assert_eq!(preset.ir_tone3000.as_ref().map(|r| r.tone_id), Some(5100));
        assert_eq!(preset.ir_tone3000.as_ref().map(|r| r.model_id), Some(7777));
    }
}
