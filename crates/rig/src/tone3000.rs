//! TONE3000 API v1 client, OAuth 2.0 + PKCE loopback login, and background worker.
//!
//! Uses only the public OAuth publishable key (`t3k_pub_...` as `client_id`) with PKCE (`S256`) —
//! no client secret is ever needed or shipped in the desktop binary.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use crossbeam_channel::{Receiver, Sender, unbounded};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const T3K_API_ORIGIN: &str = "https://www.tone3000.com";
/// Public OAuth 2.0 `client_id` for guitarist.tools (safe to ship in desktop clients; no secret key).
pub const DEFAULT_PUBLISHABLE_KEY: &str = "t3k_pub_GEG4qamWMa7h0NwM8zLG_Q3qTlYyW1yr";
pub const DEFAULT_REDIRECT_URI: &str = "http://localhost:3001";
const OAUTH_TIMEOUT: Duration = Duration::from_secs(180);
const REFRESH_MARGIN_MS: u64 = 60_000;

/// Persistent TONE3000 client configuration (publishable key only — never a secret key).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct T3kConfig {
    pub publishable_key: String,
    pub redirect_uri: String,
}

impl Default for T3kConfig {
    fn default() -> Self {
        let env_key = std::env::var("T3K_PUBLISHABLE_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                option_env!("T3K_PUBLISHABLE_KEY")
                    .map(str::to_string)
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| DEFAULT_PUBLISHABLE_KEY.to_string());
        let env_redirect = std::env::var("T3K_REDIRECT_URI")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                option_env!("T3K_REDIRECT_URI")
                    .map(str::to_string)
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| DEFAULT_REDIRECT_URI.to_string());
        Self {
            publishable_key: env_key,
            redirect_uri: env_redirect,
        }
    }
}

impl T3kConfig {
    pub fn has_key(&self) -> bool {
        !self.publishable_key.trim().is_empty()
    }
}

/// Stored OAuth 2.0 tokens for the signed-in TONE3000 user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct T3kTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct T3kUser {
    #[serde(default, deserialize_with = "null_as_empty_string")]
    pub username: String,
    pub display_name: Option<String>,
}

fn null_as_empty_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn opt_string_or_num<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        _ => None,
    })
}

impl T3kUser {
    pub fn label(&self) -> &str {
        self.display_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.username)
    }
}

