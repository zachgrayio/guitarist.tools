//! NeuralDSP / Quad Cortex-styled egui browser for TONE3000:
//! Search → Live Audition → Save Locally.

use std::collections::HashMap;
use std::path::PathBuf;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Stroke, Ui,
    Vec2,
};

use rig_session::DiscoveredAsset;

use super::tone3000::{
    DownloadPurpose, T3kConfig, T3kController, T3kEvent, T3kFeedRequest, T3kFormatFilter,
    T3kGearFilter, T3kModel, T3kSearchParams, T3kSort, T3kTone, T3kUser, is_model_saved_locally,
    load_saved_config, load_saved_tokens, save_config,
};
use super::widgets::{
    ACCENT_AMBER, ACCENT_CYAN, ACCENT_GREEN, ACCENT_RED, BG_CANVAS, BG_ELEVATED, BG_SURFACE,
    BORDER_DIM, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, led_dot,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum T3kTab {
    Search,
    Trending,
    Latest,
    Favorites,
    Downloaded,
    SavedLocal,
}

impl T3kTab {
    const fn label(self) -> &'static str {
        match self {
            Self::Search => "Search",
            Self::Trending => "Trending",
            Self::Latest => "Latest",
            Self::Favorites => "Favorites",
            Self::Downloaded => "History",
            Self::SavedLocal => "Saved Local",
        }
    }
}

/// Actions emitted by the TONE3000 browser for `RigApp` to apply to the live audio engine.
pub enum Tone3000Action {
    AuditionModel {
        path: PathBuf,
        label: String,
        is_full_rig: bool,
    },
    AuditionIr {
        path: PathBuf,
        label: String,
    },
    RevertAudition {
        prev_model: Option<PathBuf>,
        prev_ir: Option<PathBuf>,
    },
    SavedToLibrary {
        path: PathBuf,
        label: String,
        is_ir: bool,
    },
    LoadSavedAsset {
        path: PathBuf,
        is_ir: bool,
    },
    Toast(String),
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent modal visibility, loading, and settings toggle flags for the TONE3000 UI"
)]
pub struct Tone3000Browser {
    pub open: bool,
    controller: T3kController,
    config: T3kConfig,
    show_settings: bool,

    user: Option<T3kUser>,
    auth_in_progress: bool,
    auth_error: Option<String>,

    tab: T3kTab,
    search: T3kSearchParams,
    library_query: String,
    tones: Vec<T3kTone>,
    page: u32,
    total_pages: u32,
    total: u64,
    loading_feed: bool,
    feed_error: Option<String>,
    search_forbidden: bool,
    has_loaded_initial: bool,

    selected_tone_id: Option<u64>,
    models_cache: HashMap<u64, Vec<T3kModel>>,
    loading_models_for: Option<u64>,
    models_error: Option<String>,

    busy_model: Option<(u64, DownloadPurpose)>,
    auditioning_model_id: Option<u64>,
    auditioning_label: Option<String>,
    audition_snapshot: Option<(Option<PathBuf>, Option<PathBuf>)>,
}

impl Tone3000Browser {
    pub fn new() -> Self {
        let config = load_saved_config();
        let tokens = load_saved_tokens();
        let has_tokens = tokens.is_some();
        let show_settings = !config.has_key();
        let controller = T3kController::new(config.clone(), tokens);
        if has_tokens {
            controller.fetch_me();
        }
        Self {
            open: false,
            controller,
            config,
            show_settings,
            user: None,
            auth_in_progress: false,
            auth_error: None,
            tab: T3kTab::Search,
            search: T3kSearchParams::default(),
            library_query: String::new(),
            tones: Vec::new(),
            page: 1,
            total_pages: 1,
            total: 0,
            loading_feed: false,
            feed_error: None,
            search_forbidden: false,
            has_loaded_initial: false,
            selected_tone_id: None,
            models_cache: HashMap::new(),
            loading_models_for: None,
            models_error: None,
            busy_model: None,
            auditioning_model_id: None,
            auditioning_label: None,
            audition_snapshot: None,
        }
    }

    /// Opens the browser pre-filtered to either NAM amps/pedals or Cabinet IRs.
    pub fn open_for_format(&mut self, format: T3kFormatFilter) {
        self.open = true;
        self.tab = T3kTab::Search;
        let changed = self.search.format != format;
        self.search.format = format;
        self.search.page = 1;
        if self.user.is_some() && (changed || !self.has_loaded_initial) {
            self.trigger_current_feed();
        }
    }

