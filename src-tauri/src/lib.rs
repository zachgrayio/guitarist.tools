mod audio;
mod audio_decode;
mod dropped_files;
mod models_manager;
mod portable;
mod python_env;
mod recording;
mod recording_audio;
mod runtime_pack;
mod sidecars;
mod storage;
mod tone3000;
mod tracks;
mod uv_bootstrap;
mod webview_debug;

use std::path::PathBuf;
use std::sync::Arc;

use audio::diagnostics::RhythmDiagnosticSummary;
use audio::engine::{
    AudioDeviceList, CoreAudioEngine, EngineParamPatch, EngineStartConfig, EngineStatusSnapshot,
};
use audio::loopback::LoopbackTestResult;
use audio::rig::commands as live_rig;
use audio::rig::engine::LiveRigEngine;
use dropped_files::DroppedFilesAllowlist;
use models_manager::{LocalModelStatus, StandaloneEnvironmentSummary};
use recording::{RecordingSaveResult, RecordingSessionStart, VideoRecordingManager};
use recording_audio::{PlayAlongAudioCapture, PlayAlongCaptureInfo};
use storage::{DesktopStorage, DesktopStorageInfo};
use tauri::{AppHandle, Manager, RunEvent, State};
use tracks::{TracksEngineManager, TracksEngineStatus};

/// Non-blocking native audio device enumeration (off main UI thread to prevent tab-switch freezes).
#[tauri::command]
async fn list_audio_devices(
    _engine: State<'_, Arc<CoreAudioEngine>>,
) -> Result<AudioDeviceList, String> {
    tauri::async_runtime::spawn_blocking(CoreAudioEngine::list_devices)
        .await
        .map_err(|e| format!("Audio device scan failed: {e}"))
}

/// Non-blocking native dual-stream audio startup (runs on background worker pool).
#[tauri::command]
async fn start_audio_engine(
    app: AppHandle,
    engine: State<'_, Arc<CoreAudioEngine>>,
    config: EngineStartConfig,
) -> Result<EngineStatusSnapshot, String> {
    let engine = Arc::clone(engine.inner());
    tauri::async_runtime::spawn_blocking(move || engine.start(app, config))
        .await
        .map_err(|e| format!("Audio engine startup failed: {e}"))?
}

/// Non-blocking stream teardown when navigating away from Exercises.
#[tauri::command]
async fn stop_audio_engine(engine: State<'_, Arc<CoreAudioEngine>>) -> Result<(), String> {
    let engine = Arc::clone(engine.inner());
    tauri::async_runtime::spawn_blocking(move || engine.stop())
        .await
        .map_err(|e| format!("Audio engine stop failed: {e}"))
}

#[tauri::command]
fn set_metronome_running(engine: State<'_, Arc<CoreAudioEngine>>, playing: bool) {
    engine.set_metronome_playing(playing);
}

#[tauri::command]
fn update_audio_params(engine: State<'_, Arc<CoreAudioEngine>>, patch: EngineParamPatch) {
    engine.update_params(patch);
}

#[tauri::command]
fn get_audio_status(engine: State<'_, Arc<CoreAudioEngine>>) -> EngineStatusSnapshot {
    engine.status()
}

#[tauri::command]
async fn run_loopback_test(
    engine: State<'_, Arc<CoreAudioEngine>>,
) -> Result<LoopbackTestResult, String> {
    let engine = Arc::clone(engine.inner());
    tauri::async_runtime::spawn_blocking(move || engine.run_loopback_test())
        .await
        .map_err(|e| format!("Loopback test failed: {e}"))?
}

#[tauri::command]
async fn start_rhythm_diagnostics(
    engine: State<'_, Arc<CoreAudioEngine>>,
    pattern_id: String,
    duration_secs: Option<f64>,
) -> Result<(), String> {
    let engine = Arc::clone(engine.inner());
    let secs = duration_secs.unwrap_or(10.0);
    tauri::async_runtime::spawn_blocking(move || engine.start_diagnostics(pattern_id, secs))
        .await
        .map_err(|e| format!("Failed to start rhythm diagnostics: {e}"))?
}

