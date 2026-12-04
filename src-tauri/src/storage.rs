use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

const STORAGE_CONFIG_FILE: &str = "storage-config.json";
const MANIFEST_FILE: &str = "manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct StorageConfig {
    custom_data_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopStorageInfo {
    pub data_dir: String,
    pub default_data_dir: String,
    pub is_custom_dir: bool,
    pub tracks_dir: String,
    pub models_cache_dir: String,
    pub practice_bytes: u64,
    pub tab_library_bytes: u64,
    pub tracks_bytes: u64,
    pub tracks_job_count: usize,
    pub models_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DataDirManifest {
    app: &'static str,
    format_version: u32,
    description: &'static str,
    files: Vec<&'static str>,
}

/// Manages a portable, human-readable desktop data directory for guitarist.tools.
///
/// Layout:
/// - `manifest.json` — directory format overview
/// - `practice.json` — BPM logs, sessions, curriculum progress, routines, pedalboard, pasted tabs
/// - `tab-library.json` — nested Tab Builder folders & custom tablature documents
/// - `audio-prefs.json` — preferred USB audio interface / amp modeler & channel routing
/// - `tracks/` — SQLite job index + extracted WAV/MP3 stems per song
/// - `models_cache/` — cached open-source ML stem separation weights
/// - `tracks-venv/` — local Python virtual environment for Track Extraction
#[expect(
    clippy::struct_field_names,
    reason = "All three fields store distinct directory paths; the `_dir` suffix keeps them unambiguous"
)]
pub struct DesktopStorage {
    config_dir: PathBuf,
    default_data_dir: PathBuf,
    active_data_dir: RwLock<PathBuf>,
}

impl DesktopStorage {
    pub fn new(config_dir: PathBuf, default_data_dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&config_dir)
            .map_err(|e| format!("Failed to create config directory: {e}"))?;

        let custom_dir = read_storage_config(&config_dir)
            .custom_data_dir
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty());

        let initial_dir = custom_dir.unwrap_or_else(|| default_data_dir.clone());
        ensure_layout(&initial_dir)?;

        Ok(Self {
            config_dir,
            default_data_dir,
            active_data_dir: RwLock::new(initial_dir),
        })
    }

    pub fn data_dir(&self) -> PathBuf {
        self.active_data_dir
            .read()
            .map_or_else(|_| self.default_data_dir.clone(), |guard| guard.clone())
    }

    pub fn tracks_dir(&self) -> PathBuf {
        self.data_dir().join("tracks")
    }

    pub fn models_cache_dir(&self) -> PathBuf {
        self.data_dir().join("models_cache")
    }

    pub fn tracks_venv_dir(&self) -> PathBuf {
        self.data_dir().join("tracks-venv")
    }

    pub fn read_document(&self, doc_key: &str) -> Result<Option<String>, String> {
        let filename = resolve_document_filename(doc_key)?;
        let path = self.data_dir().join(filename);
        if !path.is_file() {
            return Ok(None);
        }
        fs::read_to_string(&path)
            .map(Some)
            .map_err(|e| format!("Failed to read {filename}: {e}"))
    }

    pub fn write_document(&self, doc_key: &str, json_content: &str) -> Result<(), String> {
        let filename = resolve_document_filename(doc_key)?;
        let parsed: serde_json::Value = serde_json::from_str(json_content)
            .map_err(|e| format!("Invalid JSON payload for {filename}: {e}"))?;
        let formatted = serde_json::to_string_pretty(&parsed)
            .map_err(|e| format!("Failed to format {filename}: {e}"))?;

        let dir = self.data_dir();
        ensure_layout(&dir)?;
        atomic_write_string(&dir.join(filename), &formatted)
    }

    pub fn info(&self) -> DesktopStorageInfo {
        let dir = self.data_dir();
        let tracks_dir = dir.join("tracks");
        let models_dir = dir.join("models_cache");

        let practice_bytes = file_len_or_zero(&dir.join("practice.json"));
        let tab_library_bytes = file_len_or_zero(&dir.join("tab-library.json"));
        let audio_prefs_bytes = file_len_or_zero(&dir.join("audio-prefs.json"));
        let tracks_bytes = dir_size_bytes(&tracks_dir);
        let models_bytes = dir_size_bytes(&models_dir);
        let tracks_job_count = count_track_job_dirs(&tracks_dir);

        DesktopStorageInfo {
            data_dir: dir.to_string_lossy().to_string(),
            default_data_dir: self.default_data_dir.to_string_lossy().to_string(),
            is_custom_dir: dir != self.default_data_dir,
            tracks_dir: tracks_dir.to_string_lossy().to_string(),
            models_cache_dir: models_dir.to_string_lossy().to_string(),
            practice_bytes,
            tab_library_bytes,
            tracks_bytes,
            tracks_job_count,
            models_bytes,
            total_bytes: practice_bytes
                + tab_library_bytes
                + audio_prefs_bytes
                + tracks_bytes
                + models_bytes,
        }
    }

    /// Switches the active data directory (or resets to default when `new_dir` is `None`).
    /// Optionally copies portable documents and extracted tracks to the new location.
    pub fn set_custom_data_dir(
        &self,
        new_dir: Option<String>,
        migrate_existing: bool,
    ) -> Result<DesktopStorageInfo, String> {
        let trimmed = new_dir.and_then(|s| {
            let clean = s.trim().to_string();
            if clean.is_empty() { None } else { Some(clean) }
        });

        let target = trimmed.as_ref().map_or_else(
            || self.default_data_dir.clone(),
            |path_str| expand_tilde(path_str),
        );

        ensure_layout(&target)?;
        let current = self.data_dir();

        if migrate_existing && current != target {
            migrate_portable_data(&current, &target)?;
        }

        let cfg = StorageConfig {
            custom_data_dir: trimmed.map(|_| target.to_string_lossy().to_string()),
        };
        write_storage_config(&self.config_dir, &cfg)?;

        if let Ok(mut guard) = self.active_data_dir.write() {
            *guard = target;
        }
        Ok(self.info())
    }
}

