//! Resolution of bundled standalone sidecar binaries (`ffmpeg`, `ffprobe`).
//!
//! Search precedence:
//!   1. Bundled app resources (`<resource_dir>/sidecars/`)
//!   2. Local dev checkout (`<manifest_dir>/sidecars/`)
//!   3. App-managed data directory (`<app_data_dir>/bin/`)
//!   4. System `PATH` fallback

use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager};

use crate::storage::DesktopStorage;

/// Returns the platform-appropriate executable filename (appending `.exe` on Windows).
pub fn binary_filename(base_name: &str) -> String {
    if cfg!(target_os = "windows") && !base_name.to_ascii_lowercase().ends_with(".exe") {
        format!("{base_name}.exe")
    } else {
        base_name.to_string()
    }
}

/// Returns candidate directories containing bundled or app-managed sidecar binaries, highest priority first.
pub fn sidecar_search_dirs(app: &AppHandle, storage: &DesktopStorage) -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Ok(res_dir) = app.path().resource_dir() {
        let bundled = res_dir.join("sidecars");
        if bundled.is_dir() {
            dirs.push(bundled);
        }
    }

    let dev_sidecars = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("sidecars");
    if dev_sidecars.is_dir() && !dirs.iter().any(|d| d == &dev_sidecars) {
        dirs.push(dev_sidecars);
    }

    let app_bin = storage.data_dir().join("bin");
    if app_bin.is_dir() {
        dirs.push(app_bin);
    }

    dirs
}

/// Resolves a sidecar executable (e.g. `ffmpeg`, `ffprobe`, `llama-server`) from bundled resources
/// or app-local bin directories before falling back to system PATH.
pub fn resolve_bundled_sidecar(
    app: &AppHandle,
    storage: &DesktopStorage,
    base_name: &str,
) -> Option<PathBuf> {
    let bin_name = binary_filename(base_name);
    for dir in sidecar_search_dirs(app, storage) {
        let candidate = dir.join(&bin_name);
        if is_valid_binary(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Prepends any discovered bundled sidecar directories to an existing PATH string.
pub fn prepend_sidecar_dirs_to_path(base_path: &str, dirs: &[PathBuf]) -> String {
    let sep = if cfg!(target_os = "windows") {
        ';'
    } else {
        ':'
    };
    let mut parts: Vec<String> = Vec::new();
    for dir in dirs {
        let rendered = dir.to_string_lossy().to_string();
        if !rendered.is_empty() && !parts.iter().any(|p| p.eq_ignore_ascii_case(&rendered)) {
            parts.push(rendered);
        }
    }
    if !base_path.is_empty() {
        parts.push(base_path.to_string());
    }
    parts.join(&sep.to_string())
}

/// Returns true when the given path points to a readable, non-empty executable file.
pub fn is_valid_binary(path: &Path) -> bool {
    path.is_file() && std::fs::metadata(path).is_ok_and(|m| m.len() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepends_sidecar_dirs_before_existing_path() {
        let dirs = vec![PathBuf::from("/app/sidecars"), PathBuf::from("/app/bin")];
        let joined = prepend_sidecar_dirs_to_path("/usr/bin:/bin", &dirs);
        let sep = if cfg!(target_os = "windows") {
            ';'
        } else {
            ':'
        };
        assert_eq!(
            joined,
            format!("/app/sidecars{sep}/app/bin{sep}/usr/bin:/bin")
        );
    }

    #[test]
    fn binary_filename_respects_platform() {
        let name = binary_filename("ffmpeg");
        #[cfg(target_os = "windows")]
        assert_eq!(name, "ffmpeg.exe");
        #[cfg(not(target_os = "windows"))]
        assert_eq!(name, "ffmpeg");
    }
}
