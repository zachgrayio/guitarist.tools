//! Terminal UI frontend (`ratatui` + `crossterm`) backed by the shared headless `RigSession`.

pub mod app;
pub mod knob;
pub mod ui;

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use rig_session::RigSession;

pub fn run_tui(
    session: Arc<Mutex<RigSession>>,
    shutdown: Arc<AtomicBool>,
    stop_audio_on_exit: bool,
) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_loop(&mut terminal, &session, &shutdown, stop_audio_on_exit);

    let _ = disable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    );
    let _ = terminal.show_cursor();

    res
}

fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    session: &Arc<Mutex<RigSession>>,
    shutdown: &Arc<AtomicBool>,
    stop_audio_on_exit: bool,
) -> io::Result<()> {
    let mut tui = {
        let Ok(guard) = session.lock() else {
            return Ok(());
        };
        app::TuiApp::new(&guard)
    };

    loop {
        if shutdown.load(Ordering::Relaxed) {
            return Ok(());
        }

        {
            let Ok(mut guard) = session.lock() else {
                return Ok(());
            };
            tui.tick(&mut guard);
            terminal.draw(|f| ui::render(f, &mut tui, &guard))?;

            if tui.should_quit {
                if stop_audio_on_exit {
                    guard.stop_audio();
                }
                shutdown.store(true, Ordering::Relaxed);
                return Ok(());
            }
        }

        if event::poll(Duration::from_millis(33))? {
            match event::read()? {
                Event::Key(key)
                    if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                {
                    if let Ok(mut guard) = session.lock() {
                        tui.handle_key(key, &mut guard);
                    }
                }
                Event::Mouse(mouse) => {
                    if let Ok(mut guard) = session.lock() {
                        tui.handle_mouse(mouse, &mut guard);
                    }
                }
                _ => {}
            }
        }
    }
}
