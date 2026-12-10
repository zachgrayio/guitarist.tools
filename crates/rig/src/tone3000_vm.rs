//! Shared headless view-model (`Tone3000State`) for the TONE3000 library browser,
//! OAuth 2.0 PKCE session, live auditioning, and local saving.
//!
//! Shared across both `egui` and `ratatui` frontends via `Arc<Mutex<Tone3000State>>` so
//! signing in, searching, auditioning, reverting, or saving locally in either UI stays
//! live-synchronized on the single `RigSession`.

use std::collections::HashMap;
use std::path::PathBuf;

use rig_session::{DiscoveredAsset, RigSession, Tone3000AssetRef, discover_user_library_assets};

use crate::tone3000::{
    DownloadPurpose, T3kConfig, T3kController, T3kEvent, T3kFeedRequest, T3kFormatFilter,
    T3kGearFilter, T3kModel, T3kSearchParams, T3kSort, T3kTone, T3kUser, load_saved_config,
    load_saved_tokens, user_library_dirs,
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
    pub const ALL: [Self; 6] = [
        Self::Search,
        Self::Trending,
        Self::Latest,
        Self::Favorites,
        Self::Downloaded,
        Self::SavedLocal,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::Search => 0,
            Self::Trending => 1,
            Self::Latest => 2,
            Self::Favorites => 3,
            Self::Downloaded => 4,
            Self::SavedLocal => 5,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Search => "Search",
            Self::Trending => "Trending",
            Self::Latest => "Latest",
            Self::Favorites => "Favorites",
            Self::Downloaded => "History",
            Self::SavedLocal => "Saved Local",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Search => Self::Trending,
            Self::Trending => Self::Latest,
            Self::Latest => Self::Favorites,
            Self::Favorites => Self::Downloaded,
            Self::Downloaded => Self::SavedLocal,
            Self::SavedLocal => Self::Search,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::Search => Self::SavedLocal,
            Self::Trending => Self::Search,
            Self::Latest => Self::Trending,
            Self::Favorites => Self::Latest,
            Self::Downloaded => Self::Favorites,
            Self::SavedLocal => Self::Downloaded,
        }
    }
}

/// Actions emitted by `Tone3000State` and applied to `RigSession`.
pub enum Tone3000Action {
    AuditionModel {
        path: PathBuf,
        label: String,
        is_full_rig: bool,
        asset_ref: Tone3000AssetRef,
    },
    AuditionIr {
        path: PathBuf,
        label: String,
        asset_ref: Tone3000AssetRef,
    },
    RevertAudition {
        prev_model: Option<PathBuf>,
        prev_ir: Option<PathBuf>,
    },
    SavedToLibrary {
        path: PathBuf,
        label: String,
        is_ir: bool,
        asset_ref: Tone3000AssetRef,
    },
    LoadSavedAsset {
        path: PathBuf,
        is_ir: bool,
    },
    Toast(String),
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Headless browser state tracks independent modal, auth, loading, and settings flags"
)]
pub struct Tone3000State {
    pub open_gui: bool,
    pub controller: T3kController,
    pub config: T3kConfig,
    pub show_settings: bool,

    pub user: Option<T3kUser>,
    pub auth_in_progress: bool,
    pub auth_error: Option<String>,

    pub tab: T3kTab,
    pub search: T3kSearchParams,
    pub library_query: String,
    pub tones: Vec<T3kTone>,
    pub page: u32,
    pub total_pages: u32,
    pub total: u64,
    pub loading_feed: bool,
    pub feed_error: Option<String>,
    pub search_forbidden: bool,
    pub has_loaded_initial: bool,

    pub selected_tone_id: Option<u64>,
    pub models_cache: HashMap<u64, Vec<T3kModel>>,
    pub loading_models_for: Option<u64>,
    pub models_error: Option<String>,

    pub busy_model: Option<(u64, DownloadPurpose)>,
    pub auditioning_model_id: Option<u64>,
    pub auditioning_label: Option<String>,
    pub audition_snapshot: Option<(Option<PathBuf>, Option<PathBuf>)>,

