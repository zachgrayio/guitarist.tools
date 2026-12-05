//! Ratatui rendering: header with live DSP CPU% & peak meters, responsive window-wrapping
//! `tui-scrollview` grid with interactive faceplate rotary knobs, 2-column bottom inspector,
//! and searchable/sortable/tabbed modals with zero title clipping.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Table, TableState, Tabs, Widget,
};
use rig_core::rig::gate::INPUT_GATE_OFF_DB;
use tui_scrollview::{ScrollView, ScrollbarVisibility};

use crate::app::{
    CellHit, FocusPane, GRID_SLOTS, GridBlock, GridKnobHit, ModalOverlay, ParamHit,
    PedalCategoryFilter, TuiApp,
};
use crate::catalog::{PedalPosition, find_pedal_def};
use crate::knob::{KnobProps, MiniFaderKnob};

const BG_DARK: Color = Color::Rgb(11, 13, 17);
const BG_PANEL: Color = Color::Rgb(17, 19, 25);
const BG_TILE: Color = Color::Rgb(24, 27, 36);
const BG_TILE_OFF: Color = Color::Rgb(17, 19, 24);
const BORDER_DIM: Color = Color::Rgb(46, 52, 68);
const TEXT_PRIMARY: Color = Color::Rgb(234, 238, 246);
const TEXT_MUTED: Color = Color::Rgb(120, 128, 146);
const ACCENT_AMBER: Color = Color::Rgb(245, 158, 11);
const ACCENT_CYAN: Color = Color::Rgb(56, 189, 248);
const ACCENT_GREEN: Color = Color::Rgb(34, 197, 94);
const ACCENT_RED: Color = Color::Rgb(239, 68, 68);
const ACCENT_CAB: Color = Color::Rgb(129, 140, 248);

struct FaceplateKnob {
    param_idx: usize,
    short: char,
    label: &'static str,
    norm: f64,
    accent: Color,
}