fn deserialize_named_items<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<Vec<serde_json::Value>>::deserialize(deserializer)?;
    let mut out = Vec::new();
    if let Some(items) = val {
        for item in items {
            match item {
                serde_json::Value::String(s) if !s.trim().is_empty() => out.push(s),
                serde_json::Value::Object(map) => {
                    if let Some(name) = map.get("name").and_then(serde_json::Value::as_str)
                        && !name.trim().is_empty()
                    {
                        out.push(name.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Deserialize)]
pub struct T3kTone {
    #[serde(default)]
    pub id: u64,
    #[serde(default, deserialize_with = "null_as_empty_string")]
    pub title: String,
    pub description: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty_string")]
    pub gear: String,
    #[serde(default, deserialize_with = "null_as_empty_string")]
    pub format: String,
    #[serde(default, deserialize_with = "null_as_empty_string")]
    pub license: String,
    #[serde(default)]
    pub user: T3kUser,
    #[serde(default, deserialize_with = "deserialize_named_items")]
    pub makes: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_named_items")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub a2_models_count: u64,
    #[serde(default)]
    pub downloads_count: u64,
    #[serde(default)]
    pub favorites_count: u64,
    #[serde(default)]
    pub is_favorite: bool,
}

impl T3kTone {
    pub fn is_ir(&self) -> bool {
        self.format.eq_ignore_ascii_case("ir") || self.gear.eq_ignore_ascii_case("cab")
    }

    pub fn gear_badge(&self) -> &str {
        match self.gear.as_str() {
            "amp" => "AMP",
            "amp-cab" | "full-rig" => "AMP+CAB",
            "pedal" => "PEDAL",
            "outboard" => "OUTBOARD",
            "cab" => "CAB IR",
            "space" => "SPACE",
            other => other,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct T3kModel {
    #[serde(default)]
    pub id: u64,
    #[serde(default, deserialize_with = "null_as_empty_string")]
    pub name: String,
    #[serde(default, deserialize_with = "null_as_empty_string")]
    pub size: String,
    #[serde(default, deserialize_with = "null_as_empty_string")]
    pub model_url: String,
    #[serde(default, deserialize_with = "opt_string_or_num")]
    pub architecture_version: Option<String>,
}

impl T3kModel {
    pub fn file_extension(&self, fallback_is_ir: bool) -> &'static str {
        let path_part = self.model_url.split('?').next().unwrap_or(&self.model_url);
        if let Some(ext) = Path::new(path_part).extension().and_then(|e| e.to_str()) {
            if ext.eq_ignore_ascii_case("wav") {
                return "wav";
            }
            if ext.eq_ignore_ascii_case("flac") {
                return "flac";
            }
            if ext.eq_ignore_ascii_case("nam") {
                return "nam";
            }
        }
        if fallback_is_ir { "wav" } else { "nam" }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct PaginatedResponse<T> {
    pub data: Vec<T>,
    #[serde(default = "default_one")]
    pub page: u32,
    #[serde(default = "default_one")]
    pub total_pages: u32,
    #[serde(default)]
    pub total: u64,
}

const fn default_one() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize)]
struct ToneFeed {
    data: Vec<T3kTone>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum T3kFormatFilter {
    Nam,
    Ir,
}

impl T3kFormatFilter {
    pub const ALL: [Self; 2] = [Self::Nam, Self::Ir];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Nam => "NAM",
            Self::Ir => "IR",
        }
    }

    pub const fn as_api_str(self) -> &'static str {
        match self {
            Self::Nam => "nam",
            Self::Ir => "ir",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum T3kGearFilter {
    All,
    Amp,
    AmpCab,
    Pedal,
    Outboard,
}

impl T3kGearFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Amp,
        Self::AmpCab,
        Self::Pedal,
        Self::Outboard,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Amp => "Amp",
            Self::AmpCab => "Amp+Cab",
            Self::Pedal => "Pedal",
            Self::Outboard => "Outboard",
        }
    }

    pub const fn as_api_str(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Amp => Some("amp"),
            Self::AmpCab => Some("amp-cab"),
            Self::Pedal => Some("pedal"),
            Self::Outboard => Some("outboard"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum T3kSort {
    Trending,
    BestMatch,
    MostDownloaded,
    Newest,
}

impl T3kSort {
    pub const ALL: [Self; 4] = [
        Self::Trending,
        Self::BestMatch,
        Self::MostDownloaded,
        Self::Newest,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Trending => "Trending",
            Self::BestMatch => "Best Match",
            Self::MostDownloaded => "Downloads",
            Self::Newest => "Newest",
        }
    }

    pub const fn as_api_str(self) -> &'static str {
        match self {
            Self::Trending => "trending",
            Self::BestMatch => "best-match",
            Self::MostDownloaded => "downloads-all-time",
            Self::Newest => "newest",
        }
    }
}

#[derive(Debug, Clone)]
pub struct T3kSearchParams {
    pub query: String,
    pub format: T3kFormatFilter,
    pub gear: T3kGearFilter,
    pub sort: T3kSort,
    pub a2_only: bool,
    pub page: u32,
    pub page_size: u32,
}

impl Default for T3kSearchParams {
    fn default() -> Self {
        Self {
            query: String::new(),
            format: T3kFormatFilter::Nam,
            gear: T3kGearFilter::All,
            sort: T3kSort::Trending,
            a2_only: false,
            page: 1,
            page_size: 20,
        }
    }
}

#[derive(Debug, Clone)]
pub enum T3kFeedRequest {
    Search(T3kSearchParams),
    Trending,
    Latest,
    Favorites { query: String, page: u32 },
    Downloaded { query: String, page: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadPurpose {
    Audition,
    SaveLocal,
}

pub enum T3kTask {
    UpdateConfig(T3kConfig),
    SignIn,
    SelectToneInBrowser {
        format: T3kFormatFilter,
    },
    SignOut,
    FetchMe,
    FetchFeed(T3kFeedRequest),
    FetchModels {
        tone_id: u64,
        include_a2: bool,
    },
    ToggleFavorite {
        tone_id: u64,
        favorite: bool,
    },
    DownloadModel {
        tone: Box<T3kTone>,
        model: Box<T3kModel>,
        purpose: DownloadPurpose,
    },
}

pub enum T3kEvent {
    AuthStarted,
    SignedIn {
        user: T3kUser,
    },
    ToneSelected {
        user: T3kUser,
        tone: Box<T3kTone>,
        models: Vec<T3kModel>,
    },
    SignedOut,
    AuthError(String),
    FeedLoaded {
        tones: Vec<T3kTone>,
        page: u32,
        total_pages: u32,
        total: u64,
    },
    FeedError {
        status: Option<u16>,
        message: String,
    },
    ModelsLoaded {
        tone_id: u64,
        models: Vec<T3kModel>,
    },
    ModelsError {
        tone_id: u64,
        error: String,
    },
    FavoriteUpdated {
        tone_id: u64,
        is_favorite: bool,
    },
    ModelReady {
        model_id: u64,
        title: String,
        is_ir: bool,
        is_full_rig: bool,
        path: PathBuf,
        purpose: DownloadPurpose,
        asset_ref: rig_session::Tone3000AssetRef,
    },
    DownloadError {
        model_id: u64,
        error: String,
    },
}

/// Persistent user library directory for saved TONE3000 `.nam` models and `.wav` IRs.
pub fn user_library_dirs() -> (PathBuf, PathBuf) {
    let base = app_data_root().join("library");
    (base.join("models"), base.join("irs"))
}

fn app_data_root() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("guitarist-tools")
}

fn t3k_state_dir() -> PathBuf {
    app_data_root().join("tone3000")
}

fn audition_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("guitarist-tools")
        .join("tone3000-audition")
}

pub fn load_saved_config() -> T3kConfig {
    let path = t3k_state_dir().join("config.json");
    let mut cfg = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<T3kConfig>(&s).ok())
        .unwrap_or_default();
    if let Ok(env_key) = std::env::var("T3K_PUBLISHABLE_KEY")
        && !env_key.trim().is_empty()
    {
        cfg.publishable_key = env_key.trim().to_string();
    } else if cfg.publishable_key.trim().is_empty() {
        cfg.publishable_key = option_env!("T3K_PUBLISHABLE_KEY")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_PUBLISHABLE_KEY)
            .to_string();
    }
    if let Ok(env_redirect) = std::env::var("T3K_REDIRECT_URI")
        && !env_redirect.trim().is_empty()
    {
        cfg.redirect_uri = env_redirect.trim().to_string();
    } else if cfg.redirect_uri.trim().is_empty() {
        cfg.redirect_uri = DEFAULT_REDIRECT_URI.to_string();
    }
    cfg
}

pub fn save_config(cfg: &T3kConfig) -> Result<(), String> {
    let dir = t3k_state_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create config dir: {e}"))?;
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Could not serialize config: {e}"))?;
    fs::write(dir.join("config.json"), json).map_err(|e| format!("Could not write config: {e}"))
}

pub fn load_saved_tokens() -> Option<T3kTokens> {
    let path = t3k_state_dir().join("tokens.json");
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<T3kTokens>(&s).ok())
}

fn save_tokens(tokens: &T3kTokens) -> Result<(), String> {
    let dir = t3k_state_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create token dir: {e}"))?;
    let json = serde_json::to_string_pretty(tokens)
        .map_err(|e| format!("Could not serialize tokens: {e}"))?;
    let path = dir.join("tokens.json");
    fs::write(&path, json).map_err(|e| format!("Could not write tokens: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn clear_saved_tokens() {
    let _ = fs::remove_file(t3k_state_dir().join("tokens.json"));
}

/// Computes the deterministic local library path for a saved TONE3000 model/IR.
pub fn saved_local_path(tone: &T3kTone, model: &T3kModel) -> PathBuf {
    let is_ir = tone.is_ir();
    let (models_dir, irs_dir) = user_library_dirs();
    let dir = if is_ir { irs_dir } else { models_dir };
    let ext = model.file_extension(is_ir);
    let stem = sanitize_filename(&format!("{}-{}", tone.title, model.name));
    dir.join(format!("{stem}-t3k{}.{ext}", model.id))
}

/// Checks if a given TONE3000 model has already been saved to the local user library.
pub fn is_model_saved_locally(tone: &T3kTone, model: &T3kModel) -> bool {
    saved_local_path(tone, model).is_file()
}

pub fn sanitize_filename(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(64));
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 56 {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "tone3000-model".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Non-blocking controller owned by the egui app.
pub struct T3kController {
    task_tx: Sender<T3kTask>,
    event_rx: Receiver<T3kEvent>,
    cancel_auth: Arc<AtomicBool>,
}

impl T3kController {
    pub fn new(initial_config: T3kConfig, initial_tokens: Option<T3kTokens>) -> Self {
        let (task_tx, task_rx) = unbounded::<T3kTask>();
        let (event_tx, event_rx) = unbounded::<T3kEvent>();
        let cancel_auth = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel_auth);

        thread::spawn(move || {
            worker_loop(
                initial_config,
                initial_tokens,
                &task_rx,
                &event_tx,
                &worker_cancel,
            );
        });

        Self {
            task_tx,
            event_rx,
            cancel_auth,
        }
    }

    pub fn update_config(&self, cfg: T3kConfig) {
        let _ = self.task_tx.send(T3kTask::UpdateConfig(cfg));
    }

    pub fn sign_in(&self) {
        self.cancel_auth.store(false, Ordering::SeqCst);
        let _ = self.task_tx.send(T3kTask::SignIn);
    }

    /// Opens TONE3000's native `select_tone` catalog in the browser (works on all free API keys)
    /// and returns the selected tone + its models straight to the app for live audition & saving.
    pub fn select_tone_in_browser(&self, format: T3kFormatFilter) {
        self.cancel_auth.store(false, Ordering::SeqCst);
        let _ = self.task_tx.send(T3kTask::SelectToneInBrowser { format });
    }

    pub fn cancel_sign_in(&self) {
        self.cancel_auth.store(true, Ordering::SeqCst);
    }

    pub fn sign_out(&self) {
        self.cancel_auth.store(true, Ordering::SeqCst);
        let _ = self.task_tx.send(T3kTask::SignOut);
    }

    pub fn fetch_me(&self) {
        let _ = self.task_tx.send(T3kTask::FetchMe);
    }

    pub fn fetch_feed(&self, req: T3kFeedRequest) {
        let _ = self.task_tx.send(T3kTask::FetchFeed(req));
    }

    pub fn fetch_models(&self, tone_id: u64, include_a2: bool) {
        let _ = self.task_tx.send(T3kTask::FetchModels {
            tone_id,
            include_a2,
        });
    }

    pub fn toggle_favorite(&self, tone_id: u64, favorite: bool) {
        let _ = self
            .task_tx
            .send(T3kTask::ToggleFavorite { tone_id, favorite });
    }

    pub fn download_model(&self, tone: T3kTone, model: T3kModel, purpose: DownloadPurpose) {
        let _ = self.task_tx.send(T3kTask::DownloadModel {
            tone: Box::new(tone),
            model: Box::new(model),
            purpose,
        });
    }

    pub fn drain_events(&self) -> Vec<T3kEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

struct WorkerState {
    agent: ureq::Agent,
    config: T3kConfig,
    tokens: Option<T3kTokens>,
}

impl WorkerState {
    fn new(config: T3kConfig, tokens: Option<T3kTokens>) -> Self {
        let http_cfg = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build();
        Self {
            agent: ureq::Agent::new_with_config(http_cfg),
            config,
            tokens,
        }
    }

    fn ensure_access_token(&mut self) -> Result<String, String> {
        let Some(ref tokens) = self.tokens else {
            return Err("Not signed in to TONE3000.".to_string());
        };
        if now_ms().saturating_add(REFRESH_MARGIN_MS) < tokens.expires_at_ms {
            return Ok(tokens.access_token.clone());
        }
        let refresh = tokens.refresh_token.clone();
        self.refresh_session(&refresh)
    }

    fn refresh_session(&mut self, refresh_token: &str) -> Result<String, String> {
        let key = self.config.publishable_key.trim().to_string();
        if key.is_empty() {
            return Err("Missing TONE3000 publishable key.".to_string());
        }
        let url = format!("{T3K_API_ORIGIN}/api/v1/oauth/token");
        let resp = self
            .agent
            .post(&url)
            .send_form([
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", key.as_str()),
            ])
            .map_err(|e| format!("Token refresh network error: {e}"))?;

        let status = resp.status().as_u16();
        if status == 400 || status == 401 {
            self.tokens = None;
            clear_saved_tokens();
            return Err("TONE3000 session expired. Please sign in again.".to_string());
        }
        if !(200..300).contains(&status) {
            return Err(format!("Token refresh failed (HTTP {status})."));
        }
        let body: TokenResponse = resp
            .into_body()
            .read_json()
            .map_err(|e| format!("Invalid token refresh JSON: {e}"))?;
        let next = T3kTokens {
            access_token: body.access_token.clone(),
            refresh_token: body.refresh_token,
            expires_at_ms: now_ms().saturating_add(body.expires_in.saturating_mul(1000)),
        };
        let _ = save_tokens(&next);
        self.tokens = Some(next);
        Ok(body.access_token)
    }

    fn authed_get_bytes(&mut self, url_or_path: &str) -> Result<Vec<u8>, (Option<u16>, String)> {
        let full_url = resolve_api_url(url_or_path);
        let token = self.ensure_access_token().map_err(|e| (None, e))?;
        let mut resp = self
            .agent
            .get(&full_url)
            .header("Authorization", &format!("Bearer {token}"))
            .call()
            .map_err(|e| (None, format!("Request failed: {e}")))?;

        if resp.status().as_u16() == 401
            && let Some(refresh) = self.tokens.as_ref().map(|t| t.refresh_token.clone())
        {
            let retry_token = self.refresh_session(&refresh).map_err(|e| (Some(401), e))?;
            resp = self
                .agent
                .get(&full_url)
                .header("Authorization", &format!("Bearer {retry_token}"))
                .call()
                .map_err(|e| (None, format!("Request retry failed: {e}")))?;
        }

        let status = resp.status().as_u16();
        let bytes = resp
            .into_body()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| (Some(status), format!("Failed reading response body: {e}")))?;

        if status == 429 {
            return Err((
                Some(429),
                "TONE3000 rate limit reached — wait a moment and try again.".to_string(),
            ));
        }
        if !(200..300).contains(&status) {
            let detail = String::from_utf8_lossy(&bytes);
            let snippet: String = detail.trim().chars().take(180).collect();
            let msg = if snippet.is_empty() {
                format!("TONE3000 returned HTTP {status}.")
            } else {
                format!("TONE3000 HTTP {status}: {snippet}")
            };
            return Err((Some(status), msg));
        }
        Ok(bytes)
    }

    fn authed_get_json<T: for<'de> Deserialize<'de>>(
        &mut self,
        path: &str,
    ) -> Result<T, (Option<u16>, String)> {
        let bytes = self.authed_get_bytes(path)?;
        serde_json::from_slice(&bytes)
            .map_err(|e| (None, format!("Failed parsing TONE3000 response: {e}")))
    }

    fn set_favorite(&mut self, tone_id: u64, favorite: bool) -> Result<bool, String> {
        let url = format!("{T3K_API_ORIGIN}/api/v1/tones/{tone_id}/favorite");
        let token = self.ensure_access_token()?;
        let resp = if favorite {
            self.agent
                .put(&url)
                .header("Authorization", &format!("Bearer {token}"))
                .send_empty()
        } else {
            self.agent
                .delete(&url)
                .header("Authorization", &format!("Bearer {token}"))
                .call()
        }
        .map_err(|e| format!("Favorite request failed: {e}"))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(format!("Favorite update failed (HTTP {status})."));
        }
        Ok(favorite)
    }
}

type HttpError = (Option<u16>, String);
type FeedResult = Result<(Vec<T3kTone>, u32, u32, u64), HttpError>;

#[expect(
    clippy::too_many_lines,
    reason = "Background worker event loop dispatching all TONE3000 OAuth, feed, model, favorite, and download tasks"
)]
fn worker_loop(
    initial_config: T3kConfig,
    initial_tokens: Option<T3kTokens>,
    task_rx: &Receiver<T3kTask>,
    event_tx: &Sender<T3kEvent>,
    cancel_auth: &Arc<AtomicBool>,
) {
    let mut state = WorkerState::new(initial_config, initial_tokens);

    while let Ok(task) = task_rx.recv() {
        match task {
            T3kTask::UpdateConfig(cfg) => {
                let _ = save_config(&cfg);
                state.config = cfg;
            }
            T3kTask::SignOut => {
                state.tokens = None;
                clear_saved_tokens();
                let _ = event_tx.send(T3kEvent::SignedOut);
            }
            T3kTask::SignIn => {
                let _ = event_tx.send(T3kEvent::AuthStarted);
                match run_oauth_flow(&mut state, cancel_auth, &[]) {
                    Ok((user, _)) => {
                        let _ = event_tx.send(T3kEvent::SignedIn { user });
                    }
                    Err(err) => {
                        let _ = event_tx.send(T3kEvent::AuthError(err));
                    }
                }
            }
            T3kTask::SelectToneInBrowser { format } => {
                let _ = event_tx.send(T3kEvent::AuthStarted);
                let extra: Vec<(&str, String)> = vec![
                    ("prompt", "select_tone".to_string()),
                    ("format", format.as_api_str().to_string()),
                    ("preview", "true".to_string()),
                ];
                match run_oauth_flow(&mut state, cancel_auth, &extra) {
                    Ok((user, Some(tone_id_str))) => match tone_id_str.parse::<u64>() {
                        Ok(tone_id) => {
                            let tone_res = state
                                .authed_get_json::<T3kTone>(&format!("/api/v1/tones/{tone_id}"));
                            match tone_res {
                                Ok(tone) => {
                                    let models = fetch_tone_models(
                                        &mut state,
                                        tone.id,
                                        tone.a2_models_count > 0,
                                    )
                                    .unwrap_or_default();
                                    let _ = event_tx.send(T3kEvent::ToneSelected {
                                        user,
                                        tone: Box::new(tone),
                                        models,
                                    });
                                }
                                Err((_, err)) => {
                                    let _ = event_tx.send(T3kEvent::SignedIn { user });
                                    let _ = event_tx.send(T3kEvent::FeedError {
                                        status: None,
                                        message: err,
                                    });
                                }
                            }
                        }
                        Err(_) => {
                            let _ = event_tx.send(T3kEvent::SignedIn { user });
                        }
                    },
                    Ok((user, None)) => {
                        let _ = event_tx.send(T3kEvent::SignedIn { user });
                    }
                    Err(err) => {
                        let _ = event_tx.send(T3kEvent::AuthError(err));
                    }
                }
            }
            T3kTask::FetchMe => match state.authed_get_json::<T3kUser>("/api/v1/user") {
                Ok(user) => {
                    let _ = event_tx.send(T3kEvent::SignedIn { user });
                }
                Err((_, err)) => {
                    let _ = event_tx.send(T3kEvent::AuthError(err));
                }
            },
            T3kTask::FetchFeed(req) => match fetch_feed(&mut state, &req) {
                Ok((tones, page, total_pages, total)) => {
                    let _ = event_tx.send(T3kEvent::FeedLoaded {
                        tones,
                        page,
                        total_pages,
                        total,
                    });
                }
                Err((status, message)) => {
                    let _ = event_tx.send(T3kEvent::FeedError { status, message });
                }
            },
            T3kTask::FetchModels {
                tone_id,
                include_a2,
            } => match fetch_tone_models(&mut state, tone_id, include_a2) {
                Ok(models) => {
                    let _ = event_tx.send(T3kEvent::ModelsLoaded { tone_id, models });
                }
                Err(error) => {
                    let _ = event_tx.send(T3kEvent::ModelsError { tone_id, error });
                }
            },
            T3kTask::ToggleFavorite { tone_id, favorite } => {
                if let Ok(is_favorite) = state.set_favorite(tone_id, favorite) {
                    let _ = event_tx.send(T3kEvent::FavoriteUpdated {
                        tone_id,
                        is_favorite,
                    });
                }
            }
            T3kTask::DownloadModel {
                tone,
                model,
                purpose,
            } => match download_model_file(&mut state, &tone, &model, purpose) {
                Ok(path) => {
                    let creator = tone.user.username.trim();
                    let format = if tone.format.trim().is_empty() {
                        if tone.is_ir() {
                            "ir".to_string()
                        } else {
                            "nam".to_string()
                        }
                    } else {
                        tone.format.clone()
                    };
                    let asset_ref = rig_session::Tone3000AssetRef {
                        tone_id: tone.id,
                        model_id: model.id,
                        tone_title: tone.title.clone(),
                        model_name: model.name.clone(),
                        creator: creator.to_string(),
                        format,
                        download_url: (!model.model_url.trim().is_empty())
                            .then(|| model.model_url.clone()),
                    };
                    let _ = event_tx.send(T3kEvent::ModelReady {
                        model_id: model.id,
                        title: format!("{} — {}", tone.title, model.name),
                        is_ir: tone.is_ir(),
                        is_full_rig: tone.gear == "amp-cab" || tone.gear == "full-rig",
                        path,
                        purpose,
                        asset_ref,
                    });
                }
                Err(error) => {
                    let _ = event_tx.send(T3kEvent::DownloadError {
                        model_id: model.id,
                        error,
                    });
                }
            },
        }
    }
}

fn fetch_feed(state: &mut WorkerState, req: &T3kFeedRequest) -> FeedResult {
    match req {
        T3kFeedRequest::Search(params) => {
            let path = build_search_path(params);
            let page: PaginatedResponse<T3kTone> = state.authed_get_json(&path)?;
            Ok((page.data, page.page, page.total_pages.max(1), page.total))
        }
        T3kFeedRequest::Trending => {
            let feed: ToneFeed = state.authed_get_json("/api/v1/tones/trending")?;
            let count = feed.data.len() as u64;
            Ok((feed.data, 1, 1, count))
        }
        T3kFeedRequest::Latest => {
            let feed: ToneFeed = state.authed_get_json("/api/v1/tones/latest")?;
            let count = feed.data.len() as u64;
            Ok((feed.data, 1, 1, count))
        }
        T3kFeedRequest::Favorites { query, page } => {
            fetch_library_list(state, "favorited", query, *page)
        }
        T3kFeedRequest::Downloaded { query, page } => {
            fetch_library_list(state, "downloaded", query, *page)
        }
    }
}

fn fetch_library_list(
    state: &mut WorkerState,
    endpoint: &str,
    query: &str,
    page: u32,
) -> FeedResult {
    let mut pairs = vec![
        ("page", page.max(1).to_string()),
        ("page_size", "20".to_string()),
    ];
    if !query.trim().is_empty() {
        pairs.push(("query", query.trim().to_string()));
    }
    let path = format!("/api/v1/tones/{endpoint}?{}", encode_query_pairs(&pairs));
    let res: PaginatedResponse<T3kTone> = state.authed_get_json(&path)?;
    Ok((res.data, res.page, res.total_pages.max(1), res.total))
}

fn fetch_tone_models(
    state: &mut WorkerState,
    tone_id: u64,
    include_a2: bool,
) -> Result<Vec<T3kModel>, String> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();

    let default_path = format!("/api/v1/models?tone_id={tone_id}&page=1&page_size=50");
    let first: PaginatedResponse<T3kModel> = state
        .authed_get_json(&default_path)
        .map_err(|(_, msg)| msg)?;
    for m in first.data {
        if seen.insert(m.id) {
            models.push(m);
        }
    }

    if include_a2 {
        let a2_path =
            format!("/api/v1/models?tone_id={tone_id}&architecture=2&page=1&page_size=50");
        if let Ok(a2) = state.authed_get_json::<PaginatedResponse<T3kModel>>(&a2_path) {
            for m in a2.data {
                if seen.insert(m.id) {
                    models.push(m);
                }
            }
        }
    }
    Ok(models)
}