    pub saved_models: Vec<DiscoveredAsset>,
    pub saved_irs: Vec<DiscoveredAsset>,
}

impl Default for Tone3000State {
    fn default() -> Self {
        Self::new()
    }
}

impl Tone3000State {
    pub fn new() -> Self {
        let config = load_saved_config();
        let tokens = load_saved_tokens();
        let has_tokens = tokens.is_some();
        let show_settings = !config.has_key();
        let controller = T3kController::new(config.clone(), tokens);
        if has_tokens {
            controller.fetch_me();
        }
        let (models_dir, irs_dir) = user_library_dirs();
        let (saved_models, saved_irs) = discover_user_library_assets(&models_dir, &irs_dir);
        Self {
            open_gui: false,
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
            saved_models,
            saved_irs,
        }
    }

    pub fn refresh_user_library(&mut self) {
        let (models_dir, irs_dir) = user_library_dirs();
        let (saved_models, saved_irs) = discover_user_library_assets(&models_dir, &irs_dir);
        self.saved_models = saved_models;
        self.saved_irs = saved_irs;
    }

    pub fn prepare_for_format(&mut self, format: T3kFormatFilter) {
        self.tab = T3kTab::Search;
        let changed = self.search.format != format;
        self.search.format = format;
        self.search.page = 1;
        if self.user.is_some() && (changed || !self.has_loaded_initial) {
            self.trigger_current_feed();
        }
    }

    pub fn open_for_format_gui(&mut self, format: T3kFormatFilter) {
        self.open_gui = true;
        self.prepare_for_format(format);
    }