pub fn render(frame: &mut Frame<'_>, app: &mut TuiApp) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Style::default().bg(BG_DARK)), area);

    let inspector_h = if area.height >= 30 { 11 } else { 9 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(inspector_h),
            Constraint::Length(1),
        ])
        .split(area);

    app.cell_hits.clear();
    app.knob_hits.clear();
    app.param_hits.clear();
    app.modal_area = Rect::default();
    app.modal_row_hits.clear();
    app.modal_tab_hits.clear();
    app.modal_sort_hit = Rect::default();

    render_header(frame, chunks[0], app);
    render_wrapping_grid(frame, chunks[1], app);
    render_inspector(frame, chunks[2], app);
    render_footer(frame, chunks[3], app);

    match app.modal {
        ModalOverlay::None => {}
        ModalOverlay::AddPedal => render_add_pedal_modal(frame, area, app),
        ModalOverlay::AudioSettings => render_audio_modal(frame, area, app),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Header bar with engine toggle, peak meter, DSP CPU% meter, telemetry, and right action buttons"
)]
fn render_header(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER_DIM))
        .style(Style::default().bg(BG_PANEL));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let power_txt = if app.busy_audio {
        " [...] "
    } else if app.status.running {
        " ● LIVE "
    } else {
        " ○ START "
    };
    let power_bg = if app.status.running {
        Color::Rgb(20, 83, 45)
    } else {
        Color::Rgb(34, 38, 48)
    };

    let mute_txt = if !app.status.running {
        ""
    } else if app.status.output_open {
        " OUT "
    } else {
        " MUTED "
    };
    let mute_bg = if app.status.output_open {
        Color::Rgb(20, 83, 45)
    } else {
        Color::Rgb(127, 29, 29)
    };

    let meter_bar = make_peak_bar(app.peak_smoothed, 12);
    let cpu_col = if app.cpu_smoothed >= 80.0 {
        ACCENT_RED
    } else if app.cpu_smoothed >= 50.0 {
        ACCENT_AMBER
    } else {
        ACCENT_GREEN
    };
    let cpu_bar = make_cpu_bar(app.cpu_smoothed, 8);
    let cpu_text = if app.status.running {
        format!(
            "DSP {:4.1}% (pk {:4.1}%)",
            app.cpu_smoothed, app.cpu_peak_hold
        )
    } else {
        "DSP  0.0%".to_string()
    };

    let telemetry = if app.status.running {
        format!(
            "{}kHz {}smp {:.1}ms ur:{}",
            app.status.sample_rate / 1000,
            app.status.buffer_frames,
            app.status.latency_ms,
            app.status.underruns,
        )
    } else {
        "STANDBY".to_string()
    };

    let zoom_lbl = format!(" Zoom:{} ", app.zoom.label());

    let mut x = inner.x;
    app.hits.btn_power = Rect::new(x, inner.y, power_txt.chars().count() as u16, 1);
    x = x.saturating_add(app.hits.btn_power.width + 1);
    if mute_txt.is_empty() {
        app.hits.btn_mute = Rect::default();
    } else {
        app.hits.btn_mute = Rect::new(x, inner.y, mute_txt.chars().count() as u16, 1);
    }

    let right_end = inner.x.saturating_add(inner.width);
    app.hits.btn_audio = Rect::new(right_end.saturating_sub(11), inner.y, 11, 1);
    app.hits.btn_add = Rect::new(right_end.saturating_sub(21), inner.y, 9, 1);
    app.hits.btn_zoom_in = Rect::new(right_end.saturating_sub(25), inner.y, 3, 1);
    app.hits.btn_zoom_out = Rect::new(right_end.saturating_sub(29), inner.y, 3, 1);

    let mut spans = vec![
        Span::styled(
            power_txt,
            Style::default()
                .fg(TEXT_PRIMARY)
                .bg(power_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
    ];
    if !mute_txt.is_empty() {
        spans.push(Span::styled(
            mute_txt,
            Style::default()
                .fg(TEXT_PRIMARY)
                .bg(mute_bg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled("IN ", Style::default().fg(TEXT_MUTED)));
    spans.extend(meter_bar);
    spans.push(Span::styled(" │ ", Style::default().fg(BORDER_DIM)));
    spans.push(Span::styled(cpu_text, Style::default().fg(cpu_col)));
    spans.push(Span::raw(" "));
    spans.push(Span::styled(cpu_bar, Style::default().fg(cpu_col)));
    spans.push(Span::styled(" │ ", Style::default().fg(BORDER_DIM)));
    spans.push(Span::styled(
        telemetry,
        Style::default().fg(if app.status.running {
            ACCENT_CYAN
        } else {
            TEXT_MUTED
        }),
    ));
    spans.push(Span::styled(" │ ", Style::default().fg(BORDER_DIM)));
    spans.push(Span::styled(
        format!("OUT {:3.0}%", app.params.volume * 100.0),
        Style::default().fg(TEXT_PRIMARY),
    ));

    frame.render_widget(Paragraph::new(Line::from(spans)), inner);

    if inner.width > 40 {
        let btns = Line::from(vec![
            Span::styled(zoom_lbl, Style::default().fg(TEXT_MUTED)),
            Span::styled("[-]", Style::default().fg(ACCENT_CYAN)),
            Span::raw(" "),
            Span::styled("[+]", Style::default().fg(ACCENT_CYAN)),
            Span::raw(" "),
            Span::styled(
                " +Pedal ",
                Style::default().fg(TEXT_PRIMARY).bg(Color::Rgb(34, 38, 48)),
            ),
            Span::raw(" "),
            Span::styled(
                " F2 Audio ",
                Style::default().fg(TEXT_PRIMARY).bg(Color::Rgb(34, 38, 48)),
            ),
        ]);
        let right_w = 39u16.min(inner.width);
        let right_rect = Rect::new(right_end.saturating_sub(right_w), inner.y, right_w, 1);
        frame.render_widget(Paragraph::new(btns).alignment(Alignment::Right), right_rect);
    }
}

fn render_wrapping_grid(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp) {
    let focused = app.focus == FocusPane::Grid;
    let inner_est = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    let (tile_w, tile_h) = app.zoom.cell_size(inner_est);
    let gap_x = 2u16;
    let gap_y = 1u16;
    // Reserve 1 column on right for ScrollView's vertical scrollbar so tiles NEVER clip!
    let usable_w = inner_est.width.saturating_sub(2);
    let cols = usize::from(((usable_w + gap_x) / (tile_w + gap_x)).clamp(1, 8));
    app.grid_cols = cols;
    let rows = GRID_SLOTS.div_ceil(cols);

    let title = format!(" SIGNAL GRID ({cols}x{rows} · Zoom {}) ", app.zoom.label());
    let bottom_hint = " Drag tiles to route · Drag/Scroll knobs on tile · +/- Zoom · Scroll wheel ";
    let outer = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(if focused { ACCENT_CYAN } else { TEXT_MUTED })
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            truncate(bottom_hint, area.width.saturating_sub(4) as usize),
            Style::default().fg(TEXT_MUTED),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if focused { ACCENT_CYAN } else { BORDER_DIM }))
        .style(Style::default().bg(BG_DARK));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);
    app.hits.grid_area = inner;

    let content_w = (cols as u16 * (tile_w + gap_x))
        .saturating_sub(gap_x)
        .max(inner.width.saturating_sub(1));
    let content_h = (rows as u16 * (tile_h + gap_y)).max(inner.height);

    // Clamp ScrollView vertical offset to valid range
    let max_scroll_y = content_h.saturating_sub(inner.height);
    let cur_off = app.scroll_state.offset();
    if cur_off.y > max_scroll_y || cur_off.x > 0 {
        app.scroll_state.set_offset(ratatui::layout::Position {
            x: 0,
            y: cur_off.y.min(max_scroll_y),
        });
    }
    let scroll_y = app.scroll_state.offset().y;

    let mut scroll_view = ScrollView::new(Size::new(content_w, content_h))
        .horizontal_scrollbar_visibility(ScrollbarVisibility::Never)
        .vertical_scrollbar_visibility(ScrollbarVisibility::Automatic);

    {
        let buf = scroll_view.buf_mut();
        Block::default()
            .style(Style::default().bg(BG_DARK))
            .render(Rect::new(0, 0, content_w, content_h), buf);

        for slot_idx in 0..GRID_SLOTS {
            let r = slot_idx / cols;
            let c = slot_idx % cols;
            let vx = c as u16 * (tile_w + gap_x);
            let vy = r as u16 * (tile_h + gap_y);
            let tile_rect = Rect::new(vx, vy, tile_w, tile_h);

            // Wire connector to the next slot on the same row
            if c + 1 < cols && slot_idx + 1 < GRID_SLOTS {
                let wire_y = vy + tile_h / 2;
                Paragraph::new("──")
                    .style(Style::default().fg(BORDER_DIM))
                    .render(Rect::new(vx + tile_w, wire_y, gap_x, 1), buf);
            }

            let is_selected = app.cursor == slot_idx;
            let is_drag_src = app.dragging_from == Some(slot_idx);
            let is_drag_dst =
                app.drag_hover == Some(slot_idx) && app.dragging_from != Some(slot_idx);

            let local_knobs = render_tile_into_buffer(
                buf,
                tile_rect,
                app,
                slot_idx,
                is_selected,
                is_drag_src,
                is_drag_dst,
            );

            // Project visible portion of tile & its faceplate knobs into screen coordinates for mouse hit-testing!
            if vy + tile_h > scroll_y && vy < scroll_y + inner.height {
                let vis_top = vy.max(scroll_y);
                let vis_bot = (vy + tile_h).min(scroll_y + inner.height);
                let screen_rect = Rect::new(
                    inner.x + vx,
                    inner.y + (vis_top - scroll_y),
                    tile_w.min(inner.width.saturating_sub(vx)),
                    vis_bot.saturating_sub(vis_top),
                );
                app.cell_hits.push(CellHit {
                    slot_idx,
                    rect: screen_rect,
                });

                for (param_idx, kr) in local_knobs {
                    if kr.y >= scroll_y && kr.y + kr.height <= scroll_y + inner.height {
                        app.knob_hits.push(GridKnobHit {
                            slot_idx,
                            param_idx,
                            rect: Rect::new(
                                inner.x + kr.x,
                                inner.y + (kr.y - scroll_y),
                                kr.width,
                                kr.height,
                            ),
                        });
                    }
                }
            }
        }
    }

    frame.render_stateful_widget(scroll_view, inner, &mut app.scroll_state);
}

fn render_tile_into_buffer(
    buf: &mut Buffer,
    rect: Rect,
    app: &TuiApp,
    slot_idx: usize,
    selected: bool,
    drag_src: bool,
    drag_dst: bool,
) -> Vec<(usize, Rect)> {
    let mut knob_rects = Vec::new();
    let Some(block) = app.slots[slot_idx].as_ref() else {
        let border_col = if drag_dst {
            ACCENT_CYAN
        } else if selected {
            ACCENT_AMBER
        } else {
            Color::Rgb(34, 38, 48)
        };
        let empty = Block::default()
            .borders(Borders::ALL)
            .border_type(if drag_dst || selected {
                BorderType::Double
            } else {
                BorderType::Plain
            })
            .border_style(Style::default().fg(border_col))
            .style(Style::default().bg(Color::Rgb(13, 15, 20)));
        let inner = empty.inner(rect);
        empty.render(rect, buf);
        if inner.height >= 1 {
            let label = if drag_dst { "DROP" } else { "+" };
            let mid_y = inner.y + inner.height / 2;
            Paragraph::new(label)
                .alignment(Alignment::Center)
                .style(Style::default().fg(if drag_dst {
                    ACCENT_CYAN
                } else {
                    Color::Rgb(54, 60, 76)
                }))
                .render(Rect::new(inner.x, mid_y, inner.width, 1), buf);
        }
        return knob_rects;
    };

    let (_, title, accent, enabled, clamping, knobs) = tile_metadata_and_knobs(app, block);

    let border_col = if drag_dst {
        ACCENT_CYAN
    } else if drag_src {
        Color::Rgb(168, 85, 247)
    } else if selected {
        accent
    } else if enabled {
        BORDER_DIM
    } else {
        Color::Rgb(32, 35, 44)
    };

    let tile_bg = if drag_src {
        Color::Rgb(20, 18, 30)
    } else if enabled {
        BG_TILE
    } else {
        BG_TILE_OFF
    };

    let status_dot = if clamping {
        Span::styled(" ●CLAMP ", Style::default().fg(ACCENT_RED))
    } else if enabled {
        Span::styled(" ●ON ", Style::default().fg(accent))
    } else {
        Span::styled(" ○OFF ", Style::default().fg(TEXT_MUTED))
    };

    let title_max = rect.width.saturating_sub(4) as usize;
    let cell_block = Block::default()
        .title(Span::styled(
            format!(" {} ", truncate(&title, title_max)),
            Style::default()
                .fg(if enabled { accent } else { TEXT_MUTED })
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(status_dot)
        .borders(Borders::ALL)
        .border_type(if selected || drag_dst {
            BorderType::Thick
        } else {
            BorderType::Rounded
        })
        .border_style(Style::default().fg(border_col))
        .style(Style::default().bg(tile_bg));

    let inner = cell_block.inner(rect);
    cell_block.render(rect, buf);

    // Render interactive vertical rack faders directly on the tile faceplate!
    if !knobs.is_empty() && inner.height >= 1 {
        let count = knobs.len().min(3);
        let slot_w = (inner.width / count as u16).max(3);
        let start_x = inner.x + inner.width.saturating_sub(slot_w * count as u16) / 2;

        for (i, k) in knobs.iter().take(count).enumerate() {
            let kx = start_x + i as u16 * slot_w;
            let k_rect = Rect::new(kx, inner.y, slot_w, inner.height);
            let is_dragging_this = matches!(app.dragging_knob, Some((si, pi, _)) if si == slot_idx && pi == k.param_idx);
            let props = KnobProps {
                short: k.short,
                label: k.label,
                norm: k.norm,
                accent: k.accent,
                active: is_dragging_this,
                enabled,
            };
            MiniFaderKnob { props }.render(k_rect, buf);
            knob_rects.push((k.param_idx, k_rect));
        }
    } else if inner.height >= 1 {
        let mid_y = inner.y + inner.height / 2;
        Paragraph::new(Line::from(Span::styled(
            "Cabinet IR",
            Style::default().fg(TEXT_MUTED),
        )))
        .alignment(Alignment::Center)
        .render(Rect::new(inner.x, mid_y, inner.width, 1), buf);
    }

    knob_rects
}

fn tile_metadata_and_knobs(
    app: &TuiApp,
    block: &GridBlock,
) -> (&'static str, String, Color, bool, bool, Vec<FaceplateKnob>) {
    match block {
        GridBlock::Gate => {
            let on = app.params.input_gate_db > INPUT_GATE_OFF_DB;
            let knobs = vec![
                FaceplateKnob {
                    param_idx: 0,
                    short: 'T',
                    label: "TRIM",
                    norm: (f64::from(app.params.trim_db) + 24.0) / 48.0,
                    accent: ACCENT_AMBER,
                },
                FaceplateKnob {
                    param_idx: 1,
                    short: 'G',
                    label: "GATE",
                    norm: (f64::from(app.params.input_gate_db) + 90.0) / 70.0,
                    accent: if app.status.input_gate_clamping {
                        ACCENT_RED
                    } else {
                        ACCENT_CYAN
                    },
                },
            ];
            (
                "GATE",
                "Noise Gate".to_string(),
                ACCENT_CYAN,
                on,
                app.status.input_gate_clamping,
                knobs,
            )
        }
        GridBlock::NamAmp => {
            let knobs = vec![
                FaceplateKnob {
                    param_idx: 1,
                    short: 'I',
                    label: "IN",
                    norm: (f64::from(app.params.input_db) + 24.0) / 48.0,
                    accent: ACCENT_AMBER,
                },
                FaceplateKnob {
                    param_idx: 2,
                    short: 'O',
                    label: "OUT",
                    norm: (f64::from(app.params.output_db) + 24.0) / 48.0,
                    accent: ACCENT_AMBER,
                },
                FaceplateKnob {
                    param_idx: 3,
                    short: 'G',
                    label: "GATE",
                    norm: (f64::from(app.params.gate_threshold_db) + 100.0) / 80.0,
                    accent: ACCENT_CYAN,
                },
            ];
            (
                "AMP",
                app.active_model_label(),
                ACCENT_AMBER,
                app.params.nam_enabled,
                false,
                knobs,
            )
        }
        GridBlock::CabIr => (
            "CAB",
            app.active_ir_label(),
            ACCENT_CAB,
            app.params.cab_enabled && app.params.nam_enabled,
            false,
            Vec::new(),
        ),
        GridBlock::Pedal(slot) => {
            let def = find_pedal_def(&slot.kind);
            let cat_lbl = match slot.position {
                PedalPosition::Pre => "PRE FX",
                PedalPosition::Post => "POST FX",
            };
            let knobs: Vec<FaceplateKnob> = def
                .knobs
                .iter()
                .enumerate()
                .map(|(i, k)| {
                    let v = slot.params.get(k.key).copied().unwrap_or(k.default_value);
                    let norm = ((v - k.min) / (k.max - k.min).max(f64::EPSILON)).clamp(0.0, 1.0);
                    FaceplateKnob {
                        param_idx: i + 1,
                        short: k.label.chars().next().unwrap_or('K'),
                        label: k.label,
                        norm,
                        accent: def.accent,
                    }
                })
                .collect();
            (
                cat_lbl,
                def.name.to_string(),
                def.accent,
                slot.enabled,
                false,
                knobs,
            )
        }
    }
}

fn render_inspector(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp) {
    let focused = app.focus == FocusPane::Inspector;
    let title = match app.selected_block() {
        Some(GridBlock::Gate) => " INSPECTOR ─ Noise Gate [GATE · INPUT] ".to_string(),
        Some(GridBlock::NamAmp) => {
            format!(" INSPECTOR ─ {} [AMP · NAM] ", app.active_model_label())
        }
        Some(GridBlock::CabIr) => {
            format!(" INSPECTOR ─ {} [CAB · IR] ", app.active_ir_label())
        }
        Some(GridBlock::Pedal(slot)) => {
            let def = find_pedal_def(&slot.kind);
            let pos = match slot.position {
                PedalPosition::Pre => "PRE-AMP",
                PedalPosition::Post => "POST-AMP FX",
            };
            format!(
                " INSPECTOR ─ {} {} ({}) [{} · {}] ",
                def.brand,
                def.name,
                def.model_code,
                pos,
                def.category.label()
            )
        }
        None => format!(
            " INSPECTOR ─ Empty Slot #{} ─ Press 'a' or double-click to add pedal ",
            app.cursor + 1
        ),
    };

    let block = Block::default()
        .title(Span::styled(
            truncate(&title, area.width.saturating_sub(4) as usize),
            Style::default()
                .fg(if focused { ACCENT_AMBER } else { TEXT_PRIMARY })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if focused { ACCENT_AMBER } else { BORDER_DIM }))
        .style(Style::default().bg(BG_PANEL));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.hits.inspector_area = inner;

    let rows = build_inspector_rows(app);
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new("Empty grid slot — press [a] to insert a stompbox pedal, or drag any existing block here.")
                .style(Style::default().fg(TEXT_MUTED)),
            inner,
        );
        return;
    }

    // Always 2 columns for consistent slider width across all block types.
    let col_w = (inner.width / 2).max(20);
    let rows_per_col = rows.len().div_ceil(2).max(1);

    for (idx, row) in rows.iter().enumerate() {
        let col = u16::from(idx >= rows_per_col);
        let r = if idx >= rows_per_col {
            idx - rows_per_col
        } else {
            idx
        };
        if r as u16 >= inner.height {
            continue;
        }
        let row_x = inner.x + col * col_w;
        let row_y = inner.y + r as u16;
        let selected = focused && app.inspector_idx == idx;

        let label_w = 14u16;
        let val_w = 14u16;
        let bar_w = col_w.saturating_sub(label_w + val_w + 4).max(8);
        let bar_rect = Rect::new(row_x + label_w + 2, row_y, bar_w, 1);
        app.param_hits.push(ParamHit {
            index: idx,
            bar_rect,
        });

        let prefix = if selected { "▸ " } else { "  " };
        let bar_accent = if selected { ACCENT_AMBER } else { row.accent };
        let mut spans = vec![Span::styled(
            format!("{prefix}{:<12}", truncate(&row.label, 12)),
            Style::default().fg(if selected { ACCENT_AMBER } else { TEXT_PRIMARY }),
        )];
        if let Some(n) = row.norm {
            spans.extend(make_slider_spans(n, bar_w as usize, bar_accent));
        } else {
            let pill = format!(
                "[ {:^width$} ]",
                row.value_text,
                width = (bar_w as usize).saturating_sub(4)
            );
            spans.push(Span::styled(pill, Style::default().fg(bar_accent)));
        }
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            format!("{:<12}", truncate(&row.value_text, 12)),
            Style::default().fg(TEXT_PRIMARY),
        ));
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(row_x, row_y, col_w, 1),
        );
    }
}

