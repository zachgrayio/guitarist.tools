//! Optional external audio plugin hosting (VST3 on Windows/Linux/macOS, `AudioUnit` on macOS/iOS)
//! backed by `rack` when compiled with `--features plugins`.
//!
//! When compiled without the `plugins` feature, all metadata/spec DTOs remain available so the
//! rest of the workspace compiles cleanly without `CMake` or the Steinberg VST3 SDK.

use serde::{Deserialize, Serialize};

#[cfg(feature = "plugins")]
use super::chain::MAX_BLOCK;

/// Dedicated persistent STA Win32 UI thread for VST3 plugin lifecycle (`scan`, `load`, `open`,
/// `close`, `drop`) so JUCE/commercial VST3 plugins always see one consistent message-pumping thread.
#[cfg(all(feature = "plugins", not(target_vendor = "apple")))]
mod vst3_ui_thread {
    use std::sync::OnceLock;
    use std::thread;
    use std::time::Duration;

    use crossbeam_channel::{Sender, bounded, unbounded};

    type UiJob = Box<dyn FnOnce() + Send + 'static>;

    fn sender() -> &'static Sender<UiJob> {
        static TX: OnceLock<Sender<UiJob>> = OnceLock::new();
        TX.get_or_init(|| {
            let (tx, rx) = unbounded::<UiJob>();
            let _ = thread::Builder::new()
                .name("rig-vst3-ui".into())
                .spawn(move || {
                    loop {
                        rack::vst3::Vst3GuiHandle::pump_events();
                        while let Ok(job) = rx.try_recv() {
                            job();
                            rack::vst3::Vst3GuiHandle::pump_events();
                        }
                        thread::sleep(Duration::from_millis(8));
                    }
                });
            tx
        })
    }

    pub fn run_sync<R, F>(f: F) -> Result<R, String>
    where
        R: Send + 'static,
        F: FnOnce() -> R + Send + 'static,
    {
        let (reply_tx, reply_rx) = bounded::<R>(1);
        sender()
            .send(Box::new(move || {
                let _ = reply_tx.send(f());
            }))
            .map_err(|_| "VST3 UI thread is unavailable.".to_string())?;
        reply_rx
            .recv()
            .map_err(|_| "VST3 UI thread did not reply.".to_string())
    }

    pub fn run_async<F>(f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let _ = sender().send(Box::new(f));
    }
}

/// Host format of an external audio plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExternalPluginFormat {
    #[default]
    Vst3,
    AudioUnit,
}

impl ExternalPluginFormat {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Vst3 => "VST3",
            Self::AudioUnit => "AU",
        }
    }
}

/// Discovered plugin metadata returned by [`scan_external_plugins`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPluginDescriptor {
    pub name: String,
    pub manufacturer: String,
    pub path: String,
    pub unique_id: String,
    pub plugin_type: String,
    pub format: ExternalPluginFormat,
}

/// A single normalized (`0.0..=1.0`) parameter exposed by a loaded external plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPluginParamInfo {
    pub index: usize,
    pub name: String,
    pub unit: String,
    pub default_value: f32,
    pub value: f32,
}

/// A factory preset exposed by a loaded external plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPluginPresetInfo {
    pub index: usize,
    pub preset_number: i32,
    pub name: String,
}

/// Full metadata returned when a plugin instance is loaded and initialized.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPluginMeta {
    pub slot_id: u64,
    pub name: String,
    pub manufacturer: String,
    pub format: ExternalPluginFormat,
    pub input_channels: usize,
    pub output_channels: usize,
    pub params: Vec<ExternalPluginParamInfo>,
    pub presets: Vec<ExternalPluginPresetInfo>,
}

/// Serializable specification of a hosted plugin slot in the rig chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPluginSpec {
    pub slot_id: u64,
    pub path: String,
    pub unique_id: String,
    pub name: String,
    pub manufacturer: String,
    pub format: ExternalPluginFormat,
    /// Optional factory preset number applied on load.
    #[serde(default)]
    pub preset_number: Option<i32>,
    /// Optional raw VST3/AU binary state blob restored on load/audio-restart before param overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_bytes: Option<Vec<u8>>,
    /// Normalized parameter overrides `(param_index, value)` applied on load/replay.
    #[serde(default)]
    pub params: Vec<(usize, f32)>,
}

/// Returns `true` when this binary was built with `--features plugins`.
#[must_use]
pub const fn plugins_supported() -> bool {
    cfg!(feature = "plugins")
}

