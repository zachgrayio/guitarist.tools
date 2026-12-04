//! Unified Quad Cortex / NeuralDSP-style signal-chain grid application.
//!
//! All blocks (Input Gate, Pedals, NAM Amp, Speaker Cab) live in ONE clean drag-and-drop chain.
//! Pedals placed before the NAM Amp automatically run Pre-Amp; pedals placed after automatically
//! run Post-Amp (FX Loop). Clicking any tile opens its controls in the bottom parameter deck.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Margin, RichText, ScrollArea, Sense, Stroke, Ui,
    Vec2, ViewportCommand,
};
use rig_core::devices::list_audio_devices;
use rig_core::rig::chain::RigParams;
use rig_core::rig::engine::{
    LiveRigDriverOption, LiveRigStartConfig, LiveRigStatus, list_live_rig_drivers,
};
use rig_core::rig::gate::{INPUT_GATE_MAX_DB, INPUT_GATE_MIN_DB, INPUT_GATE_OFF_DB};

use crate::catalog::{
    DiscoveredAsset, PEDAL_CATALOG, PedalCategory, PedalPosition, PedalSlot, RigPresetFile,
    discover_bundled_assets, find_pedal_def,
};
use crate::widgets::{
    ACCENT_AMBER, ACCENT_CYAN, ACCENT_GREEN, ACCENT_RED, BG_CANVAS, BG_ELEVATED, BG_SURFACE,
    BORDER_DIM, KnobStyle, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, TileIcon, TileSpec,
    cortex_empty_slot, cortex_endpoint_node, cortex_grid_tile, cortex_wire, input_meter_bar,
    led_dot, paint_grid_backdrop, rotary_knob, toggle_pill,
};
use crate::worker::{RigController, WorkerEvent};

const BUFFER_SIZES: &[u32] = &[8, 16, 32, 64, 128, 256];
const GATE_NODE_ID: u64 = 1;
const AMP_NODE_ID: u64 = 2;
const CAB_NODE_ID: u64 = 3;
const FIRST_PEDAL_ID: u64 = 10;

#[derive(Debug, Clone)]
enum ChainBlock {
    Gate,
    NamAmp,
    CabIr,
    Pedal(PedalSlot),
}

impl ChainBlock {
    const fn id(&self) -> u64 {
        match self {
            Self::Gate => GATE_NODE_ID,
            Self::NamAmp => AMP_NODE_ID,
            Self::CabIr => CAB_NODE_ID,
            Self::Pedal(p) => p.id,
        }
    }
}

enum GridAction {
    Select(u64),
    ToggleBypass(u64),
    MoveRelative {
        dragged_id: u64,
        target_id: u64,
        after: bool,
    },
    StepOrder {
        id: u64,
        delta: isize,
    },
    RemovePedal(u64),
    OpenAddAt(usize),
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent UI modal visibility, screenshot state, and dirty-sync flags on eframe App"
)]
pub struct RigApp {
    controller: RigController,
    params: RigParams,
    chain: Vec<ChainBlock>,
    next_pedal_id: u64,
    selected_id: u64,
    preset_name: String,

    // Audio routing
    drivers: Vec<LiveRigDriverOption>,
    selected_driver: String,
    input_devices: Vec<String>,
    output_devices: Vec<String>,
    selected_input_device: Option<String>,
    selected_output_device: Option<String>,
    buffer_frames: u32,
    input_channel: u32,
    output_pair: u32,

    // Bundled & active NAM/IR assets
    bundled_models: Vec<DiscoveredAsset>,
    bundled_irs: Vec<DiscoveredAsset>,
    active_model_path: Option<PathBuf>,
    active_ir_path: Option<PathBuf>,

    // Live telemetry & UI state
    status: LiveRigStatus,
    peak_smoothed: f32,
    last_error: Option<String>,
    toast: Option<(String, Instant)>,
    busy_audio: bool,
    show_audio_settings: bool,
    show_add_pedal: bool,
    insert_index: usize,
    params_dirty: bool,
    pedals_dirty: bool,

    // Optional automated framebuffer capture for visual inspection
    screenshot_path: Option<PathBuf>,
    screenshot_frames: u32,
    screenshot_requested: bool,
}

