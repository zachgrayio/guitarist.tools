//! Unified Quad Cortex / NeuralDSP-style signal-chain grid application.
//!
//! All blocks (Input Gate, Pedals, NAM Amp, Speaker Cab) live in ONE clean drag-and-drop chain.
//! Pedals placed before the NAM Amp automatically run Pre-Amp; pedals placed after automatically
//! run Post-Amp (FX Loop). Clicking any tile opens its controls in the bottom parameter deck.

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Margin, RichText, ScrollArea, Sense, Stroke, Ui,
    Vec2, ViewportCommand,
};
use rig_core::metronome::{
    ClickSound, MAX_BPM, MIN_BPM, MetronomeSubdivision, NoteDuration, TimeSignature,
};
use rig_core::rig::engine::LiveRigDriverOption;
use rig_core::rig::gate::{INPUT_GATE_MAX_DB, INPUT_GATE_MIN_DB, INPUT_GATE_OFF_DB};
use rig_core::rig::plugin_host::{ExternalPluginDescriptor, plugins_supported};
use rig_session::{
    AMP_NODE_ID, BUFFER_SIZES, CAB_NODE_ID, ChainBlock, GATE_NODE_ID, PEDAL_CATALOG, PedalCategory,
    PedalPosition, Rgb, RigPresetFile, RigSession, find_pedal_def, pedal_sync_meta,
};

use crate::tone3000::T3kFormatFilter;
use crate::tone3000_vm::Tone3000State;

use super::tone3000_ui::render_tone3000_window;
use super::widgets::{
    ACCENT_AMBER, ACCENT_CYAN, ACCENT_GREEN, ACCENT_RED, BG_CANVAS, BG_ELEVATED, BG_SURFACE,
    BORDER_DIM, KnobStyle, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, TileIcon, TileSpec,
    cortex_empty_slot, cortex_endpoint_node, cortex_grid_tile, cortex_wire, dsp_cpu_meter_bar,
    input_meter_bar, led_dot, paint_grid_backdrop, rotary_knob, toggle_pill,
};

const fn rgb(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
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

const ACCENT_PLUGIN: Color32 = Color32::from_rgb(192, 132, 252);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddBlockTab {
    Pedals,
    Plugins,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent egui modal visibility, dual-mode repaint, and screenshot flags"
)]
struct GuiState {
    show_audio_settings: bool,
    show_add_pedal: bool,
    show_save_preset: bool,
    save_preset_name: String,
    add_block_tab: AddBlockTab,
    plugin_search: String,
    plugin_param_filter: String,
    plugin_param_page: usize,
    drawer_user_height: Option<f32>,
    insert_index: usize,
    dual_mode: bool,
    screenshot_path: Option<PathBuf>,
    screenshot_frames: u32,
    screenshot_requested: bool,
}

pub struct RigGuiApp {
    session: Arc<Mutex<RigSession>>,
    tone3000: Arc<Mutex<Tone3000State>>,
    shutdown: Arc<AtomicBool>,
    ui: GuiState,
}

impl RigGuiApp {
    pub const fn new(
        session: Arc<Mutex<RigSession>>,
        tone3000: Arc<Mutex<Tone3000State>>,
        shutdown: Arc<AtomicBool>,
        screenshot_path: Option<PathBuf>,
        dual_mode: bool,
    ) -> Self {
        Self {
            session,
            tone3000,
            shutdown,
            ui: GuiState {
                show_audio_settings: false,
                show_add_pedal: false,
                show_save_preset: false,
                save_preset_name: String::new(),
                add_block_tab: AddBlockTab::Pedals,
                plugin_search: String::new(),
                plugin_param_filter: String::new(),
                plugin_param_page: 0,
                drawer_user_height: None,
                insert_index: 2,
                dual_mode,
                screenshot_path,
                screenshot_frames: 0,
                screenshot_requested: false,
            },
        }
    }
}

struct GuiFrame<'a> {
    session: &'a mut RigSession,
    t3k: &'a mut Tone3000State,
    ui: &'a mut GuiState,
}

impl Deref for GuiFrame<'_> {
    type Target = RigSession;
    fn deref(&self) -> &Self::Target {
        self.session
    }
}

impl DerefMut for GuiFrame<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.session
    }
}

impl GuiFrame<'_> {
    fn handle_screenshot_capture(&mut self, ctx: &egui::Context) {
        let Some(ref out_path) = self.ui.screenshot_path else {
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
        self.ui.screenshot_frames += 1;
        if self.ui.screenshot_frames >= 4 && !self.ui.screenshot_requested {
            self.ui.screenshot_requested = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default()));
        }
        ctx.request_repaint();
    }

    fn apply_grid_action(&mut self, action: GridAction) {
        match action {
            GridAction::Select(id) => self.selected_id = id,
            GridAction::ToggleBypass(id) => self.toggle_bypass(id),
            GridAction::MoveRelative {
                dragged_id,
                target_id,
                after,
            } => {
                self.move_relative(dragged_id, target_id, after);
                self.selected_id = dragged_id;
            }
            GridAction::StepOrder { id, delta } => self.step_order(id, delta),
            GridAction::RemovePedal(id) => self.remove_pedal(id),
            GridAction::OpenAddAt(idx) => {
                self.ui.insert_index = idx.min(self.chain.len());
                self.ui.show_add_pedal = true;
            }
        }
    }

    fn save_preset_dialog(&mut self) {
        let default_slug: String = self
            .preset_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let default_file = format!("{}.json", default_slug.trim_matches('-'));
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Rig Preset JSON", &["json"])
            .set_file_name(if default_file == ".json" {
                "my-nam-rig.json".to_string()
            } else {
                default_file
            })
            .save_file()
        else {
            return;
        };
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Preset")
            .to_string();
        let preset = self.build_preset(name);
        match serde_json::to_string_pretty(&preset)
            .map_err(|e| format!("Serialize error: {e}"))
            .and_then(|json| std::fs::write(&path, json).map_err(|e| format!("Write error: {e}")))
        {
            Ok(()) => {
                self.set_toast(format!("Exported preset {}", path.display()));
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
            Ok(preset) => self.apply_preset(preset),
            Err(err) => self.last_error = Some(format!("Failed to load preset: {err}")),
        }
    }
}

