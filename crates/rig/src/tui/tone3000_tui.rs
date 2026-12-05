//! Ratatui TONE3000 library browser modal:
//! OAuth PKCE browser sign-in, Search/Trending/Latest/Favorites/History/Saved Local tabs,
//! live auditioning with instant revert, and permanent local saving.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Table, TableState, Tabs,
};
use rig_session::RigSession;

use crate::tone3000::{DownloadPurpose, T3kTone, is_model_saved_locally};
use crate::tone3000_vm::{T3kTab, Tone3000Action, Tone3000State};

const BG_PANEL: Color = Color::Rgb(17, 19, 25);
const BG_TILE: Color = Color::Rgb(24, 27, 36);
const BG_SEL: Color = Color::Rgb(34, 44, 62);
const BORDER_DIM: Color = Color::Rgb(46, 52, 68);
const TEXT_PRIMARY: Color = Color::Rgb(234, 238, 246);
const TEXT_MUTED: Color = Color::Rgb(120, 128, 146);
const ACCENT_AMBER: Color = Color::Rgb(245, 158, 11);
const ACCENT_CYAN: Color = Color::Rgb(56, 189, 248);
const ACCENT_GREEN: Color = Color::Rgb(34, 197, 94);
const ACCENT_RED: Color = Color::Rgb(239, 68, 68);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum T3kPane {
    #[default]
    Left,
    Right,
}

#[derive(Default)]
pub struct T3kTuiState {
    pub pane: T3kPane,
    pub typing_search: bool,
    pub tone_cursor: usize,
    pub model_cursor: usize,

    // Hitboxes populated each render pass
    pub modal_area: Rect,
    pub tab_hits: Vec<(T3kTab, Rect)>,
    pub btn_auth: Rect,
    pub search_rect: Rect,
    pub btn_format: Rect,
    pub btn_gear: Rect,
    pub btn_sort: Rect,
    pub btn_revert: Rect,
    pub btn_fav: Rect,
    pub btn_prev_page: Rect,
    pub btn_next_page: Rect,
    pub left_area: Rect,
    pub right_area: Rect,
    pub left_row_hits: Vec<(usize, Rect)>,
    pub right_row_hits: Vec<(usize, Rect, Rect)>, // (idx, row_rect, save_btn_rect)
}

impl T3kTuiState {
    pub fn reset_hits(&mut self) {
        self.modal_area = Rect::default();
        self.tab_hits.clear();
        self.btn_auth = Rect::default();
        self.search_rect = Rect::default();
        self.btn_format = Rect::default();
        self.btn_gear = Rect::default();
        self.btn_sort = Rect::default();
        self.btn_revert = Rect::default();
        self.btn_fav = Rect::default();
        self.btn_prev_page = Rect::default();
        self.btn_next_page = Rect::default();
        self.left_area = Rect::default();
        self.right_area = Rect::default();
        self.left_row_hits.clear();
        self.right_row_hits.clear();
    }

    fn sync_selected_tone(&mut self, t3k: &mut Tone3000State) {
        if let Some(tone) = t3k.tones.get(self.tone_cursor) {
            let id = tone.id;
            let include_a2 = tone.a2_models_count > 0;
            if t3k.selected_tone_id != Some(id) {
                t3k.select_tone(id, include_a2);
                self.model_cursor = 0;
            }
        }
    }