/// Thread-safe handle to open/close a hosted plugin's native editor window (Win32 HWND for VST3).
#[derive(Clone)]
pub struct ExternalPluginGuiHandle {
    #[cfg(all(feature = "plugins", not(target_vendor = "apple")))]
    inner: rack::vst3::Vst3GuiHandle,
}

impl ExternalPluginGuiHandle {
    /// Opens (or brings to front) the plugin's native UI window on the dedicated VST3 UI thread.
    pub fn open(&self) -> Result<(), String> {
        #[cfg(all(feature = "plugins", not(target_vendor = "apple")))]
        {
            let inner = self.inner.clone();
            vst3_ui_thread::run_sync(move || {
                inner
                    .open()
                    .map_err(|e| format!("Could not open plugin UI: {e}"))
            })?
        }
        #[cfg(not(all(feature = "plugins", not(target_vendor = "apple"))))]
        {
            Err(
                "Native VST3 editor UI requires a Windows/desktop build with `--features plugins`"
                    .into(),
            )
        }
    }

    /// Closes the plugin's native UI window if currently open.
    #[cfg_attr(
        not(all(feature = "plugins", not(target_vendor = "apple"))),
        expect(
            clippy::missing_const_for_fn,
            reason = "Calls non-const VST3 UI thread bridge when plugins feature is enabled"
        )
    )]
    pub fn close(&self) {
        #[cfg(all(feature = "plugins", not(target_vendor = "apple")))]
        {
            let inner = self.inner.clone();
            let _ = vst3_ui_thread::run_sync(move || inner.close());
        }
    }

    /// Returns `true` while the plugin's native UI window is open.
    #[must_use]
    #[cfg_attr(
        not(all(feature = "plugins", not(target_vendor = "apple"))),
        expect(
            clippy::missing_const_for_fn,
            reason = "Reads atomic open state when plugins feature is enabled"
        )
    )]
    pub fn is_open(&self) -> bool {
        #[cfg(all(feature = "plugins", not(target_vendor = "apple")))]
        {
            self.inner.is_open()
        }
        #[cfg(not(all(feature = "plugins", not(target_vendor = "apple"))))]
        {
            false
        }
    }

    /// Drains `(param_index, normalized_value)` edits made inside the plugin's native editor UI.
    #[must_use]
    #[cfg_attr(
        not(all(feature = "plugins", not(target_vendor = "apple"))),
        expect(
            clippy::missing_const_for_fn,
            reason = "Drains FFI parameter queue when plugins feature is enabled"
        )
    )]
    pub fn drain_param_updates(&self) -> Vec<(usize, f32)> {
        #[cfg(all(feature = "plugins", not(target_vendor = "apple")))]
        {
            self.inner.drain_param_updates()
        }
        #[cfg(not(all(feature = "plugins", not(target_vendor = "apple"))))]
        {
            Vec::new()
        }
    }

    /// Snapshots the live plugin's full binary state (component + controller) on the UI thread.
    pub fn get_state(&self) -> Result<Vec<u8>, String> {
        #[cfg(all(feature = "plugins", not(target_vendor = "apple")))]
        {
            let inner = self.inner.clone();
            vst3_ui_thread::run_sync(move || {
                inner
                    .get_state()
                    .map_err(|e| format!("Could not read plugin state: {e}"))
            })?
        }
        #[cfg(not(all(feature = "plugins", not(target_vendor = "apple"))))]
        {
            Err("Plugin state snapshot requires `--features plugins`".into())
        }
    }
}

/// Scans standard system locations for installed VST3 (Windows/Linux) or `AudioUnit` (macOS) plugins.
#[cfg(feature = "plugins")]
pub fn scan_external_plugins() -> Result<Vec<ExternalPluginDescriptor>, String> {
    #[cfg(not(target_vendor = "apple"))]
    {
        vst3_ui_thread::run_sync(scan_external_plugins_on_current_thread)?
    }
    #[cfg(target_vendor = "apple")]
    {
        scan_external_plugins_on_current_thread()
    }
}

