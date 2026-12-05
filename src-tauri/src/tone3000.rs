//! TONE3000 API v1 client and OAuth 2.0 + PKCE loopback handler for the Tauri desktop app.
//!
//! Shares the same on-disk config & token store (`guitarist-tools/tone3000/{config,tokens}.json`)
//! as `rig-egui` so signing in once works across both desktop frontends. Uses only the public
//! OAuth publishable key (`t3k_pub_...` as `client_id`) — never a client secret.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::State;

pub const T3K_API_ORIGIN: &str = "https://www.tone3000.com";
/// Public OAuth 2.0 `client_id` for guitarist.tools (safe to ship in desktop clients; no secret).
pub const DEFAULT_PUBLISHABLE_KEY: &str = "t3k_pub_GEG4qamWMa7h0NwM8zLG_Q3qTlYyW1yr";
pub const DEFAULT_REDIRECT_URI: &str = "http://localhost:3001";
const OAUTH_TIMEOUT: Duration = Duration::from_secs(180);
const REFRESH_MARGIN_MS: u64 = 60_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct T3kConfig {
    pub publishable_key: String,
    pub redirect_uri: String,
}

impl Default for T3kConfig {
    fn default() -> Self {
        let publishable_key = std::env::var("T3K_PUBLISHABLE_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                option_env!("T3K_PUBLISHABLE_KEY")
                    .map(str::to_string)
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| DEFAULT_PUBLISHABLE_KEY.to_string());
        let redirect_uri = std::env::var("T3K_REDIRECT_URI")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                option_env!("T3K_REDIRECT_URI")
                    .map(str::to_string)
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| DEFAULT_REDIRECT_URI.to_string());
        Self {
            publishable_key,
            redirect_uri,
        }
    }
}