    /// Handles keyboard input while the TONE3000 modal is open. Returns `true` to close the modal.
    #[expect(
        clippy::too_many_lines,
        reason = "Keyboard navigation for search typing, tabs, filters, tone/model panes, audition, save, and revert"
    )]
    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        t3k: &mut Tone3000State,
        session: &mut RigSession,
    ) -> bool {
        if self.typing_search {
            match key.code {
                KeyCode::Esc => {
                    self.typing_search = false;
                }
                KeyCode::Enter => {
                    self.typing_search = false;
                    t3k.search.page = 1;
                    t3k.page = 1;
                    self.tone_cursor = 0;
                    t3k.trigger_current_feed();
                }
                KeyCode::Backspace => {
                    if t3k.tab == T3kTab::Search {
                        t3k.search.query.pop();
                    } else {
                        t3k.library_query.pop();
                    }
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if t3k.tab == T3kTab::Search {
                        t3k.search.query.push(c);
                    } else {
                        t3k.library_query.push(c);
                    }
                }
                _ => {}
            }
            return false;
        }

        match key.code {
            KeyCode::Esc => return true,
            KeyCode::Tab => {
                t3k.tab = t3k.tab.next();
                self.tone_cursor = 0;
                self.model_cursor = 0;
                t3k.page = 1;
                t3k.search.page = 1;
                if t3k.tab == T3kTab::SavedLocal {
                    t3k.refresh_user_library();
                } else if t3k.user.is_some() {
                    t3k.trigger_current_feed();
                }
            }
            KeyCode::BackTab => {
                t3k.tab = t3k.tab.prev();
                self.tone_cursor = 0;
                self.model_cursor = 0;
                t3k.page = 1;
                t3k.search.page = 1;
                if t3k.tab == T3kTab::SavedLocal {
                    t3k.refresh_user_library();
                } else if t3k.user.is_some() {
                    t3k.trigger_current_feed();
                }
            }
            KeyCode::Char('/') => {
                if t3k.tab == T3kTab::Search
                    || t3k.tab == T3kTab::Favorites
                    || t3k.tab == T3kTab::Downloaded
                {
                    self.typing_search = true;
                }
            }
            KeyCode::F(2) => {
                t3k.cycle_format_filter();
                self.tone_cursor = 0;
            }
            KeyCode::F(3) => {
                t3k.cycle_gear_filter();
                self.tone_cursor = 0;
            }
            KeyCode::F(4) => {
                t3k.cycle_sort();
                self.tone_cursor = 0;
            }
            KeyCode::Char('r' | 'R') => {
                if t3k.audition_snapshot.is_some() {
                    t3k.revert_audition(session);
                } else if t3k.user.is_some() {
                    t3k.trigger_current_feed();
                }
            }
            KeyCode::Char('*') => {
                if let Some(tone) = t3k.tones.get(self.tone_cursor) {
                    t3k.controller.toggle_favorite(tone.id, !tone.is_favorite);
                }
            }
            KeyCode::Left => {
                self.pane = T3kPane::Left;
            }
            KeyCode::Right => {
                self.pane = T3kPane::Right;
                self.sync_selected_tone(t3k);
            }
            KeyCode::Up => match self.pane {
                T3kPane::Left => {
                    self.tone_cursor = self.tone_cursor.saturating_sub(1);
                    if t3k.tab != T3kTab::SavedLocal {
                        self.sync_selected_tone(t3k);
                    }
                }
                T3kPane::Right => {
                    self.model_cursor = self.model_cursor.saturating_sub(1);
                }
            },
            KeyCode::Down => match self.pane {
                T3kPane::Left => {
                    let max = if t3k.tab == T3kTab::SavedLocal {
                        t3k.saved_models.len().saturating_sub(1)
                    } else {
                        t3k.tones.len().saturating_sub(1)
                    };
                    self.tone_cursor = (self.tone_cursor + 1).min(max);
                    if t3k.tab != T3kTab::SavedLocal {
                        self.sync_selected_tone(t3k);
                    }
                }
                T3kPane::Right => {
                    let max = if t3k.tab == T3kTab::SavedLocal {
                        t3k.saved_irs.len().saturating_sub(1)
                    } else {
                        t3k.selected_tone_id
                            .and_then(|id| t3k.models_cache.get(&id))
                            .map_or(0, |v| v.len().saturating_sub(1))
                    };
                    self.model_cursor = (self.model_cursor + 1).min(max);
                }
            },
            KeyCode::PageUp => {
                if t3k.page > 1 && t3k.tab != T3kTab::SavedLocal {
                    t3k.page -= 1;
                    t3k.search.page = t3k.page;
                    self.tone_cursor = 0;
                    t3k.trigger_current_feed();
                }
            }
            KeyCode::PageDown => {
                if t3k.page < t3k.total_pages && t3k.tab != T3kTab::SavedLocal {
                    t3k.page += 1;
                    t3k.search.page = t3k.page;
                    self.tone_cursor = 0;
                    t3k.trigger_current_feed();
                }
            }
            KeyCode::Enter => {
                if t3k.tab != T3kTab::SavedLocal && t3k.user.is_none() {
                    if !t3k.auth_in_progress && t3k.config.has_key() {
                        t3k.controller.sign_in();
                    }
                    return false;
                }
                if t3k.tab == T3kTab::SavedLocal {
                    match self.pane {
                        T3kPane::Left => {
                            if let Some(asset) = t3k.saved_models.get(self.tone_cursor).cloned() {
                                t3k.apply_actions(
                                    vec![Tone3000Action::LoadSavedAsset {
                                        path: asset.path,
                                        is_ir: false,
                                    }],
                                    session,
                                );
                                session.set_toast(format!("Loaded NAM: {}", asset.label));
                            }
                        }
                        T3kPane::Right => {
                            if let Some(asset) = t3k.saved_irs.get(self.model_cursor).cloned() {
                                t3k.apply_actions(
                                    vec![Tone3000Action::LoadSavedAsset {
                                        path: asset.path,
                                        is_ir: true,
                                    }],
                                    session,
                                );
                                session.set_toast(format!("Loaded IR: {}", asset.label));
                            }
                        }
                    }
                    return false;
                }

                match self.pane {
                    T3kPane::Left => {
                        self.sync_selected_tone(t3k);
                        self.pane = T3kPane::Right;
                    }
                    T3kPane::Right => {
                        if let Some((tone, model)) = self.selected_tone_and_model(t3k) {
                            t3k.start_audition(&tone, &model, session);
                        }
                    }
                }
            }
            KeyCode::Char('s' | 'S') => {
                if t3k.tab != T3kTab::SavedLocal
                    && let Some((tone, model)) = self.selected_tone_and_model(t3k)
                {
                    t3k.save_model_locally(&tone, &model);
                }
            }
            _ => {}
        }
        false
    }

    fn selected_tone_and_model(
        &self,
        t3k: &Tone3000State,
    ) -> Option<(T3kTone, crate::tone3000::T3kModel)> {
        let tone_id = t3k.selected_tone_id?;
        let tone = t3k.tones.iter().find(|t| t.id == tone_id)?.clone();
        let model = t3k
            .models_cache
            .get(&tone_id)?
            .get(self.model_cursor)?
            .clone();
        Some((tone, model))
    }

    /// Handles mouse input while the TONE3000 modal is open. Returns `true` to close the modal.
    #[expect(
        clippy::too_many_lines,
        reason = "Mouse click and scroll handling across tabs, filters, auth, audition, save, and pagination"
    )]
    pub fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        t3k: &mut Tone3000State,
        session: &mut RigSession,
    ) -> bool {
        let (x, y) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if !rect_contains(self.modal_area, x, y) {
                    self.typing_search = false;
                    return true;
                }
                if rect_contains(self.btn_auth, x, y) {
                    self.typing_search = false;
                    if t3k.user.is_some() {
                        t3k.controller.sign_out();
                    } else if t3k.auth_in_progress {
                        t3k.controller.cancel_sign_in();
                    } else if t3k.config.has_key() {
                        t3k.controller.sign_in();
                    }
                    return false;
                }
                if let Some(&(tab, _)) = self.tab_hits.iter().find(|(_, r)| rect_contains(*r, x, y))
                {
                    self.typing_search = false;
                    t3k.tab = tab;
                    self.tone_cursor = 0;
                    self.model_cursor = 0;
                    t3k.page = 1;
                    t3k.search.page = 1;
                    if tab == T3kTab::SavedLocal {
                        t3k.refresh_user_library();
                    } else if t3k.user.is_some() {
                        t3k.trigger_current_feed();
                    }
                    return false;
                }
                if rect_contains(self.search_rect, x, y) {
                    self.typing_search = true;
                    return false;
                }
                self.typing_search = false;

                if rect_contains(self.btn_format, x, y) {
                    t3k.cycle_format_filter();
                    self.tone_cursor = 0;
                    return false;
                }
                if rect_contains(self.btn_gear, x, y) {
                    t3k.cycle_gear_filter();
                    self.tone_cursor = 0;
                    return false;
                }
                if rect_contains(self.btn_sort, x, y) {
                    t3k.cycle_sort();
                    self.tone_cursor = 0;
                    return false;
                }
                if rect_contains(self.btn_revert, x, y) {
                    t3k.revert_audition(session);
                    return false;
                }
                if rect_contains(self.btn_fav, x, y) {
                    if let Some(tone_id) = t3k.selected_tone_id
                        && let Some(tone) = t3k.tones.iter().find(|t| t.id == tone_id)
                    {
                        t3k.controller.toggle_favorite(tone.id, !tone.is_favorite);
                    }
                    return false;
                }
                if rect_contains(self.btn_prev_page, x, y) && t3k.page > 1 {
                    t3k.page -= 1;
                    t3k.search.page = t3k.page;
                    self.tone_cursor = 0;
                    t3k.trigger_current_feed();
                    return false;
                }
                if rect_contains(self.btn_next_page, x, y) && t3k.page < t3k.total_pages {
                    t3k.page += 1;
                    t3k.search.page = t3k.page;
                    self.tone_cursor = 0;
                    t3k.trigger_current_feed();
                    return false;
                }
                if let Some(&(idx, _)) = self
                    .left_row_hits
                    .iter()
                    .find(|(_, r)| rect_contains(*r, x, y))
                {
                    self.pane = T3kPane::Left;
                    self.tone_cursor = idx;
                    if t3k.tab == T3kTab::SavedLocal {
                        if let Some(asset) = t3k.saved_models.get(idx).cloned() {
                            t3k.apply_actions(
                                vec![Tone3000Action::LoadSavedAsset {
                                    path: asset.path,
                                    is_ir: false,
                                }],
                                session,
                            );
                            session.set_toast(format!("Loaded NAM: {}", asset.label));
                        }
                    } else {
                        self.sync_selected_tone(t3k);
                    }
                    return false;
                }
                if let Some(&(idx, _, save_rect)) = self
                    .right_row_hits
                    .iter()
                    .find(|(_, r, _)| rect_contains(*r, x, y))
                {
                    self.pane = T3kPane::Right;
                    self.model_cursor = idx;
                    if t3k.tab == T3kTab::SavedLocal {
                        if let Some(asset) = t3k.saved_irs.get(idx).cloned() {
                            t3k.apply_actions(
                                vec![Tone3000Action::LoadSavedAsset {
                                    path: asset.path,
                                    is_ir: true,
                                }],
                                session,
                            );
                            session.set_toast(format!("Loaded IR: {}", asset.label));
                        }
                    } else if let Some((tone, model)) = self.selected_tone_and_model(t3k) {
                        if rect_contains(save_rect, x, y) {
                            t3k.save_model_locally(&tone, &model);
                        } else {
                            t3k.start_audition(&tone, &model, session);
                        }
                    }
                }
            }
            MouseEventKind::ScrollUp => {
                if rect_contains(self.right_area, x, y) {
                    self.model_cursor = self.model_cursor.saturating_sub(1);
                } else if rect_contains(self.left_area, x, y) {
                    self.tone_cursor = self.tone_cursor.saturating_sub(1);
                    if t3k.tab != T3kTab::SavedLocal {
                        self.sync_selected_tone(t3k);
                    }
                }
            }
            MouseEventKind::ScrollDown => {
                if rect_contains(self.right_area, x, y) {
                    let max = if t3k.tab == T3kTab::SavedLocal {
                        t3k.saved_irs.len().saturating_sub(1)
                    } else {
                        t3k.selected_tone_id
                            .and_then(|id| t3k.models_cache.get(&id))
                            .map_or(0, |v| v.len().saturating_sub(1))
                    };
                    self.model_cursor = (self.model_cursor + 1).min(max);
                } else if rect_contains(self.left_area, x, y) {
                    let max = if t3k.tab == T3kTab::SavedLocal {
                        t3k.saved_models.len().saturating_sub(1)
                    } else {
                        t3k.tones.len().saturating_sub(1)
                    };
                    self.tone_cursor = (self.tone_cursor + 1).min(max);
                    if t3k.tab != T3kTab::SavedLocal {
                        self.sync_selected_tone(t3k);
                    }
                }
            }
            _ => {}
        }
        false
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Renders the full two-pane TONE3000 library browser modal with tabs, filters, audition banner, and models"
)]
pub fn render_tone3000_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    ui: &mut T3kTuiState,
    t3k: &Tone3000State,
    session: &RigSession,
) {
    ui.reset_hits();
    let w = area.width.saturating_sub(4).clamp(64, 128);
    let h = area.height.saturating_sub(3).clamp(18, 36);
    let popup = centered_rect(w, h, area);
    ui.modal_area = popup;
    frame.render_widget(Clear, popup);

    let bottom_hints = if ui.typing_search {
        " Type query │ Enter: Search │ Esc: Stop typing "
    } else {
        " /: Search │ Tab: Tabs │ ←/→: Pane │ ↑/↓: Select │ Enter: Audition │ s: Save │ r: Revert │ *: Fav │ Esc: Close "
    };

    let block = Block::default()
        .title(Span::styled(
            " TONE3000 Cloud Library & Live Audition ",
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

    let has_audition = t3k.auditioning_label.is_some();
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),                       // Tabs + Auth button
            Constraint::Length(1),                       // Search + Filters
            Constraint::Length(u16::from(has_audition)), // Audition banner (if active)
            Constraint::Length(1),                       // Divider
            Constraint::Min(6),                          // Main 2-pane content
        ])
        .split(inner);

    // 1. Tabs + Sign In / Sign Out
    let auth_txt = t3k.user.as_ref().map_or_else(
        || {
            if t3k.auth_in_progress {
                " Waiting for browser... [Cancel] ".to_string()
            } else {
                " [Enter] Sign In (Browser) ".to_string()
            }
        },
        |u| format!(" @{} [Sign Out] ", u.username),
    );
    let auth_w = auth_txt.chars().count() as u16;
    let tabs_w = sections[0].width.saturating_sub(auth_w + 1);
    let tab_titles: Vec<Line<'_>> = T3kTab::ALL
        .iter()
        .map(|t| Line::from(format!(" {} ", t.label())))
        .collect();
    let tabs = Tabs::new(tab_titles)
        .select(t3k.tab.index())
        .style(Style::default().fg(TEXT_MUTED))
        .highlight_style(
            Style::default()
                .fg(ACCENT_AMBER)
                .bg(BG_TILE)
                .add_modifier(Modifier::BOLD),
        )
        .divider(Span::styled("│", Style::default().fg(BORDER_DIM)));
    frame.render_widget(tabs, Rect::new(sections[0].x, sections[0].y, tabs_w, 1));

    let mut tx = sections[0].x;
    for tab in T3kTab::ALL {
        let tw = (tab.label().chars().count() + 2) as u16;
        if tx + tw <= sections[0].x + tabs_w {
            ui.tab_hits.push((tab, Rect::new(tx, sections[0].y, tw, 1)));
        }
        tx += tw + 1;
    }

    let auth_rect = Rect::new(
        sections[0].x + sections[0].width.saturating_sub(auth_w),
        sections[0].y,
        auth_w.min(sections[0].width),
        1,
    );
    ui.btn_auth = auth_rect;
    frame.render_widget(
        Paragraph::new(Span::styled(
            auth_txt,
            Style::default()
                .fg(if t3k.user.is_some() {
                    ACCENT_GREEN
                } else {
                    ACCENT_AMBER
                })
                .bg(BG_TILE)
                .add_modifier(Modifier::BOLD),
        )),
        auth_rect,
    );

    // 2. Search + Filter pills
    let fmt_txt = format!(" Fmt:{} [F2] ", t3k.search.format.label());
    let gear_txt = format!(" Gear:{} [F3] ", t3k.search.gear.label());
    let sort_txt = format!(" Sort:{} [F4] ", t3k.search.sort.label());
    let pills_w =
        (fmt_txt.chars().count() + 1 + gear_txt.chars().count() + 1 + sort_txt.chars().count())
            as u16;
    let search_w = sections[1].width.saturating_sub(pills_w + 1);
    let q = if t3k.tab == T3kTab::Search {
        &t3k.search.query
    } else {
        &t3k.library_query
    };
    let search_rect = Rect::new(sections[1].x, sections[1].y, search_w, 1);
    ui.search_rect = search_rect;
    let search_line = if ui.typing_search {
        Line::from(vec![
            Span::styled(" / Search: ", Style::default().fg(ACCENT_AMBER)),
            Span::styled(
                format!("{q}▏"),
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    } else if q.is_empty() {
        Line::from(vec![
            Span::styled(" / Search: ", Style::default().fg(ACCENT_CYAN)),
            Span::styled(
                "press / or click to search...",
                Style::default().fg(TEXT_MUTED),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" / Search: ", Style::default().fg(ACCENT_CYAN)),
            Span::styled(q.as_str(), Style::default().fg(TEXT_PRIMARY)),
        ])
    };
    frame.render_widget(
        Paragraph::new(search_line).style(Style::default().bg(Color::Rgb(22, 26, 36))),
        search_rect,
    );

    let mut px = sections[1].x + sections[1].width.saturating_sub(pills_w);
    let fw = fmt_txt.chars().count() as u16;
    ui.btn_format = Rect::new(px, sections[1].y, fw, 1);
    frame.render_widget(
        Paragraph::new(Span::styled(
            fmt_txt,
            Style::default().fg(ACCENT_CYAN).bg(BG_TILE),
        )),
        ui.btn_format,
    );
    px += fw + 1;
    let gw = gear_txt.chars().count() as u16;
    ui.btn_gear = Rect::new(px, sections[1].y, gw, 1);
    frame.render_widget(
        Paragraph::new(Span::styled(
            gear_txt,
            Style::default().fg(TEXT_PRIMARY).bg(BG_TILE),
        )),
        ui.btn_gear,
    );
    px += gw + 1;
    let sw = sort_txt.chars().count() as u16;
    ui.btn_sort = Rect::new(px, sections[1].y, sw, 1);
    frame.render_widget(
        Paragraph::new(Span::styled(
            sort_txt,
            Style::default().fg(ACCENT_AMBER).bg(BG_TILE),
        )),
        ui.btn_sort,
    );

    // 3. Audition banner (if active)
    if let Some(ref label) = t3k.auditioning_label {
        let rev_txt = " [r] Revert ";
        let rev_w = rev_txt.chars().count() as u16;
        let left_w = sections[2].width.saturating_sub(rev_w + 1);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    " ● AUDITIONING: ",
                    Style::default()
                        .fg(ACCENT_AMBER)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    truncate(label, left_w.saturating_sub(18) as usize),
                    Style::default()
                        .fg(TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ),
            ]))
            .style(Style::default().bg(Color::Rgb(42, 32, 14))),
            Rect::new(sections[2].x, sections[2].y, left_w, 1),
        );
        let rev_rect = Rect::new(
            sections[2].x + sections[2].width.saturating_sub(rev_w),
            sections[2].y,
            rev_w,
            1,
        );
        ui.btn_revert = rev_rect;
        frame.render_widget(
            Paragraph::new(Span::styled(
                rev_txt,
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .bg(Color::Rgb(127, 29, 29))
                    .add_modifier(Modifier::BOLD),
            )),
            rev_rect,
        );
    }

    // 4. Divider
    frame.render_widget(
        Paragraph::new("─".repeat(sections[3].width as usize))
            .style(Style::default().fg(BORDER_DIM)),
        sections[3],
    );

    // 5. Main body
    if t3k.tab == T3kTab::SavedLocal {
        render_saved_local_panes(frame, sections[4], ui, t3k, session);
    } else if t3k.user.is_none() {
        render_sign_in_panel(frame, sections[4], t3k);
    } else {
        render_cloud_two_pane(frame, sections[4], ui, t3k);
    }
}

