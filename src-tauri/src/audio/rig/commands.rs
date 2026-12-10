//! Tauri commands for the desktop live rig. Slow work (opening devices, building models and IR
//! convolvers) runs on the blocking pool so the UI thread never waits on it.

use std::path::PathBuf;
use std::sync::Arc;

use rig_session::{
    RigPresetFile, delete_user_preset_in, list_user_presets, overwrite_user_preset_in,
    save_new_user_preset_in, user_presets_dir,
};
use serde::Serialize;
use tauri::State;

use super::chain::RigParams;
use super::engine::{
    LiveRigDriverOption, LiveRigEngine, LiveRigStartConfig, LiveRigStatus, list_live_rig_drivers,
};
use super::pedals::PedalSpec;

async fn blocking<T: Send + 'static>(
    engine: &State<'_, Arc<LiveRigEngine>>,
    what: &str,
    f: impl FnOnce(&LiveRigEngine) -> T + Send + 'static,
) -> Result<T, String> {
    let engine = Arc::clone(engine.inner());
    tauri::async_runtime::spawn_blocking(move || f(&engine))
        .await
        .map_err(|e| format!("Live rig {what} failed: {e}"))
}

#[tauri::command]
pub async fn live_rig_start(
    engine: State<'_, Arc<LiveRigEngine>>,
    config: LiveRigStartConfig,
) -> Result<LiveRigStatus, String> {
    blocking(&engine, "start", move |e| e.start(config)).await?
}

#[tauri::command]
pub async fn live_rig_stop(engine: State<'_, Arc<LiveRigEngine>>) -> Result<(), String> {
    blocking(&engine, "stop", LiveRigEngine::stop).await
}

#[tauri::command]
pub fn live_rig_set_params(
    engine: State<'_, Arc<LiveRigEngine>>,
    params: RigParams,
) -> Result<(), String> {
    engine.set_params(params)
}

/// `modelJson: null` unloads the amp model (signal passes through, as in the browser chain).
#[tauri::command]
pub async fn live_rig_load_model(
    engine: State<'_, Arc<LiveRigEngine>>,
    model_json: Option<String>,
) -> Result<(), String> {
    blocking(&engine, "model load", move |e| e.load_model(model_json)).await?
}

/// IR samples must already be at the running sample rate (the UI decodes them that way).
#[tauri::command]
pub async fn live_rig_set_ir(
    engine: State<'_, Arc<LiveRigEngine>>,
    samples: Option<Vec<f32>>,
    sample_rate: f64,
) -> Result<(), String> {
    blocking(&engine, "IR load", move |e| e.set_ir(samples, sample_rate)).await?
}

/// Enabled pedals in signal-chain order. Reverb IRs are generated here, so it runs off the UI thread.
#[tauri::command]
pub async fn live_rig_set_pedals(
    engine: State<'_, Arc<LiveRigEngine>>,
    pedals: Vec<PedalSpec>,
) -> Result<(), String> {
    blocking(&engine, "pedal update", move |e| e.set_pedals(pedals)).await?
}

#[tauri::command]
pub fn live_rig_set_input_channel(engine: State<'_, Arc<LiveRigEngine>>, channel: u32) {
    engine.set_input_channel(channel);
}

#[tauri::command]
pub fn live_rig_set_output_pair(engine: State<'_, Arc<LiveRigEngine>>, pair: u32) {
    engine.set_output_pair(pair);
}

#[tauri::command]
pub fn live_rig_set_output_open(engine: State<'_, Arc<LiveRigEngine>>, open: bool) {
    engine.set_output_open(open);
}

#[tauri::command]
pub fn live_rig_status(engine: State<'_, Arc<LiveRigEngine>>) -> LiveRigStatus {
    engine.status()
}

#[tauri::command]
pub fn live_rig_list_drivers() -> Vec<LiveRigDriverOption> {
    list_live_rig_drivers()
}

/// A user-saved preset file stored inside the shared `%LOCALAPPDATA%\guitarist-tools\presets\`
/// folder so both the Tauri web app and standalone `rig` (egui / TUI) share the same library.
#[derive(Debug, Clone, Serialize)]
pub struct DesktopUserPresetEntry {
    pub path: String,
    pub name: String,
    pub preset: RigPresetFile,
}

#[tauri::command]
pub async fn rig_list_user_presets() -> Result<Vec<DesktopUserPresetEntry>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let mut entries = Vec::new();
        for item in list_user_presets() {
            if let Ok(raw) = std::fs::read_to_string(&item.path)
                && let Ok(preset) = serde_json::from_str::<RigPresetFile>(&raw)
            {
                entries.push(DesktopUserPresetEntry {
                    path: item.path.to_string_lossy().into_owned(),
                    name: item.name,
                    preset,
                });
            }
        }
        entries
    })
    .await
    .map_err(|e| format!("Failed to list user presets: {e}"))
}

#[tauri::command]
pub async fn rig_save_new_user_preset(
    preset: RigPresetFile,
) -> Result<DesktopUserPresetEntry, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let dir = user_presets_dir();
        let saved_path = save_new_user_preset_in(&dir, &preset)?;
        Ok(DesktopUserPresetEntry {
            path: saved_path.to_string_lossy().into_owned(),
            name: preset.name.clone(),
            preset,
        })
    })
    .await
    .map_err(|e| format!("Failed to save new user preset: {e}"))?
}

/// Overwrites an existing user preset inside `user_presets_dir()`. Refuses any path outside the
/// user presets folder so checked-in/factory presets can never be modified. Preserves VST3
/// `plugins`, `model_path`, `ir_path`, and `metronome` from the existing file if the web UI
/// sends an empty/omitted value.
#[tauri::command]
pub async fn rig_overwrite_user_preset(
    path: String,
    mut preset: RigPresetFile,
) -> Result<DesktopUserPresetEntry, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let dir = user_presets_dir();
        let target = PathBuf::from(&path);
        if let Ok(raw) = std::fs::read_to_string(&target)
            && let Ok(existing) = serde_json::from_str::<RigPresetFile>(&raw)
        {
            if preset.plugins.is_empty() && !existing.plugins.is_empty() {
                preset.plugins = existing.plugins;
            }
            if preset.model_path.is_none() {
                preset.model_path = existing.model_path;
            }
            if preset.ir_path.is_none() {
                preset.ir_path = existing.ir_path;
            }
        }
        overwrite_user_preset_in(&dir, &target, &preset)?;
        Ok(DesktopUserPresetEntry {
            path,
            name: preset.name.clone(),
            preset,
        })
    })
    .await
    .map_err(|e| format!("Failed to overwrite user preset: {e}"))?
}

#[tauri::command]
pub async fn rig_delete_user_preset(path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let dir = user_presets_dir();
        delete_user_preset_in(&dir, &PathBuf::from(path))
    })
    .await
    .map_err(|e| format!("Failed to delete user preset: {e}"))?
}
