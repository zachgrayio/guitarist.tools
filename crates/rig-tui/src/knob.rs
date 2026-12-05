//! Custom Ratatui audio knob/fader widgets:
//! - [`MiniFaderKnob`] — Multi-row studio rack vertical bar fader (`▁▂▃▄▅▆▇█`), used on grid tiles.
//! - [`BrailleArcKnob`] — Sub-pixel Unicode Braille 270° circular rotary arc (kept reusable).

use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

const TRACK_DIM: Color = Color::Rgb(48, 54, 70);
const TEXT_PRIMARY: Color = Color::Rgb(234, 238, 246);
const TEXT_MUTED: Color = Color::Rgb(126, 134, 152);

#[derive(Debug, Clone, Copy)]
pub struct KnobProps<'a> {
    pub short: char,
    pub label: &'a str,
    pub norm: f64,
    pub accent: Color,
    pub active: bool,
    pub enabled: bool,
}

impl KnobProps<'_> {
    const fn dial_color(self) -> Color {
        if self.active {
            Color::Rgb(245, 158, 11)
        } else if self.enabled {
            self.accent
        } else {
            TEXT_MUTED
        }
    }

    const fn label_color(self) -> Color {
        if self.active {
            Color::Rgb(245, 158, 11)
        } else if self.enabled {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        }
    }

    fn compact_label(&self, max_w: u16) -> String {
        if usize::from(max_w) >= self.label.chars().count() {
            self.label.to_string()
        } else if max_w >= 3 {
            self.label.chars().take(3).collect()
        } else {
            self.short.to_string()
        }
    }
}

/// Multi-row studio rack vertical fader (`▁▂▃▄▅▆▇█`).
/// - `area.height >= 2`: stacks vertical eighth-block rows (8 levels per row) + label below.
/// - `area.height == 1`: crisp 2-char `D▆` badge.
pub struct MiniFaderKnob<'a> {
    pub props: KnobProps<'a>,
}

impl Widget for MiniFaderKnob<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
        if area.width < 2 || area.height == 0 {
            return;
        }
        let col = self.props.dial_color();
        let lbl_col = self.props.label_color();
        let norm = self.props.norm.clamp(0.0, 1.0);

        if area.height == 1 {
            let lvl = (norm * 7.0).round() as usize + 1;
            Paragraph::new(Line::from(vec![
                Span::styled(self.props.short.to_string(), Style::default().fg(lbl_col)),
                Span::styled(BLOCKS[lvl.min(8)], Style::default().fg(col)),
            ]))
            .alignment(Alignment::Center)
            .render(area, buf);
            return;
        }

        let bar_rows = area.height.saturating_sub(1).min(4);
        let total_units = f64::from(bar_rows) * 8.0;
        let filled_units = (norm * total_units).round() as usize;

        for row_from_top in 0..bar_rows {
            let row_from_bottom = usize::from(bar_rows - 1 - row_from_top);
            let row_start = row_from_bottom * 8;
            let local = filled_units.saturating_sub(row_start).min(8);
            let sym = if local == 0 { "│" } else { BLOCKS[local] };
            let fg = if local == 0 { TRACK_DIM } else { col };
            let glyph = if area.width >= 5 && local > 0 {
                format!("{sym}{sym}")
            } else {
                sym.to_string()
            };
            Paragraph::new(Line::from(Span::styled(glyph, Style::default().fg(fg))))
                .alignment(Alignment::Center)
                .render(Rect::new(area.x, area.y + row_from_top, area.width, 1), buf);
        }

        let lbl = self.props.compact_label(area.width);
        Paragraph::new(Line::from(Span::styled(lbl, Style::default().fg(lbl_col))))
            .alignment(Alignment::Center)
            .render(Rect::new(area.x, area.y + bar_rows, area.width, 1), buf);
    }
}

/// Sub-pixel Unicode Braille 270° circular rotary arc widget.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "Reusable Braille rotary knob widget kept alongside MiniFaderKnob"
    )
)]
pub struct BrailleArcKnob<'a> {
    pub props: KnobProps<'a>,
}

