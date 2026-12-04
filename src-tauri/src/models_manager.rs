//! Curated local AI model catalog, disk inventory, streaming downloader, and cleanup manager.

use std::fs;
use std::path::Path;

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::runtime_pack::{DownloadProgressEvent, download_file_verified};
use crate::sidecars;
use crate::storage::DesktopStorage;

#[derive(Debug, Clone, Copy)]
pub struct ModelFileSpec {
    pub rel_path: &'static str,
    pub url: Option<&'static str>,
    pub inline_content: Option<&'static str>,
}

#[derive(Debug, Clone, Copy)]
pub struct LocalModelSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str, // "core-separation" | "ultra-separation"
    pub description: &'static str,
    pub approx_size_mb: u64,
    pub recommended: bool,
    pub files: &'static [ModelFileSpec],
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalModelStatus {
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub approx_size_mb: u64,
    pub recommended: bool,
    pub installed: bool,
    pub installed_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandaloneEnvironmentSummary {
    pub ffmpeg_bundled: bool,
    pub models_cache_dir: String,
    pub total_installed_bytes: u64,
    pub models: Vec<LocalModelStatus>,
}

pub const LOCAL_MODEL_CATALOG: &[LocalModelSpec] = &[
    LocalModelSpec {
        id: "htdemucs_6s",
        name: "HT-Demucs 6-Stem",
        category: "core-separation",
        description: "Fast 6-stem separation (vocals, drums, bass, guitar, piano, other).",
        approx_size_mb: 53,
        recommended: true,
        files: &[
            ModelFileSpec {
                rel_path: "5c90dfd2-34c22ccb.th",
                url: Some(
                    "https://dl.fbaipublicfiles.com/demucs/hybrid_transformer/5c90dfd2-34c22ccb.th",
                ),
                inline_content: None,
            },
            ModelFileSpec {
                rel_path: "htdemucs_6s.yaml",
                url: None,
                inline_content: Some("models: ['5c90dfd2']\n"),
            },
        ],
    },
    LocalModelSpec {
        id: "mdx_hq4",
        name: "UVR MDX-Net HQ4",
        category: "core-separation",
        description: "CoreML/ONNX-accelerated vocal & instrumental isolation for Studio Ensemble mode.",
        approx_size_mb: 56,
        recommended: true,
        files: &[ModelFileSpec {
            rel_path: "UVR-MDX-NET-Inst_HQ_4.onnx",
            url: Some(
                "https://github.com/TRvlvr/model_repo/releases/download/all_public_uvr_models/UVR-MDX-NET-Inst_HQ_4.onnx",
            ),
            inline_content: None,
        }],
    },
    LocalModelSpec {
        id: "beat_this",
        name: "Beat This! (final0)",
        category: "core-separation",
        description: "AI variable-tempo beat & downbeat detector for Smart Metronome and bar sync.",
        approx_size_mb: 78,
        recommended: true,
        files: &[ModelFileSpec {
            rel_path: "beat_this/beat_this-final0.ckpt",
            url: Some("https://cloud.cp.jku.at/public.php/dav/files/7ik4RrBKTS273gp/final0.ckpt"),
            inline_content: None,
        }],
    },
    LocalModelSpec {
        id: "bs_roformer",
        name: "BS-RoFormer (ep_317)",
        category: "ultra-separation",
        description: "Highest-precision vocal isolation (heavier GPU/MPS workload).",
        approx_size_mb: 610,
        recommended: false,
        files: &[ModelFileSpec {
            rel_path: "model_bs_roformer_ep_317_sdr_12.9755.ckpt",
            url: Some(
                "https://github.com/TRvlvr/model_repo/releases/download/all_public_uvr_models/model_bs_roformer_ep_317_sdr_12.9755.ckpt",
            ),
            inline_content: None,
        }],
    },
];

pub fn find_model_spec(model_id: &str) -> Option<&'static LocalModelSpec> {
    let lower = model_id.trim().to_ascii_lowercase();
    LOCAL_MODEL_CATALOG
        .iter()
        .find(|spec| spec.id == lower || spec.id.replace('-', ":") == lower)
}

