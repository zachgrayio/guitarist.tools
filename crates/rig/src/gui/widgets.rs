//! Quad Cortex / NeuralDSP-inspired GPU-rendered widgets: unified grid tiles, vector icons,
//! tactile rotary knobs, LED indicators, and input peak meter.

use std::f32::consts::TAU;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Response, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};

pub const BG_CANVAS: Color32 = Color32::from_rgb(10, 11, 14);
pub const BG_SURFACE: Color32 = Color32::from_rgb(16, 18, 23);
pub const BG_ELEVATED: Color32 = Color32::from_rgb(22, 25, 32);
pub const BG_TILE: Color32 = Color32::from_rgb(24, 27, 35);
pub const BG_TILE_OFF: Color32 = Color32::from_rgb(17, 19, 24);
pub const BORDER_DIM: Color32 = Color32::from_rgb(36, 40, 52);
pub const BORDER_LIT: Color32 = Color32::from_rgb(66, 74, 94);
pub const WIRE_COLOR: Color32 = Color32::from_rgb(62, 70, 88);

pub const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 158, 11);
pub const ACCENT_CYAN: Color32 = Color32::from_rgb(56, 189, 248);
pub const ACCENT_GREEN: Color32 = Color32::from_rgb(34, 197, 94);
pub const ACCENT_RED: Color32 = Color32::from_rgb(239, 68, 68);
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(236, 240, 248);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(166, 174, 190);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(108, 116, 134);

pub const TILE_W: f32 = 110.0;
pub const TILE_H: f32 = 98.0;

#[derive(Debug, Clone, Copy)]
pub enum TileIcon {
    Gate,
    Amp,
    Cab,
    Drive,
    Dynamics,
    Modulation,
}

pub struct TileSpec<'a> {
    pub category: &'a str,
    pub title: &'a str,
    pub subtitle: &'a str,
    pub accent: Color32,
    pub icon: TileIcon,
    pub enabled: bool,
    pub selected: bool,
    pub alert_dot: bool,
}

pub struct TileInteraction {
    pub clicked_select: bool,
    pub clicked_bypass: bool,
    pub response: Response,
}

