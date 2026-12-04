//! Self-contained Astral `uv` bootstrapper for zero-prerequisite Python provisioning.
//!
//! Ensures users installing the desktop bundle NEVER have to pre-install system Python,
//! Homebrew, winget, or Xcode Command Line Tools. On first engine setup, downloads Astral's
//! standalone `uv` binary into `<app_data_dir>/bin/` and provisions an isolated relocatable
//! Python 3.12 runtime inside `<app_data_dir>/python/`.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tauri::{AppHandle, Emitter};
use zip::ZipArchive;

use crate::python_env;
use crate::runtime_pack;
use crate::storage::DesktopStorage;

const UV_RELEASE_BASE: &str = "https://github.com/astral-sh/uv/releases/latest/download";
const MANAGED_PYTHON_VERSION: &str = "3.12";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UvAssetSpec {
    pub archive_name: &'static str,
    pub binary_name: &'static str,
    pub is_zip: bool,
}

/// Returns the Astral `uv` release asset spec for the specified OS and CPU architecture.
pub fn resolve_uv_asset(os: &str, arch: &str) -> Option<UvAssetSpec> {
    match (os, arch) {
        ("macos", "aarch64") => Some(UvAssetSpec {
            archive_name: "uv-aarch64-apple-darwin.tar.gz",
            binary_name: "uv",
            is_zip: false,
        }),
        ("macos", "x86_64") => Some(UvAssetSpec {
            archive_name: "uv-x86_64-apple-darwin.tar.gz",
            binary_name: "uv",
            is_zip: false,
        }),
        ("windows", "x86_64") => Some(UvAssetSpec {
            archive_name: "uv-x86_64-pc-windows-msvc.zip",
            binary_name: "uv.exe",
            is_zip: true,
        }),
        ("windows", "aarch64") => Some(UvAssetSpec {
            archive_name: "uv-aarch64-pc-windows-msvc.zip",
            binary_name: "uv.exe",
            is_zip: true,
        }),
        // Linux uses the static musl builds: the gnu builds need libgcc_s,
        // which is not reliably visible to the downloaded binary inside the
        // AppImage/AppRun environment (notably on NixOS).
        ("linux", "x86_64") => Some(UvAssetSpec {
            archive_name: "uv-x86_64-unknown-linux-musl.tar.gz",
            binary_name: "uv",
            is_zip: false,
        }),
        ("linux", "aarch64") => Some(UvAssetSpec {
            archive_name: "uv-aarch64-unknown-linux-musl.tar.gz",
            binary_name: "uv",
            is_zip: false,
        }),
        _ => None,
    }
}

pub fn uv_binary_path(storage: &DesktopStorage) -> PathBuf {
    let name = if cfg!(target_os = "windows") {
        "uv.exe"
    } else {
        "uv"
    };
    storage.data_dir().join("bin").join(name)
}

pub fn managed_python_dir(storage: &DesktopStorage) -> PathBuf {
    storage.data_dir().join("python")
}

/// Finds an already-available `uv` binary (app-local cache first, then PATH).
pub fn find_existing_uv(storage: &DesktopStorage, path_env: &str) -> Option<PathBuf> {
    let local = uv_binary_path(storage);
    if local.is_file() && probe_uv(&local, path_env) {
        return Some(local);
    }

    #[cfg_attr(target_os = "windows", allow(unused_mut))]
    let mut candidates = vec![PathBuf::from(if cfg!(target_os = "windows") {
        "uv.exe"
    } else {
        "uv"
    })];
    #[cfg(not(target_os = "windows"))]
    if let Ok(home) = std::env::var("HOME") {
        candidates.push(PathBuf::from(&home).join(".local/bin/uv"));
        candidates.push(PathBuf::from(&home).join(".cargo/bin/uv"));
    }

    candidates
        .into_iter()
        .find(|cand| (!cand.is_absolute() || cand.is_file()) && probe_uv(cand, path_env))
}