pub fn inspect_model_status(models_dir: &Path, spec: &LocalModelSpec) -> LocalModelStatus {
    let mut installed = true;
    let mut installed_bytes: u64 = 0;

    for file in spec.files {
        let full = models_dir.join(file.rel_path);
        match fs::metadata(&full) {
            Ok(meta) if meta.is_file() && meta.len() > 0 => {
                installed_bytes = installed_bytes.saturating_add(meta.len());
            }
            _ => {
                installed = false;
            }
        }
    }

    LocalModelStatus {
        id: spec.id.to_string(),
        name: spec.name.to_string(),
        category: spec.category.to_string(),
        description: spec.description.to_string(),
        approx_size_mb: spec.approx_size_mb,
        recommended: spec.recommended,
        installed,
        installed_bytes,
    }
}

pub fn list_local_models(
    app: &AppHandle,
    storage: &DesktopStorage,
) -> StandaloneEnvironmentSummary {
    let models_dir = storage.models_cache_dir();
    let models: Vec<LocalModelStatus> = LOCAL_MODEL_CATALOG
        .iter()
        .map(|spec| inspect_model_status(&models_dir, spec))
        .collect();
    let total_installed_bytes = models.iter().map(|m| m.installed_bytes).sum();

    StandaloneEnvironmentSummary {
        ffmpeg_bundled: sidecars::resolve_bundled_sidecar(app, storage, "ffmpeg").is_some(),
        models_cache_dir: models_dir.to_string_lossy().to_string(),
        total_installed_bytes,
        models,
    }
}

pub fn download_local_model(
    app: &AppHandle,
    storage: &DesktopStorage,
    model_id: &str,
) -> Result<LocalModelStatus, String> {
    let spec = find_model_spec(model_id)
        .ok_or_else(|| format!("Unknown local model ID: '{model_id}'."))?;
    let models_dir = storage.models_cache_dir();
    fs::create_dir_all(&models_dir)
        .map_err(|e| format!("Failed to create models cache directory: {e}"))?;

    for file in spec.files {
        let dest = models_dir.join(file.rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create model subdirectory: {e}"))?;
        }
        if let Some(inline) = file.inline_content {
            fs::write(&dest, inline.as_bytes())
                .map_err(|e| format!("Failed to write {}: {e}", file.rel_path))?;
            continue;
        }
        if let Some(url) = file.url {
            let app_clone = app.clone();
            let id_owned = spec.id.to_string();
            let name_owned = spec.name.to_string();
            download_file_verified(url, &dest, None, |done, total| {
                let pct = done
                    .saturating_mul(100)
                    .checked_div(total)
                    .map(|p| p.min(100) as u8);
                let _ = app_clone.emit(
                    "models:download-progress",
                    DownloadProgressEvent {
                        id: id_owned.clone(),
                        status: format!("Downloading {name_owned}"),
                        completed: done,
                        total,
                        percent: pct,
                    },
                );
            })?;
        }
    }

    Ok(inspect_model_status(&models_dir, spec))
}

pub fn delete_local_model(
    storage: &DesktopStorage,
    model_id: &str,
) -> Result<LocalModelStatus, String> {
    let spec = find_model_spec(model_id)
        .ok_or_else(|| format!("Unknown local model ID: '{model_id}'."))?;
    let models_dir = storage.models_cache_dir();

    for file in spec.files {
        let full = models_dir.join(file.rel_path);
        if full.is_file() {
            let _ = fs::remove_file(&full);
        }
    }
    Ok(inspect_model_status(&models_dir, spec))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_model_specs_by_id() {
        assert_eq!(
            find_model_spec("htdemucs_6s").map(|s| s.id),
            Some("htdemucs_6s")
        );
        assert_eq!(find_model_spec("mdx_hq4").map(|s| s.id), Some("mdx_hq4"));
        assert_eq!(
            find_model_spec("beat_this").map(|s| s.id),
            Some("beat_this")
        );
        assert_eq!(
            find_model_spec("bs_roformer").map(|s| s.id),
            Some("bs_roformer")
        );
        assert!(find_model_spec("qwen3-4b").is_none());
        assert!(find_model_spec("nonexistent").is_none());
    }

    #[test]
    fn inspects_missing_and_present_model_files() {
        let tmp = std::env::temp_dir().join(format!("gt-model-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let spec = find_model_spec("mdx_hq4").unwrap();
        let before = inspect_model_status(&tmp, spec);
        assert!(!before.installed);
        assert_eq!(before.installed_bytes, 0);

        fs::write(tmp.join("UVR-MDX-NET-Inst_HQ_4.onnx"), b"fake-weights").unwrap();
        let after = inspect_model_status(&tmp, spec);
        assert!(after.installed);
        assert_eq!(after.installed_bytes, 12);

        let _ = fs::remove_dir_all(&tmp);
    }
}