#[tauri::command]
async fn stop_rhythm_diagnostics(
    engine: State<'_, Arc<CoreAudioEngine>>,
    storage: State<'_, Arc<DesktopStorage>>,
) -> Result<RhythmDiagnosticSummary, String> {
    let engine = Arc::clone(engine.inner());
    let out_dir = storage.data_dir().join("rhythm-debug");
    tauri::async_runtime::spawn_blocking(move || engine.stop_diagnostics(&out_dir))
        .await
        .map_err(|e| format!("Failed to save rhythm diagnostics: {e}"))?
}

// ---------------------------------------------------------------------------
// Portable Desktop Filesystem Storage Commands
// ---------------------------------------------------------------------------

#[tauri::command]
async fn get_desktop_storage_info(
    storage: State<'_, Arc<DesktopStorage>>,
) -> Result<DesktopStorageInfo, String> {
    let storage = Arc::clone(storage.inner());
    tauri::async_runtime::spawn_blocking(move || storage.info())
        .await
        .map_err(|e| format!("Failed to inspect desktop storage: {e}"))
}

#[tauri::command]
async fn read_desktop_document(
    storage: State<'_, Arc<DesktopStorage>>,
    doc_key: String,
) -> Result<Option<String>, String> {
    let storage = Arc::clone(storage.inner());
    tauri::async_runtime::spawn_blocking(move || storage.read_document(&doc_key))
        .await
        .map_err(|e| format!("Failed to read desktop document: {e}"))?
}

#[tauri::command]
async fn write_desktop_document(
    storage: State<'_, Arc<DesktopStorage>>,
    doc_key: String,
    json_content: String,
) -> Result<(), String> {
    let storage = Arc::clone(storage.inner());
    tauri::async_runtime::spawn_blocking(move || storage.write_document(&doc_key, &json_content))
        .await
        .map_err(|e| format!("Failed to write desktop document: {e}"))?
}

#[tauri::command]
async fn set_desktop_data_dir(
    storage: State<'_, Arc<DesktopStorage>>,
    tracks_mgr: State<'_, Arc<TracksEngineManager>>,
    new_dir: Option<String>,
    migrate_existing: bool,
) -> Result<DesktopStorageInfo, String> {
    let storage = Arc::clone(storage.inner());
    let tracks_mgr = Arc::clone(tracks_mgr.inner());
    tauri::async_runtime::spawn_blocking(move || {
        // Stop sidecar first so SQLite locks are released before migrating or switching folders
        tracks_mgr.stop();
        storage.set_custom_data_dir(new_dir, migrate_existing)
    })
    .await
    .map_err(|e| format!("Failed to update desktop data directory: {e}"))?
}

const ALLOWED_RELEASE_URL_PREFIX: &str =
    "https://github.com/Guitarist-Tools/guitarist.tools/releases";

fn validate_release_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    let Some(suffix) = trimmed.strip_prefix(ALLOWED_RELEASE_URL_PREFIX) else {
        return Err("Only official guitarist.tools GitHub release URLs can be opened.".to_string());
    };
    let is_valid_suffix = suffix.is_empty()
        || (suffix.starts_with('/')
            && !suffix.contains("..")
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_')));
    if is_valid_suffix {
        Ok(trimmed)
    } else {
        Err("Only official guitarist.tools GitHub release URLs can be opened.".to_string())
    }
}

fn open_url_in_system_browser(url: &str) -> Result<(), String> {
    let safe_url = validate_release_url(url)?;

    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(safe_url).status();

    #[cfg(target_os = "windows")]
    let status = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Use rundll32 FileProtocolHandler directly instead of `cmd /C start` so no shell metacharacters are parsed.
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", safe_url])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
    };

    #[cfg(all(unix, not(target_os = "macos")))]
    let status = std::process::Command::new("xdg-open")
        .arg(safe_url)
        .status();

    match status {
        Ok(exit) if exit.success() => Ok(()),
        Ok(exit) => Err(format!("System browser exited with status {exit}")),
        Err(err) => Err(format!("Could not launch system browser: {err}")),
    }
}