/// Ensures Astral's standalone `uv` binary exists, downloading it automatically if absent.
pub fn ensure_uv_binary(
    app: &AppHandle,
    storage: &DesktopStorage,
    path_env: &str,
) -> Result<PathBuf, String> {
    if let Some(existing) = find_existing_uv(storage, path_env) {
        return Ok(existing);
    }

    let spec = resolve_uv_asset(std::env::consts::OS, std::env::consts::ARCH).ok_or_else(|| {
        format!(
            "No standalone uv archive available for {}/{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;

    let bin_dir = storage.data_dir().join("bin");
    fs::create_dir_all(&bin_dir).map_err(|e| format!("Failed to create app bin directory: {e}"))?;

    let archive_path = bin_dir.join(spec.archive_name);
    let url = format!("{UV_RELEASE_BASE}/{}", spec.archive_name);
    let _ = app.emit(
        "tracks:setup-log",
        "Downloading self-contained Python manager (uv) into desktop app data...",
    );

    download_file(&url, &archive_path)?;
    let extract_dir = bin_dir.join("uv-unpack");
    let _ = fs::remove_dir_all(&extract_dir);
    fs::create_dir_all(&extract_dir)
        .map_err(|e| format!("Failed to create unpack directory: {e}"))?;

    let unpack_res = extract_archive(&archive_path, &extract_dir, spec.is_zip);
    let _ = fs::remove_file(&archive_path);
    unpack_res?;

    let found = find_file_recursive(&extract_dir, spec.binary_name)
        .ok_or_else(|| format!("Downloaded archive did not contain `{}`.", spec.binary_name))?;
    let target = uv_binary_path(storage);
    fs::copy(&found, &target).map_err(|e| format!("Failed to install uv binary: {e}"))?;
    let _ = fs::remove_dir_all(&extract_dir);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o755));
    }

    if let Err(err) = probe_uv_detail(&target, path_env) {
        // Do not leave a broken binary behind for the next launch to trip on.
        let _ = fs::remove_file(&target);
        return Err(format!("Downloaded uv binary failed self-check: {err}"));
    }
    Ok(target)
}

/// Extracts a concise, diagnostic error snippet from `uv`/`pip` stderr rather than returning
/// only a truncated trailing continuation line (such as `or uv pip install ...`).
pub fn extract_concise_stderr(stderr: &str) -> String {
    let non_empty: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if non_empty.is_empty() {
        return "unknown error".to_string();
    }

    // Prefer root-cause lines (Python fatal errors, ModuleNotFoundError, uv `error:` / `cause:`)
    let priority: Vec<&str> = non_empty
        .iter()
        .copied()
        .filter(|line| {
            line.starts_with("error:")
                || line.starts_with("× ")
                || line.starts_with("cause:")
                || line.starts_with("Caused by:")
                || line.contains("Fatal Python error")
                || line.contains("ModuleNotFoundError:")
                || line.contains("ERROR:")
        })
        .collect();

    let max_len = 320;
    let chosen = if priority.is_empty() {
        let start = non_empty.len().saturating_sub(3);
        non_empty[start..].join(" ")
    } else {
        let start = priority.len().saturating_sub(2);
        priority[start..].join(" | ")
    };

    if chosen.chars().count() > max_len {
        let truncated: String = chosen.chars().take(max_len).collect();
        format!("{truncated}…")
    } else {
        chosen
    }
}

