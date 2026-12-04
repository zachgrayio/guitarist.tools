//! Pure-Rust HTTPS streaming downloader, SHA-256 verifier, and verified CI Runtime Pack installer.
//!
//! Downloads pre-built, CI-tested relocatable Python 3.12 + AI separation/STT runtime packs from
//! GitHub Releases without requiring `curl`, `tar`, Homebrew, or live `pip install` on user devices.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use reqwest::blocking::Client;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tar::Archive;
use tauri::{AppHandle, Emitter};

use crate::storage::DesktopStorage;

const DEFAULT_RELEASE_REPO: &str = "Guitarist-Tools/guitarist.tools";
const DOWNLOAD_TIMEOUT_SECS: u64 = 1800;
const CONNECT_TIMEOUT_SECS: u64 = 20;
const PROGRESS_EMIT_INTERVAL_MS: u64 = 180;
const CHUNK_SIZE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgressEvent {
    pub id: String,
    pub status: String,
    pub completed: u64,
    pub total: u64,
    pub percent: Option<u8>,
}

/// Returns the expected GitHub Release archive name for the current OS & CPU architecture.
pub fn resolve_runtime_pack_name(os: &str, arch: &str) -> Option<String> {
    let norm_os = match os {
        "macos" | "windows" | "linux" => os,
        _ => return None,
    };
    let norm_arch = match arch {
        "aarch64" | "x86_64" => arch,
        _ => return None,
    };
    Some(format!("tracks-runtime-{norm_os}-{norm_arch}.tar.gz"))
}

/// Builds the GitHub Release download base URL for the current app version (overridable via env).
pub fn runtime_pack_base_url() -> String {
    if let Ok(custom) = std::env::var("GUITARIST_TOOLS_RUNTIME_BASE_URL") {
        let trimmed = custom.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let version = env!("CARGO_PKG_VERSION");
    format!("https://github.com/{DEFAULT_RELEASE_REPO}/releases/download/v{version}")
}

/// Streams a URL to `dest_path` atomically, emitting live progress events and returning its SHA-256 hex digest.
pub fn download_file_verified<F>(
    url: &str,
    dest_path: &Path,
    expected_sha256: Option<&str>,
    mut on_progress: F,
) -> Result<String, String>
where
    F: FnMut(u64, u64),
{
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(DOWNLOAD_TIMEOUT_SECS))
        .user_agent(concat!("guitarist.tools/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("Failed to initialize HTTPS client: {e}"))?;

    let mut response = client
        .get(url)
        .send()
        .map_err(|e| format!("Network error downloading {url}: {e}"))?;

    if !response.status().is_success() {
        return Err(format!(
            "Download failed with HTTP {} for {url}",
            response.status().as_u16()
        ));
    }

    let total = response.content_length().unwrap_or(0);
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create download directory: {e}"))?;
    }

    let tmp_path = dest_path.with_extension("download.tmp");
    let mut out_file =
        File::create(&tmp_path).map_err(|e| format!("Failed to create temporary file: {e}"))?;

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_SIZE_BYTES];
    let mut completed: u64 = 0;
    let mut last_emit = Instant::now();
    on_progress(0, total);

    loop {
        let read_n = response
            .read(&mut buf)
            .map_err(|e| format!("Error reading download stream: {e}"))?;
        if read_n == 0 {
            break;
        }
        out_file
            .write_all(&buf[..read_n])
            .map_err(|e| format!("Error writing downloaded bytes: {e}"))?;
        hasher.update(&buf[..read_n]);
        completed += read_n as u64;

        if last_emit.elapsed() >= Duration::from_millis(PROGRESS_EMIT_INTERVAL_MS) {
            on_progress(completed, total);
            last_emit = Instant::now();
        }
    }
    out_file
        .flush()
        .map_err(|e| format!("Failed to flush downloaded file: {e}"))?;
    drop(out_file);
    on_progress(completed, total.max(completed));

    let digest_bytes = hasher.finalize();
    let mut actual_hex = String::with_capacity(digest_bytes.len() * 2);
    for b in digest_bytes {
        use std::fmt::Write;
        let _ = write!(&mut actual_hex, "{b:02x}");
    }
    if let Some(expected) = expected_sha256 {
        let norm_expected = expected.trim().to_ascii_lowercase();
        if actual_hex != norm_expected {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "SHA-256 checksum mismatch (expected {norm_expected}, got {actual_hex})."
            ));
        }
    }

    fs::rename(&tmp_path, dest_path).map_err(|e| format!("Failed to finalize download: {e}"))?;
    Ok(actual_hex)
}

