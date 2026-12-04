use std::fs::OpenOptions;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::python_env;
use crate::runtime_pack;
use crate::sidecars;
use crate::storage::DesktopStorage;
use crate::uv_bootstrap;

const STARTUP_TIMEOUT_SECS: u64 = 30;
const STARTUP_POLL_MS: u64 = 150;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "IPC status DTO mirrors independent frontend capability flags"
)]
pub struct TracksEngineStatus {
    pub running: bool,
    pub api_url: Option<String>,
    pub python_ready: bool,
    pub beat_tracker_ready: bool,
    pub stt_ready: bool,
    pub ffmpeg_ready: bool,
    pub native_decoder_ready: bool,
    pub uv_ready: bool,
    pub python_path: Option<String>,
    pub engine_dir: Option<String>,
    pub storage_dir: String,
    pub models_cache_dir: String,
    pub is_setting_up: bool,
    pub error: Option<String>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Tracks independent sidecar capability probes"
)]
struct RunningProcess {
    child: Child,
    port: u16,
    python_path: PathBuf,
    storage_dir: PathBuf,
    python_ready: bool,
    beat_tracker_ready: bool,
    stt_ready: bool,
    ffmpeg_ready: bool,
    uv_ready: bool,
}

#[derive(Default)]
struct ManagerState {
    process: Option<RunningProcess>,
    is_setting_up: bool,
    last_error: Option<String>,
}

/// Manages the lifecycle of the local Python FastAPI stem-separation & Whisper STT sidecar.
pub struct TracksEngineManager {
    state: Mutex<ManagerState>,
    startup_lock: Mutex<()>,
}

