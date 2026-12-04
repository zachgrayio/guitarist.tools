//! Desktop live rig: interface input → amp (NAM) + cab → interface output, run natively so the
//! webview stays out of the signal path. The UI only sends settings, models and IRs.

#[cfg(target_os = "windows")]
pub mod asio;
pub mod chain;
pub mod commands;
pub mod compressor;
pub mod convolver;
pub mod engine;
pub mod filters;
pub mod gate;
pub mod modulation;
pub mod pedals;
pub mod resampler;
pub mod ring;
pub mod shaper;
#[cfg(target_os = "windows")]
pub mod wasapi;