fn download_model_file(
    state: &mut WorkerState,
    tone: &T3kTone,
    model: &T3kModel,
    purpose: DownloadPurpose,
) -> Result<PathBuf, String> {
    let is_ir = tone.is_ir();
    let ext = model.file_extension(is_ir);
    let cache_dir = audition_cache_dir();
    fs::create_dir_all(&cache_dir).map_err(|e| format!("Could not create cache dir: {e}"))?;
    let cache_path = cache_dir.join(format!("tone-{}-model-{}.{ext}", tone.id, model.id));

    if !cache_path.is_file() {
        let bytes = state
            .authed_get_bytes(&model.model_url)
            .map_err(|(_, msg)| msg)?;
        if bytes.is_empty() {
            return Err("Downloaded model file was empty.".to_string());
        }
        fs::write(&cache_path, &bytes).map_err(|e| format!("Could not write cached model: {e}"))?;
    }

    match purpose {
        DownloadPurpose::Audition => Ok(cache_path),
        DownloadPurpose::SaveLocal => {
            let dest = saved_local_path(tone, model);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create library folder: {e}"))?;
            }
            fs::copy(&cache_path, &dest)
                .map_err(|e| format!("Could not save model to local library: {e}"))?;
            Ok(dest)
        }
    }
}

#[derive(Debug, Clone)]
pub struct PkcePair {
    pub code_verifier: String,
    pub code_challenge: String,
    pub state: String,
}