impl TracksEngineManager {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(ManagerState::default()),
            startup_lock: Mutex::new(()),
        }
    }

    pub fn status(&self, app: &AppHandle, storage: &DesktopStorage) -> TracksEngineStatus {
        let engine_dir = resolve_engine_dir(app);
        let storage_dir = storage.tracks_dir();
        let models_dir = storage.models_cache_dir();

        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            prune_exited_process(&mut guard);

            if let Some(proc) = &guard.process {
                return TracksEngineStatus {
                    running: true,
                    api_url: Some(format!("http://127.0.0.1:{}/api", proc.port)),
                    python_ready: proc.python_ready,
                    beat_tracker_ready: proc.beat_tracker_ready,
                    stt_ready: proc.stt_ready,
                    ffmpeg_ready: proc.ffmpeg_ready,
                    native_decoder_ready: true,
                    uv_ready: proc.uv_ready,
                    python_path: Some(proc.python_path.to_string_lossy().to_string()),
                    engine_dir: engine_dir.map(|p| p.to_string_lossy().to_string()),
                    storage_dir: storage_dir.to_string_lossy().to_string(),
                    models_cache_dir: models_dir.to_string_lossy().to_string(),
                    is_setting_up: guard.is_setting_up,
                    error: guard.last_error.clone(),
                };
            }
        }

        let sidecar_dirs = sidecars::sidecar_search_dirs(app, storage);
        let path_env = sidecars::prepend_sidecar_dirs_to_path(&augmented_path_env(), &sidecar_dirs);
        let ffmpeg_ready = has_ffmpeg_in_path(&path_env);
        let uv_ready = uv_bootstrap::find_existing_uv(storage, &path_env).is_some();
        let detected_tracks = find_ready_python(storage, engine_dir.as_deref());
        let detected_stt = detected_tracks
            .clone()
            .or_else(|| find_stt_ready_python(storage, engine_dir.as_deref()));
        let caps = detected_stt
            .as_deref()
            .map_or_default(probe_python_capabilities);

        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        TracksEngineStatus {
            running: false,
            api_url: None,
            python_ready: detected_tracks.is_some() || caps.tracks_ready,
            beat_tracker_ready: caps.beat_tracker_ready,
            stt_ready: caps.stt_ready,
            ffmpeg_ready,
            native_decoder_ready: true,
            uv_ready,
            python_path: detected_stt.map(|p| p.to_string_lossy().to_string()),
            engine_dir: engine_dir.map(|p| p.to_string_lossy().to_string()),
            storage_dir: storage_dir.to_string_lossy().to_string(),
            models_cache_dir: models_dir.to_string_lossy().to_string(),
            is_setting_up: guard.is_setting_up,
            error: guard.last_error.clone(),
        }
    }

    pub fn ensure_started(
        &self,
        app: &AppHandle,
        storage: &DesktopStorage,
    ) -> Result<TracksEngineStatus, String> {
        let _startup_guard = self
            .startup_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let engine_dir = resolve_engine_dir(app).ok_or_else(|| {
            "Bundled Track Extraction engine directory was not found.".to_string()
        })?;
        let storage_dir = storage.tracks_dir();
        let models_dir = storage.models_cache_dir();

        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            prune_exited_process(&mut guard);
            if let Some(proc) = &guard.process
                && proc.storage_dir == storage_dir
            {
                drop(guard);
                return Ok(self.status(app, storage));
            }
        }

        self.stop();

        let python_path = find_ready_python(storage, Some(&engine_dir))
            .or_else(|| find_stt_ready_python(storage, Some(&engine_dir)))
            .ok_or_else(|| {
                "Local Python runtime is not installed yet. Click 'Install Extraction Engine' in Songs or enable Smart speech to text features in Settings.".to_string()
            })?;

        let caps = probe_python_capabilities(&python_path);
        let sidecar_dirs = sidecars::sidecar_search_dirs(app, storage);
        let path_env = sidecars::prepend_sidecar_dirs_to_path(&augmented_path_env(), &sidecar_dirs);
        let ffmpeg_ready = has_ffmpeg_in_path(&path_env);
        let uv_ready = uv_bootstrap::find_existing_uv(storage, &path_env).is_some();

        let port = pick_ephemeral_port()?;
        let log_path = storage_dir.join("engine.log");
        let mut child = spawn_uvicorn(
            &python_path,
            &engine_dir,
            &storage_dir,
            &models_dir,
            &log_path,
            &path_env,
            port,
        )?;

        if let Err(err) = wait_for_port_ready(&mut child, port, &log_path) {
            let _ = child.kill();
            let _ = child.wait();
            if let Ok(mut guard) = self.state.lock() {
                guard.last_error = Some(err.clone());
            }
            return Err(err);
        }

        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.last_error = None;
            guard.process = Some(RunningProcess {
                child,
                port,
                python_path,
                storage_dir,
                python_ready: caps.tracks_ready,
                beat_tracker_ready: caps.beat_tracker_ready,
                stt_ready: caps.stt_ready,
                ffmpeg_ready,
                uv_ready,
            });
        }

        Ok(self.status(app, storage))
    }

    pub fn setup_engine(
        &self,
        app: &AppHandle,
        storage: &DesktopStorage,
    ) -> Result<TracksEngineStatus, String> {
        let engine_dir = resolve_engine_dir(app)
            .ok_or_else(|| "Track Extraction engine files were not found.".to_string())?;

        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_setting_up {
                return Err("Extraction engine setup is already in progress.".to_string());
            }
            guard.is_setting_up = true;
            guard.last_error = None;
        }

        self.stop();
        let result = run_venv_setup(app, storage, &engine_dir);

        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.is_setting_up = false;
            if let Err(err) = &result {
                guard.last_error = Some(err.clone());
            }
        }

        result?;
        self.ensure_started(app, storage)
    }

    pub fn stop(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(mut proc) = guard.process.take() {
            let _ = proc.child.kill();
            let _ = proc.child.wait();
        }
    }
}

