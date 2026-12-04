//! Tauri commands for the desktop live rig. Slow work (opening devices, building models and IR
//! convolvers) runs on the blocking pool so the UI thread never waits on it.

use std::sync::Arc;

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