/// Stored on disk using `snake_case` so `rig-egui` and `src-tauri` share the exact same files.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredConfigFile {
    publishable_key: String,
    redirect_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredTokens {
    access_token: String,
    refresh_token: String,
    expires_at_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct T3kUser {
    #[serde(default, deserialize_with = "null_as_empty_string")]
    pub username: String,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct T3kPaginatedTones {
    pub data: Vec<T3kTone>,
    #[serde(default = "default_one")]
    pub page: u32,
    #[serde(default = "default_one")]
    pub total_pages: u32,
    #[serde(default)]
    pub total: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct PaginatedModels {
    data: Vec<T3kModel>,
}

#[derive(Debug, Clone, Deserialize)]
struct ToneFeed {
    data: Vec<T3kTone>,
}

const fn default_one() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct T3kStatusResponse {
    pub config: T3kConfig,
    pub signed_in: bool,
    pub user: Option<T3kUser>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct T3kSelectedToneResponse {
    pub user: T3kUser,
    pub tone: Option<T3kTone>,
    pub models: Vec<T3kModel>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct T3kFeedQuery {
    /// `"search"` | `"trending"` | `"latest"` | `"favorites"` | `"downloaded"`
    pub tab: String,
    #[serde(default)]
    pub query: String,
    /// `"nam"` | `"ir"`
    #[serde(default)]
    pub format: String,
    pub gear: Option<String>,
    pub sort: Option<String>,
    #[serde(default)]
    pub a2_only: bool,
    #[serde(default = "default_one")]
    pub page: u32,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

const fn default_page_size() -> u32 {
    20
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct T3kDownloadedFile {
    pub bytes_base64: String,
}

struct Inner {
    client: Client,
    config: T3kConfig,
    tokens: Option<StoredTokens>,
}

pub struct Tone3000Manager {
    inner: Mutex<Inner>,
    cancel_auth: AtomicBool,
}

impl Tone3000Manager {
    pub fn new() -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            inner: Mutex::new(Inner {
                client,
                config: load_saved_config(),
                tokens: load_saved_tokens(),
            }),
            cancel_auth: AtomicBool::new(false),
        }
    }

    pub fn status(&self) -> Result<T3kStatusResponse, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "TONE3000 lock poisoned".to_string())?;
        let config = inner.config.clone();
        if inner.tokens.is_none() {
            return Ok(T3kStatusResponse {
                config,
                signed_in: false,
                user: None,
            });
        }
        match authed_get_json::<T3kUser>(&mut inner, "/api/v1/user") {
            Ok(user) => Ok(T3kStatusResponse {
                config,
                signed_in: true,
                user: Some(user),
            }),
            Err(_) => Ok(T3kStatusResponse {
                config,
                signed_in: false,
                user: None,
            }),
        }
    }

    pub fn update_config(&self, cfg: T3kConfig) -> Result<T3kConfig, String> {
        save_config(&cfg)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "TONE3000 lock poisoned".to_string())?;
        inner.config = cfg.clone();
        Ok(cfg)
    }

    pub fn cancel_sign_in(&self) {
        self.cancel_auth.store(true, Ordering::SeqCst);
    }

    pub fn sign_out(&self) -> Result<(), String> {
        self.cancel_auth.store(true, Ordering::SeqCst);
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "TONE3000 lock poisoned".to_string())?;
        inner.tokens = None;
        clear_saved_tokens();
        Ok(())
    }

    pub fn sign_in(&self) -> Result<T3kUser, String> {
        self.cancel_auth.store(false, Ordering::SeqCst);
        let (client, config) = {
            let inner = self
                .inner
                .lock()
                .map_err(|_| "TONE3000 lock poisoned".to_string())?;
            (inner.client.clone(), inner.config.clone())
        };
        let (tokens, _) = run_oauth_flow(&client, &config, &self.cancel_auth, &[])?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "TONE3000 lock poisoned".to_string())?;
        let _ = save_tokens(&tokens);
        inner.tokens = Some(tokens);
        authed_get_json::<T3kUser>(&mut inner, "/api/v1/user")
    }

    pub fn select_tone(&self, format: &str) -> Result<T3kSelectedToneResponse, String> {
        self.cancel_auth.store(false, Ordering::SeqCst);
        let (client, config) = {
            let inner = self
                .inner
                .lock()
                .map_err(|_| "TONE3000 lock poisoned".to_string())?;
            (inner.client.clone(), inner.config.clone())
        };
        let extra = vec![
            ("prompt", "select_tone".to_string()),
            (
                "format",
                if format.eq_ignore_ascii_case("ir") {
                    "ir".to_string()
                } else {
                    "nam".to_string()
                },
            ),
            ("preview", "true".to_string()),
        ];
        let (tokens, tone_id_opt) = run_oauth_flow(&client, &config, &self.cancel_auth, &extra)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "TONE3000 lock poisoned".to_string())?;
        let _ = save_tokens(&tokens);
        inner.tokens = Some(tokens);
        let user = authed_get_json::<T3kUser>(&mut inner, "/api/v1/user")?;
        if let Some(tone_id) = tone_id_opt.and_then(|s| s.parse::<u64>().ok()) {
            let tone = authed_get_json::<T3kTone>(&mut inner, &format!("/api/v1/tones/{tone_id}"))?;
            let models = fetch_models_inner(&mut inner, tone.id, tone.a2_models_count > 0)?;
            Ok(T3kSelectedToneResponse {
                user,
                tone: Some(tone),
                models,
            })
        } else {
            Ok(T3kSelectedToneResponse {
                user,
                tone: None,
                models: Vec::new(),
            })
        }
    }

    pub fn fetch_feed(&self, req: &T3kFeedQuery) -> Result<T3kPaginatedTones, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "TONE3000 lock poisoned".to_string())?;
        match req.tab.as_str() {
            "trending" => {
                let feed: ToneFeed = authed_get_json(&mut inner, "/api/v1/tones/trending")?;
                let total = feed.data.len() as u64;
                Ok(T3kPaginatedTones {
                    data: feed.data,
                    page: 1,
                    total_pages: 1,
                    total,
                })
            }
            "latest" => {
                let feed: ToneFeed = authed_get_json(&mut inner, "/api/v1/tones/latest")?;
                let total = feed.data.len() as u64;
                Ok(T3kPaginatedTones {
                    data: feed.data,
                    page: 1,
                    total_pages: 1,
                    total,
                })
            }
            "favorites" => fetch_library_list(&mut inner, "favorited", &req.query, req.page),
            "downloaded" => fetch_library_list(&mut inner, "downloaded", &req.query, req.page),
            _ => {
                let path = build_search_path(req);
                authed_get_json::<T3kPaginatedTones>(&mut inner, &path)
            }
        }
    }

    pub fn fetch_models(&self, tone_id: u64, include_a2: bool) -> Result<Vec<T3kModel>, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "TONE3000 lock poisoned".to_string())?;
        fetch_models_inner(&mut inner, tone_id, include_a2)
    }

    pub fn toggle_favorite(&self, tone_id: u64, favorite: bool) -> Result<bool, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "TONE3000 lock poisoned".to_string())?;
        let token = ensure_access_token(&mut inner)?;
        let url = format!("{T3K_API_ORIGIN}/api/v1/tones/{tone_id}/favorite");
        let req = if favorite {
            inner.client.put(&url)
        } else {
            inner.client.delete(&url)
        };
        let resp = req
            .bearer_auth(&token)
            .send()
            .map_err(|e| format!("Favorite request failed: {e}"))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(format!("Favorite update failed (HTTP {status})."));
        }
        Ok(favorite)
    }

    pub fn download_model(&self, model_url: &str) -> Result<T3kDownloadedFile, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "TONE3000 lock poisoned".to_string())?;
        let bytes = authed_get_bytes(&mut inner, model_url)?;
        if bytes.is_empty() {
            return Err("Downloaded model file was empty.".to_string());
        }
        Ok(T3kDownloadedFile {
            bytes_base64: STANDARD.encode(bytes),
        })
    }
}

