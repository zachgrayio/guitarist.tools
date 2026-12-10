//! Stompbox catalog, hardware colors, bundled NAM/IR discovery, and rig presets.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use rig_core::metronome::{MetronomeConfig, NoteDuration};
use rig_core::rig::chain::RigParams;
use rig_core::rig::pedals::{PedalSpec, RigVoicing};
use rig_core::rig::plugin_host::{
    ExternalPluginDescriptor, ExternalPluginFormat, ExternalPluginParamInfo,
    ExternalPluginPresetInfo, ExternalPluginSpec,
};
use serde::{Deserialize, Serialize};

/// UI-agnostic 8-bit RGB color tuple converted by `egui` (`Color32`) or `ratatui` (`Color::Rgb`).
pub type Rgb = [u8; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PedalPosition {
    Pre,
    Post,
}

impl PedalPosition {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pre => "pre",
            Self::Post => "post",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PedalCategory {
    Dynamics,
    Drive,
    Modulation,
}

impl PedalCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dynamics => "Dynamics & EQ",
            Self::Drive => "Overdrive & Fuzz",
            Self::Modulation => "Modulation & Time",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct KnobDef {
    pub key: &'static str,
    pub label: &'static str,
    pub min: f64,
    pub max: f64,
    pub default_value: f64,
    pub unit: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct PedalDef {
    pub kind: &'static str,
    pub brand: &'static str,
    pub name: &'static str,
    pub model_code: &'static str,
    pub category: PedalCategory,
    pub default_position: PedalPosition,
    pub body_rgb: [u8; 3],
    pub knobs: &'static [KnobDef],
}

impl PedalDef {
    /// Vivid studio accent color tuned for high legibility on dark matte Quad Cortex tiles.
    pub const fn tile_accent(self) -> Rgb {
        const fn lift(c: u8) -> u8 {
            let v = c as u16;
            let boosted = if v < 120 {
                v + (155 - v) / 2
            } else {
                v + (255 - v) / 4
            };
            if boosted > 255 { 255 } else { boosted as u8 }
        }
        let [r, g, b] = self.body_rgb;
        [lift(r), lift(g), lift(b)]
    }
}

const COMP_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "sustain",
        label: "SUSTAIN",
        min: 0.0,
        max: 100.0,
        default_value: 50.0,
        unit: "",
    },
    KnobDef {
        key: "level",
        label: "LEVEL",
        min: 0.0,
        max: 100.0,
        default_value: 65.0,
        unit: "",
    },
];

const TS808_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "drive",
        label: "DRIVE",
        min: 0.0,
        max: 100.0,
        default_value: 25.0,
        unit: "",
    },
    KnobDef {
        key: "tone",
        label: "TONE",
        min: 0.0,
        max: 100.0,
        default_value: 62.0,
        unit: "",
    },
    KnobDef {
        key: "level",
        label: "LEVEL",
        min: 0.0,
        max: 100.0,
        default_value: 78.0,
        unit: "",
    },
];

const KLON_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "gain",
        label: "GAIN",
        min: 0.0,
        max: 100.0,
        default_value: 35.0,
        unit: "",
    },
    KnobDef {
        key: "treble",
        label: "TREBLE",
        min: 0.0,
        max: 100.0,
        default_value: 58.0,
        unit: "",
    },
    KnobDef {
        key: "output",
        label: "OUTPUT",
        min: 0.0,
        max: 100.0,
        default_value: 70.0,
        unit: "",
    },
];

const BD2_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "gain",
        label: "GAIN",
        min: 0.0,
        max: 100.0,
        default_value: 48.0,
        unit: "",
    },
    KnobDef {
        key: "tone",
        label: "TONE",
        min: 0.0,
        max: 100.0,
        default_value: 55.0,
        unit: "",
    },
    KnobDef {
        key: "level",
        label: "LEVEL",
        min: 0.0,
        max: 100.0,
        default_value: 68.0,
        unit: "",
    },
];

const DS1_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "dist",
        label: "DIST",
        min: 0.0,
        max: 100.0,
        default_value: 65.0,
        unit: "",
    },
    KnobDef {
        key: "tone",
        label: "TONE",
        min: 0.0,
        max: 100.0,
        default_value: 50.0,
        unit: "",
    },
    KnobDef {
        key: "level",
        label: "LEVEL",
        min: 0.0,
        max: 100.0,
        default_value: 68.0,
        unit: "",
    },
];

