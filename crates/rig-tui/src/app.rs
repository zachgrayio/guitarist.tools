//! Application state: responsive wrapping 32-slot Quad Cortex grid with `tui-scrollview`,
//! interactive faceplate knobs, mouse drag-and-drop, and searchable/sortable Add Pedal modal.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use rig_core::devices::list_audio_devices;
use rig_core::rig::chain::RigParams;
use rig_core::rig::engine::{
    LiveRigDriverOption, LiveRigStartConfig, LiveRigStatus, list_live_rig_drivers,
};
use rig_core::rig::gate::{INPUT_GATE_MAX_DB, INPUT_GATE_MIN_DB, INPUT_GATE_OFF_DB};
use tui_scrollview::ScrollViewState;

use crate::catalog::{
    DiscoveredAsset, PEDAL_CATALOG, PedalCategory, PedalDef, PedalPosition, PedalSlot,
    discover_bundled_assets, find_pedal_def,
};
use crate::worker::{RigController, WorkerEvent};

pub const GRID_SLOTS: usize = 32;
pub const BUFFER_SIZES: &[u32] = &[8, 16, 32, 64, 128, 256];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomLevel {
    Auto,
    Compact,
    Normal,
    Large,
    ExtraLarge,
}

impl ZoomLevel {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Compact => "1x",
            Self::Normal => "2x",
            Self::Large => "3x",
            Self::ExtraLarge => "4x",
        }
    }

    pub const fn zoom_in(self) -> Self {
        match self {
            Self::Compact => Self::Normal,
            Self::Auto | Self::Normal => Self::Large,
            Self::Large | Self::ExtraLarge => Self::ExtraLarge,
        }
    }

    pub const fn zoom_out(self) -> Self {
        match self {
            Self::ExtraLarge => Self::Large,
            Self::Large => Self::Normal,
            Self::Auto | Self::Normal | Self::Compact => Self::Compact,
        }
    }

    /// Returns `(tile_width, tile_height)` in terminal cells; tiles are slightly larger to fit
    /// crisp interactive knobs right on the faceplate.
    pub const fn cell_size(self, viewport: Rect) -> (u16, u16) {
        match self {
            Self::Auto => {
                let w = if viewport.width >= 155 {
                    26
                } else if viewport.width >= 115 {
                    21
                } else {
                    17
                };
                let h = if viewport.height >= 28 { 7 } else { 6 };
                (w, h)
            }
            Self::Compact => (17, 5),
            Self::Normal => (21, 6),
            Self::Large => (26, 7),
            Self::ExtraLarge => (31, 8),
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
    AudioSettings,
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

#[derive(Debug, Clone)]
pub enum GridBlock {
    Gate,
    NamAmp,
    CabIr,
    Pedal(PedalSlot),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HitRegions {
    pub grid_area: Rect,
    pub btn_power: Rect,
    pub btn_mute: Rect,
    pub btn_audio: Rect,
    pub btn_zoom_out: Rect,
    pub btn_zoom_in: Rect,
    pub btn_add: Rect,
    pub inspector_area: Rect,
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

#[expect(
    clippy::struct_excessive_bools,
    reason = "Top-level TUI application state with independent engine/UI flags"
)]
pub struct TuiApp {
    pub controller: RigController,
    pub params: RigParams,
    pub slots: [Option<GridBlock>; GRID_SLOTS],

    // Wrapping grid navigation, zoom, scrollview, drag-and-drop, and direct faceplate knob drag
    pub cursor: usize,
    pub grid_cols: usize,
    pub focus: FocusPane,
    pub inspector_idx: usize,
    pub zoom: ZoomLevel,
    pub scroll_state: ScrollViewState,
    pub dragging_from: Option<usize>,
    pub drag_hover: Option<usize>,
    pub dragging_knob: Option<(usize, usize, u16)>, // (slot_idx, param_idx, last_y)
    pub dragging_param: Option<usize>,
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

    // Modals (Add Pedal with filter/tabs/sort + Audio Settings)
    pub modal: ModalOverlay,
    pub add_pedal_cursor: usize,
    pub add_pedal_filter: String,
    pub add_pedal_category: PedalCategoryFilter,
    pub add_pedal_sort: PedalSortMode,
    pub audio_cursor: usize,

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

    // Bundled assets
    pub bundled_models: Vec<DiscoveredAsset>,
    pub bundled_irs: Vec<DiscoveredAsset>,
    pub active_model_idx: Option<usize>,
    pub active_ir_idx: Option<usize>,
    pub preset_idx: usize,

    // Live telemetry & status
    pub status: LiveRigStatus,
    pub peak_smoothed: f32,
    pub cpu_smoothed: f32,
    pub cpu_peak_hold: f32,
    pub busy_audio: bool,
    pub last_error: Option<String>,
    pub toast: Option<(String, Instant)>,
    pub should_quit: bool,
    params_dirty: bool,
    pedals_dirty: bool,
}

impl TuiApp {
    pub fn new() -> Self {
        let controller = RigController::new();
        let drivers = list_live_rig_drivers();
        let (input_devices, output_devices) = list_audio_devices();
        let (bundled_models, bundled_irs) = discover_bundled_assets();

        let active_model_idx = bundled_models
            .iter()
            .position(|a| {
                a.path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s == "5153")
            })
            .or_else(|| (!bundled_models.is_empty()).then_some(0));
        let active_ir_idx = bundled_irs
            .iter()
            .position(|a| {
                a.path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s == "mesa")
            })
            .or_else(|| (!bundled_irs.is_empty()).then_some(0));

        let mut slots: [Option<GridBlock>; GRID_SLOTS] = Default::default();
        slots[0] = Some(GridBlock::Gate);
        slots[1] = Some(GridBlock::Pedal(PedalSlot::new(
            "ts808",
            PedalPosition::Pre,
        )));
        slots[2] = Some(GridBlock::NamAmp);
        slots[3] = Some(GridBlock::CabIr);
        slots[4] = Some(GridBlock::Pedal(PedalSlot::new(
            "delay",
            PedalPosition::Post,
        )));
        slots[5] = Some(GridBlock::Pedal(PedalSlot::new(
            "reverb",
            PedalPosition::Post,
        )));

        let params = RigParams::default();
        controller.set_params(params);
        if let Some(i) = active_model_idx {
            controller.load_model(Some(bundled_models[i].path.clone()));
        }
        if let Some(i) = active_ir_idx {
            controller.load_ir(Some(bundled_irs[i].path.clone()));
        }

        let mut app = Self {
            controller,
            params,
            slots,
            cursor: 2, // Start focused on NAM Amp
            grid_cols: 6,
            focus: FocusPane::Grid,
            inspector_idx: 0,
            zoom: ZoomLevel::Auto,
            scroll_state: ScrollViewState::default(),
            dragging_from: None,
            drag_hover: None,
            dragging_knob: None,
            dragging_param: None,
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
            audio_cursor: 0,
            drivers,
            selected_driver: "auto".to_string(),
            input_devices,
            output_devices,
            selected_input_device: None,
            selected_output_device: None,
            buffer_frames: 64,
            input_channel: 0,
            output_pair: 0,
            bundled_models,
            bundled_irs,
            active_model_idx,
            active_ir_idx,
            preset_idx: 0,
            status: LiveRigStatus::default(),
            peak_smoothed: 0.0,
            cpu_smoothed: 0.0,
            cpu_peak_hold: 0.0,
            busy_audio: false,
            last_error: None,
            toast: None,
            should_quit: false,
            params_dirty: false,
            pedals_dirty: true,
        };
        app.sync_pedals_to_engine();
        app.pedals_dirty = false;
        app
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
        self.active_model_idx
            .and_then(|i| self.bundled_models.get(i))
            .map_or_else(|| "Direct (No Amp)".to_string(), |a| a.label.clone())
    }

    pub fn active_ir_label(&self) -> String {
        self.active_ir_idx
            .and_then(|i| self.bundled_irs.get(i))
            .map_or_else(|| "Safety LP".to_string(), |a| a.label.clone())
    }

    pub const fn selected_block(&self) -> Option<&GridBlock> {
        self.slots[self.cursor].as_ref()
    }

    /// Returns the filtered and sorted list of pedals for the Add Pedal picker.
    pub fn filtered_pedals(&self) -> Vec<&'static PedalDef> {
        let query = self.add_pedal_filter.trim().to_ascii_lowercase();
        let mut list: Vec<&'static PedalDef> = PEDAL_CATALOG
            .iter()
            .filter(|p| self.add_pedal_category.matches(p.category))
            .filter(|p| {
                if query.is_empty() {
                    return true;
                }
                p.name.to_ascii_lowercase().contains(&query)
                    || p.brand.to_ascii_lowercase().contains(&query)
                    || p.model_code.to_ascii_lowercase().contains(&query)
                    || p.category.label().to_ascii_lowercase().contains(&query)
            })
            .collect();

        match self.add_pedal_sort {
            PedalSortMode::Category => list.sort_by(|a, b| {
                (a.category as u8)
                    .cmp(&(b.category as u8))
                    .then_with(|| a.name.cmp(b.name))
            }),
            PedalSortMode::Name => list.sort_by(|a, b| a.name.cmp(b.name)),
            PedalSortMode::Brand => {
                list.sort_by(|a, b| a.brand.cmp(b.brand).then_with(|| a.name.cmp(b.name)));
            }
        }
        list
    }

    pub fn open_add_pedal_modal(&mut self) {
        self.add_pedal_filter.clear();
        self.add_pedal_cursor = 0;
        self.modal = ModalOverlay::AddPedal;
    }

    pub fn sync_pedals_to_engine(&mut self) {
        let amp_idx = self
            .slots
            .iter()
            .position(|b| matches!(b, Some(GridBlock::NamAmp)))
            .unwrap_or(GRID_SLOTS);

        let mut specs = Vec::new();
        for (idx, cell) in self.slots.iter_mut().enumerate() {
            if let Some(GridBlock::Pedal(slot)) = cell {
                slot.position = if idx < amp_idx {
                    PedalPosition::Pre
                } else {
                    PedalPosition::Post
                };
                if slot.enabled {
                    specs.push(slot.to_engine_spec());
                }
            }
        }
        self.controller.set_pedals(specs);
    }

    pub fn start_audio(&mut self) {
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

    pub fn tick(&mut self) {
        for ev in self.controller.drain_events() {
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
                WorkerEvent::ModelLoaded(result) | WorkerEvent::IrLoaded(result) => {
                    if let Err(err) = result {
                        self.last_error = Some(err);
                    }
                }
                WorkerEvent::PedalsUpdated(Err(err)) => self.last_error = Some(err),
                WorkerEvent::PedalsUpdated(Ok(())) => {}
            }
        }

        self.status = self.controller.status();
        let peak = self.status.input_peak;
        self.peak_smoothed = if peak >= self.peak_smoothed {
            peak
        } else {
            (self.peak_smoothed * 0.85).max(peak)
        };
        let cpu = self.status.dsp_cpu_percent;
        self.cpu_smoothed = if self.status.running {
            self.cpu_smoothed * 0.75 + cpu * 0.25
        } else {
            0.0
        };
        let cpu_pk = self.status.dsp_cpu_peak_percent;
        self.cpu_peak_hold = if !self.status.running {
            0.0
        } else if cpu_pk >= self.cpu_peak_hold {
            cpu_pk
        } else {
            (self.cpu_peak_hold * 0.96).max(cpu_pk)
        };

        if let Some((_, when)) = self.toast
            && when.elapsed() >= Duration::from_secs(4)
        {
            self.toast = None;
        }

        if self.params_dirty {
            self.controller.set_params(self.params);
            self.params_dirty = false;
        }
        if self.pedals_dirty {
            self.sync_pedals_to_engine();
            self.pedals_dirty = false;
        }
    }

    pub const fn move_or_swap_slot(&mut self, from: usize, to: usize) {
        if from == to || from >= GRID_SLOTS || to >= GRID_SLOTS {
            return;
        }
        self.slots.swap(from, to);
        self.cursor = to;
        self.inspector_idx = 0;
        self.pedals_dirty = true;
    }

    pub fn toggle_slot_bypass(&mut self, slot_idx: usize) {
        match &mut self.slots[slot_idx] {
            Some(GridBlock::Gate) => {
                let off = self.params.input_gate_db <= INPUT_GATE_OFF_DB;
                self.params.input_gate_db = if off { -56.0 } else { INPUT_GATE_MIN_DB };
                self.params_dirty = true;
            }
            Some(GridBlock::NamAmp) => {
                self.params.nam_enabled = !self.params.nam_enabled;
                self.params_dirty = true;
            }
            Some(GridBlock::CabIr) => {
                self.params.cab_enabled = !self.params.cab_enabled;
                self.params_dirty = true;
            }
            Some(GridBlock::Pedal(p)) => {
                p.enabled = !p.enabled;
                self.pedals_dirty = true;
            }
            None => {}
        }
    }

    pub fn delete_selected_pedal(&mut self) {
        if matches!(self.slots[self.cursor], Some(GridBlock::Pedal(_))) {
            self.slots[self.cursor] = None;
            self.pedals_dirty = true;
            self.set_toast("Removed pedal");
        }
    }

    pub fn insert_pedal_at_cursor(&mut self, kind: &str) {
        let target = if self.slots[self.cursor].is_none() {
            Some(self.cursor)
        } else {
            self.slots.iter().position(Option::is_none)
        };
        let Some(idx) = target else {
            self.set_toast("Grid is full (32/32 blocks)");
            return;
        };
        self.slots[idx] = Some(GridBlock::Pedal(PedalSlot::new(kind, PedalPosition::Pre)));
        self.cursor = idx;
        self.inspector_idx = 0;
        self.pedals_dirty = true;
        self.set_toast(format!("Added {}", find_pedal_def(kind).name));
    }

    pub fn cycle_quick_rig(&mut self) {
        self.preset_idx = (self.preset_idx + 1) % 3;
        let (name, model_stem, ir_stem, pre, post): (&str, &str, &str, &[&str], &[&str]) =
            match self.preset_idx {
                0 => (
                    "5153 Modern High-Gain",
                    "5153",
                    "mesa",
                    &["ts808"],
                    &["delay", "reverb"],
                ),
                1 => (
                    "JCM800 Classic Crunch",
                    "jcm",
                    "celestion",
                    &["klon"],
                    &["reverb"],
                ),
                _ => (
                    "Deluxe Clean + Chorus",
                    "deluxe-a2",
                    "eminence",
                    &["comp"],
                    &["chorus", "reverb"],
                ),
            };
        if let Some(idx) = self.bundled_models.iter().position(|a| {
            a.path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s == model_stem)
        }) {
            self.active_model_idx = Some(idx);
            self.controller
                .load_model(Some(self.bundled_models[idx].path.clone()));
        }
        if let Some(idx) = self.bundled_irs.iter().position(|a| {
            a.path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s == ir_stem)
        }) {
            self.active_ir_idx = Some(idx);
            self.controller
                .load_ir(Some(self.bundled_irs[idx].path.clone()));
        }
        self.slots = Default::default();
        let mut idx = 0usize;
        self.slots[idx] = Some(GridBlock::Gate);
        idx += 1;
        for &k in pre {
            self.slots[idx] = Some(GridBlock::Pedal(PedalSlot::new(k, PedalPosition::Pre)));
            idx += 1;
        }
        self.slots[idx] = Some(GridBlock::NamAmp);
        idx += 1;
        self.slots[idx] = Some(GridBlock::CabIr);
        idx += 1;
        for &k in post {
            self.slots[idx] = Some(GridBlock::Pedal(PedalSlot::new(k, PedalPosition::Post)));
            idx += 1;
        }
        self.cursor = 2;
        self.inspector_idx = 0;
        self.pedals_dirty = true;
        self.set_toast(format!("Loaded rig: {name}"));
    }

    pub fn inspector_param_count(&self) -> usize {
        match self.selected_block() {
            Some(GridBlock::Gate) => 4,
            Some(GridBlock::NamAmp) => 9,
            Some(GridBlock::CabIr) => 2,
            Some(GridBlock::Pedal(slot)) => find_pedal_def(&slot.kind).knobs.len() + 1,
            None => 0,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Flat parameter dispatch for Gate, NAM Amp, Cab IR, and 14 Stompbox pedals"
    )]
    pub fn adjust_slot_param(
        &mut self,
        slot_idx: usize,
        param_idx: usize,
        delta: f64,
        set_norm: Option<f64>,
    ) {
        match self.slots[slot_idx].clone() {
            Some(GridBlock::Gate) => match param_idx {
                0 => {
                    let v = set_norm.map_or_else(
                        || f64::from(self.params.trim_db) + delta * 1.0,
                        |n| -24.0 + n * 48.0,
                    );
                    self.params.trim_db = v.clamp(-24.0, 24.0) as f32;
                    self.params_dirty = true;
                }
                1 => {
                    let min = f64::from(INPUT_GATE_MIN_DB);
                    let max = f64::from(INPUT_GATE_MAX_DB);
                    let v = set_norm.map_or_else(
                        || f64::from(self.params.input_gate_db) + delta * 2.0,
                        |n| min + n * (max - min),
                    );
                    self.params.input_gate_db = v.clamp(min, max) as f32;
                    self.params_dirty = true;
                }
                2 => {
                    let max_ch = u32::from(self.status.input_channels.max(2));
                    let next = if delta >= 0.0 {
                        (self.input_channel + 1) % max_ch
                    } else {
                        (self.input_channel + max_ch - 1) % max_ch
                    };
                    self.input_channel = next;
                    self.controller.set_input_channel(next);
                }
                3 => {
                    let pairs = u32::from((self.status.output_channels / 2).max(1));
                    let next = if delta >= 0.0 {
                        (self.output_pair + 1) % pairs
                    } else {
                        (self.output_pair + pairs - 1) % pairs
                    };
                    self.output_pair = next;
                    self.controller.set_output_pair(next);
                }
                _ => {}
            },
            Some(GridBlock::NamAmp) => match param_idx {
                0 => self.cycle_model(delta >= 0.0),
                1 => {
                    let v = set_norm.map_or_else(
                        || f64::from(self.params.input_db) + delta * 1.0,
                        |n| -24.0 + n * 48.0,
                    );
                    self.params.input_db = v.clamp(-24.0, 24.0) as f32;
                    self.params_dirty = true;
                }
                2 => {
                    let v = set_norm.map_or_else(
                        || f64::from(self.params.output_db) + delta * 1.0,
                        |n| -24.0 + n * 48.0,
                    );
                    self.params.output_db = v.clamp(-24.0, 24.0) as f32;
                    self.params_dirty = true;
                }
                3 => {
                    let v = set_norm.map_or_else(
                        || f64::from(self.params.gate_threshold_db) + delta * 2.0,
                        |n| -100.0 + n * 80.0,
                    );
                    self.params.gate_threshold_db = v.clamp(-100.0, -20.0) as f32;
                    self.params_dirty = true;
                }
                4 => {
                    self.params.normalize = !self.params.normalize;
                    self.params_dirty = true;
                }
                5 => {
                    self.params.eq_enabled = !self.params.eq_enabled;
                    self.params_dirty = true;
                }
                6 => {
                    let v = set_norm
                        .map_or_else(|| f64::from(self.params.bass) + delta * 4.0, |n| n * 100.0);
                    self.params.bass = v.clamp(0.0, 100.0) as f32;
                    self.params_dirty = true;
                }
                7 => {
                    let v = set_norm
                        .map_or_else(|| f64::from(self.params.mid) + delta * 4.0, |n| n * 100.0);
                    self.params.mid = v.clamp(0.0, 100.0) as f32;
                    self.params_dirty = true;
                }
                8 => {
                    let v = set_norm.map_or_else(
                        || f64::from(self.params.treble) + delta * 4.0,
                        |n| n * 100.0,
                    );
                    self.params.treble = v.clamp(0.0, 100.0) as f32;
                    self.params_dirty = true;
                }
                _ => {}
            },
            Some(GridBlock::CabIr) => match param_idx {
                0 => self.cycle_ir(delta >= 0.0),
                1 => {
                    self.params.cab_enabled = !self.params.cab_enabled;
                    self.params_dirty = true;
                }
                _ => {}
            },
            Some(GridBlock::Pedal(ref slot)) => {
                let def = find_pedal_def(&slot.kind);
                if param_idx == 0 {
                    if let Some(GridBlock::Pedal(p)) = &mut self.slots[slot_idx] {
                        p.enabled = !p.enabled;
                        self.pedals_dirty = true;
                    }
                } else if let Some(knob) = def.knobs.get(param_idx - 1)
                    && let Some(GridBlock::Pedal(p)) = &mut self.slots[slot_idx]
                {
                    let cur = p
                        .params
                        .get(knob.key)
                        .copied()
                        .unwrap_or(knob.default_value);
                    let span = knob.max - knob.min;
                    let next = set_norm.map_or_else(
                        || cur + delta * (span * 0.04).max(1.0),
                        |n| knob.min + n * span,
                    );
                    p.params
                        .insert(knob.key.to_string(), next.clamp(knob.min, knob.max));
                    self.pedals_dirty = true;
                }
            }
            None => {}
        }
    }

    fn cycle_model(&mut self, forward: bool) {
        if self.bundled_models.is_empty() {
            return;
        }
        let len = self.bundled_models.len();
        let next = match self.active_model_idx {
            None => Some(0),
            Some(i) if forward && i + 1 < len => Some(i + 1),
            Some(_) if forward => None,
            Some(0) => None,
            Some(i) => Some(i - 1),
        };
        self.active_model_idx = next;
        let path: Option<PathBuf> = next.map(|i| self.bundled_models[i].path.clone());
        self.controller.load_model(path);
    }

    fn cycle_ir(&mut self, forward: bool) {
        if self.bundled_irs.is_empty() {
            return;
        }
        let len = self.bundled_irs.len();
        let next = match self.active_ir_idx {
            None => Some(0),
            Some(i) if forward && i + 1 < len => Some(i + 1),
            Some(_) if forward => None,
            Some(0) => None,
            Some(i) => Some(i - 1),
        };
        self.active_ir_idx = next;
        let path: Option<PathBuf> = next.map(|i| self.bundled_irs[i].path.clone());
        self.controller.load_ir(path);
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        match self.modal {
            ModalOverlay::AddPedal => self.handle_add_pedal_key(key),
            ModalOverlay::AudioSettings => self.handle_audio_modal_key(key),
            ModalOverlay::None => self.handle_main_key(key),
        }
    }

    fn handle_add_pedal_key(&mut self, key: KeyEvent) {
        let filtered = self.filtered_pedals();
        let count = filtered.len();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        match key.code {
            KeyCode::Esc => self.modal = ModalOverlay::None,
            KeyCode::Tab | KeyCode::Right => {
                self.add_pedal_category = self.add_pedal_category.next();
                self.add_pedal_cursor = 0;
            }
            KeyCode::BackTab | KeyCode::Left => {
                self.add_pedal_category = self.add_pedal_category.prev();
                self.add_pedal_cursor = 0;
            }
            KeyCode::Char('s') if ctrl => {
                self.add_pedal_sort = self.add_pedal_sort.next();
                self.add_pedal_cursor = 0;
            }
            KeyCode::Char('u') if ctrl => {
                self.add_pedal_filter.clear();
                self.add_pedal_cursor = 0;
            }
            KeyCode::Up if count > 0 => {
                self.add_pedal_cursor = (self.add_pedal_cursor + count - 1) % count;
            }
            KeyCode::Down if count > 0 => {
                self.add_pedal_cursor = (self.add_pedal_cursor + 1) % count;
            }
            KeyCode::Enter => {
                if let Some(def) = filtered.get(self.add_pedal_cursor) {
                    self.insert_pedal_at_cursor(def.kind);
                    self.modal = ModalOverlay::None;
                }
            }
            KeyCode::Backspace => {
                self.add_pedal_filter.pop();
                self.add_pedal_cursor = 0;
            }
            KeyCode::Char(ch) if !ctrl && !ch.is_control() => {
                self.add_pedal_filter.push(ch);
                self.add_pedal_cursor = 0;
            }
            _ => {}
        }
    }

    fn handle_audio_modal_key(&mut self, key: KeyEvent) {
        let rows = 4usize; // Driver, In Dev, Out Dev, Buffer
        match key.code {
            KeyCode::Esc | KeyCode::F(2) | KeyCode::Char('q') => self.modal = ModalOverlay::None,
            KeyCode::Up | KeyCode::Char('k') => {
                self.audio_cursor = (self.audio_cursor + rows - 1) % rows;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.audio_cursor = (self.audio_cursor + 1) % rows;
            }
            KeyCode::Left | KeyCode::Char('h') => self.adjust_audio_setting(false),
            KeyCode::Right | KeyCode::Char('l' | ' ') | KeyCode::Enter => {
                self.adjust_audio_setting(true);
            }
            KeyCode::Char('r') => {
                self.refresh_devices();
                self.set_toast("Refreshed audio devices");
            }
            _ => {}
        }
    }

    fn adjust_audio_setting(&mut self, forward: bool) {
        let mut reopen = false;
        match self.audio_cursor {
            0 => {
                let mut opts: Vec<String> = vec!["auto".to_string()];
                opts.extend(self.drivers.iter().map(|d| d.id.clone()));
                let cur = opts
                    .iter()
                    .position(|d| d == &self.selected_driver)
                    .unwrap_or(0);
                let next = if forward {
                    (cur + 1) % opts.len()
                } else {
                    (cur + opts.len() - 1) % opts.len()
                };
                self.selected_driver.clone_from(&opts[next]);
                reopen = true;
            }
            1 => {
                let mut opts: Vec<Option<String>> = vec![None];
                opts.extend(self.input_devices.iter().cloned().map(Some));
                let cur = opts
                    .iter()
                    .position(|d| d == &self.selected_input_device)
                    .unwrap_or(0);
                let next = if forward {
                    (cur + 1) % opts.len()
                } else {
                    (cur + opts.len() - 1) % opts.len()
                };
                self.selected_input_device.clone_from(&opts[next]);
                reopen = true;
            }
            2 => {
                let mut opts: Vec<Option<String>> = vec![None];
                opts.extend(self.output_devices.iter().cloned().map(Some));
                let cur = opts
                    .iter()
                    .position(|d| d == &self.selected_output_device)
                    .unwrap_or(0);
                let next = if forward {
                    (cur + 1) % opts.len()
                } else {
                    (cur + opts.len() - 1) % opts.len()
                };
                self.selected_output_device.clone_from(&opts[next]);
                reopen = true;
            }
            3 => {
                let cur = BUFFER_SIZES
                    .iter()
                    .position(|&s| s == self.buffer_frames)
                    .unwrap_or(3);
                let next = if forward {
                    (cur + 1) % BUFFER_SIZES.len()
                } else {
                    (cur + BUFFER_SIZES.len() - 1) % BUFFER_SIZES.len()
                };
                self.buffer_frames = BUFFER_SIZES[next];
                reopen = true;
            }
            _ => {}
        }
        if reopen && self.status.running {
            self.start_audio();
        }
    }

    fn handle_main_key(&mut self, key: KeyEvent) {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let cols = self.grid_cols.max(1);

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Tab => {
                self.focus = match self.focus {
                    FocusPane::Grid => FocusPane::Inspector,
                    FocusPane::Inspector => FocusPane::Grid,
                };
            }
            KeyCode::Char('s') => {
                if !self.busy_audio {
                    if self.status.running {
                        self.stop_audio();
                    } else {
                        self.start_audio();
                    }
                }
            }
            KeyCode::Char('m') if self.status.running => {
                self.controller.set_output_open(!self.status.output_open);
            }
            KeyCode::F(2) => {
                self.refresh_devices();
                self.modal = ModalOverlay::AudioSettings;
            }
            KeyCode::Char('a') => self.open_add_pedal_modal(),
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace => {
                self.delete_selected_pedal();
            }
            KeyCode::Char('p') => self.cycle_quick_rig(),
            KeyCode::Char('+' | '=') => self.zoom = self.zoom.zoom_in(),
            KeyCode::Char('-') => self.zoom = self.zoom.zoom_out(),
            KeyCode::Char('0') => {
                self.zoom = ZoomLevel::Auto;
                self.scroll_state.scroll_to_top();
            }
            KeyCode::Char('[') => {
                self.params.volume = (self.params.volume - 0.05).clamp(0.0, 1.0);
                self.params_dirty = true;
            }
            KeyCode::Char(']') => {
                self.params.volume = (self.params.volume + 0.05).clamp(0.0, 1.0);
                self.params_dirty = true;
            }
            KeyCode::Char(' ') => {
                if self.focus == FocusPane::Grid {
                    self.toggle_slot_bypass(self.cursor);
                } else {
                    self.adjust_slot_param(self.cursor, self.inspector_idx, 1.0, None);
                }
            }
            KeyCode::Enter if self.focus == FocusPane::Grid => {
                if self.selected_block().is_none() {
                    self.open_add_pedal_modal();
                } else {
                    self.focus = FocusPane::Inspector;
                }
            }
            KeyCode::Up if alt => self.scroll_state.scroll_up(),
            KeyCode::Down if alt => self.scroll_state.scroll_down(),
            KeyCode::Left | KeyCode::Char('h' | 'H') => {
                if self.focus == FocusPane::Grid {
                    let next = self.cursor.saturating_sub(1);
                    if shift || matches!(key.code, KeyCode::Char('H')) {
                        self.move_or_swap_slot(self.cursor, next);
                    } else {
                        self.cursor = next;
                        self.inspector_idx = 0;
                    }
                } else {
                    self.adjust_slot_param(self.cursor, self.inspector_idx, -1.0, None);
                }
            }
            KeyCode::Right | KeyCode::Char('l' | 'L') => {
                if self.focus == FocusPane::Grid {
                    let next = (self.cursor + 1).min(GRID_SLOTS - 1);
                    if shift || matches!(key.code, KeyCode::Char('L')) {
                        self.move_or_swap_slot(self.cursor, next);
                    } else {
                        self.cursor = next;
                        self.inspector_idx = 0;
                    }
                } else {
                    self.adjust_slot_param(self.cursor, self.inspector_idx, 1.0, None);
                }
            }
            KeyCode::Up | KeyCode::Char('k' | 'K') => {
                if self.focus == FocusPane::Grid {
                    let next = self.cursor.saturating_sub(cols);
                    if shift || matches!(key.code, KeyCode::Char('K')) {
                        self.move_or_swap_slot(self.cursor, next);
                    } else {
                        self.cursor = next;
                        self.inspector_idx = 0;
                    }
                } else {
                    let n = self.inspector_param_count().max(1);
                    self.inspector_idx = (self.inspector_idx + n - 1) % n;
                }
            }
            KeyCode::Down | KeyCode::Char('j' | 'J') => {
                if self.focus == FocusPane::Grid {
                    let next = (self.cursor + cols).min(GRID_SLOTS - 1);
                    if shift || matches!(key.code, KeyCode::Char('J')) {
                        self.move_or_swap_slot(self.cursor, next);
                    } else {
                        self.cursor = next;
                        self.inspector_idx = 0;
                    }
                } else {
                    let n = self.inspector_param_count().max(1);
                    self.inspector_idx = (self.inspector_idx + 1) % n;
                }
            }
            _ => {}
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Mouse hit-testing for header buttons, direct faceplate knobs, grid DnD, ScrollView, and inspector sliders"
    )]
    pub fn handle_mouse(&mut self, ev: MouseEvent) {
        let x = ev.column;
        let y = ev.row;

        if self.modal != ModalOverlay::None {
            self.handle_modal_mouse(ev, x, y);
            return;
        }

        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if rect_contains(self.hits.btn_power, x, y) && !self.busy_audio {
                    if self.status.running {
                        self.stop_audio();
                    } else {
                        self.start_audio();
                    }
                    return;
                }
                if rect_contains(self.hits.btn_mute, x, y) && self.status.running {
                    self.controller.set_output_open(!self.status.output_open);
                    return;
                }
                if rect_contains(self.hits.btn_audio, x, y) {
                    self.refresh_devices();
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
                    self.open_add_pedal_modal();
                    return;
                }

                // Direct faceplate knob hit-test (drag vertically to turn knob right on the grid!)
                if let Some(kh) = self
                    .knob_hits
                    .iter()
                    .find(|h| rect_contains(h.rect, x, y))
                    .copied()
                {
                    self.cursor = kh.slot_idx;
                    self.inspector_idx = kh.param_idx;
                    self.focus = FocusPane::Grid;
                    self.dragging_knob = Some((kh.slot_idx, kh.param_idx, y));
                    return;
                }

                // Grid cell hit-test (select, double-click bypass/add, or begin drag-and-drop)
                if let Some(hit) = self
                    .cell_hits
                    .iter()
                    .find(|h| rect_contains(h.rect, x, y))
                    .copied()
                {
                    self.focus = FocusPane::Grid;
                    let is_double = self.last_click.is_some_and(|(pos, when)| {
                        pos == hit.slot_idx && when.elapsed() < Duration::from_millis(380)
                    });
                    self.last_click = Some((hit.slot_idx, Instant::now()));
                    self.cursor = hit.slot_idx;
                    self.inspector_idx = 0;

                    if self.slots[hit.slot_idx].is_some() {
                        if is_double {
                            self.toggle_slot_bypass(hit.slot_idx);
                        } else {
                            self.dragging_from = Some(hit.slot_idx);
                            self.drag_hover = Some(hit.slot_idx);
                        }
                    } else if is_double {
                        self.open_add_pedal_modal();
                    }
                    return;
                }

                // Bottom inspector parameter bar hit-test
                if let Some(ph) = self
                    .param_hits
                    .iter()
                    .find(|h| rect_contains(h.bar_rect, x, y))
                    .copied()
                {
                    self.focus = FocusPane::Inspector;
                    self.inspector_idx = ph.index;
                    self.dragging_param = Some(ph.index);
                    let norm = norm_from_rect(ph.bar_rect, x);
                    self.adjust_slot_param(self.cursor, ph.index, 1.0, Some(norm));
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((slot_idx, param_idx, last_y)) = self.dragging_knob {
                    let dy = i32::from(last_y) - i32::from(y);
                    if dy != 0 {
                        self.adjust_slot_param(slot_idx, param_idx, f64::from(dy) * 1.5, None);
                        self.dragging_knob = Some((slot_idx, param_idx, y));
                    }
                    return;
                }
                if self.dragging_from.is_some()
                    && let Some(hit) = self.cell_hits.iter().find(|h| rect_contains(h.rect, x, y))
                {
                    self.drag_hover = Some(hit.slot_idx);
                }
                if let Some(p_idx) = self.dragging_param
                    && let Some(ph) = self.param_hits.iter().find(|h| h.index == p_idx).copied()
                {
                    let norm = norm_from_rect(ph.bar_rect, x);
                    self.adjust_slot_param(self.cursor, p_idx, 1.0, Some(norm));
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.dragging_knob = None;
                self.dragging_param = None;
                if let (Some(from), Some(to)) = (self.dragging_from.take(), self.drag_hover.take())
                    && from != to
                {
                    self.move_or_swap_slot(from, to);
                    self.set_toast(format!("Moved block #{} -> #{}", from + 1, to + 1));
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if let Some(hit) = self
                    .cell_hits
                    .iter()
                    .find(|h| rect_contains(h.rect, x, y))
                    .copied()
                {
                    self.cursor = hit.slot_idx;
                    self.toggle_slot_bypass(hit.slot_idx);
                }
            }
            MouseEventKind::ScrollUp => {
                if ev.modifiers.contains(KeyModifiers::CONTROL) {
                    self.zoom = self.zoom.zoom_in();
                } else if let Some(kh) = self
                    .knob_hits
                    .iter()
                    .find(|h| rect_contains(h.rect, x, y))
                    .copied()
                {
                    self.cursor = kh.slot_idx;
                    self.inspector_idx = kh.param_idx;
                    self.adjust_slot_param(kh.slot_idx, kh.param_idx, 1.0, None);
                } else if rect_contains(self.hits.inspector_area, x, y) {
                    self.adjust_slot_param(self.cursor, self.inspector_idx, 1.0, None);
                } else {
                    self.scroll_state.scroll_up();
                    self.scroll_state.scroll_up();
                }
            }
            MouseEventKind::ScrollDown => {
                if ev.modifiers.contains(KeyModifiers::CONTROL) {
                    self.zoom = self.zoom.zoom_out();
                } else if let Some(kh) = self
                    .knob_hits
                    .iter()
                    .find(|h| rect_contains(h.rect, x, y))
                    .copied()
                {
                    self.cursor = kh.slot_idx;
                    self.inspector_idx = kh.param_idx;
                    self.adjust_slot_param(kh.slot_idx, kh.param_idx, -1.0, None);
                } else if rect_contains(self.hits.inspector_area, x, y) {
                    self.adjust_slot_param(self.cursor, self.inspector_idx, -1.0, None);
                } else {
                    self.scroll_state.scroll_down();
                    self.scroll_state.scroll_down();
                }
            }
            _ => {}
        }
    }

    fn handle_modal_mouse(&mut self, ev: MouseEvent, x: u16, y: u16) {
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if !rect_contains(self.modal_area, x, y) {
                    self.modal = ModalOverlay::None;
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
                            let filtered = self.filtered_pedals();
                            if let Some(def) = filtered.get(idx) {
                                self.add_pedal_cursor = idx;
                                self.insert_pedal_at_cursor(def.kind);
                                self.modal = ModalOverlay::None;
                            }
                        }
                        ModalOverlay::AudioSettings => {
                            self.audio_cursor = idx;
                            self.adjust_audio_setting(true);
                        }
                        ModalOverlay::None => {}
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if self.modal == ModalOverlay::AudioSettings
                    && let Some(&(idx, _)) = self
                        .modal_row_hits
                        .iter()
                        .find(|(_, r)| rect_contains(*r, x, y))
                {
                    self.audio_cursor = idx;
                    self.adjust_audio_setting(false);
                } else {
                    self.modal = ModalOverlay::None;
                }
            }
            MouseEventKind::ScrollUp => match self.modal {
                ModalOverlay::AddPedal => {
                    let n = self.filtered_pedals().len();
                    if n > 0 {
                        self.add_pedal_cursor = (self.add_pedal_cursor + n - 1) % n;
                    }
                }
                ModalOverlay::AudioSettings => {
                    if let Some(&(idx, _)) = self
                        .modal_row_hits
                        .iter()
                        .find(|(_, r)| rect_contains(*r, x, y))
                    {
                        self.audio_cursor = idx;
                        self.adjust_audio_setting(true);
                    }
                }
                ModalOverlay::None => {}
            },
            MouseEventKind::ScrollDown => match self.modal {
                ModalOverlay::AddPedal => {
                    let n = self.filtered_pedals().len();
                    if n > 0 {
                        self.add_pedal_cursor = (self.add_pedal_cursor + 1) % n;
                    }
                }
                ModalOverlay::AudioSettings => {
                    if let Some(&(idx, _)) = self
                        .modal_row_hits
                        .iter()
                        .find(|(_, r)| rect_contains(*r, x, y))
                    {
                        self.audio_cursor = idx;
                        self.adjust_audio_setting(false);
                    }
                }
                ModalOverlay::None => {}
            },
            _ => {}
        }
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
        assert_eq!(ZoomLevel::Compact.zoom_out(), ZoomLevel::Compact);
        assert_eq!(ZoomLevel::Compact.zoom_in(), ZoomLevel::Normal);
        assert_eq!(ZoomLevel::Auto.zoom_in(), ZoomLevel::Large);
        assert_eq!(ZoomLevel::Large.zoom_in(), ZoomLevel::ExtraLarge);
        assert_eq!(ZoomLevel::ExtraLarge.zoom_in(), ZoomLevel::ExtraLarge);
        assert_eq!(ZoomLevel::ExtraLarge.zoom_out(), ZoomLevel::Large);
    }

    #[test]
    fn zoom_auto_cell_size_adapts_to_viewport() {
        assert_eq!(ZoomLevel::Auto.cell_size(Rect::new(0, 0, 100, 24)), (17, 6));
        assert_eq!(ZoomLevel::Auto.cell_size(Rect::new(0, 0, 120, 24)), (21, 6));
        assert_eq!(ZoomLevel::Auto.cell_size(Rect::new(0, 0, 160, 32)), (26, 7));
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
}
