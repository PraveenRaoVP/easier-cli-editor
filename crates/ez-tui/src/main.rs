//! `ez`: a terminal-native IDE.

mod app;
mod clipboard;
mod commands;
mod dap_ui;
mod db_ui;
mod docker_ui;
mod editor;
mod event;
mod git_ui;
mod http_ui;
mod input;
mod jumps;
mod lsp_ui;
mod panel;
mod render;
mod search_ui;
mod session;
mod template_ui;
mod term_ui;
mod theme;
mod ui;
mod wrap;

use std::io::stdout;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use ratatui::crossterm::cursor::SetCursorStyle;
use ratatui::crossterm::event::{
    self as crossterm_event, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::supports_keyboard_enhancement;

use ez_input::CursorStyle;

pub const HELP_TEXT: &str = include_str!("../../../docs/KEYBINDINGS.md");

const USAGE: &str = "ez - a terminal-native IDE

Usage: ez [folder] [files...]

  ez                 open the current folder as the workspace
  ez ~/code/api      open a folder as the workspace
  ez src/Main.java   open a file (its project root becomes the workspace)

Options:
  -h, --help         show this help
  -V, --version      show the version
  --print-config     print the default configuration file

Inside ez: F1 command palette, Ctrl-P find file, F2 switch Vim/Mouse/Hybrid,
:help for the full key reference.";

/// Walk up from `file` looking for a project marker.
fn find_project_root(file: &Path) -> Option<PathBuf> {
    const MARKERS: &[&str] = &[
        ".git",
        ".ez",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "package.json",
        "composer.json",
        "pyproject.toml",
        "requirements.txt",
        "Cargo.toml",
        "CMakeLists.txt",
        "angular.json",
    ];
    let mut dir = file.parent()?;
    loop {
        if MARKERS.iter().any(|m| dir.join(m).exists()) {
            return Some(dir.to_path_buf());
        }
        dir = dir.parent()?;
    }
}

fn restore_terminal_extras() {
    let mut out = stdout();
    let _ = execute!(
        out,
        PopKeyboardEnhancementFlags,
        DisableMouseCapture,
        DisableBracketedPaste,
        SetCursorStyle::DefaultUserShape
    );
}

fn main() -> anyhow::Result<()> {
    let cwd = std::env::current_dir()?;
    let mut root: Option<PathBuf> = None;
    let mut files = Vec::new();
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("ez {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--print-config" => {
                print!("{}", ez_config::DEFAULT_CONFIG_TOML);
                return Ok(());
            }
            _ => {
                let p = cwd.join(&a);
                let p = p.canonicalize().unwrap_or(p);
                if p.is_dir() && root.is_none() && files.is_empty() {
                    root = Some(p);
                } else {
                    files.push(p);
                }
            }
        }
    }
    let root = root
        .or_else(|| files.first().and_then(|f| find_project_root(f)))
        .or_else(|| files.first().and_then(|f| f.parent().map(Path::to_path_buf)))
        .unwrap_or(cwd);
    let root = root.canonicalize().unwrap_or(root);

    let mut terminal = ratatui::init();
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal_extras();
        prev_hook(info);
    }));
    let _ = execute!(stdout(), EnableBracketedPaste);
    let kitty = supports_keyboard_enhancement().unwrap_or(false);
    if kitty {
        let _ = execute!(stdout(), PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES));
    }

    let (tx, rx) = mpsc::channel();
    let events = event::EventTx::new(tx.clone());
    let mut app = app::App::new(root, files, kitty, events);
    app.apply_mouse_capture();
    app.after_events();

    std::thread::spawn(move || {
        while let Ok(ev) = crossterm_event::read() {
            if tx.send(event::AppEvent::Input(ev)).is_err() {
                break;
            }
        }
    });

    let mut last_style = None;
    let result: anyhow::Result<()> = (|| {
        loop {
            terminal.draw(|f| render::draw(f, &mut app))?;
            let style = render::cursor_style(&app);
            if last_style != Some(style) {
                let cs = match style {
                    CursorStyle::Block => SetCursorStyle::SteadyBlock,
                    CursorStyle::Bar => SetCursorStyle::SteadyBar,
                    CursorStyle::Underline => SetCursorStyle::SteadyUnderScore,
                };
                let _ = execute!(stdout(), cs);
                last_style = Some(style);
            }
            if app.should_quit {
                break;
            }
            // Wake up soon if work was deferred while typing.
            let timeout = if app.wants_wakeup() { Duration::from_millis(160) } else { Duration::from_millis(1000) };
            match rx.recv_timeout(timeout) {
                Ok(ev) => {
                    app.handle_app_event(ev);
                    // Drain queued events (fast typing, pastes, drags, PTY output) before redrawing.
                    for _ in 0..256 {
                        match rx.try_recv() {
                            Ok(ev) => app.handle_app_event(ev),
                            Err(_) => break,
                        }
                        if app.should_quit {
                            break;
                        }
                    }
                    app.after_events();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    app.tick();
                    app.after_events();
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        Ok(())
    })();

    app.shutdown();
    restore_terminal_extras();
    ratatui::restore();
    result
}