const RAT_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "distortion",
        label: "DIST",
        min: 0.0,
        max: 100.0,
        default_value: 70.0,
        unit: "",
    },
    KnobDef {
        key: "filter",
        label: "FILTER",
        min: 0.0,
        max: 100.0,
        default_value: 45.0,
        unit: "",
    },
    KnobDef {
        key: "volume",
        label: "VOL",
        min: 0.0,
        max: 100.0,
        default_value: 68.0,
        unit: "",
    },
];

const FUZZ_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "sustain",
        label: "SUSTAIN",
        min: 0.0,
        max: 100.0,
        default_value: 75.0,
        unit: "",
    },
    KnobDef {
        key: "tone",
        label: "TONE",
        min: 0.0,
        max: 100.0,
        default_value: 50.0,
        unit: "",
    },
    KnobDef {
        key: "volume",
        label: "VOL",
        min: 0.0,
        max: 100.0,
        default_value: 65.0,
        unit: "",
    },
];

const METAL_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "gain",
        label: "GAIN",
        min: 0.0,
        max: 100.0,
        default_value: 80.0,
        unit: "",
    },
    KnobDef {
        key: "scoop",
        label: "SCOOP",
        min: 0.0,
        max: 100.0,
        default_value: 65.0,
        unit: "",
    },
    KnobDef {
        key: "level",
        label: "LEVEL",
        min: 0.0,
        max: 100.0,
        default_value: 65.0,
        unit: "",
    },
];

const EQ7_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "bass",
        label: "BASS",
        min: 0.0,
        max: 100.0,
        default_value: 55.0,
        unit: "",
    },
    KnobDef {
        key: "mid",
        label: "MID",
        min: 0.0,
        max: 100.0,
        default_value: 45.0,
        unit: "",
    },
    KnobDef {
        key: "treble",
        label: "TREBLE",
        min: 0.0,
        max: 100.0,
        default_value: 60.0,
        unit: "",
    },
];

const PHASER_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "speed",
        label: "SPEED",
        min: 5.0,
        max: 100.0,
        default_value: 35.0,
        unit: "",
    },
    KnobDef {
        key: "depth",
        label: "DEPTH",
        min: 10.0,
        max: 100.0,
        default_value: 70.0,
        unit: "",
    },
];

const CHORUS_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "rate",
        label: "RATE",
        min: 0.0,
        max: 100.0,
        default_value: 35.0,
        unit: "",
    },
    KnobDef {
        key: "depth",
        label: "DEPTH",
        min: 0.0,
        max: 100.0,
        default_value: 55.0,
        unit: "",
    },
    KnobDef {
        key: "mix",
        label: "MIX",
        min: 0.0,
        max: 100.0,
        default_value: 45.0,
        unit: "",
    },
];

const TREMOLO_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "rate",
        label: "RATE",
        min: 5.0,
        max: 100.0,
        default_value: 45.0,
        unit: "",
    },
    KnobDef {
        key: "depth",
        label: "DEPTH",
        min: 0.0,
        max: 100.0,
        default_value: 55.0,
        unit: "",
    },
];

const DELAY_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "time",
        label: "TIME",
        min: 60.0,
        max: 1500.0,
        default_value: 320.0,
        unit: "ms",
    },
    KnobDef {
        key: "feedback",
        label: "FDBK",
        min: 0.0,
        max: 85.0,
        default_value: 35.0,
        unit: "",
    },
    KnobDef {
        key: "mix",
        label: "MIX",
        min: 0.0,
        max: 100.0,
        default_value: 26.0,
        unit: "",
    },
];

const REVERB_KNOBS: &[KnobDef] = &[
    KnobDef {
        key: "decay",
        label: "DECAY",
        min: 15.0,
        max: 100.0,
        default_value: 45.0,
        unit: "",
    },
    KnobDef {
        key: "tone",
        label: "TONE",
        min: 0.0,
        max: 100.0,
        default_value: 60.0,
        unit: "",
    },
    KnobDef {
        key: "mix",
        label: "MIX",
        min: 0.0,
        max: 100.0,
        default_value: 24.0,
        unit: "",
    },
];