impl eframe::App for RigGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.shutdown.load(Ordering::Relaxed) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        let Ok(mut guard) = self.session.lock() else {
            return;
        };
        let Ok(mut t3k_guard) = self.tone3000.lock() else {
            return;
        };
        let mut frame = GuiFrame {
            session: &mut guard,
            t3k: &mut t3k_guard,
            ui: &mut self.ui,
        };
        frame.poll();
        frame.t3k.poll_and_apply(frame.session);
        frame.handle_screenshot_capture(ctx);

        let any_plugin_ui_open = frame
            .chain
            .iter()
            .any(|b| matches!(b, ChainBlock::Plugin(p) if frame.is_plugin_ui_open(p.id)));
        if frame.status.running || frame.busy_audio {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if frame.ui.dual_mode || any_plugin_ui_open {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if frame.t3k.open_gui {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        frame.render_top_bar(ctx);
        frame.render_metronome_bar(ctx);
        frame.render_bottom_deck(ctx);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG_CANVAS)
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                if let Some(ref err) = frame.last_error.clone() {
                    frame.render_error_banner(ui, err);
                    ui.add_space(10.0);
                }
                if frame.status.running
                    && !frame.status.output_open
                    && !frame.status.input_is_interface
                {
                    frame.render_feedback_safety_banner(ui);
                    ui.add_space(10.0);
                }

                frame.render_unified_grid(ui);
            });

        frame.render_audio_settings_window(ctx);
        frame.render_add_pedal_window(ctx);
        frame.render_save_preset_window(ctx);
        frame.render_tuner_window(ctx);
        let active_model = frame.active_model_path.clone();
        let active_ir = frame.active_ir_path.clone();
        let t3k_ui_actions =
            render_tone3000_window(frame.t3k, ctx, active_model.as_ref(), active_ir.as_ref());
        frame.t3k.apply_actions(t3k_ui_actions, frame.session);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