fn fetch_library_list(
    inner: &mut Inner,
    endpoint: &str,
    query: &str,
    page: u32,
) -> Result<T3kPaginatedTones, String> {
    let mut pairs = vec![
        ("page", page.max(1).to_string()),
        ("page_size", "20".to_string()),
    ];
    if !query.trim().is_empty() {
        pairs.push(("query", query.trim().to_string()));
    }
    let path = format!("/api/v1/tones/{endpoint}?{}", encode_query_pairs(&pairs));
    authed_get_json::<T3kPaginatedTones>(inner, &path)
}

fn fetch_models_inner(
    inner: &mut Inner,
    tone_id: u64,
    include_a2: bool,
) -> Result<Vec<T3kModel>, String> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let default_path = format!("/api/v1/models?tone_id={tone_id}&page=1&page_size=50");
    let first: PaginatedModels = authed_get_json(inner, &default_path)?;
    for m in first.data {
        if seen.insert(m.id) {
            models.push(m);
        }
    }
    if include_a2 {
        let a2_path =
            format!("/api/v1/models?tone_id={tone_id}&architecture=2&page=1&page_size=50");
        if let Ok(a2) = authed_get_json::<PaginatedModels>(inner, &a2_path) {
            for m in a2.data {
                if seen.insert(m.id) {
                    models.push(m);
                }
            }
        }
    }
    Ok(models)
}

fn ensure_access_token(inner: &mut Inner) -> Result<String, String> {
    let Some(ref tokens) = inner.tokens else {
        return Err("Not signed in to TONE3000.".to_string());
    };
    if now_ms().saturating_add(REFRESH_MARGIN_MS) < tokens.expires_at_ms {
        return Ok(tokens.access_token.clone());
    }
    let refresh = tokens.refresh_token.clone();
    refresh_session(inner, &refresh)
}