impl Drop for TracksEngineManager {
    fn drop(&mut self) {
        self.stop();
    }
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

fn prune_exited_process(state: &mut ManagerState) {
    let exited = state
        .process
        .as_mut()
        .and_then(|proc| proc.child.try_wait().ok().flatten())
        .is_some();
    if exited {
        state.process = None;
    }
}

fn resolve_engine_dir(app: &AppHandle) -> Option<PathBuf> {
    if let Ok(resource_dir) = app.path().resource_dir() {
        let bundled = resource_dir.join("tracks-engine");
        if bundled.join("app").join("main.py").is_file() {
            return Some(bundled);
        }
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dev_engine = manifest_dir.join("tracks-engine");
    if dev_engine.join("app").join("main.py").is_file() {
        return Some(dev_engine);
    }

    None
}

fn venv_python_path(venv_dir: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        venv_dir.join("Scripts").join("python.exe")
    }
    #[cfg(not(target_os = "windows"))]
    {
        venv_dir.join("bin").join("python")
    }
}

/// Linux ships a CPU-only runtime pack, so it is the default unless the user
/// explicitly requests GPU-aware uv provisioning. Other platforms always have
/// a matching pack and use it regardless of the backend.
fn use_prebuilt_runtime_pack() -> bool {
    use_prebuilt_runtime_pack_for(
        cfg!(target_os = "linux"),
        uv_bootstrap::gpu_backend_requested(),
    )
}

const fn use_prebuilt_runtime_pack_for(linux: bool, gpu_requested: bool) -> bool {
    !linux || !gpu_requested
}

fn candidate_pythons(storage: &DesktopStorage, engine_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(explicit) = std::env::var("GUITARIST_TOOLS_TRACKS_PYTHON")
        && !explicit.trim().is_empty()
    {
        candidates.push(PathBuf::from(explicit));
    }

    // 1. Pre-built SHA-256 verified CI Runtime Pack (highest priority). The
    // Linux pack is CPU-only, so it is the default unless the user explicitly
    // requests a non-CPU PyTorch backend with UV_TORCH_BACKEND.
    if use_prebuilt_runtime_pack() {
        candidates.push(runtime_pack::runtime_pack_python_path(storage));
    }

    // 2. App-managed uv virtualenv
    candidates.push(venv_python_path(&storage.tracks_venv_dir()));

    if let Some(dir) = engine_dir {
        candidates.push(venv_python_path(&dir.join(".venv")));
    }

    // Optional dev convenience: reuse sibling ../tracks/backend/.venv when present locally
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(projects_dir) = manifest_dir.parent().and_then(|p| p.parent()) {
        candidates.push(venv_python_path(
            &projects_dir.join("tracks").join("backend").join(".venv"),
        ));
    }

    candidates.extend(system_python_candidates());
    candidates
}

fn find_ready_python(storage: &DesktopStorage, engine_dir: Option<&Path>) -> Option<PathBuf> {
    candidate_pythons(storage, engine_dir)
        .into_iter()
        .find(|candidate| is_python_with_tracks_deps(candidate))
}

fn find_stt_ready_python(storage: &DesktopStorage, engine_dir: Option<&Path>) -> Option<PathBuf> {
    candidate_pythons(storage, engine_dir)
        .into_iter()
        .find(|candidate| is_python_with_stt_server(candidate))
}

#[cfg(target_os = "windows")]
fn is_windows_store_stub(path: &Path) -> bool {
    path.to_string_lossy()
        .to_ascii_lowercase()
        .contains("\\microsoft\\windowsapps\\")
}

#[cfg(target_os = "windows")]
fn resolve_windows_py_launcher(ver_flag: &str) -> Option<PathBuf> {
    let mut cmd = python_env::python_command(Path::new("py"));
    cmd.args([ver_flag, "-c", "import sys; print(sys.executable)"])
        .env("PATH", augmented_path_env())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    apply_no_window(&mut cmd);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let resolved = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if resolved.is_file() && !is_windows_store_stub(&resolved) {
        Some(resolved)
    } else {
        None
    }
}

fn system_python_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let mut list = Vec::new();
        for flag in ["-3.12", "-3.11", "-3.13"] {
            if let Some(exe) = resolve_windows_py_launcher(flag) {
                list.push(exe);
            }
        }
        for env_key in ["LOCALAPPDATA", "ProgramFiles"] {
            if let Ok(base) = std::env::var(env_key) {
                for ver in ["Python312", "Python311", "Python313"] {
                    let p = PathBuf::from(&base)
                        .join("Programs")
                        .join("Python")
                        .join(ver)
                        .join("python.exe");
                    if p.is_file() {
                        list.push(p);
                    }
                    let direct = PathBuf::from(&base).join(ver).join("python.exe");
                    if direct.is_file() {
                        list.push(direct);
                    }
                }
            }
        }
        list.push(PathBuf::from("python"));
        list.push(PathBuf::from("python3"));
        list
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/opt/homebrew/bin/python3.12"),
            PathBuf::from("/usr/local/bin/python3.12"),
            PathBuf::from("/Library/Frameworks/Python.framework/Versions/3.12/bin/python3"),
            PathBuf::from("/opt/homebrew/bin/python3.11"),
            PathBuf::from("/usr/local/bin/python3.11"),
            PathBuf::from("/Library/Frameworks/Python.framework/Versions/3.11/bin/python3"),
            PathBuf::from("/opt/homebrew/bin/python3.13"),
            PathBuf::from("/usr/local/bin/python3.13"),
            PathBuf::from("/Library/Frameworks/Python.framework/Versions/3.13/bin/python3"),
            PathBuf::from("python3.12"),
            PathBuf::from("python3.11"),
            PathBuf::from("python3.13"),
            PathBuf::from("/opt/homebrew/bin/python3"),
            PathBuf::from("/usr/local/bin/python3"),
            PathBuf::from("python3"),
            PathBuf::from("python"),
        ]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        vec![
            PathBuf::from("python3.12"),
            PathBuf::from("/usr/bin/python3.12"),
            PathBuf::from("/usr/local/bin/python3.12"),
            PathBuf::from("python3.11"),
            PathBuf::from("/usr/bin/python3.11"),
            PathBuf::from("/usr/local/bin/python3.11"),
            PathBuf::from("python3.13"),
            PathBuf::from("/usr/bin/python3.13"),
            PathBuf::from("/usr/local/bin/python3.13"),
            PathBuf::from("python3"),
            PathBuf::from("python"),
        ]
    }
}