impl GuiFrame<'_> {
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
                    input_meter_bar(ui, self.peak_smoothed, 112.0, 12.0);
                    ui.separator();

                    let cpu_col = if self.cpu_smoothed >= 80.0 {
                        ACCENT_RED
                    } else if self.cpu_smoothed >= 50.0 {
                        ACCENT_AMBER
                    } else if self.status.running {
                        ACCENT_GREEN
                    } else {
                        TEXT_MUTED
                    };
                    ui.label(
                        RichText::new("DSP")
                            .monospace()
                            .size(10.0)
                            .color(TEXT_MUTED),
                    );
                    dsp_cpu_meter_bar(ui, self.cpu_smoothed, self.cpu_peak_hold, 68.0, 12.0);
                    ui.label(
                        RichText::new(format!("{:4.1}%", self.cpu_smoothed))
                            .monospace()
                            .size(10.5)
                            .color(cpu_col),
                    );
                    ui.separator();

                    // Preset selector pill
                    let preset_pill = if self.active_user_preset_path.is_some() {
                        format!("★ {}", self.preset_name)
                    } else {
                        self.preset_name.clone()
                    };
                    ui.menu_button(
                        RichText::new(preset_pill)
                            .strong()
                            .size(12.0)
                            .color(TEXT_PRIMARY),
                        |ui| {
                            ui.set_min_width(240.0);
                            let is_user_preset = self.active_user_preset_path.is_some();
                            if ui
                                .add_enabled(
                                    is_user_preset,
                                    egui::Button::new(if is_user_preset {
                                        format!("Save \"{}\"", self.preset_name)
                                    } else {
                                        "Save (Factory Read-Only)".to_string()
                                    }),
                                )
                                .on_disabled_hover_text(
                                    "Factory and checked-in presets are read-only — use Save As New Preset",
                                )
                                .clicked()
                            {
                                if let Err(err) = self.overwrite_active_user_preset() {
                                    self.last_error = Some(err);
                                }
                                ui.close_menu();
                            }
                            if ui.button("Save As New Preset...").clicked() {
                                self.ui.save_preset_name = if is_user_preset {
                                    format!("{} Copy", self.preset_name)
                                } else {
                                    format!("{} Custom", self.preset_name)
                                };
                                self.ui.show_save_preset = true;
                                ui.close_menu();
                            }

                            let user_list = self.user_presets.clone();
                            let active_path = self.active_user_preset_path.clone();
                            if !user_list.is_empty() {
                                ui.separator();
                                ui.label(
                                    RichText::new("USER PRESETS")
                                        .size(9.5)
                                        .strong()
                                        .color(ACCENT_AMBER),
                                );
                                for up in &user_list {
                                    let is_active = active_path.as_ref() == Some(&up.path);
                                    ui.horizontal(|ui| {
                                        let label = if is_active {
                                            format!("● {}", up.name)
                                        } else {
                                            up.name.clone()
                                        };
                                        if ui
                                            .button(RichText::new(label).color(if is_active {
                                                ACCENT_CYAN
                                            } else {
                                                TEXT_PRIMARY
                                            }))
                                            .clicked()
                                        {
                                            if let Err(err) = self.load_user_preset(&up.path) {
                                                self.last_error = Some(err);
                                            }
                                            ui.close_menu();
                                        }
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if ui
                                                .small_button(RichText::new("×").color(ACCENT_RED))
                                                .on_hover_text("Delete user preset")
                                                .clicked()
                                                && let Err(err) = self.delete_user_preset(&up.path)
                                            {
                                                self.last_error = Some(err);
                                            }
                                        });
                                    });
                                }
                            }

                            ui.separator();
                            ui.label(
                                RichText::new("FACTORY PRESETS (READ-ONLY)")
                                    .size(9.5)
                                    .strong()
                                    .color(TEXT_MUTED),
                            );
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
                            if ui.button("Import Preset JSON...").clicked() {
                                self.load_preset_dialog();
                                ui.close_menu();
                            }
                            if ui.button("Export Preset JSON...").clicked() {
                                self.save_preset_dialog();
                                ui.close_menu();
                            }
                        },
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Audio").clicked() {
                            self.refresh_devices();
                            self.ui.show_audio_settings = !self.ui.show_audio_settings;
                        }

                        // Compact Master Output slider right in top bar (0%..150%, default 80%)
                        let mut vol_pct = self.params.volume * 100.0;
                        ui.label(
                            RichText::new(format!("{vol_pct:.0}%"))
                                .monospace()
                                .size(10.5)
                                .color(if vol_pct > 100.5 {
                                    ACCENT_AMBER
                                } else {
                                    TEXT_SECONDARY
                                }),
                        );
                        if ui
                            .add(
                                egui::Slider::new(&mut vol_pct, 0.0..=150.0)
                                    .show_value(false)
                                    .trailing_fill(true),
                            )
                            .on_hover_text(
                                "Master output volume (0%–150%, double-click or set 80% default)",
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

    #[expect(
        clippy::too_many_lines,
        reason = "Responsive wrapping multi-row signal grid with IN/OUT endpoints, tiles, and empty slots"
    )]
    fn render_unified_grid(&mut self, ui: &mut Ui) {
        enum GridItem {
            InEndpoint,
            Block(usize),
            EmptySlot(usize),
            OutEndpoint,
        }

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
                    self.ui.insert_index = amp_pos;
                    self.ui.show_add_pedal = true;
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
            let avail_w = (ui.available_width() - 12.0).max(240.0);
            let gap_x = 14.0_f32;
            let target_tile_w = 148.0_f32;
            // Responsive wrapping rows/cols across the full viewport width (no hard 8-col cap)
            let cols = ((avail_w + gap_x) / (target_tile_w + gap_x))
                .floor()
                .max(2.0) as usize;
            let tile_w =
                ((avail_w - (cols.saturating_sub(1) as f32) * gap_x) / cols as f32).max(108.0);

            let chain_len = self.chain.len();
            // Default to 2 full rows; once filled, grow by 1 cell so '+' stays before OUT
            let min_cells = cols * 2;
            let needed_cells = 1 + chain_len + 1 + 1;
            let total_cells = min_cells.max(needed_cells).min(34);
            let empty_count = total_cells.saturating_sub(chain_len + 2);

            let mut items = Vec::with_capacity(total_cells);
            items.push(GridItem::InEndpoint);
            for idx in 0..chain_len {
                items.push(GridItem::Block(idx));
            }
            for _ in 0..empty_count {
                items.push(GridItem::EmptySlot(chain_len));
            }
            items.push(GridItem::OutEndpoint);

            ScrollArea::vertical()
                .id_salt("qc_grid_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 14.0;
                    let total_items = items.len();
                    for (row_idx, row_slice) in items.chunks(cols).enumerate() {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            for (col_idx, item) in row_slice.iter().enumerate() {
                                let global_idx = row_idx * cols + col_idx;
                                match *item {
                                    GridItem::InEndpoint => {
                                        let in_sub = format!("CH {}", self.input_channel + 1);
                                        if cortex_endpoint_node(
                                            ui,
                                            tile_w,
                                            "IN",
                                            &in_sub,
                                            ACCENT_AMBER,
                                        )
                                        .on_hover_text("Click to configure input device & channel")
                                        .clicked()
                                        {
                                            self.refresh_devices();
                                            self.ui.show_audio_settings = true;
                                        }
                                    }
                                    GridItem::Block(idx) => {
                                        let block = &self.chain[idx];
                                        self.render_grid_block(
                                            ui,
                                            tile_w,
                                            block,
                                            &amp_label,
                                            &ir_label,
                                            &mut actions,
                                        );
                                    }
                                    GridItem::EmptySlot(insert_at) => {
                                        if cortex_empty_slot(ui, tile_w).clicked() {
                                            actions.push(GridAction::OpenAddAt(insert_at));
                                        }
                                    }
                                    GridItem::OutEndpoint => {
                                        let out_sub = format!(
                                            "OUT {}-{}",
                                            self.output_pair * 2 + 1,
                                            self.output_pair * 2 + 2
                                        );
                                        if cortex_endpoint_node(
                                            ui,
                                            tile_w,
                                            "OUT",
                                            &out_sub,
                                            ACCENT_GREEN,
                                        )
                                        .on_hover_text("Click to configure output device & pair")
                                        .clicked()
                                        {
                                            self.refresh_devices();
                                            self.ui.show_audio_settings = true;
                                        }
                                    }
                                }
                                if col_idx + 1 < row_slice.len() && global_idx + 1 < total_items {
                                    cortex_wire(ui, gap_x);
                                }
                            }
                        });
                    }
                });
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
        tile_w: f32,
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
                    accent: rgb(def.tile_accent()),
                    icon,
                    enabled: slot.enabled,
                    selected,
                    alert_dot: false,
                }
            }
            ChainBlock::Plugin(slot) => {
                let category = match (slot.format.label(), slot.position) {
                    ("AU", PedalPosition::Pre) => "AU PRE",
                    ("AU", PedalPosition::Post) => "AU POST",
                    (_, PedalPosition::Pre) => "VST3 PRE",
                    (_, PedalPosition::Post) => "VST3 POST",
                };
                let subtitle = if slot.loading {
                    "Loading..."
                } else if slot.load_error.is_some() {
                    "Load Error"
                } else {
                    slot.manufacturer.as_str()
                };
                TileSpec {
                    category,
                    title: &slot.name,
                    subtitle,
                    accent: ACCENT_PLUGIN,
                    icon: TileIcon::Modulation,
                    enabled: slot.enabled,
                    selected,
                    alert_dot: slot.load_error.is_some(),
                }
            }
        };

        let inter = cortex_grid_tile(ui, tile_w, id, &spec);
        if inter.clicked_bypass {
            actions.push(GridAction::ToggleBypass(id));
        } else if inter.clicked_select {
            actions.push(GridAction::Select(id));
        }

        // Right-click menu
        let removable = matches!(block, ChainBlock::Pedal(_) | ChainBlock::Plugin(_));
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
            if removable {
                ui.separator();
                let remove_lbl = if matches!(block, ChainBlock::Plugin(_)) {
                    "Remove Plugin"
                } else {
                    "Remove Pedal"
                };
                if ui.button(remove_lbl).clicked() {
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
                    .color(if self.tuner_modal_open {
                        ACCENT_CYAN
                    } else {
                        TEXT_SECONDARY
                    }),
            )
            .fill(BG_ELEVATED)
            .stroke(Stroke::new(
                1.0_f32,
                if self.tuner_modal_open {
                    ACCENT_CYAN
                } else {
                    BORDER_DIM
                },
            ))
            .corner_radius(ctrl_r)
            .min_size(Vec2::new(56.0, ctrl_h));
            if ui.add(btn).on_hover_text("Open Chromatic Tuner").clicked() {
                self.tuner_modal_open = !self.tuner_modal_open;
                if !self.tuner_modal_open {
                    self.set_tuner_mute(false);
                }
                self.sync_tuner_active();
            }
            return;
        }

        let (rect, resp) = ui.allocate_exact_size(Vec2::new(118.0, ctrl_h), Sense::click());
        let p = ui.painter();
        let bg = if self.tuner_modal_open {
            Color32::from_rgb(20, 32, 40)
        } else if resp.hovered() {
            BG_ELEVATED
        } else {
            Color32::from_rgb(16, 17, 20)
        };
        let border = if self.tuner_modal_open {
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
            Some(r) if r.in_tune => (r.note_name, ACCENT_GREEN),
            Some(r) => (r.note_name, TEXT_PRIMARY),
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
                if readout.is_some_and(|r| r.in_tune) {
                    ACCENT_GREEN
                } else {
                    Color32::from_rgb(148, 154, 166)
                },
            ),
        );

        // Live sliding pitch indicator dot (always visible, including right inside center ring)
        if let Some(r) = readout {
            let smooth_cents = r.smoothed_cents;
            let in_tune = r.in_tune;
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
            self.tuner_modal_open = !self.tuner_modal_open;
            if !self.tuner_modal_open {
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
        if !self.tuner_modal_open {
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
                    Some(r) => {
                        let (name, freq, target_hz, smooth_cents, in_tune) = (
                            r.note_name,
                            r.frequency,
                            r.target_hz,
                            r.smoothed_cents,
                            r.in_tune,
                        );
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
                if let Some(r) = readout {
                    let smooth_cents = r.smoothed_cents;
                    let in_tune = r.in_tune;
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
                    if readout.is_some_and(|r| r.in_tune) {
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
            let next_mute = !self.tuner_mute;
            self.set_tuner_mute(next_mute);
        }
        if close_requested {
            self.tuner_modal_open = false;
            self.set_tuner_mute(false);
            self.sync_tuner_active();
        }
    }

    fn ideal_drawer_height(&self, ctx: &egui::Context) -> f32 {
        let win_w = ctx.screen_rect().width().max(640.0);
        let cols = (((win_w - 48.0) / 260.0).floor() as usize).clamp(2, 6);
        match self.selected_id {
            GATE_NODE_ID | CAB_NODE_ID => 186.0,
            AMP_NODE_ID => 236.0,
            slot_id => {
                if let Some(ChainBlock::Plugin(p)) = self.chain.iter().find(|b| b.id() == slot_id) {
                    if p.loading || p.load_error.is_some() {
                        136.0
                    } else {
                        let visible = p.params.len().min(96);
                        let rows = visible.div_ceil(cols).max(1);
                        (104.0 + (rows as f32) * 26.0).clamp(168.0, 320.0)
                    }
                } else {
                    192.0
                }
            }
        }
    }

    fn render_bottom_deck(&mut self, ctx: &egui::Context) {
        let min_h = 128.0_f32;
        let max_h = (ctx.screen_rect().height() - 190.0).max(240.0);
        let drawer_h = self
            .ui
            .drawer_user_height
            .unwrap_or_else(|| self.ideal_drawer_height(ctx))
            .clamp(min_h, max_h);

        egui::TopBottomPanel::bottom("qc_parameter_deck")
            .exact_height(drawer_h)
            .frame(
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER_DIM))
                    .inner_margin(Margin {
                        left: 18,
                        right: 18,
                        top: 2,
                        bottom: 10,
                    }),
            )
            .show(ctx, |ui| {
                // Explicit top-edge drag handle: drag vertically to resize, double-click to auto-fit.
                let (grip_rect, grip_resp) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), 9.0),
                    Sense::click_and_drag(),
                );
                let active = grip_resp.hovered() || grip_resp.dragged();
                if active {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                }
                if grip_resp.dragged() {
                    let next = (drawer_h - grip_resp.drag_delta().y).clamp(min_h, max_h);
                    self.ui.drawer_user_height = Some(next);
                }
                if grip_resp.double_clicked() {
                    self.ui.drawer_user_height = None;
                }
                let pill_w = 48.0_f32;
                let pill_rect =
                    egui::Rect::from_center_size(grip_rect.center(), Vec2::new(pill_w, 3.0));
                ui.painter().rect_filled(
                    pill_rect,
                    CornerRadius::same(2),
                    if active { ACCENT_CYAN } else { BORDER_DIM },
                );
                grip_resp.on_hover_text("Drag to resize drawer • Double-click to auto-fit");

                ui.add_space(4.0);

                let toast_h = if self
                    .toast
                    .as_ref()
                    .is_some_and(|(_, when)| when.elapsed() < Duration::from_secs(4))
                {
                    18.0
                } else {
                    0.0
                };
                let body_h = (ui.available_height() - toast_h).max(40.0);

                match self.selected_id {
                    slot_id
                        if self
                            .chain
                            .iter()
                            .any(|b| matches!(b, ChainBlock::Plugin(p) if p.id == slot_id)) =>
                    {
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), body_h),
                            Layout::top_down(Align::LEFT),
                            |ui| self.render_plugin_deck(ui, slot_id),
                        );
                    }
                    other => {
                        ScrollArea::vertical()
                            .id_salt(("inspector_body_scroll", other))
                            .max_height(body_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| match other {
                                GATE_NODE_ID => self.render_gate_deck(ui),
                                AMP_NODE_ID => self.render_amp_deck(ui),
                                CAB_NODE_ID => self.render_cab_deck(ui),
                                pedal_id => self.render_pedal_deck(ui, pedal_id),
                            });
                    }
                }

                // Subtle bottom toast line if present
                if let Some((ref msg, when)) = self.toast {
                    if when.elapsed() < Duration::from_secs(4) {
                        ui.add_space(2.0);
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
                    if !self.t3k.saved_models.is_empty() {
                        ui.separator();
                        ui.label(RichText::new("Saved Library").size(10.0).color(TEXT_MUTED));
                        for asset in &self.t3k.saved_models {
                            let sel = self.active_model_path.as_ref() == Some(&asset.path);
                            if ui.selectable_label(sel, &asset.label).clicked() {
                                self.controller.load_model(Some(asset.path.clone()));
                            }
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
            if ui
                .button(RichText::new("TONE3000...").color(ACCENT_CYAN))
                .clicked()
            {
                self.t3k.open_for_format_gui(T3kFormatFilter::Nam);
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
                    if !self.t3k.saved_irs.is_empty() {
                        ui.separator();
                        ui.label(RichText::new("Saved Library").size(10.0).color(TEXT_MUTED));
                        for asset in &self.t3k.saved_irs {
                            let sel = self.active_ir_path.as_ref() == Some(&asset.path);
                            if ui.selectable_label(sel, &asset.label).clicked() {
                                self.controller.load_ir(Some(asset.path.clone()));
                            }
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
            if ui
                .button(RichText::new("TONE3000...").color(ACCENT_CYAN))
                .clicked()
            {
                self.t3k.open_for_format_gui(T3kFormatFilter::Ir);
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
        reason = "External VST3/AU plugin inspector with Open UI launcher, presets, search filter, pagination, and full-width responsive slider grid"
    )]
    fn render_plugin_deck(&mut self, ui: &mut Ui, slot_id: u64) {
        const PAGE_SIZE: usize = 96;
        let mut pending_action: Option<GridAction> = None;
        let mut toggle_enabled = false;
        let mut open_native_ui = false;
        let mut close_native_ui = false;
        let mut param_updates: Vec<(usize, f32)> = Vec::new();
        let mut preset_to_load: Option<i32> = None;

        let Some(slot_snapshot) = self.chain.iter().find_map(|b| match b {
            ChainBlock::Plugin(p) if p.id == slot_id => Some(p.clone()),
            _ => None,
        }) else {
            self.selected_id = AMP_NODE_ID;
            return;
        };
        let native_ui_open = self.is_plugin_ui_open(slot_id);

        ui.horizontal(|ui| {
            led_dot(ui, slot_snapshot.enabled, ACCENT_PLUGIN, 4.5);
            ui.label(
                RichText::new(&slot_snapshot.name)
                    .strong()
                    .size(13.0)
                    .color(TEXT_PRIMARY),
            );
            if !slot_snapshot.manufacturer.is_empty() {
                ui.label(
                    RichText::new(format!("by {}", slot_snapshot.manufacturer))
                        .size(11.0)
                        .color(TEXT_SECONDARY),
                );
            }
            ui.label(
                RichText::new(format!(
                    "{} · {}",
                    slot_snapshot.format.label(),
                    match slot_snapshot.position {
                        PedalPosition::Pre => "PRE-AMP",
                        PedalPosition::Post => "POST-AMP",
                    }
                ))
                .monospace()
                .size(10.0)
                .color(ACCENT_PLUGIN),
            );
            if slot_snapshot.input_channels > 0 || slot_snapshot.output_channels > 0 {
                ui.label(
                    RichText::new(format!(
                        "{}in/{}out",
                        slot_snapshot.input_channels, slot_snapshot.output_channels
                    ))
                    .monospace()
                    .size(10.0)
                    .color(TEXT_MUTED),
                );
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Remove").clicked() {
                    pending_action = Some(GridAction::RemovePedal(slot_id));
                }
                if ui.button("Move Right").clicked() {
                    pending_action = Some(GridAction::StepOrder {
                        id: slot_id,
                        delta: 1,
                    });
                }
                if ui.button("Move Left").clicked() {
                    pending_action = Some(GridAction::StepOrder {
                        id: slot_id,
                        delta: -1,
                    });
                }
                if toggle_pill(
                    ui,
                    slot_snapshot.enabled,
                    if slot_snapshot.enabled {
                        "ENGAGED"
                    } else {
                        "BYPASSED"
                    },
                    ACCENT_PLUGIN,
                )
                .clicked()
                {
                    toggle_enabled = true;
                }
                if !slot_snapshot.loading && slot_snapshot.load_error.is_none() {
                    if native_ui_open && ui.button("Close UI").clicked() {
                        close_native_ui = true;
                    }
                    let open_lbl = if native_ui_open {
                        "Focus UI"
                    } else {
                        "Open UI"
                    };
                    let open_btn = egui::Button::new(
                        RichText::new(open_lbl)
                            .strong()
                            .size(11.5)
                            .color(TEXT_PRIMARY),
                    )
                    .fill(if native_ui_open {
                        Color32::from_rgb(56, 36, 86)
                    } else {
                        BG_ELEVATED
                    })
                    .stroke(Stroke::new(1.2_f32, ACCENT_PLUGIN));
                    if ui
                        .add(open_btn)
                        .on_hover_text("Open this plugin's native VST3 editor window")
                        .clicked()
                    {
                        open_native_ui = true;
                    }
                }
            });
        });

        ui.add_space(6.0);

        if slot_snapshot.loading {
            ui.label(
                RichText::new(format!("Loading {}...", slot_snapshot.name))
                    .color(ACCENT_AMBER)
                    .size(11.5),
            );
        } else if let Some(ref err) = slot_snapshot.load_error {
            ui.label(
                RichText::new(format!("Plugin error: {err}"))
                    .color(ACCENT_RED)
                    .size(11.5),
            );
        } else {
            // Search, preset, and pagination toolbar
            let mut filter_changed = false;
            let needle = self.ui.plugin_param_filter.trim().to_lowercase();
            let filtered: Vec<_> = slot_snapshot
                .params
                .iter()
                .filter(|p| needle.is_empty() || p.name.to_lowercase().contains(&needle))
                .collect();
            let total_pages = filtered.len().div_ceil(PAGE_SIZE).max(1);
            if self.ui.plugin_param_page >= total_pages {
                self.ui.plugin_param_page = total_pages.saturating_sub(1);
            }
            let start = self.ui.plugin_param_page * PAGE_SIZE;
            let end = (start + PAGE_SIZE).min(filtered.len());

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Params ({})", slot_snapshot.params.len()))
                        .size(11.0)
                        .color(TEXT_SECONDARY),
                );
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.ui.plugin_param_filter)
                        .hint_text("Filter parameters (e.g. gain, mix, tone, drive)...")
                        .desired_width(260.0),
                );
                if resp.changed() {
                    filter_changed = true;
                }
                if !self.ui.plugin_param_filter.is_empty() && ui.small_button("Clear").clicked() {
                    self.ui.plugin_param_filter.clear();
                    filter_changed = true;
                }

                if slot_snapshot.presets.len() >= 2 {
                    ui.separator();
                    let active_preset_name = slot_snapshot
                        .preset_number
                        .and_then(|num| {
                            slot_snapshot
                                .presets
                                .iter()
                                .find(|p| p.preset_number == num)
                                .map(|p| p.name.as_str())
                        })
                        .unwrap_or("Factory Presets...");
                    egui::ComboBox::from_id_salt(("plugin_presets", slot_id))
                        .selected_text(active_preset_name)
                        .width(200.0)
                        .show_ui(ui, |ui| {
                            for pr in &slot_snapshot.presets {
                                let is_cur = slot_snapshot.preset_number == Some(pr.preset_number);
                                if ui.selectable_label(is_cur, &pr.name).clicked() {
                                    preset_to_load = Some(pr.preset_number);
                                }
                            }
                        });
                }

                if total_pages > 1 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                self.ui.plugin_param_page + 1 < total_pages,
                                egui::Button::new("Next ▶"),
                            )
                            .clicked()
                        {
                            self.ui.plugin_param_page += 1;
                        }
                        ui.label(
                            RichText::new(format!(
                                "{}–{} / {}  (p.{}/{})",
                                start + 1,
                                end,
                                filtered.len(),
                                self.ui.plugin_param_page + 1,
                                total_pages
                            ))
                            .monospace()
                            .size(10.5)
                            .color(TEXT_MUTED),
                        );
                        if ui
                            .add_enabled(self.ui.plugin_param_page > 0, egui::Button::new("◀ Prev"))
                            .clicked()
                        {
                            self.ui.plugin_param_page = self.ui.plugin_param_page.saturating_sub(1);
                        }
                    });
                }
            });

            if filter_changed {
                self.ui.plugin_param_page = 0;
            }

            ui.add_space(6.0);
            let avail_w = ui.available_width().max(260.0);
            let cols = ((avail_w / 260.0).floor() as usize).clamp(2, 6);
            let scroll_h = ui.available_height().max(40.0);

            ScrollArea::vertical()
                .id_salt(("plugin_params_scroll", slot_id))
                .max_height(scroll_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let inner_w = ui.available_width().max(240.0);
                    let col_w = (inner_w / cols as f32).max(190.0);
                    let label_w = (col_w * 0.36).clamp(76.0, 130.0);
                    let slider_w = (col_w - label_w - 72.0).max(70.0);

                    for row in filtered[start..end].chunks(cols) {
                        ui.columns(cols, |columns| {
                            for (col_idx, p) in row.iter().enumerate() {
                                columns[col_idx].horizontal(|ui| {
                                    ui.add_sized(
                                        Vec2::new(label_w, 18.0),
                                        egui::Label::new(
                                            RichText::new(&p.name).size(11.0).color(TEXT_PRIMARY),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&p.name);
                                    ui.spacing_mut().slider_width = slider_w;
                                    let mut val = p.value;
                                    let slider = egui::Slider::new(&mut val, 0.0..=1.0)
                                        .fixed_decimals(2)
                                        .suffix(if p.unit.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" {}", p.unit)
                                        });
                                    if ui.add(slider).changed() {
                                        param_updates.push((p.index, val));
                                    }
                                });
                            }
                        });
                        ui.add_space(3.0);
                    }
                });
        }

        if open_native_ui {
            self.open_plugin_ui(slot_id);
        }
        if close_native_ui {
            self.close_plugin_ui(slot_id);
        }
        if toggle_enabled {
            self.toggle_bypass(slot_id);
        }
        for (idx, val) in param_updates {
            self.set_plugin_param(slot_id, idx, val);
        }
        if let Some(pr) = preset_to_load {
            self.load_plugin_preset(slot_id, pr);
        }
        if let Some(act) = pending_action {
            match act {
                GridAction::RemovePedal(id) => self.remove_pedal(id),
                GridAction::StepOrder { id, delta } => self.step_order(id, delta),
                _ => {}
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Pedal inspector deck including BPM-sync note-duration controls for time/LFO pedals"
    )]
    fn render_pedal_deck(&mut self, ui: &mut Ui, pedal_id: u64) {
        let mut pending: Option<GridAction> = None;
        let mut dirty = false;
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
            led_dot(ui, slot.enabled, rgb(def.tile_accent()), 4.5);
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
                    dirty = true;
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
                    rgb(def.tile_accent()),
                )
                .clicked()
                {
                    slot.enabled = !slot.enabled;
                    dirty = true;
                }
            });
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let style = KnobStyle {
                accent: if slot.enabled {
                    rgb(def.tile_accent())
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
                        dirty = true;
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
                                        dirty = true;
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
                    dirty = true;
                }
            }
        });

        if dirty {
            self.pedals_dirty = true;
        }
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
        if !self.ui.show_audio_settings {
            return;
        }
        let mut open = self.ui.show_audio_settings;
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
                                    for dev in &self.session.input_devices {
                                        if ui
                                            .selectable_value(
                                                &mut self.session.selected_input_device,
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
                                    for dev in &self.session.output_devices {
                                        if ui
                                            .selectable_value(
                                                &mut self.session.selected_output_device,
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
        self.ui.show_audio_settings = open;
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Add Block modal presents built-in stompboxes, TONE3000 cloud shortcuts, and searchable VST3/AU plugins"
    )]
    fn render_add_pedal_window(&mut self, ctx: &egui::Context) {
        if !self.ui.show_add_pedal {
            return;
        }
        let mut open = self.ui.show_add_pedal;
        let mut added_kind: Option<&'static str> = None;
        let mut added_plugin: Option<ExternalPluginDescriptor> = None;
        let mut open_t3k: Option<T3kFormatFilter> = None;
        let mut trigger_scan = false;

        if self.ui.add_block_tab == AddBlockTab::Plugins
            && plugins_supported()
            && !self.plugins_scanned_once
            && !self.scanning_plugins
        {
            self.scan_installed_plugins();
        }

        let installed_snapshot = self.installed_plugins.clone();
        let scanning = self.scanning_plugins;

        egui::Window::new("Add Block to Chain")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(510.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(
                            self.ui.add_block_tab == AddBlockTab::Pedals,
                            RichText::new("Stompboxes").strong(),
                        )
                        .clicked()
                    {
                        self.ui.add_block_tab = AddBlockTab::Pedals;
                    }
                    let plugin_tab_label = if cfg!(target_vendor = "apple") {
                        "AU / VST3 Plugins"
                    } else {
                        "VST3 Plugins"
                    };
                    if ui
                        .selectable_label(
                            self.ui.add_block_tab == AddBlockTab::Plugins,
                            RichText::new(plugin_tab_label).strong().color(ACCENT_PLUGIN),
                        )
                        .clicked()
                    {
                        self.ui.add_block_tab = AddBlockTab::Plugins;
                    }
                });
                ui.separator();
                ui.add_space(4.0);

                match self.ui.add_block_tab {
                    AddBlockTab::Pedals => {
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
                                    .stroke(Stroke::new(1.2_f32, rgb(def.tile_accent())))
                                    .min_size(Vec2::new(146.0, 28.0));
                                    if ui.add(btn).clicked() {
                                        added_kind = Some(def.kind);
                                    }
                                }
                            });
                            ui.add_space(6.0);
                        }

                        ui.separator();
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("TONE3000 Cloud Captures & IRs")
                                .strong()
                                .color(ACCENT_AMBER),
                        );
                        ui.horizontal(|ui| {
                            let nam_btn = egui::Button::new(
                                RichText::new("TONE3000 NAM Capture...")
                                    .color(TEXT_PRIMARY)
                                    .size(11.5),
                            )
                            .fill(BG_ELEVATED)
                            .stroke(Stroke::new(1.2_f32, ACCENT_AMBER))
                            .min_size(Vec2::new(220.0, 28.0));
                            if ui.add(nam_btn).clicked() {
                                open_t3k = Some(T3kFormatFilter::Nam);
                            }

                            let ir_btn = egui::Button::new(
                                RichText::new("TONE3000 Cabinet IR...")
                                    .color(TEXT_PRIMARY)
                                    .size(11.5),
                            )
                            .fill(BG_ELEVATED)
                            .stroke(Stroke::new(1.2_f32, Color32::from_rgb(129, 140, 248)))
                            .min_size(Vec2::new(220.0, 28.0));
                            if ui.add(ir_btn).clicked() {
                                open_t3k = Some(T3kFormatFilter::Ir);
                            }
                        });
                    }
                    AddBlockTab::Plugins => {
                        if plugins_supported() {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.ui.plugin_search)
                                        .hint_text("Search installed plugins...")
                                        .desired_width(310.0),
                                );
                                let update_lbl = if scanning {
                                    "Scanning..."
                                } else {
                                    "Update Plugins"
                                };
                                if ui
                                    .add_enabled(!scanning, egui::Button::new(update_lbl))
                                    .on_hover_text(format!(
                                        "Rescan installed plugins and update cache ({})",
                                        rig_session::default_settings_cache_path().display()
                                    ))
                                    .clicked()
                                {
                                    trigger_scan = true;
                                }
                            });
                            if !scanning && !installed_snapshot.is_empty() {
                                ui.label(
                                    RichText::new(format!(
                                        "{} cached plugins • click Update Plugins after installing new VST3s",
                                        installed_snapshot.len()
                                    ))
                                    .size(10.0)
                                    .color(TEXT_MUTED),
                                );
                            }
                            ui.add_space(4.0);

                            if scanning {
                                ui.label(
                                    RichText::new("Scanning installed plugins in background...")
                                        .color(ACCENT_AMBER)
                                        .size(11.5),
                                );
                            } else if installed_snapshot.is_empty() {
                                ui.label(
                                    RichText::new("No plugins found. Click Rescan to search standard system plugin folders.")
                                        .color(TEXT_MUTED)
                                        .size(11.5),
                                );
                            } else {
                                let needle = self.ui.plugin_search.trim().to_lowercase();
                                ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                                    for desc in &installed_snapshot {
                                        if !needle.is_empty()
                                            && !desc.name.to_lowercase().contains(&needle)
                                            && !desc.manufacturer.to_lowercase().contains(&needle)
                                            && !desc.plugin_type.to_lowercase().contains(&needle)
                                        {
                                            continue;
                                        }
                                        let label = format!(
                                            "{}  —  {}  [{} · {}]",
                                            desc.name,
                                            desc.manufacturer,
                                            desc.format.label(),
                                            desc.plugin_type
                                        );
                                        let btn = egui::Button::new(
                                            RichText::new(label).color(TEXT_PRIMARY).size(11.5),
                                        )
                                        .fill(BG_ELEVATED)
                                        .stroke(Stroke::new(1.0_f32, ACCENT_PLUGIN))
                                        .min_size(Vec2::new(ui.available_width(), 28.0));
                                        if ui.add(btn).clicked() {
                                            added_plugin = Some(desc.clone());
                                        }
                                    }
                                });
                            }
                        } else {
                            ui.label(
                                RichText::new(
                                    "External plugin hosting is disabled in this build.\n\
                                     Rebuild with `--features plugins` to scan and load VST3/AU plugins.",
                                )
                                .color(ACCENT_AMBER)
                                .size(11.5),
                            );
                        }
                    }
                }
            });

        if trigger_scan {
            self.scan_installed_plugins();
        }
        if let Some(fmt) = open_t3k {
            self.selected_id = match fmt {
                T3kFormatFilter::Nam => AMP_NODE_ID,
                T3kFormatFilter::Ir => CAB_NODE_ID,
            };
            self.t3k.open_for_format_gui(fmt);
            open = false;
        }
        if let Some(kind) = added_kind {
            let idx = self.ui.insert_index;
            self.add_pedal_at(kind, idx);
            open = false;
        }
        if let Some(desc) = added_plugin {
            let idx = self.ui.insert_index;
            self.add_plugin_at(&desc, idx);
            open = false;
        }
        self.ui.show_add_pedal = open;
    }

    fn render_save_preset_window(&mut self, ctx: &egui::Context) {
        if !self.ui.show_save_preset {
            return;
        }
        let mut open = self.ui.show_save_preset;
        let mut commit = false;
        let mut cancel = false;
        let model_t3k = self.lookup_tone3000_asset(self.active_model_path.as_deref());
        let ir_t3k = self.lookup_tone3000_asset(self.active_ir_path.as_deref());
        let plugin_count = self
            .chain
            .iter()
            .filter(|b| matches!(b, ChainBlock::Plugin(_)))
            .count();

        egui::Window::new("Save As New User Preset")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("Preset Name")
                        .size(11.0)
                        .strong()
                        .color(TEXT_SECONDARY),
                );
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.ui.save_preset_name)
                        .desired_width(f32::INFINITY)
                        .hint_text("e.g. Modern Lead + Petrucci"),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "Saves to {} (factory presets are never overwritten).",
                        rig_session::user_presets_dir().display()
                    ))
                    .size(10.0)
                    .color(TEXT_MUTED),
                );
                if plugin_count > 0 {
                    ui.label(
                        RichText::new(format!(
                            "• Captures full binary state for {plugin_count} VST3 plugin(s)"
                        ))
                        .size(10.5)
                        .color(ACCENT_PLUGIN),
                    );
                }
                if let Some(ref info) = model_t3k {
                    ui.label(
                        RichText::new(format!(
                            "• Embeds TONE3000 Amp ID: tone #{} / model #{}",
                            info.tone_id, info.model_id
                        ))
                        .size(10.5)
                        .color(ACCENT_CYAN),
                    );
                }
                if let Some(ref info) = ir_t3k {
                    ui.label(
                        RichText::new(format!(
                            "• Embeds TONE3000 Cab IR ID: tone #{} / model #{}",
                            info.tone_id, info.model_id
                        ))
                        .size(10.5)
                        .color(ACCENT_CYAN),
                    );
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_save = !self.ui.save_preset_name.trim().is_empty();
                        if ui
                            .add_enabled(
                                can_save,
                                egui::Button::new(
                                    RichText::new("Save New Preset")
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                )
                                .fill(Color32::from_rgb(20, 83, 45)),
                            )
                            .clicked()
                        {
                            commit = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
            });

        if cancel {
            open = false;
        }
        if commit && !self.ui.save_preset_name.trim().is_empty() {
            let name = self.ui.save_preset_name.trim().to_string();
            match self.save_as_new_user_preset(name) {
                Ok(_) => open = false,
                Err(err) => self.last_error = Some(err),
            }
        }
        self.ui.show_save_preset = open;
    }
}