pub fn generate_pkce() -> Result<PkcePair, String> {
    let mut verifier_bytes = [0u8; 32];
    let mut state_bytes = [0u8; 16];
    getrandom::fill(&mut verifier_bytes).map_err(|e| format!("RNG error: {e}"))?;
    getrandom::fill(&mut state_bytes).map_err(|e| format!("RNG error: {e}"))?;

    let code_verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
    let digest = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(digest);
    let state = URL_SAFE_NO_PAD.encode(state_bytes);
    Ok(PkcePair {
        code_verifier,
        code_challenge,
        state,
    })
}

pub fn build_authorize_url(
    publishable_key: &str,
    redirect_uri: &str,
    pkce: &PkcePair,
    extra: &[(&str, String)],
) -> String {
    let mut pairs = vec![
        ("client_id", publishable_key.trim().to_string()),
        ("redirect_uri", redirect_uri.trim().to_string()),
        ("response_type", "code".to_string()),
        ("code_challenge", pkce.code_challenge.clone()),
        ("code_challenge_method", "S256".to_string()),
        ("state", pkce.state.clone()),
    ];
    for (k, v) in extra {
        pairs.push((k, v.clone()));
    }
    format!(
        "{T3K_API_ORIGIN}/api/v1/oauth/authorize?{}",
        encode_query_pairs(&pairs)
    )
}

