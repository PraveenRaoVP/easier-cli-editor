//! PTY-backed integrated terminal for the ez editor.
//!
//! A [`Terminal`] owns a child process running on a pseudo terminal and a
//! [`vt100::Parser`] holding the emulated screen and scrollback. Output is read
//! on a background thread; the UI is told about it through a [`Notify`]
//! callback and reads the screen with [`Terminal::with_screen`]. Rendering is
//! entirely the UI's job.

mod keys;
mod shells;

use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

pub use keys::{encode_key, encode_paste};
pub use shells::{available_shells, default_shell};
pub use vt100;

pub type TermId = u64;

/// Called from the reader thread whenever new output arrived or the process
/// exited. Must be cheap; coalescing redraws is the caller's job.
pub type Notify = Arc<dyn Fn(TermId) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct SpawnOptions {
    /// Shell executable; `None` uses [`default_shell`].
    pub shell: Option<String>,
    /// Extra arguments passed to the shell (before `-c` when `command` is set).
    pub args: Vec<String>,
    /// If set, run `shell -c <command>` instead of an interactive shell. The
    /// screen and scrollback stay readable after the process exits.
    pub command: Option<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub rows: u16,
    pub cols: u16,
    /// Scrollback capacity in lines.
    pub scrollback: usize,
    pub title: Option<String>,
}

impl Default for SpawnOptions {
    fn default() -> Self {
        SpawnOptions {
            shell: None,
            args: Vec::new(),
            command: None,
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            env: Vec::new(),
            rows: 24,
            cols: 80,
            scrollback: 10_000,
            title: None,
        }
    }
}

/// vt100 callbacks: records OSC titles and queues replies to terminal queries.
#[derive(Default)]
struct Callbacks {
    title: Option<String>,
    replies: Vec<u8>,
}

impl vt100::Callbacks for Callbacks {
    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        let t = String::from_utf8_lossy(title).trim().to_string();
        self.title = (!t.is_empty()).then_some(t);
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        if let Some(reply) = csi_reply(i1, params, c, screen.cursor_position(), screen.size()) {
            self.replies.extend_from_slice(&reply);
        }
    }
}

/// Reply to a terminal query (CSI sequence that vt100 does not handle), if it
/// is one we answer: DSR 5n (status), DSR 6n (cursor position, 1-based),
/// primary DA (`CSI c`) and secondary DA (`CSI > c`).
pub fn csi_reply(
    i1: Option<u8>,
    params: &[&[u16]],
    c: char,
    cursor: (u16, u16),
    size: (NonZeroU16, NonZeroU16),
) -> Option<Vec<u8>> {
    let first = params.first().and_then(|p| p.first().copied()).unwrap_or(0);
    match (i1, c) {
        (None, 'n') if first == 6 => {
            let row = cursor.0.min(size.0.get() - 1) + 1;
            let col = cursor.1.min(size.1.get() - 1) + 1;
            Some(format!("\x1b[{row};{col}R").into_bytes())
        }
        (None, 'n') if first == 5 => Some(b"\x1b[0n".to_vec()),
        (None, 'c') if first == 0 => Some(b"\x1b[?1;2c".to_vec()),
        (Some(b'>'), 'c') if first == 0 => Some(b"\x1b[>0;276;0c".to_vec()),
        _ => None,
    }
}

type Parser = vt100::Parser<Callbacks>;
type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// Lock ignoring poisoning: a panicking notify callback must not wedge the terminal.
fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn nz(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n.max(1)).unwrap_or(NonZeroU16::MIN)
}

pub struct Terminal {
    id: TermId,
    default_title: String,
    cwd: PathBuf,
    pid: Option<u32>,
    master: Box<dyn MasterPty + Send>,
    writer: SharedWriter,
    killer: Box<dyn ChildKiller + Send + Sync>,
    parser: Arc<Mutex<Parser>>,
    /// Set by the waiter thread once the child exited (and its output was drained).
    exit: Arc<Mutex<Option<i32>>>,
}