struct InspectorRow {
    label: String,
    value_text: String,
    norm: Option<f64>,
    accent: Color,
}

#[expect(
    clippy::too_many_lines,
    reason = "Flat inspector row builder for Gate, NAM Amp, Cab IR, and Pedal parameters"
)]
fn build_inspector_rows(app: &TuiApp) -> Vec<InspectorRow> {
    match app.selected_block() {
        Some(GridBlock::Gate) => {
            let gate_off = app.params.input_gate_db <= INPUT_GATE_OFF_DB;
            let in_ch_name = app
                .status
                .input_channel_names
                .get(app.input_channel as usize)
                .cloned()
                .unwrap_or_else(|| format!("Ch {}", app.input_channel + 1));
            vec![
                InspectorRow {
                    label: "In Trim".to_string(),
                    value_text: format!("{:+.1} dB", app.params.trim_db),
                    norm: Some((f64::from(app.params.trim_db) + 24.0) / 48.0),
                    accent: ACCENT_AMBER,
                },
                InspectorRow {
                    label: "Gate Thresh".to_string(),
                    value_text: if gate_off {
                        "OFF".to_string()
                    } else if app.status.input_gate_clamping {
                        format!("{:.0} dB CLAMP", app.params.input_gate_db)
                    } else {
                        format!("{:.0} dB", app.params.input_gate_db)
                    },
                    norm: Some((f64::from(app.params.input_gate_db) + 90.0) / 70.0),
                    accent: if app.status.input_gate_clamping {
                        ACCENT_RED
                    } else {
                        ACCENT_CYAN
                    },
                },
                InspectorRow {
                    label: "Input Ch".to_string(),
                    value_text: in_ch_name,
                    norm: None,
                    accent: ACCENT_CYAN,
                },
                InspectorRow {
                    label: "Output Pair".to_string(),
                    value_text: format!(
                        "Out {}-{}",
                        app.output_pair * 2 + 1,
                        app.output_pair * 2 + 2
                    ),
                    norm: None,
                    accent: ACCENT_GREEN,
                },
            ]
        }
        Some(GridBlock::NamAmp) => vec![
            InspectorRow {
                label: "NAM Model".to_string(),
                value_text: app.active_model_label(),
                norm: None,
                accent: ACCENT_AMBER,
            },
            InspectorRow {
                label: "Input Gain".to_string(),
                value_text: format!("{:+.1} dB", app.params.input_db),
                norm: Some((f64::from(app.params.input_db) + 24.0) / 48.0),
                accent: ACCENT_AMBER,
            },
            InspectorRow {
                label: "Output Gain".to_string(),
                value_text: format!("{:+.1} dB", app.params.output_db),
                norm: Some((f64::from(app.params.output_db) + 24.0) / 48.0),
                accent: ACCENT_AMBER,
            },
            InspectorRow {
                label: "Amp Gate".to_string(),
                value_text: if app.params.gate_threshold_db <= -99.0 {
                    "OFF".to_string()
                } else {
                    format!("{:.0} dB", app.params.gate_threshold_db)
                },
                norm: Some((f64::from(app.params.gate_threshold_db) + 100.0) / 80.0),
                accent: ACCENT_CYAN,
            },
            InspectorRow {
                label: "Norm -18dB".to_string(),
                value_text: if app.params.normalize { "ON" } else { "OFF" }.to_string(),
                norm: None,
                accent: ACCENT_CYAN,
            },
            InspectorRow {
                label: "Post-EQ".to_string(),
                value_text: if app.params.eq_enabled { "ON" } else { "OFF" }.to_string(),
                norm: None,
                accent: ACCENT_AMBER,
            },
            InspectorRow {
                label: "Bass".to_string(),
                value_text: format!("{:.0}", app.params.bass),
                norm: Some(f64::from(app.params.bass) / 100.0),
                accent: if app.params.eq_enabled {
                    ACCENT_AMBER
                } else {
                    TEXT_MUTED
                },
            },
            InspectorRow {
                label: "Mid".to_string(),
                value_text: format!("{:.0}", app.params.mid),
                norm: Some(f64::from(app.params.mid) / 100.0),
                accent: if app.params.eq_enabled {
                    ACCENT_AMBER
                } else {
                    TEXT_MUTED
                },
            },
            InspectorRow {
                label: "Treble".to_string(),
                value_text: format!("{:.0}", app.params.treble),
                norm: Some(f64::from(app.params.treble) / 100.0),
                accent: if app.params.eq_enabled {
                    ACCENT_AMBER
                } else {
                    TEXT_MUTED
                },
            },
        ],
        Some(GridBlock::CabIr) => vec![
            InspectorRow {
                label: "Cabinet IR".to_string(),
                value_text: app.active_ir_label(),
                norm: None,
                accent: ACCENT_CAB,
            },
            InspectorRow {
                label: "Cab Active".to_string(),
                value_text: if app.params.cab_enabled {
                    "ON"
                } else {
                    "BYPASSED"
                }
                .to_string(),
                norm: None,
                accent: ACCENT_CAB,
            },
        ],
        Some(GridBlock::Pedal(slot)) => {
            let def = find_pedal_def(&slot.kind);
            let mut rows = vec![InspectorRow {
                label: "Footswitch".to_string(),
                value_text: if slot.enabled { "ENGAGED" } else { "BYPASSED" }.to_string(),
                norm: None,
                accent: def.accent,
            }];
            for knob in def.knobs {
                let v = slot
                    .params
                    .get(knob.key)
                    .copied()
                    .unwrap_or(knob.default_value);
                let norm =
                    ((v - knob.min) / (knob.max - knob.min).max(f64::EPSILON)).clamp(0.0, 1.0);
                rows.push(InspectorRow {
                    label: knob.label.to_string(),
                    value_text: format!("{v:.0}{}", knob.unit),
                    norm: Some(norm),
                    accent: def.accent,
                });
            }
            rows
        }
        None => Vec::new(),
    }
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let msg = app.last_error.as_ref().map_or_else(
        || {
            app.toast.as_ref().map_or_else(
                || {
                    Span::styled(
                        " [s] Start/Stop  [m] Mute  [Space] Bypass  [a] Add  [d] Del  [Shift+Arrows/Drag] Move  [+/-] Zoom  [Tab] Inspector  [p] Rig  [F2] Audio  [q] Quit ",
                        Style::default().fg(TEXT_MUTED),
                    )
                },
                |(toast, _)| Span::styled(format!(" {toast} "), Style::default().fg(ACCENT_GREEN)),
            )
        },
        |err| Span::styled(format!(" ERROR: {err} "), Style::default().fg(ACCENT_RED)),
    );
    frame.render_widget(Paragraph::new(Line::from(msg)), area);
}