fn refresh_session(inner: &mut Inner, refresh_token: &str) -> Result<String, String> {
    let key = inner.config.publishable_key.trim().to_string();
    if key.is_empty() {
        return Err("Missing TONE3000 publishable key.".to_string());
    }
    let url = format!("{T3K_API_ORIGIN}/api/v1/oauth/token");
    let body = encode_query_pairs(&[
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.to_string()),
        ("client_id", key),
    ]);
    let resp = inner
        .client
        .post(&url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .map_err(|e| format!("Token refresh network error: {e}"))?;
    let status = resp.status().as_u16();
    if status == 400 || status == 401 {
        inner.tokens = None;
        clear_saved_tokens();
        return Err("TONE3000 session expired. Please sign in again.".to_string());
    }
    if !(200..300).contains(&status) {
        return Err(format!("Token refresh failed (HTTP {status})."));
    }
    let bytes = resp
        .bytes()
        .map_err(|e| format!("Failed reading token refresh body: {e}"))?;
    let parsed: TokenResponse =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid token JSON: {e}"))?;
    let next = StoredTokens {
        access_token: parsed.access_token.clone(),
        refresh_token: parsed.refresh_token,
        expires_at_ms: now_ms().saturating_add(parsed.expires_in.saturating_mul(1000)),
    };
    let _ = save_tokens(&next);
    inner.tokens = Some(next);
    Ok(parsed.access_token)
}

fn authed_get_bytes(inner: &mut Inner, url_or_path: &str) -> Result<Vec<u8>, String> {
    let full_url = resolve_api_url(url_or_path);
    let token = ensure_access_token(inner)?;
    let mut resp = inner
        .client
        .get(&full_url)
        .bearer_auth(&token)
        .send()
        .map_err(|e| format!("TONE3000 request failed: {e}"))?;

    if resp.status().as_u16() == 401
        && let Some(refresh) = inner.tokens.as_ref().map(|t| t.refresh_token.clone())
    {
        let retry_token = refresh_session(inner, &refresh)?;
        resp = inner
            .client
            .get(&full_url)
            .bearer_auth(&retry_token)
            .send()
            .map_err(|e| format!("TONE3000 retry failed: {e}"))?;
    }

    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .map_err(|e| format!("Failed reading response body: {e}"))?
        .to_vec();
    if status == 429 {
        return Err("TONE3000 rate limit reached — wait a moment and try again.".to_string());
    }
    if !(200..300).contains(&status) {
        let detail = String::from_utf8_lossy(&bytes);
        let snippet: String = detail.trim().chars().take(180).collect();
        return Err(if snippet.is_empty() {
            format!("TONE3000 returned HTTP {status}.")
        } else {
            format!("TONE3000 HTTP {status}: {snippet}")
        });
    }
    Ok(bytes)
}

fn authed_get_json<T: for<'de> Deserialize<'de>>(
    inner: &mut Inner,
    path: &str,
) -> Result<T, String> {
    let bytes = authed_get_bytes(inner, path)?;
    serde_json::from_slice(&bytes).map_err(|e| format!("Failed parsing TONE3000 response: {e}"))
}

fn build_search_path(req: &T3kFeedQuery) -> String {
    let format = if req.format.eq_ignore_ascii_case("ir") {
        "ir"
    } else {
        "nam"
    };
    let mut pairs: Vec<(&str, String)> = vec![
        ("page", req.page.max(1).to_string()),
        ("page_size", req.page_size.clamp(5, 50).to_string()),
        ("format", format.to_string()),
        (
            "sort",
            req.sort
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("trending")
                .to_string(),
        ),
    ];
    if !req.query.trim().is_empty() {
        pairs.push(("query", req.query.trim().to_string()));
    }
    if format == "nam" {
        if let Some(ref gear) = req.gear
            && !gear.trim().is_empty()
            && gear != "all"
        {
            pairs.push(("gears", gear.trim().to_string()));
        }
        if req.a2_only {
            pairs.push(("architecture", "2".to_string()));
        }
    }
    format!("/api/v1/tones/search?{}", encode_query_pairs(&pairs))
}

