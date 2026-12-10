//! Unified standalone NAM guitar rig binary (`rig`).
//!
//! Launches the GPU `egui` desktop UI (`--gui`, default), the `ratatui` terminal UI (`--tui`),
//! or both simultaneously (`--both` / `--gui --tui`) against a single shared `RigSession` and
//! exclusive audio engine.

mod gui;
mod tone3000;
mod tone3000_vm;
mod tui;

use std::backtrace::Backtrace;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use rig_session::RigSession;
use tone3000_vm::Tone3000State;

fn rig_log_path() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("guitarist-tools")
        .join("logs")
        .join("rig.log")
}

fn append_log_line(level: &str, msg: &str) {
    let path = rig_log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "[{ts}] [{level}] {msg}");
    }
}

fn init_logging(mode: UiMode) {
    let path = rig_log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // Rotate log if it grows past 2 MiB so logs stay bounded across sessions.
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() > 2 * 1024 * 1024
    {
        let prev = path.with_file_name("rig.prev.log");
        let _ = fs::rename(&path, prev);
    }

    let plugins_enabled = cfg!(feature = "plugins");
    append_log_line(
        "INFO",
        &format!(
            "rig starting (pid={}, mode={mode:?}, plugins={plugins_enabled}, log={})",
            std::process::id(),
            path.display()
        ),
    );

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = Backtrace::force_capture();
        append_log_line("PANIC", &format!("{info}\n{bt}"));
        default_hook(info);
    }));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiMode {
    Gui,
    Tui,
    Both,
}

#[derive(Debug, PartialEq, Eq)]
struct CliArgs {
    mode: UiMode,
    screenshot_path: Option<PathBuf>,
    show_help: bool,
}

fn parse_args<I: IntoIterator<Item = String>>(args: I) -> CliArgs {
    let mut launch_gui = false;
    let mut launch_terminal = false;
    let mut screenshot_path = None;
    let mut show_help = false;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--gui" => launch_gui = true,
            "--tui" => launch_terminal = true,
            "--both" => {
                launch_gui = true;
                launch_terminal = true;
            }
            "--screenshot" => {
                screenshot_path = iter.next().map(PathBuf::from);
            }
            "-h" | "--help" => show_help = true,
            _ => {}
        }
    }

    let mode = match (launch_gui, launch_terminal) {
        (true, true) => UiMode::Both,
        (false, true) => UiMode::Tui,
        (true | false, false) => UiMode::Gui,
    };

    CliArgs {
        mode,
        screenshot_path,
        show_help,
    }
}

fn print_help() {
    println!(
        "Guitarist.tools — Unified NAM Rig\n\n\
         USAGE:\n\
           rig [OPTIONS]\n\n\
         OPTIONS:\n\
           --gui                Launch GPU-accelerated egui window (default)\n\
           --tui                Launch terminal Ratatui pedalboard\n\
           --both               Launch both egui and Ratatui on the same live audio session\n\
           --screenshot <PATH>  Capture GUI framebuffer to PNG and exit\n\
           -h, --help           Show this help message"
    );
}

fn main() {
    let cli = parse_args(std::env::args().skip(1));
    if cli.show_help {
        print_help();
        return;
    }

    init_logging(cli.mode);

    let session = Arc::new(Mutex::new(RigSession::new()));
    let tone3000 = Arc::new(Mutex::new(Tone3000State::new()));
    let shutdown = Arc::new(AtomicBool::new(false));

    match cli.mode {
        UiMode::Gui => {
            if let Err(err) = gui::run_gui(session, tone3000, shutdown, cli.screenshot_path, false)
            {
                append_log_line("ERROR", &format!("GUI error: {err}"));
                eprintln!("GUI error: {err}");
            }
        }
        UiMode::Tui => {
            if let Err(err) = tui::run_tui(session, tone3000, shutdown, true) {
                append_log_line("ERROR", &format!("TUI error: {err}"));
                eprintln!("TUI error: {err}");
            }
        }
        UiMode::Both => {
            let tui_session = Arc::clone(&session);
            let tui_t3k = Arc::clone(&tone3000);
            let tui_shutdown = Arc::clone(&shutdown);
            let tui_handle = thread::spawn(move || {
                if let Err(err) = tui::run_tui(tui_session, tui_t3k, tui_shutdown, false) {
                    append_log_line("ERROR", &format!("TUI error: {err}"));
                    eprintln!("TUI error: {err}");
                }
            });

            if let Err(err) = gui::run_gui(
                Arc::clone(&session),
                Arc::clone(&tone3000),
                Arc::clone(&shutdown),
                cli.screenshot_path,
                true,
            ) {
                append_log_line("ERROR", &format!("GUI error: {err}"));
                eprintln!("GUI error: {err}");
            }

            shutdown.store(true, Ordering::Relaxed);
            let _ = tui_handle.join();
            if let Ok(mut guard) = session.lock() {
                guard.stop_audio();
            }
        }
    }
    append_log_line("INFO", "rig exited cleanly");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> CliArgs {
        parse_args(args.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn cli_mode_flags_parse_cleanly() {
        assert_eq!(parse(&[]).mode, UiMode::Gui);
        assert_eq!(parse(&["--gui"]).mode, UiMode::Gui);
        assert_eq!(parse(&["--tui"]).mode, UiMode::Tui);
        assert_eq!(parse(&["--both"]).mode, UiMode::Both);
        assert_eq!(parse(&["--gui", "--tui"]).mode, UiMode::Both);
        assert!(parse(&["--help"]).show_help);
        assert_eq!(
            parse(&["--screenshot", "out.png"]).screenshot_path,
            Some(PathBuf::from("out.png"))
        );
    }
}