#[expect(
    clippy::too_many_lines,
    reason = "Searchable, category-tabbed, sortable Table modal with Scrollbar and mouse hit-testing"
)]
fn render_add_pedal_modal(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp) {
    let popup = centered_rect(72, 22, area);
    app.modal_area = popup;
    frame.render_widget(Clear, popup);

    let bottom_hints = " Type: filter │ Tab: cat │ Ctrl+S: sort │ Enter: add │ Esc: close ";
    let block = Block::default()
        .title(Span::styled(
            " Add Pedal ",
            Style::default()
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            truncate(bottom_hints, popup.width.saturating_sub(4) as usize),
            Style::default().fg(TEXT_MUTED),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(ACCENT_CYAN))
        .style(Style::default().bg(BG_PANEL));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Category Tabs
            Constraint::Length(1), // Search + Sort bar
            Constraint::Length(1), // Divider
            Constraint::Min(4),    // Table + Scrollbar
        ])
        .split(inner);

    // 1. Category Tabs with clickable hitboxes
    let tab_titles: Vec<Line<'_>> = PedalCategoryFilter::ALL
        .iter()
        .map(|c| Line::from(format!(" {} ", c.label())))
        .collect();
    let tabs = Tabs::new(tab_titles)
        .select(app.add_pedal_category.index())
        .style(Style::default().fg(TEXT_MUTED))
        .highlight_style(
            Style::default()
                .fg(TEXT_PRIMARY)
                .bg(Color::Rgb(34, 46, 66))
                .add_modifier(Modifier::BOLD),
        )
        .divider(Span::styled("│", Style::default().fg(BORDER_DIM)));
    frame.render_widget(tabs, sections[0]);

    let mut tx = sections[0].x;
    for cat in PedalCategoryFilter::ALL {
        let w = (cat.label().chars().count() + 2) as u16;
        app.modal_tab_hits
            .push((cat, Rect::new(tx, sections[0].y, w, 1)));
        tx = tx.saturating_add(w + 1);
    }

    // 2. Search input + clickable Sort toggle
    let sort_str = format!(" [Sort: {}] ", app.add_pedal_sort.label());
    let sort_w = sort_str.chars().count() as u16;
    let search_w = sections[1].width.saturating_sub(sort_w + 1);
    let search_line = Line::from(vec![
        Span::styled(" Filter: ", Style::default().fg(TEXT_MUTED)),
        Span::styled(
            if app.add_pedal_filter.is_empty() {
                "type to filter...".to_string()
            } else {
                format!("{}▏", app.add_pedal_filter)
            },
            Style::default().fg(if app.add_pedal_filter.is_empty() {
                Color::Rgb(84, 92, 110)
            } else {
                TEXT_PRIMARY
            }),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(search_line),
        Rect::new(sections[1].x, sections[1].y, search_w, 1),
    );
    let sort_rect = Rect::new(sections[1].x + search_w + 1, sections[1].y, sort_w, 1);
    app.modal_sort_hit = sort_rect;
    frame.render_widget(
        Paragraph::new(Span::styled(
            sort_str,
            Style::default().fg(ACCENT_AMBER).bg(Color::Rgb(30, 34, 44)),
        )),
        sort_rect,
    );

    // 3. Subtle divider
    frame.render_widget(
        Paragraph::new("─".repeat(sections[2].width as usize))
            .style(Style::default().fg(BORDER_DIM)),
        sections[2],
    );

    // 4. Filtered & sorted Table + Scrollbar
    let filtered = app.filtered_pedals();
    if filtered.is_empty() {
        frame.render_widget(
            Paragraph::new("  No pedals match your filter.").style(Style::default().fg(TEXT_MUTED)),
            sections[3],
        );
        return;
    }
    if app.add_pedal_cursor >= filtered.len() {
        app.add_pedal_cursor = 0;
    }

    let table_area = Rect::new(
        sections[3].x,
        sections[3].y,
        sections[3].width.saturating_sub(1),
        sections[3].height,
    );
    let header = Row::new([
        Cell::from("Brand").style(Style::default().fg(TEXT_MUTED)),
        Cell::from("Pedal").style(Style::default().fg(TEXT_MUTED)),
        Cell::from("Code").style(Style::default().fg(TEXT_MUTED)),
        Cell::from("Category").style(Style::default().fg(TEXT_MUTED)),
    ]);

    let rows: Vec<Row<'_>> = filtered
        .iter()
        .map(|p| {
            Row::new([
                Cell::from(p.brand).style(Style::default().fg(p.accent)),
                Cell::from(p.name).style(
                    Style::default()
                        .fg(TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(p.model_code).style(Style::default().fg(TEXT_MUTED)),
                Cell::from(p.category.label()).style(Style::default().fg(TEXT_MUTED)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(10),
            Constraint::Length(18),
            Constraint::Length(8),
            Constraint::Min(16),
        ],
    )
    .header(header)
    .row_highlight_style(
        Style::default()
            .bg(Color::Rgb(34, 44, 62))
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▸ ");

    let mut tstate = TableState::default().with_selected(Some(app.add_pedal_cursor));
    frame.render_stateful_widget(table, table_area, &mut tstate);

    // Record accurate screen hitboxes for visible table rows (row 0 is the header)
    let offset = tstate.offset();
    let visible_rows = table_area.height.saturating_sub(1) as usize;
    for vi in 0..visible_rows {
        let data_idx = offset + vi;
        if data_idx >= filtered.len() {
            break;
        }
        app.modal_row_hits.push((
            data_idx,
            Rect::new(
                table_area.x,
                table_area.y + 1 + vi as u16,
                table_area.width,
                1,
            ),
        ));
    }

    let mut sb_state = ScrollbarState::new(filtered.len()).position(app.add_pedal_cursor);
    frame.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight).style(Style::default().fg(BORDER_DIM)),
        sections[3],
        &mut sb_state,
    );
}

fn render_audio_modal(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp) {
    let popup = centered_rect(68, 8, area);
    app.modal_area = popup;
    frame.render_widget(Clear, popup);

    let bottom_hints = " Click/Scroll/Arrows: change │ r: refresh │ Esc: close ";
    let block = Block::default()
        .title(Span::styled(
            " Audio Routing & Driver ",
            Style::default()
                .fg(ACCENT_AMBER)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            truncate(bottom_hints, popup.width.saturating_sub(4) as usize),
            Style::default().fg(TEXT_MUTED),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(ACCENT_AMBER))
        .style(Style::default().bg(BG_PANEL));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sr = f64::from(app.status.sample_rate.max(48_000));
    let buf_ms = f64::from(app.buffer_frames) / sr * 1000.0;
    let items = [
        ("Driver", app.selected_driver.clone()),
        (
            "Input Device",
            app.selected_input_device
                .clone()
                .unwrap_or_else(|| "Auto-detect interface".to_string()),
        ),
        (
            "Output Device",
            app.selected_output_device
                .clone()
                .unwrap_or_else(|| "Auto-detect interface".to_string()),
        ),
        (
            "Buffer Size",
            format!("{} samples ({buf_ms:.1} ms)", app.buffer_frames),
        ),
    ];

    for (i, (k, v)) in items.iter().enumerate() {
        if i as u16 >= inner.height {
            break;
        }
        let row_rect = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
        app.modal_row_hits.push((i, row_rect));
        let sel = i == app.audio_cursor;
        let bg = if sel {
            Color::Rgb(34, 42, 58)
        } else {
            BG_PANEL
        };
        let pad_len = (inner.width as usize).saturating_sub(20 + v.chars().count());
        let line = Line::from(vec![
            Span::styled(
                format!(" {} {:<15}: ", if sel { "▸" } else { " " }, k),
                Style::default()
                    .fg(if sel { ACCENT_AMBER } else { TEXT_MUTED })
                    .bg(bg),
            ),
            Span::styled(
                format!("{v}{}", " ".repeat(pad_len)),
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .bg(bg)
                    .add_modifier(if sel {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
            ),
        ]);
        frame.render_widget(Paragraph::new(line), row_rect);
    }
}

fn centered_rect(w: u16, h: u16, area: Rect) -> Rect {
    let rw = w.min(area.width.saturating_sub(2));
    let rh = h.min(area.height.saturating_sub(2));
    Rect::new(
        area.x + (area.width.saturating_sub(rw)) / 2,
        area.y + (area.height.saturating_sub(rh)) / 2,
        rw,
        rh,
    )
}

fn make_peak_bar(peak: f32, width: usize) -> Vec<Span<'static>> {
    let db = if peak > 1e-5 {
        20.0 * peak.log10()
    } else {
        -60.0
    };
    let norm = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let lit = (norm * width as f32).round() as usize;
    (0..width)
        .map(|i| {
            if i < lit {
                let col = if i + 2 >= width {
                    ACCENT_RED
                } else if i + 4 >= width {
                    ACCENT_AMBER
                } else {
                    ACCENT_GREEN
                };
                Span::styled("█", Style::default().fg(col))
            } else {
                Span::styled("░", Style::default().fg(Color::Rgb(34, 38, 48)))
            }
        })
        .collect()
}

fn make_cpu_bar(pct: f32, width: usize) -> String {
    let lit = ((pct.clamp(0.0, 100.0) / 100.0) * width as f32).round() as usize;
    let mut s = String::with_capacity(width * 3 + 2);
    s.push('[');
    for i in 0..width {
        s.push(if i < lit { '█' } else { '░' });
    }
    s.push(']');
    s
}

fn make_slider_spans(norm: f64, width: usize, accent: Color) -> [Span<'static>; 5] {
    let inner = width.saturating_sub(2).max(4);
    let pos = (norm.clamp(0.0, 1.0) * (inner - 1) as f64).round() as usize;
    let empty = inner.saturating_sub(pos + 1);
    [
        Span::styled("[", Style::default().fg(BORDER_DIM)),
        Span::styled("━".repeat(pos), Style::default().fg(accent)),
        Span::styled("●", Style::default().fg(TEXT_PRIMARY)),
        Span::styled(
            "─".repeat(empty),
            Style::default().fg(Color::Rgb(54, 60, 76)),
        ),
        Span::styled("]", Style::default().fg(BORDER_DIM)),
    ]
}

fn truncate(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