fn probe_python_expr(python: &Path, expr: &str) -> bool {
    if python.is_absolute() && !python.is_file() {
        return false;
    }
    #[cfg(target_os = "windows")]
    if is_windows_store_stub(python) {
        return false;
    }
    let mut cmd = python_env::python_command(python);
    cmd.args(["-c", expr])
        .env("PATH", augmented_path_env())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_no_window(&mut cmd);
    cmd.status().is_ok_and(|s| s.success())
}

#[derive(Default, Clone, Copy)]
struct PythonCapabilities {
    tracks_ready: bool,
    beat_tracker_ready: bool,
    stt_ready: bool,
}

fn probe_python_capabilities(python: &Path) -> PythonCapabilities {
    if python.is_absolute() && !python.is_file() {
        return PythonCapabilities::default();
    }
    #[cfg(target_os = "windows")]
    if is_windows_store_stub(python) {
        return PythonCapabilities::default();
    }
    let expr = concat!(
        "import importlib.util as u; ",
        "has = lambda m: u.find_spec(m) is not None; ",
        "t = all(has(m) for m in ('fastapi','uvicorn','multipart','torch','audio_separator','demucs','soundfile','scipy','librosa','onnxruntime')); ",
        "exec(\"if t:\\n try:\\n  import torch\\n  assert hasattr(torch, 'Tensor')\\n except Exception:\\n  t = False\\n\"); ",
        "b = has('beat_this') and t; ",
        "s = all(has(m) for m in ('fastapi','uvicorn','multipart','soundfile','scipy','faster_whisper')); ",
        "print(f'{int(t)}{int(b)}{int(s)}')"
    );
    let mut cmd = python_env::python_command(python);
    cmd.args(["-c", expr])
        .env("PATH", augmented_path_env())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    apply_no_window(&mut cmd);
    let Ok(output) = cmd.output() else {
        return PythonCapabilities::default();
    };
    if !output.status.success() {
        return PythonCapabilities::default();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let trimmed = text.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 3 {
        return PythonCapabilities::default();
    }
    PythonCapabilities {
        tracks_ready: bytes[0] == b'1',
        beat_tracker_ready: bytes[1] == b'1',
        stt_ready: bytes[2] == b'1',
    }
}

fn is_python_with_tracks_deps(python: &Path) -> bool {
    probe_python_capabilities(python).tracks_ready
}

fn is_python_with_stt_server(python: &Path) -> bool {
    probe_python_capabilities(python).stt_ready
}

fn find_base_python() -> Option<PathBuf> {
    system_python_candidates().into_iter().find(|candidate| {
        probe_python_expr(
            candidate,
            "import sys; assert (3, 11) <= sys.version_info[:2] < (3, 14)",
        )
    })
}

fn has_ffmpeg_in_path(path_env: &str) -> bool {
    let check = |bin: &str| {
        let mut cmd = Command::new(bin);
        python_env::sanitize(&mut cmd);
        cmd.arg("-version")
            .env("PATH", path_env)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_no_window(&mut cmd);
        cmd.status().is_ok_and(|s| s.success())
    };
    check("ffmpeg") && check("ffprobe")
}

fn append_path_entries(base: &str, extras: &[String], sep: char) -> String {
    let mut parts: Vec<String> = if base.is_empty() {
        Vec::new()
    } else {
        vec![base.to_string()]
    };
    for extra in extras {
        if extra.is_empty() {
            continue;
        }
        if !parts
            .iter()
            .any(|p| p.split(sep).any(|seg| seg.eq_ignore_ascii_case(extra)))
        {
            parts.push(extra.clone());
        }
    }
    parts.join(&sep.to_string())
}

fn augmented_path_env() -> String {
    let base = std::env::var("PATH").unwrap_or_default();
    #[cfg(target_os = "macos")]
    {
        let extras = vec![
            "/opt/homebrew/bin".to_string(),
            "/usr/local/bin".to_string(),
            "/Library/Frameworks/Python.framework/Versions/3.12/bin".to_string(),
        ];
        append_path_entries(&base, &extras, ':')
    }
    #[cfg(target_os = "windows")]
    {
        let mut extras = vec![
            r"C:\ProgramData\chocolatey\bin".to_string(),
            r"C:\ffmpeg\bin".to_string(),
        ];
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            extras.push(format!(r"{local_app}\Microsoft\WinGet\Links"));
            extras.push(format!(r"{local_app}\Programs\Ollama"));
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            extras.push(format!(r"{profile}\scoop\shims"));
        }
        append_path_entries(&base, &extras, ';')
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut extras = vec!["/usr/local/bin".to_string()];
        if let Ok(home) = std::env::var("HOME") {
            extras.push(format!("{home}/.local/bin"));
        }
        append_path_entries(&base, &extras, ':')
    }
}

