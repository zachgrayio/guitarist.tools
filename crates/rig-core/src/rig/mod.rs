//! Desktop live rig: interface input → noise gate → pre-amp pedals → NAM amp + cab IR →
//! post-amp pedals → interface output.

#[cfg(target_os = "windows")]
pub mod asio;
pub mod chain;
pub mod compressor;
pub mod convolver;
pub mod engine;
pub mod filters;
pub mod gate;
pub mod modulation;
pub mod pedals;
pub mod plugin_host;
pub mod resampler;
pub mod ring;
pub mod shaper;
#[cfg(target_os = "windows")]
pub mod wasapi;