#[cfg(feature = "plugins")]
fn scan_external_plugins_on_current_thread() -> Result<Vec<ExternalPluginDescriptor>, String> {
    use rack::prelude::*;

    let scanner = Scanner::new().map_err(|e| format!("Failed to create plugin scanner: {e}"))?;
    let raw = scanner
        .scan()
        .map_err(|e| format!("Plugin scan failed: {e}"))?;

    let format = if cfg!(target_vendor = "apple") {
        ExternalPluginFormat::AudioUnit
    } else {
        ExternalPluginFormat::Vst3
    };

    let mut out: Vec<ExternalPluginDescriptor> = raw
        .into_iter()
        .map(|info| {
            let plugin_type = match info.plugin_type {
                PluginType::Effect => "Effect",
                PluginType::Instrument => "Instrument",
                PluginType::Analyzer => "Analyzer",
                PluginType::Spatial => "Spatial",
                _ => "Other",
            }
            .to_string();
            ExternalPluginDescriptor {
                name: info.name,
                manufacturer: info.manufacturer,
                path: info.path.to_string_lossy().into_owned(),
                unique_id: info.unique_id,
                plugin_type,
                format,
            }
        })
        .collect();

    out.sort_by(|a, b| {
        let a_fx = a.plugin_type != "Effect";
        let b_fx = b.plugin_type != "Effect";
        a_fx.cmp(&b_fx)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(out)
}

#[cfg(not(feature = "plugins"))]
pub fn scan_external_plugins() -> Result<Vec<ExternalPluginDescriptor>, String> {
    Err(
        "External plugin hosting is disabled in this build (rebuild with --features plugins)"
            .into(),
    )
}

/// Musical transport snapshot pushed into hosted VST3 plugins on every audio block so
/// tempo-synced delays/reverbs/modulators (1/8, 1/8D, 1/16, etc.) lock to the host metronome.
#[derive(Debug, Clone, Copy)]
pub struct HostTransport {
    pub tempo_bpm: f64,
    pub time_sig_num: i32,
    pub time_sig_den: i32,
    pub playing: bool,
    pub project_time_samples: i64,
    pub project_time_music: f64,
    pub bar_position_music: f64,
}

/// A loaded, initialized plugin instance ready for zero-allocation real-time audio processing.
#[cfg(feature = "plugins")]
pub struct HostedPlugin {
    slot_id: u64,
    plugin: Option<rack::Plugin>,
    input_channels: usize,
    output_channels: usize,
    in_bufs: Vec<[f32; MAX_BLOCK]>,
    out_bufs: Vec<[f32; MAX_BLOCK]>,
}

#[cfg(feature = "plugins")]
impl Drop for HostedPlugin {
    fn drop(&mut self) {
        if let Some(plugin) = self.plugin.take() {
            #[cfg(not(target_vendor = "apple"))]
            vst3_ui_thread::run_async(move || drop(plugin));
            #[cfg(target_vendor = "apple")]
            drop(plugin);
        }
    }
}

#[cfg(not(feature = "plugins"))]
pub struct HostedPlugin {
    slot_id: u64,
}

#[cfg(feature = "plugins")]
impl HostedPlugin {
    /// Loads and initializes an external plugin off the audio thread, returning both the live
    /// instance and its UI metadata (parameters + presets).
    pub fn load(
        spec: &ExternalPluginSpec,
        sample_rate: f64,
    ) -> Result<(Self, ExternalPluginMeta), String> {
        #[cfg(not(target_vendor = "apple"))]
        {
            let spec_owned = spec.clone();
            vst3_ui_thread::run_sync(move || {
                Self::load_on_current_thread(&spec_owned, sample_rate)
            })?
        }
        #[cfg(target_vendor = "apple")]
        {
            Self::load_on_current_thread(spec, sample_rate)
        }
    }

    fn load_on_current_thread(
        spec: &ExternalPluginSpec,
        sample_rate: f64,
    ) -> Result<(Self, ExternalPluginMeta), String> {
        use std::path::PathBuf;

        use rack::prelude::*;

        let scanner =
            Scanner::new().map_err(|e| format!("Failed to create plugin scanner: {e}"))?;
        let info = PluginInfo::new(
            spec.name.clone(),
            spec.manufacturer.clone(),
            0,
            PluginType::Effect,
            PathBuf::from(&spec.path),
            spec.unique_id.clone(),
        );
        let mut plugin = scanner
            .load(&info)
            .map_err(|e| format!("Failed to load plugin '{}': {e}", spec.name))?;
        let sr = sample_rate.max(8_000.0);
        plugin
            .initialize(sr, MAX_BLOCK)
            .map_err(|e| format!("Failed to initialize plugin '{}': {e}", spec.name))?;

        if let Some(ref state) = spec.state_bytes
            && !state.is_empty()
        {
            let _ = plugin.set_state(state);
        } else {
            if let Some(preset_num) = spec.preset_number {
                let _ = plugin.load_preset(preset_num);
            }
            for &(idx, val) in &spec.params {
                let _ = plugin.set_parameter(idx, val.clamp(0.0, 1.0));
            }
        }

        let input_channels = plugin.input_channels();
        let output_channels = plugin.output_channels();

        let param_count = plugin.parameter_count();
        let mut params = Vec::with_capacity(param_count);
        for i in 0..param_count {
            if let Ok(pinfo) = plugin.parameter_info(i) {
                let value = plugin.get_parameter(i).unwrap_or(pinfo.default);
                params.push(ExternalPluginParamInfo {
                    index: i,
                    name: pinfo.name,
                    unit: pinfo.unit,
                    default_value: pinfo.default,
                    value: value.clamp(0.0, 1.0),
                });
            }
        }

        let preset_count = plugin.preset_count().unwrap_or(0);
        let mut presets = Vec::with_capacity(preset_count);
        for i in 0..preset_count {
            if let Ok(pr) = plugin.preset_info(i) {
                let name = pr.name.trim();
                if !name.is_empty() {
                    presets.push(ExternalPluginPresetInfo {
                        index: pr.index,
                        preset_number: pr.preset_number,
                        name: name.to_string(),
                    });
                }
            }
        }

        let in_bufs = vec![[0.0_f32; MAX_BLOCK]; input_channels];
        let out_bufs = vec![[0.0_f32; MAX_BLOCK]; output_channels];

        let meta = ExternalPluginMeta {
            slot_id: spec.slot_id,
            name: spec.name.clone(),
            manufacturer: spec.manufacturer.clone(),
            format: spec.format,
            input_channels,
            output_channels,
            params,
            presets,
        };

        Ok((
            Self {
                slot_id: spec.slot_id,
                plugin: Some(plugin),
                input_channels,
                output_channels,
                in_bufs,
                out_bufs,
            },
            meta,
        ))
    }

    #[must_use]
    pub const fn slot_id(&self) -> u64 {
        self.slot_id
    }

    /// Returns a thread-safe handle to open/close this plugin's native editor window.
    #[must_use]
    pub fn gui_handle(&self) -> Option<ExternalPluginGuiHandle> {
        #[cfg(not(target_vendor = "apple"))]
        {
            self.plugin
                .as_ref()
                .and_then(rack::Plugin::gui_handle)
                .map(|inner| ExternalPluginGuiHandle { inner })
        }
        #[cfg(target_vendor = "apple")]
        {
            None
        }
    }

    pub fn set_parameter(&mut self, index: usize, value: f32) {
        use rack::PluginInstance;
        if let Some(plugin) = self.plugin.as_mut() {
            let _ = plugin.set_parameter(index, value.clamp(0.0, 1.0));
        }
    }

    pub fn load_preset(&mut self, preset_number: i32) {
        use rack::PluginInstance;
        if let Some(plugin) = self.plugin.as_mut() {
            let _ = plugin.load_preset(preset_number);
        }
    }

    /// Pushes current host BPM, time signature, and beat/bar phase into the plugin's
    /// VST3 `ProcessContext`. Zero allocations, lock-free on the real-time audio thread.
    #[cfg_attr(
        target_vendor = "apple",
        expect(
            clippy::missing_const_for_fn,
            reason = "Calls VST3 set_transport on non-Apple targets"
        )
    )]
    pub fn set_transport(&mut self, transport: HostTransport) {
        #[cfg(not(target_vendor = "apple"))]
        if let Some(plugin) = self.plugin.as_mut() {
            plugin.set_transport(
                transport.tempo_bpm,
                transport.time_sig_num,
                transport.time_sig_den,
                transport.playing,
                transport.project_time_samples,
                transport.project_time_music,
                transport.bar_position_music,
            );
        }
        #[cfg(target_vendor = "apple")]
        let _ = transport;
    }

    /// Processes a mono block in-place (for pre-amp grid slots). Zero allocations.
    pub fn process_mono(&mut self, io: &mut [f32]) {
        let n = io.len().min(MAX_BLOCK);
        if n == 0 || self.input_channels == 0 || self.output_channels == 0 {
            return;
        }
        for buf in &mut self.in_bufs {
            buf[..n].copy_from_slice(&io[..n]);
        }
        if !self.run_plugin(n) {
            return;
        }
        if self.output_channels == 1 {
            for (dst, &s) in io[..n].iter_mut().zip(&self.out_bufs[0][..n]) {
                *dst = sanitize_sample(s);
            }
        } else {
            for (i, dst) in io[..n].iter_mut().enumerate() {
                let l = sanitize_sample(self.out_bufs[0][i]);
                let r = sanitize_sample(self.out_bufs[1][i]);
                *dst = f32::midpoint(l, r);
            }
        }
    }

    /// Processes a stereo block in-place (for post-amp grid slots). Zero allocations.
    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len()).min(MAX_BLOCK);
        if n == 0 || self.input_channels == 0 || self.output_channels == 0 {
            return;
        }
        if self.input_channels == 1 {
            for i in 0..n {
                self.in_bufs[0][i] = f32::midpoint(left[i], right[i]);
            }
        } else {
            self.in_bufs[0][..n].copy_from_slice(&left[..n]);
            self.in_bufs[1][..n].copy_from_slice(&right[..n]);
            for ch in self.in_bufs.iter_mut().skip(2) {
                ch[..n].fill(0.0);
            }
        }
        if !self.run_plugin(n) {
            return;
        }
        if self.output_channels == 1 {
            for i in 0..n {
                let s = sanitize_sample(self.out_bufs[0][i]);
                left[i] = s;
                right[i] = s;
            }
        } else {
            for i in 0..n {
                left[i] = sanitize_sample(self.out_bufs[0][i]);
                right[i] = sanitize_sample(self.out_bufs[1][i]);
            }
        }
    }

    fn run_plugin(&mut self, n: usize) -> bool {
        use rack::PluginInstance;

        let in_ch = self.input_channels;
        let out_ch = self.output_channels;
        if in_ch > 4 || out_ch > 4 {
            return false;
        }

        // Build stack-only input slice array (zero heap allocations).
        let i0: &[f32] = self.in_bufs.first().map_or(&[], |b| &b[..n]);
        let i1: &[f32] = self.in_bufs.get(1).map_or(&[], |b| &b[..n]);
        let i2: &[f32] = self.in_bufs.get(2).map_or(&[], |b| &b[..n]);
        let i3: &[f32] = self.in_bufs.get(3).map_or(&[], |b| &b[..n]);
        let in_all = [i0, i1, i2, i3];
        let inputs = &in_all[..in_ch];

        let Some(plugin) = self.plugin.as_mut() else {
            return false;
        };
        let res = match self.out_bufs.as_mut_slice() {
            [o0] => plugin.process(inputs, &mut [&mut o0[..n]], n),
            [o0, o1] => plugin.process(inputs, &mut [&mut o0[..n], &mut o1[..n]], n),
            [o0, o1, o2] => {
                plugin.process(inputs, &mut [&mut o0[..n], &mut o1[..n], &mut o2[..n]], n)
            }
            [o0, o1, o2, o3] => plugin.process(
                inputs,
                &mut [&mut o0[..n], &mut o1[..n], &mut o2[..n], &mut o3[..n]],
                n,
            ),
            _ => return false,
        };
        res.is_ok()
    }
}