const fn python_install_hint() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "Python 3.11–3.13 was not found. Install Python 3.12 via `winget install Python.Python.3.12` (or from python.org) and try again."
    }
    #[cfg(target_os = "macos")]
    {
        "Python 3.11–3.13 was not found. Install Python 3.12 via `brew install python@3.12` (or from python.org) and try again."
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        "Python 3.11–3.13 was not found. Install Python 3.12 and venv (e.g. `sudo apt install python3.12 python3.12-venv`) and try again."
    }
}

fn pick_ephemeral_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Failed to allocate local port for Track Extraction: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to inspect allocated local port: {e}"))?
        .port();
    Ok(port)
}

fn spawn_uvicorn(
    python_path: &Path,
    engine_dir: &Path,
    storage_dir: &Path,
    models_dir: &Path,
    log_path: &Path,
    path_env: &str,
    port: u16,
) -> Result<Child, String> {
    let db_path = storage_dir.join("jobs.sqlite3");
    let stderr_stdio = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(log_path)
        .map_or_else(|_| Stdio::null(), Stdio::from);

    let mut cmd = python_env::python_command(python_path);
    cmd.args([
        "-m",
        "uvicorn",
        "app.main:app",
        "--host",
        "127.0.0.1",
        "--port",
        &port.to_string(),
        "--log-level",
        "warning",
    ])
    .current_dir(engine_dir)
    .env("PATH", path_env)
    .env("TRACKS_STORAGE_DIR", storage_dir)
    .env("TRACKS_DB_PATH", db_path)
    .env("TRACKS_MODELS_DIR", models_dir)
    .stdout(Stdio::null())
    .stderr(stderr_stdio);
    if let Some(ca_bundle) = python_env::ca_bundle_for_python(python_path) {
        cmd.env("SSL_CERT_FILE", &ca_bundle)
            .env("REQUESTS_CA_BUNDLE", &ca_bundle)
            .env("CURL_CA_BUNDLE", &ca_bundle);
    }
    apply_no_window(&mut cmd);
    cmd.spawn()
        .map_err(|e| format!("Failed to launch local Python engine: {e}"))
}

fn read_last_log_line(log_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(log_path).ok()?;
    text.lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

fn wait_for_port_ready(child: &mut Child, port: u16, log_path: &Path) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(STARTUP_TIMEOUT_SECS);
    while Instant::now() < deadline {
        if let Ok(Some(exit)) = child.try_wait() {
            let detail = read_last_log_line(log_path).map_or_default(|line| format!(" — {line}"));
            return Err(format!(
                "Local Python engine exited during startup (status: {exit}){detail}"
            ));
        }
        if TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_millis(120),
        )
        .is_ok()
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(STARTUP_POLL_MS));
    }
    let detail = read_last_log_line(log_path).map_or_default(|line| format!(" ({line})"));
    Err(format!(
        "Local Python engine timed out waiting to listen on localhost{detail}."
    ))
}

