//! Desktop live rig: interface input → amp (NAM) + cab → interface output, run natively so the
//! webview stays out of the signal path. The UI only sends settings, models and IRs.

pub use rig_core::rig::*;

pub mod commands;