/// Sleek Quad Cortex-style uniform grid tile (104x96 px).
/// - Click tile body to select in bottom parameter deck
/// - Click bottom LED pill to toggle bypass
/// - Drag tile to reorder anywhere in the chain
#[expect(
    clippy::too_many_lines,
    reason = "Custom GPU-painted Quad Cortex tile with selection halo, icon, labels, and LED pill"
)]
pub fn cortex_grid_tile(ui: &mut Ui, drag_payload: u64, spec: &TileSpec<'_>) -> TileInteraction {
    let mut clicked_select = false;
    let mut clicked_bypass = false;

    let (rect, resp) = ui.allocate_exact_size(Vec2::new(TILE_W, TILE_H), Sense::click_and_drag());
    let pill_rect = Rect::from_min_max(
        Pos2::new(rect.left() + 18.0, rect.bottom() - 22.0),
        Pos2::new(rect.right() - 18.0, rect.bottom() - 7.0),
    );

    if resp.drag_started() {
        egui::DragAndDrop::set_payload(ui.ctx(), drag_payload);
    }

    if resp.clicked() {
        if resp
            .interact_pointer_pos()
            .is_some_and(|p| pill_rect.contains(p))
        {
            clicked_bypass = true;
        } else {
            clicked_select = true;
        }
    }

    let is_being_dragged =
        egui::DragAndDrop::payload::<u64>(ui.ctx()).is_some_and(|payload| *payload == drag_payload);

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let fill = if is_being_dragged {
            Color32::from_rgb(14, 16, 22)
        } else if spec.enabled {
            BG_TILE
        } else {
            BG_TILE_OFF
        };

        // Soft selection outer halo
        if spec.selected {
            p.rect_stroke(
                rect.expand(2.0),
                CornerRadius::same(11),
                Stroke::new(
                    2.5_f32,
                    Color32::from_rgba_unmultiplied(
                        spec.accent.r(),
                        spec.accent.g(),
                        spec.accent.b(),
                        70,
                    ),
                ),
                StrokeKind::Outside,
            );
        }

        let border = if is_being_dragged {
            Stroke::new(1.5_f32, ACCENT_CYAN)
        } else if spec.selected {
            Stroke::new(1.8_f32, spec.accent)
        } else if resp.hovered() {
            Stroke::new(1.2_f32, BORDER_LIT)
        } else {
            Stroke::new(1.0_f32, BORDER_DIM)
        };

        p.rect_filled(rect, CornerRadius::same(9), fill);
        p.rect_stroke(rect, CornerRadius::same(9), border, StrokeKind::Inside);

        // Top category accent bar
        let bar_col = if spec.enabled {
            spec.accent
        } else {
            dim_color(spec.accent, 0.35)
        };
        p.rect_filled(
            Rect::from_min_max(
                Pos2::new(rect.left() + 10.0, rect.top() + 1.0),
                Pos2::new(rect.right() - 10.0, rect.top() + 4.0),
            ),
            CornerRadius::same(2),
            bar_col,
        );

        // Category micro-label top-left + vector icon top-right
        p.text(
            Pos2::new(rect.left() + 10.0, rect.top() + 15.0),
            Align2::LEFT_CENTER,
            spec.category,
            FontId::monospace(8.5),
            if spec.enabled { bar_col } else { TEXT_MUTED },
        );
        paint_tile_icon(
            p,
            Pos2::new(rect.right() - 16.0, rect.top() + 16.0),
            spec.icon,
            if spec.enabled { bar_col } else { TEXT_MUTED },
        );

        // Center title + subtitle
        let title_col = if spec.enabled {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        p.text(
            Pos2::new(rect.center().x, rect.top() + 42.0),
            Align2::CENTER_CENTER,
            truncate_label(spec.title, 15),
            FontId::proportional(11.5),
            title_col,
        );
        p.text(
            Pos2::new(rect.center().x, rect.top() + 58.0),
            Align2::CENTER_CENTER,
            truncate_label(spec.subtitle, 16),
            FontId::monospace(9.0),
            TEXT_MUTED,
        );

        // Bottom clickable bypass / status LED pill
        let pill_bg = if spec.enabled {
            Color32::from_rgb(16, 18, 24)
        } else {
            Color32::from_rgb(14, 15, 20)
        };
        p.rect_filled(pill_rect, CornerRadius::same(7), pill_bg);
        p.rect_stroke(
            pill_rect,
            CornerRadius::same(7),
            Stroke::new(1.0_f32, BORDER_DIM),
            StrokeKind::Inside,
        );

        let led_col = if spec.alert_dot {
            ACCENT_RED
        } else if spec.enabled {
            spec.accent
        } else {
            Color32::from_rgb(52, 56, 68)
        };
        paint_led(
            p,
            Pos2::new(pill_rect.left() + 10.0, pill_rect.center().y),
            spec.enabled || spec.alert_dot,
            led_col,
            3.0,
        );
        p.text(
            Pos2::new(pill_rect.center().x + 5.0, pill_rect.center().y),
            Align2::CENTER_CENTER,
            if spec.alert_dot {
                "CLAMP"
            } else if spec.enabled {
                "ON"
            } else {
                "OFF"
            },
            FontId::monospace(8.5),
            if spec.enabled || spec.alert_dot {
                TEXT_SECONDARY
            } else {
                TEXT_MUTED
            },
        );
    }

    // Floating drag ghost pill following the cursor while dragging
    if is_being_dragged && let Some(pos) = ui.ctx().pointer_interact_pos() {
        let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("qc_drag_ghost"));
        let ghost_painter = ui.ctx().layer_painter(layer);
        let ghost_rect =
            Rect::from_center_size(pos + Vec2::new(0.0, -18.0), Vec2::new(112.0, 28.0));
        ghost_painter.rect_filled(ghost_rect, CornerRadius::same(6), BG_ELEVATED);
        ghost_painter.rect_stroke(
            ghost_rect,
            CornerRadius::same(6),
            Stroke::new(1.4_f32, spec.accent),
            StrokeKind::Inside,
        );
        ghost_painter.text(
            ghost_rect.center(),
            Align2::CENTER_CENTER,
            truncate_label(spec.title, 14),
            FontId::proportional(11.0),
            TEXT_PRIMARY,
        );
    }

    TileInteraction {
        clicked_select,
        clicked_bypass,
        response: resp,
    }
}