impl RigApp {
    pub fn new(screenshot_path: Option<PathBuf>) -> Self {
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

        let params = RigParams::default();
        controller.set_params(params);
        if let Some(ref m) = default_model {
            controller.load_model(Some(m.clone()));
        }
        if let Some(ref ir) = default_ir {
            controller.load_ir(Some(ir.clone()));
        }

        let mut app = Self {
            controller,
            params,
            chain,
            next_pedal_id: FIRST_PEDAL_ID + 3,
            selected_id: AMP_NODE_ID,
            preset_name: "5153 Modern High-Gain".to_string(),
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
            active_model_path: default_model,
            active_ir_path: default_ir,
            status: LiveRigStatus::default(),
            peak_smoothed: 0.0,
            last_error: None,
            toast: None,
            busy_audio: false,
            show_audio_settings: false,
            show_add_pedal: false,
            insert_index: 2,
            params_dirty: false,
            pedals_dirty: true,
            screenshot_path,
            screenshot_frames: 0,
            screenshot_requested: false,
        };
        app.sync_pedals_to_engine();
        app.pedals_dirty = false;
        app
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn refresh_devices(&mut self) {
        self.drivers = list_live_rig_drivers();
        let (ins, outs) = list_audio_devices();
        self.input_devices = ins;
        self.output_devices = outs;
    }

    fn active_model_label(&self) -> String {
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

    fn active_ir_label(&self) -> String {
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

    /// Recomputes each pedal's Pre/Post position from its index relative to `NamAmp`, then syncs.
    fn sync_pedals_to_engine(&mut self) {
        let amp_idx = self
            .chain
            .iter()
            .position(|b| matches!(b, ChainBlock::NamAmp))
            .unwrap_or(self.chain.len());

        let mut specs = Vec::new();
        for (idx, block) in self.chain.iter_mut().enumerate() {
            if let ChainBlock::Pedal(slot) = block {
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

    fn start_audio(&mut self) {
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

    fn stop_audio(&mut self) {
        self.busy_audio = true;
        self.controller.stop();
    }

    fn poll_worker_and_status(&mut self) {
        for ev in self.controller.drain_events() {
            match ev {
                WorkerEvent::Started(Ok(st)) => {
                    self.busy_audio = false;
                    if !st.driver_id.is_empty() {
                        self.selected_driver.clone_from(&st.driver_id);
                    }
                    self.status = st;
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
                    }
                    Err(err) => self.last_error = Some(err),
                },
                WorkerEvent::IrLoaded { path, result } => match result {
                    Ok(()) => {
                        self.active_ir_path = path;
                        self.last_error = None;
                    }
                    Err(err) => self.last_error = Some(err),
                },
                WorkerEvent::PedalsUpdated(Err(err)) => self.last_error = Some(err),
                WorkerEvent::PedalsUpdated(Ok(())) => {}
            }
        }

        self.status = self.controller.status();
        let peak = self.status.input_peak;
        if peak >= self.peak_smoothed {
            self.peak_smoothed = peak;
        } else {
            self.peak_smoothed = (self.peak_smoothed * 0.88).max(peak);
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

    fn handle_screenshot_capture(&mut self, ctx: &egui::Context) {
        let Some(ref out_path) = self.screenshot_path else {
            return;
        };
        let captured = ctx.input(|i| {
            i.raw.events.iter().find_map(|ev| {
                if let egui::Event::Screenshot { image, .. } = ev {
                    Some(image.clone())
                } else {
                    None
                }
            })
        });
        if let Some(img) = captured {
            let [w, h] = img.size;
            let mut rgba = Vec::with_capacity(w * h * 4);
            for px in &img.pixels {
                rgba.extend_from_slice(&px.to_array());
            }
            let _ =
                image::save_buffer(out_path, &rgba, w as u32, h as u32, image::ColorType::Rgba8);
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        self.screenshot_frames += 1;
        if self.screenshot_frames >= 4 && !self.screenshot_requested {
            self.screenshot_requested = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default()));
        }
        ctx.request_repaint();
    }

    fn apply_grid_action(&mut self, action: GridAction) {
        match action {
            GridAction::Select(id) => self.selected_id = id,
            GridAction::ToggleBypass(id) => match id {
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
                pedal_id => {
                    if let Some(ChainBlock::Pedal(p)) =
                        self.chain.iter_mut().find(|b| b.id() == pedal_id)
                    {
                        p.enabled = !p.enabled;
                        self.pedals_dirty = true;
                    }
                }
            },
            GridAction::MoveRelative {
                dragged_id,
                target_id,
                after,
            } => {
                if dragged_id == target_id {
                    return;
                }
                let Some(from_idx) = self.chain.iter().position(|b| b.id() == dragged_id) else {
                    return;
                };
                let block = self.chain.remove(from_idx);
                if let Some(to_idx) = self.chain.iter().position(|b| b.id() == target_id) {
                    let insert_at = if after { to_idx + 1 } else { to_idx };
                    self.chain.insert(insert_at, block);
                } else {
                    self.chain.push(block);
                }
                self.selected_id = dragged_id;
                self.pedals_dirty = true;
            }
            GridAction::StepOrder { id, delta } => {
                let Some(idx) = self.chain.iter().position(|b| b.id() == id) else {
                    return;
                };
                let next = idx.saturating_add_signed(delta);
                if next < self.chain.len() && next != idx {
                    self.chain.swap(idx, next);
                    self.pedals_dirty = true;
                }
            }
            GridAction::RemovePedal(id) => {
                self.chain
                    .retain(|b| !matches!(b, ChainBlock::Pedal(p) if p.id == id));
                if self.selected_id == id {
                    self.selected_id = AMP_NODE_ID;
                }
                self.pedals_dirty = true;
            }
            GridAction::OpenAddAt(idx) => {
                self.insert_index = idx.min(self.chain.len());
                self.show_add_pedal = true;
            }
        }
    }

    fn load_starter_rig(
        &mut self,
        name: &str,
        model_stem: &str,
        ir_stem: &str,
        pre: &[&str],
        post: &[&str],
    ) {
        self.preset_name = name.to_string();
        if let Some(m) = find_asset_by_stem(&self.bundled_models, model_stem) {
            self.controller.load_model(Some(m));
        }
        if let Some(ir) = find_asset_by_stem(&self.bundled_irs, ir_stem) {
            self.controller.load_ir(Some(ir));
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
    }

    fn save_preset_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Rig Preset JSON", &["json"])
            .set_file_name("my-nam-rig.json")
            .save_file()
        else {
            return;
        };
        let pedals: Vec<PedalSlot> = self
            .chain
            .iter()
            .filter_map(|b| match b {
                ChainBlock::Pedal(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Preset")
            .to_string();
        let preset = RigPresetFile {
            name: name.clone(),
            params: self.params,
            pedals,
            model_path: self.active_model_path.clone(),
            ir_path: self.active_ir_path.clone(),
        };
        match serde_json::to_string_pretty(&preset)
            .map_err(|e| format!("Serialize error: {e}"))
            .and_then(|json| std::fs::write(&path, json).map_err(|e| format!("Write error: {e}")))
        {
            Ok(()) => {
                self.preset_name = name;
                self.set_toast(format!("Saved preset {}", path.display()));
            }
            Err(err) => self.last_error = Some(err),
        }
    }

    fn load_preset_dialog(&mut self) {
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
            Ok(preset) => {
                self.preset_name.clone_from(&preset.name);
                self.params = preset.params;
                self.chain.clear();
                self.chain.push(ChainBlock::Gate);
                for p in preset
                    .pedals
                    .iter()
                    .filter(|p| p.position == PedalPosition::Pre)
                {
                    self.chain.push(ChainBlock::Pedal(p.clone()));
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
                self.next_pedal_id = self
                    .chain
                    .iter()
                    .map(ChainBlock::id)
                    .max()
                    .unwrap_or(FIRST_PEDAL_ID)
                    .saturating_add(1);
                self.selected_id = AMP_NODE_ID;
                self.params_dirty = true;
                self.pedals_dirty = true;
                self.controller.load_model(preset.model_path);
                self.controller.load_ir(preset.ir_path);
                self.set_toast(format!("Loaded preset '{}'", preset.name));
            }
            Err(err) => self.last_error = Some(format!("Failed to load preset: {err}")),
        }
    }
}

impl eframe::App for RigApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker_and_status();
        self.handle_screenshot_capture(ctx);

        if self.status.running || self.busy_audio {
            ctx.request_repaint_after(Duration::from_millis(16));
        }

        self.render_top_bar(ctx);
        self.render_bottom_deck(ctx);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG_CANVAS)
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                if let Some(ref err) = self.last_error.clone() {
                    self.render_error_banner(ui, err);
                    ui.add_space(10.0);
                }
                if self.status.running
                    && !self.status.output_open
                    && !self.status.input_is_interface
                {
                    self.render_feedback_safety_banner(ui);
                    ui.add_space(10.0);
                }

                self.render_unified_grid(ui);
            });

        self.render_audio_settings_window(ctx);
        self.render_add_pedal_window(ctx);
    }
}

impl RigApp {
    #[expect(
        clippy::too_many_lines,
        reason = "Top header bar containing power, meter, preset menu, master out, and telemetry"
    )]
    fn render_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("qc_top_bar")
            .frame(
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER_DIM))
                    .inner_margin(Margin::symmetric(14, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // Power LED + Start/Stop
                    led_dot(ui, self.status.running, ACCENT_GREEN, 4.5);
                    let power_lbl = if self.busy_audio {
                        "..."
                    } else if self.status.running {
                        "LIVE"
                    } else {
                        "START"
                    };
                    let power_btn = egui::Button::new(RichText::new(power_lbl).strong().size(11.5))
                        .fill(if self.status.running {
                            Color32::from_rgb(20, 83, 45)
                        } else {
                            Color32::from_rgb(30, 34, 44)
                        });
                    if ui.add_enabled(!self.busy_audio, power_btn).clicked() {
                        if self.status.running {
                            self.stop_audio();
                        } else {
                            self.start_audio();
                        }
                    }

                    if self.status.running {
                        let open = self.status.output_open;
                        let out_btn = egui::Button::new(
                            RichText::new(if open { "OUT" } else { "MUTED" })
                                .strong()
                                .size(11.0),
                        )
                        .fill(if open {
                            Color32::from_rgb(20, 83, 45)
                        } else {
                            Color32::from_rgb(127, 29, 29)
                        });
                        if ui.add(out_btn).clicked() {
                            self.controller.set_output_open(!open);
                        }
                    }

                    ui.add_space(4.0);
                    ui.label(RichText::new("IN").monospace().size(10.0).color(TEXT_MUTED));
                    input_meter_bar(ui, self.peak_smoothed, 128.0, 12.0);
                    ui.separator();

                    // Preset selector pill
                    ui.menu_button(
                        RichText::new(&self.preset_name)
                            .strong()
                            .size(12.0)
                            .color(TEXT_PRIMARY),
                        |ui| {
                            if ui.button("5153 Modern High-Gain").clicked() {
                                self.load_starter_rig(
                                    "5153 Modern High-Gain",
                                    "5153",
                                    "mesa",
                                    &["ts808"],
                                    &["delay", "reverb"],
                                );
                                ui.close_menu();
                            }
                            if ui.button("JCM800 Classic Crunch").clicked() {
                                self.load_starter_rig(
                                    "JCM800 Classic Crunch",
                                    "jcm",
                                    "celestion",
                                    &["klon"],
                                    &["reverb"],
                                );
                                ui.close_menu();
                            }
                            if ui.button("Deluxe Clean + Chorus").clicked() {
                                self.load_starter_rig(
                                    "Deluxe Clean + Chorus",
                                    "deluxe-a2",
                                    "eminence",
                                    &["comp"],
                                    &["chorus", "reverb"],
                                );
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("Load Preset JSON...").clicked() {
                                self.load_preset_dialog();
                                ui.close_menu();
                            }
                            if ui.button("Save Preset JSON...").clicked() {
                                self.save_preset_dialog();
                                ui.close_menu();
                            }
                        },
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Audio").clicked() {
                            self.refresh_devices();
                            self.show_audio_settings = !self.show_audio_settings;
                        }

                        // Compact Master Output slider right in top bar
                        let mut vol_pct = self.params.volume * 100.0;
                        ui.label(
                            RichText::new(format!("{vol_pct:.0}%"))
                                .monospace()
                                .size(10.5)
                                .color(TEXT_SECONDARY),
                        );
                        if ui
                            .add(
                                egui::Slider::new(&mut vol_pct, 0.0..=100.0)
                                    .show_value(false)
                                    .trailing_fill(true),
                            )
                            .changed()
                        {
                            self.params.volume = vol_pct / 100.0;
                            self.params_dirty = true;
                        }
                        ui.label(
                            RichText::new("OUT")
                                .monospace()
                                .size(10.0)
                                .color(TEXT_MUTED),
                        );

                        ui.separator();
                        let telemetry = if self.status.running {
                            format!(
                                "{}Hz  {}smp  {:.1}ms",
                                self.status.sample_rate,
                                self.status.buffer_frames,
                                self.status.latency_ms,
                            )
                        } else {
                            "STANDBY".to_string()
                        };
                        ui.label(RichText::new(telemetry).monospace().size(10.5).color(
                            if self.status.running {
                                ACCENT_CYAN
                            } else {
                                TEXT_MUTED
                            },
                        ));
                    });
                });
            });
    }

    fn render_unified_grid(&mut self, ui: &mut Ui) {
        let mut actions: Vec<GridAction> = Vec::new();
        let amp_label = self.active_model_label();
        let ir_label = self.active_ir_label();

        // Top subtle caption bar
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("SIGNAL GRID")
                    .monospace()
                    .strong()
                    .size(11.0)
                    .color(TEXT_SECONDARY),
            );
            ui.label(
                RichText::new("Drag any block anywhere in the chain  |  Click tile to edit  |  Click pill to bypass")
                    .size(11.0)
                    .color(TEXT_MUTED),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("+ Add Pedal").clicked() {
                    let amp_pos = self
                        .chain
                        .iter()
                        .position(|b| matches!(b, ChainBlock::NamAmp))
                        .unwrap_or(self.chain.len());
                    self.insert_index = amp_pos;
                    self.show_add_pedal = true;
                }
            });
        });

        ui.add_space(12.0);

        // Main Quad Cortex Grid Surface (fills available vertical space cleanly with subtle dot grid)
        let grid_frame = egui::Frame::new()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_DIM))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(18, 22));

        grid_frame.show(ui, |ui| {
            paint_grid_backdrop(ui, ui.max_rect());
            let avail_h = ui.available_height().max(116.0);
            let top_pad = ((avail_h - 102.0) * 0.5).max(4.0);
            ui.add_space(top_pad);

            ScrollArea::horizontal()
                .id_salt("qc_grid_scroll")
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;

                        // IN endpoint
                        let in_sub = format!("CH {}", self.input_channel + 1);
                        if cortex_endpoint_node(ui, "IN", &in_sub, ACCENT_AMBER).clicked() {
                            actions.push(GridAction::Select(GATE_NODE_ID));
                        }
                        cortex_wire(ui, 18.0);

                        // Unified chain blocks
                        let chain_len = self.chain.len();
                        for idx in 0..chain_len {
                            let block = &self.chain[idx];
                            self.render_grid_block(ui, block, &amp_label, &ir_label, &mut actions);
                            cortex_wire(ui, 16.0);
                        }

                        // Empty "+" slot at end of chain
                        if cortex_empty_slot(ui).clicked() {
                            actions.push(GridAction::OpenAddAt(chain_len));
                        }
                        cortex_wire(ui, 18.0);

                        // OUT endpoint
                        let out_sub = format!(
                            "OUT {}-{}",
                            self.output_pair * 2 + 1,
                            self.output_pair * 2 + 2
                        );
                        if cortex_endpoint_node(ui, "OUT", &out_sub, ACCENT_GREEN).clicked() {
                            self.refresh_devices();
                            self.show_audio_settings = true;
                        }
                    });
                });

            ui.add_space(top_pad);
        });

        for act in actions {
            self.apply_grid_action(act);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Renders one unified grid tile with context menu and drag-and-drop hit handling"
    )]
    fn render_grid_block(
        &self,
        ui: &mut Ui,
        block: &ChainBlock,
        amp_label: &str,
        ir_label: &str,
        actions: &mut Vec<GridAction>,
    ) {
        let id = block.id();
        let selected = self.selected_id == id;

        let gate_sub = if self.params.input_gate_db > INPUT_GATE_OFF_DB {
            format!("{:.0} dB", self.params.input_gate_db)
        } else {
            "Bypassed".to_string()
        };

        let spec = match block {
            ChainBlock::Gate => {
                let on = self.params.input_gate_db > INPUT_GATE_OFF_DB;
                TileSpec {
                    category: "GATE",
                    title: "Noise Gate",
                    subtitle: &gate_sub,
                    accent: ACCENT_CYAN,
                    icon: TileIcon::Gate,
                    enabled: on,
                    selected,
                    alert_dot: self.status.input_gate_clamping,
                }
            }
            ChainBlock::NamAmp => {
                let short_amp = amp_label.trim_end_matches(" High-Gain");
                TileSpec {
                    category: "AMP",
                    title: short_amp,
                    subtitle: if self.params.eq_enabled {
                        "NAM + EQ"
                    } else {
                        "NAM Capture"
                    },
                    accent: ACCENT_AMBER,
                    icon: TileIcon::Amp,
                    enabled: self.params.nam_enabled,
                    selected,
                    alert_dot: false,
                }
            }
            ChainBlock::CabIr => TileSpec {
                category: "CAB",
                title: ir_label,
                subtitle: "Impulse Resp",
                accent: Color32::from_rgb(129, 140, 248),
                icon: TileIcon::Cab,
                enabled: self.params.cab_enabled && self.params.nam_enabled,
                selected,
                alert_dot: false,
            },
            ChainBlock::Pedal(slot) => {
                let def = find_pedal_def(&slot.kind);
                let icon = match def.category {
                    PedalCategory::Drive => TileIcon::Drive,
                    PedalCategory::Dynamics => TileIcon::Dynamics,
                    PedalCategory::Modulation => TileIcon::Modulation,
                };
                TileSpec {
                    category: match slot.position {
                        PedalPosition::Pre => "PRE FX",
                        PedalPosition::Post => "POST FX",
                    },
                    title: def.name,
                    subtitle: def.brand,
                    accent: def.tile_accent(),
                    icon,
                    enabled: slot.enabled,
                    selected,
                    alert_dot: false,
                }
            }
        };

        let inter = cortex_grid_tile(ui, id, &spec);
        if inter.clicked_bypass {
            actions.push(GridAction::ToggleBypass(id));
        } else if inter.clicked_select {
            actions.push(GridAction::Select(id));
        }

        // Right-click menu
        let is_pedal = matches!(block, ChainBlock::Pedal(_));
        inter.response.context_menu(|ui| {
            if ui.button("Toggle Bypass").clicked() {
                actions.push(GridAction::ToggleBypass(id));
                ui.close_menu();
            }
            if ui.button("Move Left").clicked() {
                actions.push(GridAction::StepOrder { id, delta: -1 });
                ui.close_menu();
            }
            if ui.button("Move Right").clicked() {
                actions.push(GridAction::StepOrder { id, delta: 1 });
                ui.close_menu();
            }
            if is_pedal {
                ui.separator();
                if ui.button("Remove Pedal").clicked() {
                    actions.push(GridAction::RemovePedal(id));
                    ui.close_menu();
                }
            }
        });

        // Drop target: drop any block before/after this tile
        let rect = inter.response.rect;
        let drop_resp = ui.interact(
            rect,
            ui.make_persistent_id(("qc_tile_drop", id)),
            Sense::hover(),
        );
        let after = ui
            .input(|i| i.pointer.hover_pos().map(|p| p.x))
            .is_some_and(|x| x > rect.center().x);

        if let Some(dragged_id) = drop_resp.dnd_hover_payload::<u64>()
            && *dragged_id != id
        {
            let x = if after {
                rect.right() + 4.0
            } else {
                rect.left() - 4.0
            };
            ui.painter().line_segment(
                [
                    egui::Pos2::new(x, rect.top()),
                    egui::Pos2::new(x, rect.bottom()),
                ],
                Stroke::new(3.0_f32, ACCENT_CYAN),
            );
        }
        if let Some(dragged_id) = drop_resp.dnd_release_payload::<u64>()
            && *dragged_id != id
        {
            actions.push(GridAction::MoveRelative {
                dragged_id: *dragged_id,
                target_id: id,
                after,
            });
        }
    }

    fn render_bottom_deck(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("qc_parameter_deck")
            .min_height(196.0)
            .frame(
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER_DIM))
                    .inner_margin(Margin::symmetric(18, 14)),
            )
            .show(ctx, |ui| {
                match self.selected_id {
                    GATE_NODE_ID => self.render_gate_deck(ui),
                    AMP_NODE_ID => self.render_amp_deck(ui),
                    CAB_NODE_ID => self.render_cab_deck(ui),
                    pedal_id => self.render_pedal_deck(ui, pedal_id),
                }

                // Subtle bottom toast line if present
                if let Some((ref msg, when)) = self.toast {
                    if when.elapsed() < Duration::from_secs(4) {
                        ui.add_space(4.0);
                        ui.label(RichText::new(msg).size(10.5).color(ACCENT_GREEN));
                    } else {
                        self.toast = None;
                    }
                }
            });
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Input trim, noise gate threshold, and I/O channel routing parameter deck"
    )]
    fn render_gate_deck(&mut self, ui: &mut Ui) {
        let gate_off = self.params.input_gate_db <= INPUT_GATE_OFF_DB;
        ui.horizontal(|ui| {
            led_dot(ui, !gate_off, ACCENT_CYAN, 4.5);
            ui.label(
                RichText::new("INPUT & NOISE GATE")
                    .strong()
                    .size(13.0)
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if toggle_pill(
                    ui,
                    !gate_off,
                    if gate_off { "GATE OFF" } else { "GATE ACTIVE" },
                    ACCENT_CYAN,
                )
                .clicked()
                {
                    self.params.input_gate_db = if gate_off { -56.0 } else { INPUT_GATE_MIN_DB };
                    self.params_dirty = true;
                }
            });
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let mut trim = f64::from(self.params.trim_db);
            let trim_txt = format!("{trim:+.1} dB");
            if rotary_knob(
                ui,
                "deck_trim",
                "IN TRIM",
                &mut trim,
                -24.0,
                24.0,
                0.0,
                &trim_txt,
                &KnobStyle {
                    accent: ACCENT_AMBER,
                    ..KnobStyle::default()
                },
            )
            .changed()
            {
                self.params.trim_db = trim as f32;
                self.params_dirty = true;
            }

            let mut gate = f64::from(self.params.input_gate_db);
            let gate_txt = if gate_off {
                "OFF".to_string()
            } else {
                format!("{gate:.0} dB")
            };
            if rotary_knob(
                ui,
                "deck_gate",
                "THRESHOLD",
                &mut gate,
                f64::from(INPUT_GATE_MIN_DB),
                f64::from(INPUT_GATE_MAX_DB),
                -56.0,
                &gate_txt,
                &KnobStyle {
                    accent: if self.status.input_gate_clamping {
                        ACCENT_RED
                    } else {
                        ACCENT_CYAN
                    },
                    ..KnobStyle::default()
                },
            )
            .changed()
            {
                self.params.input_gate_db = gate as f32;
                self.params_dirty = true;
            }

            ui.separator();

            ui.vertical(|ui| {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Input Channel:")
                            .size(11.5)
                            .color(TEXT_SECONDARY),
                    );
                    let in_count = self.status.input_channels.max(2);
                    let in_lbl = self
                        .status
                        .input_channel_names
                        .get(self.input_channel as usize)
                        .cloned()
                        .unwrap_or_else(|| format!("Ch {}", self.input_channel + 1));
                    egui::ComboBox::from_id_salt("deck_in_ch")
                        .selected_text(in_lbl)
                        .width(130.0)
                        .show_ui(ui, |ui| {
                            for ch in 0..u32::from(in_count) {
                                let lbl = self
                                    .status
                                    .input_channel_names
                                    .get(ch as usize)
                                    .cloned()
                                    .unwrap_or_else(|| format!("Ch {}", ch + 1));
                                if ui
                                    .selectable_value(&mut self.input_channel, ch, lbl)
                                    .clicked()
                                {
                                    self.controller.set_input_channel(ch);
                                }
                            }
                        });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Output Pair:")
                            .size(11.5)
                            .color(TEXT_SECONDARY),
                    );
                    let pairs = (self.status.output_channels / 2).max(1);
                    let pair_lbl = format!(
                        "Out {}-{}",
                        self.output_pair * 2 + 1,
                        self.output_pair * 2 + 2
                    );
                    egui::ComboBox::from_id_salt("deck_out_pair")
                        .selected_text(pair_lbl)
                        .width(130.0)
                        .show_ui(ui, |ui| {
                            for p in 0..u32::from(pairs) {
                                let lbl = format!("Out {}-{}", p * 2 + 1, p * 2 + 2);
                                if ui.selectable_value(&mut self.output_pair, p, lbl).clicked() {
                                    self.controller.set_output_pair(p);
                                }
                            }
                        });
                });
            });
        });
    }

    #[expect(
        clippy::too_many_lines,
        reason = "NAM Amp parameter deck with model picker, gain/gate knobs, and 3-band EQ"
    )]
    fn render_amp_deck(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            led_dot(ui, self.params.nam_enabled, ACCENT_AMBER, 4.5);
            ui.label(
                RichText::new("NAM AMP")
                    .strong()
                    .size(13.0)
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(10.0);

            egui::ComboBox::from_id_salt("deck_nam_model")
                .selected_text(self.active_model_label())
                .width(240.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(self.active_model_path.is_none(), "Direct (No Amp)")
                        .clicked()
                    {
                        self.controller.load_model(None);
                    }
                    for asset in &self.bundled_models {
                        let sel = self.active_model_path.as_ref() == Some(&asset.path);
                        if ui.selectable_label(sel, &asset.label).clicked() {
                            self.controller.load_model(Some(asset.path.clone()));
                        }
                    }
                });

            if ui.button("Browse .nam...").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("NAM Model", &["nam"])
                    .pick_file()
            {
                self.controller.load_model(Some(path));
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if toggle_pill(
                    ui,
                    self.params.nam_enabled,
                    if self.params.nam_enabled {
                        "ACTIVE"
                    } else {
                        "BYPASSED"
                    },
                    ACCENT_AMBER,
                )
                .clicked()
                {
                    self.params.nam_enabled = !self.params.nam_enabled;
                    self.params_dirty = true;
                }
                if toggle_pill(ui, self.params.normalize, "NORM -18dB", ACCENT_CYAN).clicked() {
                    self.params.normalize = !self.params.normalize;
                    self.params_dirty = true;
                }
                if toggle_pill(
                    ui,
                    self.params.eq_enabled,
                    if self.params.eq_enabled {
                        "POST-EQ ON"
                    } else {
                        "POST-EQ OFF"
                    },
                    ACCENT_AMBER,
                )
                .clicked()
                {
                    self.params.eq_enabled = !self.params.eq_enabled;
                    self.params_dirty = true;
                }
            });
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let amp_style = KnobStyle {
                accent: ACCENT_AMBER,
                ..KnobStyle::default()
            };

            let mut in_db = f64::from(self.params.input_db);
            let in_txt = format!("{in_db:+.1} dB");
            if rotary_knob(
                ui, "amp_in", "INPUT", &mut in_db, -24.0, 24.0, 0.0, &in_txt, &amp_style,
            )
            .changed()
            {
                self.params.input_db = in_db as f32;
                self.params_dirty = true;
            }

            let mut out_db = f64::from(self.params.output_db);
            let out_txt = format!("{out_db:+.1} dB");
            if rotary_knob(
                ui,
                "amp_out",
                "OUTPUT",
                &mut out_db,
                -24.0,
                24.0,
                0.0,
                &out_txt,
                &amp_style,
            )
            .changed()
            {
                self.params.output_db = out_db as f32;
                self.params_dirty = true;
            }

            let mut amp_gate = f64::from(self.params.gate_threshold_db);
            let ag_txt = if amp_gate <= -99.0 {
                "OFF".to_string()
            } else {
                format!("{amp_gate:.0} dB")
            };
            if rotary_knob(
                ui,
                "amp_gate",
                "AMP GATE",
                &mut amp_gate,
                -100.0,
                -20.0,
                -80.0,
                &ag_txt,
                &KnobStyle::default(),
            )
            .changed()
            {
                self.params.gate_threshold_db = amp_gate as f32;
                self.params_dirty = true;
            }

            ui.separator();

            let eq_style = KnobStyle {
                accent: if self.params.eq_enabled {
                    ACCENT_AMBER
                } else {
                    TEXT_MUTED
                },
                ..KnobStyle::default()
            };

            let mut bass = f64::from(self.params.bass);
            let b_txt = format!("{bass:.0}");
            if rotary_knob(
                ui, "amp_bass", "BASS", &mut bass, 0.0, 100.0, 50.0, &b_txt, &eq_style,
            )
            .changed()
            {
                self.params.bass = bass as f32;
                self.params_dirty = true;
            }

            let mut mid = f64::from(self.params.mid);
            let m_txt = format!("{mid:.0}");
            if rotary_knob(
                ui, "amp_mid", "MID", &mut mid, 0.0, 100.0, 50.0, &m_txt, &eq_style,
            )
            .changed()
            {
                self.params.mid = mid as f32;
                self.params_dirty = true;
            }

            let mut treble = f64::from(self.params.treble);
            let t_txt = format!("{treble:.0}");
            if rotary_knob(
                ui,
                "amp_treble",
                "TREBLE",
                &mut treble,
                0.0,
                100.0,
                50.0,
                &t_txt,
                &eq_style,
            )
            .changed()
            {
                self.params.treble = treble as f32;
                self.params_dirty = true;
            }
        });
    }

    fn render_cab_deck(&mut self, ui: &mut Ui) {
        let cab_accent = Color32::from_rgb(129, 140, 248);
        ui.horizontal(|ui| {
            led_dot(ui, self.params.cab_enabled, cab_accent, 4.5);
            ui.label(
                RichText::new("CABINET IR")
                    .strong()
                    .size(13.0)
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(10.0);

            egui::ComboBox::from_id_salt("deck_cab_ir")
                .selected_text(self.active_ir_label())
                .width(240.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(self.active_ir_path.is_none(), "None (Safety LP)")
                        .clicked()
                    {
                        self.controller.load_ir(None);
                    }
                    for asset in &self.bundled_irs {
                        let sel = self.active_ir_path.as_ref() == Some(&asset.path);
                        if ui.selectable_label(sel, &asset.label).clicked() {
                            self.controller.load_ir(Some(asset.path.clone()));
                        }
                    }
                });

            if ui.button("Browse .wav...").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Impulse Response", &["wav", "flac"])
                    .pick_file()
            {
                self.controller.load_ir(Some(path));
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if toggle_pill(
                    ui,
                    self.params.cab_enabled,
                    if self.params.cab_enabled {
                        "CAB ON"
                    } else {
                        "BYPASSED"
                    },
                    cab_accent,
                )
                .clicked()
                {
                    self.params.cab_enabled = !self.params.cab_enabled;
                    self.params_dirty = true;
                }
            });
        });

        ui.add_space(14.0);
        let desc = self.active_ir_path.as_ref().map_or_else(
            || "No cabinet IR loaded — running 5.2 kHz safety low-pass filter.".to_string(),
            |p| format!("Active IR: {}", p.display()),
        );
        ui.label(RichText::new(desc).monospace().size(11.0).color(TEXT_MUTED));
    }

    fn render_pedal_deck(&mut self, ui: &mut Ui, pedal_id: u64) {
        let mut pending: Option<GridAction> = None;

        let Some(ChainBlock::Pedal(slot)) = self.chain.iter_mut().find(|b| b.id() == pedal_id)
        else {
            self.selected_id = AMP_NODE_ID;
            return;
        };
        let def = find_pedal_def(&slot.kind);

        ui.horizontal(|ui| {
            led_dot(ui, slot.enabled, def.tile_accent(), 4.5);
            ui.label(
                RichText::new(format!("{} {} ({})", def.brand, def.name, def.model_code))
                    .strong()
                    .size(13.0)
                    .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(match slot.position {
                    PedalPosition::Pre => "PRE-AMP",
                    PedalPosition::Post => "POST-AMP",
                })
                .monospace()
                .size(10.0)
                .color(match slot.position {
                    PedalPosition::Pre => ACCENT_AMBER,
                    PedalPosition::Post => ACCENT_CYAN,
                }),
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Remove").clicked() {
                    pending = Some(GridAction::RemovePedal(pedal_id));
                }
                if ui.button("Move Right").clicked() {
                    pending = Some(GridAction::StepOrder {
                        id: pedal_id,
                        delta: 1,
                    });
                }
                if ui.button("Move Left").clicked() {
                    pending = Some(GridAction::StepOrder {
                        id: pedal_id,
                        delta: -1,
                    });
                }
                if toggle_pill(
                    ui,
                    slot.enabled,
                    if slot.enabled { "ENGAGED" } else { "BYPASSED" },
                    def.tile_accent(),
                )
                .clicked()
                {
                    slot.enabled = !slot.enabled;
                    self.pedals_dirty = true;
                }
            });
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let style = KnobStyle {
                accent: if slot.enabled {
                    def.tile_accent()
                } else {
                    TEXT_MUTED
                },
                ..KnobStyle::default()
            };
            for knob in def.knobs {
                let entry = slot
                    .params
                    .entry(knob.key.to_string())
                    .or_insert(knob.default_value);
                let txt = if knob.unit.is_empty() {
                    format!("{entry:.0}")
                } else {
                    format!("{entry:.0}{}", knob.unit)
                };
                if rotary_knob(
                    ui,
                    ("pedal_knob", pedal_id, knob.key),
                    knob.label,
                    entry,
                    knob.min,
                    knob.max,
                    knob.default_value,
                    &txt,
                    &style,
                )
                .changed()
                {
                    self.pedals_dirty = true;
                }
            }
        });

        if let Some(act) = pending {
            self.apply_grid_action(act);
        }
    }

    fn render_error_banner(&mut self, ui: &mut Ui, err: &str) {
        egui::Frame::new()
            .fill(Color32::from_rgb(58, 12, 14))
            .stroke(Stroke::new(1.0_f32, ACCENT_RED))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(err)
                            .size(11.5)
                            .color(Color32::from_rgb(254, 202, 202)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Dismiss").clicked() {
                            self.last_error = None;
                        }
                    });
                });
            });
    }

    fn render_feedback_safety_banner(&self, ui: &mut Ui) {
        egui::Frame::new()
            .fill(Color32::from_rgb(56, 30, 8))
            .stroke(Stroke::new(1.0_f32, ACCENT_AMBER))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(
                            "Output muted for feedback safety (input looks like a built-in mic). Select your guitar interface or click Unmute if using headphones.",
                        )
                        .size(11.5)
                        .color(Color32::from_rgb(254, 243, 199)),
                    );
                    if ui.small_button("Unmute Output").clicked() {
                        self.controller.set_output_open(true);
                    }
                });
            });
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Audio settings modal mirroring web UI LiveInputPanel driver/device/channel/buffer controls"
    )]
    fn render_audio_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_audio_settings {
            return;
        }
        let mut open = self.show_audio_settings;
        let mut reopen_needed = false;

        let asio_drivers: Vec<LiveRigDriverOption> = self
            .drivers
            .iter()
            .filter(|d| d.id.starts_with("asio:"))
            .cloned()
            .collect();
        let has_wasapi = self.drivers.iter().any(|d| d.id == "wasapi");
        let can_pick_driver_type = !asio_drivers.is_empty() && has_wasapi;
        let is_asio_mode = !asio_drivers.is_empty() && self.selected_driver != "wasapi";
        let active_asio_id = if self.selected_driver.starts_with("asio:") {
            self.selected_driver.clone()
        } else {
            asio_drivers
                .iter()
                .find(|d| {
                    let u = d.label.to_ascii_uppercase();
                    !u.contains("ASIO4ALL") && !u.contains("REALTEK")
                })
                .or_else(|| asio_drivers.first())
                .map_or_else(String::new, |d| d.id.clone())
        };

        egui::Window::new("Audio Routing & Driver")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(430.0)
            .show(ctx, |ui| {
                egui::Grid::new("audio_settings_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        if can_pick_driver_type {
                            ui.label("Driver:");
                            let mut mode_asio = is_asio_mode;
                            ui.horizontal(|ui| {
                                if ui.selectable_value(&mut mode_asio, true, "ASIO").clicked()
                                    && !is_asio_mode
                                {
                                    self.selected_driver.clone_from(&active_asio_id);
                                    reopen_needed = true;
                                }
                                if ui
                                    .selectable_value(&mut mode_asio, false, "WASAPI")
                                    .clicked()
                                    && is_asio_mode
                                {
                                    self.selected_driver = "wasapi".to_string();
                                    reopen_needed = true;
                                }
                            });
                            ui.end_row();
                        }

                        if is_asio_mode {
                            ui.label("ASIO Device:");
                            let cur_label = asio_drivers
                                .iter()
                                .find(|d| d.id == active_asio_id)
                                .map_or_else(
                                    || active_asio_id.clone(),
                                    |d| d.label.trim_end_matches(" (ASIO)").to_string(),
                                );
                            egui::ComboBox::from_id_salt("asio_dev_combo")
                                .selected_text(cur_label)
                                .width(260.0)
                                .show_ui(ui, |ui| {
                                    for d in &asio_drivers {
                                        let lbl = d.label.trim_end_matches(" (ASIO)");
                                        if ui
                                            .selectable_value(
                                                &mut self.selected_driver,
                                                d.id.clone(),
                                                lbl,
                                            )
                                            .clicked()
                                        {
                                            reopen_needed = true;
                                        }
                                    }
                                });
                        } else {
                            ui.label("Input Device:");
                            let in_text = self
                                .selected_input_device
                                .clone()
                                .unwrap_or_else(|| "Auto-detect interface".to_string());
                            egui::ComboBox::from_id_salt("in_dev_combo")
                                .selected_text(in_text)
                                .width(260.0)
                                .show_ui(ui, |ui| {
                                    if ui
                                        .selectable_value(
                                            &mut self.selected_input_device,
                                            None,
                                            "Auto-detect interface",
                                        )
                                        .clicked()
                                    {
                                        reopen_needed = true;
                                    }
                                    for dev in &self.input_devices {
                                        if ui
                                            .selectable_value(
                                                &mut self.selected_input_device,
                                                Some(dev.clone()),
                                                dev,
                                            )
                                            .clicked()
                                        {
                                            reopen_needed = true;
                                        }
                                    }
                                });
                            ui.end_row();

                            ui.label("Output Device:");
                            let out_text = self
                                .selected_output_device
                                .clone()
                                .unwrap_or_else(|| "Auto-detect interface".to_string());
                            egui::ComboBox::from_id_salt("out_dev_combo")
                                .selected_text(out_text)
                                .width(260.0)
                                .show_ui(ui, |ui| {
                                    if ui
                                        .selectable_value(
                                            &mut self.selected_output_device,
                                            None,
                                            "Auto-detect interface",
                                        )
                                        .clicked()
                                    {
                                        reopen_needed = true;
                                    }
                                    for dev in &self.output_devices {
                                        if ui
                                            .selectable_value(
                                                &mut self.selected_output_device,
                                                Some(dev.clone()),
                                                dev,
                                            )
                                            .clicked()
                                        {
                                            reopen_needed = true;
                                        }
                                    }
                                });
                        }
                        ui.end_row();

                        ui.label("Input Channel:");
                        let in_count = self.status.input_channels.max(2);
                        let in_ch_lbl = self
                            .status
                            .input_channel_names
                            .get(self.input_channel as usize)
                            .map_or_else(
                                || format!("Ch {}", self.input_channel + 1),
                                |n| format!("{} - {n}", self.input_channel + 1),
                            );
                        egui::ComboBox::from_id_salt("modal_in_ch")
                            .selected_text(in_ch_lbl)
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                for ch in 0..u32::from(in_count) {
                                    let lbl = self
                                        .status
                                        .input_channel_names
                                        .get(ch as usize)
                                        .map_or_else(
                                            || format!("Ch {}", ch + 1),
                                            |n| format!("{} - {n}", ch + 1),
                                        );
                                    if ui
                                        .selectable_value(&mut self.input_channel, ch, lbl)
                                        .clicked()
                                    {
                                        self.controller.set_input_channel(ch);
                                    }
                                }
                            });
                        ui.end_row();

                        ui.label("Output Pair:");
                        let pairs = (self.status.output_channels / 2).max(1);
                        let pair_lbl = format!(
                            "Out {}-{}",
                            self.output_pair * 2 + 1,
                            self.output_pair * 2 + 2
                        );
                        egui::ComboBox::from_id_salt("modal_out_pair")
                            .selected_text(pair_lbl)
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                for p in 0..u32::from(pairs) {
                                    let lbl = format!("Out {}-{}", p * 2 + 1, p * 2 + 2);
                                    if ui.selectable_value(&mut self.output_pair, p, lbl).clicked()
                                    {
                                        self.controller.set_output_pair(p);
                                    }
                                }
                            });
                        ui.end_row();

                        ui.label("Buffer Size:");
                        let sr = f64::from(self.status.sample_rate.max(48_000));
                        let buf_ms = f64::from(self.buffer_frames) / sr * 1000.0;
                        egui::ComboBox::from_id_salt("buf_size_combo")
                            .selected_text(format!("{} smp ({buf_ms:.1} ms)", self.buffer_frames))
                            .width(180.0)
                            .show_ui(ui, |ui| {
                                for &sz in BUFFER_SIZES {
                                    let ms = f64::from(sz) / sr * 1000.0;
                                    if ui
                                        .selectable_value(
                                            &mut self.buffer_frames,
                                            sz,
                                            format!("{sz} smp ({ms:.1} ms)"),
                                        )
                                        .clicked()
                                    {
                                        reopen_needed = true;
                                    }
                                }
                            });
                        ui.end_row();
                    });

                if self.status.running {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "Active: {}  |  {} Hz  |  {} smp  |  {:.1} ms RT  |  Underruns: {}",
                            self.status.driver_id,
                            self.status.sample_rate,
                            self.status.buffer_frames,
                            self.status.latency_ms,
                            self.status.underruns,
                        ))
                        .monospace()
                        .size(10.0)
                        .color(if self.status.underruns > 0 {
                            ACCENT_AMBER
                        } else {
                            TEXT_MUTED
                        }),
                    );
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Refresh Devices").clicked() {
                        self.refresh_devices();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let lbl = if self.status.running {
                            "Restart Audio"
                        } else {
                            "Start Audio"
                        };
                        if ui.button(RichText::new(lbl).strong()).clicked() {
                            self.start_audio();
                        }
                    });
                });
            });

        if reopen_needed && self.status.running {
            self.start_audio();
        }
        self.show_audio_settings = open;
    }

    fn render_add_pedal_window(&mut self, ctx: &egui::Context) {
        if !self.show_add_pedal {
            return;
        }
        let mut open = self.show_add_pedal;
        let mut added_kind: Option<&'static str> = None;

        egui::Window::new("Add Pedal to Chain")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(480.0)
            .show(ctx, |ui| {
                for category in [
                    PedalCategory::Dynamics,
                    PedalCategory::Drive,
                    PedalCategory::Modulation,
                ] {
                    ui.label(RichText::new(category.label()).strong().color(ACCENT_CYAN));
                    ui.horizontal_wrapped(|ui| {
                        for def in PEDAL_CATALOG.iter().filter(|p| p.category == category) {
                            let btn = egui::Button::new(
                                RichText::new(format!("{} {}", def.brand, def.name))
                                    .color(TEXT_PRIMARY)
                                    .size(11.5),
                            )
                            .fill(BG_ELEVATED)
                            .stroke(Stroke::new(1.2_f32, def.tile_accent()))
                            .min_size(Vec2::new(146.0, 28.0));
                            if ui.add(btn).clicked() {
                                added_kind = Some(def.kind);
                            }
                        }
                    });
                    ui.add_space(6.0);
                }
            });

        if let Some(kind) = added_kind {
            let id = self.next_pedal_id;
            self.next_pedal_id += 1;
            let idx = self.insert_index.min(self.chain.len());
            self.chain
                .insert(idx, ChainBlock::Pedal(PedalSlot::new(id, kind, None)));
            self.selected_id = id;
            self.pedals_dirty = true;
            open = false;
        }
        self.show_add_pedal = open;
    }
}

fn find_asset_by_stem(assets: &[DiscoveredAsset], stem: &str) -> Option<PathBuf> {
    assets
        .iter()
        .find(|a| {
            a.path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s == stem)
        })
        .map(|a| a.path.clone())
}