/// Creates a self-contained virtual environment using Astral's managed Python 3.12 runtime.
pub fn create_managed_venv(
    app: &AppHandle,
    uv_bin: &Path,
    storage: &DesktopStorage,
    path_env: &str,
) -> Result<(), String> {
    let venv_dir = storage.tracks_venv_dir();
    let py_dir = managed_python_dir(storage);
    fs::create_dir_all(&py_dir)
        .map_err(|e| format!("Failed to create managed Python directory: {e}"))?;

    let _ = app.emit(
        "tracks:setup-log",
        format!(
            "Provisioning self-contained Python {MANAGED_PYTHON_VERSION} runtime in {}...",
            venv_dir.display()
        ),
    );

    let mut cmd = python_env::python_command(uv_bin);
    cmd.args([
        "venv",
        "--clear",
        "--python",
        MANAGED_PYTHON_VERSION,
        "--managed-python",
        "--seed",
        &venv_dir.to_string_lossy(),
    ])
    .env("PATH", path_env)
    .env("UV_PYTHON_INSTALL_DIR", &py_dir);
    apply_no_window(&mut cmd);

    let output = cmd
        .output()
        .map_err(|e| format!("Running uv venv failed: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = extract_concise_stderr(&stderr);
        return Err(format!("uv venv provisioning failed: {detail}"));
    }
    Ok(())
}

/// Returns the user-selected PyTorch backend, if any. An explicit choice always
/// wins over automatic detection.
fn explicit_torch_backend() -> Option<String> {
    pick_torch_backend(std::env::var("UV_TORCH_BACKEND").ok())
}

fn pick_torch_backend(uv: Option<String>) -> Option<String> {
    uv.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

const fn default_torch_backend(linux: bool) -> &'static str {
    if linux { "cpu" } else { "auto" }
}

/// True when the user explicitly asked uv to provision a non-CPU PyTorch
/// backend (`auto`, `rocm7.2`, `cu130`, ...). Linux uses this to skip the
/// pre-built CPU-only runtime pack.
pub fn gpu_backend_requested() -> bool {
    backend_requests_gpu(std::env::var("UV_TORCH_BACKEND").ok().as_deref())
}

fn backend_requests_gpu(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_some_and(|value| !value.is_empty() && !value.eq_ignore_ascii_case("cpu"))
}

/// Installs packages or a requirements file into `venv_python` using `uv pip install`.
pub fn uv_pip_install(
    uv_bin: &Path,
    venv_python: &Path,
    storage: &DesktopStorage,
    extra_args: &[&str],
    cwd: &Path,
    path_env: &str,
    error_prefix: &str,
) -> Result<(), String> {
    let mut cmd = python_env::python_command(uv_bin);
    cmd.args(["pip", "install", "--python", &venv_python.to_string_lossy()])
        .args(extra_args)
        .current_dir(cwd)
        .env("PATH", path_env)
        .env("UV_PYTHON_INSTALL_DIR", managed_python_dir(storage));

    // Linux defaults to CPU wheels; an explicit non-CPU value opts into
    // GPU-aware provisioning. Windows keeps `auto`, and macOS keeps its
    // default PyPI wheel unless the user explicitly selects a backend.
    let explicit_backend = explicit_torch_backend();
    if explicit_backend.is_some() || cfg!(any(target_os = "linux", target_os = "windows")) {
        let default_backend = default_torch_backend(cfg!(target_os = "linux"));
        cmd.env(
            "UV_TORCH_BACKEND",
            explicit_backend.as_deref().unwrap_or(default_backend),
        );
    }
    apply_no_window(&mut cmd);

    let output = cmd.output().map_err(|e| format!("{error_prefix}: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = extract_concise_stderr(&stderr);
        return Err(format!("{error_prefix}: {detail}"));
    }
    Ok(())
}

fn probe_uv(bin: &Path, path_env: &str) -> bool {
    probe_uv_detail(bin, path_env).is_ok()
}

fn probe_uv_detail(bin: &Path, path_env: &str) -> Result<(), String> {
    let mut cmd = python_env::python_command(bin);
    cmd.arg("--version")
        .env("PATH", path_env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut cmd);

    let output = cmd
        .output()
        .map_err(|e| format!("failed to run `{}`: {e}", bin.display()))?;
    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = stderr
        .lines()
        .rev()
        .chain(stdout.lines().rev())
        .find(|line| !line.trim().is_empty())
        .unwrap_or("no error output");
    Err(format!(
        "`{} --version` exited with {}: {detail}",
        bin.display(),
        output.status
    ))
}

fn download_file(url: &str, dest: &Path) -> Result<(), String> {
    runtime_pack::download_file_verified(url, dest, None, |_, _| {})?;
    Ok(())
}

/// Safely extracts a `.zip` archive in pure Rust, rejecting any path-traversal entries.
pub fn extract_zip(archive_path: &Path, out_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(out_dir)
        .map_err(|e| format!("Failed to create extraction directory: {e}"))?;
    let file = File::open(archive_path).map_err(|e| format!("Failed to open zip archive: {e}"))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| format!("Failed to read zip archive: {e}"))?;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("Corrupt zip entry: {e}"))?;
        let rel_path = entry.enclosed_name().ok_or_else(|| {
            let raw = entry.name().unwrap_or_else(|_| "<invalid utf-8>".into());
            format!("Rejected unsafe zip entry path: {raw}")
        })?;
        let target_path = out_dir.join(&rel_path);

        if entry.is_dir() {
            fs::create_dir_all(&target_path).map_err(|e| {
                format!("Failed to create directory {}: {e}", target_path.display())
            })?;
            continue;
        }
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create parent dir {}: {e}", parent.display()))?;
        }
        let mut out_file = File::create(&target_path)
            .map_err(|e| format!("Failed to create file {}: {e}", target_path.display()))?;
        io::copy(&mut entry, &mut out_file)
            .map_err(|e| format!("Failed to extract {}: {e}", target_path.display()))?;

        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&target_path, fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

fn extract_archive(archive: &Path, out_dir: &Path, is_zip: bool) -> Result<(), String> {
    if is_zip {
        extract_zip(archive, out_dir)
    } else {
        runtime_pack::extract_tar_gz(archive, out_dir)
    }
}