#[derive(Debug, Default)]
struct OAuthCallback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    tone_id: Option<String>,
    canceled: bool,
}

fn run_oauth_flow(
    client: &Client,
    config: &T3kConfig,
    cancel: &AtomicBool,
    extra: &[(&str, String)],
) -> Result<(StoredTokens, Option<String>), String> {
    let key = config.publishable_key.trim().to_string();
    if key.is_empty() {
        return Err("Enter your TONE3000 publishable key (t3k_pub_...) before signing in.".into());
    }
    if key.starts_with("t3k_cs_") {
        return Err(
            "That looks like a secret key (t3k_cs_...). Use the Publishable Key (t3k_pub_...) instead."
                .into(),
        );
    }

    let configured_redirect = config.redirect_uri.trim();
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

    let mut verifier_bytes = [0u8; 32];
    let mut state_bytes = [0u8; 16];
    getrandom::fill(&mut verifier_bytes).map_err(|e| format!("RNG error: {e}"))?;
    getrandom::fill(&mut state_bytes).map_err(|e| format!("RNG error: {e}"))?;
    let code_verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
    let code_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier.as_bytes()));
    let state = URL_SAFE_NO_PAD.encode(state_bytes);

    let mut pairs = vec![
        ("client_id", key.clone()),
        ("redirect_uri", redirect_uri.clone()),
        ("response_type", "code".to_string()),
        ("code_challenge", code_challenge),
        ("code_challenge_method", "S256".to_string()),
        ("state", state.clone()),
    ];
    for (k, v) in extra {
        pairs.push((k, v.clone()));
    }
    let auth_url = format!(
        "{T3K_API_ORIGIN}/api/v1/oauth/authorize?{}",
        encode_query_pairs(&pairs)
    );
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

    if callback.state.as_deref() != Some(state.as_str()) {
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
    let form_body = encode_query_pairs(&[
        ("grant_type", "authorization_code".to_string()),
        ("code", code),
        ("code_verifier", code_verifier),
        ("redirect_uri", redirect_uri),
        ("client_id", key),
    ]);
    let resp = client
        .post(&token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .map_err(|e| format!("Token exchange network error: {e}"))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!(
            "TONE3000 token exchange failed (HTTP {status}). Verify your publishable key and redirect URI."
        ));
    }
    let bytes = resp
        .bytes()
        .map_err(|e| format!("Failed reading token body: {e}"))?;
    let parsed: TokenResponse =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid token JSON: {e}"))?;
    let tokens = StoredTokens {
        access_token: parsed.access_token,
        refresh_token: parsed.refresh_token,
        expires_at_ms: now_ms().saturating_add(parsed.expires_in.saturating_mul(1000)),
    };
    Ok((tokens, callback.tone_id))
}

fn handle_loopback_connection(stream: &mut TcpStream) -> Option<OAuthCallback> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).ok()?;
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next()?;
    let target = first_line.split_whitespace().nth(1)?;
    if target.starts_with("/favicon.ico") {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return None;
    }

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

fn t3k_state_dir() -> PathBuf {
    let base = {
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("LOCALAPPDATA").map_or_else(|| PathBuf::from("."), PathBuf::from)
        }
        #[cfg(target_os = "macos")]
        {
            std::env::var_os("HOME").map_or_else(
                || PathBuf::from("."),
                |h| PathBuf::from(h).join("Library").join("Application Support"),
            )
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share"))
                })
                .unwrap_or_else(|| PathBuf::from("."))
        }
    };
    base.join("guitarist-tools").join("tone3000")
}