fn is_healthy_python_env(python: &Path) -> bool {
    probe_python_expr(
        python,
        concat!(
            "import encodings, importlib.util as u, sys; ",
            "assert (3, 11) <= sys.version_info[:2] < (3, 14); ",
            "assert (u.find_spec('torch') is None) or hasattr(__import__('torch'), 'Tensor')"
        ),
    )
}

/// Returns true on Linux when the user did not explicitly request a GPU backend,
/// so fallback `uv`/`pip` provisioning installs the portable CPU PyTorch wheel
/// instead of ~3.5 GB CUDA wheels.
fn should_force_linux_cpu_torch() -> bool {
    should_force_linux_cpu_torch_for(
        cfg!(target_os = "linux"),
        uv_bootstrap::gpu_backend_requested(),
    )
}

const fn should_force_linux_cpu_torch_for(linux: bool, gpu_requested: bool) -> bool {
    linux && !gpu_requested
}

fn build_uv_tracks_install_args(
    target: &str,
    use_requirements_file: bool,
    force_cpu_torch: bool,
    is_macos_x86_64: bool,
) -> Vec<&str> {
    let mut args = Vec::new();
    if force_cpu_torch {
        args.push("--torch-backend=cpu");
    }
    if is_macos_x86_64 {
        args.push("numpy>=1.26.0,<2");
    }
    if use_requirements_file {
        args.push("-r");
    }
    args.push(target);
    args
}

fn verify_torch_import(python: &Path, cwd: &Path) -> Result<(), String> {
    run_checked_step(
        python,
        &["-c", "import torch; assert torch.zeros(1).item() == 0.0"],
        cwd,
        "PyTorch failed runtime self-check after installation",
    )
}

fn ensure_venv_created(app: &AppHandle, storage: &DesktopStorage) -> Result<PathBuf, String> {
    let venv_dir = storage.tracks_venv_dir();
    let venv_python = venv_python_path(&venv_dir);

    let needs_create = if venv_python.is_file() {
        if is_healthy_python_env(&venv_python) {
            false
        } else {
            let _ = app.emit(
                "tracks:setup-log",
                "Detected damaged local Python environment; recreating cleanly...",
            );
            let _ = std::fs::remove_dir_all(&venv_dir);
            true
        }
    } else {
        true
    };

    if needs_create {
        let path_env = augmented_path_env();
        // Self-contained first: auto-provision Astral `uv` + relocatable Python 3.12 (zero prerequisites!)
        let uv_attempt = uv_bootstrap::ensure_uv_binary(app, storage, &path_env)
            .and_then(|uv_bin| uv_bootstrap::create_managed_venv(app, &uv_bin, storage, &path_env));

        if let Err(uv_err) = uv_attempt {
            // Clean offline fallback: reuse system Python 3.11–3.13 if available
            let base_python = find_base_python().ok_or_else(|| {
                format!(
                    "Automatic self-contained Python setup failed ({uv_err}). Offline fallback: {}",
                    python_install_hint()
                )
            })?;
            let _ = app.emit(
                "tracks:setup-log",
                format!(
                    "Creating local Python environment using system Python in {}...",
                    venv_dir.display()
                ),
            );
            let parent_dir = venv_dir.parent().unwrap_or(venv_dir.as_path());
            run_checked_step(
                &base_python,
                &["-m", "venv", &venv_dir.to_string_lossy()],
                parent_dir,
                "Creating virtual environment failed",
            )?;
        }
    }

    Ok(venv_python)
}