/// Clean empty Quad Cortex `+` slot along the signal wire.
pub fn cortex_empty_slot(ui: &mut Ui) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(56.0, TILE_H), Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hovered = resp.hovered();
        let box_rect = Rect::from_center_size(rect.center(), Vec2::new(46.0, 46.0));

        // Signal wire passing straight through
        let wire = Stroke::new(1.8_f32, WIRE_COLOR);
        p.line_segment(
            [
                Pos2::new(rect.left(), rect.center().y),
                Pos2::new(box_rect.left(), rect.center().y),
            ],
            wire,
        );
        p.line_segment(
            [
                Pos2::new(box_rect.right(), rect.center().y),
                Pos2::new(rect.right(), rect.center().y),
            ],
            wire,
        );

        let bg = if hovered {
            Color32::from_rgb(26, 30, 40)
        } else {
            Color32::from_rgb(16, 18, 24)
        };
        let stroke = Stroke::new(1.2_f32, if hovered { ACCENT_CYAN } else { BORDER_DIM });
        p.rect_filled(box_rect, CornerRadius::same(8), bg);
        p.rect_stroke(box_rect, CornerRadius::same(8), stroke, StrokeKind::Inside);

        let c = box_rect.center();
        let plus = Stroke::new(1.6_f32, if hovered { ACCENT_CYAN } else { TEXT_MUTED });
        p.line_segment([Pos2::new(c.x - 6.0, c.y), Pos2::new(c.x + 6.0, c.y)], plus);
        p.line_segment([Pos2::new(c.x, c.y - 6.0), Pos2::new(c.x, c.y + 6.0)], plus);
    }
    resp.on_hover_text("Click to add a pedal here, or drag a block onto the grid")
}

/// Circular IN / OUT endpoint node on the Quad Cortex grid.
pub fn cortex_endpoint_node(ui: &mut Ui, label: &str, sub: &str, accent: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(58.0, TILE_H), Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let c = Pos2::new(rect.center().x, rect.center().y - 4.0);
        let hovered = resp.hovered();
        p.circle_filled(c, 22.0, Color32::from_rgb(18, 20, 26));
        p.circle_stroke(
            c,
            22.0,
            Stroke::new(if hovered { 1.8_f32 } else { 1.3_f32 }, accent),
        );
        p.text(
            c,
            Align2::CENTER_CENTER,
            label,
            FontId::monospace(10.5),
            TEXT_PRIMARY,
        );
        p.text(
            Pos2::new(rect.center().x, rect.bottom() - 10.0),
            Align2::CENTER_CENTER,
            sub,
            FontId::monospace(8.5),
            TEXT_MUTED,
        );
    }
    resp
}

/// Sleek horizontal signal wire segment connecting adjacent grid tiles.
pub fn cortex_wire(ui: &mut Ui, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, TILE_H), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    let y = rect.center().y;
    let stroke = Stroke::new(1.8_f32, WIRE_COLOR);
    p.line_segment(
        [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
        stroke,
    );
    let mid = rect.center().x + 2.0;
    p.line_segment([Pos2::new(mid - 4.0, y - 3.5), Pos2::new(mid, y)], stroke);
    p.line_segment([Pos2::new(mid - 4.0, y + 3.5), Pos2::new(mid, y)], stroke);
}

pub struct KnobStyle {
    pub diameter: f32,
    pub accent: Color32,
    pub label_color: Color32,
    pub value_color: Color32,
}

impl Default for KnobStyle {
    fn default() -> Self {
        Self {
            diameter: 48.0,
            accent: ACCENT_CYAN,
            label_color: TEXT_SECONDARY,
            value_color: TEXT_PRIMARY,
        }
    }
}

