//! Ratatui rendering: header with live DSP CPU% & peak meters, responsive window-wrapping
//! `tui-scrollview` grid with interactive vertical rack faders, metronome & live tuner bar,
//! 2-column bottom inspector with BPM-synced pedal controls, and searchable/sortable modals.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Table, TableState, Tabs, Widget,
};
use rig_core::metronome::NoteDuration;
use rig_core::rig::gate::{INPUT_GATE_MAX_DB, INPUT_GATE_MIN_DB, INPUT_GATE_OFF_DB};
use rig_core::rig::plugin_host::plugins_supported;
use rig_session::{ChainBlock, PedalPosition, Rgb, RigSession, find_pedal_def, pedal_sync_meta};
use tui_scrollview::{ScrollView, ScrollbarVisibility};

use crate::tone3000_vm::Tone3000State;

use super::app::{
    CellHit, FocusPane, GridKnobHit, ModalOverlay, ParamHit, PedalCategoryFilter, TuiApp,
};
use super::knob::{KnobProps, MiniFaderKnob};
use super::tone3000_tui::render_tone3000_modal;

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
const ACCENT_PLUGIN: Color = Color::Rgb(192, 132, 252);

const fn rgb(c: Rgb) -> Color {
    Color::Rgb(c[0], c[1], c[2])
}

struct FaceplateKnob {
    param_idx: usize,
    short: char,
    label: String,
    norm: f64,
    accent: Color,
}