fn run_venv_setup(
    app: &AppHandle,
    storage: &DesktopStorage,
    engine_dir: &Path,
) -> Result<(), String> {
    // 1. Prefer the CI-built, SHA-256-verified standalone Studio Runtime Pack on
    // platforms where it exists. The Linux pack is CPU-only, so it is used by
    // default; an explicit non-CPU UV_TORCH_BACKEND switches to GPU-aware uv
    // provisioning instead.
    let use_runtime_pack = use_prebuilt_runtime_pack();
    if use_runtime_pack {
        match runtime_pack::install_verified_runtime_pack(app, storage) {
            Ok(pack_python) if is_python_with_tracks_deps(&pack_python) => {
                let _ = app.emit(
                    "tracks:setup-log",
                    "Verified Studio AI Runtime Pack installed — starting service...",
                );
                return Ok(());
            }
            Ok(_) => {
                let _ = app.emit(
                    "tracks:setup-log",
                    "Runtime pack incomplete; falling back to local uv provisioning...",
                );
            }
            Err(pack_err) => {
                let _ = app.emit(
                    "tracks:setup-log",
                    format!(
                        "Pre-built runtime pack unavailable ({pack_err}); provisioning via self-contained uv..."
                    ),
                );
            }
        }
    } else {
        let _ = app.emit(
            "tracks:setup-log",
            "UV_TORCH_BACKEND requests a GPU backend; provisioning GPU-aware PyTorch wheels with uv...",
        );
    }

    let venv_dir = storage.tracks_venv_dir();
    let venv_python = ensure_venv_created(app, storage)?;
    let path_env = augmented_path_env();
    let uv_bin = uv_bootstrap::find_existing_uv(storage, &path_env);

    let _ = app.emit(
        "tracks:setup-log",
        "Installing FastAPI, HT-Demucs, BS-RoFormer, Beat This!, and DSP dependencies (first run can take several minutes)...",
    );

    // Prefer installing from requirements.txt so read-only app bundles never receive *.egg-info writes
    let req_file = engine_dir.join("requirements.txt");
    let force_cpu_torch = should_force_linux_cpu_torch();
    let is_macos_x86_64 = cfg!(all(target_os = "macos", target_arch = "x86_64"));
    if let Some(uv) = uv_bin {
        if req_file.is_file() {
            let req_str = req_file.to_string_lossy().to_string();
            let args =
                build_uv_tracks_install_args(&req_str, true, force_cpu_torch, is_macos_x86_64);
            uv_bootstrap::uv_pip_install(
                &uv,
                &venv_python,
                storage,
                &args,
                &venv_dir,
                &path_env,
                "Installing Track Extraction dependencies failed",
            )?;
        } else {
            let args = build_uv_tracks_install_args(".", false, force_cpu_torch, is_macos_x86_64);
            uv_bootstrap::uv_pip_install(
                &uv,
                &venv_python,
                storage,
                &args,
                engine_dir,
                &path_env,
                "Installing Track Extraction dependencies failed",
            )?;
        }
    } else {
        run_checked_step(
            &venv_python,
            &["-m", "pip", "install", "--upgrade", "pip"],
            &venv_dir,
            "Upgrading pip failed",
        )?;
        if force_cpu_torch {
            run_checked_step(
                &venv_python,
                &[
                    "-m",
                    "pip",
                    "install",
                    "--index-url",
                    "https://download.pytorch.org/whl/cpu",
                    "torch",
                ],
                &venv_dir,
                "Installing CPU PyTorch failed",
            )?;
        }
        if req_file.is_file() {
            let req_str = req_file.to_string_lossy().to_string();
            run_checked_step(
                &venv_python,
                &["-m", "pip", "install", "-r", &req_str],
                &venv_dir,
                "Installing Track Extraction dependencies failed",
            )?;
        } else {
            run_checked_step(
                &venv_python,
                &["-m", "pip", "install", "."],
                engine_dir,
                "Installing Track Extraction dependencies failed",
            )?;
        }
    }

    verify_torch_import(&venv_python, &venv_dir)?;
    let _ = app.emit(
        "tracks:setup-log",
        "Extraction engine ready — starting service...",
    );
    Ok(())
}

