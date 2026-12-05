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
use rig_core::metronome::{
    ClickSound, MAX_BPM, MIN_BPM, MetronomeConfig, MetronomeSubdivision, NoteDuration,
    TimeSignature,
};
use rig_core::pitch::{NativePitchEvent, midi_note_name, pitch_relative_to_a4};
use rig_core::rig::chain::RigParams;
use rig_core::rig::engine::{
    LiveRigDriverOption, LiveRigStartConfig, LiveRigStatus, list_live_rig_drivers,
};
use rig_core::rig::gate::{INPUT_GATE_MAX_DB, INPUT_GATE_MIN_DB, INPUT_GATE_OFF_DB};

use crate::catalog::{
    DiscoveredAsset, PEDAL_CATALOG, PedalCategory, PedalPosition, PedalSlot, RigPresetFile,
    discover_bundled_assets, find_pedal_def, pedal_sync_meta,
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

    // Master metronome & tempo sync
    metronome: MetronomeConfig,
    metronome_dirty: bool,
    tap_times: Vec<Instant>,

    // Native chromatic tuner (window + bottom-right live bar)
    show_tuner_window: bool,
    live_tuner_enabled: bool,
    tuner_mode_hz: bool,
    tuner_a4_hz: f64,
    tuner_mute: bool,
    tuner_pre_mute_output_open: bool,
    tuner_smoothed_cents: f32,
    tuner_held_pitch: Option<(NativePitchEvent, Instant)>,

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
        let metronome = MetronomeConfig::default();
        controller.set_params(params);
        controller.set_metronome(metronome);
        controller.set_tuner_active(true);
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
            metronome,
            metronome_dirty: false,
            tap_times: Vec::new(),
            show_tuner_window: false,
            live_tuner_enabled: true,
            tuner_mode_hz: false,
            tuner_a4_hz: 440.0,
            tuner_mute: false,
            tuner_pre_mute_output_open: false,
            tuner_smoothed_cents: 0.0,
            tuner_held_pitch: None,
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
        if self.metronome_dirty {
            self.controller.set_metronome(self.metronome);
            self.metronome_dirty = false;
        }

        // Smooth tuner pitch with ~900 ms note hold so the needle glides cleanly.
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
            metronome: MetronomeConfig {
                playing: false,
                ..self.metronome
            },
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
        self.render_metronome_bar(ctx);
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
        self.render_tuner_window(ctx);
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
        let pedal_sync_sub = match block {
            ChainBlock::Pedal(slot) => pedal_sync_meta(&slot.kind).and_then(|(_, default_div)| {
                let synced = slot.params.get("sync").copied().unwrap_or(0.0) >= 0.5;
                synced.then(|| {
                    let idx = slot
                        .params
                        .get("syncDiv")
                        .copied()
                        .unwrap_or(default_div.as_index() as f64)
                        .round()
                        .max(0.0) as usize;
                    format!("SYNC {}", NoteDuration::from_index(idx).label())
                })
            }),
            _ => None,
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
                    subtitle: pedal_sync_sub.as_deref().unwrap_or(def.brand),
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

    fn handle_tap_tempo(&mut self) {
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
                }
            }
        }
    }

    fn count_synced_pedals(&self) -> usize {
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

    fn sync_tuner_active(&self) {
        self.controller
            .set_tuner_active(self.live_tuner_enabled || self.show_tuner_window);
    }

    fn set_tuner_mute(&mut self, mute: bool) {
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

    fn active_tuner_readout(&self) -> Option<(&'static str, f64, f64, f32, bool)> {
        let (ev, _) = self.tuner_held_pitch?;
        let (midi, cents, target_hz) = pitch_relative_to_a4(ev.frequency, self.tuner_a4_hz);
        let smooth = self.tuner_smoothed_cents.clamp(-50.0, 50.0);
        let in_tune = cents.abs() <= 2.0 && smooth.abs() <= 2.0;
        Some((
            midi_note_name(midi),
            ev.frequency,
            target_hz,
            smooth,
            in_tune,
        ))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Compact transport bar housing aligned metronome controls on the left and live tuner on the right"
    )]
    fn render_metronome_bar(&mut self, ctx: &egui::Context) {
        const CTRL_H: f32 = 20.0;
        const CTRL_R: CornerRadius = CornerRadius::same(4);

        egui::TopBottomPanel::bottom("qc_metronome_bar")
            .exact_height(28.0)
            .frame(
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER_DIM))
                    .inner_margin(Margin::symmetric(10, 4)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().interact_size = Vec2::new(20.0, CTRL_H);
                ui.spacing_mut().button_padding = Vec2::new(6.0, 0.0);
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 0.0);
                ui.spacing_mut().slider_width = 58.0;

                ui.horizontal_centered(|ui| {
                    // Compact Click Play / Stop button
                    let playing = self.metronome.playing;
                    let click_btn = egui::Button::new(
                        RichText::new(if playing { "■ CLICK" } else { "▶ CLICK" })
                            .monospace()
                            .strong()
                            .size(10.0)
                            .color(if playing { ACCENT_GREEN } else { TEXT_PRIMARY }),
                    )
                    .fill(if playing {
                        Color32::from_rgb(16, 46, 32)
                    } else {
                        BG_ELEVATED
                    })
                    .stroke(Stroke::new(
                        1.0_f32,
                        if playing { ACCENT_GREEN } else { BORDER_DIM },
                    ))
                    .corner_radius(CTRL_R)
                    .min_size(Vec2::new(64.0, CTRL_H));
                    if ui.add(click_btn).clicked() {
                        self.metronome.playing = !playing;
                        self.metronome_dirty = true;
                    }

                    // Beat indicator LEDs (vertically centered)
                    let beats = self.metronome.time_sig.numerator.clamp(1, 12);
                    let active_beat = self.status.metronome.beat_in_bar;
                    let live_playing = self.status.running && self.status.metronome.playing;
                    ui.add_space(2.0);
                    for b in 0..beats {
                        let is_active = live_playing && active_beat == b;
                        let color = if b == 0 { ACCENT_AMBER } else { ACCENT_CYAN };
                        led_dot(ui, is_active, color, if b == 0 { 3.5 } else { 2.8 });
                    }

                    ui.add_space(2.0);
                    ui.separator();
                    ui.add_space(2.0);

                    // BPM − / DragValue / + / TAP (all uniform 20px height)
                    let minus_btn = egui::Button::new(
                        RichText::new("−")
                            .monospace()
                            .strong()
                            .size(11.0)
                            .color(TEXT_PRIMARY),
                    )
                    .fill(BG_ELEVATED)
                    .stroke(Stroke::new(1.0_f32, BORDER_DIM))
                    .corner_radius(CTRL_R)
                    .min_size(Vec2::new(20.0, CTRL_H));
                    if ui.add(minus_btn).clicked() {
                        self.metronome.bpm = (self.metronome.bpm - 1.0).clamp(MIN_BPM, MAX_BPM);
                        self.metronome_dirty = true;
                    }

                    let mut bpm = self.metronome.bpm;
                    if ui
                        .add_sized(
                            Vec2::new(64.0, CTRL_H),
                            egui::DragValue::new(&mut bpm)
                                .range(MIN_BPM..=MAX_BPM)
                                .speed(0.5)
                                .fixed_decimals(0)
                                .suffix(" BPM"),
                        )
                        .changed()
                    {
                        self.metronome.bpm = bpm.clamp(MIN_BPM, MAX_BPM);
                        self.metronome_dirty = true;
                    }

                    let plus_btn = egui::Button::new(
                        RichText::new("+")
                            .monospace()
                            .strong()
                            .size(11.0)
                            .color(TEXT_PRIMARY),
                    )
                    .fill(BG_ELEVATED)
                    .stroke(Stroke::new(1.0_f32, BORDER_DIM))
                    .corner_radius(CTRL_R)
                    .min_size(Vec2::new(20.0, CTRL_H));
                    if ui.add(plus_btn).clicked() {
                        self.metronome.bpm = (self.metronome.bpm + 1.0).clamp(MIN_BPM, MAX_BPM);
                        self.metronome_dirty = true;
                    }

                    let tap_btn = egui::Button::new(
                        RichText::new("TAP")
                            .monospace()
                            .strong()
                            .size(9.5)
                            .color(ACCENT_AMBER),
                    )
                    .fill(BG_ELEVATED)
                    .stroke(Stroke::new(1.0_f32, BORDER_DIM))
                    .corner_radius(CTRL_R)
                    .min_size(Vec2::new(34.0, CTRL_H));
                    if ui
                        .add(tap_btn)
                        .on_hover_text("Tap repeatedly to set master BPM")
                        .clicked()
                    {
                        self.handle_tap_tempo();
                    }

                    ui.add_space(2.0);
                    ui.separator();
                    ui.add_space(2.0);

                    // Time signature (2/4, 3/4, 4/4, 5/4, 6/8, 7/8, 9/8, 12/8)
                    egui::ComboBox::from_id_salt("met_time_sig")
                        .width(46.0)
                        .selected_text(
                            RichText::new(self.metronome.time_sig.label())
                                .monospace()
                                .size(10.5),
                        )
                        .show_ui(ui, |ui| {
                            for &ts in TimeSignature::PRESETS {
                                if ui
                                    .selectable_value(&mut self.metronome.time_sig, ts, ts.label())
                                    .changed()
                                {
                                    self.metronome_dirty = true;
                                }
                            }
                        });

                    // Click subdivision (1x, 2x, 3x T, 4x)
                    egui::ComboBox::from_id_salt("met_subdiv")
                        .width(52.0)
                        .selected_text(
                            RichText::new(self.metronome.subdivision.label())
                                .monospace()
                                .size(10.5),
                        )
                        .show_ui(ui, |ui| {
                            for &sub in MetronomeSubdivision::ALL {
                                if ui
                                    .selectable_value(
                                        &mut self.metronome.subdivision,
                                        sub,
                                        sub.label(),
                                    )
                                    .changed()
                                {
                                    self.metronome_dirty = true;
                                }
                            }
                        });

                    // Click timbre
                    egui::ComboBox::from_id_salt("met_sound")
                        .width(64.0)
                        .selected_text(
                            RichText::new(self.metronome.sound.label())
                                .monospace()
                                .size(10.5),
                        )
                        .show_ui(ui, |ui| {
                            for &snd in ClickSound::ALL {
                                if ui
                                    .selectable_value(&mut self.metronome.sound, snd, snd.label())
                                    .changed()
                                {
                                    self.metronome_dirty = true;
                                }
                            }
                        });

                    // Click volume
                    ui.add_space(2.0);
                    ui.label(RichText::new("VOL").monospace().size(9.5).color(TEXT_MUTED));
                    let mut vol_pct = (self.metronome.volume * 100.0).round();
                    if ui
                        .add(
                            egui::Slider::new(&mut vol_pct, 0.0..=100.0)
                                .show_value(false)
                                .clamping(egui::SliderClamping::Always),
                        )
                        .on_hover_text(format!("Click volume: {vol_pct:.0}%"))
                        .changed()
                    {
                        self.metronome.volume = (vol_pct / 100.0).clamp(0.0, 1.0);
                        self.metronome_dirty = true;
                    }

                    // Right side: Live Tuner strip + FX Sync badge
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.render_live_tuner_strip(ui, CTRL_H, CTRL_R);

                        let synced_count = self.count_synced_pedals();
                        if synced_count > 0 {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("SYNC {synced_count}"))
                                    .monospace()
                                    .strong()
                                    .size(9.5)
                                    .color(ACCENT_CYAN),
                            );
                        }
                        if self.metronome.playing && !self.status.running {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Audio Off")
                                    .monospace()
                                    .size(9.5)
                                    .color(ACCENT_AMBER),
                            );
                        }
                    });
                });
            });
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Compact bottom-right live tuner widget with custom-painted center target ring and sliding pitch dot"
    )]
    fn render_live_tuner_strip(&mut self, ui: &mut Ui, ctrl_h: f32, ctrl_r: CornerRadius) {
        if !self.live_tuner_enabled {
            let btn = egui::Button::new(
                RichText::new("TUNER")
                    .monospace()
                    .strong()
                    .size(10.0)
                    .color(if self.show_tuner_window {
                        ACCENT_CYAN
                    } else {
                        TEXT_SECONDARY
                    }),
            )
            .fill(BG_ELEVATED)
            .stroke(Stroke::new(
                1.0_f32,
                if self.show_tuner_window {
                    ACCENT_CYAN
                } else {
                    BORDER_DIM
                },
            ))
            .corner_radius(ctrl_r)
            .min_size(Vec2::new(56.0, ctrl_h));
            if ui.add(btn).on_hover_text("Open Chromatic Tuner").clicked() {
                self.show_tuner_window = !self.show_tuner_window;
                if !self.show_tuner_window {
                    self.set_tuner_mute(false);
                }
                self.sync_tuner_active();
            }
            return;
        }

        let (rect, resp) = ui.allocate_exact_size(Vec2::new(118.0, ctrl_h), Sense::click());
        let p = ui.painter();
        let bg = if self.show_tuner_window {
            Color32::from_rgb(20, 32, 40)
        } else if resp.hovered() {
            BG_ELEVATED
        } else {
            Color32::from_rgb(16, 17, 20)
        };
        let border = if self.show_tuner_window {
            ACCENT_CYAN
        } else if resp.hovered() {
            Color32::from_rgb(76, 82, 92)
        } else {
            BORDER_DIM
        };
        p.rect_filled(rect, ctrl_r, bg);
        p.rect_stroke(
            rect,
            ctrl_r,
            Stroke::new(1.0_f32, border),
            egui::StrokeKind::Inside,
        );

        let readout = self.active_tuner_readout();
        let (note_str, note_color) = match readout {
            Some((name, _, _, _, true)) => (name, ACCENT_GREEN),
            Some((name, _, _, _, false)) => (name, TEXT_PRIMARY),
            None => ("--", TEXT_MUTED),
        };

        // Note name on the left of the mini live tuner
        p.text(
            egui::pos2(rect.left() + 17.0, rect.center().y),
            egui::Align2::CENTER_CENTER,
            note_str,
            egui::FontId::monospace(11.5),
            note_color,
        );

        // Mini dot gauge on the right (NeuralDSP style: · · ● · · with sliding indicator dot)
        let track_left = rect.left() + 36.0;
        let track_right = rect.right() - 10.0;
        let track_mid = f32::midpoint(track_left, track_right);
        let track_half = (track_right - track_left) * 0.5;
        let cy = rect.center().y;

        // Subtle scale ticks at -50, -25, +25, +50
        for frac in [-1.0_f32, -0.5, 0.5, 1.0] {
            let x = track_mid + frac * track_half;
            p.line_segment(
                [egui::pos2(x, cy - 2.0), egui::pos2(x, cy + 2.0)],
                Stroke::new(1.0_f32, Color32::from_rgb(96, 102, 114)),
            );
        }
        // Clear center target ring + top/bottom notch so dead-center is unmistakable
        p.line_segment(
            [
                egui::pos2(track_mid, cy - 7.0),
                egui::pos2(track_mid, cy - 4.5),
            ],
            Stroke::new(1.2_f32, Color32::from_rgb(160, 166, 178)),
        );
        p.line_segment(
            [
                egui::pos2(track_mid, cy + 4.5),
                egui::pos2(track_mid, cy + 7.0),
            ],
            Stroke::new(1.2_f32, Color32::from_rgb(160, 166, 178)),
        );
        p.circle_filled(
            egui::pos2(track_mid, cy),
            4.2,
            Color32::from_rgb(30, 32, 38),
        );
        p.circle_stroke(
            egui::pos2(track_mid, cy),
            4.2,
            Stroke::new(
                1.2_f32,
                if readout.is_some_and(|r| r.4) {
                    ACCENT_GREEN
                } else {
                    Color32::from_rgb(148, 154, 166)
                },
            ),
        );

        // Live sliding pitch indicator dot (always visible, including right inside center ring)
        if let Some((_, _, _, smooth_cents, in_tune)) = readout {
            let norm = (smooth_cents / 50.0).clamp(-1.0, 1.0);
            let dot_x = track_mid + norm * track_half;
            let dot_color = if in_tune {
                ACCENT_GREEN
            } else if smooth_cents.abs() <= 10.0 {
                ACCENT_AMBER
            } else {
                Color32::from_rgb(240, 244, 250)
            };
            p.circle_filled(egui::pos2(dot_x, cy), 3.4, dot_color);
        }

        if resp
            .on_hover_text("Live Tuner — click to open Tuner window")
            .clicked()
        {
            self.show_tuner_window = !self.show_tuner_window;
            if !self.show_tuner_window {
                self.set_tuner_mute(false);
            }
            self.sync_tuner_active();
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Floating NeuralDSP-style chromatic tuner window with custom header, horizontal gauge, mode toggle, live switch, and A4 calibration"
    )]
    fn render_tuner_window(&mut self, ctx: &egui::Context) {
        if !self.show_tuner_window {
            return;
        }

        let mut close_requested = false;
        let mut toggle_mute = false;

        egui::Window::new("Tuner")
            .id(egui::Id::new("qc_tuner_window"))
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .fixed_size(Vec2::new(500.0, 268.0))
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(28, 29, 32))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(56, 58, 64)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(0)),
            )
            .show(ctx, |ui| {
                // Header bar: "Tuner" on left, Mute speaker + Close X on right
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Tuner")
                                    .size(14.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                // Close button
                                let (x_rect, x_resp) =
                                    ui.allocate_exact_size(Vec2::new(22.0, 22.0), Sense::click());
                                let x_col = if x_resp.hovered() {
                                    TEXT_PRIMARY
                                } else {
                                    TEXT_SECONDARY
                                };
                                let c = x_rect.center();
                                let d = 5.0;
                                ui.painter().line_segment(
                                    [egui::pos2(c.x - d, c.y - d), egui::pos2(c.x + d, c.y + d)],
                                    Stroke::new(1.4_f32, x_col),
                                );
                                ui.painter().line_segment(
                                    [egui::pos2(c.x + d, c.y - d), egui::pos2(c.x - d, c.y + d)],
                                    Stroke::new(1.4_f32, x_col),
                                );
                                if x_resp.on_hover_text("Close Tuner").clicked() {
                                    close_requested = true;
                                }

                                ui.add_space(10.0);

                                // Mute output speaker button
                                let (spk_rect, spk_resp) =
                                    ui.allocate_exact_size(Vec2::new(24.0, 22.0), Sense::click());
                                let spk_col = if self.tuner_mute {
                                    ACCENT_RED
                                } else if spk_resp.hovered() {
                                    TEXT_PRIMARY
                                } else {
                                    TEXT_SECONDARY
                                };
                                let sc = spk_rect.center();
                                // Speaker body + cone
                                let pts = vec![
                                    egui::pos2(sc.x - 6.0, sc.y - 2.5),
                                    egui::pos2(sc.x - 2.5, sc.y - 2.5),
                                    egui::pos2(sc.x + 2.0, sc.y - 6.0),
                                    egui::pos2(sc.x + 2.0, sc.y + 6.0),
                                    egui::pos2(sc.x - 2.5, sc.y + 2.5),
                                    egui::pos2(sc.x - 6.0, sc.y + 2.5),
                                ];
                                ui.painter().add(egui::Shape::closed_line(
                                    pts,
                                    Stroke::new(1.3_f32, spk_col),
                                ));
                                if self.tuner_mute {
                                    ui.painter().line_segment(
                                        [
                                            egui::pos2(sc.x - 7.0, sc.y - 7.0),
                                            egui::pos2(sc.x + 7.0, sc.y + 7.0),
                                        ],
                                        Stroke::new(1.5_f32, ACCENT_RED),
                                    );
                                } else {
                                    ui.painter().line_segment(
                                        [
                                            egui::pos2(sc.x + 5.0, sc.y - 3.0),
                                            egui::pos2(sc.x + 5.0, sc.y + 3.0),
                                        ],
                                        Stroke::new(1.2_f32, spk_col),
                                    );
                                }
                                if spk_resp
                                    .on_hover_text(if self.tuner_mute {
                                        "Unmute rig output"
                                    } else {
                                        "Mute rig output while tuning"
                                    })
                                    .clicked()
                                {
                                    toggle_mute = true;
                                }
                            });
                        });
                    });

                // Divider line under header
                let div_rect = ui.allocate_space(Vec2::new(ui.available_width(), 1.0)).1;
                ui.painter().line_segment(
                    [div_rect.left_center(), div_rect.right_center()],
                    Stroke::new(1.0_f32, Color32::from_rgb(16, 17, 19)),
                );

                // Center tuning stage
                let stage_size = Vec2::new(ui.available_width(), 168.0);
                let (stage_rect, _) = ui.allocate_exact_size(stage_size, Sense::hover());
                let p = ui.painter();
                let pad_x = 24.0;
                let track_left = stage_rect.left() + pad_x;
                let track_right = stage_rect.right() - pad_x;
                let track_mid = stage_rect.center().x;
                let track_y = stage_rect.center().y - 2.0;
                let circle_r = 35.0;

                // -50 / +50 scale labels
                p.text(
                    egui::pos2(track_left, stage_rect.top() + 20.0),
                    egui::Align2::LEFT_CENTER,
                    if self.tuner_mode_hz { "-Hz" } else { "-50" },
                    egui::FontId::proportional(11.5),
                    TEXT_MUTED,
                );
                p.text(
                    egui::pos2(track_right, stage_rect.top() + 20.0),
                    egui::Align2::RIGHT_CENTER,
                    if self.tuner_mode_hz { "+Hz" } else { "+50" },
                    egui::FontId::proportional(11.5),
                    TEXT_MUTED,
                );

                // Horizontal reference line (left and right of center circle) + fixed center notches
                p.line_segment(
                    [
                        egui::pos2(track_left, track_y),
                        egui::pos2(track_mid - circle_r, track_y),
                    ],
                    Stroke::new(1.5_f32, Color32::from_rgb(175, 180, 190)),
                );
                p.line_segment(
                    [
                        egui::pos2(track_mid + circle_r, track_y),
                        egui::pos2(track_right, track_y),
                    ],
                    Stroke::new(1.5_f32, Color32::from_rgb(175, 180, 190)),
                );
                p.line_segment(
                    [
                        egui::pos2(track_mid, track_y - circle_r - 12.0),
                        egui::pos2(track_mid, track_y - circle_r - 3.0),
                    ],
                    Stroke::new(1.5_f32, Color32::from_rgb(130, 136, 148)),
                );
                p.line_segment(
                    [
                        egui::pos2(track_mid, track_y + circle_r + 3.0),
                        egui::pos2(track_mid, track_y + circle_r + 12.0),
                    ],
                    Stroke::new(1.5_f32, Color32::from_rgb(130, 136, 148)),
                );

                let readout = self.active_tuner_readout();

                // Center note circle
                let (ring_color, fill_color, note_text, sub_text) = match readout {
                    Some((name, freq, target_hz, smooth_cents, in_tune)) => {
                        let ring = if in_tune {
                            ACCENT_GREEN
                        } else if smooth_cents.abs() <= 10.0 {
                            ACCENT_AMBER
                        } else {
                            Color32::from_rgb(230, 232, 238)
                        };
                        let fill = if in_tune {
                            Color32::from_rgb(16, 46, 30)
                        } else {
                            Color32::from_rgb(18, 19, 22)
                        };
                        let sub = if self.tuner_mode_hz {
                            let diff = freq - target_hz;
                            format!("{freq:.1} Hz ({diff:+.1} Hz)")
                        } else {
                            format!("{smooth_cents:+.1} cents")
                        };
                        (ring, fill, name, sub)
                    }
                    None => (
                        Color32::from_rgb(220, 222, 228),
                        Color32::from_rgb(18, 19, 22),
                        "",
                        if self.status.running {
                            "Play a string".to_string()
                        } else {
                            "Start audio to tune".to_string()
                        },
                    ),
                };

                p.circle_filled(egui::pos2(track_mid, track_y), circle_r, fill_color);
                p.circle_stroke(
                    egui::pos2(track_mid, track_y),
                    circle_r,
                    Stroke::new(2.0_f32, ring_color),
                );

                // High-contrast sliding cursor: always visible across -50..+50 including inside the center circle
                if let Some((_, _, _, smooth_cents, in_tune)) = readout {
                    let norm = (smooth_cents / 50.0).clamp(-1.0, 1.0);
                    let marker_x = track_mid + norm * ((track_right - track_left) * 0.5);
                    let col = if in_tune {
                        ACCENT_GREEN
                    } else if smooth_cents.abs() <= 10.0 {
                        ACCENT_AMBER
                    } else {
                        Color32::from_rgb(245, 248, 255)
                    };
                    let dx = (marker_x - track_mid).abs();
                    if dx > circle_r {
                        p.line_segment(
                            [
                                egui::pos2(marker_x, track_y - 22.0),
                                egui::pos2(marker_x, track_y + 22.0),
                            ],
                            Stroke::new(3.0_f32, col),
                        );
                        p.circle_filled(egui::pos2(marker_x, track_y), 5.5, col);
                    } else {
                        let rim_dy = (circle_r * circle_r - dx * dx).max(0.0).sqrt();
                        p.line_segment(
                            [
                                egui::pos2(marker_x, track_y - circle_r - 18.0),
                                egui::pos2(marker_x, track_y - rim_dy + 3.0),
                            ],
                            Stroke::new(3.0_f32, col),
                        );
                        p.line_segment(
                            [
                                egui::pos2(marker_x, track_y + rim_dy - 3.0),
                                egui::pos2(marker_x, track_y + circle_r + 18.0),
                            ],
                            Stroke::new(3.0_f32, col),
                        );
                        p.circle_filled(egui::pos2(marker_x, track_y - rim_dy), 4.0, col);
                        p.circle_filled(egui::pos2(marker_x, track_y + rim_dy), 4.0, col);
                    }
                }

                if !note_text.is_empty() {
                    p.text(
                        egui::pos2(track_mid, track_y),
                        egui::Align2::CENTER_CENTER,
                        note_text,
                        egui::FontId::proportional(24.0),
                        ring_color,
                    );
                }
                p.text(
                    egui::pos2(track_mid, track_y + circle_r + 24.0),
                    egui::Align2::CENTER_CENTER,
                    sub_text,
                    egui::FontId::monospace(11.0),
                    if readout.is_some_and(|r| r.4) {
                        ACCENT_GREEN
                    } else {
                        TEXT_MUTED
                    },
                );

                // Bottom controls row: [Cents | Hz]    [o Live Tuner]    [440.0]
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(20, 10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            // Segmented Cents | Hz control
                            egui::Frame::new()
                                .fill(Color32::from_rgb(20, 21, 24))
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(Margin::same(2))
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    let seg = |ui: &mut Ui, label: &str, active: bool| -> bool {
                                        let btn = egui::Button::new(
                                            RichText::new(label).size(11.5).strong().color(
                                                if active { TEXT_PRIMARY } else { TEXT_MUTED },
                                            ),
                                        )
                                        .fill(if active {
                                            Color32::from_rgb(44, 46, 52)
                                        } else {
                                            Color32::TRANSPARENT
                                        })
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(4))
                                        .min_size(Vec2::new(46.0, 22.0));
                                        ui.add(btn).clicked()
                                    };
                                    if seg(ui, "Cents", !self.tuner_mode_hz) {
                                        self.tuner_mode_hz = false;
                                    }
                                    if seg(ui, "Hz", self.tuner_mode_hz) {
                                        self.tuner_mode_hz = true;
                                    }
                                });

                            ui.add_space(76.0);

                            // Live Tuner pill switch
                            let (sw_rect, sw_resp) =
                                ui.allocate_exact_size(Vec2::new(34.0, 18.0), Sense::click());
                            let on = self.live_tuner_enabled;
                            let track_col = if on {
                                Color32::from_rgb(44, 156, 98)
                            } else {
                                Color32::from_rgb(16, 17, 20)
                            };
                            ui.painter().rect_filled(sw_rect, 9.0, track_col);
                            ui.painter().rect_stroke(
                                sw_rect,
                                9.0,
                                Stroke::new(1.0_f32, Color32::from_rgb(66, 70, 78)),
                                egui::StrokeKind::Inside,
                            );
                            let knob_x = if on {
                                sw_rect.right() - 9.0
                            } else {
                                sw_rect.left() + 9.0
                            };
                            ui.painter().circle_filled(
                                egui::pos2(knob_x, sw_rect.center().y),
                                6.5,
                                if on {
                                    TEXT_PRIMARY
                                } else {
                                    Color32::from_rgb(156, 160, 168)
                                },
                            );
                            if sw_resp.clicked() {
                                self.live_tuner_enabled = !self.live_tuner_enabled;
                                self.sync_tuner_active();
                            }
                            ui.add_space(4.0);
                            if ui
                                .add(
                                    egui::Label::new(
                                        RichText::new("Live Tuner")
                                            .size(12.0)
                                            .color(TEXT_SECONDARY),
                                    )
                                    .sense(Sense::click()),
                                )
                                .clicked()
                            {
                                self.live_tuner_enabled = !self.live_tuner_enabled;
                                self.sync_tuner_active();
                            }

                            // Right: A4 reference frequency (440.0 Hz)
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.add_sized(
                                    Vec2::new(66.0, 24.0),
                                    egui::DragValue::new(&mut self.tuner_a4_hz)
                                        .range(415.0..=466.0)
                                        .speed(0.2)
                                        .fixed_decimals(1),
                                )
                                .on_hover_text("A4 reference pitch (Hz)");
                            });
                        });
                    });
            });

        if toggle_mute {
            self.set_tuner_mute(!self.tuner_mute);
        }
        if close_requested {
            self.show_tuner_window = false;
            self.set_tuner_mute(false);
            self.sync_tuner_active();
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

    #[expect(
        clippy::too_many_lines,
        reason = "Pedal inspector deck including BPM-sync note-duration controls for time/LFO pedals"
    )]
    fn render_pedal_deck(&mut self, ui: &mut Ui, pedal_id: u64) {
        let mut pending: Option<GridAction> = None;
        let master_bpm = self.metronome.bpm;
        let master_ts = self.metronome.time_sig;

        let Some(ChainBlock::Pedal(slot)) = self.chain.iter_mut().find(|b| b.id() == pedal_id)
        else {
            self.selected_id = AMP_NODE_ID;
            return;
        };
        let def = find_pedal_def(&slot.kind);
        let sync_meta = pedal_sync_meta(&slot.kind);
        let mut is_synced =
            sync_meta.is_some() && slot.params.get("sync").copied().unwrap_or(0.0) >= 0.5;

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

            if let Some((_, default_div)) = sync_meta {
                ui.add_space(6.0);
                if toggle_pill(
                    ui,
                    is_synced,
                    if is_synced { "BPM SYNC" } else { "FREE" },
                    ACCENT_CYAN,
                )
                .on_hover_text("Toggle between free ms/Hz and master BPM note-duration sync")
                .clicked()
                {
                    is_synced = !is_synced;
                    slot.params
                        .insert("sync".to_string(), if is_synced { 1.0 } else { 0.0 });
                    slot.params
                        .entry("syncDiv".to_string())
                        .or_insert(default_div.as_index() as f64);
                    self.pedals_dirty = true;
                }
            }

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
                if is_synced
                    && let Some((sync_key, default_div)) = sync_meta
                    && knob.key == sync_key
                {
                    let div_entry = slot
                        .params
                        .entry("syncDiv".to_string())
                        .or_insert(default_div.as_index() as f64);
                    let mut idx_f = div_entry
                        .round()
                        .clamp(0.0, (NoteDuration::ALL.len() - 1) as f64);
                    let cur_dur = NoteDuration::from_index(idx_f as usize);
                    let sync_style = KnobStyle {
                        accent: if slot.enabled {
                            ACCENT_CYAN
                        } else {
                            TEXT_MUTED
                        },
                        ..style
                    };
                    if rotary_knob(
                        ui,
                        ("pedal_sync_div", pedal_id, knob.key),
                        "SYNC",
                        &mut idx_f,
                        0.0,
                        (NoteDuration::ALL.len() - 1) as f64,
                        default_div.as_index() as f64,
                        cur_dur.label(),
                        &sync_style,
                    )
                    .changed()
                    {
                        *div_entry = idx_f.round();
                        self.pedals_dirty = true;
                    }

                    let active_dur = NoteDuration::from_index(div_entry.round().max(0.0) as usize);
                    ui.vertical(|ui| {
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new("NOTE VALUE")
                                .monospace()
                                .size(9.5)
                                .color(TEXT_MUTED),
                        );
                        let mut selected = active_dur;
                        egui::ComboBox::from_id_salt(("pedal_sync_combo", pedal_id))
                            .width(86.0)
                            .selected_text(selected.label())
                            .show_ui(ui, |ui| {
                                for &dur in NoteDuration::ALL {
                                    if ui
                                        .selectable_value(&mut selected, dur, dur.label())
                                        .changed()
                                    {
                                        *div_entry = dur.as_index() as f64;
                                        self.pedals_dirty = true;
                                    }
                                }
                            });
                        let readout = if slot.kind == "delay" {
                            format!(
                                "{:.0} ms",
                                active_dur.seconds(master_bpm, master_ts) * 1000.0
                            )
                        } else {
                            format!("{:.2} Hz", active_dur.hz(master_bpm, master_ts))
                        };
                        ui.label(
                            RichText::new(format!("{readout} @ {master_bpm:.0} BPM"))
                                .monospace()
                                .size(10.0)
                                .color(ACCENT_CYAN),
                        );
                    });
                    ui.add_space(6.0);
                    continue;
                }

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