/// Opens a file or directory in the native OS file manager (Finder / Explorer / xdg-open).
pub fn reveal_path_in_os(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("Path does not exist: {}", path.display()));
    }

    #[cfg(target_os = "macos")]
    let status = if path.is_file() {
        Command::new("open").args(["-R"]).arg(path).status()
    } else {
        Command::new("open").arg(path).status()
    };

    #[cfg(target_os = "windows")]
    let status = if path.is_file() {
        Command::new("explorer")
            .arg(format!("/select,{}", path.display()))
            .status()
    } else {
        Command::new("explorer").arg(path).status()
    };

    #[cfg(all(unix, not(target_os = "macos")))]
    let status = {
        let target = if path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        Command::new("xdg-open").arg(target).status()
    };

    match status {
        Ok(exit) if exit.success() => Ok(()),
        // Windows explorer.exe routinely exits with code 1 even after successfully opening a window
        #[cfg(target_os = "windows")]
        Ok(exit) if exit.code() == Some(1) => Ok(()),
        Ok(exit) => Err(format!("File manager exited with status {exit}")),
        Err(err) => Err(format!("Could not open file manager: {err}")),
    }
}

fn resolve_document_filename(doc_key: &str) -> Result<&'static str, String> {
    match doc_key {
        "practice" => Ok("practice.json"),
        "tab-library" => Ok("tab-library.json"),
        "audio-prefs" => Ok("audio-prefs.json"),
        _ => Err(format!(
            "Unsupported desktop storage document key: '{doc_key}'"
        )),
    }
}

fn ensure_layout(data_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|e| {
        format!(
            "Failed to create data directory {}: {e}",
            data_dir.display()
        )
    })?;
    fs::create_dir_all(data_dir.join("tracks"))
        .map_err(|e| format!("Failed to create tracks directory: {e}"))?;
    fs::create_dir_all(data_dir.join("models_cache"))
        .map_err(|e| format!("Failed to create models_cache directory: {e}"))?;

    let manifest_path = data_dir.join(MANIFEST_FILE);
    if !manifest_path.exists() {
        let manifest = DataDirManifest {
            app: "guitarist.tools",
            format_version: 1,
            description: "Portable Guitarist Tools Desktop data folder. Back up or sync this entire folder to preserve practice history, custom tabs, audio settings, and extracted stems.",
            files: vec![
                "practice.json",
                "tab-library.json",
                "audio-prefs.json",
                "tracks/",
                "models_cache/",
            ],
        };
        if let Ok(text) = serde_json::to_string_pretty(&manifest) {
            let _ = atomic_write_string(&manifest_path, &text);
        }
    }
    Ok(())
}