/// NeuralDSP-style smooth rotary knob with generous label/value clearance.
#[expect(
    clippy::too_many_arguments,
    reason = "Audio knob widget needs range, default, formatting, and styling parameters"
)]
pub fn rotary_knob(
    ui: &mut Ui,
    _id_salt: impl std::hash::Hash,
    label: &str,
    value: &mut f64,
    min: f64,
    max: f64,
    default_value: f64,
    value_text: &str,
    style: &KnobStyle,
) -> Response {
    let d = style.diameter;
    let top_pad = 18.0;
    let bot_pad = 18.0;
    let total_w = (d + 28.0).max(74.0);
    let total_h = d + top_pad + bot_pad + 8.0;

    let (rect, mut response) =
        ui.allocate_exact_size(Vec2::new(total_w, total_h), Sense::click_and_drag());

    let span = (max - min).max(f64::EPSILON);
    if response.dragged() {
        let delta_y = -response.drag_delta().y;
        let fine = if ui.input(|i| i.modifiers.shift) {
            0.25
        } else {
            1.0
        };
        let next = (*value + f64::from(delta_y) * (span / 150.0) * fine).clamp(min, max);
        if (next - *value).abs() > f64::EPSILON {
            *value = next;
            response.mark_changed();
        }
    }

    if response.hovered() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll.abs() > 0.1 {
            let step = span * 0.02 * f64::from(scroll.signum());
            let next = (*value + step).clamp(min, max);
            if (next - *value).abs() > f64::EPSILON {
                *value = next;
                response.mark_changed();
            }
        }
    }

    if response.double_clicked() {
        *value = default_value.clamp(min, max);
        response.mark_changed();
    }

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let center = Pos2::new(rect.center().x, rect.top() + top_pad + d * 0.5 + 4.0);
        let r = d * 0.5;

        p.text(
            Pos2::new(rect.center().x, rect.top() + 7.0),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(10.0),
            style.label_color,
        );

        let norm = ((*value - min) / span).clamp(0.0, 1.0) as f32;
        let start_angle = 135.0_f32.to_radians();
        let sweep = 270.0_f32.to_radians();
        let current_angle = start_angle + norm * sweep;

        // Background + active ring
        draw_arc(
            p,
            center,
            r + 4.0,
            start_angle,
            start_angle + sweep,
            Stroke::new(2.5_f32, Color32::from_rgb(30, 34, 44)),
        );
        if norm > 0.002 {
            draw_arc(
                p,
                center,
                r + 4.0,
                start_angle,
                current_angle,
                Stroke::new(2.8_f32, style.accent),
            );
        }

        // Machined dark aluminum dial
        let active = response.hovered() || response.dragged();
        p.circle(
            center,
            r,
            Color32::from_rgb(20, 22, 28),
            Stroke::new(
                1.2_f32,
                if active {
                    BORDER_LIT
                } else {
                    Color32::from_rgb(44, 49, 62)
                },
            ),
        );
        p.circle_filled(center, r * 0.78, Color32::from_rgb(28, 31, 40));
        p.circle_stroke(
            center,
            r * 0.78,
            Stroke::new(1.0_f32, Color32::from_rgb(52, 58, 72)),
        );

        let dir = Vec2::new(current_angle.cos(), current_angle.sin());
        p.line_segment(
            [center + dir * (r * 0.25), center + dir * (r * 0.72)],
            Stroke::new(2.2_f32, style.accent),
        );

        p.text(
            Pos2::new(rect.center().x, rect.bottom() - 7.0),
            Align2::CENTER_CENTER,
            value_text,
            FontId::monospace(10.5),
            style.value_color,
        );
    }

    response.on_hover_text(format!(
        "{label}: {value_text}  (drag / scroll / dbl-click reset)"
    ))
}

/// Uniform dark bordered hardware toggle pill (lit with `accent` when active).
pub fn toggle_pill(ui: &mut Ui, active: bool, label: &str, accent: Color32) -> Response {
    let fill = if active {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 36)
    } else {
        Color32::from_rgb(20, 22, 28)
    };
    let stroke = Stroke::new(1.0_f32, if active { accent } else { BORDER_DIM });
    let text_col = if active { TEXT_PRIMARY } else { TEXT_MUTED };
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .monospace()
                .strong()
                .size(10.5)
                .color(text_col),
        )
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(6)),
    )
}