pub fn build_search_path(params: &T3kSearchParams) -> String {
    let mut pairs: Vec<(&str, String)> = vec![
        ("page", params.page.max(1).to_string()),
        ("page_size", params.page_size.clamp(5, 50).to_string()),
        ("format", params.format.as_api_str().to_string()),
        ("sort", params.sort.as_api_str().to_string()),
    ];
    if !params.query.trim().is_empty() {
        pairs.push(("query", params.query.trim().to_string()));
    }
    if params.format == T3kFormatFilter::Nam {
        if let Some(gear) = params.gear.as_api_str() {
            pairs.push(("gears", gear.to_string()));
        }
        if params.a2_only {
            pairs.push(("architecture", "2".to_string()));
        }
    }
    format!("/api/v1/tones/search?{}", encode_query_pairs(&pairs))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct OAuthCallback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    tone_id: Option<String>,
    canceled: bool,
}

fn parse_oauth_callback_query(target: &str) -> OAuthCallback {
    let query = target.split_once('?').map_or("", |(_, q)| q);
    let query = query.split('#').next().unwrap_or(query);
    let mut cb = OAuthCallback::default();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let val = percent_decode(v);
        match k {
            "code" => cb.code = Some(val),
            "state" => cb.state = Some(val),
            "error" => cb.error = Some(val),
            "tone_id" => cb.tone_id = Some(val),
            "canceled" => cb.canceled = val == "true",
            _ => {}
        }
    }
    cb
}

