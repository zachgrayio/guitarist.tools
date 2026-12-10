//! TUI view-state and input handling backed by the shared headless `RigSession`.
//!
//! Owns only TUI-local presentation state (32-slot grid projection, zoom, scrollview,
//! drag state, modal cursors, and hit-test rects). All rig, pedal, metronome, tuner,
//! and audio routing state lives in `RigSession` so `egui` and `ratatui` stay 100% in sync.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use rig_core::metronome::{ClickSound, MAX_BPM, MIN_BPM, TimeSignature};
use rig_core::rig::gate::{INPUT_GATE_MAX_DB, INPUT_GATE_MIN_DB};
use rig_core::rig::plugin_host::{ExternalPluginDescriptor, plugins_supported};
use rig_session::{
    AMP_NODE_ID, BUFFER_SIZES, CAB_NODE_ID, ChainBlock, GATE_NODE_ID, PEDAL_CATALOG, PedalCategory,
    PedalDef, PedalPosition, RigPresetFile, RigSession, find_pedal_def, pedal_sync_meta,
};
use tui_scrollview::ScrollViewState;

use crate::tone3000::T3kFormatFilter;
use crate::tone3000_vm::Tone3000State;

use super::tone3000_tui::T3kTuiState;

pub const GRID_SLOTS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomLevel {
    Auto,
    Mini,
    Compact,
    Normal,
    Large,
    ExtraLarge,
}

