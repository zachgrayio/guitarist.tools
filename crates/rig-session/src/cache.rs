//! Persistent local settings & external plugin scan cache (`rig_settings.json`).
//!
//! Stored under the OS user local-data directory (`guitarist-tools/rig_settings.json`) so
//! VST3/AU plugin lists appear instantly on launch without rescanning every DLL, and audio
//! routing preferences persist across sessions.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rig_core::rig::plugin_host::ExternalPluginDescriptor;
use serde::{Deserialize, Serialize};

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
            selected_driver: None,
            selected_input_device: None,
            selected_output_device: None,
            buffer_frames: None,
            input_channel: None,
            output_pair: None,
        }
    }
}

/// Returns the default path to `rig_settings.json`.
#[must_use]
pub fn default_settings_cache_path() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("guitarist-tools")
        .join("rig_settings.json")
}

#[must_use]
pub fn unix_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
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
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create cache dir {}: {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Could not serialize settings cache: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)
            .map_err(|e| format!("Could not write temp cache {}: {e}", tmp.display()))?;
        if fs::rename(&tmp, path).is_err() {
            // Fallback on Windows if destination is temporarily locked by another handle
            fs::copy(&tmp, path)
                .map_err(|e| format!("Could not update cache {}: {e}", path.display()))?;
            let _ = fs::remove_file(&tmp);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rig_core::rig::plugin_host::ExternalPluginFormat;

    use super::*;

    #[test]
    fn settings_cache_round_trips_plugins_and_audio_prefs() {
        let dir =
            std::env::temp_dir().join(format!("rig_settings_cache_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("rig_settings.json");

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
}
