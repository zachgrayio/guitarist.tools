//! Headless view-model, pedal catalog, and audio worker shared by all `rig` frontends
//! (`egui` desktop GUI and `ratatui` terminal UI).

pub mod cache;
pub mod catalog;
pub mod session;
pub mod worker;

pub use cache::{
    RigSettingsCache, SavedUserPreset, default_settings_cache_path, delete_user_preset_in,
    list_user_presets, list_user_presets_in, overwrite_user_preset_in, save_new_user_preset_in,
    user_presets_dir,
};
pub use catalog::{
    DiscoveredAsset, KnobDef, PEDAL_CATALOG, PedalCategory, PedalDef, PedalPosition, PedalSlot,
    PluginSlot, Rgb, RigPresetFile, Tone3000AssetRef, discover_bundled_assets,
    discover_user_library_assets, find_asset_by_stem, find_pedal_def, pedal_sync_meta,
};
pub use session::{
    AMP_NODE_ID, BUFFER_SIZES, CAB_NODE_ID, ChainBlock, FIRST_PEDAL_ID, GATE_NODE_ID, RigSession,
    TunerReadout,
};
pub use worker::{RigController, WorkerEvent, WorkerTask};