impl ZoomLevel {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Mini => "-1x",
            Self::Compact => "1x",
            Self::Normal => "2x",
            Self::Large => "3x",
            Self::ExtraLarge => "4x",
        }
    }

    pub const fn zoom_in(self) -> Self {
        match self {
            Self::Mini => Self::Compact,
            Self::Compact => Self::Normal,
            Self::Auto | Self::Normal => Self::Large,
            Self::Large | Self::ExtraLarge => Self::ExtraLarge,
        }
    }

    pub const fn zoom_out(self) -> Self {
        match self {
            Self::ExtraLarge => Self::Large,
            Self::Large => Self::Normal,
            Self::Auto | Self::Normal => Self::Compact,
            Self::Compact | Self::Mini => Self::Mini,
        }
    }

    /// Returns `(tile_width, tile_height)` in terminal cells.
    pub const fn cell_size(self, viewport: Rect) -> (u16, u16) {
        match self {
            Self::Auto => {
                let w = if viewport.width >= 155 {
                    28
                } else if viewport.width >= 115 {
                    24
                } else {
                    21
                };
                let h = if viewport.height >= 26 { 7 } else { 6 };
                (w, h)
            }
            Self::Mini => (17, 5),
            Self::Compact => (21, 6),
            Self::Normal => (25, 7),
            Self::Large => (29, 8),
            Self::ExtraLarge => (34, 9),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Grid,
    Inspector,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalOverlay {
    None,
    AddPedal,
    AddPlugin,
    AudioSettings,
    Tuner,
    Presets,
    Help,
    Tone3000,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PedalCategoryFilter {
    All,
    Dynamics,
    Drive,
    Modulation,
}

impl PedalCategoryFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Dynamics, Self::Drive, Self::Modulation];

    pub const fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Dynamics => 1,
            Self::Drive => 2,
            Self::Modulation => 3,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Dynamics => "Dynamics & EQ",
            Self::Drive => "Drive & Fuzz",
            Self::Modulation => "Mod & Time",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::Dynamics,
            Self::Dynamics => Self::Drive,
            Self::Drive => Self::Modulation,
            Self::Modulation => Self::All,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::All => Self::Modulation,
            Self::Dynamics => Self::All,
            Self::Drive => Self::Dynamics,
            Self::Modulation => Self::Drive,
        }
    }

    pub const fn matches(self, cat: PedalCategory) -> bool {
        match self {
            Self::All => true,
            Self::Dynamics => matches!(cat, PedalCategory::Dynamics),
            Self::Drive => matches!(cat, PedalCategory::Drive),
            Self::Modulation => matches!(cat, PedalCategory::Modulation),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PedalSortMode {
    Category,
    Name,
    Brand,
}

impl PedalSortMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Category => "Category",
            Self::Name => "Name",
            Self::Brand => "Brand",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Category => Self::Name,
            Self::Name => Self::Brand,
            Self::Brand => Self::Category,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HitRegions {
    pub grid_area: Rect,
    pub btn_power: Rect,
    pub btn_mute: Rect,
    pub btn_preset: Rect,
    pub btn_t3k: Rect,
    pub btn_master_vol: Rect,
    pub btn_audio: Rect,
    pub btn_zoom_out: Rect,
    pub btn_zoom_in: Rect,
    pub btn_add: Rect,
    pub btn_help: Rect,
    pub btn_grid_in: Rect,
    pub btn_grid_out: Rect,
    pub inspector_area: Rect,
    // Metronome & Live Tuner transport bar
    pub btn_metro_play: Rect,
    pub btn_metro_bpm_dec: Rect,
    pub btn_metro_bpm_val: Rect,
    pub btn_metro_bpm_inc: Rect,
    pub btn_metro_tap: Rect,
    pub btn_metro_sig: Rect,
    pub btn_metro_sound: Rect,
    pub btn_metro_vol: Rect,
    pub btn_tuner_strip: Rect,
}

#[derive(Debug, Clone, Copy)]
pub struct CellHit {
    pub slot_idx: usize,
    pub rect: Rect,
}

#[derive(Debug, Clone, Copy)]
pub struct GridKnobHit {
    pub slot_idx: usize,
    pub param_idx: usize,
    pub rect: Rect,
}

#[derive(Debug, Clone, Copy)]
pub struct ParamHit {
    pub index: usize,
    pub bar_rect: Rect,
}

#[derive(Debug, Clone)]
pub enum PresetRowKind {
    OverwriteActive,
    SaveAsNew,
    UserPreset(std::path::PathBuf),
    Starter(usize),
    ImportJson,
    ExportJson,
    BrowseNam,
    BrowseIr,
    OpenTone3000,
}

pub struct TuiApp {
    /// 32-slot grid projection holding `ChainBlock::id()`s from `RigSession::chain`.
    pub slots: [Option<u64>; GRID_SLOTS],
    last_synced_revision: u64,

    // Grid navigation, zoom, scrollview, drag-and-drop, and direct faceplate fader drag
    pub cursor: usize,
    pub grid_cols: usize,
    pub focus: FocusPane,
    pub inspector_idx: usize,
    pub zoom: ZoomLevel,
    pub scroll_state: ScrollViewState,
    pub dragging_from: Option<usize>,
    pub drag_hover: Option<usize>,
    pub dragging_knob: Option<(usize, usize, u16)>,
    pub dragging_param: Option<usize>,
    pub dragging_master_vol: bool,
    pub last_click: Option<(usize, Instant)>,

    // Hitboxes populated each render pass
    pub hits: HitRegions,
    pub cell_hits: Vec<CellHit>,
    pub knob_hits: Vec<GridKnobHit>,
    pub param_hits: Vec<ParamHit>,
    pub modal_area: Rect,
    pub modal_row_hits: Vec<(usize, Rect)>,
    pub modal_tab_hits: Vec<(PedalCategoryFilter, Rect)>,
    pub modal_sort_hit: Rect,

    // Modals (Add Pedal, Audio Settings, Chromatic Tuner, Presets, Help)
    pub modal: ModalOverlay,
    pub add_pedal_cursor: usize,
    pub add_pedal_filter: String,
    pub add_pedal_category: PedalCategoryFilter,
    pub add_pedal_sort: PedalSortMode,
    pub add_plugin_cursor: usize,
    pub add_plugin_filter: String,
    pub audio_cursor: usize,
    pub tuner_cursor: usize,
    pub preset_cursor: usize,
    pub preset_naming: bool,
    pub preset_name_input: String,
    pub t3k_ui: T3kTuiState,

    pub should_quit: bool,
}

impl TuiApp {
    pub fn new(session: &RigSession) -> Self {
        let mut app = Self {
            slots: [None; GRID_SLOTS],
            last_synced_revision: 0,
            cursor: 0,
            grid_cols: 8,
            focus: FocusPane::Grid,
            inspector_idx: 0,
            zoom: ZoomLevel::Auto,
            scroll_state: ScrollViewState::default(),
            dragging_from: None,
            drag_hover: None,
            dragging_knob: None,
            dragging_param: None,
            dragging_master_vol: false,
            last_click: None,
            hits: HitRegions::default(),
            cell_hits: Vec::new(),
            knob_hits: Vec::new(),
            param_hits: Vec::new(),
            modal_area: Rect::default(),
            modal_row_hits: Vec::new(),
            modal_tab_hits: Vec::new(),
            modal_sort_hit: Rect::default(),
            modal: ModalOverlay::None,
            add_pedal_cursor: 0,
            add_pedal_filter: String::new(),
            add_pedal_category: PedalCategoryFilter::All,
            add_pedal_sort: PedalSortMode::Category,
            add_plugin_cursor: 0,
            add_plugin_filter: String::new(),
            audio_cursor: 0,
            tuner_cursor: 0,
            preset_cursor: 0,
            preset_naming: false,
            preset_name_input: String::new(),
            t3k_ui: T3kTuiState::default(),
            should_quit: false,
        };
        app.sync_slots_from_session(session);
        // Select the AMP tile by default if present
        if let Some(idx) = app.slots.iter().position(|&id| id == Some(AMP_NODE_ID)) {
            app.cursor = idx;
        }
        app
    }

    pub fn tick(&mut self, session: &mut RigSession, t3k: &mut Tone3000State) {
        session.poll();
        t3k.poll_and_apply(session);
        if session.revision != self.last_synced_revision {
            self.sync_slots_from_session(session);
        }

        // Sync TUI tuner modal open flag if toggled from egui
        if self.modal == ModalOverlay::Tuner && !session.tuner_modal_open {
            self.modal = ModalOverlay::None;
        }
    }

    pub fn open_tone3000(&mut self, t3k: &mut Tone3000State, format: T3kFormatFilter) {
        self.modal = ModalOverlay::Tone3000;
        self.t3k_ui.typing_search = false;
        self.t3k_ui.tone_cursor = 0;
        self.t3k_ui.model_cursor = 0;
        t3k.prepare_for_format(format);
    }

    /// Reconciles the 32-slot grid projection with `session.chain` whenever `session.revision`
    /// changes (e.g. edits made in `egui` or preset loads).
    pub fn sync_slots_from_session(&mut self, session: &RigSession) {
        let chain_ids: Vec<u64> = session.chain.iter().map(ChainBlock::id).collect();
        let current_ordered: Vec<u64> = self.slots.iter().flatten().copied().collect();

        if current_ordered != chain_ids {
            // Preserve existing slot indices if the exact set of IDs matches and order matches;
            // otherwise project cleanly onto the grid preserving gaps where possible.
            for slot in &mut self.slots {
                if let Some(id) = *slot
                    && !chain_ids.contains(&id)
                {
                    *slot = None;
                }
            }
            let remaining: Vec<u64> = self.slots.iter().flatten().copied().collect();
            if remaining != chain_ids {
                // Re-project cleanly in chain order starting at slot 0
                self.slots = [None; GRID_SLOTS];
                for (i, &id) in chain_ids.iter().take(GRID_SLOTS).enumerate() {
                    self.slots[i] = Some(id);
                }
            }
        }
        self.last_synced_revision = session.revision;
    }

    /// Writes the current left-to-right non-empty slot order back into `session.chain`.
    fn commit_slot_order_to_session(&mut self, session: &mut RigSession) {
        let mut new_chain = Vec::with_capacity(session.chain.len());
        for id in self.slots.iter().flatten().copied() {
            if let Some(block) = session.chain.iter().find(|b| b.id() == id).cloned() {
                new_chain.push(block);
            }
        }
        if !new_chain.is_empty() {
            session.chain = new_chain;
            session.pedals_dirty = true;
            session.bump_revision();
            self.last_synced_revision = session.revision;
        }
    }

    pub fn block_at<'a>(&self, session: &'a RigSession, slot_idx: usize) -> Option<&'a ChainBlock> {
        let id = (*self.slots.get(slot_idx)?)?;
        session.chain.iter().find(|b| b.id() == id)
    }

    pub fn block_at_mut<'a>(
        &self,
        session: &'a mut RigSession,
        slot_idx: usize,
    ) -> Option<&'a mut ChainBlock> {
        let id = (*self.slots.get(slot_idx)?)?;
        session.chain.iter_mut().find(|b| b.id() == id)
    }

    /// Number of pedalboard slots currently visible between `IN` and `OUT`.
    /// Defaults to 2 full rows; once filled, expands by 1 cell at a time so there is
    /// always at least one `+` slot before `OUT` (up to `GRID_SLOTS`).
    pub fn visible_slots(&self) -> usize {
        let cols = self.grid_cols.max(1);
        let highest_occ = self
            .slots
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |i| i + 1);
        let min_cells = cols * 2;
        let needed_cells = 1 + highest_occ + 1 + 1; // IN + active + at least one '+' + OUT
        min_cells
            .max(needed_cells)
            .min(GRID_SLOTS + 2)
            .saturating_sub(2)
    }

    pub fn is_slot_pre_amp(&self, slot_idx: usize) -> bool {
        let amp_slot = self
            .slots
            .iter()
            .position(|&id| id == Some(AMP_NODE_ID))
            .unwrap_or(GRID_SLOTS);
        slot_idx < amp_slot
    }

    pub fn filtered_pedals(&self) -> Vec<&'static PedalDef> {
        let needle = self.add_pedal_filter.trim().to_ascii_lowercase();
        let mut out: Vec<&'static PedalDef> = PEDAL_CATALOG
            .iter()
            .filter(|def| self.add_pedal_category.matches(def.category))
            .filter(|def| {
                needle.is_empty()
                    || def.name.to_ascii_lowercase().contains(&needle)
                    || def.brand.to_ascii_lowercase().contains(&needle)
                    || def.model_code.to_ascii_lowercase().contains(&needle)
                    || def.category.label().to_ascii_lowercase().contains(&needle)
            })
            .collect();

        match self.add_pedal_sort {
            PedalSortMode::Category => {}
            PedalSortMode::Name => out.sort_by_key(|d| d.name),
            PedalSortMode::Brand => out.sort_by_key(|d| (d.brand, d.name)),
        }
        out
    }

    pub fn selected_param_count(&self, session: &RigSession) -> usize {
        self.param_count_for_slot(session, self.cursor)
    }

    pub fn param_count_for_slot(&self, session: &RigSession, slot_idx: usize) -> usize {
        match self.block_at(session, slot_idx) {
            Some(ChainBlock::Gate) => 1,
            Some(ChainBlock::NamAmp) => 8,
            Some(ChainBlock::CabIr) => 3,
            Some(ChainBlock::Pedal(p)) => {
                let base = find_pedal_def(&p.kind).knobs.len();
                if pedal_sync_meta(&p.kind).is_some() {
                    base + 2 // + Tempo Sync toggle + Note Division
                } else {
                    base
                }
            }
            Some(ChainBlock::Plugin(p)) => p.params.len().min(16),
            None => 0,
        }
    }

    pub fn toggle_selected_bypass(&mut self, session: &mut RigSession) {
        if let Some(id) = self.slots[self.cursor] {
            session.toggle_bypass(id);
            self.last_synced_revision = session.revision;
        }
    }

    pub fn move_slot(&mut self, session: &mut RigSession, from: usize, to: usize) {
        if from == to || from >= GRID_SLOTS || to >= GRID_SLOTS || self.slots[from].is_none() {
            return;
        }
        if self.slots[from] == Some(GATE_NODE_ID) {
            session.set_toast("Input Gate stays at the front of the chain");
            return;
        }
        if self.slots[to] == Some(GATE_NODE_ID) {
            session.set_toast("Cannot swap over Input Gate");
            return;
        }
        self.slots.swap(from, to);
        self.cursor = to;
        self.commit_slot_order_to_session(session);
        session.set_toast(format!("Moved block to slot {}", to + 1));
    }

    pub fn remove_selected_pedal(&mut self, session: &mut RigSession) {
        let Some(id) = self.slots[self.cursor] else {
            return;
        };
        if matches!(
            session.chain.iter().find(|b| b.id() == id),
            Some(ChainBlock::Pedal(_) | ChainBlock::Plugin(_))
        ) {
            let name = session
                .chain
                .iter()
                .find_map(|b| match b {
                    ChainBlock::Pedal(p) if p.id == id => {
                        Some(find_pedal_def(&p.kind).name.to_string())
                    }
                    ChainBlock::Plugin(p) if p.id == id => Some(p.name.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| "Block".to_string());
            self.slots[self.cursor] = None;
            session.remove_pedal(id);
            self.last_synced_revision = session.revision;
            self.inspector_idx = 0;
            session.set_toast(format!("Removed {name}"));
        } else {
            session.set_toast(
                "Core blocks (Gate, Amp, Cab) cannot be deleted — press Space to bypass",
            );
        }
    }

    pub fn insert_pedal_at_cursor(&mut self, session: &mut RigSession, kind: &str) {
        let target_slot = if self.slots[self.cursor].is_none() {
            Some(self.cursor)
        } else {
            (self.cursor + 1..GRID_SLOTS)
                .chain(0..self.cursor)
                .find(|&i| self.slots[i].is_none())
        };
        let Some(slot_idx) = target_slot else {
            session.set_toast("All 32 grid slots are full");
            return;
        };
        let pos = if self.is_slot_pre_amp(slot_idx) {
            PedalPosition::Pre
        } else {
            PedalPosition::Post
        };
        let id = session.add_pedal_at(kind, session.chain.len());
        self.slots[slot_idx] = Some(id);
        self.cursor = slot_idx;
        self.commit_slot_order_to_session(session);
        let name = find_pedal_def(kind).name;
        session.set_toast(format!("Added {name} ({})", pos.as_str()));
    }

    pub fn insert_plugin_at_cursor(
        &mut self,
        session: &mut RigSession,
        desc: &ExternalPluginDescriptor,
    ) {
        let target_slot = if self.slots[self.cursor].is_none() {
            Some(self.cursor)
        } else {
            (self.cursor + 1..GRID_SLOTS)
                .chain(0..self.cursor)
                .find(|&i| self.slots[i].is_none())
        };
        let Some(slot_idx) = target_slot else {
            session.set_toast("All 32 grid slots are full");
            return;
        };
        let id = session.add_plugin_at(desc, session.chain.len());
        self.slots[slot_idx] = Some(id);
        self.cursor = slot_idx;
        self.commit_slot_order_to_session(session);
    }

    pub fn filtered_plugins<'a>(
        &self,
        session: &'a RigSession,
    ) -> Vec<&'a ExternalPluginDescriptor> {
        let needle = self.add_plugin_filter.trim().to_lowercase();
        session
            .installed_plugins
            .iter()
            .filter(|d| {
                needle.is_empty()
                    || d.name.to_lowercase().contains(&needle)
                    || d.manufacturer.to_lowercase().contains(&needle)
                    || d.plugin_type.to_lowercase().contains(&needle)
            })
            .collect()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Dispatches parameter step adjustments across Gate, NAM Amp, Cab IR, and Pedal slots"
    )]
    pub fn adjust_slot_param(
        &self,
        session: &mut RigSession,
        slot_idx: usize,
        param_idx: usize,
        delta_steps: f64,
    ) {
        let Some(block_id) = self.slots.get(slot_idx).copied().flatten() else {
            return;
        };
        match block_id {
            GATE_NODE_ID => {
                if param_idx == 0 {
                    session.params.input_gate_db = (session.params.input_gate_db
                        + (delta_steps * 2.0) as f32)
                        .clamp(INPUT_GATE_MIN_DB, INPUT_GATE_MAX_DB);
                    session.params_dirty = true;
                }
            }
            AMP_NODE_ID => match param_idx {
                0 => {
                    let count = session.bundled_models.len() + 1;
                    let cur = session
                        .active_model_path
                        .as_ref()
                        .and_then(|p| session.bundled_models.iter().position(|a| &a.path == p))
                        .map_or(0, |i| i + 1);
                    let step = if delta_steps >= 0.0 { 1 } else { count - 1 };
                    let next = (cur + step) % count;
                    let path = if next == 0 {
                        None
                    } else {
                        session.bundled_models.get(next - 1).map(|a| a.path.clone())
                    };
                    session.controller.load_model(path);
                }
                1 => {
                    session.params.input_db =
                        (session.params.input_db + (delta_steps * 1.0) as f32).clamp(-20.0, 20.0);
                    session.params_dirty = true;
                }
                2 => {
                    session.params.output_db =
                        (session.params.output_db + (delta_steps * 1.0) as f32).clamp(-24.0, 12.0);
                    session.params_dirty = true;
                }
                3 => {
                    session.params.bass =
                        (session.params.bass + (delta_steps * 0.5) as f32).clamp(0.0, 10.0);
                    session.params_dirty = true;
                }
                4 => {
                    session.params.mid =
                        (session.params.mid + (delta_steps * 0.5) as f32).clamp(0.0, 10.0);
                    session.params_dirty = true;
                }
                5 => {
                    session.params.treble =
                        (session.params.treble + (delta_steps * 0.5) as f32).clamp(0.0, 10.0);
                    session.params_dirty = true;
                }
                6 => {
                    session.params.eq_enabled = !session.params.eq_enabled;
                    session.params_dirty = true;
                }
                7 => {
                    browse_nam_model(session);
                }
                _ => {}
            },
            CAB_NODE_ID => match param_idx {
                0 => {
                    let count = session.bundled_irs.len() + 1;
                    let cur = session
                        .active_ir_path
                        .as_ref()
                        .and_then(|p| session.bundled_irs.iter().position(|a| &a.path == p))
                        .map_or(0, |i| i + 1);
                    let step = if delta_steps >= 0.0 { 1 } else { count - 1 };
                    let next = (cur + step) % count;
                    let path = if next == 0 {
                        None
                    } else {
                        session.bundled_irs.get(next - 1).map(|a| a.path.clone())
                    };
                    session.controller.load_ir(path);
                }
                1 => {
                    session.params.cab_enabled = !session.params.cab_enabled;
                    session.params_dirty = true;
                }
                2 => {
                    browse_cab_ir(session);
                }
                _ => {}
            },
            slot_id => {
                if let Some(cur_val) = session.chain.iter().find_map(|b| match b {
                    ChainBlock::Plugin(p) if p.id == slot_id => {
                        p.params.get(param_idx).map(|pr| (pr.index, pr.value))
                    }
                    _ => None,
                }) {
                    let next = (cur_val.1 + (delta_steps as f32) * 0.04).clamp(0.0, 1.0);
                    session.set_plugin_param(slot_id, cur_val.0, next);
                    return;
                }
                let kind = session.chain.iter().find_map(|b| match b {
                    ChainBlock::Pedal(p) if p.id == slot_id => Some(p.kind.clone()),
                    _ => None,
                });
                let Some(kind) = kind else { return };
                let def = find_pedal_def(&kind);
                let base_len = def.knobs.len();
                if param_idx < base_len {
                    if let Some(ChainBlock::Pedal(p)) =
                        session.chain.iter_mut().find(|b| b.id() == slot_id)
                        && let Some(knob) = def.knobs.get(param_idx)
                    {
                        let cur = p
                            .params
                            .get(knob.key)
                            .copied()
                            .unwrap_or(knob.default_value);
                        let step = (knob.max - knob.min) / 25.0;
                        let next = (cur + delta_steps * step).clamp(knob.min, knob.max);
                        p.params.insert(knob.key.to_string(), next);
                        session.pedals_dirty = true;
                    }
                } else if pedal_sync_meta(&kind).is_some() {
                    if param_idx == base_len {
                        session.toggle_pedal_sync(slot_id);
                    } else if param_idx == base_len + 1 {
                        let step = if delta_steps >= 0.0 { 1 } else { -1 };
                        session.step_pedal_sync_duration(slot_id, step);
                    }
                }
            }
        }
    }

    pub fn set_selected_param_norm(&self, session: &mut RigSession, param_idx: usize, norm: f64) {
        let t = norm.clamp(0.0, 1.0);
        let Some(block_id) = self.slots[self.cursor] else {
            return;
        };
        match block_id {
            GATE_NODE_ID => {
                if param_idx == 0 {
                    session.params.input_gate_db =
                        INPUT_GATE_MIN_DB + t as f32 * (INPUT_GATE_MAX_DB - INPUT_GATE_MIN_DB);
                    session.params_dirty = true;
                }
            }
            AMP_NODE_ID => match param_idx {
                1 => {
                    session.params.input_db = -20.0 + t as f32 * 40.0;
                    session.params_dirty = true;
                }
                2 => {
                    session.params.output_db = -24.0 + t as f32 * 36.0;
                    session.params_dirty = true;
                }
                3 => {
                    session.params.bass = t as f32 * 10.0;
                    session.params_dirty = true;
                }
                4 => {
                    session.params.mid = t as f32 * 10.0;
                    session.params_dirty = true;
                }
                5 => {
                    session.params.treble = t as f32 * 10.0;
                    session.params_dirty = true;
                }
                _ => {}
            },
            CAB_NODE_ID => {}
            slot_id => {
                if let Some(pidx) = session.chain.iter().find_map(|b| match b {
                    ChainBlock::Plugin(p) if p.id == slot_id => {
                        p.params.get(param_idx).map(|pr| pr.index)
                    }
                    _ => None,
                }) {
                    session.set_plugin_param(slot_id, pidx, t as f32);
                    return;
                }
                if let Some(ChainBlock::Pedal(p)) =
                    session.chain.iter_mut().find(|b| b.id() == slot_id)
                {
                    let def = find_pedal_def(&p.kind);
                    if let Some(knob) = def.knobs.get(param_idx) {
                        let val = knob.min + t * (knob.max - knob.min);
                        p.params.insert(knob.key.to_string(), val);
                        session.pedals_dirty = true;
                    }
                }
            }
        }
    }

    pub fn adjust_selected_param(&self, session: &mut RigSession, delta_steps: f64) {
        self.adjust_slot_param(session, self.cursor, self.inspector_idx, delta_steps);
    }

    pub fn set_slot_param_default(&self, session: &mut RigSession, slot_idx: usize) {
        if let Some(ChainBlock::Pedal(p)) = self.block_at_mut(session, slot_idx) {
            let def = find_pedal_def(&p.kind);
            for knob in def.knobs {
                p.params.insert(knob.key.to_string(), knob.default_value);
            }
            session.pedals_dirty = true;
            session.set_toast(format!("Reset {} knobs to defaults", def.name));
        }
    }

    pub fn open_tuner_modal(&mut self, session: &mut RigSession) {
        self.modal = ModalOverlay::Tuner;
        self.tuner_cursor = 0;
        session.tuner_modal_open = true;
        session.sync_tuner_active();
    }

    pub fn close_tuner_modal(&mut self, session: &mut RigSession) {
        self.modal = ModalOverlay::None;
        session.tuner_modal_open = false;
        session.set_tuner_mute(false);
        session.sync_tuner_active();
    }

    pub fn handle_key(&mut self, key: KeyEvent, session: &mut RigSession, t3k: &mut Tone3000State) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        match self.modal {
            ModalOverlay::AddPedal => {
                self.handle_add_pedal_key(key, session);
                return;
            }
            ModalOverlay::AddPlugin => {
                self.handle_add_plugin_key(key, session);
                return;
            }
            ModalOverlay::AudioSettings => {
                self.handle_audio_settings_key(key, session);
                return;
            }
            ModalOverlay::Tuner => {
                self.handle_tuner_key(key, session);
                return;
            }
            ModalOverlay::Presets => {
                self.handle_presets_key(key, session, t3k);
                return;
            }
            ModalOverlay::Tone3000 => {
                if self.t3k_ui.handle_key(key, t3k, session) {
                    self.modal = ModalOverlay::None;
                }
                return;
            }
            ModalOverlay::Help => {
                if matches!(
                    key.code,
                    KeyCode::Esc
                        | KeyCode::Char('h' | 'H' | '?' | 'q' | 'Q')
                        | KeyCode::F(1)
                        | KeyCode::Enter
                ) {
                    self.modal = ModalOverlay::None;
                }
                return;
            }
            ModalOverlay::None => {}
        }

        self.handle_main_key(key, session, t3k);
    }

    fn handle_add_pedal_key(&mut self, key: KeyEvent, session: &mut RigSession) {
        let list = self.filtered_pedals();
        let len = list.len();
        if len > 0 && self.add_pedal_cursor >= len {
            self.add_pedal_cursor = len - 1;
        }
        match key.code {
            KeyCode::Esc => {
                self.modal = ModalOverlay::None;
                self.add_pedal_filter.clear();
            }
            KeyCode::Up => {
                if len > 0 {
                    self.add_pedal_cursor = self.add_pedal_cursor.saturating_sub(1);
                }
            }
            KeyCode::Down => {
                if len > 0 {
                    self.add_pedal_cursor = (self.add_pedal_cursor + 1).min(len - 1);
                }
            }
            KeyCode::Left | KeyCode::BackTab => {
                self.add_pedal_category = self.add_pedal_category.prev();
                self.add_pedal_cursor = 0;
            }
            KeyCode::Right | KeyCode::Tab => {
                self.add_pedal_category = self.add_pedal_category.next();
                self.add_pedal_cursor = 0;
            }
            KeyCode::F(2) => {
                self.add_pedal_sort = self.add_pedal_sort.next();
                self.add_pedal_cursor = 0;
            }
            KeyCode::Backspace => {
                self.add_pedal_filter.pop();
                self.add_pedal_cursor = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.add_pedal_filter.push(c);
                self.add_pedal_cursor = 0;
            }
            KeyCode::Enter => {
                if let Some(def) = list.get(self.add_pedal_cursor) {
                    let kind = def.kind;
                    self.modal = ModalOverlay::None;
                    self.add_pedal_filter.clear();
                    self.insert_pedal_at_cursor(session, kind);
                }
            }
            _ => {}
        }
    }

    fn handle_add_plugin_key(&mut self, key: KeyEvent, session: &mut RigSession) {
        let len = self.filtered_plugins(session).len();
        if len > 0 && self.add_plugin_cursor >= len {
            self.add_plugin_cursor = len - 1;
        }
        match key.code {
            KeyCode::Esc => {
                self.modal = ModalOverlay::None;
                self.add_plugin_filter.clear();
            }
            KeyCode::Up => {
                if len > 0 {
                    self.add_plugin_cursor = self.add_plugin_cursor.saturating_sub(1);
                }
            }
            KeyCode::Down => {
                if len > 0 {
                    self.add_plugin_cursor = (self.add_plugin_cursor + 1).min(len - 1);
                }
            }
            KeyCode::F(5) => {
                if plugins_supported() {
                    session.scan_installed_plugins();
                }
            }
            KeyCode::Backspace => {
                self.add_plugin_filter.pop();
                self.add_plugin_cursor = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.add_plugin_filter.push(c);
                self.add_plugin_cursor = 0;
            }
            KeyCode::Enter => {
                let picked = self
                    .filtered_plugins(session)
                    .get(self.add_plugin_cursor)
                    .copied()
                    .cloned();
                if let Some(desc) = picked {
                    self.modal = ModalOverlay::None;
                    self.add_plugin_filter.clear();
                    self.insert_plugin_at_cursor(session, &desc);
                }
            }
            _ => {}
        }
    }

    fn handle_audio_settings_key(&mut self, key: KeyEvent, session: &mut RigSession) {
        const AUDIO_ROWS: usize = 6;
        match key.code {
            KeyCode::Esc | KeyCode::Char('s' | 'S') => self.modal = ModalOverlay::None,
            KeyCode::Up | KeyCode::Char('k' | 'K') => {
                self.audio_cursor = self.audio_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j' | 'J') => {
                self.audio_cursor = (self.audio_cursor + 1).min(AUDIO_ROWS - 1);
            }
            KeyCode::Left => self.adjust_audio_setting(session, false),
            KeyCode::Right | KeyCode::Char(' ') | KeyCode::Enter => {
                self.adjust_audio_setting(session, true);
            }
            KeyCode::Char('r' | 'R') => {
                session.refresh_devices();
                session.set_toast("Refreshed audio devices");
            }
            _ => {}
        }
    }

    pub fn preset_modal_rows(session: &RigSession) -> Vec<(String, String, PresetRowKind)> {
        let mut rows = Vec::new();
        let is_user = session.active_user_preset_path.is_some();
        rows.push((
            "Save".to_string(),
            if is_user {
                format!("Overwrite \"{}\"", session.preset_name)
            } else {
                "Save (Factory Read-Only — use Save As New)".to_string()
            },
            PresetRowKind::OverwriteActive,
        ));
        rows.push((
            "New Preset".to_string(),
            "Save As New User Preset...".to_string(),
            PresetRowKind::SaveAsNew,
        ));
        for up in &session.user_presets {
            let active = session.active_user_preset_path.as_ref() == Some(&up.path);
            let label = if active {
                format!("● {}  [d: del]", up.name)
            } else {
                format!("{}  [d: del]", up.name)
            };
            rows.push((
                "User Preset".to_string(),
                label,
                PresetRowKind::UserPreset(up.path.clone()),
            ));
        }
        rows.push((
            "Factory".to_string(),
            "5153 Modern High-Gain".to_string(),
            PresetRowKind::Starter(0),
        ));
        rows.push((
            "Factory".to_string(),
            "JCM800 Classic Crunch".to_string(),
            PresetRowKind::Starter(1),
        ));
        rows.push((
            "Factory".to_string(),
            "Deluxe Clean + Chorus".to_string(),
            PresetRowKind::Starter(2),
        ));
        rows.push((
            "Preset File".to_string(),
            "Import Preset JSON...".to_string(),
            PresetRowKind::ImportJson,
        ));
        rows.push((
            "Preset File".to_string(),
            "Export Preset JSON...".to_string(),
            PresetRowKind::ExportJson,
        ));
        rows.push((
            "Amp Model".to_string(),
            "Browse .nam Capture...".to_string(),
            PresetRowKind::BrowseNam,
        ));
        rows.push((
            "Cabinet IR".to_string(),
            "Browse .wav / .flac IR...".to_string(),
            PresetRowKind::BrowseIr,
        ));
        rows.push((
            "TONE3000".to_string(),
            "Open Cloud Library & Live Audition...".to_string(),
            PresetRowKind::OpenTone3000,
        ));
        rows
    }

    fn handle_presets_key(
        &mut self,
        key: KeyEvent,
        session: &mut RigSession,
        t3k: &mut Tone3000State,
    ) {
        if self.preset_naming {
            match key.code {
                KeyCode::Esc => {
                    self.preset_naming = false;
                    self.preset_name_input.clear();
                }
                KeyCode::Backspace => {
                    self.preset_name_input.pop();
                }
                KeyCode::Enter => {
                    let name = self.preset_name_input.trim().to_string();
                    if !name.is_empty() {
                        match session.save_as_new_user_preset(name) {
                            Ok(_) => {
                                self.preset_naming = false;
                                self.preset_name_input.clear();
                                self.modal = ModalOverlay::None;
                            }
                            Err(err) => session.last_error = Some(err),
                        }
                    }
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT)
                        && self.preset_name_input.chars().count() < 48 =>
                {
                    self.preset_name_input.push(c);
                }
                _ => {}
            }
            return;
        }

        let rows = Self::preset_modal_rows(session);
        let max_idx = rows.len().saturating_sub(1);
        self.preset_cursor = self.preset_cursor.min(max_idx);

        match key.code {
            KeyCode::Esc | KeyCode::Char('f' | 'F') => self.modal = ModalOverlay::None,
            KeyCode::Up => {
                self.preset_cursor = self.preset_cursor.saturating_sub(1);
            }
            KeyCode::Down => {
                self.preset_cursor = (self.preset_cursor + 1).min(max_idx);
            }
            KeyCode::Char('d' | 'D') => {
                if let Some((_, _, PresetRowKind::UserPreset(path))) = rows.get(self.preset_cursor)
                {
                    if let Err(err) = session.delete_user_preset(path) {
                        session.last_error = Some(err);
                    }
                    let new_len = Self::preset_modal_rows(session).len();
                    self.preset_cursor = self.preset_cursor.min(new_len.saturating_sub(1));
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let idx = self.preset_cursor;
                self.activate_preset_row(idx, session, t3k);
            }
            _ => {}
        }
    }

    fn activate_preset_row(
        &mut self,
        idx: usize,
        session: &mut RigSession,
        t3k: &mut Tone3000State,
    ) {
        let rows = Self::preset_modal_rows(session);
        let Some((_, _, kind)) = rows.into_iter().nth(idx) else {
            return;
        };
        match kind {
            PresetRowKind::OverwriteActive => {
                if let Err(err) = session.overwrite_active_user_preset() {
                    session.set_toast(err);
                } else {
                    self.modal = ModalOverlay::None;
                }
            }
            PresetRowKind::SaveAsNew => {
                self.preset_naming = true;
                self.preset_name_input = if session.active_user_preset_path.is_some() {
                    format!("{} Copy", session.preset_name)
                } else {
                    format!("{} Custom", session.preset_name)
                };
            }
            PresetRowKind::UserPreset(path) => {
                self.modal = ModalOverlay::None;
                if let Err(err) = session.load_user_preset(&path) {
                    session.last_error = Some(err);
                } else {
                    self.sync_slots_from_session(session);
                }
            }
            PresetRowKind::Starter(0) => {
                self.modal = ModalOverlay::None;
                session.load_starter_rig(
                    "5153 Modern High-Gain",
                    "5153",
                    "mesa",
                    &["ts808"],
                    &["delay", "reverb"],
                );
                self.sync_slots_from_session(session);
            }
            PresetRowKind::Starter(1) => {
                self.modal = ModalOverlay::None;
                session.load_starter_rig(
                    "JCM800 Classic Crunch",
                    "jcm",
                    "celestion",
                    &["klon"],
                    &["reverb"],
                );
                self.sync_slots_from_session(session);
            }
            PresetRowKind::Starter(_) => {
                self.modal = ModalOverlay::None;
                session.load_starter_rig(
                    "Deluxe Clean + Chorus",
                    "deluxe-a2",
                    "eminence",
                    &["comp"],
                    &["chorus", "reverb"],
                );
                self.sync_slots_from_session(session);
            }
            PresetRowKind::ImportJson => {
                self.modal = ModalOverlay::None;
                browse_preset_json(session);
                self.sync_slots_from_session(session);
            }
            PresetRowKind::ExportJson => {
                self.modal = ModalOverlay::None;
                save_preset_json(session);
                self.sync_slots_from_session(session);
            }
            PresetRowKind::BrowseNam => {
                self.modal = ModalOverlay::None;
                browse_nam_model(session);
            }
            PresetRowKind::BrowseIr => {
                self.modal = ModalOverlay::None;
                browse_cab_ir(session);
            }
            PresetRowKind::OpenTone3000 => {
                self.modal = ModalOverlay::None;
                self.open_tone3000(t3k, T3kFormatFilter::Nam);
            }
        }
    }

    fn handle_tuner_key(&mut self, key: KeyEvent, session: &mut RigSession) {
        const TUNER_ROWS: usize = 4;
        match key.code {
            KeyCode::Esc | KeyCode::Char('t' | 'T') => self.close_tuner_modal(session),
            KeyCode::Up | KeyCode::Char('k' | 'K') => {
                self.tuner_cursor = self.tuner_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j' | 'J') => {
                self.tuner_cursor = (self.tuner_cursor + 1).min(TUNER_ROWS - 1);
            }
            KeyCode::Left | KeyCode::Char('h' | 'H') => self.adjust_tuner_setting(session, false),
            KeyCode::Right | KeyCode::Char('l' | 'L' | ' ') | KeyCode::Enter => {
                self.adjust_tuner_setting(session, true);
            }
            KeyCode::Char('m' | 'M') => {
                let next = !session.tuner_mute;
                session.set_tuner_mute(next);
            }
            _ => {}
        }
    }

    fn adjust_tuner_setting(&self, session: &mut RigSession, forward: bool) {
        match self.tuner_cursor {
            0 => {
                let next = !session.tuner_mute;
                session.set_tuner_mute(next);
            }
            1 => {
                let delta = if forward { 1.0 } else { -1.0 };
                session.tuner_a4_hz = (session.tuner_a4_hz + delta).clamp(430.0, 450.0);
            }
            2 => {
                session.tuner_mode_hz = !session.tuner_mode_hz;
            }
            3 => {
                session.live_tuner_enabled = !session.live_tuner_enabled;
                session.sync_tuner_active();
            }
            _ => {}
        }
    }

    fn adjust_audio_setting(&self, session: &mut RigSession, forward: bool) {
        let mut reopen = false;
        match self.audio_cursor {
            0 => {
                let mut ids: Vec<String> = vec!["auto".to_string()];
                for d in &session.drivers {
                    ids.push(d.id.clone());
                }
                let cur = ids
                    .iter()
                    .position(|id| id == &session.selected_driver)
                    .unwrap_or(0);
                let next = if forward {
                    (cur + 1) % ids.len()
                } else {
                    (cur + ids.len() - 1) % ids.len()
                };
                session.selected_driver.clone_from(&ids[next]);
                reopen = true;
            }
            1 => {
                let mut opts: Vec<Option<String>> = vec![None];
                for d in &session.input_devices {
                    opts.push(Some(d.clone()));
                }
                let cur = opts
                    .iter()
                    .position(|o| o == &session.selected_input_device)
                    .unwrap_or(0);
                let next = if forward {
                    (cur + 1) % opts.len()
                } else {
                    (cur + opts.len() - 1) % opts.len()
                };
                session.selected_input_device.clone_from(&opts[next]);
                reopen = true;
            }
            2 => {
                let in_count = u32::from(session.status.input_channels).max(2);
                let cur = session.input_channel % in_count;
                let next = if forward {
                    (cur + 1) % in_count
                } else {
                    (cur + in_count - 1) % in_count
                };
                session.input_channel = next;
                session.controller.set_input_channel(next);
            }
            3 => {
                let mut opts: Vec<Option<String>> = vec![None];
                for d in &session.output_devices {
                    opts.push(Some(d.clone()));
                }
                let cur = opts
                    .iter()
                    .position(|o| o == &session.selected_output_device)
                    .unwrap_or(0);
                let next = if forward {
                    (cur + 1) % opts.len()
                } else {
                    (cur + opts.len() - 1) % opts.len()
                };
                session.selected_output_device.clone_from(&opts[next]);
                reopen = true;
            }
            4 => {
                let out_pairs = (u32::from(session.status.output_channels) / 2).max(1);
                let cur = session.output_pair % out_pairs;
                let next = if forward {
                    (cur + 1) % out_pairs
                } else {
                    (cur + out_pairs - 1) % out_pairs
                };
                session.output_pair = next;
                session.controller.set_output_pair(next);
            }
            5 => {
                let cur = BUFFER_SIZES
                    .iter()
                    .position(|&b| b == session.buffer_frames)
                    .unwrap_or(3);
                let next = if forward {
                    (cur + 1) % BUFFER_SIZES.len()
                } else {
                    (cur + BUFFER_SIZES.len() - 1) % BUFFER_SIZES.len()
                };
                session.buffer_frames = BUFFER_SIZES[next];
                reopen = true;
            }
            _ => {}
        }
        if reopen && session.status.running {
            session.start_audio();
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Top-level keyboard dispatch for grid, inspector, metronome, tuner, and zoom"
    )]
    fn handle_main_key(
        &mut self,
        key: KeyEvent,
        session: &mut RigSession,
        t3k: &mut Tone3000State,
    ) {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let cols = self.grid_cols.max(1);

        match key.code {
            KeyCode::Char('q' | 'Q') => self.should_quit = true,
            KeyCode::Esc => {
                if self.dragging_from.is_some()
                    || self.dragging_knob.is_some()
                    || self.dragging_param.is_some()
                {
                    self.dragging_from = None;
                    self.drag_hover = None;
                    self.dragging_knob = None;
                    self.dragging_param = None;
                } else if self.focus == FocusPane::Inspector {
                    self.focus = FocusPane::Grid;
                }
            }
            KeyCode::Tab => {
                self.focus = match self.focus {
                    FocusPane::Grid => FocusPane::Inspector,
                    FocusPane::Inspector => FocusPane::Grid,
                };
                let max = self.selected_param_count(session).saturating_sub(1);
                self.inspector_idx = self.inspector_idx.min(max);
            }
            KeyCode::Char('p' | 'P') => {
                if !session.busy_audio {
                    if session.status.running {
                        session.stop_audio();
                    } else {
                        session.start_audio();
                    }
                }
            }
            KeyCode::Char('o' | 'O') => {
                if session.status.running {
                    session
                        .controller
                        .set_output_open(!session.status.output_open);
                }
            }
            KeyCode::Char('m' | 'M') => {
                session.metronome.playing = !session.metronome.playing;
                session.metronome_dirty = true;
            }
            KeyCode::Char('b' | 'B') => {
                session.handle_tap_tempo();
            }
            KeyCode::Char('t' | 'T') => {
                self.open_tuner_modal(session);
            }
            KeyCode::Char('[') => {
                let step = if shift { 5.0 } else { 1.0 };
                session.metronome.bpm = (session.metronome.bpm - step).clamp(MIN_BPM, MAX_BPM);
                session.metronome_dirty = true;
            }
            KeyCode::Char('{') => {
                session.metronome.bpm = (session.metronome.bpm - 5.0).clamp(MIN_BPM, MAX_BPM);
                session.metronome_dirty = true;
            }
            KeyCode::Char(']') => {
                let step = if shift { 5.0 } else { 1.0 };
                session.metronome.bpm = (session.metronome.bpm + step).clamp(MIN_BPM, MAX_BPM);
                session.metronome_dirty = true;
            }
            KeyCode::Char('}') => {
                session.metronome.bpm = (session.metronome.bpm + 5.0).clamp(MIN_BPM, MAX_BPM);
                session.metronome_dirty = true;
            }
            KeyCode::Char('s' | 'S') => {
                session.refresh_devices();
                self.modal = ModalOverlay::AudioSettings;
            }
            KeyCode::Char('f' | 'F') => {
                self.modal = ModalOverlay::Presets;
                self.preset_cursor = 0;
            }
            KeyCode::Char('n' | 'N') => {
                let fmt = if matches!(self.block_at(session, self.cursor), Some(ChainBlock::CabIr))
                {
                    T3kFormatFilter::Ir
                } else {
                    T3kFormatFilter::Nam
                };
                self.open_tone3000(t3k, fmt);
            }
            KeyCode::Char('h' | 'H' | '?') | KeyCode::F(1) => {
                self.modal = ModalOverlay::Help;
            }
            KeyCode::Char('a' | 'A') => {
                self.modal = ModalOverlay::AddPedal;
                self.add_pedal_cursor = 0;
                self.add_pedal_filter.clear();
            }
            KeyCode::Char('v' | 'V') => {
                self.modal = ModalOverlay::AddPlugin;
                self.add_plugin_cursor = 0;
                self.add_plugin_filter.clear();
                if plugins_supported() && !session.plugins_scanned_once && !session.scanning_plugins
                {
                    session.scan_installed_plugins();
                }
            }
            KeyCode::Char('u' | 'U') => {
                if let Some(id) = self.slots[self.cursor]
                    && session
                        .chain
                        .iter()
                        .any(|b| matches!(b, ChainBlock::Plugin(p) if p.id == id))
                {
                    session.open_plugin_ui(id);
                }
            }
            KeyCode::Char('d' | 'D') | KeyCode::Delete | KeyCode::Backspace => {
                self.remove_selected_pedal(session);
            }
            KeyCode::Char('r' | 'R') => {
                self.set_slot_param_default(session, self.cursor);
            }
            KeyCode::Char(' ') => self.toggle_selected_bypass(session),
            KeyCode::Char('+' | '=') => self.zoom = self.zoom.zoom_in(),
            KeyCode::Char('-' | '_') => self.zoom = self.zoom.zoom_out(),
            KeyCode::Char('0') => {
                self.zoom = ZoomLevel::Auto;
                self.scroll_state.scroll_to_top();
            }
            KeyCode::Left => {
                let coarse = shift || alt;
                match self.focus {
                    FocusPane::Grid => {
                        if coarse && self.cursor > 0 {
                            self.move_slot(session, self.cursor, self.cursor - 1);
                        } else if self.cursor > 0 {
                            self.cursor -= 1;
                            self.inspector_idx = 0;
                        }
                    }
                    FocusPane::Inspector => {
                        self.adjust_selected_param(session, if coarse { -3.0 } else { -1.0 });
                    }
                }
            }
            KeyCode::Right => {
                let coarse = shift || alt;
                let max_slot = self.visible_slots().saturating_sub(1);
                match self.focus {
                    FocusPane::Grid => {
                        if coarse && self.cursor < max_slot {
                            self.move_slot(session, self.cursor, self.cursor + 1);
                        } else if self.cursor < max_slot {
                            self.cursor += 1;
                            self.inspector_idx = 0;
                        }
                    }
                    FocusPane::Inspector => {
                        self.adjust_selected_param(session, if coarse { 3.0 } else { 1.0 });
                    }
                }
            }
            KeyCode::Up => {
                let move_block = shift || alt;
                match self.focus {
                    FocusPane::Grid => {
                        if self.cursor >= cols {
                            if move_block {
                                self.move_slot(session, self.cursor, self.cursor - cols);
                            } else {
                                self.cursor -= cols;
                                self.inspector_idx = 0;
                            }
                        } else {
                            self.scroll_state.scroll_up();
                        }
                    }
                    FocusPane::Inspector => {
                        self.inspector_idx = self.inspector_idx.saturating_sub(1);
                    }
                }
            }
            KeyCode::Down => {
                let move_block = shift || alt;
                let vis = self.visible_slots();
                match self.focus {
                    FocusPane::Grid => {
                        if self.cursor + cols < vis {
                            if move_block {
                                self.move_slot(session, self.cursor, self.cursor + cols);
                            } else {
                                self.cursor += cols;
                                self.inspector_idx = 0;
                            }
                        } else {
                            self.scroll_state.scroll_down();
                        }
                    }
                    FocusPane::Inspector => {
                        let max = self.selected_param_count(session).saturating_sub(1);
                        self.inspector_idx = (self.inspector_idx + 1).min(max);
                    }
                }
            }
            KeyCode::Enter => {
                if self.focus == FocusPane::Grid {
                    if self.slots[self.cursor].is_none() {
                        self.modal = ModalOverlay::AddPedal;
                        self.add_pedal_cursor = 0;
                        self.add_pedal_filter.clear();
                    } else {
                        self.focus = FocusPane::Inspector;
                        self.inspector_idx = 0;
                    }
                } else {
                    self.adjust_selected_param(session, 1.0);
                }
            }
            _ => {}
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Mouse hit-testing for header, metronome bar, tuner, faceplate faders, grid DnD, and inspector"
    )]
    pub fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        session: &mut RigSession,
        t3k: &mut Tone3000State,
    ) {
        let (x, y) = (mouse.column, mouse.row);

        if self.modal == ModalOverlay::Tone3000 {
            if self.t3k_ui.handle_mouse(mouse, t3k, session) {
                self.modal = ModalOverlay::None;
            }
            return;
        }
        if self.modal != ModalOverlay::None {
            self.handle_modal_mouse(mouse, session, t3k);
            return;
        }

        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if rect_contains(self.hits.btn_power, x, y) && !session.busy_audio {
                    if session.status.running {
                        session.stop_audio();
                    } else {
                        session.start_audio();
                    }
                    return;
                }
                if rect_contains(self.hits.btn_mute, x, y) && session.status.running {
                    session
                        .controller
                        .set_output_open(!session.status.output_open);
                    return;
                }
                if rect_contains(self.hits.btn_preset, x, y) {
                    self.modal = ModalOverlay::Presets;
                    self.preset_cursor = 0;
                    return;
                }
                if rect_contains(self.hits.btn_t3k, x, y) {
                    let fmt =
                        if matches!(self.block_at(session, self.cursor), Some(ChainBlock::CabIr)) {
                            T3kFormatFilter::Ir
                        } else {
                            T3kFormatFilter::Nam
                        };
                    self.open_tone3000(t3k, fmt);
                    return;
                }
                if rect_contains(self.hits.btn_master_vol, x, y) {
                    let norm = norm_from_rect(self.hits.btn_master_vol, x);
                    session.params.volume = (norm as f32 * 1.5).clamp(0.0, 1.5);
                    session.params_dirty = true;
                    self.dragging_master_vol = true;
                    return;
                }
                if rect_contains(self.hits.btn_audio, x, y) {
                    session.refresh_devices();
                    self.modal = ModalOverlay::AudioSettings;
                    return;
                }
                if rect_contains(self.hits.btn_help, x, y) {
                    self.modal = ModalOverlay::Help;
                    return;
                }
                if rect_contains(self.hits.btn_grid_in, x, y) {
                    session.refresh_devices();
                    self.audio_cursor = 2; // Input Channel
                    self.modal = ModalOverlay::AudioSettings;
                    return;
                }
                if rect_contains(self.hits.btn_grid_out, x, y) {
                    session.refresh_devices();
                    self.audio_cursor = 4; // Output Pair
                    self.modal = ModalOverlay::AudioSettings;
                    return;
                }
                if rect_contains(self.hits.btn_zoom_out, x, y) {
                    self.zoom = self.zoom.zoom_out();
                    return;
                }
                if rect_contains(self.hits.btn_zoom_in, x, y) {
                    self.zoom = self.zoom.zoom_in();
                    return;
                }
                if rect_contains(self.hits.btn_add, x, y) {
                    self.modal = ModalOverlay::AddPedal;
                    self.add_pedal_cursor = 0;
                    self.add_pedal_filter.clear();
                    return;
                }

                // Metronome & Live Tuner transport bar clicks
                if rect_contains(self.hits.btn_metro_play, x, y) {
                    session.metronome.playing = !session.metronome.playing;
                    session.metronome_dirty = true;
                    return;
                }
                if rect_contains(self.hits.btn_metro_bpm_dec, x, y) {
                    session.metronome.bpm = (session.metronome.bpm - 1.0).clamp(MIN_BPM, MAX_BPM);
                    session.metronome_dirty = true;
                    return;
                }
                if rect_contains(self.hits.btn_metro_bpm_inc, x, y) {
                    session.metronome.bpm = (session.metronome.bpm + 1.0).clamp(MIN_BPM, MAX_BPM);
                    session.metronome_dirty = true;
                    return;
                }
                if rect_contains(self.hits.btn_metro_tap, x, y) {
                    session.handle_tap_tempo();
                    return;
                }
                if rect_contains(self.hits.btn_metro_sig, x, y) {
                    let presets = TimeSignature::PRESETS;
                    let idx = presets
                        .iter()
                        .position(|&ts| ts == session.metronome.time_sig)
                        .unwrap_or(2);
                    session.metronome.time_sig = presets[(idx + 1) % presets.len()];
                    session.metronome_dirty = true;
                    return;
                }
                if rect_contains(self.hits.btn_metro_sound, x, y) {
                    let all = ClickSound::ALL;
                    let idx = all
                        .iter()
                        .position(|&s| s == session.metronome.sound)
                        .unwrap_or(0);
                    session.metronome.sound = all[(idx + 1) % all.len()];
                    session.metronome_dirty = true;
                    return;
                }
                if rect_contains(self.hits.btn_metro_vol, x, y) {
                    let next = if session.metronome.volume >= 0.95 {
                        0.2
                    } else {
                        (session.metronome.volume + 0.2).min(1.0)
                    };
                    session.metronome.volume = next;
                    session.metronome_dirty = true;
                    return;
                }
                if rect_contains(self.hits.btn_tuner_strip, x, y) {
                    self.open_tuner_modal(session);
                    return;
                }

                // Direct faceplate fader drag (takes priority over tile drag-and-drop)
                if let Some(hit) = self
                    .knob_hits
                    .iter()
                    .find(|k| rect_contains(k.rect, x, y))
                    .copied()
                {
                    self.cursor = hit.slot_idx;
                    self.focus = FocusPane::Inspector;
                    self.inspector_idx = hit.param_idx;
                    self.dragging_knob = Some((hit.slot_idx, hit.param_idx, y));
                    return;
                }

                // Grid tile click / start drag-and-drop
                if let Some(hit) = self
                    .cell_hits
                    .iter()
                    .find(|c| rect_contains(c.rect, x, y))
                    .copied()
                {
                    let now = Instant::now();
                    let is_double = self.last_click.is_some_and(|(prev, t)| {
                        prev == hit.slot_idx && now.duration_since(t) < Duration::from_millis(380)
                    });
                    self.last_click = Some((hit.slot_idx, now));
                    self.cursor = hit.slot_idx;
                    self.focus = FocusPane::Grid;
                    self.inspector_idx = 0;

                    if self.slots[hit.slot_idx].is_some() {
                        if is_double {
                            self.toggle_selected_bypass(session);
                            self.dragging_from = None;
                        } else {
                            self.dragging_from = Some(hit.slot_idx);
                            self.drag_hover = Some(hit.slot_idx);
                        }
                    } else if is_double {
                        self.modal = ModalOverlay::AddPedal;
                        self.add_pedal_cursor = 0;
                        self.add_pedal_filter.clear();
                    }
                    return;
                }

                // Inspector parameter bar click / drag
                if let Some(hit) = self
                    .param_hits
                    .iter()
                    .find(|p| rect_contains(p.bar_rect, x, y))
                    .copied()
                {
                    self.focus = FocusPane::Inspector;
                    self.inspector_idx = hit.index;
                    let is_discrete = self.is_discrete_param(session, self.cursor, hit.index);
                    if is_discrete {
                        self.adjust_selected_param(session, 1.0);
                    } else {
                        let norm = norm_from_rect(hit.bar_rect, x);
                        self.set_selected_param_norm(session, hit.index, norm);
                        self.dragging_param = Some(hit.index);
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if let Some(hit) = self
                    .cell_hits
                    .iter()
                    .find(|c| rect_contains(c.rect, x, y))
                    .copied()
                {
                    self.cursor = hit.slot_idx;
                    self.toggle_selected_bypass(session);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.dragging_master_vol {
                    let norm = norm_from_rect(self.hits.btn_master_vol, x);
                    session.params.volume = (norm as f32 * 1.5).clamp(0.0, 1.5);
                    session.params_dirty = true;
                    return;
                }
                if let Some((slot_idx, param_idx, last_y)) = self.dragging_knob {
                    let dy = i32::from(last_y) - i32::from(y);
                    if dy != 0 {
                        self.adjust_slot_param(session, slot_idx, param_idx, f64::from(dy));
                        self.dragging_knob = Some((slot_idx, param_idx, y));
                    }
                    return;
                }
                if self.dragging_from.is_some()
                    && let Some(hit) = self.cell_hits.iter().find(|c| rect_contains(c.rect, x, y))
                {
                    self.drag_hover = Some(hit.slot_idx);
                }
                if let Some(idx) = self.dragging_param
                    && let Some(hit) = self.param_hits.iter().find(|p| p.index == idx)
                {
                    let norm = norm_from_rect(hit.bar_rect, x);
                    self.set_selected_param_norm(session, idx, norm);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(from) = self.dragging_from.take() {
                    if let Some(to) = self.drag_hover.take()
                        && to != from
                    {
                        self.move_slot(session, from, to);
                    }
                    self.drag_hover = None;
                }
                self.dragging_knob = None;
                self.dragging_param = None;
                self.dragging_master_vol = false;
            }
            MouseEventKind::ScrollUp => {
                if rect_contains(self.hits.btn_master_vol, x, y) {
                    session.params.volume = (session.params.volume + 0.05).clamp(0.0, 1.5);
                    session.params_dirty = true;
                    return;
                }
                if rect_contains(self.hits.btn_metro_bpm_val, x, y) {
                    session.metronome.bpm = (session.metronome.bpm + 1.0).clamp(MIN_BPM, MAX_BPM);
                    session.metronome_dirty = true;
                    return;
                }
                if rect_contains(self.hits.btn_metro_vol, x, y) {
                    session.metronome.volume = (session.metronome.volume + 0.05).min(1.0);
                    session.metronome_dirty = true;
                    return;
                }
                if let Some(hit) = self
                    .knob_hits
                    .iter()
                    .find(|k| rect_contains(k.rect, x, y))
                    .copied()
                {
                    self.cursor = hit.slot_idx;
                    self.adjust_slot_param(session, hit.slot_idx, hit.param_idx, 1.0);
                    return;
                }
                if let Some(hit) = self
                    .param_hits
                    .iter()
                    .find(|p| rect_contains(p.bar_rect, x, y))
                    .copied()
                {
                    self.inspector_idx = hit.index;
                    self.adjust_selected_param(session, 1.0);
                } else if rect_contains(self.hits.grid_area, x, y) {
                    self.scroll_state.scroll_up();
                }
            }
            MouseEventKind::ScrollDown => {
                if rect_contains(self.hits.btn_master_vol, x, y) {
                    session.params.volume = (session.params.volume - 0.05).clamp(0.0, 1.5);
                    session.params_dirty = true;
                    return;
                }
                if rect_contains(self.hits.btn_metro_bpm_val, x, y) {
                    session.metronome.bpm = (session.metronome.bpm - 1.0).clamp(MIN_BPM, MAX_BPM);
                    session.metronome_dirty = true;
                    return;
                }
                if rect_contains(self.hits.btn_metro_vol, x, y) {
                    session.metronome.volume = (session.metronome.volume - 0.05).max(0.0);
                    session.metronome_dirty = true;
                    return;
                }
                if let Some(hit) = self
                    .knob_hits
                    .iter()
                    .find(|k| rect_contains(k.rect, x, y))
                    .copied()
                {
                    self.cursor = hit.slot_idx;
                    self.adjust_slot_param(session, hit.slot_idx, hit.param_idx, -1.0);
                    return;
                }
                if let Some(hit) = self
                    .param_hits
                    .iter()
                    .find(|p| rect_contains(p.bar_rect, x, y))
                    .copied()
                {
                    self.inspector_idx = hit.index;
                    self.adjust_selected_param(session, -1.0);
                } else if rect_contains(self.hits.grid_area, x, y) {
                    self.scroll_state.scroll_down();
                }
            }
            _ => {}
        }
    }

    fn is_discrete_param(&self, session: &RigSession, slot_idx: usize, param_idx: usize) -> bool {
        match self.block_at(session, slot_idx) {
            Some(ChainBlock::NamAmp) => param_idx == 0 || param_idx >= 6,
            Some(ChainBlock::CabIr) => true,
            Some(ChainBlock::Pedal(p)) => {
                let base = find_pedal_def(&p.kind).knobs.len();
                param_idx >= base
            }
            _ => false,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Handles click, right-click, and scroll across Add Pedal, Audio, Tuner, and Presets modals"
    )]
    fn handle_modal_mouse(
        &mut self,
        mouse: MouseEvent,
        session: &mut RigSession,
        t3k: &mut Tone3000State,
    ) {
        let (x, y) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if !rect_contains(self.modal_area, x, y) {
                    if self.modal == ModalOverlay::Tuner {
                        self.close_tuner_modal(session);
                    } else {
                        self.preset_naming = false;
                        self.preset_name_input.clear();
                        self.modal = ModalOverlay::None;
                    }
                    return;
                }
                if self.modal == ModalOverlay::AddPedal {
                    if let Some(&(cat, _)) = self
                        .modal_tab_hits
                        .iter()
                        .find(|(_, r)| rect_contains(*r, x, y))
                    {
                        self.add_pedal_category = cat;
                        self.add_pedal_cursor = 0;
                        return;
                    }
                    if rect_contains(self.modal_sort_hit, x, y) {
                        self.add_pedal_sort = self.add_pedal_sort.next();
                        self.add_pedal_cursor = 0;
                        return;
                    }
                }
                if let Some(&(idx, _)) = self
                    .modal_row_hits
                    .iter()
                    .find(|(_, r)| rect_contains(*r, x, y))
                {
                    match self.modal {
                        ModalOverlay::AddPedal => {
                            let list = self.filtered_pedals();
                            if let Some(def) = list.get(idx) {
                                let kind = def.kind;
                                self.add_pedal_cursor = idx;
                                self.modal = ModalOverlay::None;
                                self.add_pedal_filter.clear();
                                self.insert_pedal_at_cursor(session, kind);
                            }
                        }
                        ModalOverlay::AddPlugin => {
                            let picked = self.filtered_plugins(session).get(idx).copied().cloned();
                            if let Some(desc) = picked {
                                self.add_plugin_cursor = idx;
                                self.modal = ModalOverlay::None;
                                self.add_plugin_filter.clear();
                                self.insert_plugin_at_cursor(session, &desc);
                            }
                        }
                        ModalOverlay::AudioSettings => {
                            self.audio_cursor = idx;
                            self.adjust_audio_setting(session, true);
                        }
                        ModalOverlay::Tuner => {
                            self.tuner_cursor = idx;
                            self.adjust_tuner_setting(session, true);
                        }
                        ModalOverlay::Presets => {
                            self.preset_cursor = idx;
                            self.activate_preset_row(idx, session, t3k);
                        }
                        ModalOverlay::Help => {
                            self.modal = ModalOverlay::None;
                        }
                        ModalOverlay::Tone3000 | ModalOverlay::None => {}
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if let Some(&(idx, _)) = self
                    .modal_row_hits
                    .iter()
                    .find(|(_, r)| rect_contains(*r, x, y))
                {
                    match self.modal {
                        ModalOverlay::AudioSettings => {
                            self.audio_cursor = idx;
                            self.adjust_audio_setting(session, false);
                        }
                        ModalOverlay::Tuner => {
                            self.tuner_cursor = idx;
                            self.adjust_tuner_setting(session, false);
                        }
                        _ => {}
                    }
                }
            }
            MouseEventKind::ScrollUp => match self.modal {
                ModalOverlay::AddPedal => {
                    self.add_pedal_cursor = self.add_pedal_cursor.saturating_sub(1);
                }
                ModalOverlay::AddPlugin => {
                    self.add_plugin_cursor = self.add_plugin_cursor.saturating_sub(1);
                }
                ModalOverlay::AudioSettings => {
                    if let Some(&(idx, _)) = self
                        .modal_row_hits
                        .iter()
                        .find(|(_, r)| rect_contains(*r, x, y))
                    {
                        self.audio_cursor = idx;
                        self.adjust_audio_setting(session, true);
                    }
                }
                ModalOverlay::Tuner => {
                    if let Some(&(idx, _)) = self
                        .modal_row_hits
                        .iter()
                        .find(|(_, r)| rect_contains(*r, x, y))
                    {
                        self.tuner_cursor = idx;
                        self.adjust_tuner_setting(session, true);
                    }
                }
                ModalOverlay::Presets => {
                    self.preset_cursor = self.preset_cursor.saturating_sub(1);
                }
                ModalOverlay::Help | ModalOverlay::Tone3000 | ModalOverlay::None => {}
            },
            MouseEventKind::ScrollDown => match self.modal {
                ModalOverlay::AddPedal => {
                    let n = self.filtered_pedals().len();
                    if n > 0 {
                        self.add_pedal_cursor = (self.add_pedal_cursor + 1) % n;
                    }
                }
                ModalOverlay::AddPlugin => {
                    let n = self.filtered_plugins(session).len();
                    if n > 0 {
                        self.add_plugin_cursor = (self.add_plugin_cursor + 1) % n;
                    }
                }
                ModalOverlay::AudioSettings => {
                    if let Some(&(idx, _)) = self
                        .modal_row_hits
                        .iter()
                        .find(|(_, r)| rect_contains(*r, x, y))
                    {
                        self.audio_cursor = idx;
                        self.adjust_audio_setting(session, false);
                    }
                }
                ModalOverlay::Tuner => {
                    if let Some(&(idx, _)) = self
                        .modal_row_hits
                        .iter()
                        .find(|(_, r)| rect_contains(*r, x, y))
                    {
                        self.tuner_cursor = idx;
                        self.adjust_tuner_setting(session, false);
                    }
                }
                ModalOverlay::Presets => {
                    let max_idx = Self::preset_modal_rows(session).len().saturating_sub(1);
                    self.preset_cursor = (self.preset_cursor + 1).min(max_idx);
                }
                ModalOverlay::Help | ModalOverlay::Tone3000 | ModalOverlay::None => {}
            },
            _ => {}
        }
    }
}

fn browse_preset_json(session: &mut RigSession) {
    let Some(path) = rfd::FileDialog::new()
        .add_filter("Rig Preset JSON", &["json"])
        .pick_file()
    else {
        return;
    };
    match std::fs::read_to_string(&path)
        .map_err(|e| format!("Read error: {e}"))
        .and_then(|s| serde_json::from_str::<RigPresetFile>(&s).map_err(|e| format!("{e}")))
    {
        Ok(preset) => session.apply_preset(preset),
        Err(err) => session.last_error = Some(format!("Failed to load preset: {err}")),
    }
}

fn save_preset_json(session: &mut RigSession) {
    let Some(path) = rfd::FileDialog::new()
        .add_filter("Rig Preset JSON", &["json"])
        .set_file_name("my-nam-rig.json")
        .save_file()
    else {
        return;
    };
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Preset")
        .to_string();
    let preset = session.build_preset(name);
    match serde_json::to_string_pretty(&preset)
        .map_err(|e| format!("Serialize error: {e}"))
        .and_then(|json| std::fs::write(&path, json).map_err(|e| format!("Write error: {e}")))
    {
        Ok(()) => {
            session.set_toast(format!("Exported preset {}", path.display()));
        }
        Err(err) => session.last_error = Some(err),
    }
}

fn browse_nam_model(session: &mut RigSession) {
    if let Some(path) = rfd::FileDialog::new()
        .add_filter("NAM Capture", &["nam"])
        .pick_file()
    {
        session.set_toast(format!("Loading NAM {}", path.display()));
        session.controller.load_model(Some(path));
    }
}

fn browse_cab_ir(session: &mut RigSession) {
    if let Some(path) = rfd::FileDialog::new()
        .add_filter("Cabinet IR", &["wav", "flac"])
        .pick_file()
    {
        session.set_toast(format!("Loading IR {}", path.display()));
        session.controller.load_ir(Some(path));
    }
}

const fn rect_contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height)
}

