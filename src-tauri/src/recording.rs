use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

const ALLOWED_VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mov", "mkv"];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingSessionStart {
    pub session_id: String,
    pub target_path: String,
    pub movies_dir: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingSaveResult {
    pub saved_path: String,
    pub bytes_written: u64,
}

struct ActiveRecording {
    part_path: PathBuf,
    final_path: PathBuf,
    writer: BufWriter<File>,
    bytes_written: u64,
}

/// Manages chunked streaming writes of play-along video recordings directly into the OS Movies directory.
pub struct VideoRecordingManager {
    next_id: AtomicU64,
    sessions: Mutex<HashMap<String, ActiveRecording>>,
}

impl VideoRecordingManager {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn begin_session(
        &self,
        movies_dir: &Path,
        raw_filename: &str,
    ) -> Result<RecordingSessionStart, String> {
        fs::create_dir_all(movies_dir).map_err(|e| {
            format!(
                "Could not prepare Movies directory {}: {e}",
                movies_dir.display()
            )
        })?;

        let clean_name = sanitize_video_filename(raw_filename);
        let final_path = resolve_unique_video_path(movies_dir, &clean_name);
        let part_path = build_part_path(&final_path);

        let file = File::create(&part_path).map_err(|e| {
            format!(
                "Failed to create recording file {}: {e}",
                part_path.display()
            )
        })?;

        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let session_id = format!("rec-{}-{seq}", std::process::id());

        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| "Recording session lock poisoned".to_string())?;
        guard.insert(
            session_id.clone(),
            ActiveRecording {
                part_path,
                final_path: final_path.clone(),
                writer: BufWriter::new(file),
                bytes_written: 0,
            },
        );

        Ok(RecordingSessionStart {
            session_id,
            target_path: final_path.to_string_lossy().to_string(),
            movies_dir: movies_dir.to_string_lossy().to_string(),
        })
    }

    pub fn append_chunk(&self, session_id: &str, chunk: &[u8]) -> Result<u64, String> {
        if chunk.is_empty() {
            return Ok(0);
        }
        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| "Recording session lock poisoned".to_string())?;
        let active = guard
            .get_mut(session_id)
            .ok_or_else(|| format!("Recording session '{session_id}' is not active."))?;
        active
            .writer
            .write_all(chunk)
            .map_err(|e| format!("Failed writing recording chunk: {e}"))?;
        active.bytes_written += chunk.len() as u64;
        Ok(active.bytes_written)
    }

    pub fn finish_session(&self, session_id: &str) -> Result<RecordingSaveResult, String> {
        let mut active = {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| "Recording session lock poisoned".to_string())?;
            guard
                .remove(session_id)
                .ok_or_else(|| format!("Recording session '{session_id}' is not active."))?
        };

        active
            .writer
            .flush()
            .map_err(|e| format!("Failed to flush video recording: {e}"))?;
        drop(active.writer);

        if active.bytes_written == 0 {
            let _ = fs::remove_file(&active.part_path);
            return Err("No video data was captured before stopping.".to_string());
        }

        fs::rename(&active.part_path, &active.final_path).map_err(|e| {
            format!(
                "Failed to finalize recording {}: {e}",
                active.final_path.display()
            )
        })?;

        Ok(RecordingSaveResult {
            saved_path: active.final_path.to_string_lossy().to_string(),
            bytes_written: active.bytes_written,
        })
    }

    pub fn cancel_session(&self, session_id: &str) {
        let active = {
            let Ok(mut guard) = self.sessions.lock() else {
                return;
            };
            guard.remove(session_id)
        };
        if let Some(recording) = active {
            drop(recording.writer);
            let _ = fs::remove_file(&recording.part_path);
        }
    }

    pub fn cancel_all(&self) {
        let drained: Vec<ActiveRecording> = {
            let Ok(mut guard) = self.sessions.lock() else {
                return;
            };
            guard.drain().map(|(_, v)| v).collect()
        };
        for recording in drained {
            drop(recording.writer);
            let _ = fs::remove_file(&recording.part_path);
        }
    }
}

pub fn sanitize_video_filename(raw_name: &str) -> String {
    let base = Path::new(raw_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("guitar-session.mp4");

    let ext = Path::new(base)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| ALLOWED_VIDEO_EXTENSIONS.contains(&e.as_str()))
        .unwrap_or_else(|| "mp4".to_string());

    let raw_stem = Path::new(base)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("guitar-session");

    let cleaned: String = raw_stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let compact: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = compact.trim().trim_matches('-').trim();
    let stem = if trimmed.is_empty() {
        "guitar-session"
    } else {
        trimmed
    };
    format!("{stem}.{ext}")
}

pub fn resolve_unique_video_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let stem = candidate
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("guitar-session");
    let ext = candidate
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("mp4");
    for idx in 2..=999 {
        let next = dir.join(format!("{stem} ({idx}).{ext}"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}-{}.{ext}", std::process::id()))
}

fn build_part_path(final_path: &Path) -> PathBuf {
    let mut name = final_path.file_name().map_or_else(
        || "guitar-session.mp4".into(),
        std::ffi::OsStr::to_os_string,
    );
    name.push(".part");
    final_path.with_file_name(name)
}

pub fn is_path_inside_dir(candidate: &Path, base_dir: &Path) -> bool {
    let Ok(canon_base) = fs::canonicalize(base_dir) else {
        return false;
    };
    let Ok(canon_candidate) = fs::canonicalize(candidate) else {
        return false;
    };
    canon_candidate.starts_with(&canon_base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_video_filenames_and_enforces_allowed_extensions() {
        assert_eq!(
            sanitize_video_filename("../Seek & Destroy (2026-11-30).mp4"),
            "Seek - Destroy -2026-11-30.mp4"
        );
        assert_eq!(sanitize_video_filename("my-take.webm"), "my-take.webm");
        assert_eq!(sanitize_video_filename("bad.exe"), "bad.mp4");
        assert_eq!(sanitize_video_filename("..."), "guitar-session.mp4");
    }

    #[test]
    fn streams_chunks_atomically_into_movies_dir_and_handles_collisions() {
        let dir =
            std::env::temp_dir().join(format!("guitarist-tools-rec-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mgr = VideoRecordingManager::new();

        let s1 = mgr
            .begin_session(&dir, "Run To The Hills.mp4")
            .expect("begin s1");
        assert!(s1.target_path.ends_with("Run To The Hills.mp4"));
        assert_eq!(
            mgr.append_chunk(&s1.session_id, b"hello ")
                .expect("chunk 1"),
            6
        );
        assert_eq!(
            mgr.append_chunk(&s1.session_id, b"video").expect("chunk 2"),
            11
        );
        let saved1 = mgr.finish_session(&s1.session_id).expect("finish s1");
        assert_eq!(saved1.bytes_written, 11);
        assert_eq!(
            fs::read(&saved1.saved_path).expect("read s1"),
            b"hello video"
        );

        // Second recording with same name gets unique suffix (2)
        let s2 = mgr
            .begin_session(&dir, "Run To The Hills.mp4")
            .expect("begin s2");
        assert!(s2.target_path.ends_with("Run To The Hills (2).mp4"));
        mgr.cancel_session(&s2.session_id);
        assert!(!Path::new(&s2.target_path).exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