    /// Polls background network/OAuth events and returns any rig actions to execute.
    #[expect(
        clippy::too_many_lines,
        reason = "Dispatches all background TONE3000 OAuth, search, model-list, favorite, and download events"
    )]
    pub fn poll(&mut self) -> Vec<Tone3000Action> {
        let mut actions = Vec::new();
        for ev in self.controller.drain_events() {
            match ev {
                T3kEvent::AuthStarted => {
                    self.auth_in_progress = true;
                    self.auth_error = None;
                }
                T3kEvent::SignedIn { user } => {
                    let welcome = format!("Connected to TONE3000 as @{}", user.username);
                    self.user = Some(user);
                    self.auth_in_progress = false;
                    self.auth_error = None;
                    self.show_settings = false;
                    if self.open && !self.has_loaded_initial {
                        self.trigger_current_feed();
                    }
                    actions.push(Tone3000Action::Toast(welcome));
                }
                T3kEvent::ToneSelected { user, tone, models } => {
                    let id = tone.id;
                    let title = tone.title.clone();
                    self.user = Some(user);
                    self.auth_in_progress = false;
                    self.auth_error = None;
                    self.show_settings = false;
                    self.models_cache.insert(id, models);
                    self.models_error = None;
                    if !self.tones.iter().any(|t| t.id == id) {
                        self.tones.insert(0, *tone);
                    }
                    self.selected_tone_id = Some(id);
                    actions.push(Tone3000Action::Toast(format!(
                        "Loaded from TONE3000: {title}"
                    )));
                }
                T3kEvent::SignedOut => {
                    self.user = None;
                    self.auth_in_progress = false;
                    self.tones.clear();
                    self.models_cache.clear();
                    self.selected_tone_id = None;
                    self.has_loaded_initial = false;
                    actions.push(Tone3000Action::Toast("Signed out of TONE3000".to_string()));
                }
                T3kEvent::AuthError(err) => {
                    self.auth_in_progress = false;
                    self.auth_error = Some(err);
                }
                T3kEvent::FeedLoaded {
                    tones,
                    page,
                    total_pages,
                    total,
                } => {
                    self.loading_feed = false;
                    self.feed_error = None;
                    self.search_forbidden = false;
                    self.has_loaded_initial = true;
                    self.tones = tones;
                    self.page = page;
                    self.total_pages = total_pages;
                    self.total = total;
                    // Auto-select first result if current selection is not in this page.
                    let still_visible = self
                        .selected_tone_id
                        .is_some_and(|id| self.tones.iter().any(|t| t.id == id));
                    if !still_visible {
                        if let Some(first) = self.tones.first() {
                            let id = first.id;
                            let include_a2 = first.a2_models_count > 0;
                            self.select_tone(id, include_a2);
                        } else {
                            self.selected_tone_id = None;
                        }
                    }
                }
                T3kEvent::FeedError { status, message } => {
                    self.loading_feed = false;
                    self.search_forbidden = status == Some(403) && self.tab == T3kTab::Search;
                    self.feed_error = Some(message);
                }
                T3kEvent::ModelsLoaded { tone_id, models } => {
                    if self.loading_models_for == Some(tone_id) {
                        self.loading_models_for = None;
                    }
                    self.models_error = None;
                    self.models_cache.insert(tone_id, models);
                }
                T3kEvent::ModelsError { tone_id, error } => {
                    if self.loading_models_for == Some(tone_id) {
                        self.loading_models_for = None;
                    }
                    self.models_error = Some(error);
                }
                T3kEvent::FavoriteUpdated {
                    tone_id,
                    is_favorite,
                } => {
                    if let Some(t) = self.tones.iter_mut().find(|t| t.id == tone_id) {
                        t.is_favorite = is_favorite;
                        if is_favorite {
                            t.favorites_count = t.favorites_count.saturating_add(1);
                        } else {
                            t.favorites_count = t.favorites_count.saturating_sub(1);
                        }
                    }
                }
                T3kEvent::ModelReady {
                    model_id,
                    title,
                    is_ir,
                    is_full_rig,
                    path,
                    purpose,
                } => {
                    if self.busy_model.is_some_and(|(id, _)| id == model_id) {
                        self.busy_model = None;
                    }
                    match purpose {
                        DownloadPurpose::Audition => {
                            self.auditioning_model_id = Some(model_id);
                            self.auditioning_label = Some(title.clone());
                            if is_ir {
                                actions.push(Tone3000Action::AuditionIr { path, label: title });
                            } else {
                                actions.push(Tone3000Action::AuditionModel {
                                    path,
                                    label: title,
                                    is_full_rig,
                                });
                            }
                        }
                        DownloadPurpose::SaveLocal => {
                            self.auditioning_model_id = None;
                            self.auditioning_label = None;
                            self.audition_snapshot = None;
                            actions.push(Tone3000Action::SavedToLibrary {
                                path,
                                label: title,
                                is_ir,
                            });
                        }
                    }
                }
                T3kEvent::DownloadError { model_id, error } => {
                    if self.busy_model.is_some_and(|(id, _)| id == model_id) {
                        self.busy_model = None;
                    }
                    self.models_error = Some(error);
                }
            }
        }
        actions
    }

    fn trigger_current_feed(&mut self) {
        if self.tab == T3kTab::SavedLocal {
            return;
        }
        self.loading_feed = true;
        self.feed_error = None;
        let req = match self.tab {
            T3kTab::Search => T3kFeedRequest::Search(self.search.clone()),
            T3kTab::Trending => T3kFeedRequest::Trending,
            T3kTab::Latest => T3kFeedRequest::Latest,
            T3kTab::Favorites => T3kFeedRequest::Favorites {
                query: self.library_query.clone(),
                page: self.page.max(1),
            },
            T3kTab::Downloaded => T3kFeedRequest::Downloaded {
                query: self.library_query.clone(),
                page: self.page.max(1),
            },
            T3kTab::SavedLocal => return,
        };
        self.controller.fetch_feed(req);
    }

    fn select_tone(&mut self, tone_id: u64, include_a2: bool) {
        self.selected_tone_id = Some(tone_id);
        self.models_error = None;
        if !self.models_cache.contains_key(&tone_id) {
            self.loading_models_for = Some(tone_id);
            self.controller.fetch_models(tone_id, include_a2);
        }
    }

    pub fn render(
        &mut self,
        ctx: &egui::Context,
        active_model: Option<&PathBuf>,
        active_ir: Option<&PathBuf>,
        saved_models: &[DiscoveredAsset],
        saved_irs: &[DiscoveredAsset],
    ) -> Vec<Tone3000Action> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }

        let mut open = self.open;
        let screen = ctx.screen_rect().size();
        let win_size = Vec2::new(
            (screen.x - 40.0).clamp(640.0, 900.0),
            (screen.y - 48.0).clamp(440.0, 600.0),
        );
        egui::Window::new("TONE3000 Library")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .fixed_size(win_size)
            .vscroll(false)
            .hscroll(false)
            .frame(
                Frame::window(&ctx.style())
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER_DIM))
                    .inner_margin(Margin::same(12)),
            )
            .show(ctx, |ui| {
                ui.set_min_size(win_size - Vec2::splat(24.0));
                ui.set_max_size(win_size - Vec2::splat(24.0));
                self.render_header(ui);
                if self.show_settings {
                    ui.add_space(6.0);
                    self.render_api_settings(ui);
                }

                if let Some(ref label) = self.auditioning_label.clone() {
                    ui.add_space(6.0);
                    self.render_audition_banner(ui, label, &mut actions);
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                if self.tab == T3kTab::SavedLocal {
                    Self::render_saved_local_tab(
                        ui,
                        active_model,
                        active_ir,
                        saved_models,
                        saved_irs,
                        &mut actions,
                    );
                } else if self.user.is_none() {
                    self.render_sign_in_prompt(ui);
                } else {
                    self.render_filter_bar(ui);
                    ui.add_space(6.0);
                    self.render_two_pane_browser(ui, active_model, active_ir);
                }
            });

        self.open = open;
        actions
    }

    fn render_header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            for tab in [
                T3kTab::Search,
                T3kTab::Trending,
                T3kTab::Latest,
                T3kTab::Favorites,
                T3kTab::Downloaded,
                T3kTab::SavedLocal,
            ] {
                let selected = self.tab == tab;
                let btn = egui::Button::new(
                    RichText::new(tab.label())
                        .strong()
                        .size(11.5)
                        .color(if selected { BG_CANVAS } else { TEXT_PRIMARY }),
                )
                .fill(if selected { ACCENT_CYAN } else { BG_ELEVATED })
                .corner_radius(CornerRadius::same(4));
                if ui.add(btn).clicked() && self.tab != tab {
                    self.tab = tab;
                    self.page = 1;
                    self.search.page = 1;
                    if self.user.is_some() && tab != T3kTab::SavedLocal {
                        self.trigger_current_feed();
                    }
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button(RichText::new("API Key").size(11.0).color(TEXT_SECONDARY))
                    .on_hover_text("Configure TONE3000 publishable key (no secret key required)")
                    .clicked()
                {
                    self.show_settings = !self.show_settings;
                }

                if self.user.is_some()
                    && !self.auth_in_progress
                    && ui
                        .button(
                            RichText::new("Pick in Browser...")
                                .size(11.0)
                                .color(ACCENT_AMBER),
                        )
                        .on_hover_text(
                            "Open TONE3000's full searchable catalog in your browser (works on all free API keys)",
                        )
                        .clicked()
                {
                    self.controller.select_tone_in_browser(self.search.format);
                }

                if let Some(ref user) = self.user {
                    if ui.button("Sign Out").clicked() {
                        self.controller.sign_out();
                    }
                    ui.label(
                        RichText::new(format!("@{}", user.username))
                            .monospace()
                            .size(11.0)
                            .color(ACCENT_CYAN),
                    );
                    led_dot(ui, true, ACCENT_GREEN, 3.5);
                } else if self.auth_in_progress {
                    if ui.button("Cancel").clicked() {
                        self.controller.cancel_sign_in();
                    }
                    ui.spinner();
                    ui.label(
                        RichText::new("Waiting for browser...")
                            .size(11.0)
                            .color(ACCENT_AMBER),
                    );
                } else {
                    let sign_in_btn = egui::Button::new(
                        RichText::new("Sign In")
                            .strong()
                            .size(11.5)
                            .color(BG_CANVAS),
                    )
                    .fill(ACCENT_CYAN);
                    if ui.add(sign_in_btn).clicked() {
                        if self.config.has_key() {
                            let _ = save_config(&self.config);
                            self.controller.update_config(self.config.clone());
                            self.controller.sign_in();
                        } else {
                            self.show_settings = true;
                        }
                    }
                }
            });
        });
    }

    fn render_api_settings(&mut self, ui: &mut Ui) {
        Frame::new()
            .fill(BG_ELEVATED)
            .stroke(Stroke::new(1.0_f32, BORDER_DIM))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("TONE3000 OAuth PKCE Configuration (Publishable Key Only)")
                        .strong()
                        .size(11.5)
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(
                        "Only your public publishable key (t3k_pub_...) is needed — never enter a secret key. Register the Redirect URI under tone3000.com → Settings → API Keys.",
                    )
                    .size(10.5)
                    .color(TEXT_MUTED),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Publishable Key:").size(11.0).color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.publishable_key)
                            .hint_text("t3k_pub_...")
                            .desired_width(260.0),
                    );
                    ui.label(RichText::new("Redirect URI:").size(11.0).color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.redirect_uri)
                            .hint_text("http://localhost:3001")
                            .desired_width(180.0),
                    );
                    if ui.button("Save").clicked() {
                        let _ = save_config(&self.config);
                        self.controller.update_config(self.config.clone());
                        if self.config.has_key() {
                            self.show_settings = false;
                        }
                    }
                });
            });
    }

    fn render_audition_banner(
        &mut self,
        ui: &mut Ui,
        label: &str,
        actions: &mut Vec<Tone3000Action>,
    ) {
        Frame::new()
            .fill(Color32::from_rgb(46, 32, 12))
            .stroke(Stroke::new(1.0_f32, ACCENT_AMBER))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    led_dot(ui, true, ACCENT_AMBER, 4.0);
                    ui.label(
                        RichText::new(format!("AUDITIONING LIVE: {label}"))
                            .strong()
                            .size(11.5)
                            .color(ACCENT_AMBER),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Revert to Previous").clicked() {
                            if let Some((prev_model, prev_ir)) = self.audition_snapshot.take() {
                                actions.push(Tone3000Action::RevertAudition {
                                    prev_model,
                                    prev_ir,
                                });
                            }
                            self.auditioning_model_id = None;
                            self.auditioning_label = None;
                        }
                    });
                });
            });
    }

    fn render_sign_in_prompt(&self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(48.0);
            ui.label(
                RichText::new("Connect to TONE3000")
                    .strong()
                    .size(18.0)
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Search thousands of community Neural Amp Modeler (.nam) captures and Cabinet IRs (.wav),\naudition them live through your guitar rig, and save favorites permanently to your local library.",
                )
                .size(12.0)
                .color(TEXT_SECONDARY),
            );
            ui.add_space(16.0);

            if let Some(ref err) = self.auth_error {
                ui.label(RichText::new(err).size(11.5).color(ACCENT_RED));
                ui.add_space(10.0);
            }

            if self.auth_in_progress {
                ui.spinner();
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Complete sign-in in your browser...")
                        .size(12.0)
                        .color(ACCENT_AMBER),
                );
                ui.add_space(8.0);
                if ui.button("Cancel Sign-In").clicked() {
                    self.controller.cancel_sign_in();
                }
            } else {
                let can_sign_in = self.config.has_key();
                let btn = egui::Button::new(
                    RichText::new("Sign In with TONE3000 (OAuth PKCE)")
                        .strong()
                        .size(13.0)
                        .color(BG_CANVAS),
                )
                .fill(if can_sign_in {
                    ACCENT_CYAN
                } else {
                    Color32::from_rgb(70, 80, 95)
                })
                .min_size(Vec2::new(260.0, 34.0));
                if ui.add_enabled(can_sign_in, btn).clicked() {
                    self.controller.update_config(self.config.clone());
                    self.controller.sign_in();
                }
                if !can_sign_in {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Enter your t3k_pub_... publishable key above to enable sign-in.")
                            .size(11.0)
                            .color(TEXT_MUTED),
                    );
                }
            }
        });
    }

    fn render_filter_bar(&mut self, ui: &mut Ui) {
        if self.tab == T3kTab::Trending || self.tab == T3kTab::Latest {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if self.tab == T3kTab::Trending {
                        "Top 10 trending tones on TONE3000"
                    } else {
                        "10 most recently published tones on TONE3000"
                    })
                    .size(11.5)
                    .color(TEXT_SECONDARY),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Refresh").clicked() {
                        self.trigger_current_feed();
                    }
                });
            });
            return;
        }

        if self.tab == T3kTab::Favorites || self.tab == T3kTab::Downloaded {
            ui.horizontal(|ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.library_query)
                        .hint_text(if self.tab == T3kTab::Favorites {
                            "Filter your favorited tones..."
                        } else {
                            "Filter your downloaded tones..."
                        })
                        .desired_width(280.0),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if enter || ui.button("Filter").clicked() {
                    self.page = 1;
                    self.trigger_current_feed();
                }
            });
            return;
        }

        // Search tab controls
        let mut should_search = false;
        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.search.query)
                    .hint_text("Search amps, cabs, pedals (e.g. 5150, plexi, mesa v30, twin)...")
                    .desired_width(300.0),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                should_search = true;
            }
            if ui.button("Search").clicked() {
                should_search = true;
            }

            ui.separator();
            for (fmt, lbl) in [
                (T3kFormatFilter::Nam, "NAM"),
                (T3kFormatFilter::Ir, "CAB IR"),
            ] {
                let sel = self.search.format == fmt;
                let b = egui::Button::new(RichText::new(lbl).strong().size(10.5).color(if sel {
                    BG_CANVAS
                } else {
                    TEXT_PRIMARY
                }))
                .fill(if sel { ACCENT_AMBER } else { BG_ELEVATED });
                if ui.add(b).clicked() && !sel {
                    self.search.format = fmt;
                    should_search = true;
                }
            }

            ui.separator();
            egui::ComboBox::from_id_salt("t3k_sort")
                .selected_text(self.search.sort.label())
                .width(105.0)
                .show_ui(ui, |ui| {
                    for sort in [
                        T3kSort::Trending,
                        T3kSort::BestMatch,
                        T3kSort::MostDownloaded,
                        T3kSort::Newest,
                    ] {
                        if ui
                            .selectable_value(&mut self.search.sort, sort, sort.label())
                            .changed()
                        {
                            should_search = true;
                        }
                    }
                });
        });

        if self.search.format == T3kFormatFilter::Nam {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Gear:").size(10.5).color(TEXT_MUTED));
                for gear in [
                    T3kGearFilter::All,
                    T3kGearFilter::Amp,
                    T3kGearFilter::AmpCab,
                    T3kGearFilter::Pedal,
                    T3kGearFilter::Outboard,
                ] {
                    let sel = self.search.gear == gear;
                    if ui.selectable_label(sel, gear.label()).clicked() && !sel {
                        self.search.gear = gear;
                        should_search = true;
                    }
                }
                ui.separator();
                if ui
                    .checkbox(&mut self.search.a2_only, "NAM A2 Only")
                    .changed()
                {
                    should_search = true;
                }
            });
        }

        if should_search {
            self.search.page = 1;
            self.page = 1;
            self.trigger_current_feed();
        }
    }

    fn render_two_pane_browser(
        &mut self,
        ui: &mut Ui,
        active_model: Option<&PathBuf>,
        active_ir: Option<&PathBuf>,
    ) {
        if let Some(ref err) = self.feed_error.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(err).size(11.0).color(ACCENT_RED));
                if self.search_forbidden
                    && ui
                        .button(
                            RichText::new("Browse Full Catalog in Browser (Free)")
                                .strong()
                                .color(ACCENT_CYAN),
                        )
                        .clicked()
                {
                    self.controller.select_tone_in_browser(self.search.format);
                }
            });
            ui.add_space(4.0);
        }

        // Fixed layout geometry derived once from current window rect so child scroll areas
        // can never feed back and infinitely grow the egui::Window.
        let avail = ui.available_size();
        let left_w = (avail.x * 0.42).clamp(240.0, 380.0);
        let right_w = (avail.x - left_w - 20.0).max(240.0);
        let pane_h = (avail.y - 8.0).clamp(180.0, 760.0);

        ui.horizontal_top(|ui| {
            // Left pane: Search results
            ui.vertical(|ui| {
                ui.set_width(left_w);
                ui.set_max_height(pane_h);
                self.render_results_list(ui, left_w, (pane_h - 32.0).max(120.0));
                self.render_pagination(ui);
            });

            ui.separator();

            // Right pane: Selected tone details & models (Audition + Save)
            ui.vertical(|ui| {
                ui.set_width(right_w);
                ui.set_max_height(pane_h);
                self.render_tone_detail(ui, right_w, pane_h, active_model, active_ir);
            });
        });
    }

    fn render_results_list(&mut self, ui: &mut Ui, left_w: f32, height: f32) {
        if self.loading_feed {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Loading from TONE3000...").color(TEXT_SECONDARY));
            });
            return;
        }
        if self.tones.is_empty() {
            ui.label(
                RichText::new("No tones found. Try another search query or filter.")
                    .size(11.5)
                    .color(TEXT_MUTED),
            );
            return;
        }

        let card_w = (left_w - 18.0).max(180.0);
        let mut clicked_tone: Option<(u64, bool)> = None;
        ScrollArea::vertical()
            .id_salt("t3k_results_scroll")
            .max_height(height)
            .max_width(left_w)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for tone in &self.tones {
                    let selected = self.selected_tone_id == Some(tone.id);
                    let fill = if selected {
                        Color32::from_rgb(28, 40, 56)
                    } else {
                        BG_ELEVATED
                    };
                    let stroke =
                        Stroke::new(1.0_f32, if selected { ACCENT_CYAN } else { BORDER_DIM });
                    let resp = Frame::new()
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_width(card_w - 16.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(&tone.title)
                                        .strong()
                                        .size(12.0)
                                        .color(TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(format!("[{}]", tone.gear_badge()))
                                        .monospace()
                                        .size(9.5)
                                        .color(if tone.is_ir() {
                                            Color32::from_rgb(129, 140, 248)
                                        } else {
                                            ACCENT_AMBER
                                        }),
                                );
                            });
                            ui.label(
                                RichText::new(format!(
                                    "@{} · {} dl · {} fav",
                                    tone.user.username, tone.downloads_count, tone.favorites_count
                                ))
                                .monospace()
                                .size(10.0)
                                .color(TEXT_MUTED),
                            );
                        })
                        .response
                        .interact(egui::Sense::click());
                    if resp.clicked() {
                        clicked_tone = Some((tone.id, tone.a2_models_count > 0));
                    }
                    ui.add_space(4.0);
                }
            });

        if let Some((id, include_a2)) = clicked_tone {
            self.select_tone(id, include_a2);
        }
    }

    fn render_pagination(&mut self, ui: &mut Ui) {
        if self.tab == T3kTab::Trending || self.tab == T3kTab::Latest {
            return;
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    self.page > 1 && !self.loading_feed,
                    egui::Button::new("Prev"),
                )
                .clicked()
            {
                self.page = self.page.saturating_sub(1).max(1);
                self.search.page = self.page;
                self.trigger_current_feed();
            }
            ui.label(
                RichText::new(format!(
                    "Page {} / {} ({} tones)",
                    self.page, self.total_pages, self.total
                ))
                .monospace()
                .size(10.5)
                .color(TEXT_MUTED),
            );
            if ui
                .add_enabled(
                    self.page < self.total_pages && !self.loading_feed,
                    egui::Button::new("Next"),
                )
                .clicked()
            {
                self.page = self.page.saturating_add(1);
                self.search.page = self.page;
                self.trigger_current_feed();
            }
        });
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Renders selected tone metadata, favorite toggle, and per-model Audition + Save rows"
    )]
    fn render_tone_detail(
        &mut self,
        ui: &mut Ui,
        right_w: f32,
        pane_h: f32,
        active_model: Option<&PathBuf>,
        active_ir: Option<&PathBuf>,
    ) {
        let Some(tone_id) = self.selected_tone_id else {
            ui.label(
                RichText::new("Select a tone on the left to inspect, audition, or save models.")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
            return;
        };
        let Some(tone) = self.tones.iter().find(|t| t.id == tone_id).cloned() else {
            return;
        };

        ui.horizontal(|ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(&tone.title)
                        .strong()
                        .size(15.0)
                        .color(TEXT_PRIMARY),
                )
                .wrap(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let fav_lbl = if tone.is_favorite {
                    "★ Saved Fav"
                } else {
                    "☆ Favorite"
                };
                if ui.button(fav_lbl).clicked() {
                    self.controller.toggle_favorite(tone.id, !tone.is_favorite);
                }
            });
        });

        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "by {} (@{})",
                    tone.user.label(),
                    tone.user.username
                ))
                .size(11.0)
                .color(ACCENT_CYAN),
            );
            if !tone.license.is_empty() {
                ui.label(
                    RichText::new(format!("· {}", tone.license.to_uppercase()))
                        .monospace()
                        .size(10.0)
                        .color(TEXT_MUTED),
                );
            }
            if tone.gear == "amp-cab" || tone.gear == "full-rig" {
                ui.label(
                    RichText::new("· Full Rig (includes cab)")
                        .size(10.5)
                        .color(ACCENT_AMBER),
                );
            }
        });

        if let Some(ref desc) = tone.description
            && !desc.trim().is_empty()
        {
            ui.add_space(4.0);
            let preview: String = desc.trim().chars().take(240).collect();
            ui.add(
                egui::Label::new(RichText::new(preview).size(11.0).color(TEXT_SECONDARY)).wrap(),
            );
        }

        if !tone.makes.is_empty() || !tone.tags.is_empty() {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for m in tone.makes.iter().take(4) {
                    ui.label(
                        RichText::new(format!("[{m}]"))
                            .monospace()
                            .size(10.0)
                            .color(ACCENT_AMBER),
                    );
                }
                for tag in tone.tags.iter().take(6) {
                    ui.label(
                        RichText::new(format!("#{tag}"))
                            .size(10.0)
                            .color(TEXT_MUTED),
                    );
                }
            });
        }

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);

        ui.label(
            RichText::new(if tone.is_ir() {
                "IMPULSE RESPONSES"
            } else {
                "MODELS (PLAY LIVE TO AUDITION)"
            })
            .strong()
            .size(11.0)
            .color(TEXT_SECONDARY),
        );
        ui.add_space(4.0);

        if let Some(ref err) = self.models_error {
            ui.label(RichText::new(err).size(11.0).color(ACCENT_RED));
            ui.add_space(4.0);
        }

        if self.loading_models_for == Some(tone.id) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Loading models...").color(TEXT_SECONDARY));
            });
            return;
        }

        let Some(models) = self.models_cache.get(&tone.id).cloned() else {
            return;
        };
        if models.is_empty() {
            ui.label(
                RichText::new("No downloadable models found for this tone.")
                    .size(11.5)
                    .color(TEXT_MUTED),
            );
            return;
        }

        let row_w = (right_w - 24.0).max(200.0);
        ScrollArea::vertical()
            .id_salt("t3k_models_scroll")
            .max_height((pane_h * 0.55).max(140.0))
            .max_width(right_w)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for model in &models {
                    let is_busy = self.busy_model.is_some_and(|(id, _)| id == model.id);
                    let is_auditioning = self.auditioning_model_id == Some(model.id);
                    let already_saved = is_model_saved_locally(&tone, model);

                    Frame::new()
                        .fill(BG_ELEVATED)
                        .stroke(Stroke::new(
                            1.0_f32,
                            if is_auditioning {
                                ACCENT_AMBER
                            } else {
                                BORDER_DIM
                            },
                        ))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_width(row_w - 20.0);
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(&model.name)
                                            .strong()
                                            .size(12.0)
                                            .color(TEXT_PRIMARY),
                                    );
                                    let mut meta = Vec::new();
                                    if !model.size.is_empty() {
                                        meta.push(model.size.to_uppercase());
                                    }
                                    if let Some(ref arch) = model.architecture_version {
                                        meta.push(format!("A{arch}"));
                                    }
                                    if !meta.is_empty() {
                                        ui.label(
                                            RichText::new(meta.join(" · "))
                                                .monospace()
                                                .size(9.5)
                                                .color(TEXT_MUTED),
                                        );
                                    }
                                });

                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let save_btn = egui::Button::new(
                                        RichText::new(if already_saved {
                                            "Saved ✓"
                                        } else {
                                            "Save"
                                        })
                                        .strong()
                                        .size(11.0)
                                        .color(
                                            if already_saved {
                                                ACCENT_GREEN
                                            } else {
                                                TEXT_PRIMARY
                                            },
                                        ),
                                    )
                                    .fill(if already_saved {
                                        Color32::from_rgb(18, 48, 32)
                                    } else {
                                        Color32::from_rgb(36, 42, 54)
                                    });
                                    if ui.add_enabled(!is_busy, save_btn).clicked() {
                                        self.busy_model =
                                            Some((model.id, DownloadPurpose::SaveLocal));
                                        self.controller.download_model(
                                            tone.clone(),
                                            model.clone(),
                                            DownloadPurpose::SaveLocal,
                                        );
                                    }

                                    let aud_lbl = if is_busy {
                                        "Loading..."
                                    } else if is_auditioning {
                                        "Auditioning"
                                    } else {
                                        "Audition"
                                    };
                                    let aud_btn = egui::Button::new(
                                        RichText::new(aud_lbl).strong().size(11.0).color(
                                            if is_auditioning {
                                                BG_CANVAS
                                            } else {
                                                TEXT_PRIMARY
                                            },
                                        ),
                                    )
                                    .fill(if is_auditioning {
                                        ACCENT_AMBER
                                    } else {
                                        Color32::from_rgb(24, 52, 72)
                                    });
                                    if ui.add_enabled(!is_busy, aud_btn).clicked() {
                                        if self.audition_snapshot.is_none() {
                                            self.audition_snapshot =
                                                Some((active_model.cloned(), active_ir.cloned()));
                                        }
                                        self.busy_model =
                                            Some((model.id, DownloadPurpose::Audition));
                                        self.controller.download_model(
                                            tone.clone(),
                                            model.clone(),
                                            DownloadPurpose::Audition,
                                        );
                                    }
                                });
                            });
                        });
                    ui.add_space(5.0);
                }
            });
    }

    fn render_saved_local_tab(
        ui: &mut Ui,
        active_model: Option<&PathBuf>,
        active_ir: Option<&PathBuf>,
        saved_models: &[DiscoveredAsset],
        saved_irs: &[DiscoveredAsset],
        actions: &mut Vec<Tone3000Action>,
    ) {
        ui.label(
            RichText::new(
                "Locally saved TONE3000 captures & IRs (available offline in Amp & Cab selectors):",
            )
            .size(11.5)
            .color(TEXT_SECONDARY),
        );
        ui.add_space(8.0);

        if saved_models.is_empty() && saved_irs.is_empty() {
            ui.label(
                RichText::new(
                    "No captures saved locally yet. Search TONE3000, click Audition to test live, then click Save.",
                )
                .size(12.0)
                .color(TEXT_MUTED),
            );
            return;
        }

        ScrollArea::vertical()
            .id_salt("t3k_saved_local_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if !saved_models.is_empty() {
                    ui.label(
                        RichText::new("SAVED NAM MODELS")
                            .strong()
                            .size(11.0)
                            .color(ACCENT_AMBER),
                    );
                    ui.add_space(4.0);
                    for asset in saved_models {
                        let is_active = active_model == Some(&asset.path);
                        ui.horizontal(|ui| {
                            led_dot(ui, is_active, ACCENT_GREEN, 3.5);
                            ui.label(RichText::new(&asset.label).size(12.0).color(TEXT_PRIMARY));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .button(if is_active { "Active" } else { "Load" })
                                    .clicked()
                                {
                                    actions.push(Tone3000Action::LoadSavedAsset {
                                        path: asset.path.clone(),
                                        is_ir: false,
                                    });
                                }
                            });
                        });
                    }
                    ui.add_space(10.0);
                }

                if !saved_irs.is_empty() {
                    ui.label(
                        RichText::new("SAVED CABINET IRs")
                            .strong()
                            .size(11.0)
                            .color(Color32::from_rgb(129, 140, 248)),
                    );
                    ui.add_space(4.0);
                    for asset in saved_irs {
                        let is_active = active_ir == Some(&asset.path);
                        ui.horizontal(|ui| {
                            led_dot(ui, is_active, ACCENT_GREEN, 3.5);
                            ui.label(RichText::new(&asset.label).size(12.0).color(TEXT_PRIMARY));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .button(if is_active { "Active" } else { "Load" })
                                    .clicked()
                                {
                                    actions.push(Tone3000Action::LoadSavedAsset {
                                        path: asset.path.clone(),
                                        is_ir: true,
                                    });
                                }
                            });
                        });
                    }
                }
            });
    }
}