#[cfg(feature = "plugins")]
#[inline]
const fn sanitize_sample(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-16.0, 16.0)
    } else {
        0.0
    }
}

#[cfg(not(feature = "plugins"))]
impl HostedPlugin {
    pub fn load(
        _spec: &ExternalPluginSpec,
        _sample_rate: f64,
    ) -> Result<(Self, ExternalPluginMeta), String> {
        Err(
            "External plugin hosting is disabled in this build (rebuild with --features plugins)"
                .into(),
        )
    }

    #[must_use]
    pub const fn slot_id(&self) -> u64 {
        self.slot_id
    }

    #[must_use]
    pub const fn gui_handle(&self) -> Option<ExternalPluginGuiHandle> {
        None
    }

    pub const fn set_parameter(&mut self, _index: usize, _value: f32) {}

    pub const fn load_preset(&mut self, _preset_number: i32) {}

    pub const fn set_transport(&mut self, _transport: HostTransport) {}

    pub const fn process_mono(&mut self, _io: &mut [f32]) {}

    pub const fn process_stereo(&mut self, _left: &mut [f32], _right: &mut [f32]) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_labels_and_spec_roundtrip() {
        assert_eq!(ExternalPluginFormat::Vst3.label(), "VST3");
        assert_eq!(ExternalPluginFormat::AudioUnit.label(), "AU");

        let spec = ExternalPluginSpec {
            slot_id: 42,
            path: "C:/Program Files/Common Files/VST3/ValhallaSupermassive.vst3".into(),
            unique_id: "565354734D617376616C68616C6C6173".into(),
            name: "ValhallaSupermassive".into(),
            manufacturer: "Valhalla DSP, LLC".into(),
            format: ExternalPluginFormat::Vst3,
            preset_number: Some(1),
            state_bytes: None,
            params: vec![(0, 0.5), (1, 0.25)],
        };
        let json = serde_json::to_string(&spec).expect("serialize");
        let parsed: ExternalPluginSpec = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, spec);
    }
}