pub const PEDAL_CATALOG: &[PedalDef] = &[
    PedalDef {
        kind: "comp",
        brand: "MXR",
        name: "Dyna Comp",
        model_code: "M102",
        category: PedalCategory::Dynamics,
        default_position: PedalPosition::Pre,
        body_rgb: [176, 32, 32],
        knobs: COMP_KNOBS,
    },
    PedalDef {
        kind: "ts808",
        brand: "Ibanez",
        name: "Tube Screamer",
        model_code: "TS808",
        category: PedalCategory::Drive,
        default_position: PedalPosition::Pre,
        body_rgb: [24, 128, 64],
        knobs: TS808_KNOBS,
    },
    PedalDef {
        kind: "klon",
        brand: "KLON",
        name: "Centaur",
        model_code: "OD",
        category: PedalCategory::Drive,
        default_position: PedalPosition::Pre,
        body_rgb: [184, 142, 54],
        knobs: KLON_KNOBS,
    },
    PedalDef {
        kind: "blues-driver",
        brand: "BOSS",
        name: "Blues Driver",
        model_code: "BD-2",
        category: PedalCategory::Drive,
        default_position: PedalPosition::Pre,
        body_rgb: [26, 78, 184],
        knobs: BD2_KNOBS,
    },
    PedalDef {
        kind: "ds1",
        brand: "BOSS",
        name: "Distortion",
        model_code: "DS-1",
        category: PedalCategory::Drive,
        default_position: PedalPosition::Pre,
        body_rgb: [212, 82, 20],
        knobs: DS1_KNOBS,
    },
    PedalDef {
        kind: "rat",
        brand: "Pro Co",
        name: "RAT 2",
        model_code: "RAT",
        category: PedalCategory::Drive,
        default_position: PedalPosition::Pre,
        body_rgb: [34, 36, 42],
        knobs: RAT_KNOBS,
    },
    PedalDef {
        kind: "fuzz",
        brand: "EHX",
        name: "Big Muff Pi",
        model_code: "NYC",
        category: PedalCategory::Drive,
        default_position: PedalPosition::Pre,
        body_rgb: [164, 170, 180],
        knobs: FUZZ_KNOBS,
    },
    PedalDef {
        kind: "metal-dist",
        brand: "BOSS",
        name: "Metal Zone",
        model_code: "MT-2",
        category: PedalCategory::Drive,
        default_position: PedalPosition::Pre,
        body_rgb: [36, 34, 44],
        knobs: METAL_KNOBS,
    },
    PedalDef {
        kind: "eq7",
        brand: "BOSS",
        name: "Graphic EQ",
        model_code: "GE-7",
        category: PedalCategory::Dynamics,
        default_position: PedalPosition::Pre,
        body_rgb: [198, 192, 176],
        knobs: EQ7_KNOBS,
    },
    PedalDef {
        kind: "phaser",
        brand: "MXR",
        name: "Phase 90",
        model_code: "M101",
        category: PedalCategory::Modulation,
        default_position: PedalPosition::Pre,
        body_rgb: [204, 78, 24],
        knobs: PHASER_KNOBS,
    },
    PedalDef {
        kind: "chorus",
        brand: "BOSS",
        name: "Chorus",
        model_code: "CE-2",
        category: PedalCategory::Modulation,
        default_position: PedalPosition::Post,
        body_rgb: [76, 166, 212],
        knobs: CHORUS_KNOBS,
    },
    PedalDef {
        kind: "tremolo",
        brand: "BOSS",
        name: "Tremolo",
        model_code: "TR-2",
        category: PedalCategory::Modulation,
        default_position: PedalPosition::Post,
        body_rgb: [24, 112, 96],
        knobs: TREMOLO_KNOBS,
    },
    PedalDef {
        kind: "delay",
        brand: "BOSS",
        name: "Analog Delay",
        model_code: "DD-5",
        category: PedalCategory::Modulation,
        default_position: PedalPosition::Post,
        body_rgb: [212, 218, 228],
        knobs: DELAY_KNOBS,
    },
    PedalDef {
        kind: "reverb",
        brand: "Fender",
        name: "'63 Reverb",
        model_code: "FRV-1",
        category: PedalCategory::Modulation,
        default_position: PedalPosition::Post,
        body_rgb: [112, 68, 52],
        knobs: REVERB_KNOBS,
    },
];

pub fn find_pedal_def(kind: &str) -> &'static PedalDef {
    PEDAL_CATALOG
        .iter()
        .find(|p| p.kind == kind)
        .unwrap_or(&PEDAL_CATALOG[0])
}

/// For pedals that support BPM tempo sync, returns `(knob_key_replaced_by_sync, default_duration)`.
pub fn pedal_sync_meta(kind: &str) -> Option<(&'static str, NoteDuration)> {
    match kind {
        "delay" => Some(("time", NoteDuration::EighthDotted)),
        "tremolo" => Some(("rate", NoteDuration::Eighth)),
        "phaser" => Some(("speed", NoteDuration::Half)),
        "chorus" => Some(("rate", NoteDuration::Bar)),
        _ => None,
    }
}

/// A pedal slot on the user's board (supports bypass without losing knob values).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PedalSlot {
    pub id: u64,
    pub kind: String,
    pub enabled: bool,
    pub position: PedalPosition,
    pub params: HashMap<String, f64>,
}