fn atomic_write_string(path: &Path, content: &str) -> Result<(), String> {
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, content)
        .map_err(|e| format!("Failed to write temporary file {}: {e}", tmp_path.display()))?;
    fs::rename(&tmp_path, path).map_err(|e| format!("Failed to replace {}: {e}", path.display()))
}

fn read_storage_config(config_dir: &Path) -> StorageConfig {
    let path = config_dir.join(STORAGE_CONFIG_FILE);
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<StorageConfig>(&raw).ok())
        .unwrap_or_default()
}

fn write_storage_config(config_dir: &Path, config: &StorageConfig) -> Result<(), String> {
    let formatted = serde_json::to_string_pretty(config)
        .map_err(|e| format!("Failed to serialize storage config: {e}"))?;
    atomic_write_string(&config_dir.join(STORAGE_CONFIG_FILE), &formatted)
}

fn expand_tilde(input: &str) -> PathBuf {
    if let Some(rest) = input.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(input)
}

fn migrate_portable_data(from_dir: &Path, to_dir: &Path) -> Result<(), String> {
    for filename in ["practice.json", "tab-library.json", "audio-prefs.json"] {
        let src = from_dir.join(filename);
        let dst = to_dir.join(filename);
        if src.is_file() && !dst.exists() {
            fs::copy(&src, &dst).map_err(|e| format!("Failed to migrate {filename}: {e}"))?;
        }
    }

    copy_dir_missing(&from_dir.join("tracks"), &to_dir.join("tracks"))?;
    copy_dir_missing(&from_dir.join("models_cache"), &to_dir.join("models_cache"))?;
    Ok(())
}

fn copy_dir_missing(src: &Path, dst: &Path) -> Result<(), String> {
    if !src.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dst)
        .map_err(|e| format!("Failed to create destination {}: {e}", dst.display()))?;

    let entries =
        fs::read_dir(src).map_err(|e| format!("Failed to scan {}: {e}", src.display()))?;

    for entry in entries.flatten() {
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_missing(&src_path, &dst_path)?;
        } else if src_path.is_file() && !dst_path.exists() {
            fs::copy(&src_path, &dst_path)
                .map_err(|e| format!("Failed to copy {}: {e}", src_path.display()))?;
        }
    }
    Ok(())
}

fn file_len_or_zero(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                dir_size_bytes(&path)
            } else {
                entry.metadata().map_or(0, |m| m.len())
            }
        })
        .sum()
}

fn count_track_job_dirs(tracks_dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(tracks_dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| entry.path().join("stems").is_dir())
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(label: &str) -> PathBuf {
        let unique = format!(
            "gt_storage_test_{}_{}_{}",
            label,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        std::env::temp_dir().join(unique)
    }

    #[test]
    fn writes_reads_and_migrates_portable_desktop_documents() {
        let root = temp_test_dir("roundtrip");
        let config_dir = root.join("config");
        let default_dir = root.join("default_data");
        let custom_dir = root.join("custom_backup_folder");

        let storage = DesktopStorage::new(config_dir.clone(), default_dir.clone())
            .expect("storage initializes cleanly");

        assert!(storage.read_document("practice").unwrap().is_none());
        storage
            .write_document("practice", r#"{"version":2,"bpmLogs":[]}"#)
            .expect("writes practice.json");
        storage
            .write_document("tab-library", r#"{"version":1,"folders":[],"tabs":[]}"#)
            .expect("writes tab-library.json");

        assert!(
            storage
                .read_document("practice")
                .unwrap()
                .unwrap()
                .contains("\"version\": 2")
        );
        assert!(storage.write_document("../escape", "{}").is_err());

        let migrated_info = storage
            .set_custom_data_dir(Some(custom_dir.to_string_lossy().to_string()), true)
            .expect("migrates to custom folder");

        assert!(migrated_info.is_custom_dir);
        assert_eq!(PathBuf::from(&migrated_info.data_dir), custom_dir);
        assert!(custom_dir.join("practice.json").is_file());
        assert!(custom_dir.join("tab-library.json").is_file());
        assert!(custom_dir.join("manifest.json").is_file());

        // Reloading storage from config remembers the custom data directory
        let reloaded = DesktopStorage::new(config_dir, default_dir).expect("reloads custom dir");
        assert_eq!(reloaded.data_dir(), custom_dir);

        let _ = fs::remove_dir_all(&root);
    }
}