impl Widget for BrailleArcKnob<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width < 2 || area.height == 0 {
            return;
        }
        let col = self.props.dial_color();
        let lbl_col = self.props.label_color();

        if area.height == 1 {
            MiniFaderKnob { props: self.props }.render(area, buf);
            return;
        }

        let dial_h = if area.height >= 4 {
            3u16
        } else if area.height == 3 {
            2u16
        } else {
            1u16
        };
        let dial_w = if dial_h >= 3 && area.width >= 5 {
            5u16
        } else if area.width >= 3 {
            3u16
        } else {
            2u16
        };
        let dx = area.x + area.width.saturating_sub(dial_w) / 2;
        let dy = area.y;

        render_braille_arc(buf, Rect::new(dx, dy, dial_w, dial_h), self.props.norm, col);

        let label_y = dy + dial_h;
        if label_y < area.y + area.height {
            let lbl = self.props.compact_label(area.width);
            Paragraph::new(Line::from(Span::styled(lbl, Style::default().fg(lbl_col))))
                .alignment(Alignment::Center)
                .render(Rect::new(area.x, label_y, area.width, 1), buf);
        }
    }
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "Used by BrailleArcKnob reusable widget")
)]
fn render_braille_arc(buf: &mut Buffer, rect: Rect, norm: f64, accent: Color) {
    let pw = usize::from(rect.width) * 2;
    let ph = usize::from(rect.height) * 4;
    if pw < 4 || ph < 4 {
        return;
    }

    let cx = (pw as f64 - 1.0) * 0.5;
    let cy = (ph as f64 - 1.0) * 0.5;
    let radius = cx.min(cy) - 0.15;

    let mut lit_bits = vec![0u8; usize::from(rect.width) * usize::from(rect.height)];
    let mut dim_bits = vec![0u8; usize::from(rect.width) * usize::from(rect.height)];

    let set_dot = |grid: &mut [u8], px: f64, py: f64| {
        let ix = px.round() as isize;
        let iy = py.round() as isize;
        if ix < 0 || iy < 0 || ix >= pw.cast_signed() || iy >= ph.cast_signed() {
            return;
        }
        let ux = ix as usize;
        let uy = iy as usize;
        let cell_idx = (uy / 4) * usize::from(rect.width) + (ux / 2);
        if let Some(slot) = grid.get_mut(cell_idx) {
            *slot |= braille_bit(ux % 2, uy % 4);
        }
    };

    let start_rad = 135.0_f64.to_radians();
    let sweep_rad = 270.0_f64.to_radians();
    let clamped = norm.clamp(0.0, 1.0);
    let active_end = start_rad + clamped * sweep_rad;

    let steps = 40usize;
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let a = start_rad + t * sweep_rad;
        let px = cx + a.cos() * radius;
        let py = cy + a.sin() * radius;
        if t <= clamped + 0.015 {
            set_dot(&mut lit_bits, px, py);
        } else {
            set_dot(&mut dim_bits, px, py);
        }
    }

    for r_step in 0..=3 {
        let frac = f64::from(r_step) / 3.5;
        set_dot(
            &mut lit_bits,
            cx + active_end.cos() * radius * frac,
            cy + active_end.sin() * radius * frac,
        );
    }

    for cy_cell in 0..rect.height {
        for cx_cell in 0..rect.width {
            let idx = usize::from(cy_cell) * usize::from(rect.width) + usize::from(cx_cell);
            let lit = lit_bits[idx];
            let dim = dim_bits[idx];
            let combined = lit | dim;
            let ch = char::from_u32(0x2800 + u32::from(combined)).unwrap_or(' ');
            let fg = if lit != 0 { accent } else { TRACK_DIM };
            if let Some(cell) = buf.cell_mut((rect.x + cx_cell, rect.y + cy_cell)) {
                cell.set_char(ch).set_fg(fg);
            }
        }
    }
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "Used by BrailleArcKnob reusable widget")
)]
const fn braille_bit(dx: usize, dy: usize) -> u8 {
    match (dx, dy) {
        (0, 0) => 0x01,
        (0, 1) => 0x02,
        (0, 2) => 0x04,
        (0, 3) => 0x40,
        (1, 0) => 0x08,
        (1, 1) => 0x10,
        (1, 2) => 0x20,
        (1, 3) => 0x80,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_props(norm: f64) -> KnobProps<'static> {
        KnobProps {
            short: 'D',
            label: "Drive",
            norm,
            accent: Color::Rgb(56, 189, 248),
            active: false,
            enabled: true,
        }
    }

    #[test]
    fn compact_label_fits_or_abbreviates() {
        let props = sample_props(0.5);
        assert_eq!(props.compact_label(8), "Drive");
        assert_eq!(props.compact_label(4), "Dri");
        assert_eq!(props.compact_label(2), "D");
    }

    #[test]
    fn mini_fader_renders_across_sizes_and_bounds() {
        for &(w, h) in &[(0, 0), (1, 1), (2, 1), (4, 2), (6, 5)] {
            for &norm in &[-0.5, 0.0, 0.5, 1.0, 1.5] {
                let area = Rect::new(0, 0, w, h);
                let mut buf = Buffer::empty(area);
                MiniFaderKnob {
                    props: sample_props(norm),
                }
                .render(area, &mut buf);
            }
        }
        let area = Rect::new(0, 0, 5, 4);
        let mut buf = Buffer::empty(area);
        MiniFaderKnob {
            props: sample_props(1.0),
        }
        .render(area, &mut buf);
        let rendered: String = (0..area.width)
            .filter_map(|x| buf.cell((x, 3)).map(ratatui::buffer::Cell::symbol))
            .collect();
        assert_eq!(rendered.trim(), "Drive");
    }

    #[test]
    fn braille_arc_renders_across_sizes() {
        for &(w, h) in &[(0, 0), (2, 1), (3, 2), (5, 4)] {
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            BrailleArcKnob {
                props: sample_props(0.65),
            }
            .render(area, &mut buf);
        }
    }
}