fn run_oauth_flow(
    state: &mut WorkerState,
    cancel: &Arc<AtomicBool>,
    extra: &[(&str, String)],
) -> Result<(T3kUser, Option<String>), String> {
    let key = state.config.publishable_key.trim().to_string();
    if key.is_empty() {
        return Err(
            "Enter your TONE3000 publishable key (t3k_pub_...) before signing in.".to_string(),
        );
    }
    if key.starts_with("t3k_cs_") {
        return Err(
            "That looks like a secret key (t3k_cs_...). Use the Publishable Key (t3k_pub_...) instead."
                .to_string(),
        );
    }
    let configured_redirect = state.config.redirect_uri.trim();
    let (listener, redirect_uri) = if configured_redirect.is_empty()
        || configured_redirect.eq_ignore_ascii_case("auto")
    {
        let l = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("Could not bind local loopback port: {e}"))?;
        let port = l
            .local_addr()
            .map_err(|e| format!("Could not read loopback port: {e}"))?
            .port();
        (l, format!("http://127.0.0.1:{port}/callback"))
    } else {
        let port = parse_loopback_port(configured_redirect).unwrap_or(3001);
        let l = TcpListener::bind(("127.0.0.1", port)).map_err(|e| {
            format!(
                "Could not bind local OAuth callback port {port} ({e}). Close any app using port {port} or set Redirect URI to auto."
            )
        })?;
        (l, configured_redirect.to_string())
    };
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("Failed configuring loopback listener: {e}"))?;

    let pkce = generate_pkce()?;
    let auth_url = build_authorize_url(&key, &redirect_uri, &pkce, extra);
    open_system_browser(&auth_url)?;

    let deadline = Instant::now() + OAUTH_TIMEOUT;
    let callback = loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("Sign-in canceled.".to_string());
        }
        if Instant::now() >= deadline {
            return Err("Timed out waiting for TONE3000 sign-in in browser.".to_string());
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                if let Some(cb) = handle_loopback_connection(&mut stream) {
                    break cb;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(60));
            }
            Err(e) => return Err(format!("Loopback listener error: {e}")),
        }
    };

    if callback.state.as_deref() != Some(pkce.state.as_str()) {
        return Err("OAuth state mismatch — please try signing in again.".to_string());
    }
    if callback.canceled {
        return Err("Sign-in canceled in browser.".to_string());
    }
    if let Some(err) = callback.error {
        return Err(format!("TONE3000 sign-in error: {err}"));
    }
    let Some(code) = callback.code else {
        return Err("Missing authorization code from TONE3000 callback.".to_string());
    };

    let token_url = format!("{T3K_API_ORIGIN}/api/v1/oauth/token");
    let resp = state
        .agent
        .post(&token_url)
        .send_form([
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("code_verifier", pkce.code_verifier.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("client_id", key.as_str()),
        ])
        .map_err(|e| format!("Token exchange network error: {e}"))?;

    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!(
            "TONE3000 token exchange failed (HTTP {status}). Verify your publishable key and redirect URI."
        ));
    }
    let body: TokenResponse = resp
        .into_body()
        .read_json()
        .map_err(|e| format!("Invalid token JSON: {e}"))?;
    let tokens = T3kTokens {
        access_token: body.access_token,
        refresh_token: body.refresh_token,
        expires_at_ms: now_ms().saturating_add(body.expires_in.saturating_mul(1000)),
    };
    let _ = save_tokens(&tokens);
    state.tokens = Some(tokens);

    let user = state
        .authed_get_json::<T3kUser>("/api/v1/user")
        .map_err(|(_, msg)| msg)?;
    Ok((user, callback.tone_id))
}