impl PedalSlot {
    pub fn new(id: u64, kind: &str, position: Option<PedalPosition>) -> Self {
        let def = find_pedal_def(kind);
        let mut params = HashMap::new();
        for knob in def.knobs {
            params.insert(knob.key.to_string(), knob.default_value);
        }
        Self {
            id,
            kind: def.kind.to_string(),
            enabled: true,
            position: position.unwrap_or(def.default_position),
            params,
        }
    }

    pub fn to_engine_spec(&self) -> PedalSpec {
        PedalSpec {
            kind: self.kind.clone(),
            position: self.position.as_str().to_string(),
            params: self.params.clone(),
            voicing: RigVoicing::Guitar,
        }
    }
}

/// An external VST3/AU plugin slot hosted in any cell on the user's signal grid.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSlot {
    pub id: u64,
    pub name: String,
    pub manufacturer: String,
    pub path: String,
    pub unique_id: String,
    pub format: ExternalPluginFormat,
    pub position: PedalPosition,
    pub enabled: bool,
    #[serde(default)]
    pub preset_number: Option<i32>,
    /// Base64-encoded full VST3/AU binary state blob (component + controller) saved with presets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_b64: Option<String>,
    #[serde(default)]
    pub saved_params: Vec<(usize, f32)>,
    #[serde(skip)]
    pub loading: bool,
    #[serde(skip)]
    pub load_error: Option<String>,
    #[serde(skip)]
    pub input_channels: usize,
    #[serde(skip)]
    pub output_channels: usize,
    #[serde(skip)]
    pub params: Vec<ExternalPluginParamInfo>,
    #[serde(skip)]
    pub presets: Vec<ExternalPluginPresetInfo>,
}

impl PluginSlot {
    pub fn from_descriptor(
        id: u64,
        desc: &ExternalPluginDescriptor,
        position: PedalPosition,
    ) -> Self {
        Self {
            id,
            name: desc.name.clone(),
            manufacturer: desc.manufacturer.clone(),
            path: desc.path.clone(),
            unique_id: desc.unique_id.clone(),
            format: desc.format,
            position,
            enabled: true,
            preset_number: None,
            state_b64: None,
            saved_params: Vec::new(),
            loading: true,
            load_error: None,
            input_channels: 0,
            output_channels: 0,
            params: Vec::new(),
            presets: Vec::new(),
        }
    }

    pub fn to_engine_spec(&self) -> PedalSpec {
        let mut params = HashMap::with_capacity(1);
        params.insert("slotId".to_string(), self.id as f64);
        PedalSpec {
            kind: "plugin".to_string(),
            position: self.position.as_str().to_string(),
            params,
            voicing: RigVoicing::Guitar,
        }
    }

    pub fn to_external_spec(&self) -> ExternalPluginSpec {
        let state_bytes = self
            .state_b64
            .as_deref()
            .and_then(|b64| BASE64_STD.decode(b64).ok())
            .filter(|b| !b.is_empty());
        ExternalPluginSpec {
            slot_id: self.id,
            path: self.path.clone(),
            unique_id: self.unique_id.clone(),
            name: self.name.clone(),
            manufacturer: self.manufacturer.clone(),
            format: self.format,
            preset_number: self.preset_number,
            state_bytes,
            params: self.saved_params.clone(),
        }
    }

    pub fn encode_state_bytes(bytes: &[u8]) -> String {
        BASE64_STD.encode(bytes)
    }
}

/// TONE3000 cloud provenance metadata embedded in saved presets for downloaded NAM / IR assets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tone3000AssetRef {
    pub tone_id: u64,
    pub model_id: u64,
    pub tone_title: String,
    pub model_name: String,
    pub creator: String,
    /// `"nam"` or `"ir"`.
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
}

/// Complete serializable rig preset for Save/Load `.json` shared across standalone `rig`
/// (`egui` / `ratatui`) and the Tauri/web Rig Builder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RigPresetFile {
    pub name: String,
    pub params: RigParams,
    pub pedals: Vec<PedalSlot>,
    #[serde(default)]
    pub plugins: Vec<PluginSlot>,
    pub model_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_tone3000: Option<Tone3000AssetRef>,
    pub ir_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_tone3000: Option<Tone3000AssetRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pickup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub double_track: Option<bool>,
    #[serde(default)]
    pub metronome: MetronomeConfig,
}

#[derive(Debug, Clone)]
pub struct DiscoveredAsset {
    pub label: String,
    pub path: PathBuf,
}