/// Fetches a small UTF-8 text resource (such as a `.sha256` digest file).
pub fn fetch_text(url: &str) -> Result<String, String> {
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("guitarist.tools/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("Failed to initialize HTTPS client: {e}"))?;

    let response = client
        .get(url)
        .send()
        .map_err(|e| format!("Network error fetching {url}: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "HTTP {} fetching {url}",
            response.status().as_u16()
        ));
    }
    response
        .text()
        .map_err(|e| format!("Failed to read response text: {e}"))
}

/// Parses the leading hex digest from standard `sha256sum` output (`<hex>  <filename>`).
pub fn parse_sha256_file(contents: &str) -> Option<String> {
    let token = contents.split_whitespace().next()?;
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(token.to_ascii_lowercase())
    } else {
        None
    }
}

/// Safely extracts a `.tar.gz` archive into `dest_dir`, rejecting any path-traversal entries.
pub fn extract_tar_gz(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Failed to create extraction directory: {e}"))?;
    let file = File::open(archive_path).map_err(|e| format!("Failed to open archive: {e}"))?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);

    let entries = archive
        .entries()
        .map_err(|e| format!("Failed to read tar archive entries: {e}"))?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("Corrupt tar archive entry: {e}"))?;
        let rel_path = entry
            .path()
            .map_err(|e| format!("Invalid archive path: {e}"))?
            .into_owned();
        if rel_path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(format!(
                "Rejected unsafe archive entry path: {}",
                rel_path.display()
            ));
        }
        entry
            .unpack_in(dest_dir)
            .map_err(|e| format!("Failed to unpack {}: {e}", rel_path.display()))?;
    }
    Ok(())
}

