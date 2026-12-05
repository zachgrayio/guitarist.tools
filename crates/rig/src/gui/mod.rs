//! GPU-accelerated `egui` frontend backed by the shared headless `RigSession`.

pub mod app;
pub mod tone3000_ui;
pub mod widgets;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Visuals,
};
use rig_session::RigSession;

use crate::tone3000_vm::Tone3000State;

fn load_system_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let regular_candidates: &[&str] = &[
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/HelveticaNeue.ttc",
        "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    if let Some(bytes) = regular_candidates.iter().find_map(|p| {
        Path::new(p)
            .is_file()
            .then(|| std::fs::read(p).ok())
            .flatten()
    }) {
        fonts.font_data.insert(
            "system_sans".to_string(),
            Arc::new(FontData::from_owned(bytes)),
        );
        if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
            fam.insert(0, "system_sans".to_string());
        }
    }

    let mono_candidates: &[&str] = &[
        r"C:\Windows\Fonts\CascadiaMono.ttf",
        r"C:\Windows\Fonts\consola.ttf",
        "/System/Library/Fonts/SFNSMono.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    ];
    if let Some(bytes) = mono_candidates.iter().find_map(|p| {
        Path::new(p)
            .is_file()
            .then(|| std::fs::read(p).ok())
            .flatten()
    }) {
        fonts.font_data.insert(
            "system_mono".to_string(),
            Arc::new(FontData::from_owned(bytes)),
        );
        if let Some(fam) = fonts.families.get_mut(&FontFamily::Monospace) {
            fam.insert(0, "system_mono".to_string());
        }
    }

    ctx.set_fonts(fonts);
}

fn configure_cortex_theme(ctx: &egui::Context) {
    load_system_fonts(ctx);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.window_margin = egui::Margin::same(14);
    ctx.set_style(style);

    let mut visuals = Visuals::dark();
    visuals.window_fill = widgets::BG_SURFACE;
    visuals.panel_fill = widgets::BG_CANVAS;
    visuals.extreme_bg_color = Color32::from_rgb(7, 8, 10);
    visuals.faint_bg_color = widgets::BG_ELEVATED;
    visuals.override_text_color = Some(widgets::TEXT_PRIMARY);
    visuals.widgets.noninteractive.bg_fill = widgets::BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, widgets::BORDER_DIM);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(22, 24, 30);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, widgets::BORDER_DIM);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(30, 33, 42);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, widgets::ACCENT_CYAN);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
    visuals.widgets.active.bg_fill = Color32::from_rgb(38, 42, 54);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, widgets::ACCENT_CYAN);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(56, 189, 248, 36);
    visuals.selection.stroke = Stroke::new(1.0_f32, widgets::ACCENT_CYAN);
    ctx.set_visuals(visuals);
}

pub fn run_gui(
    session: Arc<Mutex<RigSession>>,
    tone3000: Arc<Mutex<Tone3000State>>,
    shutdown: Arc<AtomicBool>,
    screenshot_path: Option<PathBuf>,
    dual_mode: bool,
) -> eframe::Result {
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Guitarist.tools — NAM Rig")
            .with_inner_size([1240.0, 740.0])
            .with_min_inner_size([960.0, 580.0]),
        ..Default::default()
    };

    let shutdown_on_exit = Arc::clone(&shutdown);
    let res = eframe::run_native(
        "Guitarist.tools — NAM Rig",
        native_options,
        Box::new(move |cc| {
            configure_cortex_theme(&cc.egui_ctx);
            Ok(Box::new(app::RigGuiApp::new(
                session,
                tone3000,
                shutdown,
                screenshot_path,
                dual_mode,
            )))
        }),
    );
    shutdown_on_exit.store(true, Ordering::Relaxed);
    res
}