/// Finds bundled `.nam` models and `.wav` IRs from `public/nam/{models,irs}` if present.
pub fn discover_bundled_assets() -> (Vec<DiscoveredAsset>, Vec<DiscoveredAsset>) {
    let mut search_roots = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        search_roots.push(cwd.clone());
        if let Some(parent) = cwd.parent() {
            search_roots.push(parent.to_path_buf());
            if let Some(grand) = parent.parent() {
                search_roots.push(grand.to_path_buf());
            }
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        search_roots.push(dir.to_path_buf());
        for anc in dir.ancestors().take(5) {
            search_roots.push(anc.to_path_buf());
        }
    }

    let mut models = Vec::new();
    let mut irs = Vec::new();
    for root in search_roots {
        let nam_dir = root.join("public").join("nam");
        if nam_dir.is_dir() {
            models = scan_dir_with_ext(&nam_dir.join("models"), "nam");
            irs = scan_dir_with_ext(&nam_dir.join("irs"), "wav");
            if !models.is_empty() || !irs.is_empty() {
                break;
            }
        }
    }
    (models, irs)
}

/// Scans the user's locally saved TONE3000 library directories (`models/*.nam`, `irs/*.wav|flac`).
pub fn discover_user_library_assets(
    models_dir: &Path,
    irs_dir: &Path,
) -> (Vec<DiscoveredAsset>, Vec<DiscoveredAsset>) {
    let models = scan_dir_with_ext(models_dir, "nam");
    let mut irs = scan_dir_with_ext(irs_dir, "wav");
    irs.extend(scan_dir_with_ext(irs_dir, "flac"));
    irs.sort_by(|a, b| a.label.cmp(&b.label));
    (models, irs)
}

fn scan_dir_with_ext(dir: &Path, ext: &str) -> Vec<DiscoveredAsset> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut assets: Vec<DiscoveredAsset> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let file_ext = path.extension()?.to_str()?;
            if !file_ext.eq_ignore_ascii_case(ext) {
                return None;
            }
            let stem = path.file_stem()?.to_str()?.to_string();
            Some(DiscoveredAsset {
                label: prettify_asset_name(&stem),
                path,
            })
        })
        .collect();
    assets.sort_by(|a, b| a.label.cmp(&b.label));
    assets
}

fn prettify_asset_name(stem: &str) -> String {
    match stem {
        "5153" => "EVH 5150 III High-Gain".to_string(),
        "ac10" => "Vox AC10 Chime".to_string(),
        "deluxe-a2" => "Fender Deluxe Clean (A2)".to_string(),
        "dumble" => "Dumble Overdrive Special".to_string(),
        "jc" => "Roland JC-120 Clean".to_string(),
        "jcm" => "Marshall JCM800 Crunch".to_string(),
        "mesa" => "Mesa 4x12 V30".to_string(),
        "celestion" => "Celestion Greenback 4x12".to_string(),
        "eminence" => "Eminence 1x12 Open".to_string(),
        other => other.to_string(),
    }
}

pub fn find_asset_by_stem(assets: &[DiscoveredAsset], stem_substr: &str) -> Option<PathBuf> {
    let needle = stem_substr.to_ascii_lowercase();
    assets
        .iter()
        .find(|a| {
            a.path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.to_ascii_lowercase().contains(&needle))
        })
        .map(|a| a.path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_user_library_models_and_irs_sorted_and_filtered() {
        let base =
            std::env::temp_dir().join(format!("gt-rig-egui-lib-test-{}", std::process::id()));
        let models_dir = base.join("models");
        let irs_dir = base.join("irs");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&models_dir).expect("create models dir");
        std::fs::create_dir_all(&irs_dir).expect("create irs dir");

        std::fs::write(models_dir.join("zeta-amp.nam"), b"{}").expect("write zeta");
        std::fs::write(models_dir.join("alpha-amp.NAM"), b"{}").expect("write alpha");
        std::fs::write(models_dir.join("notes.txt"), b"ignore").expect("write txt");

        std::fs::write(irs_dir.join("mesa-v30.wav"), b"RIFF").expect("write wav");
        std::fs::write(irs_dir.join("greenback.flac"), b"fLaC").expect("write flac");
        std::fs::write(irs_dir.join("readme.md"), b"ignore").expect("write md");

        let (models, irs) = discover_user_library_assets(&models_dir, &irs_dir);
        let model_labels: Vec<&str> = models.iter().map(|a| a.label.as_str()).collect();
        let ir_labels: Vec<&str> = irs.iter().map(|a| a.label.as_str()).collect();

        assert_eq!(model_labels, vec!["alpha-amp", "zeta-amp"]);
        assert_eq!(ir_labels, vec!["greenback", "mesa-v30"]);

        let _ = std::fs::remove_dir_all(&base);
    }
}