impl Terminal {
    pub fn spawn(id: TermId, opts: SpawnOptions, notify: Notify) -> anyhow::Result<Terminal> {
        let rows = opts.rows.max(1);
        let cols = opts.cols.max(1);
        let shell = opts.shell.clone().unwrap_or_else(default_shell);
        let pty = native_pty_system()
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .context("failed to open a pseudo terminal")?;

        let mut cmd = CommandBuilder::new(&shell);
        cmd.args(&opts.args);
        if let Some(command) = &opts.command {
            cmd.arg("-c");
            cmd.arg(command);
        }
        cmd.cwd(&opts.cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }

        let child = pty.slave.spawn_command(cmd).with_context(|| format!("failed to spawn {shell}"))?;
        // Drop our copy of the slave so the master sees EOF when the child exits.
        drop(pty.slave);
        let master = pty.master;
        let pid = child.process_id();
        let killer = child.clone_killer();
        let reader = master.try_clone_reader().context("failed to clone pty reader")?;
        let writer: SharedWriter = Arc::new(Mutex::new(master.take_writer().context("failed to take pty writer")?));

        let parser =
            Arc::new(Mutex::new(Parser::new_with_callbacks(nz(rows), nz(cols), opts.scrollback, Callbacks::default())));
        let exit = Arc::new(Mutex::new(None));
        let reader_done = Arc::new(AtomicBool::new(false));

        spawn_reader(id, reader, parser.clone(), writer.clone(), reader_done.clone(), notify.clone())?;
        spawn_waiter(id, child, exit.clone(), reader_done, notify)?;

        let default_title = opts.title.clone().unwrap_or_else(|| match &opts.command {
            Some(c) => c.clone(),
            None => shell.rsplit('/').next().unwrap_or(&shell).to_string(),
        });

        Ok(Terminal { id, default_title, cwd: opts.cwd, pid, master, writer, killer, parser, exit })
    }

    pub fn id(&self) -> TermId {
        self.id
    }

    /// OSC 0/2 title set by the program if any, else `opts.title`, else the
    /// shell name (or the command line for task terminals).
    pub fn title(&self) -> String {
        lock(&self.parser).callbacks().title.clone().unwrap_or_else(|| self.default_title.clone())
    }

    /// The shell's current directory (via `/proc/<pid>/cwd`) while it is
    /// alive and readable, else the initial cwd.
    pub fn cwd(&self) -> PathBuf {
        if self.is_alive()
            && let Some(pid) = self.pid
            && let Ok(p) = std::fs::read_link(format!("/proc/{pid}/cwd"))
        {
            return p;
        }
        self.cwd.clone()
    }

    /// Write raw bytes to the child's input.
    pub fn write(&mut self, bytes: &[u8]) {
        let mut w = lock(&self.writer);
        let _ = w.write_all(bytes);
        let _ = w.flush();
    }

    /// Paste text, using bracketed paste if the program enabled it.
    /// Scrolls the view back to the live screen.
    pub fn paste(&mut self, text: &str) {
        let bracketed = self.with_screen(|s| s.bracketed_paste());
        self.scroll_to_bottom();
        self.write(&encode_paste(text, bracketed));
    }

    /// Send an editor key (see [`encode_key`]). Scrolls the view back to the
    /// live screen when the key produces input.
    pub fn send_key(&mut self, key: ez_core::Key) {
        let app_cursor = self.with_screen(|s| s.application_cursor());
        let bytes = encode_key(key, app_cursor);
        if !bytes.is_empty() {
            self.scroll_to_bottom();
            self.write(&bytes);
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(1), cols.max(1));
        let mut p = lock(&self.parser);
        let (cur_rows, cur_cols) = p.screen().size();
        if (cur_rows.get(), cur_cols.get()) == (rows, cols) {
            return;
        }
        p.set_size(nz(rows), nz(cols));
        drop(p);
        let _ = self.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
    }

    /// Run `f` with the current screen. The parser is locked for the duration,
    /// which blocks the reader thread, so keep `f` short.
    pub fn with_screen<R>(&self, f: impl FnOnce(&vt100::Screen) -> R) -> R {
        f(lock(&self.parser).screen())
    }

    /// Scroll the view through the scrollback. Negative `delta` scrolls up
    /// (towards older output), positive scrolls down towards the live screen.
    /// The offset is clamped to the available scrollback.
    pub fn scroll_by(&mut self, delta: isize) {
        let mut p = lock(&self.parser);
        let cur = p.screen().scrollback();
        let new = if delta < 0 { cur.saturating_add(delta.unsigned_abs()) } else { cur.saturating_sub(delta as usize) };
        p.screen_mut().set_scrollback(new); // vt100 clamps to scrollback_len
    }

    /// Lines scrolled up from the live screen (0 = live).
    pub fn scroll_offset(&self) -> usize {
        lock(&self.parser).screen().scrollback()
    }

    pub fn scroll_to_bottom(&mut self) {
        lock(&self.parser).screen_mut().set_scrollback(0);
    }

    pub fn is_alive(&self) -> bool {
        lock(&self.exit).is_none()
    }

    /// The exit code once the child exited (signals map to a non-zero code).
    /// By the time this is `Some`, the child's output has been processed
    /// (bounded by a short grace period if something else holds the pty open).
    pub fn exit_code(&self) -> Option<i32> {
        *lock(&self.exit)
    }