/// Attempts to download, SHA-256 verify, and install the CI-built Studio AI Runtime Pack into `<app_data_dir>/runtime/`.
/// Returns the resolved Python executable inside the unpacked pack.
pub fn install_verified_runtime_pack(
    app: &AppHandle,
    storage: &DesktopStorage,
) -> Result<PathBuf, String> {
    let pack_name = resolve_runtime_pack_name(std::env::consts::OS, std::env::consts::ARCH)
        .ok_or_else(|| {
            format!(
                "No pre-built runtime pack defined for {}/{}",
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        })?;

    let base_url = runtime_pack_base_url();
    let archive_url = format!("{base_url}/{pack_name}");
    let sha_url = format!("{archive_url}.sha256");

    let _ = app.emit(
        "tracks:setup-log",
        format!("Checking verified Studio Runtime Pack ({pack_name})..."),
    );

    let sha_contents = fetch_text(&sha_url)?;
    let expected_sha = parse_sha256_file(&sha_contents)
        .ok_or_else(|| "Release SHA-256 manifest was invalid.".to_string())?;

    let runtime_root = storage.data_dir().join("runtime");
    let staging_dir = storage.data_dir().join("runtime-staging");
    let archive_path = storage.data_dir().join(&pack_name);
    let _ = fs::remove_dir_all(&staging_dir);

    let app_for_progress = app.clone();
    download_file_verified(
        &archive_url,
        &archive_path,
        Some(&expected_sha),
        |done, total| {
            let pct = done
                .saturating_mul(100)
                .checked_div(total)
                .map(|p| p.min(100) as u8);
            let mb_done = done / (1024 * 1024);
            let mb_total = total / (1024 * 1024);
            let msg = if total > 0 {
                format!("Downloading verified AI runtime pack ({mb_done} / {mb_total} MB)...")
            } else {
                format!("Downloading verified AI runtime pack ({mb_done} MB)...")
            };
            let _ = app_for_progress.emit("tracks:setup-log", msg);
            let _ = app_for_progress.emit(
                "models:download-progress",
                DownloadProgressEvent {
                    id: "studio-runtime-pack".to_string(),
                    status: "Downloading Studio Runtime Pack".to_string(),
                    completed: done,
                    total,
                    percent: pct,
                },
            );
        },
    )?;

    let _ = app.emit(
        "tracks:setup-log",
        "SHA-256 verified! Unpacking self-contained Python 3.12 + AI engine...",
    );
    extract_tar_gz(&archive_path, &staging_dir)?;
    let _ = fs::remove_file(&archive_path);

    let _ = fs::remove_dir_all(&runtime_root);
    fs::rename(&staging_dir, &runtime_root)
        .map_err(|e| format!("Failed to activate unpacked runtime pack: {e}"))?;

    let py_bin = runtime_pack_python_path(storage);
    if !py_bin.is_file() {
        return Err(format!(
            "Unpacked runtime pack did not contain expected Python binary at {}",
            py_bin.display()
        ));
    }
    Ok(py_bin)
}

/// Returns the expected Python binary path inside `<app_data_dir>/runtime/`.
/// Prefers the new relocatable standalone layout (`runtime/python/...`) and falls back
/// to the legacy venv layout (`runtime/venv/...`) for existing installations.
pub fn runtime_pack_python_path(storage: &DesktopStorage) -> PathBuf {
    resolve_runtime_python_in_root(&storage.data_dir().join("runtime"))
}

/// Resolves the Python executable inside a given unpacked runtime root directory.
pub fn resolve_runtime_python_in_root(runtime_root: &Path) -> PathBuf {
    let candidates = if cfg!(target_os = "windows") {
        vec![
            runtime_root.join("python").join("python.exe"),
            runtime_root.join("venv").join("Scripts").join("python.exe"),
        ]
    } else {
        vec![
            runtime_root.join("python").join("bin").join("python3"),
            runtime_root.join("python").join("bin").join("python"),
            runtime_root.join("venv").join("bin").join("python"),
        ]
    };

    for cand in &candidates {
        if cand.is_file() {
            return cand.clone();
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| runtime_root.join("python"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_platform_runtime_pack_names() {
        assert_eq!(
            resolve_runtime_pack_name("macos", "aarch64").as_deref(),
            Some("tracks-runtime-macos-aarch64.tar.gz")
        );
        assert_eq!(
            resolve_runtime_pack_name("windows", "x86_64").as_deref(),
            Some("tracks-runtime-windows-x86_64.tar.gz")
        );
        assert!(resolve_runtime_pack_name("freebsd", "riscv64").is_none());
    }

    #[test]
    fn parses_standard_sha256_manifest_lines() {
        let valid = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  tracks-runtime-macos-aarch64.tar.gz\n";
        assert_eq!(
            parse_sha256_file(valid).as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
        assert!(parse_sha256_file("not-a-hash file.tar.gz").is_none());
    }

    #[test]
    fn resolves_standalone_python_layout_and_legacy_venv_fallback() {
        let base = std::env::temp_dir().join(format!("gt-rp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // Legacy layout only
        let legacy_py = if cfg!(target_os = "windows") {
            base.join("venv").join("Scripts").join("python.exe")
        } else {
            base.join("venv").join("bin").join("python")
        };
        fs::create_dir_all(legacy_py.parent().unwrap()).unwrap();
        fs::write(&legacy_py, b"stub").unwrap();
        assert_eq!(resolve_runtime_python_in_root(&base), legacy_py);

        // New standalone relocatable layout takes precedence
        let standalone_py = if cfg!(target_os = "windows") {
            base.join("python").join("python.exe")
        } else {
            base.join("python").join("bin").join("python3")
        };
        fs::create_dir_all(standalone_py.parent().unwrap()).unwrap();
        fs::write(&standalone_py, b"stub").unwrap();
        assert_eq!(resolve_runtime_python_in_root(&base), standalone_py);

        let _ = fs::remove_dir_all(&base);
    }
}