fn load_saved_config() -> T3kConfig {
    let path = t3k_state_dir().join("config.json");
    let mut cfg = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<StoredConfigFile>(&s).ok())
        .map_or_else(T3kConfig::default, |f| T3kConfig {
            publishable_key: f.publishable_key,
            redirect_uri: f.redirect_uri,
        });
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
    if cfg.redirect_uri.trim().is_empty() {
        cfg.redirect_uri = DEFAULT_REDIRECT_URI.to_string();
    }
    cfg
}

fn save_config(cfg: &T3kConfig) -> Result<(), String> {
    let dir = t3k_state_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create config dir: {e}"))?;
    let file = StoredConfigFile {
        publishable_key: cfg.publishable_key.trim().to_string(),
        redirect_uri: cfg.redirect_uri.trim().to_string(),
    };
    let json = serde_json::to_string_pretty(&file).map_err(|e| format!("Serialize error: {e}"))?;
    fs::write(dir.join("config.json"), json).map_err(|e| format!("Write error: {e}"))
}

fn load_saved_tokens() -> Option<StoredTokens> {
    fs::read_to_string(t3k_state_dir().join("tokens.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<StoredTokens>(&s).ok())
}

fn save_tokens(tokens: &StoredTokens) -> Result<(), String> {
    let dir = t3k_state_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create token dir: {e}"))?;
    let json = serde_json::to_string_pretty(tokens).map_err(|e| format!("Serialize error: {e}"))?;
    let path = dir.join("tokens.json");
    fs::write(&path, json).map_err(|e| format!("Write error: {e}"))?;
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
            out.push(hex_char(byte >> 4));
            out.push(hex_char(byte & 0x0f));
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

// ---------------------------------------------------------------------------
// Tauri IPC commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn t3k_status(
    mgr: State<'_, std::sync::Arc<Tone3000Manager>>,
) -> Result<T3kStatusResponse, String> {
    let mgr = std::sync::Arc::clone(mgr.inner());
    tauri::async_runtime::spawn_blocking(move || mgr.status())
        .await
        .map_err(|e| format!("TONE3000 status task failed: {e}"))?
}

#[tauri::command]
pub fn t3k_update_config(
    mgr: State<'_, std::sync::Arc<Tone3000Manager>>,
    config: T3kConfig,
) -> Result<T3kConfig, String> {
    mgr.update_config(config)
}

#[tauri::command]
pub async fn t3k_sign_in(
    mgr: State<'_, std::sync::Arc<Tone3000Manager>>,
) -> Result<T3kUser, String> {
    let mgr = std::sync::Arc::clone(mgr.inner());
    tauri::async_runtime::spawn_blocking(move || mgr.sign_in())
        .await
        .map_err(|e| format!("TONE3000 sign-in failed: {e}"))?
}

#[tauri::command]
pub fn t3k_cancel_sign_in(mgr: State<'_, std::sync::Arc<Tone3000Manager>>) {
    mgr.cancel_sign_in();
}

#[tauri::command]
pub fn t3k_sign_out(mgr: State<'_, std::sync::Arc<Tone3000Manager>>) -> Result<(), String> {
    mgr.sign_out()
}

#[tauri::command]
pub async fn t3k_select_tone(
    mgr: State<'_, std::sync::Arc<Tone3000Manager>>,
    format: String,
) -> Result<T3kSelectedToneResponse, String> {
    let mgr = std::sync::Arc::clone(mgr.inner());
    tauri::async_runtime::spawn_blocking(move || mgr.select_tone(&format))
        .await
        .map_err(|e| format!("TONE3000 select tone failed: {e}"))?
}

#[tauri::command]
pub async fn t3k_fetch_feed(
    mgr: State<'_, std::sync::Arc<Tone3000Manager>>,
    query: T3kFeedQuery,
) -> Result<T3kPaginatedTones, String> {
    let mgr = std::sync::Arc::clone(mgr.inner());
    tauri::async_runtime::spawn_blocking(move || mgr.fetch_feed(&query))
        .await
        .map_err(|e| format!("TONE3000 feed failed: {e}"))?
}

#[tauri::command]
pub async fn t3k_fetch_models(
    mgr: State<'_, std::sync::Arc<Tone3000Manager>>,
    tone_id: u64,
    include_a2: bool,
) -> Result<Vec<T3kModel>, String> {
    let mgr = std::sync::Arc::clone(mgr.inner());
    tauri::async_runtime::spawn_blocking(move || mgr.fetch_models(tone_id, include_a2))
        .await
        .map_err(|e| format!("TONE3000 models failed: {e}"))?
}

#[tauri::command]
pub async fn t3k_toggle_favorite(
    mgr: State<'_, std::sync::Arc<Tone3000Manager>>,
    tone_id: u64,
    favorite: bool,
) -> Result<bool, String> {
    let mgr = std::sync::Arc::clone(mgr.inner());
    tauri::async_runtime::spawn_blocking(move || mgr.toggle_favorite(tone_id, favorite))
        .await
        .map_err(|e| format!("TONE3000 favorite failed: {e}"))?
}

#[tauri::command]
pub async fn t3k_download_model(
    mgr: State<'_, std::sync::Arc<Tone3000Manager>>,
    model_url: String,
) -> Result<T3kDownloadedFile, String> {
    let mgr = std::sync::Arc::clone(mgr.inner());
    tauri::async_runtime::spawn_blocking(move || mgr.download_model(&model_url))
        .await
        .map_err(|e| format!("TONE3000 download failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_search_query_for_nam_and_ir() {
        let nam = build_search_path(&T3kFeedQuery {
            tab: "search".to_string(),
            query: "5150 III".to_string(),
            format: "nam".to_string(),
            gear: Some("pedal".to_string()),
            sort: Some("downloads-all-time".to_string()),
            a2_only: true,
            page: 2,
            page_size: 20,
        });
        assert!(nam.contains("query=5150%20III"));
        assert!(nam.contains("format=nam"));
        assert!(nam.contains("gears=pedal"));
        assert!(nam.contains("architecture=2"));
        assert!(nam.contains("page=2"));

        let ir = build_search_path(&T3kFeedQuery {
            tab: "search".to_string(),
            query: "mesa".to_string(),
            format: "ir".to_string(),
            gear: Some("amp".to_string()),
            sort: None,
            a2_only: true,
            page: 1,
            page_size: 20,
        });
        assert!(ir.contains("format=ir"));
        assert!(!ir.contains("gears="));
        assert!(!ir.contains("architecture="));
    }

    #[test]
    fn deserializes_flexible_tones_and_nullable_models() {
        let json = r#"{
            "data": [{
                "id": 99,
                "title": "BE-100",
                "description": null,
                "gear": "amp-cab",
                "format": "nam",
                "license": null,
                "user": { "username": "amalgam", "display_name": null },
                "makes": [{ "name": "Friedman" }],
                "tags": ["plexis", { "name": "high-gain" }],
                "downloads_count": 100,
                "favorites_count": 10,
                "is_favorite": false
            }],
            "page": 1,
            "total_pages": 1,
            "total": 1
        }"#;
        let parsed: T3kPaginatedTones = serde_json::from_str(json).expect("parse tones");
        assert_eq!(parsed.data[0].makes, vec!["Friedman"]);
        assert_eq!(parsed.data[0].tags, vec!["plexis", "high-gain"]);

        let model_json = r#"{"data":[{"id":1,"name":"Drive","size":null,"model_url":"/m/1","architecture_version":2}]}"#;
        let models: PaginatedModels = serde_json::from_str(model_json).expect("parse models");
        assert_eq!(models.data[0].size, "");
        assert_eq!(models.data[0].architecture_version.as_deref(), Some("2"));
    }
}