/// Subtle Quad Cortex background dot grid painted inside the signal-chain container.
pub fn paint_grid_backdrop(ui: &Ui, rect: Rect) {
    let p = ui.painter();
    let dot_col = Color32::from_rgb(26, 29, 38);
    let step = 22.0_f32;
    let cols = ((rect.width() - 22.0).max(0.0) / step) as usize;
    let rows = ((rect.height() - 22.0).max(0.0) / step) as usize;
    for row in 0..=rows {
        let y = rect.top() + 14.0 + row as f32 * step;
        for col in 0..=cols {
            let x = rect.left() + 14.0 + col as f32 * step;
            p.circle_filled(Pos2::new(x, y), 1.0, dot_col);
        }
    }
}

pub fn led_dot(ui: &mut Ui, on: bool, active_color: Color32, radius: f32) {
    let size = Vec2::splat(radius * 2.0 + 4.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    paint_led(ui.painter(), rect.center(), on, active_color, radius);
}

pub fn input_meter_bar(ui: &mut Ui, peak_linear: f32, width: f32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(4), Color32::from_rgb(8, 9, 12));
    p.rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.0_f32, BORDER_DIM),
        StrokeKind::Inside,
    );

    let db = if peak_linear > 1e-5 {
        20.0 * peak_linear.log10()
    } else {
        -60.0
    };
    let norm = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let segments = 22usize;
    let lit = (norm * segments as f32).round() as usize;
    let inner = rect.shrink(2.0);
    let seg_w = (inner.width() - (segments - 1) as f32 * 1.5) / segments as f32;

    for i in 0..segments {
        let x0 = inner.left() + i as f32 * (seg_w + 1.5);
        let seg = Rect::from_min_size(Pos2::new(x0, inner.top()), Vec2::new(seg_w, inner.height()));
        let col = if i < lit {
            if i >= segments - 2 {
                ACCENT_RED
            } else if i >= segments - 5 {
                ACCENT_AMBER
            } else {
                ACCENT_GREEN
            }
        } else {
            Color32::from_rgb(22, 24, 31)
        };
        p.rect_filled(seg, CornerRadius::same(1), col);
    }
}

/// Segmented real-time DSP CPU% meter matching `input_meter_bar` styling, with peak-hold tick.
pub fn dsp_cpu_meter_bar(ui: &mut Ui, cpu_pct: f32, peak_pct: f32, width: f32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(4), Color32::from_rgb(8, 9, 12));
    p.rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.0_f32, BORDER_DIM),
        StrokeKind::Inside,
    );

    let norm = (cpu_pct / 100.0).clamp(0.0, 1.0);
    let peak_norm = (peak_pct / 100.0).clamp(0.0, 1.0);
    let segments = 12usize;
    let lit = (norm * segments as f32).round() as usize;
    let peak_idx = if peak_pct > 1.0 {
        Some(((peak_norm * (segments - 1) as f32).round() as usize).min(segments - 1))
    } else {
        None
    };

    let inner = rect.shrink(2.0);
    let seg_w = (inner.width() - (segments - 1) as f32 * 1.5) / segments as f32;

    for i in 0..segments {
        let x0 = inner.left() + i as f32 * (seg_w + 1.5);
        let seg = Rect::from_min_size(Pos2::new(x0, inner.top()), Vec2::new(seg_w, inner.height()));
        let active_col = if i >= segments - 2 {
            ACCENT_RED
        } else if i >= segments - 5 {
            ACCENT_AMBER
        } else {
            ACCENT_GREEN
        };
        let col = if i < lit || peak_idx == Some(i) {
            active_col
        } else {
            Color32::from_rgb(22, 24, 31)
        };
        p.rect_filled(seg, CornerRadius::same(1), col);
    }
}