fn norm_from_rect(r: Rect, x: u16) -> f64 {
    let w = f64::from(r.width.saturating_sub(1).max(1));
    (f64::from(x.saturating_sub(r.x)) / w).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_level_cycles_and_clamps() {
        assert_eq!(ZoomLevel::Mini.zoom_out(), ZoomLevel::Mini);
        assert_eq!(ZoomLevel::Mini.zoom_in(), ZoomLevel::Compact);
        assert_eq!(ZoomLevel::Compact.zoom_out(), ZoomLevel::Mini);
        assert_eq!(ZoomLevel::Compact.zoom_in(), ZoomLevel::Normal);
        assert_eq!(ZoomLevel::Auto.zoom_in(), ZoomLevel::Large);
        assert_eq!(ZoomLevel::Large.zoom_in(), ZoomLevel::ExtraLarge);
        assert_eq!(ZoomLevel::ExtraLarge.zoom_in(), ZoomLevel::ExtraLarge);
        assert_eq!(ZoomLevel::ExtraLarge.zoom_out(), ZoomLevel::Large);
    }

    #[test]
    fn zoom_auto_cell_size_adapts_to_viewport() {
        assert_eq!(ZoomLevel::Auto.cell_size(Rect::new(0, 0, 100, 24)), (21, 6));
        assert_eq!(ZoomLevel::Auto.cell_size(Rect::new(0, 0, 120, 24)), (24, 6));
        assert_eq!(ZoomLevel::Auto.cell_size(Rect::new(0, 0, 160, 32)), (28, 7));
    }

    #[test]
    fn visible_slots_defaults_to_two_rows_and_auto_expands() {
        let session = RigSession::new();
        let mut app = TuiApp::new(&session);
        app.grid_cols = 7;
        // 7 cols * 2 rows = 14 cells -> 12 slots between IN and OUT
        assert_eq!(app.visible_slots(), 12);
        // Occupy slot 11 (filling both rows) -> expands by 1 so at least one '+' remains before OUT
        app.slots[11] = Some(99);
        assert_eq!(app.visible_slots(), 13);
    }

    #[test]
    fn pedal_category_filter_and_sort_cycle() {
        assert!(PedalCategoryFilter::All.matches(PedalCategory::Drive));
        assert!(PedalCategoryFilter::Drive.matches(PedalCategory::Drive));
        assert!(!PedalCategoryFilter::Drive.matches(PedalCategory::Modulation));
        assert_eq!(
            PedalCategoryFilter::All.next().prev(),
            PedalCategoryFilter::All
        );
        assert_eq!(
            PedalSortMode::Category.next().next().next(),
            PedalSortMode::Category
        );
    }

    #[test]
    fn rect_hit_and_norm_helpers() {
        let r = Rect::new(10, 5, 11, 2);
        assert!(rect_contains(r, 10, 5));
        assert!(rect_contains(r, 20, 6));
        assert!(!rect_contains(r, 21, 5));
        assert!((norm_from_rect(r, 10) - 0.0).abs() < 1e-6);
        assert!((norm_from_rect(r, 15) - 0.5).abs() < 1e-6);
        assert!((norm_from_rect(r, 20) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn shortcuts_are_unambiguous_and_case_insensitive() {
        let mut session = RigSession::new();
        let mut t3k = Tone3000State::new();
        let mut app = TuiApp::new(&session);
        let initial_bpm = session.metronome.bpm;

        // Lowercase 't' opens Tuner and does NOT touch BPM
        app.handle_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE),
            &mut session,
            &mut t3k,
        );
        assert_eq!(app.modal, ModalOverlay::Tuner);
        assert!((session.metronome.bpm - initial_bpm).abs() < 1e-6);

        // 't' again closes Tuner
        app.handle_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE),
            &mut session,
            &mut t3k,
        );
        assert_eq!(app.modal, ModalOverlay::None);

        // 'n' opens TONE3000 browser modal
        app.handle_key(
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
            &mut session,
            &mut t3k,
        );
        assert_eq!(app.modal, ModalOverlay::Tone3000);
        app.handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut session,
            &mut t3k,
        );
        assert_eq!(app.modal, ModalOverlay::None);

        // '[' / ']' adjust BPM by 1; '{' / '}' adjust BPM by 5
        app.handle_key(
            KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE),
            &mut session,
            &mut t3k,
        );
        assert!((session.metronome.bpm - (initial_bpm + 1.0)).abs() < 1e-6);
        app.handle_key(
            KeyEvent::new(KeyCode::Char('}'), KeyModifiers::SHIFT),
            &mut session,
            &mut t3k,
        );
        assert!((session.metronome.bpm - (initial_bpm + 6.0)).abs() < 1e-6);
        app.handle_key(
            KeyEvent::new(KeyCode::Char('{'), KeyModifiers::SHIFT),
            &mut session,
            &mut t3k,
        );
        assert!((session.metronome.bpm - (initial_bpm + 1.0)).abs() < 1e-6);

        // Esc in Inspector returns to Grid instead of quitting
        app.focus = FocusPane::Inspector;
        app.handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut session,
            &mut t3k,
        );
        assert_eq!(app.focus, FocusPane::Grid);
        assert!(!app.should_quit);

        // 'q' quits
        app.handle_key(
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            &mut session,
            &mut t3k,
        );
        assert!(app.should_quit);
    }
}