#[tauri::command]
async fn open_release_url(url: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || open_url_in_system_browser(&url))
        .await
        .map_err(|e| format!("Failed to open release page: {e}"))?
}

#[tauri::command]
async fn reveal_desktop_data_dir(
    storage: State<'_, Arc<DesktopStorage>>,
    subpath: Option<String>,
) -> Result<(), String> {
    let storage = Arc::clone(storage.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let base = storage.data_dir();
        let target: PathBuf = match subpath.as_deref() {
            None | Some("") => base,
            Some("tracks") => storage.tracks_dir(),
            Some("models") => storage.models_cache_dir(),
            Some(job_id)
                if job_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') =>
            {
                let stems = storage.tracks_dir().join(job_id).join("stems");
                if stems.is_dir() {
                    stems
                } else {
                    storage.tracks_dir().join(job_id)
                }
            }
            Some(invalid) => {
                return Err(format!("Invalid storage subpath requested: '{invalid}'"));
            }
        };
        storage::reveal_path_in_os(&target)
    })
    .await
    .map_err(|e| format!("Failed to open folder: {e}"))?
}

#[tauri::command]
async fn save_exported_pdf(
    app: AppHandle,
    storage: State<'_, Arc<DesktopStorage>>,
    filename: String,
    bytes: Vec<u8>,
) -> Result<String, String> {
    let base_dir = app
        .path()
        .download_dir()
        .unwrap_or_else(|_| storage.data_dir().join("exports"));
    tauri::async_runtime::spawn_blocking(move || save_pdf_to_dir(&base_dir, &filename, &bytes))
        .await
        .map_err(|e| format!("Failed to export PDF: {e}"))?
}

fn save_pdf_to_dir(dir: &std::path::Path, raw_name: &str, bytes: &[u8]) -> Result<String, String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Could not prepare export directory {}: {e}", dir.display()))?;
    let clean_name = sanitize_pdf_filename(raw_name);
    let target = resolve_unique_pdf_path(dir, &clean_name);
    std::fs::write(&target, bytes)
        .map_err(|e| format!("Failed to write PDF {}: {e}", target.display()))?;
    let _ = storage::reveal_path_in_os(&target);
    Ok(target.to_string_lossy().to_string())
}

fn sanitize_pdf_filename(raw_name: &str) -> String {
    let base = std::path::Path::new(raw_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("guitar-tab.pdf");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' || c == ' ' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        return "guitar-tab.pdf".to_string();
    }
    if trimmed.to_ascii_lowercase().ends_with(".pdf") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.pdf")
    }
}