fn render_sign_in_panel(frame: &mut Frame<'_>, area: Rect, t3k: &Tone3000State) {
    let mut lines = vec![
        Line::raw(""),
        Line::from(Span::styled(
            "Connect your TONE3000 account to browse, live-audition, and save NAM captures & IRs",
            Style::default()
                .fg(TEXT_PRIMARY)
                .add_modifier(Modifier::BOLD),
        )),
        Line::raw(""),
        Line::from(Span::styled(
            if t3k.auth_in_progress {
                "Waiting for browser sign-in to complete (localhost callback)..."
            } else {
                "Press [Enter] or click [Sign In (Browser)] above to authenticate via OAuth PKCE"
            },
            Style::default().fg(ACCENT_AMBER),
        )),
        Line::raw(""),
        Line::from(Span::styled(
            "Tip: Press [Tab] to switch to Saved Local anytime without signing in.",
            Style::default().fg(TEXT_MUTED),
        )),
    ];
    if let Some(ref err) = t3k.auth_error {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            format!("Auth error: {err}"),
            Style::default().fg(ACCENT_RED),
        )));
    }
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), area);
}

#[expect(
    clippy::too_many_lines,
    reason = "Two-pane cloud browser showing paginated Tone results on the left and audition/save Captures on the right"
)]
fn render_cloud_two_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    ui: &mut T3kTuiState,
    t3k: &Tone3000State,
) {
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(54), Constraint::Percentage(46)])
        .split(area);
    ui.left_area = panes[0];
    ui.right_area = panes[1];

    // Left Pane: Tones
    let left_focused = ui.pane == T3kPane::Left;
    let left_title = if t3k.loading_feed {
        " Tones (Loading...) ".to_string()
    } else {
        format!(" Tones ({} total) ", t3k.total)
    };
    let left_block = Block::default()
        .title(Span::styled(
            left_title,
            Style::default()
                .fg(if left_focused {
                    ACCENT_CYAN
                } else {
                    TEXT_PRIMARY
                })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if left_focused {
            ACCENT_CYAN
        } else {
            BORDER_DIM
        }));
    let left_inner = left_block.inner(panes[0]);
    frame.render_widget(left_block, panes[0]);

    let left_split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(left_inner);

    if let Some(ref err) = t3k.feed_error {
        frame.render_widget(
            Paragraph::new(format!(" {err}")).style(Style::default().fg(ACCENT_RED)),
            left_split[0],
        );
    } else if t3k.tones.is_empty() {
        frame.render_widget(
            Paragraph::new(if t3k.loading_feed {
                " Loading tones from TONE3000..."
            } else {
                " No tones found — press / to search."
            })
            .style(Style::default().fg(TEXT_MUTED)),
            left_split[0],
        );
    } else {
        let sel_idx = ui.tone_cursor.min(t3k.tones.len().saturating_sub(1));
        let table_area = Rect::new(
            left_split[0].x,
            left_split[0].y,
            left_split[0].width.saturating_sub(1),
            left_split[0].height,
        );
        let rows: Vec<Row<'_>> = t3k
            .tones
            .iter()
            .map(|t| {
                let fav = if t.is_favorite { "★" } else { " " };
                let gear = t.gear_badge();
                Row::new([
                    Cell::from(fav).style(Style::default().fg(ACCENT_AMBER)),
                    Cell::from(truncate(&t.title, 26)).style(
                        Style::default()
                            .fg(TEXT_PRIMARY)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Cell::from(gear).style(Style::default().fg(ACCENT_CYAN)),
                    Cell::from(format!("@{}", truncate(&t.user.username, 10)))
                        .style(Style::default().fg(TEXT_MUTED)),
                ])
            })
            .collect();
        let table = Table::new(
            rows,
            [
                Constraint::Length(2),
                Constraint::Min(14),
                Constraint::Length(9),
                Constraint::Length(12),
            ],
        )
        .row_highlight_style(Style::default().bg(BG_SEL).add_modifier(Modifier::BOLD))
        .highlight_symbol("▸ ");
        let mut tstate = TableState::default().with_selected(Some(sel_idx));
        frame.render_stateful_widget(table, table_area, &mut tstate);

        let offset = tstate.offset();
        let vis = table_area.height as usize;
        for vi in 0..vis {
            let idx = offset + vi;
            if idx >= t3k.tones.len() {
                break;
            }
            ui.left_row_hits.push((
                idx,
                Rect::new(table_area.x, table_area.y + vi as u16, table_area.width, 1),
            ));
        }

        let mut sb = ScrollbarState::new(t3k.tones.len()).position(sel_idx);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .style(Style::default().fg(BORDER_DIM)),
            left_split[0],
            &mut sb,
        );
    }

    // Pagination bar
    let prev_txt = " [PgUp ◀] ";
    let next_txt = " [▶ PgDn] ";
    let page_txt = format!(" Page {} / {} ", t3k.page, t3k.total_pages.max(1));
    let pw = prev_txt.chars().count() as u16;
    let nw = next_txt.chars().count() as u16;
    ui.btn_prev_page = Rect::new(left_split[1].x, left_split[1].y, pw, 1);
    ui.btn_next_page = Rect::new(
        left_split[1].x + left_split[1].width.saturating_sub(nw),
        left_split[1].y,
        nw,
        1,
    );
    frame.render_widget(
        Paragraph::new(Span::styled(
            prev_txt,
            Style::default()
                .fg(if t3k.page > 1 {
                    ACCENT_CYAN
                } else {
                    TEXT_MUTED
                })
                .bg(BG_TILE),
        )),
        ui.btn_prev_page,
    );
    frame.render_widget(
        Paragraph::new(Span::styled(page_txt, Style::default().fg(TEXT_MUTED)))
            .alignment(Alignment::Center),
        left_split[1],
    );
    frame.render_widget(
        Paragraph::new(Span::styled(
            next_txt,
            Style::default()
                .fg(if t3k.page < t3k.total_pages {
                    ACCENT_CYAN
                } else {
                    TEXT_MUTED
                })
                .bg(BG_TILE),
        )),
        ui.btn_next_page,
    );

    // Right Pane: Captures / Models for Selected Tone
    let right_focused = ui.pane == T3kPane::Right;
    let selected_tone = t3k
        .selected_tone_id
        .and_then(|id| t3k.tones.iter().find(|t| t.id == id));
    let right_title = selected_tone.map_or_else(
        || " Captures ".to_string(),
        |t| {
            format!(
                " {} ",
                truncate(&t.title, panes[1].width.saturating_sub(6) as usize)
            )
        },
    );
    let right_block = Block::default()
        .title(Span::styled(
            right_title,
            Style::default()
                .fg(if right_focused {
                    ACCENT_AMBER
                } else {
                    TEXT_PRIMARY
                })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if right_focused {
            ACCENT_AMBER
        } else {
            BORDER_DIM
        }));
    let right_inner = right_block.inner(panes[1]);
    frame.render_widget(right_block, panes[1]);

    let Some(tone) = selected_tone else {
        frame.render_widget(
            Paragraph::new(" Select a tone on the left to inspect & audition captures.")
                .style(Style::default().fg(TEXT_MUTED)),
            right_inner,
        );
        return;
    };

    let right_split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3)])
        .split(right_inner);

    // Metadata + Fav button
    let fav_txt = if tone.is_favorite {
        " ★ Favorited [*] "
    } else {
        " ☆ Favorite [*] "
    };
    let fav_w = fav_txt.chars().count() as u16;
    let meta = format!(
        " {} │ ↓{} │ ★{}",
        tone.gear_badge(),
        tone.downloads_count,
        tone.favorites_count
    );
    frame.render_widget(
        Paragraph::new(Span::styled(meta, Style::default().fg(TEXT_MUTED))),
        Rect::new(
            right_split[0].x,
            right_split[0].y,
            right_split[0].width.saturating_sub(fav_w + 1),
            1,
        ),
    );
    ui.btn_fav = Rect::new(
        right_split[0].x + right_split[0].width.saturating_sub(fav_w),
        right_split[0].y,
        fav_w,
        1,
    );
    frame.render_widget(
        Paragraph::new(Span::styled(
            fav_txt,
            Style::default().fg(ACCENT_AMBER).bg(BG_TILE),
        )),
        ui.btn_fav,
    );

    if t3k.loading_models_for == Some(tone.id) {
        frame.render_widget(
            Paragraph::new(" Loading captures...").style(Style::default().fg(TEXT_MUTED)),
            right_split[1],
        );
        return;
    }
    if let Some(ref err) = t3k.models_error {
        frame.render_widget(
            Paragraph::new(format!(" {err}")).style(Style::default().fg(ACCENT_RED)),
            right_split[1],
        );
        return;
    }
    let Some(models) = t3k.models_cache.get(&tone.id) else {
        return;
    };
    if models.is_empty() {
        frame.render_widget(
            Paragraph::new(" No downloadable models in this tone.")
                .style(Style::default().fg(TEXT_MUTED)),
            right_split[1],
        );
        return;
    }

    let sel_m = ui.model_cursor.min(models.len().saturating_sub(1));
    for (idx, m) in models.iter().enumerate() {
        if idx as u16 >= right_split[1].height {
            break;
        }
        let row_rect = Rect::new(
            right_split[1].x,
            right_split[1].y + idx as u16,
            right_split[1].width,
            1,
        );
        let is_sel = right_focused && idx == sel_m;
        let is_aud = t3k.auditioning_model_id == Some(m.id);
        let is_busy = t3k.busy_model.is_some_and(|(id, _)| id == m.id);
        let saved = is_model_saved_locally(tone, m);

        let save_txt = if matches!(t3k.busy_model, Some((id, DownloadPurpose::SaveLocal)) if id == m.id)
        {
            " [...] "
        } else if saved {
            " SAVED "
        } else {
            " [s] Save "
        };
        let save_w = save_txt.chars().count() as u16;
        let save_rect = Rect::new(
            row_rect.x + row_rect.width.saturating_sub(save_w),
            row_rect.y,
            save_w,
            1,
        );
        ui.right_row_hits.push((idx, row_rect, save_rect));

        let badge = if is_busy {
            "[...]"
        } else if is_aud {
            "[LIVE]"
        } else {
            "[Aud]"
        };
        let bg = if is_sel { BG_SEL } else { BG_PANEL };
        let name_max = row_rect.width.saturating_sub(save_w + 10) as usize;
        let line = Line::from(vec![
            Span::styled(
                if is_sel { "▸ " } else { "  " },
                Style::default().fg(ACCENT_AMBER).bg(bg),
            ),
            Span::styled(
                format!("{badge} "),
                Style::default()
                    .fg(if is_aud { ACCENT_AMBER } else { ACCENT_CYAN })
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                truncate(&m.name, name_max),
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .bg(bg)
                    .add_modifier(if is_sel {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(bg)),
            Rect::new(
                row_rect.x,
                row_rect.y,
                row_rect.width.saturating_sub(save_w),
                1,
            ),
        );
        frame.render_widget(
            Paragraph::new(Span::styled(
                save_txt,
                Style::default()
                    .fg(if saved { ACCENT_GREEN } else { TEXT_PRIMARY })
                    .bg(BG_TILE),
            )),
            save_rect,
        );
    }
}

fn render_saved_local_panes(
    frame: &mut Frame<'_>,
    area: Rect,
    ui: &mut T3kTuiState,
    t3k: &Tone3000State,
    session: &RigSession,
) {
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    ui.left_area = panes[0];
    ui.right_area = panes[1];

    // Left: Saved NAM Models
    let left_focused = ui.pane == T3kPane::Left;
    let left_block = Block::default()
        .title(Span::styled(
            format!(" Saved NAM Captures ({}) ", t3k.saved_models.len()),
            Style::default()
                .fg(if left_focused {
                    ACCENT_CYAN
                } else {
                    TEXT_PRIMARY
                })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if left_focused {
            ACCENT_CYAN
        } else {
            BORDER_DIM
        }));
    let left_inner = left_block.inner(panes[0]);
    frame.render_widget(left_block, panes[0]);

    for (idx, asset) in t3k.saved_models.iter().enumerate() {
        if idx as u16 >= left_inner.height {
            break;
        }
        let r = Rect::new(left_inner.x, left_inner.y + idx as u16, left_inner.width, 1);
        ui.left_row_hits.push((idx, r));
        let sel = left_focused && idx == ui.tone_cursor;
        let active = session.active_model_path.as_ref() == Some(&asset.path);
        let bg = if sel { BG_SEL } else { BG_PANEL };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    if sel { "▸ " } else { "  " },
                    Style::default().fg(ACCENT_AMBER).bg(bg),
                ),
                Span::styled(
                    if active { "● " } else { "  " },
                    Style::default().fg(ACCENT_GREEN).bg(bg),
                ),
                Span::styled(
                    truncate(&asset.label, left_inner.width.saturating_sub(5) as usize),
                    Style::default().fg(TEXT_PRIMARY).bg(bg),
                ),
            ]))
            .style(Style::default().bg(bg)),
            r,
        );
    }

    // Right: Saved Cab IRs
    let right_focused = ui.pane == T3kPane::Right;
    let right_block = Block::default()
        .title(Span::styled(
            format!(" Saved Cabinet IRs ({}) ", t3k.saved_irs.len()),
            Style::default()
                .fg(if right_focused {
                    ACCENT_AMBER
                } else {
                    TEXT_PRIMARY
                })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if right_focused {
            ACCENT_AMBER
        } else {
            BORDER_DIM
        }));
    let right_inner = right_block.inner(panes[1]);
    frame.render_widget(right_block, panes[1]);

    for (idx, asset) in t3k.saved_irs.iter().enumerate() {
        if idx as u16 >= right_inner.height {
            break;
        }
        let r = Rect::new(
            right_inner.x,
            right_inner.y + idx as u16,
            right_inner.width,
            1,
        );
        ui.right_row_hits.push((idx, r, Rect::default()));
        let sel = right_focused && idx == ui.model_cursor;
        let active = session.active_ir_path.as_ref() == Some(&asset.path);
        let bg = if sel { BG_SEL } else { BG_PANEL };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    if sel { "▸ " } else { "  " },
                    Style::default().fg(ACCENT_AMBER).bg(bg),
                ),
                Span::styled(
                    if active { "● " } else { "  " },
                    Style::default().fg(ACCENT_GREEN).bg(bg),
                ),
                Span::styled(
                    truncate(&asset.label, right_inner.width.saturating_sub(5) as usize),
                    Style::default().fg(TEXT_PRIMARY).bg(bg),
                ),
            ]))
            .style(Style::default().bg(bg)),
            r,
        );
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

const fn rect_contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height)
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