fn handle_loopback_connection(stream: &mut TcpStream) -> Option<OAuthCallback> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).ok()?;
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next()?;
    let target = first_line.split_whitespace().nth(1)?;

    // Ignore browser favicon requests while waiting for the real OAuth redirect.
    if target.starts_with("/favicon.ico") {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return None;
    }

    let cb = parse_oauth_callback_query(target);
    let ok = cb.code.is_some() && cb.error.is_none() && !cb.canceled;
    let body = if ok {
        "<!doctype html><html><body style='background:#0d0f14;color:#e8edf5;font-family:system-ui,sans-serif;display:grid;place-items:center;height:100vh;margin:0'><div style='text-align:center'><h2 style='color:#22d3ee'>Connected to TONE3000</h2><p style='color:#9aa5b8'>You can close this tab and return to guitarist.tools.</p></div></body></html>"
    } else {
        "<!doctype html><html><body style='background:#0d0f14;color:#e8edf5;font-family:system-ui,sans-serif;display:grid;place-items:center;height:100vh;margin:0'><div style='text-align:center'><h2 style='color:#f59e0b'>Sign-in Not Completed</h2><p style='color:#9aa5b8'>You can close this tab and return to guitarist.tools.</p></div></body></html>"
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
    Some(cb)
}

fn parse_loopback_port(redirect_uri: &str) -> Option<u16> {
    let without_scheme = redirect_uri
        .strip_prefix("http://")
        .or_else(|| redirect_uri.strip_prefix("https://"))?;
    let host_port = without_scheme.split('/').next()?;
    let (_, port_str) = host_port.rsplit_once(':')?;
    port_str.parse::<u16>().ok()
}

fn resolve_api_url(url_or_path: &str) -> String {
    if url_or_path.starts_with("https://") || url_or_path.starts_with("http://") {
        url_or_path.to_string()
    } else if url_or_path.starts_with('/') {
        format!("{T3K_API_ORIGIN}{url_or_path}")
    } else {
        format!("{T3K_API_ORIGIN}/{url_or_path}")
    }
}

fn encode_query_pairs(pairs: &[(&str, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            let hi = byte >> 4;
            let lo = byte & 0x0f;
            out.push(hex_char(hi));
            out.push(hex_char(lo));
        }
    }
    out
}

const fn hex_char(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        _ => (b'A' + (nibble - 10)) as char,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn open_system_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Could not open browser: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("Could not open browser: {e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("Could not open browser: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "Unit test assertions")]
mod tests {
    use super::*;

    #[test]
    fn pkce_generates_valid_base64url_challenge_and_state() {
        let pkce = generate_pkce().expect("pkce");
        assert_eq!(pkce.code_verifier.len(), 43);
        assert_eq!(pkce.code_challenge.len(), 43);
        assert!(!pkce.code_verifier.contains('='));
        assert!(!pkce.code_challenge.contains('+'));
        assert!(!pkce.code_challenge.contains('/'));
        assert_ne!(pkce.state, "");
    }