fn paint_tile_icon(p: &egui::Painter, c: Pos2, icon: TileIcon, col: Color32) {
    let s = Stroke::new(1.3_f32, col);
    match icon {
        TileIcon::Gate => {
            // Threshold step waveform
            p.line_segment(
                [
                    Pos2::new(c.x - 5.0, c.y + 3.0),
                    Pos2::new(c.x - 1.0, c.y + 3.0),
                ],
                s,
            );
            p.line_segment(
                [
                    Pos2::new(c.x - 1.0, c.y + 3.0),
                    Pos2::new(c.x - 1.0, c.y - 3.0),
                ],
                s,
            );
            p.line_segment(
                [
                    Pos2::new(c.x - 1.0, c.y - 3.0),
                    Pos2::new(c.x + 5.0, c.y - 3.0),
                ],
                s,
            );
        }
        TileIcon::Amp => {
            // Amp head rectangle with tiny grille line
            let r = Rect::from_center_size(c, Vec2::new(12.0, 8.0));
            p.rect_stroke(r, CornerRadius::same(1), s, StrokeKind::Inside);
            p.line_segment(
                [
                    Pos2::new(r.left() + 2.0, r.bottom() - 2.5),
                    Pos2::new(r.right() - 2.0, r.bottom() - 2.5),
                ],
                s,
            );
        }
        TileIcon::Cab => {
            // Speaker cone circle
            p.circle_stroke(c, 5.0, s);
            p.circle_filled(c, 1.8, col);
        }
        TileIcon::Drive => {
            // Clipped wave
            p.line_segment(
                [
                    Pos2::new(c.x - 5.0, c.y + 3.0),
                    Pos2::new(c.x - 2.0, c.y - 3.0),
                ],
                s,
            );
            p.line_segment(
                [
                    Pos2::new(c.x - 2.0, c.y - 3.0),
                    Pos2::new(c.x + 2.0, c.y - 3.0),
                ],
                s,
            );
            p.line_segment(
                [
                    Pos2::new(c.x + 2.0, c.y - 3.0),
                    Pos2::new(c.x + 5.0, c.y + 3.0),
                ],
                s,
            );
        }
        TileIcon::Dynamics => {
            // 3 vertical EQ/comp bars
            p.line_segment(
                [
                    Pos2::new(c.x - 4.0, c.y + 4.0),
                    Pos2::new(c.x - 4.0, c.y - 1.0),
                ],
                s,
            );
            p.line_segment([Pos2::new(c.x, c.y + 4.0), Pos2::new(c.x, c.y - 4.0)], s);
            p.line_segment(
                [
                    Pos2::new(c.x + 4.0, c.y + 4.0),
                    Pos2::new(c.x + 4.0, c.y - 2.0),
                ],
                s,
            );
        }
        TileIcon::Modulation => {
            // Smooth sine-like chevron wave
            p.line_segment(
                [Pos2::new(c.x - 5.0, c.y), Pos2::new(c.x - 2.0, c.y - 3.5)],
                s,
            );
            p.line_segment(
                [
                    Pos2::new(c.x - 2.0, c.y - 3.5),
                    Pos2::new(c.x + 2.0, c.y + 3.5),
                ],
                s,
            );
            p.line_segment(
                [Pos2::new(c.x + 2.0, c.y + 3.5), Pos2::new(c.x + 5.0, c.y)],
                s,
            );
        }
    }
}

fn paint_led(p: &egui::Painter, center: Pos2, on: bool, active_color: Color32, radius: f32) {
    if on {
        let glow = Color32::from_rgba_unmultiplied(
            active_color.r(),
            active_color.g(),
            active_color.b(),
            75,
        );
        p.circle_filled(center, radius + 2.2, glow);
        p.circle_filled(center, radius, active_color);
    } else {
        p.circle_filled(center, radius, Color32::from_rgb(40, 44, 54));
    }
}

fn draw_arc(
    p: &egui::Painter,
    center: Pos2,
    radius: f32,
    start_rad: f32,
    end_rad: f32,
    stroke: Stroke,
) {
    let steps = 28usize;
    let delta = end_rad - start_rad;
    if delta.abs() < 1e-4 {
        return;
    }
    let points: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let a = (start_rad + t * delta) % TAU;
            Pos2::new(center.x + a.cos() * radius, center.y + a.sin() * radius)
        })
        .collect();
    p.add(egui::Shape::line(points, stroke));
}

fn dim_color(c: Color32, factor: f32) -> Color32 {
    Color32::from_rgb(
        (f32::from(c.r()) * factor) as u8,
        (f32::from(c.g()) * factor) as u8,
        (f32::from(c.b()) * factor) as u8,
    )
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('.');
        out
    }
}
