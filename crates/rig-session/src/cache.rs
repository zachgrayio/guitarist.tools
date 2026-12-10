//! Persistent local settings, external plugin scan cache, TONE3000 download index,
//! and protected User Presets library (`%LOCALAPPDATA%/guitarist-tools/presets/`).
//!
//! Factory / checked-in presets are never overwritten; users save new presets into their
//! own local library directory and can freely overwrite or delete those user presets.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rig_core::rig::plugin_host::ExternalPluginDescriptor;
use serde::{Deserialize, Serialize};

use crate::catalog::{RigPresetFile, Tone3000AssetRef};

const CACHE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigSettingsCache {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub plugins_scanned_epoch_secs: Option<u64>,
    #[serde(default)]
    pub installed_plugins: Vec<ExternalPluginDescriptor>,
    /// Index of downloaded TONE3000 NAM/IR files (`normalized_path -> Tone3000AssetRef`).
    #[serde(default)]
    pub tone3000_assets: HashMap<String, Tone3000AssetRef>,
    #[serde(default)]
    pub selected_driver: Option<String>,
    #[serde(default)]
    pub selected_input_device: Option<String>,
    #[serde(default)]
    pub selected_output_device: Option<String>,
    #[serde(default)]
    pub buffer_frames: Option<u32>,
    #[serde(default)]
    pub input_channel: Option<u32>,
    #[serde(default)]
    pub output_pair: Option<u32>,
}

const fn default_version() -> u32 {
    CACHE_VERSION
}

impl Default for RigSettingsCache {
    fn default() -> Self {
        Self {
            version: CACHE_VERSION,
            plugins_scanned_epoch_secs: None,
            installed_plugins: Vec::new(),
            tone3000_assets: HashMap::new(),
            selected_driver: None,
            selected_input_device: None,
            selected_output_device: None,
            buffer_frames: None,
            input_channel: None,
            output_pair: None,
        }
    }
}

/// Normalizes a file path into a consistent lookup key for `tone3000_assets`.
#[must_use]
pub fn normalize_asset_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    if cfg!(target_os = "windows") {
        raw.to_lowercase()
    } else {
        raw
    }
}

/// Root user data directory for `guitarist-tools`.
#[must_use]
pub fn app_data_root() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("guitarist-tools")
}

/// Returns the default path to `rig_settings.json`.
#[must_use]
pub fn default_settings_cache_path() -> PathBuf {
    app_data_root().join("rig_settings.json")
}

/// Returns the user-writable directory where custom presets are stored (`.../presets`).
#[must_use]
pub fn user_presets_dir() -> PathBuf {
    app_data_root().join("presets")
}

#[must_use]
pub fn unix_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create directory {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(value)
        .map_err(|e| format!("Could not serialize JSON: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json)
        .map_err(|e| format!("Could not write temp file {}: {e}", tmp.display()))?;
    if fs::rename(&tmp, path).is_err() {
        fs::copy(&tmp, path)
            .map_err(|e| format!("Could not update file {}: {e}", path.display()))?;
        let _ = fs::remove_file(&tmp);
    }
    Ok(())
}

impl RigSettingsCache {
    /// Loads the settings/plugin cache from the default location, falling back to empty defaults.
    #[must_use]
    pub fn load_default() -> Self {
        Self::load_from(&default_settings_cache_path()).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("Could not read settings cache {}: {e}", path.display()))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("Could not parse settings cache {}: {e}", path.display()))
    }

    /// Saves atomically to the default location (writes a `.tmp` sibling then renames).
    pub fn save_default(&self) -> Result<(), String> {
        self.save_to(&default_settings_cache_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        write_json_atomic(path, self)
    }
}

/// A saved user preset discovered in [`user_presets_dir`].
#[derive(Debug, Clone)]
pub struct SavedUserPreset {
    pub name: String,
    pub path: PathBuf,
    pub preset: RigPresetFile,
}

fn sanitize_preset_slug(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "custom-preset".to_string()
    } else {
        out
    }
}

fn is_path_in_dir(path: &Path, dir: &Path) -> bool {
    let Ok(canon_dir) = fs::canonicalize(dir) else {
        return false;
    };
    let target = if path.exists() {
        fs::canonicalize(path).ok()
    } else {
        path.parent()
            .and_then(|p| fs::canonicalize(p).ok())
            .and_then(|cp| path.file_name().map(|f| cp.join(f)))
    };
    target.is_some_and(|t| t.starts_with(&canon_dir))
}

