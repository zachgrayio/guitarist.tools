//! Environment hygiene for app-managed Python runtimes.
//!
//! Linux `AppImages` export `PYTHONHOME`, `PYTHONPATH`, and an `LD_LIBRARY_PATH`
//! that points at the AppImage's own bundled libraries. Those values must not
//! leak into the standalone Python/venv that Guitarist Tools provisions for the
//! extraction engine: Python would look for its standard library inside the
//! AppImage, and native tools such as ffmpeg would load incompatible copies of
//! system libraries.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Libraries kept in a dedicated directory so app-managed runtimes can fall
/// back to them without exposing the AppImage's libssl/libstdc++ copies.
#[cfg(target_os = "linux")]
const APPIMAGE_RUNTIME_LIBS_SUBDIR: &str = "usr/lib/guitarist-runtime-libs";

/// Variables that can make a managed Python or uv process use the wrong
/// interpreter, site-packages directory, or shared library.
const LAUNCHER_ENV_VARS: &[&str] = &[
    "PYTHONHOME",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONUSERBASE",
    "PYTHONEXECUTABLE",
    "VIRTUAL_ENV",
    "CONDA_PREFIX",
    "UV_PYTHON",
    "UV_SYSTEM_PYTHON",
    "PYENV_VERSION",
];

/// Removes launcher environment variables that would poison app-managed runtimes.
pub fn sanitize(cmd: &mut Command) {
    for &var in LAUNCHER_ENV_VARS {
        cmd.env_remove(var);
    }
    cmd.env("PYTHONNOUSERSITE", "1");

    #[cfg(target_os = "linux")]
    if let Some(app_dir) = std::env::var_os("APPDIR") {
        let app_dir = Path::new(&app_dir);
        if app_dir.as_os_str().is_empty() {
            return;
        }

        let fallback_dir = app_dir.join(APPIMAGE_RUNTIME_LIBS_SUBDIR);
        let fallback = fallback_dir.is_dir().then_some(fallback_dir.as_path());
        let library_path = std::env::var_os("LD_LIBRARY_PATH");
        let library_path = library_path.as_deref().map(|value| value.to_string_lossy());
        let filtered = sanitize_library_path(app_dir, library_path.as_deref(), fallback);
        match filtered {
            Some(filtered) => {
                cmd.env("LD_LIBRARY_PATH", filtered);
            }
            None => {
                cmd.env_remove("LD_LIBRARY_PATH");
            }
        }

        if let Some(ld_preload) = std::env::var_os("LD_PRELOAD") {
            if ld_preload_references_appdir(ld_preload.to_string_lossy().as_ref(), app_dir) {
                cmd.env_remove("LD_PRELOAD");
            }
        }
    }
}

/// Creates a command for an app-managed runtime executable (Python or uv) with
/// launcher environment removed.
pub fn python_command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    sanitize(&mut cmd);
    cmd
}

/// Finds the certifi CA bundle inside an app-managed Python environment.
///
/// AppImage runtimes cannot always resolve the host's OpenSSL CA paths, which
/// breaks `urllib`/`torch.hub` downloads used by the Beat This model. Pointing
/// Python's TLS environment at the venv's certifi bundle keeps model downloads
/// working without changing the host system.
pub fn ca_bundle_for_python(python: &Path) -> Option<PathBuf> {
    let environment_root = python.parent()?.parent()?;
    let mut site_packages_dirs: Vec<PathBuf> = Vec::new();

    // Windows virtualenvs keep packages under Lib\site-packages.
    site_packages_dirs.push(environment_root.join("Lib").join("site-packages"));

    // Unix virtualenvs use lib[64]/python3.X/site-packages.
    for library_dir_name in ["lib", "lib64"] {
        let library_dir = environment_root.join(library_dir_name);
        let Ok(entries) = std::fs::read_dir(&library_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_python_dir = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("python3"));
            if is_python_dir {
                site_packages_dirs.push(path.join("site-packages"));
            }
        }
    }

    site_packages_dirs
        .into_iter()
        .map(|site_packages| site_packages.join("certifi").join("cacert.pem"))
        .find(|bundle| bundle.is_file())
}

/// True when `LD_PRELOAD` names a library inside the AppImage mount.
#[cfg(target_os = "linux")]
fn ld_preload_references_appdir(value: &str, app_dir: &Path) -> bool {
    value
        .split([':', ' '])
        .filter(|entry| !entry.is_empty())
        .any(|entry| Path::new(entry).starts_with(app_dir))
}