fn resolve_unique_pdf_path(dir: &std::path::Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let stem = candidate
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("guitar-tab");
    for idx in 2..=999 {
        let next = dir.join(format!("{stem} ({idx}).pdf"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}-{}.pdf", std::process::id()))
}

// ---------------------------------------------------------------------------
// Play-Along Video Recording Commands (Auto-Save to OS Movies Directory)
// ---------------------------------------------------------------------------

fn resolve_movies_dir(app: &AppHandle, storage: &DesktopStorage) -> PathBuf {
    app.path()
        .video_dir()
        .unwrap_or_else(|_| storage.data_dir().join("recordings"))
}

#[tauri::command]
async fn get_movies_directory(
    app: AppHandle,
    storage: State<'_, Arc<DesktopStorage>>,
) -> Result<String, String> {
    let dir = resolve_movies_dir(&app, storage.inner());
    Ok(dir.to_string_lossy().to_string())
}

#[tauri::command]
async fn begin_video_recording(
    app: AppHandle,
    storage: State<'_, Arc<DesktopStorage>>,
    recorder: State<'_, Arc<VideoRecordingManager>>,
    filename: String,
) -> Result<RecordingSessionStart, String> {
    let movies_dir = resolve_movies_dir(&app, storage.inner());
    let recorder = Arc::clone(recorder.inner());
    tauri::async_runtime::spawn_blocking(move || recorder.begin_session(&movies_dir, &filename))
        .await
        .map_err(|e| format!("Failed to start video recording file: {e}"))?
}

#[tauri::command]
async fn append_video_recording_chunk(
    request: tauri::ipc::Request<'_>,
    recorder: State<'_, Arc<VideoRecordingManager>>,
) -> Result<u64, String> {
    let session_id = request
        .headers()
        .get("x-recording-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .ok_or_else(|| "Missing x-recording-session-id header.".to_string())?;
    let bytes = match request.body() {
        tauri::ipc::InvokeBody::Raw(raw) => raw.clone(),
        tauri::ipc::InvokeBody::Json(_) => {
            return Err("Expected raw binary video chunk body.".to_string());
        }
    };
    let recorder = Arc::clone(recorder.inner());
    tauri::async_runtime::spawn_blocking(move || recorder.append_chunk(&session_id, &bytes))
        .await
        .map_err(|e| format!("Failed to write recording chunk: {e}"))?
}

#[tauri::command]
async fn finish_video_recording(
    recorder: State<'_, Arc<VideoRecordingManager>>,
    session_id: String,
) -> Result<RecordingSaveResult, String> {
    let recorder = Arc::clone(recorder.inner());
    tauri::async_runtime::spawn_blocking(move || recorder.finish_session(&session_id))
        .await
        .map_err(|e| format!("Failed to finish video recording: {e}"))?
}

#[tauri::command]
async fn cancel_video_recording(
    recorder: State<'_, Arc<VideoRecordingManager>>,
    session_id: String,
) -> Result<(), String> {
    let recorder = Arc::clone(recorder.inner());
    tauri::async_runtime::spawn_blocking(move || recorder.cancel_session(&session_id))
        .await
        .map_err(|e| format!("Failed to cancel video recording: {e}"))
}

#[tauri::command]
async fn reveal_saved_video(
    app: AppHandle,
    storage: State<'_, Arc<DesktopStorage>>,
    path: String,
) -> Result<(), String> {
    let movies_dir = resolve_movies_dir(&app, storage.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let target = PathBuf::from(&path);
        if !recording::is_path_inside_dir(&target, &movies_dir) {
            return Err("Refusing to reveal path outside the Movies directory.".to_string());
        }
        storage::reveal_path_in_os(&target)
    })
    .await
    .map_err(|e| format!("Failed to reveal saved video: {e}"))?
}

#[tauri::command]
async fn start_play_along_audio_capture(
    capture: State<'_, Arc<PlayAlongAudioCapture>>,
    device_name: Option<String>,
    channel_mode: String,
    on_packet: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<PlayAlongCaptureInfo, String> {
    let capture = Arc::clone(capture.inner());
    tauri::async_runtime::spawn_blocking(move || {
        capture.start(device_name, &channel_mode, on_packet)
    })
    .await
    .map_err(|e| format!("Failed to start native audio capture: {e}"))?
}

#[tauri::command]
async fn stop_play_along_audio_capture(
    capture: State<'_, Arc<PlayAlongAudioCapture>>,
) -> Result<(), String> {
    let capture = Arc::clone(capture.inner());
    tauri::async_runtime::spawn_blocking(move || capture.stop())
        .await
        .map_err(|e| format!("Failed to stop native audio capture: {e}"))
}

#[tauri::command]
fn set_play_along_audio_channel_mode(
    capture: State<'_, Arc<PlayAlongAudioCapture>>,
    channel_mode: String,
) {
    capture.set_channel_mode(&channel_mode);
}

#[tauri::command]
fn set_play_along_audio_streaming(capture: State<'_, Arc<PlayAlongAudioCapture>>, enabled: bool) {
    capture.set_streaming(enabled);
}

// ---------------------------------------------------------------------------
// Local AI Track Extraction Sidecar Commands
// ---------------------------------------------------------------------------

#[tauri::command]
async fn get_tracks_engine_status(
    app: AppHandle,
    storage: State<'_, Arc<DesktopStorage>>,
    tracks_mgr: State<'_, Arc<TracksEngineManager>>,
) -> Result<TracksEngineStatus, String> {
    let storage = Arc::clone(storage.inner());
    let tracks_mgr = Arc::clone(tracks_mgr.inner());
    tauri::async_runtime::spawn_blocking(move || tracks_mgr.status(&app, &storage))
        .await
        .map_err(|e| format!("Failed to query Track Extraction engine: {e}"))
}

#[tauri::command]
async fn start_tracks_engine(
    app: AppHandle,
    storage: State<'_, Arc<DesktopStorage>>,
    tracks_mgr: State<'_, Arc<TracksEngineManager>>,
) -> Result<TracksEngineStatus, String> {
    let storage = Arc::clone(storage.inner());
    let tracks_mgr = Arc::clone(tracks_mgr.inner());
    tauri::async_runtime::spawn_blocking(move || tracks_mgr.ensure_started(&app, &storage))
        .await
        .map_err(|e| format!("Failed to start Track Extraction engine: {e}"))?
}

#[tauri::command]
async fn setup_tracks_engine(
    app: AppHandle,
    storage: State<'_, Arc<DesktopStorage>>,
    tracks_mgr: State<'_, Arc<TracksEngineManager>>,
) -> Result<TracksEngineStatus, String> {
    let storage = Arc::clone(storage.inner());
    let tracks_mgr = Arc::clone(tracks_mgr.inner());
    tauri::async_runtime::spawn_blocking(move || tracks_mgr.setup_engine(&app, &storage))
        .await
        .map_err(|e| format!("Failed to set up Track Extraction engine: {e}"))?
}

#[tauri::command]
async fn stop_tracks_engine(tracks_mgr: State<'_, Arc<TracksEngineManager>>) -> Result<(), String> {
    let tracks_mgr = Arc::clone(tracks_mgr.inner());
    tauri::async_runtime::spawn_blocking(move || tracks_mgr.stop())
        .await
        .map_err(|e| format!("Failed to stop Track Extraction engine: {e}"))
}

/// Decodes MP3/M4A/MP4/AAC/FLAC/OGG/WAV audio natively in Rust (`symphonia`) to 16-bit PCM WAV,
/// removing any requirement for external `ffmpeg` binaries during song import.
#[tauri::command]
async fn decode_audio_to_wav(
    request: tauri::ipc::Request<'_>,
) -> Result<tauri::ipc::Response, String> {
    let ext_hint = request
        .headers()
        .get("x-audio-ext")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let raw_bytes = match request.body() {
        tauri::ipc::InvokeBody::Raw(raw) => raw.clone(),
        tauri::ipc::InvokeBody::Json(_) => {
            return Err("Expected raw binary audio payload.".to_string());
        }
    };
    let wav_bytes = tauri::async_runtime::spawn_blocking(move || {
        audio_decode::decode_audio_bytes_to_wav(raw_bytes, ext_hint.as_deref())
    })
    .await
    .map_err(|e| format!("Native audio decode task failed: {e}"))??;
    Ok(tauri::ipc::Response::new(wav_bytes))
}

/// Reads a file that was genuinely dropped onto the application window via Tauri's native OS
/// drag-and-drop event (bypassing WebKitGTK's HTML5 `dataTransfer.files` restrictions on Linux).
#[tauri::command]
async fn read_dropped_file(
    path: String,
    allowlist: State<'_, Arc<DroppedFilesAllowlist>>,
) -> Result<tauri::ipc::Response, String> {
    let allowlist = Arc::clone(allowlist.inner());
    let bytes = tauri::async_runtime::spawn_blocking(move || {
        dropped_files::read_dropped_file_bytes(&allowlist, &path)
    })
    .await
    .map_err(|e| format!("Dropped file read task failed: {e}"))??;
    Ok(tauri::ipc::Response::new(bytes))
}

// ---------------------------------------------------------------------------
// Standalone Local Separation & Beat Models
// ---------------------------------------------------------------------------

#[tauri::command]
async fn list_local_models(
    app: AppHandle,
    storage: State<'_, Arc<DesktopStorage>>,
) -> Result<StandaloneEnvironmentSummary, String> {
    let storage = Arc::clone(storage.inner());
    tauri::async_runtime::spawn_blocking(move || models_manager::list_local_models(&app, &storage))
        .await
        .map_err(|e| format!("Failed to list local models: {e}"))
}

#[tauri::command]
async fn download_local_model(
    app: AppHandle,
    storage: State<'_, Arc<DesktopStorage>>,
    model_id: String,
) -> Result<LocalModelStatus, String> {
    let storage = Arc::clone(storage.inner());
    tauri::async_runtime::spawn_blocking(move || {
        models_manager::download_local_model(&app, &storage, &model_id)
    })
    .await
    .map_err(|e| format!("Failed to download local model: {e}"))?
}

#[tauri::command]
async fn delete_local_model(
    storage: State<'_, Arc<DesktopStorage>>,
    model_id: String,
) -> Result<LocalModelStatus, String> {
    let storage = Arc::clone(storage.inner());
    tauri::async_runtime::spawn_blocking(move || {
        models_manager::delete_local_model(&storage, &model_id)
    })
    .await
    .map_err(|e| format!("Failed to delete local model: {e}"))?
}

#[cfg(all(target_os = "linux", webkit_needs_dmabuf_workaround))]
fn configure_webkit_rendering() {
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        // WebKitGTK before 2.54 can spin the web process indefinitely with its
        // DMA-BUF renderer on some Mesa/GBM stacks (seen with the Ubuntu 22.04
        // AppImage on NixOS). The GLX fallback still uses the GPU.
        // SAFETY: Called once at the very start of `run()` before any background threads are spawned.
        unsafe {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }
}

#[cfg(not(all(target_os = "linux", webkit_needs_dmabuf_workaround)))]
const fn configure_webkit_rendering() {}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
#[expect(
    clippy::too_many_lines,
    reason = "Tauri entry point wires plugins, managed state, and the full IPC command handler list"
)]
pub fn run() {
    configure_webkit_rendering();

    let tracks_manager = Arc::new(TracksEngineManager::new());
    let tracks_manager_for_boot = Arc::clone(&tracks_manager);
    let tracks_manager_for_exit = Arc::clone(&tracks_manager);
    let recording_manager = Arc::new(VideoRecordingManager::new());
    let recording_manager_for_exit = Arc::clone(&recording_manager);
    let play_along_capture = Arc::new(PlayAlongAudioCapture::new());
    let play_along_capture_for_exit = Arc::clone(&play_along_capture);
    let dropped_files = Arc::new(DroppedFilesAllowlist::new());
    let dropped_files_for_window = Arc::clone(&dropped_files);
    let dropped_files_for_run = Arc::clone(&dropped_files);

    let mut context = tauri::generate_context!();
    let is_portable = portable::configure_context(&mut context);
    webview_debug::configure_context(&mut context);

    let app = match tauri::Builder::default()
        .on_window_event(move |_window, event| {
            if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event {
                dropped_files_for_window.record_drop(paths);
            }
        })
        .setup(move |app| {
            let config_dir = app
                .path()
                .app_config_dir()
                .map_err(|e| format!("Unable to resolve OS config directory: {e}"))?;
            let default_data_dir = app
                .path()
                .app_data_dir()
                .map_err(|e| format!("Unable to resolve OS data directory: {e}"))?;
            let storage = Arc::new(DesktopStorage::new(
                config_dir,
                default_data_dir,
                is_portable,
            )?);
            app.manage(Arc::clone(&storage));

            // Pre-warm the local Songs sidecar in the background at app launch so opening Songs is instant.
            let boot_handle = app.handle().clone();
            let boot_storage = Arc::clone(&storage);
            let boot_tracks = Arc::clone(&tracks_manager_for_boot);
            std::thread::spawn(move || {
                let _ = boot_tracks.ensure_started(&boot_handle, &boot_storage);
            });
            Ok(())
        })
        .manage(Arc::new(CoreAudioEngine::new()))
        .manage(Arc::new(LiveRigEngine::new()))
        .manage(Arc::new(tone3000::Tone3000Manager::new()))
        .manage(recording_manager)
        .manage(play_along_capture)
        .manage(tracks_manager)
        .manage(dropped_files)
        .invoke_handler(tauri::generate_handler![
            list_audio_devices,
            start_audio_engine,
            stop_audio_engine,
            set_metronome_running,
            update_audio_params,
            get_audio_status,
            live_rig::live_rig_start,
            live_rig::live_rig_stop,
            live_rig::live_rig_set_params,
            live_rig::live_rig_load_model,
            live_rig::live_rig_set_ir,
            live_rig::live_rig_set_pedals,
            live_rig::live_rig_set_input_channel,
            live_rig::live_rig_set_output_pair,
            live_rig::live_rig_set_output_open,
            live_rig::live_rig_status,
            live_rig::live_rig_list_drivers,
            live_rig::rig_list_user_presets,
            live_rig::rig_save_new_user_preset,
            live_rig::rig_overwrite_user_preset,
            live_rig::rig_delete_user_preset,
            run_loopback_test,
            start_rhythm_diagnostics,
            stop_rhythm_diagnostics,
            get_desktop_storage_info,
            read_desktop_document,
            write_desktop_document,
            set_desktop_data_dir,
            open_release_url,
            reveal_desktop_data_dir,
            save_exported_pdf,
            get_movies_directory,
            begin_video_recording,
            append_video_recording_chunk,
            finish_video_recording,
            cancel_video_recording,
            reveal_saved_video,
            start_play_along_audio_capture,
            stop_play_along_audio_capture,
            set_play_along_audio_channel_mode,
            set_play_along_audio_streaming,
            get_tracks_engine_status,
            start_tracks_engine,
            setup_tracks_engine,
            stop_tracks_engine,
            decode_audio_to_wav,
            read_dropped_file,
            list_local_models,
            download_local_model,
            delete_local_model,
            tone3000::t3k_status,
            tone3000::t3k_update_config,
            tone3000::t3k_sign_in,
            tone3000::t3k_cancel_sign_in,
            tone3000::t3k_sign_out,
            tone3000::t3k_select_tone,
            tone3000::t3k_fetch_feed,
            tone3000::t3k_fetch_models,
            tone3000::t3k_toggle_favorite,
            tone3000::t3k_download_model,
        ])
        .build(context)
    {
        Ok(app) => app,
        Err(err) => {
            eprintln!("error while building Guitarist Tools desktop application: {err}");
            return;
        }
    };

    app.run(move |_app_handle, event| {
        handle_run_event(
            event,
            &dropped_files_for_run,
            &play_along_capture_for_exit,
            &recording_manager_for_exit,
            &tracks_manager_for_exit,
        );
    });
}

fn handle_run_event(
    event: RunEvent,
    dropped_files: &DroppedFilesAllowlist,
    play_along_capture: &PlayAlongAudioCapture,
    recording_manager: &VideoRecordingManager,
    tracks_manager: &TracksEngineManager,
) {
    match event {
        RunEvent::WindowEvent {
            event: tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }),
            ..
        }
        | RunEvent::WebviewEvent {
            event: tauri::WebviewEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }),
            ..
        } => {
            dropped_files.record_drop(&paths);
        }
        RunEvent::Exit => {
            play_along_capture.stop();
            recording_manager.cancel_all();
            tracks_manager.stop();
        }
        _ => {}
    }
}

#[cfg(test)]
mod ipc_e2e_tests;

#[cfg(test)]
mod tests {
    use super::validate_release_url;

    #[test]
    fn accepts_official_github_release_urls_and_rejects_arbitrary_urls() {
        assert!(
            validate_release_url(
                "https://github.com/Guitarist-Tools/guitarist.tools/releases/tag/v2.11.0"
            )
            .is_ok()
        );
        assert!(
            validate_release_url(
                "https://github.com/Guitarist-Tools/guitarist.tools/releases/latest"
            )
            .is_ok()
        );
        assert!(validate_release_url("https://example.com/evil").is_err());
        assert!(validate_release_url("javascript:alert(1)").is_err());
        assert!(
            validate_release_url(
                "https://github.com/Guitarist-Tools/guitarist.tools/releases/tag/v2.11.0&calc.exe"
            )
            .is_err()
        );
        assert!(
            validate_release_url(
                "https://github.com/Guitarist-Tools/guitarist.tools/releases-evil/tag/v2.11.0"
            )
            .is_err()
        );
        assert!(
            validate_release_url(
                "https://github.com/Guitarist-Tools/guitarist.tools/releases/../../other/repo"
            )
            .is_err()
        );
    }
}