/// Lists all valid user presets in `dir` sorted alphabetically by preset name.
#[must_use]
pub fn list_user_presets_in(dir: &Path) -> Vec<SavedUserPreset> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_json = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));
        if !is_json || !path.is_file() {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(preset) = serde_json::from_str::<RigPresetFile>(&raw)
        {
            out.push(SavedUserPreset {
                name: preset.name.clone(),
                path,
                preset,
            });
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// Lists all saved user presets in the default [`user_presets_dir`].
#[must_use]
pub fn list_user_presets() -> Vec<SavedUserPreset> {
    list_user_presets_in(&user_presets_dir())
}

/// Saves a brand-new user preset into `dir`, picking a non-colliding filename so existing presets
/// are never clobbered unintentionally.
pub fn save_new_user_preset_in(dir: &Path, preset: &RigPresetFile) -> Result<PathBuf, String> {
    fs::create_dir_all(dir)
        .map_err(|e| format!("Could not create presets dir {}: {e}", dir.display()))?;
    let slug = sanitize_preset_slug(&preset.name);
    let mut candidate = dir.join(format!("{slug}.json"));
    let mut suffix = 2u32;
    while candidate.exists() {
        candidate = dir.join(format!("{slug}-{suffix}.json"));
        suffix += 1;
    }
    write_json_atomic(&candidate, preset)?;
    Ok(candidate)
}

/// Overwrites an existing user preset ONLY if `path` resides inside `dir` (prevents overwriting
/// checked-in/factory presets).
pub fn overwrite_user_preset_in(
    dir: &Path,
    path: &Path,
    preset: &RigPresetFile,
) -> Result<(), String> {
    if !is_path_in_dir(path, dir) {
        return Err(
            "Refusing to overwrite preset outside the User Presets folder — use Save As New instead."
                .into(),
        );
    }
    write_json_atomic(path, preset)
}

/// Deletes a user preset ONLY if `path` resides inside `dir`.
pub fn delete_user_preset_in(dir: &Path, path: &Path) -> Result<(), String> {
    if !is_path_in_dir(path, dir) {
        return Err("Refusing to delete preset outside the User Presets folder.".into());
    }
    fs::remove_file(path).map_err(|e| format!("Could not delete preset {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use rig_core::metronome::MetronomeConfig;
    use rig_core::rig::chain::RigParams;
    use rig_core::rig::plugin_host::ExternalPluginFormat;

    use super::*;

    #[test]
    fn settings_cache_round_trips_plugins_tone3000_and_audio_prefs() {
        let dir =
            std::env::temp_dir().join(format!("rig_settings_cache_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("rig_settings.json");

        let mut tone3000_assets = HashMap::new();
        tone3000_assets.insert(
            "c:/users/test/models/mesa-iic.nam".into(),
            Tone3000AssetRef {
                tone_id: 1234,
                model_id: 5678,
                tone_title: "Mesa Mark IIC+".into(),
                model_name: "Lead Channel".into(),
                creator: "toneguy".into(),
                format: "nam".into(),
                download_url: Some("https://tone3000.com/dl/5678.nam".into()),
            },
        );

        let cache = RigSettingsCache {
            version: CACHE_VERSION,
            plugins_scanned_epoch_secs: Some(1_796_868_000),
            installed_plugins: vec![ExternalPluginDescriptor {
                name: "ValhallaSupermassive".into(),
                manufacturer: "Valhalla DSP, LLC".into(),
                path: "C:/Program Files/Common Files/VST3/ValhallaSupermassive.vst3".into(),
                unique_id: "565354734D617376616C68616C6C6173".into(),
                plugin_type: "Effect".into(),
                format: ExternalPluginFormat::Vst3,
            }],
            tone3000_assets,
            selected_driver: Some("asio:Universal Audio Volt".into()),
            selected_input_device: None,
            selected_output_device: None,
            buffer_frames: Some(64),
            input_channel: Some(1),
            output_pair: Some(0),
        };

        cache.save_to(&path).expect("save cache");
        let loaded = RigSettingsCache::load_from(&path).expect("load cache");
        assert_eq!(loaded, cache);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_presets_save_new_overwrite_and_reject_outside_paths() {
        let dir =
            std::env::temp_dir().join(format!("rig_user_presets_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let presets_dir = dir.join("presets");
        let outside = dir.join("checked_in_factory.json");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(&outside, "{}").expect("write outside");

        let mut preset = RigPresetFile {
            name: "My Petrucci Lead".into(),
            params: RigParams::default(),
            pedals: Vec::new(),
            plugins: Vec::new(),
            model_path: None,
            model_id: None,
            model_tone3000: Some(Tone3000AssetRef {
                tone_id: 99,
                model_id: 420,
                tone_title: "JP2C Red".into(),
                model_name: "Lead".into(),
                creator: "zach".into(),
                format: "nam".into(),
                download_url: None,
            }),
            ir_path: None,
            ir_id: None,
            ir_tone3000: None,
            pickup: None,
            double_track: None,
            metronome: MetronomeConfig::default(),
        };

        let p1 = save_new_user_preset_in(&presets_dir, &preset).expect("save first");
        let p2 = save_new_user_preset_in(&presets_dir, &preset).expect("save second");
        assert_ne!(
            p1, p2,
            "duplicate name should create a new file without clobbering"
        );

        preset.params.volume = 1.1;
        overwrite_user_preset_in(&presets_dir, &p1, &preset).expect("overwrite own user preset");
        assert!(
            overwrite_user_preset_in(&presets_dir, &outside, &preset).is_err(),
            "must refuse overwriting files outside user presets dir"
        );

        let listed = list_user_presets_in(&presets_dir);
        assert_eq!(listed.len(), 2);
        assert_eq!(
            listed[0].preset.model_tone3000.as_ref().map(|r| r.model_id),
            Some(420)
        );

        delete_user_preset_in(&presets_dir, &p2).expect("delete user preset");
        assert_eq!(list_user_presets_in(&presets_dir).len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }
}