    #[test]
    fn authorize_url_contains_pkce_and_client_id() {
        let pkce = PkcePair {
            code_verifier: "ver".to_string(),
            code_challenge: "chal123".to_string(),
            state: "st456".to_string(),
        };
        let url = build_authorize_url("t3k_pub_abc", "http://localhost:3001", &pkce, &[]);
        assert!(url.starts_with("https://www.tone3000.com/api/v1/oauth/authorize?"));
        assert!(url.contains("client_id=t3k_pub_abc"));
        assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A3001"));
        assert!(url.contains("code_challenge=chal123"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=st456"));
    }

    #[test]
    fn parses_oauth_callback_params_and_percent_decodes() {
        let cb = parse_oauth_callback_query("/?code=abc%2B123&state=xyz&canceled=false");
        assert_eq!(cb.code.as_deref(), Some("abc+123"));
        assert_eq!(cb.state.as_deref(), Some("xyz"));
        assert!(!cb.canceled);
        assert!(cb.error.is_none());
    }

    #[test]
    fn builds_search_query_for_nam_and_ir() {
        let nam = build_search_path(&T3kSearchParams {
            query: "5150 III".to_string(),
            format: T3kFormatFilter::Nam,
            gear: T3kGearFilter::Amp,
            sort: T3kSort::Trending,
            a2_only: true,
            page: 2,
            page_size: 20,
        });
        assert!(nam.contains("query=5150%20III"));
        assert!(nam.contains("format=nam"));
        assert!(nam.contains("gears=amp"));
        assert!(nam.contains("architecture=2"));
        assert!(nam.contains("page=2"));

        let ir = build_search_path(&T3kSearchParams {
            query: "mesa v30".to_string(),
            format: T3kFormatFilter::Ir,
            gear: T3kGearFilter::Amp,
            sort: T3kSort::MostDownloaded,
            a2_only: true,
            page: 1,
            page_size: 20,
        });
        assert!(ir.contains("format=ir"));
        assert!(!ir.contains("gears="));
        assert!(!ir.contains("architecture="));
    }

    #[test]
    fn sanitizes_filenames_cleanly() {
        assert_eq!(
            sanitize_filename("EVH 5150 III / Blue Channel (A2)!"),
            "evh-5150-iii-blue-channel-a2"
        );
        assert_eq!(sanitize_filename("///"), "tone3000-model");
    }

    #[test]
    fn parses_loopback_port() {
        assert_eq!(parse_loopback_port("http://localhost:3001"), Some(3001));
        assert_eq!(
            parse_loopback_port("http://127.0.0.1:48291/callback"),
            Some(48291)
        );
        assert_eq!(parse_loopback_port("http://localhost/callback"), None);
    }

    #[test]
    fn deserializes_models_with_null_size_and_numeric_or_null_arch() {
        let json = r#"{
            "data": [
                {
                    "id": 101,
                    "name": "BE-100 Drive",
                    "size": null,
                    "model_url": "https://www.tone3000.com/api/v1/models/101/file.nam",
                    "architecture_version": 2
                },
                {
                    "id": 102,
                    "name": "Mesa 4x12 IR",
                    "size": null,
                    "model_url": "https://www.tone3000.com/api/v1/models/102/cab.wav",
                    "architecture_version": null
                }
            ],
            "page": 1,
            "total_pages": 1,
            "total": 2
        }"#;
        let parsed: PaginatedResponse<T3kModel> =
            serde_json::from_str(json).expect("nullable model fields");
        assert_eq!(parsed.data.len(), 2);
        assert_eq!(parsed.data[0].size, "");
        assert_eq!(parsed.data[0].architecture_version.as_deref(), Some("2"));
        assert_eq!(parsed.data[1].architecture_version, None);
    }

    #[test]
    fn deserializes_tones_when_makes_and_tags_omit_id_or_are_strings() {
        let json = r#"{
            "data": [
                {
                    "id": 77,
                    "title": "Big Muff Fuzz",
                    "description": null,
                    "gear": "pedal",
                    "format": "nam",
                    "license": null,
                    "user": { "username": "fuzzlab", "display_name": null },
                    "makes": [{ "name": "Electro-Harmonix" }],
                    "tags": ["fuzz", { "name": "muff" }],
                    "downloads_count": 42,
                    "favorites_count": 5,
                    "is_favorite": false
                }
            ],
            "page": 1,
            "total_pages": 1,
            "total": 1
        }"#;
        let parsed: PaginatedResponse<T3kTone> =
            serde_json::from_str(json).expect("flexible makes and tags");
        assert_eq!(parsed.data.len(), 1);
        assert_eq!(parsed.data[0].makes, vec!["Electro-Harmonix"]);
        assert_eq!(parsed.data[0].tags, vec!["fuzz", "muff"]);
    }

    #[test]
    fn default_config_includes_public_client_id() {
        let cfg = T3kConfig::default();
        assert!(cfg.has_key());
        assert!(cfg.publishable_key.starts_with("t3k_pub_"));
        assert!(!cfg.publishable_key.starts_with("t3k_cs_"));
    }

    #[test]
    fn resolves_relative_and_absolute_api_urls() {
        assert_eq!(
            resolve_api_url("/api/v1/user"),
            "https://www.tone3000.com/api/v1/user"
        );
        assert_eq!(
            resolve_api_url("api/v1/tones/trending"),
            "https://www.tone3000.com/api/v1/tones/trending"
        );
        assert_eq!(
            resolve_api_url("https://cdn.tone3000.com/files/a.nam"),
            "https://cdn.tone3000.com/files/a.nam"
        );
    }

    #[test]
    fn percent_encode_and_decode_roundtrip() {
        let raw = "5150 III & Mesa 4x12 (A2) + Clean/Lead";
        let encoded = percent_encode(raw);
        assert!(!encoded.contains(' '));
        assert!(!encoded.contains('&'));
        assert_eq!(percent_decode(&encoded), raw);
    }

    #[test]
    fn tone_and_model_helpers_detect_ir_and_extensions() {
        let ir_tone = T3kTone {
            id: 1,
            title: "Mesa 4x12".to_string(),
            description: None,
            gear: "cab".to_string(),
            format: "ir".to_string(),
            license: String::new(),
            user: T3kUser::default(),
            makes: Vec::new(),
            tags: Vec::new(),
            a2_models_count: 0,
            downloads_count: 0,
            favorites_count: 0,
            is_favorite: false,
        };
        assert!(ir_tone.is_ir());
        assert_eq!(ir_tone.gear_badge(), "CAB IR");

        let wav_model = T3kModel {
            id: 2,
            name: "V30 SM57".to_string(),
            size: String::new(),
            model_url: "https://www.tone3000.com/files/v30.wav?sig=abc".to_string(),
            architecture_version: None,
        };
        assert_eq!(wav_model.file_extension(false), "wav");

        let nam_model = T3kModel {
            id: 3,
            name: "Lead".to_string(),
            size: "standard".to_string(),
            model_url: "https://www.tone3000.com/api/v1/models/3/download".to_string(),
            architecture_version: Some("2".to_string()),
        };
        assert_eq!(nam_model.file_extension(false), "nam");
        assert_eq!(nam_model.file_extension(true), "wav");
    }
}