pub fn render(frame: &mut Frame<'_>, app: &mut TuiApp, session: &RigSession, t3k: &Tone3000State) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Style::default().bg(BG_DARK)), area);

    let inspector_h = if area.height >= 32 { 11 } else { 9 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),           // Top bar (aligned with egui)
            Constraint::Min(9),              // Wrapping signal grid (IN + 32 slots + OUT)
            Constraint::Length(inspector_h), // Bottom Inspector deck
            Constraint::Length(1),           // Metronome & Live Tuner transport bar (very bottom)
        ])
        .split(area);

    app.cell_hits.clear();
    app.knob_hits.clear();
    app.param_hits.clear();
    app.hits.btn_grid_in = Rect::default();
    app.hits.btn_grid_out = Rect::default();
    app.modal_area = Rect::default();
    app.modal_row_hits.clear();
    app.modal_tab_hits.clear();
    app.modal_sort_hit = Rect::default();

    render_header(frame, chunks[0], app, session);
    render_wrapping_grid(frame, chunks[1], app, session);
    render_inspector(frame, chunks[2], app, session);
    render_transport_bar(frame, chunks[3], app, session);

    match app.modal {
        ModalOverlay::None => {}
        ModalOverlay::AddPedal => render_add_pedal_modal(frame, area, app),
        ModalOverlay::AddPlugin => render_add_plugin_modal(frame, area, app, session),
        ModalOverlay::AudioSettings => render_audio_modal(frame, area, app, session),
        ModalOverlay::Tuner => render_tuner_modal(frame, area, app, session),
        ModalOverlay::Presets => render_presets_modal(frame, area, app, session),
        ModalOverlay::Help => render_help_modal(frame, area, app),
        ModalOverlay::Tone3000 => render_tone3000_modal(frame, area, &mut app.t3k_ui, t3k, session),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Header bar with engine toggle, peak meter, DSP CPU% meter, telemetry, and right action buttons"
)]
fn render_header(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp, session: &RigSession) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER_DIM))
        .style(Style::default().bg(BG_PANEL));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let power_txt = if session.busy_audio {
        " [...] "
    } else if session.status.running {
        " ● LIVE "
    } else {
        " ○ START "
    };
    let power_bg = if session.status.running {
        Color::Rgb(20, 83, 45)
    } else {
        Color::Rgb(34, 38, 48)
    };

    let mute_txt = if !session.status.running {
        ""
    } else if session.status.output_open {
        " OUT "
    } else {
        " MUTED "
    };
    let mute_bg = if session.status.output_open {
        Color::Rgb(20, 83, 45)
    } else {
        Color::Rgb(127, 29, 29)
    };

    let meter_bar = make_peak_bar(session.peak_smoothed, 10);
    let cpu_col = if session.cpu_smoothed >= 80.0 {
        ACCENT_RED
    } else if session.cpu_smoothed >= 50.0 {
        ACCENT_AMBER
    } else if session.status.running {
        ACCENT_GREEN
    } else {
        TEXT_MUTED
    };
    let cpu_bar = make_cpu_bar(session.cpu_smoothed, 6);
    let cpu_text = format!("DSP {:4.1}%", session.cpu_smoothed);
    let preset_txt = format!(" {} ▾ ", truncate(&session.preset_name, 18));

    let telemetry = if session.status.running {
        let sr = f64::from(session.status.sample_rate.max(48_000));
        let buf_ms = f64::from(session.status.buffer_frames) / sr * 1000.0;
        format!(
            "{}kHz {}smp {:.1}ms",
            session.status.sample_rate / 1000,
            session.status.buffer_frames,
            buf_ms,
        )
    } else {
        "STANDBY".to_string()
    };

    let vol_pct = session.params.volume * 100.0;
    let vol_norm = (f64::from(session.params.volume) / 1.5).clamp(0.0, 1.0);
    let vol_col = if vol_pct > 100.5 {
        ACCENT_AMBER
    } else {
        ACCENT_CYAN
    };
    let vol_slider_w = 10usize;
    let vol_lbl = format!(" {vol_pct:3.0}% ");

    let zoom_label = format!(" {} ", app.zoom.label());
    let t3k_btn = " [n] T3K ";
    let add_btn = " [a]+ ";
    let audio_btn = " [s] Audio ";
    let help_btn = " [h] Help ";

    let mut x = inner.x;
    let pw = power_txt.chars().count() as u16;
    app.hits.btn_power = Rect::new(x, inner.y, pw, 1);
    x += pw + 1;

    if mute_txt.is_empty() {
        app.hits.btn_mute = Rect::default();
    } else {
        let mw = mute_txt.chars().count() as u16;
        app.hits.btn_mute = Rect::new(x, inner.y, mw, 1);
        x += mw + 1;
    }

    // Track x up to Preset button so it's clickable
    let before_preset = 3 + 10 + 3 + 8 + 1 + cpu_text.chars().count() + 3;
    let preset_x = x + before_preset as u16;
    let preset_w = preset_txt.chars().count() as u16;
    app.hits.btn_preset = Rect::new(preset_x, inner.y, preset_w, 1);

    let right_w = (4
        + vol_slider_w
        + vol_lbl.chars().count()
        + 3
        + zoom_label.chars().count()
        + 3
        + 1
        + t3k_btn.len()
        + 1
        + add_btn.len()
        + 1
        + audio_btn.len()
        + 1
        + help_btn.len()) as u16;
    let rx = inner.x + inner.width.saturating_sub(right_w);
    let mut cx = rx;
    cx += 4; // "OUT "
    app.hits.btn_master_vol = Rect::new(cx, inner.y, vol_slider_w as u16, 1);
    cx += (vol_slider_w + vol_lbl.chars().count()) as u16;
    app.hits.btn_zoom_out = Rect::new(cx, inner.y, 3, 1);
    cx += 3 + zoom_label.chars().count() as u16;
    app.hits.btn_zoom_in = Rect::new(cx, inner.y, 3, 1);
    cx += 4;
    app.hits.btn_t3k = Rect::new(cx, inner.y, t3k_btn.len() as u16, 1);
    cx += t3k_btn.len() as u16 + 1;
    app.hits.btn_add = Rect::new(cx, inner.y, add_btn.len() as u16, 1);
    cx += add_btn.len() as u16 + 1;
    app.hits.btn_audio = Rect::new(cx, inner.y, audio_btn.len() as u16, 1);
    cx += audio_btn.len() as u16 + 1;
    app.hits.btn_help = Rect::new(cx, inner.y, help_btn.len() as u16, 1);

    let mut left_spans = vec![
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
        left_spans.push(Span::styled(
            mute_txt,
            Style::default()
                .fg(TEXT_PRIMARY)
                .bg(mute_bg)
                .add_modifier(Modifier::BOLD),
        ));
        left_spans.push(Span::raw(" "));
    }
    left_spans.push(Span::styled("IN ", Style::default().fg(TEXT_MUTED)));
    left_spans.extend(meter_bar);
    left_spans.push(Span::styled(" │ ", Style::default().fg(BORDER_DIM)));
    left_spans.push(Span::styled(cpu_bar, Style::default().fg(cpu_col)));
    left_spans.push(Span::raw(" "));
    left_spans.push(Span::styled(
        cpu_text,
        Style::default().fg(cpu_col).add_modifier(Modifier::BOLD),
    ));
    left_spans.push(Span::styled(" │ ", Style::default().fg(BORDER_DIM)));
    left_spans.push(Span::styled(
        preset_txt,
        Style::default()
            .fg(TEXT_PRIMARY)
            .bg(BG_TILE)
            .add_modifier(Modifier::BOLD),
    ));
    left_spans.push(Span::styled(" │ ", Style::default().fg(BORDER_DIM)));
    left_spans.push(Span::styled(telemetry, Style::default().fg(TEXT_MUTED)));

    let left_w = inner.width.saturating_sub(right_w + 1);
    frame.render_widget(
        Paragraph::new(Line::from(left_spans)),
        Rect::new(inner.x, inner.y, left_w, 1),
    );

    let mut right_spans = vec![Span::styled("OUT ", Style::default().fg(TEXT_MUTED))];
    right_spans.extend(make_slider_spans(vol_norm, vol_slider_w, vol_col));
    right_spans.extend([
        Span::styled(vol_lbl, Style::default().fg(vol_col)),
        Span::styled("[-]", Style::default().fg(ACCENT_CYAN).bg(BG_TILE)),
        Span::styled(
            zoom_label,
            Style::default()
                .fg(TEXT_PRIMARY)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("[+]", Style::default().fg(ACCENT_CYAN).bg(BG_TILE)),
        Span::raw(" "),
        Span::styled(
            t3k_btn,
            Style::default()
                .fg(ACCENT_CYAN)
                .bg(BG_TILE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            add_btn,
            Style::default()
                .fg(ACCENT_CYAN)
                .bg(BG_TILE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            audio_btn,
            Style::default()
                .fg(ACCENT_AMBER)
                .bg(BG_TILE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            help_btn,
            Style::default()
                .fg(TEXT_PRIMARY)
                .bg(BG_TILE)
                .add_modifier(Modifier::BOLD),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(Line::from(right_spans)),
        Rect::new(rx, inner.y, right_w.min(inner.width), 1),
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "Compact 1-row metronome transport bar on the left and live chromatic tuner strip on the right"
)]
fn render_transport_bar(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp, session: &RigSession) {
    frame.render_widget(
        Block::default().style(Style::default().bg(Color::Rgb(15, 18, 24))),
        area,
    );

    let metro = &session.metronome;
    let play_txt = if metro.playing {
        " ■ METRO "
    } else {
        " ▶ METRO "
    };
    let play_bg = if metro.playing {
        Color::Rgb(20, 83, 45)
    } else {
        BG_TILE
    };

    let beats = session.status.metronome.beats_per_bar.clamp(1, 12);
    let cur_beat = session.status.metronome.beat_in_bar;
    let bpm_txt = format!(" {:3.0} BPM ", metro.bpm);
    let tap_txt = " [b] TAP ";
    let sig_txt = format!(
        " {}/{} ",
        metro.time_sig.numerator, metro.time_sig.denominator
    );
    let snd_txt = format!(" {} ", metro.sound.label());
    let vol_txt = format!(" Vol {:3.0}% ", metro.volume * 100.0);
    let synced = session.count_synced_pedals();
    let sync_txt = if synced > 0 {
        format!(" ⚡{synced} sync ")
    } else {
        String::new()
    };

    let mut x = area.x + 1;
    let push_hit = |x: &mut u16, len: usize| -> Rect {
        let r = Rect::new(*x, area.y, len as u16, 1);
        *x += len as u16;
        r
    };

    let mut spans = vec![Span::raw(" ")];
    app.hits.btn_metro_play = push_hit(&mut x, play_txt.chars().count());
    spans.push(Span::styled(
        play_txt,
        Style::default()
            .fg(TEXT_PRIMARY)
            .bg(play_bg)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::raw(" "));
    x += 1;

    // Live beat LEDs
    for b in 0..beats {
        let lit = metro.playing && b == cur_beat;
        let col = if lit && b == 0 {
            ACCENT_AMBER
        } else if lit {
            ACCENT_CYAN
        } else {
            BORDER_DIM
        };
        spans.push(Span::styled(
            if lit { "●" } else { "○" },
            Style::default().fg(col),
        ));
        x += 1;
    }
    spans.push(Span::raw(" "));
    x += 1;

    app.hits.btn_metro_bpm_dec = push_hit(&mut x, 3);
    spans.push(Span::styled(
        "[-]",
        Style::default().fg(ACCENT_CYAN).bg(BG_TILE),
    ));
    app.hits.btn_metro_bpm_val = push_hit(&mut x, bpm_txt.chars().count());
    spans.push(Span::styled(
        bpm_txt,
        Style::default()
            .fg(TEXT_PRIMARY)
            .add_modifier(Modifier::BOLD),
    ));
    app.hits.btn_metro_bpm_inc = push_hit(&mut x, 3);
    spans.push(Span::styled(
        "[+]",
        Style::default().fg(ACCENT_CYAN).bg(BG_TILE),
    ));
    spans.push(Span::raw(" "));
    x += 1;

    app.hits.btn_metro_tap = push_hit(&mut x, tap_txt.chars().count());
    spans.push(Span::styled(
        tap_txt,
        Style::default().fg(ACCENT_AMBER).bg(BG_TILE),
    ));
    spans.push(Span::raw(" "));
    x += 1;

    app.hits.btn_metro_sig = push_hit(&mut x, sig_txt.chars().count());
    spans.push(Span::styled(
        sig_txt,
        Style::default().fg(TEXT_PRIMARY).bg(BG_TILE),
    ));
    spans.push(Span::raw(" "));
    x += 1;

    app.hits.btn_metro_sound = push_hit(&mut x, snd_txt.chars().count());
    spans.push(Span::styled(
        snd_txt,
        Style::default().fg(TEXT_MUTED).bg(BG_TILE),
    ));
    spans.push(Span::raw(" "));
    x += 1;

    app.hits.btn_metro_vol = push_hit(&mut x, vol_txt.chars().count());
    spans.push(Span::styled(
        vol_txt,
        Style::default().fg(TEXT_MUTED).bg(BG_TILE),
    ));

    if !sync_txt.is_empty() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            sync_txt,
            Style::default()
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        ));
    }

    // Right-aligned live chromatic tuner strip
    let (tuner_spans, tuner_w) = build_live_tuner_spans(session);
    let tx = area.x + area.width.saturating_sub(tuner_w + 1);
    app.hits.btn_tuner_strip = Rect::new(tx, area.y, tuner_w, 1);

    let left_w = area.width.saturating_sub(tuner_w + 2);
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect::new(area.x, area.y, left_w, 1),
    );
    frame.render_widget(
        Paragraph::new(Line::from(tuner_spans)),
        Rect::new(tx, area.y, tuner_w.min(area.width), 1),
    );
}

fn build_live_tuner_spans(session: &RigSession) -> (Vec<Span<'static>>, u16) {
    if !session.live_tuner_enabled {
        let txt = " [t] TUNER OFF ";
        return (
            vec![Span::styled(
                txt,
                Style::default().fg(TEXT_MUTED).bg(BG_TILE),
            )],
            txt.chars().count() as u16,
        );
    }

    session.active_tuner_readout().map_or_else(
        || {
            let txt = " [t] TUNER  --  [────│────] ";
            (
                vec![Span::styled(
                    txt,
                    Style::default().fg(TEXT_MUTED).bg(BG_TILE),
                )],
                txt.chars().count() as u16,
            )
        },
        |r| {
            let col = if r.in_tune {
                ACCENT_GREEN
            } else if r.smoothed_cents.abs() <= 10.0 {
                ACCENT_AMBER
            } else {
                TEXT_PRIMARY
            };
            let norm = ((f64::from(r.smoothed_cents) + 50.0) / 100.0).clamp(0.0, 1.0);
            let pos = (norm * 8.0).round() as usize;
            let mut gauge = String::with_capacity(11);
            gauge.push('[');
            for i in 0..9 {
                if i == pos {
                    gauge.push('●');
                } else if i == 4 {
                    gauge.push('│');
                } else {
                    gauge.push('─');
                }
            }
            gauge.push(']');
            let note_str = format!(" [t] {:<3} ", r.note_name);
            let cents_str = format!("{:+5.1}¢ ", r.smoothed_cents);
            let total = note_str.chars().count() + cents_str.chars().count() + 11 + 1;
            (
                vec![
                    Span::styled(
                        note_str,
                        Style::default()
                            .fg(col)
                            .bg(BG_TILE)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(cents_str, Style::default().fg(col).bg(BG_TILE)),
                    Span::styled(gauge, Style::default().fg(col).bg(BG_TILE)),
                    Span::styled(" ", Style::default().bg(BG_TILE)),
                ],
                total as u16,
            )
        },
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "Wrapping signal grid inside ScrollView with IN/OUT endpoints, tiles, wires, and hitboxes"
)]
fn render_wrapping_grid(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp, session: &RigSession) {
    let focused = app.focus == FocusPane::Grid;
    let title = if let Some(src) = app.dragging_from {
        format!(
            " SIGNAL CHAIN ─ DRAGGING SLOT {} ─ drop on any slot ",
            src + 1
        )
    } else {
        format!(
            " SIGNAL CHAIN ─ {} cols │ Zoom {} │ Drag tiles or faders ",
            app.grid_cols,
            app.zoom.label()
        )
    };
    let block = Block::default()
        .title(Span::styled(
            truncate(&title, area.width.saturating_sub(4) as usize),
            Style::default()
                .fg(if focused { ACCENT_CYAN } else { TEXT_PRIMARY })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if focused { ACCENT_CYAN } else { BORDER_DIM }))
        .style(Style::default().bg(BG_DARK));

    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.hits.grid_area = inner;

    if inner.width < 12 || inner.height < 4 {
        return;
    }

    let (raw_w, tile_h) = app.zoom.cell_size(inner);
    let avail_w = inner.width.saturating_sub(2);
    let gap_x = 1u16;
    let gap_y = 1u16;
    let step_x = raw_w + gap_x;

    let cols = ((usize::from(avail_w) + usize::from(gap_x)) / usize::from(step_x)).clamp(1, 10);
    app.grid_cols = cols;
    let visible_slots = app.visible_slots();
    let total_cells = visible_slots + 2; // IN endpoint + visible slots + OUT endpoint
    let tile_w = ((avail_w.saturating_sub((cols as u16 - 1) * gap_x)) / cols as u16).max(10);
    let rows = total_cells.div_ceil(cols);

    let content_w = avail_w;
    let content_h = ((rows as u16) * (tile_h + gap_y)).max(inner.height);
    let mut scroll_view = ScrollView::new(Size::new(content_w, content_h))
        .horizontal_scrollbar_visibility(ScrollbarVisibility::Never)
        .vertical_scrollbar_visibility(ScrollbarVisibility::Automatic);

    let scroll_off = app.scroll_state.offset();
    let buf = scroll_view.buf_mut();
    Block::default()
        .style(Style::default().bg(BG_DARK))
        .render(Rect::new(0, 0, content_w, content_h), buf);

    for cell_idx in 0..total_cells {
        let r = cell_idx / cols;
        let c = cell_idx % cols;
        let vx = c as u16 * (tile_w + gap_x);
        let vy = r as u16 * (tile_h + gap_y);
        let v_rect = Rect::new(vx, vy, tile_w, tile_h);

        let local_knobs = if cell_idx == 0 {
            let sub = format!("CH {}", session.input_channel + 1);
            render_endpoint_tile(buf, v_rect, "IN", &sub, ACCENT_AMBER);
            Vec::new()
        } else if cell_idx == total_cells - 1 {
            let sub = format!(
                "OUT {}-{}",
                session.output_pair * 2 + 1,
                session.output_pair * 2 + 2
            );
            render_endpoint_tile(buf, v_rect, "OUT", &sub, ACCENT_GREEN);
            Vec::new()
        } else {
            let slot_idx = cell_idx - 1;
            let selected = slot_idx == app.cursor;
            let drag_src = app.dragging_from == Some(slot_idx);
            let drag_dst = app.drag_hover == Some(slot_idx) && app.dragging_from.is_some();
            render_tile_into_buffer(
                buf, v_rect, app, session, slot_idx, selected, drag_src, drag_dst,
            )
        };

        if c + 1 < cols && cell_idx + 1 < total_cells {
            let wire_x = vx + tile_w;
            let wire_y = vy + tile_h / 2;
            if let Some(cell) = buf.cell_mut((wire_x, wire_y)) {
                let active_wire = if cell_idx == 0 {
                    app.slots[0].is_some()
                } else if cell_idx == total_cells - 2 {
                    app.slots[visible_slots.saturating_sub(1)].is_some()
                } else {
                    app.slots[cell_idx - 1].is_some() && app.slots[cell_idx].is_some()
                };
                cell.set_char('─')
                    .set_fg(if active_wire { ACCENT_CYAN } else { BORDER_DIM });
            }
        }

        if vy + tile_h > scroll_off.y && vy < scroll_off.y + inner.height {
            let sy_top = vy.saturating_sub(scroll_off.y);
            let clip_top = scroll_off.y.saturating_sub(vy);
            let vis_h = (tile_h - clip_top).min(inner.height.saturating_sub(sy_top));
            if vis_h > 0 {
                let screen_rect = Rect::new(inner.x + vx, inner.y + sy_top, tile_w, vis_h);
                if cell_idx == 0 {
                    app.hits.btn_grid_in = screen_rect;
                } else if cell_idx == total_cells - 1 {
                    app.hits.btn_grid_out = screen_rect;
                } else {
                    app.cell_hits.push(CellHit {
                        slot_idx: cell_idx - 1,
                        rect: screen_rect,
                    });
                }
            }
            if cell_idx > 0 && cell_idx < total_cells - 1 {
                let slot_idx = cell_idx - 1;
                for (param_idx, kr) in local_knobs {
                    if kr.y >= scroll_off.y && (kr.y - scroll_off.y) + kr.height <= inner.height {
                        app.knob_hits.push(GridKnobHit {
                            slot_idx,
                            param_idx,
                            rect: Rect::new(
                                inner.x + kr.x,
                                inner.y + (kr.y - scroll_off.y),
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

fn render_endpoint_tile(buf: &mut Buffer, rect: Rect, title: &str, subtitle: &str, accent: Color) {
    let block = Block::default()
        .title(Span::styled(
            format!(" {title} "),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(accent))
        .style(Style::default().bg(BG_PANEL));
    let inner = block.inner(rect);
    block.render(rect, buf);
    if inner.height >= 1 {
        let y = inner.y + inner.height / 2;
        Paragraph::new(Line::from(Span::styled(
            subtitle,
            Style::default()
                .fg(TEXT_PRIMARY)
                .add_modifier(Modifier::BOLD),
        )))
        .alignment(Alignment::Center)
        .render(Rect::new(inner.x, y, inner.width, 1), buf);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Tile renderer needs buffer, rect, app state, session, slot index, and highlight flags"
)]
fn render_tile_into_buffer(
    buf: &mut Buffer,
    rect: Rect,
    app: &TuiApp,
    session: &RigSession,
    slot_idx: usize,
    selected: bool,
    drag_src: bool,
    drag_dst: bool,
) -> Vec<(usize, Rect)> {
    let mut knob_rects = Vec::new();
    let Some(block_node) = app.block_at(session, slot_idx) else {
        let border_col = if drag_dst {
            ACCENT_GREEN
        } else if selected {
            ACCENT_CYAN
        } else {
            Color::Rgb(34, 38, 50)
        };
        let empty_block = Block::default()
            .borders(Borders::ALL)
            .border_type(if selected || drag_dst {
                BorderType::Thick
            } else {
                BorderType::Plain
            })
            .border_style(Style::default().fg(border_col))
            .style(Style::default().bg(Color::Rgb(14, 16, 21)));
        let inner = empty_block.inner(rect);
        empty_block.render(rect, buf);

        if inner.height >= 1 {
            let txt = if drag_dst {
                "DROP"
            } else if selected {
                "[a] +Add"
            } else {
                "+"
            };
            let y = inner.y + inner.height / 2;
            Paragraph::new(Line::from(Span::styled(
                txt,
                Style::default().fg(if selected || drag_dst {
                    ACCENT_CYAN
                } else {
                    Color::Rgb(50, 56, 72)
                }),
            )))
            .alignment(Alignment::Center)
            .render(Rect::new(inner.x, y, inner.width, 1), buf);
        }
        return knob_rects;
    };

    let (title, accent, enabled, clamping, sync_badge, knobs) =
        tile_metadata_and_knobs(session, block_node);

    let border_col = if drag_dst {
        ACCENT_GREEN
    } else if drag_src {
        ACCENT_AMBER
    } else if selected {
        ACCENT_CYAN
    } else if enabled {
        accent
    } else {
        BORDER_DIM
    };
    let tile_bg = if enabled { BG_TILE } else { BG_TILE_OFF };

    let status_dot = if clamping {
        Span::styled(" ●CLAMP ", Style::default().fg(ACCENT_RED))
    } else if let Some(badge) = sync_badge {
        Span::styled(format!(" ⚡{badge} "), Style::default().fg(ACCENT_CYAN))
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
                label: &k.label,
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

#[expect(
    clippy::too_many_lines,
    reason = "Builds tile title, accent, status badge, and faceplate faders across Gate, Amp, Cab, Pedal, and Plugin blocks"
)]
fn tile_metadata_and_knobs(
    session: &RigSession,
    block: &ChainBlock,
) -> (
    String,
    Color,
    bool,
    bool,
    Option<&'static str>,
    Vec<FaceplateKnob>,
) {
    match block {
        ChainBlock::Gate => {
            let on = session.params.input_gate_db > INPUT_GATE_OFF_DB;
            let norm = (f64::from(session.params.input_gate_db - INPUT_GATE_MIN_DB)
                / f64::from(INPUT_GATE_MAX_DB - INPUT_GATE_MIN_DB))
            .clamp(0.0, 1.0);
            let knobs = vec![FaceplateKnob {
                param_idx: 0,
                short: 'G',
                label: "GATE".to_string(),
                norm,
                accent: if session.status.input_gate_clamping {
                    ACCENT_RED
                } else {
                    ACCENT_CYAN
                },
            }];
            (
                "Noise Gate".to_string(),
                ACCENT_CYAN,
                on,
                session.status.input_gate_clamping,
                None,
                knobs,
            )
        }
        ChainBlock::NamAmp => {
            let knobs = vec![
                FaceplateKnob {
                    param_idx: 1,
                    short: 'I',
                    label: "IN".to_string(),
                    norm: (f64::from(session.params.input_db) + 20.0) / 40.0,
                    accent: ACCENT_AMBER,
                },
                FaceplateKnob {
                    param_idx: 2,
                    short: 'O',
                    label: "OUT".to_string(),
                    norm: (f64::from(session.params.output_db) + 24.0) / 36.0,
                    accent: ACCENT_AMBER,
                },
                FaceplateKnob {
                    param_idx: 3,
                    short: 'B',
                    label: "BASS".to_string(),
                    norm: f64::from(session.params.bass) / 10.0,
                    accent: ACCENT_CYAN,
                },
            ];
            (
                session.active_model_label(),
                ACCENT_AMBER,
                session.params.nam_enabled,
                false,
                None,
                knobs,
            )
        }
        ChainBlock::CabIr => (
            session.active_ir_label(),
            ACCENT_CAB,
            session.params.cab_enabled && session.params.nam_enabled,
            false,
            None,
            Vec::new(),
        ),
        ChainBlock::Pedal(slot) => {
            let def = find_pedal_def(&slot.kind);
            let accent = rgb(def.tile_accent());
            let sync_badge = pedal_sync_meta(&slot.kind).and_then(|(_, default_div)| {
                let synced = slot.params.get("sync").copied().unwrap_or(0.0) >= 0.5;
                if synced {
                    let idx = slot
                        .params
                        .get("syncDiv")
                        .copied()
                        .map_or_else(|| default_div.as_index(), |v| v.round() as usize);
                    Some(NoteDuration::from_index(idx).label())
                } else {
                    None
                }
            });
            let knobs: Vec<FaceplateKnob> = def
                .knobs
                .iter()
                .enumerate()
                .map(|(i, k)| {
                    let v = slot.params.get(k.key).copied().unwrap_or(k.default_value);
                    let norm = ((v - k.min) / (k.max - k.min).max(f64::EPSILON)).clamp(0.0, 1.0);
                    FaceplateKnob {
                        param_idx: i,
                        short: k.label.chars().next().unwrap_or('K'),
                        label: k.label.to_string(),
                        norm,
                        accent,
                    }
                })
                .collect();
            (
                def.name.to_string(),
                accent,
                slot.enabled,
                false,
                sync_badge,
                knobs,
            )
        }
        ChainBlock::Plugin(slot) => {
            let knobs: Vec<FaceplateKnob> = slot
                .params
                .iter()
                .take(3)
                .enumerate()
                .map(|(i, p)| FaceplateKnob {
                    param_idx: i,
                    short: p.name.chars().next().unwrap_or('P'),
                    label: p.name.clone(),
                    norm: f64::from(p.value.clamp(0.0, 1.0)),
                    accent: ACCENT_PLUGIN,
                })
                .collect();
            let badge = if slot.loading {
                Some("LOAD")
            } else if slot.load_error.is_some() {
                Some("ERR")
            } else {
                Some(slot.format.label())
            };
            (
                slot.name.clone(),
                ACCENT_PLUGIN,
                slot.enabled,
                slot.load_error.is_some(),
                badge,
                knobs,
            )
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Renders the 2-column bottom inspector header, parameter sliders, and hitboxes for the selected block"
)]
fn render_inspector(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp, session: &RigSession) {
    let focused = app.focus == FocusPane::Inspector;
    let title = match app.block_at(session, app.cursor) {
        Some(ChainBlock::Gate) => " INSPECTOR ─ Noise Gate [GATE · INPUT] ".to_string(),
        Some(ChainBlock::NamAmp) => {
            format!(" INSPECTOR ─ {} [AMP · NAM] ", session.active_model_label())
        }
        Some(ChainBlock::CabIr) => {
            format!(" INSPECTOR ─ {} [CAB · IR] ", session.active_ir_label())
        }
        Some(ChainBlock::Pedal(slot)) => {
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
        Some(ChainBlock::Plugin(slot)) => {
            let pos = match slot.position {
                PedalPosition::Pre => "PRE-AMP",
                PedalPosition::Post => "POST-AMP FX",
            };
            let state_note = if slot.loading {
                " · LOADING..."
            } else if slot.load_error.is_some() {
                " · LOAD ERROR"
            } else {
                ""
            };
            format!(
                " INSPECTOR ─ {} ({}) [{} · {}{}] ",
                slot.name,
                slot.manufacturer,
                slot.format.label(),
                pos,
                state_note
            )
        }
        None => format!(
            " INSPECTOR ─ Empty Slot #{} ─ Press 'a' pedal / 'v' VST3 plugin ",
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

    let rows = build_inspector_rows(app, session);
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(
                "Empty grid slot — press [a] to insert a stompbox pedal, or drag any existing block here.",
            )
            .style(Style::default().fg(TEXT_MUTED)),
            inner,
        );
        return;
    }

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
    reason = "Flat inspector row builder for Gate, NAM Amp, Cab IR, and Pedal (including BPM sync)"
)]
fn build_inspector_rows(app: &TuiApp, session: &RigSession) -> Vec<InspectorRow> {
    match app.block_at(session, app.cursor) {
        Some(ChainBlock::Gate) => {
            let gate_off = session.params.input_gate_db <= INPUT_GATE_OFF_DB;
            vec![InspectorRow {
                label: "Gate Thresh".to_string(),
                value_text: if gate_off {
                    "OFF".to_string()
                } else if session.status.input_gate_clamping {
                    format!("{:.0} dB CLAMP", session.params.input_gate_db)
                } else {
                    format!("{:.0} dB", session.params.input_gate_db)
                },
                norm: Some(
                    (f64::from(session.params.input_gate_db - INPUT_GATE_MIN_DB)
                        / f64::from(INPUT_GATE_MAX_DB - INPUT_GATE_MIN_DB))
                    .clamp(0.0, 1.0),
                ),
                accent: if session.status.input_gate_clamping {
                    ACCENT_RED
                } else {
                    ACCENT_CYAN
                },
            }]
        }
        Some(ChainBlock::NamAmp) => vec![
            InspectorRow {
                label: "NAM Model".to_string(),
                value_text: session.active_model_label(),
                norm: None,
                accent: ACCENT_AMBER,
            },
            InspectorRow {
                label: "Input Gain".to_string(),
                value_text: format!("{:+.1} dB", session.params.input_db),
                norm: Some((f64::from(session.params.input_db) + 20.0) / 40.0),
                accent: ACCENT_AMBER,
            },
            InspectorRow {
                label: "Output Gain".to_string(),
                value_text: format!("{:+.1} dB", session.params.output_db),
                norm: Some((f64::from(session.params.output_db) + 24.0) / 36.0),
                accent: ACCENT_AMBER,
            },
            InspectorRow {
                label: "Bass".to_string(),
                value_text: format!("{:.1}", session.params.bass),
                norm: Some(f64::from(session.params.bass) / 10.0),
                accent: if session.params.eq_enabled {
                    ACCENT_CYAN
                } else {
                    TEXT_MUTED
                },
            },
            InspectorRow {
                label: "Mid".to_string(),
                value_text: format!("{:.1}", session.params.mid),
                norm: Some(f64::from(session.params.mid) / 10.0),
                accent: if session.params.eq_enabled {
                    ACCENT_CYAN
                } else {
                    TEXT_MUTED
                },
            },
            InspectorRow {
                label: "Treble".to_string(),
                value_text: format!("{:.1}", session.params.treble),
                norm: Some(f64::from(session.params.treble) / 10.0),
                accent: if session.params.eq_enabled {
                    ACCENT_CYAN
                } else {
                    TEXT_MUTED
                },
            },
            InspectorRow {
                label: "Post-EQ".to_string(),
                value_text: if session.params.eq_enabled {
                    "ON"
                } else {
                    "OFF"
                }
                .to_string(),
                norm: None,
                accent: ACCENT_AMBER,
            },
            InspectorRow {
                label: "Load .nam".to_string(),
                value_text: "Browse...".to_string(),
                norm: None,
                accent: ACCENT_CYAN,
            },
        ],
        Some(ChainBlock::CabIr) => vec![
            InspectorRow {
                label: "Cab IR".to_string(),
                value_text: session.active_ir_label(),
                norm: None,
                accent: ACCENT_CAB,
            },
            InspectorRow {
                label: "Cab Enabled".to_string(),
                value_text: if session.params.cab_enabled {
                    "ON"
                } else {
                    "OFF"
                }
                .to_string(),
                norm: None,
                accent: ACCENT_CAB,
            },
            InspectorRow {
                label: "Load .wav".to_string(),
                value_text: "Browse...".to_string(),
                norm: None,
                accent: ACCENT_CYAN,
            },
        ],
        Some(ChainBlock::Pedal(slot)) => {
            let def = find_pedal_def(&slot.kind);
            let accent = rgb(def.tile_accent());
            let mut rows: Vec<InspectorRow> = def
                .knobs
                .iter()
                .map(|k| {
                    let v = slot.params.get(k.key).copied().unwrap_or(k.default_value);
                    let norm = ((v - k.min) / (k.max - k.min).max(f64::EPSILON)).clamp(0.0, 1.0);
                    let val_txt = if k.unit.is_empty() {
                        format!("{v:.0}")
                    } else if (k.max - k.min) <= 15.0 {
                        format!("{v:.1} {}", k.unit)
                    } else {
                        format!("{v:.0} {}", k.unit)
                    };
                    InspectorRow {
                        label: k.label.to_string(),
                        value_text: val_txt,
                        norm: Some(norm),
                        accent,
                    }
                })
                .collect();

            if let Some((_, default_div)) = pedal_sync_meta(&slot.kind) {
                let synced = slot.params.get("sync").copied().unwrap_or(0.0) >= 0.5;
                let idx = slot
                    .params
                    .get("syncDiv")
                    .copied()
                    .map_or_else(|| default_div.as_index(), |v| v.round() as usize);
                let dur = NoteDuration::from_index(idx);
                rows.push(InspectorRow {
                    label: "Tempo Sync".to_string(),
                    value_text: if synced { "ON" } else { "OFF" }.to_string(),
                    norm: None,
                    accent: if synced { ACCENT_CYAN } else { TEXT_MUTED },
                });
                rows.push(InspectorRow {
                    label: "Note Div".to_string(),
                    value_text: dur.label().to_string(),
                    norm: None,
                    accent: if synced { ACCENT_AMBER } else { TEXT_MUTED },
                });
            }
            rows
        }
        Some(ChainBlock::Plugin(slot)) => slot
            .params
            .iter()
            .take(16)
            .map(|p| {
                let pct = p.value * 100.0;
                let value_text = if p.unit.is_empty() {
                    format!("{pct:.0}%")
                } else {
                    format!("{pct:.0}% {}", p.unit)
                };
                InspectorRow {
                    label: p.name.clone(),
                    value_text,
                    norm: Some(f64::from(p.value.clamp(0.0, 1.0))),
                    accent: ACCENT_PLUGIN,
                }
            })
            .collect(),
        None => Vec::new(),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Searchable, category-tabbed, sortable Add Pedal Table modal with Scrollbar and accurate click hitboxes"
)]
fn render_add_pedal_modal(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp) {
    let popup = centered_rect(72, 22, area);
    app.modal_area = popup;
    frame.render_widget(Clear, popup);

    let bottom_hints = " Type: filter │ ←/→/Tab: category │ F2: sort │ Enter/Click: insert │ Esc ";
    let block = Block::default()
        .title(Span::styled(
            " Add Stompbox Pedal ",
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
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(4),
        ])
        .split(inner);

    let tab_titles: Vec<Line<'_>> = PedalCategoryFilter::ALL
        .iter()
        .map(|c| Line::from(format!(" {} ", c.label())))
        .collect();
    let tabs = Tabs::new(tab_titles)
        .select(app.add_pedal_category.index())
        .style(Style::default().fg(TEXT_MUTED))
        .highlight_style(
            Style::default()
                .fg(ACCENT_AMBER)
                .bg(BG_TILE)
                .add_modifier(Modifier::BOLD),
        )
        .divider(Span::styled("│", Style::default().fg(BORDER_DIM)));
    frame.render_widget(tabs, sections[0]);

    let mut tx = sections[0].x;
    for cat in PedalCategoryFilter::ALL {
        let w = (cat.label().chars().count() + 2) as u16;
        app.modal_tab_hits
            .push((cat, Rect::new(tx, sections[0].y, w, 1)));
        tx += w + 1;
    }

    let sort_txt = format!(" Sort: {} [F2] ", app.add_pedal_sort.label());
    let sort_w = sort_txt.chars().count() as u16;
    let search_w = sections[1].width.saturating_sub(sort_w + 1);
    let search_line = if app.add_pedal_filter.is_empty() {
        Line::from(vec![
            Span::styled(" Search: ", Style::default().fg(ACCENT_CYAN)),
            Span::styled("type to filter...", Style::default().fg(TEXT_MUTED)),
        ])
    } else {
        Line::from(vec![
            Span::styled(" Search: ", Style::default().fg(ACCENT_CYAN)),
            Span::styled(
                format!("{}▏", app.add_pedal_filter),
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    };
    frame.render_widget(
        Paragraph::new(search_line).style(Style::default().bg(Color::Rgb(22, 26, 36))),
        Rect::new(sections[1].x, sections[1].y, search_w, 1),
    );
    let sort_rect = Rect::new(
        sections[1].x + sections[1].width.saturating_sub(sort_w),
        sections[1].y,
        sort_w,
        1,
    );
    app.modal_sort_hit = sort_rect;
    frame.render_widget(
        Paragraph::new(Span::styled(
            sort_txt,
            Style::default().fg(ACCENT_AMBER).bg(BG_TILE),
        )),
        sort_rect,
    );

    frame.render_widget(
        Paragraph::new("─".repeat(sections[2].width as usize))
            .style(Style::default().fg(BORDER_DIM)),
        sections[2],
    );

    let filtered = app.filtered_pedals();
    if filtered.is_empty() {
        frame.render_widget(
            Paragraph::new("  No pedals match the current filter.")
                .style(Style::default().fg(TEXT_MUTED)),
            sections[3],
        );
        return;
    }
    if app.add_pedal_cursor >= filtered.len() {
        app.add_pedal_cursor = filtered.len() - 1;
    }

    let table_area = Rect::new(
        sections[3].x,
        sections[3].y,
        sections[3].width.saturating_sub(1),
        sections[3].height,
    );
    let header = Row::new(["Brand", "Pedal", "Code", "Category"])
        .style(Style::default().fg(TEXT_MUTED).add_modifier(Modifier::BOLD))
        .bottom_margin(0);

    let rows: Vec<Row<'_>> = filtered
        .iter()
        .map(|p| {
            let accent = rgb(p.tile_accent());
            Row::new([
                Cell::from(p.brand).style(Style::default().fg(accent)),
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

#[expect(
    clippy::too_many_lines,
    reason = "Searchable VST3/AU plugin modal with live filter, rescan hint, and clickable table"
)]
fn render_add_plugin_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &mut TuiApp,
    session: &RigSession,
) {
    let w = area.width.saturating_sub(6).clamp(50, 78);
    let h = area.height.saturating_sub(4).clamp(14, 24);
    let popup = centered_rect(w, h, area);
    app.modal_area = popup;
    frame.render_widget(Clear, popup);

    let title = if cfg!(target_vendor = "apple") {
        " Add AudioUnit / VST3 Plugin "
    } else {
        " Add VST3 Plugin "
    };
    let bottom_hints =
        " Type: filter │ ↑↓/Click: select │ Enter: insert │ F5: update cache │ Esc: close ";
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(ACCENT_PLUGIN)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            truncate(bottom_hints, popup.width.saturating_sub(4) as usize),
            Style::default().fg(TEXT_MUTED),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(ACCENT_PLUGIN))
        .style(Style::default().bg(BG_PANEL));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if !plugins_supported() {
        frame.render_widget(
            Paragraph::new(
                "  External plugin hosting is disabled in this build.\n  Rebuild with `--features plugins` to host VST3/AU plugins.",
            )
            .style(Style::default().fg(ACCENT_AMBER)),
            inner,
        );
        return;
    }

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(4),
        ])
        .split(inner);

    let search_line = if app.add_plugin_filter.is_empty() {
        Line::from(vec![
            Span::styled(" 🔍 ", Style::default().fg(ACCENT_PLUGIN)),
            Span::styled(
                "Type to filter installed plugins...",
                Style::default().fg(TEXT_MUTED),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" 🔍 ", Style::default().fg(ACCENT_PLUGIN)),
            Span::styled(
                app.add_plugin_filter.clone(),
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("▏", Style::default().fg(ACCENT_PLUGIN)),
        ])
    };
    frame.render_widget(
        Paragraph::new(search_line).style(Style::default().bg(Color::Rgb(22, 26, 36))),
        sections[0],
    );
    frame.render_widget(
        Paragraph::new("─".repeat(sections[1].width as usize))
            .style(Style::default().fg(BORDER_DIM)),
        sections[1],
    );

    if session.scanning_plugins {
        frame.render_widget(
            Paragraph::new("  Scanning installed plugins in background...")
                .style(Style::default().fg(ACCENT_AMBER)),
            sections[2],
        );
        return;
    }

    let filtered = app.filtered_plugins(session);
    if filtered.is_empty() {
        frame.render_widget(
            Paragraph::new("  No matching plugins found (press F5 to rescan).")
                .style(Style::default().fg(TEXT_MUTED)),
            sections[2],
        );
        return;
    }
    if app.add_plugin_cursor >= filtered.len() {
        app.add_plugin_cursor = filtered.len() - 1;
    }

    let table_area = Rect::new(
        sections[2].x,
        sections[2].y,
        sections[2].width.saturating_sub(1),
        sections[2].height,
    );
    let header = Row::new(["Plugin", "Vendor", "Type", "Fmt"])
        .style(Style::default().fg(TEXT_MUTED).add_modifier(Modifier::BOLD))
        .bottom_margin(0);

    let rows: Vec<Row<'_>> = filtered
        .iter()
        .map(|d| {
            Row::new([
                Cell::from(d.name.as_str()).style(Style::default().fg(TEXT_PRIMARY)),
                Cell::from(d.manufacturer.as_str()).style(Style::default().fg(TEXT_MUTED)),
                Cell::from(d.plugin_type.as_str()).style(Style::default().fg(ACCENT_CYAN)),
                Cell::from(d.format.label()).style(Style::default().fg(ACCENT_PLUGIN)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Percentage(42),
            Constraint::Percentage(30),
            Constraint::Percentage(18),
            Constraint::Percentage(10),
        ],
    )
    .header(header)
    .row_highlight_style(
        Style::default()
            .bg(Color::Rgb(38, 42, 62))
            .fg(TEXT_PRIMARY)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▸ ");

    let mut tstate = TableState::default().with_selected(Some(app.add_plugin_cursor));
    frame.render_stateful_widget(table, table_area, &mut tstate);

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

    let mut sb_state = ScrollbarState::new(filtered.len()).position(app.add_plugin_cursor);
    frame.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight).style(Style::default().fg(BORDER_DIM)),
        sections[2],
        &mut sb_state,
    );
}

fn render_audio_modal(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp, session: &RigSession) {
    let popup = centered_rect(68, 10, area);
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

    let sr = f64::from(session.status.sample_rate.max(48_000));
    let buf_ms = f64::from(session.buffer_frames) / sr * 1000.0;
    let in_ch_name = session
        .status
        .input_channel_names
        .get(session.input_channel as usize)
        .cloned()
        .unwrap_or_else(|| format!("Channel {}", session.input_channel + 1));
    let out_pair_name = format!(
        "Out {}-{}",
        session.output_pair * 2 + 1,
        session.output_pair * 2 + 2
    );
    let items = [
        ("Driver", session.selected_driver.clone()),
        (
            "Input Device",
            session
                .selected_input_device
                .clone()
                .unwrap_or_else(|| "Auto-detect interface".to_string()),
        ),
        ("Input Channel", in_ch_name),
        (
            "Output Device",
            session
                .selected_output_device
                .clone()
                .unwrap_or_else(|| "Auto-detect interface".to_string()),
        ),
        ("Output Pair", out_pair_name),
        (
            "Buffer Size",
            format!("{} samples ({buf_ms:.1} ms)", session.buffer_frames),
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

fn render_presets_modal(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp, session: &RigSession) {
    let rows = TuiApp::preset_modal_rows(session);
    let desired_h = (rows.len() as u16 + 4).clamp(12, area.height.saturating_sub(4).max(12));
    let popup = centered_rect(66, desired_h, area);
    app.modal_area = popup;
    frame.render_widget(Clear, popup);

    let title_prefix = if session.active_user_preset_path.is_some() {
        "★ "
    } else {
        ""
    };
    let bottom_hint = if app.preset_naming {
        " Type name │ Enter: save new preset │ Esc: cancel "
    } else {
        " Click/Enter: select │ d: delete user preset │ Esc/f: close "
    };
    let block = Block::default()
        .title(Span::styled(
            format!(
                " Presets & Files ─ {title_prefix}{} ",
                truncate(&session.preset_name, 26)
            ),
            Style::default()
                .fg(ACCENT_CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(bottom_hint, Style::default().fg(TEXT_MUTED)))
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(ACCENT_CYAN))
        .style(Style::default().bg(BG_PANEL));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut start_y = inner.y;
    if app.preset_naming && inner.height >= 2 {
        let prompt_rect = Rect::new(inner.x, inner.y, inner.width, 1);
        let prompt_line = Line::from(vec![
            Span::styled(
                " New Name: ",
                Style::default()
                    .fg(ACCENT_AMBER)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}▌", app.preset_name_input),
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .bg(Color::Rgb(30, 38, 52))
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
        frame.render_widget(Paragraph::new(prompt_line), prompt_rect);
        start_y = start_y.saturating_add(2);
    }

    let list_height = inner.height.saturating_sub(start_y.saturating_sub(inner.y)) as usize;
    let scroll_offset = app
        .preset_cursor
        .saturating_sub(list_height.saturating_sub(1));

    for (vi, (i, (tag, label, _kind))) in rows
        .iter()
        .enumerate()
        .skip(scroll_offset)
        .take(list_height)
        .enumerate()
    {
        let row_rect = Rect::new(inner.x, start_y + vi as u16, inner.width, 1);
        app.modal_row_hits.push((i, row_rect));
        let sel = i == app.preset_cursor;
        let bg = if sel {
            Color::Rgb(34, 42, 58)
        } else {
            BG_PANEL
        };
        let shown_label = truncate(label, (inner.width as usize).saturating_sub(18));
        let pad_len = (inner.width as usize).saturating_sub(18 + shown_label.chars().count());
        let line = Line::from(vec![
            Span::styled(
                format!(" {} {:<13} ", if sel { "▸" } else { " " }, tag),
                Style::default()
                    .fg(if sel { ACCENT_CYAN } else { TEXT_MUTED })
                    .bg(bg),
            ),
            Span::styled(
                format!("{shown_label}{}", " ".repeat(pad_len)),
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

fn render_help_modal(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp) {
    let popup = centered_rect(72, 18, area);
    app.modal_area = popup;
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .title(Span::styled(
            " Keyboard & Mouse Shortcuts ",
            Style::default()
                .fg(ACCENT_AMBER)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            " Press h / ? / Esc or click outside to close ",
            Style::default().fg(TEXT_MUTED),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(ACCENT_AMBER))
        .style(Style::default().bg(BG_PANEL));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let lines = [
        ("AUDIO & FILES", ""),
        ("p", "Start / Stop live audio engine"),
        ("o", "Mute / Unmute master output"),
        (
            "s / Click IN, OUT",
            "Audio driver, Input Channel & Output Pair",
        ),
        (
            "f / Click Preset",
            "Starter rigs, Browse/Save JSON, Browse .nam / .wav",
        ),
        ("n / Click T3K", "TONE3000 Cloud Library & Live Audition"),
        ("METRONOME & TUNER", ""),
        ("m", "Start / Stop metronome click"),
        ("b", "Tap tempo (Beat)"),
        ("[ / ]  or  { / }", "Adjust BPM by ±1 or ±5"),
        (
            "t / Click Tuner",
            "Open / Close Chromatic Tuner (m inside to Mute)",
        ),
        ("GRID & INSPECTOR", ""),
        (
            "Arrows / Shift+Arrows",
            "Navigate grid or move selected block",
        ),
        (
            "Drag tiles / faders",
            "Reorder blocks or drag vertical rack faders",
        ),
        ("Space / Right-click", "Bypass / Engage selected block"),
        (
            "a / v / u / d / r / Tab",
            "+Pedal / +VST3 / Open Plugin UI / Delete / Reset / Focus Inspector",
        ),
        ("+ / - / 0 / q", "Zoom in / Zoom out / Auto zoom / Quit"),
    ];
    for (i, (k, desc)) in lines.iter().enumerate() {
        if i as u16 >= inner.height {
            break;
        }
        let row_rect = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
        let line = if desc.is_empty() {
            Line::from(Span::styled(
                format!(" {k}"),
                Style::default()
                    .fg(ACCENT_CYAN)
                    .add_modifier(Modifier::BOLD),
            ))
        } else {
            Line::from(vec![
                Span::styled(
                    format!("  {k:<22} "),
                    Style::default()
                        .fg(ACCENT_AMBER)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(*desc, Style::default().fg(TEXT_PRIMARY)),
            ])
        };
        frame.render_widget(Paragraph::new(line), row_rect);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Chromatic Tuner modal with centered note readout, wide cents needle gauge, and interactive settings"
)]
fn render_tuner_modal(frame: &mut Frame<'_>, area: Rect, app: &mut TuiApp, session: &RigSession) {
    let popup = centered_rect(64, 15, area);
    app.modal_area = popup;
    frame.render_widget(Clear, popup);

    let bottom_hints = " Click/Arrows: adjust │ m: Mute │ Esc/t: close ";
    let block = Block::default()
        .title(Span::styled(
            " Chromatic Tuner ",
            Style::default()
                .fg(ACCENT_GREEN)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            truncate(bottom_hints, popup.width.saturating_sub(4) as usize),
            Style::default().fg(TEXT_MUTED),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(ACCENT_GREEN))
        .style(Style::default().bg(BG_PANEL));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Note readout
            Constraint::Length(1), // Sub readout (cents / Hz)
            Constraint::Length(1), // Scale labels
            Constraint::Length(1), // Wide needle gauge
            Constraint::Length(1), // Separator
            Constraint::Min(4),    // Settings rows
        ])
        .split(inner);

    let readout = session.active_tuner_readout();
    let (note_txt, sub_txt, col, cents_opt) = readout.map_or_else(
        || {
            (
                "  --  ".to_string(),
                if session.status.running {
                    "Play a string...".to_string()
                } else {
                    "Start audio [p] to tune".to_string()
                },
                TEXT_MUTED,
                None,
            )
        },
        |r| {
            let c = if r.in_tune {
                ACCENT_GREEN
            } else if r.smoothed_cents.abs() <= 10.0 {
                ACCENT_AMBER
            } else {
                TEXT_PRIMARY
            };
            let sub = if session.tuner_mode_hz {
                let diff = r.frequency - r.target_hz;
                format!("{:.1} Hz ({diff:+.1} Hz)", r.frequency)
            } else if r.in_tune {
                format!("{:+.1} cents  ● IN TUNE", r.smoothed_cents)
            } else {
                format!("{:+.1} cents  ({:.1} Hz)", r.smoothed_cents, r.frequency)
            };
            (
                format!("  {}  ", r.note_name),
                sub,
                c,
                Some(r.smoothed_cents),
            )
        },
    );

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            note_txt,
            Style::default().fg(col).add_modifier(Modifier::BOLD),
        )))
        .alignment(Alignment::Center),
        sections[0],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(sub_txt, Style::default().fg(col))))
            .alignment(Alignment::Center),
        sections[1],
    );

    let gauge_w = usize::from(sections[3].width.saturating_sub(6)).max(15);
    let mid = gauge_w / 2;
    let scale = format!("-50¢{:^w$}+50¢", "0", w = gauge_w.saturating_sub(6));
    frame.render_widget(
        Paragraph::new(Span::styled(scale, Style::default().fg(TEXT_MUTED)))
            .alignment(Alignment::Center),
        sections[2],
    );

    let needle_pos = cents_opt.map(|c| {
        let norm = ((f64::from(c) + 50.0) / 100.0).clamp(0.0, 1.0);
        (norm * (gauge_w - 1) as f64).round() as usize
    });
    let mut g_spans = Vec::with_capacity(gauge_w + 2);
    g_spans.push(Span::styled("[", Style::default().fg(BORDER_DIM)));
    for i in 0..gauge_w {
        if needle_pos == Some(i) {
            g_spans.push(Span::styled("█", Style::default().fg(col)));
        } else if i == mid {
            g_spans.push(Span::styled("│", Style::default().fg(ACCENT_GREEN)));
        } else {
            g_spans.push(Span::styled("─", Style::default().fg(BORDER_DIM)));
        }
    }
    g_spans.push(Span::styled("]", Style::default().fg(BORDER_DIM)));
    frame.render_widget(
        Paragraph::new(Line::from(g_spans)).alignment(Alignment::Center),
        sections[3],
    );

    frame.render_widget(
        Paragraph::new("─".repeat(sections[4].width as usize))
            .style(Style::default().fg(BORDER_DIM)),
        sections[4],
    );

    let settings = [
        (
            "Mute Output",
            if session.tuner_mute {
                "MUTED"
            } else {
                "PASS-THROUGH"
            }
            .to_string(),
        ),
        ("Reference A4", format!("{:.0} Hz", session.tuner_a4_hz)),
        (
            "Display Mode",
            if session.tuner_mode_hz { "Hz" } else { "Cents" }.to_string(),
        ),
        (
            "Live Bar Tuner",
            if session.live_tuner_enabled {
                "ON"
            } else {
                "OFF"
            }
            .to_string(),
        ),
    ];
    for (i, (k, v)) in settings.iter().enumerate() {
        if i as u16 >= sections[5].height {
            break;
        }
        let row_rect = Rect::new(
            sections[5].x,
            sections[5].y + i as u16,
            sections[5].width,
            1,
        );
        app.modal_row_hits.push((i, row_rect));
        let sel = i == app.tuner_cursor;
        let bg = if sel {
            Color::Rgb(34, 42, 58)
        } else {
            BG_PANEL
        };
        let pad_len = (sections[5].width as usize).saturating_sub(21 + v.chars().count());
        let line = Line::from(vec![
            Span::styled(
                format!(" {} {:<16}: ", if sel { "▸" } else { " " }, k),
                Style::default()
                    .fg(if sel { ACCENT_GREEN } else { TEXT_MUTED })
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