fn run_checked_step(
    bin: &Path,
    args: &[&str],
    cwd: &Path,
    error_prefix: &str,
) -> Result<(), String> {
    let mut cmd = python_env::python_command(bin);
    cmd.args(args)
        .current_dir(cwd)
        .env("PATH", augmented_path_env());
    apply_no_window(&mut cmd);

    let output = cmd.output().map_err(|e| format!("{error_prefix}: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = uv_bootstrap::extract_concise_stderr(&stderr);
        return Err(format!("{error_prefix}: {detail}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_valid_ephemeral_port() {
        let port = pick_ephemeral_port().expect("binds ephemeral port");
        assert!(port > 0);
    }

    #[test]
    fn resolves_venv_python_path_for_current_os() {
        let path = venv_python_path(Path::new("/tmp/test-venv"));
        let rendered = path.to_string_lossy();
        #[cfg(target_os = "windows")]
        assert!(rendered.ends_with("Scripts\\python.exe"));
        #[cfg(not(target_os = "windows"))]
        assert!(rendered.ends_with("bin/python"));
    }

    #[test]
    fn deduplicates_augmented_path_entries() {
        let out = append_path_entries(
            "/usr/bin:/opt/homebrew/bin",
            &[
                "/opt/homebrew/bin".to_string(),
                "/usr/local/bin".to_string(),
            ],
            ':',
        );
        assert_eq!(out, "/usr/bin:/opt/homebrew/bin:/usr/local/bin");
    }

    #[test]
    fn tracks_requirements_use_valid_python_multipart_spec() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let reqs = std::fs::read_to_string(manifest_dir.join("tracks-engine/requirements.txt"))
            .expect("reads tracks-engine/requirements.txt");
        let pyproject = std::fs::read_to_string(manifest_dir.join("tracks-engine/pyproject.toml"))
            .expect("reads tracks-engine/pyproject.toml");

        assert!(
            reqs.contains("python-multipart>=0.0.12") && !reqs.contains("python-multipart>=0.12."),
            "requirements.txt must pin valid python-multipart>=0.0.x"
        );
        assert!(
            pyproject.contains("python-multipart>=0.0.12")
                && !pyproject.contains("python-multipart>=0.12."),
            "pyproject.toml must pin valid python-multipart>=0.0.x"
        );
        for (label, content) in [("requirements.txt", &reqs), ("pyproject.toml", &pyproject)] {
            assert!(
                content.contains("audio-separator[cpu]==0.24.1; sys_platform == \"darwin\" and platform_machine == \"x86_64\""),
                "{label} must pin audio-separator[cpu]==0.24.1 on macOS Intel x86_64 (torch<=2.2.2)"
            );
            assert!(
                content.contains(
                    "torch==2.2.2; sys_platform == \"darwin\" and platform_machine == \"x86_64\""
                ),
                "{label} must pin torch==2.2.2 on macOS Intel x86_64"
            );
            assert!(
                content.contains(
                    "demucs==4.0.1; sys_platform == \"darwin\" and platform_machine == \"x86_64\""
                ),
                "{label} must pin demucs==4.0.1 on macOS Intel x86_64 (avoids sphn>=0.1.12 without x86_64 wheels)"
            );
            assert!(
                content.contains(
                    "numba<0.63; sys_platform == \"darwin\" and platform_machine == \"x86_64\""
                ) && content.contains(
                    "llvmlite<0.46; sys_platform == \"darwin\" and platform_machine == \"x86_64\""
                ),
                "{label} must pin numba<0.63 and llvmlite<0.46 on macOS Intel x86_64 (last prebuilt x86_64 wheels)"
            );
        }
    }

    #[test]
    fn linux_prefers_the_cpu_runtime_pack_unless_a_gpu_backend_is_requested() {
        assert!(use_prebuilt_runtime_pack_for(true, false));
        assert!(!use_prebuilt_runtime_pack_for(true, true));
        assert!(use_prebuilt_runtime_pack_for(false, false));
        assert!(use_prebuilt_runtime_pack_for(false, true));
    }

    #[test]
    fn linux_fallback_forces_cpu_torch_unless_a_gpu_backend_is_requested() {
        assert!(should_force_linux_cpu_torch_for(true, false));
        assert!(!should_force_linux_cpu_torch_for(true, true));
        assert!(!should_force_linux_cpu_torch_for(false, false));
        assert!(!should_force_linux_cpu_torch_for(false, true));
    }

    #[test]
    fn builds_cpu_torch_uv_args_for_non_nvidia_linux_and_numpy_pin_for_intel_mac() {
        let linux_cpu = build_uv_tracks_install_args("requirements.txt", true, true, false);
        assert_eq!(
            linux_cpu,
            vec!["--torch-backend=cpu", "-r", "requirements.txt"]
        );

        let intel_mac = build_uv_tracks_install_args(".", false, false, true);
        assert_eq!(intel_mac, vec!["numpy>=1.26.0,<2", "."]);

        let default_args = build_uv_tracks_install_args("requirements.txt", true, false, false);
        assert_eq!(default_args, vec!["-r", "requirements.txt"]);
    }
}