fn find_file_recursive(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().and_then(|n| n.to_str()) == Some(target_name) {
            return Some(path);
        }
        if path.is_dir()
            && let Some(found) = find_file_recursive(&path, target_name)
        {
            return Some(found);
        }
    }
    None
}

#[cfg_attr(
    not(target_os = "windows"),
    allow(clippy::missing_const_for_fn, clippy::needless_pass_by_ref_mut)
)]
fn apply_no_window(cmd: &mut Command) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = cmd;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_and_ignores_blank_torch_backend() {
        assert_eq!(
            pick_torch_backend(Some(" cpu ".into())),
            Some("cpu".to_string())
        );
        assert_eq!(pick_torch_backend(Some("  ".into())), None);
        assert_eq!(pick_torch_backend(None), None);
    }

    #[test]
    fn detects_gpu_backend_requests() {
        assert!(!backend_requests_gpu(Some(" CPU ")));
        assert!(backend_requests_gpu(Some("auto")));
        assert!(backend_requests_gpu(Some("rocm7.2")));
        assert!(backend_requests_gpu(Some("cu130")));
        assert!(!backend_requests_gpu(Some("  ")));
        assert!(!backend_requests_gpu(None));
    }

    #[test]
    fn defaults_to_cpu_wheels_on_linux_and_auto_elsewhere() {
        assert_eq!(default_torch_backend(true), "cpu");
        assert_eq!(default_torch_backend(false), "auto");
    }

    #[test]
    fn resolves_uv_assets_for_all_desktop_platforms() {
        let mac = resolve_uv_asset("macos", "aarch64").expect("mac arm64");
        assert_eq!(mac.archive_name, "uv-aarch64-apple-darwin.tar.gz");
        assert!(!mac.is_zip);

        let win = resolve_uv_asset("windows", "x86_64").expect("win x64");
        assert_eq!(win.archive_name, "uv-x86_64-pc-windows-msvc.zip");
        assert!(win.is_zip);
        assert_eq!(win.binary_name, "uv.exe");

        let lin = resolve_uv_asset("linux", "x86_64").expect("linux x64");
        assert_eq!(lin.archive_name, "uv-x86_64-unknown-linux-musl.tar.gz");

        let lin_arm = resolve_uv_asset("linux", "aarch64").expect("linux arm64");
        assert_eq!(lin_arm.archive_name, "uv-aarch64-unknown-linux-musl.tar.gz");
        assert!(resolve_uv_asset("freebsd", "riscv64").is_none());
    }

    #[test]
    fn extracts_zip_in_pure_rust_and_rejects_path_traversal() {
        use std::io::Write;
        use zip::ZipWriter;
        use zip::write::SimpleFileOptions;

        let base = std::env::temp_dir().join(format!("gt-uv-zip-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        // 1. Valid archive
        let good_zip = base.join("good.zip");
        {
            let f = File::create(&good_zip).unwrap();
            let mut zw = ZipWriter::new(f);
            zw.start_file("uv-dir/uv.exe", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"MZ-test-payload").unwrap();
            zw.finish().unwrap();
        }
        let out_good = base.join("out-good");
        extract_zip(&good_zip, &out_good).expect("extracts valid zip");
        let extracted = out_good.join("uv-dir").join("uv.exe");
        assert_eq!(fs::read(&extracted).unwrap(), b"MZ-test-payload");

        // 2. Malicious traversal archive
        let bad_zip = base.join("bad.zip");
        {
            let f = File::create(&bad_zip).unwrap();
            let mut zw = ZipWriter::new(f);
            zw.start_file("../escape.txt", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"evil").unwrap();
            zw.finish().unwrap();
        }
        let err = extract_zip(&bad_zip, &base.join("out-bad")).unwrap_err();
        assert!(err.contains("Rejected unsafe zip entry"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn extracts_root_cause_stderr_over_trailing_uv_hint() {
        let sample = "\
  × Failed to build `julius==0.2.7`
  ├─▶ The build backend returned an error
  ╰─▶ Call to `setuptools.build_meta:__legacy__.build_wheel` failed (exit status: 1)
      Fatal Python error: init_fs_encoding: failed to get the Python codec
      ModuleNotFoundError: No module named 'encodings'
  hint: This usually indicates a problem with the package or the build environment.
  or `uv pip install encodings` into the environment and re-run with `--no-build-isolation`.";
        let summary = extract_concise_stderr(sample);
        assert!(summary.contains("ModuleNotFoundError: No module named 'encodings'"));
        assert!(!summary.contains("uv pip install encodings"));
    }
}