/// Drops `LD_LIBRARY_PATH` entries that live under the AppImage mount while
/// keeping a curated fallback directory for libraries the host may not have.
///
/// Nix and system entries are kept; only the AppImage's bundled copies are
/// removed. The fallback directory is appended so host entries stay first.
/// Returns `None` when no usable entries remain.
#[cfg(target_os = "linux")]
fn sanitize_library_path(
    app_dir: &Path,
    value: Option<&str>,
    fallback_dir: Option<&Path>,
) -> Option<String> {
    let mut kept: Vec<String> = value
        .map(|value| {
            value
                .split(':')
                .filter(|entry| !entry.is_empty())
                .filter(|entry| !Path::new(entry).starts_with(app_dir))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    if let Some(fallback_dir) = fallback_dir {
        kept.push(fallback_dir.to_string_lossy().into_owned());
    }

    if kept.is_empty() {
        None
    } else {
        Some(kept.join(":"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_launcher_python_variables() {
        let cmd = python_command(Path::new("python"));
        let removed: Vec<String> = cmd
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();

        for var in LAUNCHER_ENV_VARS {
            assert!(
                removed.iter().any(|key| key.as_str() == *var),
                "expected {var} to be removed"
            );
        }
    }

    #[test]
    fn keeps_python_from_loading_user_site_packages() {
        let cmd = python_command(Path::new("python"));
        let no_user_site = cmd
            .get_envs()
            .find(|(key, _)| key.to_string_lossy() == "PYTHONNOUSERSITE")
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned());

        assert_eq!(no_user_site.as_deref(), Some("1"));
    }

    #[test]
    fn finds_certifi_bundle_in_virtualenv() {
        let root = std::env::temp_dir().join(format!(
            "guitarist-ca-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let site_packages = root.join("lib").join("python3.12").join("site-packages");
        let certifi_dir = site_packages.join("certifi");
        std::fs::create_dir_all(&certifi_dir).unwrap();
        let bundle = certifi_dir.join("cacert.pem");
        std::fs::write(&bundle, "test bundle").unwrap();

        let found = ca_bundle_for_python(&root.join("bin").join("python"));
        assert_eq!(found, Some(bundle));

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn returns_none_when_virtualenv_has_no_certifi() {
        let root = std::env::temp_dir().join(format!(
            "guitarist-ca-empty-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join("lib").join("python3.12").join("site-packages")).unwrap();

        assert_eq!(ca_bundle_for_python(&root.join("bin").join("python")), None);

        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(target_os = "linux")]
    mod appimage_library_path {
        use super::*;

        const APP_DIR: &str = "/tmp/.mount_Guitarist";
        const FALLBACK: &str = "/tmp/.mount_Guitarist/usr/lib/guitarist-runtime-libs";

        #[test]
        fn keeps_system_entries_and_drops_appimage_entries() {
            let app_dir = Path::new("/tmp/.mount_Guitarist/");
            let value = concat!(
                "/tmp/.mount_Guitarist/usr/lib:",
                "/nix/store/gcc/lib:",
                "/tmp/.mount_Guitarist/usr/lib/x86_64-linux-gnu/:",
                "/usr/lib"
            );

            assert_eq!(
                sanitize_library_path(app_dir, Some(value), None).as_deref(),
                Some("/nix/store/gcc/lib:/usr/lib")
            );
        }

        #[test]
        fn appends_the_curated_fallback_after_host_entries() {
            let app_dir = Path::new(APP_DIR);
            let value = concat!(
                "/tmp/.mount_Guitarist/usr/lib:",
                "/nix/store/gcc/lib:",
                "/usr/lib"
            );

            assert_eq!(
                sanitize_library_path(app_dir, Some(value), Some(Path::new(FALLBACK))).as_deref(),
                Some(
                    "/nix/store/gcc/lib:/usr/lib:/tmp/.mount_Guitarist/usr/lib/guitarist-runtime-libs"
                )
            );
        }

        #[test]
        fn uses_the_fallback_when_only_appimage_entries_remain() {
            let app_dir = Path::new(APP_DIR);
            let value = "/tmp/.mount_Guitarist/usr/lib:/tmp/.mount_Guitarist/lib";

            assert_eq!(
                sanitize_library_path(app_dir, Some(value), Some(Path::new(FALLBACK))).as_deref(),
                Some(FALLBACK)
            );
        }

        #[test]
        fn drops_everything_when_no_fallback_remains() {
            let app_dir = Path::new(APP_DIR);
            let value = "/tmp/.mount_Guitarist/usr/lib:/tmp/.mount_Guitarist/lib";

            assert_eq!(sanitize_library_path(app_dir, Some(value), None), None);
        }

        #[test]
        fn keeps_entries_that_only_share_a_name_prefix() {
            let app_dir = Path::new(APP_DIR);
            let value = "/tmp/.mount_Guitarist-old/lib:/usr/lib";

            assert_eq!(
                sanitize_library_path(app_dir, Some(value), None).as_deref(),
                Some("/tmp/.mount_Guitarist-old/lib:/usr/lib")
            );
        }

        #[test]
        fn returns_none_for_empty_path_and_no_fallback() {
            assert_eq!(
                sanitize_library_path(Path::new(APP_DIR), Some(""), None),
                None
            );
        }

        #[test]
        fn uses_the_fallback_when_the_launcher_path_is_unset() {
            assert_eq!(
                sanitize_library_path(Path::new(APP_DIR), None, Some(Path::new(FALLBACK)))
                    .as_deref(),
                Some(FALLBACK)
            );
        }

        #[test]
        fn detects_ld_preload_entries_from_the_appimage() {
            let app_dir = Path::new(APP_DIR);

            assert!(ld_preload_references_appdir(
                "/tmp/.mount_Guitarist/usr/lib/libfoo.so",
                app_dir
            ));
            assert!(ld_preload_references_appdir(
                "/usr/lib/libbar.so:/tmp/.mount_Guitarist/usr/lib/libfoo.so",
                app_dir
            ));
            assert!(!ld_preload_references_appdir(
                "/usr/lib/libfoo.so:/opt/custom/lib/libbar.so",
                app_dir
            ));
            assert!(!ld_preload_references_appdir(
                "/tmp/.mount_Guitarist-old/lib/libfoo.so",
                app_dir
            ));
        }
    }
}