    /// Scrollback followed by the screen as plain text, oldest first, one
    /// entry per screen row (soft-wrapped lines are not joined), trailing
    /// spaces trimmed and trailing blank rows dropped.
    ///
    /// Implementation: vt100 only exposes scrollback rows through the view
    /// offset, so we temporarily move the offset to walk the history one
    /// screen at a time, then restore it. This reads exactly what the
    /// emulator holds (including in-place redraws such as progress bars),
    /// bounded by the scrollback capacity. On the alternate screen there is
    /// no scrollback, so only the visible screen is returned.
    pub fn text_lines(&self) -> Vec<String> {
        let mut p = lock(&self.parser);
        let screen = p.screen_mut();
        let saved = screen.scrollback();
        let (rows, cols) = screen.size();
        let (rows, cols) = (usize::from(rows.get()), cols.get());
        let n = screen.scrollback_len();
        let mut lines = Vec::with_capacity(n + rows);
        let mut i = 0;
        while i < n {
            screen.set_scrollback(n - i);
            let take = rows.min(n - i);
            lines.extend(screen.rows(0, cols).take(take));
            i += take;
        }
        screen.set_scrollback(0);
        lines.extend(screen.rows(0, cols));
        screen.set_scrollback(saved);
        drop(p);
        for l in &mut lines {
            l.truncate(l.trim_end().len());
        }
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines
    }

    /// Case-insensitive substring search over [`Terminal::text_lines`].
    /// Returns `(line index, char column)` for each non-overlapping match.
    pub fn search(&self, query: &str) -> Vec<(usize, usize)> {
        search_lines(&self.text_lines(), query)
    }

    /// Whether the program enabled mouse reporting.
    pub fn wants_mouse(&self) -> bool {
        self.with_screen(|s| s.mouse_protocol_mode() != vt100::MouseProtocolMode::None)
    }

    /// Ask the child to terminate (SIGHUP on Unix). Does nothing if it already exited.
    pub fn kill(&mut self) {
        if self.is_alive() {
            let _ = self.killer.kill();
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // The reader thread exits on EOF/EIO once the child is gone and the
        // master is dropped; the waiter exits when the child is reaped. Both
        // are detached, so dropping never blocks.
        self.kill();
    }
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn search_lines(lines: &[String], query: &str) -> Vec<(usize, usize)> {
    let q: Vec<char> = query.chars().map(fold).collect();
    let mut out = Vec::new();
    if q.is_empty() {
        return out;
    }
    for (li, line) in lines.iter().enumerate() {
        let l: Vec<char> = line.chars().map(fold).collect();
        let mut i = 0;
        while i + q.len() <= l.len() {
            if l[i..i + q.len()] == q[..] {
                out.push((li, i));
                i += q.len();
            } else {
                i += 1;
            }
        }
    }
    out
}

fn spawn_reader(
    id: TermId,
    mut reader: Box<dyn Read + Send>,
    parser: Arc<Mutex<Parser>>,
    writer: SharedWriter,
    done: Arc<AtomicBool>,
    notify: Notify,
) -> anyhow::Result<()> {
    thread::Builder::new()
        .name(format!("ez-term-reader-{id}"))
        .spawn(move || {
            let mut buf = vec![0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let replies = {
                            let mut p = lock(&parser);
                            p.process(&buf[..n]);
                            std::mem::take(&mut p.callbacks_mut().replies)
                        };
                        if !replies.is_empty() {
                            let mut w = lock(&writer);
                            let _ = w.write_all(&replies);
                            let _ = w.flush();
                        }
                        notify(id);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            done.store(true, Ordering::SeqCst);
            notify(id);
        })
        .context("failed to start pty reader thread")?;
    Ok(())
}

fn spawn_waiter(
    id: TermId,
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    exit: Arc<Mutex<Option<i32>>>,
    reader_done: Arc<AtomicBool>,
    notify: Notify,
) -> anyhow::Result<()> {
    thread::Builder::new()
        .name(format!("ez-term-wait-{id}"))
        .spawn(move || {
            let code = match child.wait() {
                Ok(status) => i32::try_from(status.exit_code()).unwrap_or(i32::MAX),
                Err(_) => -1,
            };
            // Let the reader drain the remaining output first, so callers that
            // see `exit_code()` become `Some` also see the final screen. A
            // background process may keep the pty open, so this is bounded.
            let deadline = Instant::now() + Duration::from_millis(500);
            while !reader_done.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            *lock(&exit) = Some(code);
            notify(id);
        })
        .context("failed to start pty waiter thread")?;
    Ok(())
}

#[cfg(test)]
mod tests;