    /// Polls background network/OAuth events and applies any resulting rig actions to `session`.
    pub fn poll_and_apply(&mut self, session: &mut RigSession) {
        let actions = self.poll();
        self.apply_actions(actions, session);
    }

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
                    if !self.has_loaded_initial {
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
                    asset_ref,
                } => {
                    if self.busy_model.is_some_and(|(id, _)| id == model_id) {
                        self.busy_model = None;
                    }
                    match purpose {
                        DownloadPurpose::Audition => {
                            self.auditioning_model_id = Some(model_id);
                            self.auditioning_label = Some(title.clone());
                            if is_ir {
                                actions.push(Tone3000Action::AuditionIr {
                                    path,
                                    label: title,
                                    asset_ref,
                                });
                            } else {
                                actions.push(Tone3000Action::AuditionModel {
                                    path,
                                    label: title,
                                    is_full_rig,
                                    asset_ref,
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
                                asset_ref,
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

    pub fn apply_actions(&mut self, actions: Vec<Tone3000Action>, session: &mut RigSession) {
        for action in actions {
            match action {
                Tone3000Action::AuditionModel {
                    path,
                    label,
                    is_full_rig,
                    asset_ref,
                } => {
                    session.register_tone3000_asset(&path, asset_ref);
                    session.controller.load_model(Some(path));
                    if is_full_rig && session.params.cab_enabled {
                        session.params.cab_enabled = false;
                        session.params_dirty = true;
                    }
                    session.set_toast(format!("Auditioning: {label}"));
                }
                Tone3000Action::AuditionIr {
                    path,
                    label,
                    asset_ref,
                } => {
                    session.register_tone3000_asset(&path, asset_ref);
                    if !session.params.cab_enabled {
                        session.params.cab_enabled = true;
                        session.params_dirty = true;
                    }
                    session.controller.load_ir(Some(path));
                    session.set_toast(format!("Auditioning IR: {label}"));
                }
                Tone3000Action::RevertAudition {
                    prev_model,
                    prev_ir,
                } => {
                    session.controller.load_model(prev_model);
                    session.controller.load_ir(prev_ir);
                    session.set_toast("Reverted to previous Amp/Cab");
                }
                Tone3000Action::SavedToLibrary {
                    path,
                    label,
                    is_ir,
                    asset_ref,
                } => {
                    session.register_tone3000_asset(&path, asset_ref);
                    self.refresh_user_library();
                    if is_ir {
                        if !session.params.cab_enabled {
                            session.params.cab_enabled = true;
                            session.params_dirty = true;
                        }
                        session.controller.load_ir(Some(path));
                    } else {
                        session.controller.load_model(Some(path));
                    }
                    session.set_toast(format!("Saved locally: {label}"));
                }
                Tone3000Action::LoadSavedAsset { path, is_ir } => {
                    if is_ir {
                        session.controller.load_ir(Some(path));
                    } else {
                        session.controller.load_model(Some(path));
                    }
                }
                Tone3000Action::Toast(msg) => session.set_toast(msg),
            }
        }
    }

    pub fn trigger_current_feed(&mut self) {
        if self.tab == T3kTab::SavedLocal {
            self.refresh_user_library();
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

    pub fn select_tone(&mut self, tone_id: u64, include_a2: bool) {
        self.selected_tone_id = Some(tone_id);
        self.models_error = None;
        if !self.models_cache.contains_key(&tone_id) {
            self.loading_models_for = Some(tone_id);
            self.controller.fetch_models(tone_id, include_a2);
        }
    }

    pub fn start_audition(&mut self, tone: &T3kTone, model: &T3kModel, session: &RigSession) {
        if self.busy_model.is_some() {
            return;
        }
        if self.audition_snapshot.is_none() {
            self.audition_snapshot = Some((
                session.active_model_path.clone(),
                session.active_ir_path.clone(),
            ));
        }
        self.busy_model = Some((model.id, DownloadPurpose::Audition));
        self.controller
            .download_model(tone.clone(), model.clone(), DownloadPurpose::Audition);
    }

    pub fn save_model_locally(&mut self, tone: &T3kTone, model: &T3kModel) {
        if self.busy_model.is_some() {
            return;
        }
        self.busy_model = Some((model.id, DownloadPurpose::SaveLocal));
        self.controller
            .download_model(tone.clone(), model.clone(), DownloadPurpose::SaveLocal);
    }

    pub fn revert_audition(&mut self, session: &mut RigSession) {
        self.auditioning_model_id = None;
        self.auditioning_label = None;
        if let Some((prev_model, prev_ir)) = self.audition_snapshot.take() {
            self.apply_actions(
                vec![Tone3000Action::RevertAudition {
                    prev_model,
                    prev_ir,
                }],
                session,
            );
        }
    }

    pub fn cycle_format_filter(&mut self) {
        let all = T3kFormatFilter::ALL;
        let idx = all
            .iter()
            .position(|&f| f == self.search.format)
            .unwrap_or(0);
        self.search.format = all[(idx + 1) % all.len()];
        self.search.page = 1;
        if self.user.is_some() && self.tab == T3kTab::Search {
            self.trigger_current_feed();
        }
    }

    pub fn cycle_gear_filter(&mut self) {
        let all = T3kGearFilter::ALL;
        let idx = all.iter().position(|&g| g == self.search.gear).unwrap_or(0);
        self.search.gear = all[(idx + 1) % all.len()];
        self.search.page = 1;
        if self.user.is_some() && self.tab == T3kTab::Search {
            self.trigger_current_feed();
        }
    }

    pub fn cycle_sort(&mut self) {
        let all = T3kSort::ALL;
        let idx = all.iter().position(|&s| s == self.search.sort).unwrap_or(0);
        self.search.sort = all[(idx + 1) % all.len()];
        self.search.page = 1;
        if self.user.is_some() && self.tab == T3kTab::Search {
            self.trigger_current_feed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t3k_tab_cycles_forward_and_backward() {
        assert_eq!(T3kTab::Search.next(), T3kTab::Trending);
        assert_eq!(T3kTab::SavedLocal.next(), T3kTab::Search);
        assert_eq!(T3kTab::Search.prev(), T3kTab::SavedLocal);
        for tab in T3kTab::ALL {
            assert_eq!(tab.next().prev(), tab);
        }
    }
}
