//! Integrated terminals (bottom panel) and the task runner built on them.

use std::path::{Path, PathBuf};

use ez_core::{Key, KeyCode};
use ez_term::{SpawnOptions, Terminal, vt100};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};

use crate::app::{App, Focus, Hit};
use crate::panel::PanelTab;
use crate::render::{fill, put_str};
use crate::ui::{LineInput, PickAction, PickItem, Picker, Prompt, PromptAction};

#[derive(Default)]
pub struct TermFind {
    pub query: String,
    /// (line index in `text_lines()`, char column).
    pub matches: Vec<(usize, usize)>,
    pub idx: usize,
}

#[derive(Default)]
pub struct TermState {
    pub terms: Vec<Terminal>,
    pub active: usize,
    /// Second terminal shown side by side with the active one.
    pub split: Option<usize>,
    next_id: u64,
    /// Ctrl-\ was pressed: Ctrl-n next leaves the terminal (Vim's `<C-\><C-n>`).
    pending_escape: bool,
    pub find: Option<TermFind>,
}

impl TermState {
    pub fn kill_all(&mut self) {
        for t in &mut self.terms {
            t.kill();
        }
        self.terms.clear();
    }
}

/// Quote a string for POSIX sh.
pub fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn vt_color(c: vt100::Color, default: Color) -> Color {
    match c {
        vt100::Color::Default => default,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

impl App {
    /// Open a terminal in the panel. `command` runs non-interactively (tasks).
    pub fn new_terminal(
        &mut self,
        shell: Option<String>,
        command: Option<String>,
        title: Option<String>,
    ) -> Option<u64> {
        self.new_terminal_in(shell, command, title, self.root.clone())
    }

    pub fn new_terminal_in(
        &mut self,
        shell: Option<String>,
        command: Option<String>,
        title: Option<String>,
        cwd: PathBuf,
    ) -> Option<u64> {
        self.terms.next_id += 1;
        let id = self.terms.next_id;
        let (rows, cols) = (self.panel.rows.max(4) as u16, 80);
        let opts = SpawnOptions {
            shell,
            command,
            cwd,
            rows,
            cols,
            scrollback: 10_000,
            title,
            env: std::iter::once(("EZ_TERMINAL".to_string(), "1".to_string())).chain(self.profile_env()).collect(),
            ..SpawnOptions::default()
        };
        match Terminal::spawn(id, opts, self.events.term_notifier()) {
            Ok(t) => {
                self.terms.terms.push(t);
                self.terms.active = self.terms.terms.len() - 1;
                self.panel.visible = true;
                self.panel.tab = PanelTab::Terminal;
                Some(id)
            }
            Err(e) => {
                self.err(format!("Cannot start terminal: {e}"));
                None
            }
        }
    }

    pub fn split_terminal(&mut self) {
        let prev = self.terms.active;
        let had = !self.terms.terms.is_empty();
        if self.new_terminal(None, None, None).is_some() && had {
            self.terms.split = Some(prev);
        }
        self.show_panel(PanelTab::Terminal, true);
    }

    pub fn close_terminal(&mut self, idx: usize) {
        if idx >= self.terms.terms.len() {
            return;
        }
        let mut t = self.terms.terms.remove(idx);
        t.kill();
        self.task_runs.remove(&t.id());
        let n = self.terms.terms.len();
        self.terms.split = match self.terms.split {
            Some(s) if s == idx || s == self.terms.active => None,
            Some(s) if s > idx => Some(s - 1),
            other => other,
        };
        if self.terms.active >= idx && self.terms.active > 0 {
            self.terms.active -= 1;
        }
        self.terms.active = self.terms.active.min(n.saturating_sub(1));
        if self.terms.split == Some(self.terms.active) {
            self.terms.split = None;
        }
        self.terms.find = None;
        if n == 0 && self.panel.tab == PanelTab::Terminal {
            self.hide_panel();
        }
    }

    pub fn focus_terminal(&mut self, idx: usize) {
        if idx < self.terms.terms.len() {
            self.terms.active = idx;
            self.terms.find = None;
            self.show_panel(PanelTab::Terminal, true);
        }
    }

    /// Alt-T: focus the terminal (creating one), or go back to the editor.
    pub fn toggle_terminal_focus(&mut self) {
        if self.focus == Focus::Panel && self.panel.tab == PanelTab::Terminal {
            self.focus = Focus::Editor;
        } else {
            self.show_panel(PanelTab::Terminal, true);
        }
    }

    /// New output or exits: finish task runs.
    pub fn on_term_output(&mut self) {
        let finished: Vec<(u64, Option<i32>)> = self
            .terms
            .terms
            .iter()
            .filter(|t| !t.is_alive() && self.task_runs.contains_key(&t.id()))
            .map(|t| (t.id(), t.exit_code()))
            .collect();
        for (id, code) in finished {
            if let Some((run, name)) = self.task_runs.remove(&id) {
                self.task_history.finish(run, code);
                match code {
                    Some(0) => self.msg(format!("Task '{name}' finished")),
                    Some(c) => self.err(format!("Task '{name}' failed with exit code {c}")),
                    None => self.err(format!("Task '{name}' was terminated")),
                }
                self.log(
                    "task",
                    &format!("{name}: exit {}", code.map(|c| c.to_string()).unwrap_or("?".into())),
                    code != Some(0),
                );
                self.debug_task_finished(&name, code);
            }
        }
    }

    pub fn terminal_key(&mut self, key: Key) {
        let Some(term) = self.terms.terms.get_mut(self.terms.active) else {
            match key.code {
                KeyCode::Esc => self.focus = Focus::Editor,
                KeyCode::Enter => {
                    self.new_terminal(None, None, None);
                }
                _ => {}
            }
            return;
        };
        if self.terms.pending_escape {
            self.terms.pending_escape = false;
            if key == Key::ctrl('n') {
                self.focus = Focus::Editor;
                return;
            }
            term.send_key(Key::ctrl('\\'));
        }
        if key == Key::ctrl('\\') {
            self.terms.pending_escape = true;
            return;
        }
        if !term.is_alive() {
            // Like VS Code: any key closes a finished terminal.
            let idx = self.terms.active;
            self.close_terminal(idx);
            return;
        }
        if key.mods.shift && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
            let rows = self.panel.rows.max(2) as isize - 1;
            term.scroll_by(if key.code == KeyCode::PageUp { -rows } else { rows });
            return;
        }
        if key.mods.alt && key.code == KeyCode::Char('/') {
            self.overlay = crate::ui::Overlay::Prompt(Prompt {
                title: "Find in terminal".into(),
                input: LineInput::with(self.terms.find.as_ref().map(|f| f.query.as_str()).unwrap_or("")),
                action: PromptAction::TermFind,
            });
            return;
        }
        if key.mods.alt && matches!(key.code, KeyCode::Char('n') | KeyCode::Char('p')) && self.terms.find.is_some() {
            self.term_find_step(if key.code == KeyCode::Char('n') { -1 } else { 1 });
            return;
        }
        self.terms.find = None;
        term.send_key(key);
    }

    pub fn terminal_paste(&mut self, text: &str) {
        if let Some(t) = self.terms.terms.get_mut(self.terms.active) {
            t.paste(text);
        }
    }

    pub fn term_find(&mut self, query: &str) {
        let Some(term) = self.terms.terms.get(self.terms.active) else { return };
        let matches = term.search(query);
        if matches.is_empty() {
            self.terms.find = None;
            self.err(format!("E486: Pattern not found: {query}"));
            return;
        }
        let idx = matches.len() - 1;
        self.terms.find = Some(TermFind { query: query.to_string(), matches, idx });
        self.term_find_show();
    }

    /// Move to the previous (`delta` = 1, older) or next (-1) match.
    fn term_find_step(&mut self, delta: isize) {
        let Some(f) = &mut self.terms.find else { return };
        let n = f.matches.len() as isize;
        f.idx = ((f.idx as isize - delta).rem_euclid(n)) as usize;
        self.term_find_show();
    }

    fn term_find_show(&mut self) {
        let Some(f) = &self.terms.find else { return };
        let Some(term) = self.terms.terms.get_mut(self.terms.active) else { return };
        let (line, _) = f.matches[f.idx];
        let total = term.text_lines().len();
        let rows = term.with_screen(|s| s.size().0.get() as usize);
        // Offset from the bottom that puts `line` in the middle of the screen.
        let bottom_first = total.saturating_sub(rows);
        let want_first = line.saturating_sub(rows / 2).min(bottom_first);
        let offset = bottom_first - want_first;
        term.scroll_to_bottom();
        term.scroll_by(-(offset as isize));
        let msg = format!("match {}/{} · Alt-p older · Alt-n newer", f.idx + 1, f.matches.len());
        self.msg(msg);
    }

    pub fn pick_shell(&mut self) {
        let items = ez_term::available_shells()
            .into_iter()
            .map(|(name, path)| PickItem { label: name, detail: path.clone(), action: PickAction::NewTerminal(path) })
            .collect();
        self.overlay = crate::ui::Overlay::Picker(Picker::new("New terminal with shell", items, false));
    }

    // ------------------------------------------------------------------
    // Tasks
    // ------------------------------------------------------------------

    pub fn open_tasks(&mut self) {
        let (tasks, warnings) = ez_tasks::all_tasks(&self.root);
        if let Some(w) = warnings.first() {
            self.err(w.clone());
        }
        if tasks.is_empty() {
            self.msg("No tasks detected. :taskinit writes a starter .ez/tasks.toml");
            return;
        }
        let items = tasks
            .into_iter()
            .map(|t| {
                let src = match &t.source {
                    ez_tasks::TaskSource::Config => "tasks.toml".to_string(),
                    ez_tasks::TaskSource::Detected(e) => e.clone(),
                };
                PickItem {
                    detail: format!("{}  · {src}", t.command),
                    action: PickAction::RunTask(t.name.clone()),
                    label: t.name,
                }
            })
            .collect();
        self.overlay = crate::ui::Overlay::Picker(Picker::new("Run task", items, false));
    }

    pub fn run_task(&mut self, name: &str) {
        let (tasks, _) = ez_tasks::all_tasks(&self.root);
        let order = match ez_tasks::execution_order(&tasks, name) {
            Ok(o) => o,
            Err(e) => {
                self.err(e.to_string());
                return;
            }
        };
        let root = self.root.clone();
        let parts: Vec<String> = order.iter().map(|t| task_shell_line(&root, t)).collect();
        let command = parts.join(" && ");
        let display = order.iter().map(|t| t.command.as_str()).collect::<Vec<_>>().join(" && ");
        let banner = format!("printf '\\033[1;34m> %s\\033[0m\\n\\n' {}", sh_quote(&display));
        let full = format!("{banner}; {command}");
        if let Some(id) = self.new_terminal(None, Some(full), Some(format!("task: {name}"))) {
            let run = self.task_history.start(name, &display);
            self.task_runs.insert(id, (run, name.to_string()));
            self.show_panel(PanelTab::Terminal, false);
            self.msg(format!("Running task '{name}'"));
        }
    }

    pub fn rerun_last_task(&mut self) {
        match self.task_history.last().map(|r| r.name.clone()) {
            Some(n) => self.run_task(&n),
            None => self.open_tasks(),
        }
    }

    pub fn task_init(&mut self) {
        match ez_tasks::write_starter_config(&self.root) {
            Ok(p) => {
                self.invalidate_files();
                self.open_path(&p);
            }
            Err(e) => self.err(e.to_string()),
        }
    }
}

/// One task as a sub-shell command line honouring its cwd and env.
fn task_shell_line(root: &Path, t: &ez_tasks::Task) -> String {
    let mut s = String::from("(");
    if let Some(cwd) = &t.cwd {
        s.push_str(&format!("cd {} && ", sh_quote(&root.join(cwd).to_string_lossy())));
    }
    for (k, v) in &t.env {
        s.push_str(&format!("export {}={} && ", k, sh_quote(v)));
    }
    s.push_str(&t.command);
    s.push(')');
    s
}

// ----------------------------------------------------------------------
// Drawing
// ----------------------------------------------------------------------

/// Terminal tabs go in `tabs_room` (right part of the panel header).
pub fn draw_terminals(f: &mut Frame, app: &mut App, tabs_room: Rect, body: Rect) {
    let t = app.theme.clone();
    let head_style = Style::default().bg(t.status_bg).fg(t.dim);
    // Buttons at the right end: "+" new, "⫽" split.
    let buttons = [(" + ", Hit::TermNew), (" ◫ ", Hit::TermSplit)];
    let bw: u16 = 6;
    let mut x = tabs_room.x + 1;
    let tabs_end = tabs_room.x + tabs_room.width.saturating_sub(bw + 1);
    for (i, term) in app.terms.terms.iter().enumerate() {
        if x >= tabs_end {
            break;
        }
        let alive = term.is_alive();
        let title: String = term.title().chars().take(22).collect();
        let mut label = format!(" {}: {title}", i + 1);
        if !alive {
            label.push_str(&format!(" [{}]", term.exit_code().map(|c| c.to_string()).unwrap_or("exited".into())));
        }
        let active = i == app.terms.active;
        let style = if active { Style::default().bg(t.tab_active_bg).fg(t.fg) } else { head_style };
        let start = x;
        let room = tabs_end.saturating_sub(x);
        x = put_str(f.buffer_mut(), x, tabs_room.y, &label, room.saturating_sub(2), style);
        app.hits.push(Rect { x: start, y: tabs_room.y, width: x - start, height: 1 }, Hit::TermTab(i));
        if x + 2 <= tabs_end {
            put_str(f.buffer_mut(), x, tabs_room.y, " ×", 2, style.fg(t.dim));
            app.hits.push(Rect { x: x + 1, y: tabs_room.y, width: 1, height: 1 }, Hit::TermClose(i));
            x += 2;
        }
        x += 1;
    }
    let mut bx = tabs_room.x + tabs_room.width.saturating_sub(bw);
    for (label, hit) in buttons {
        put_str(f.buffer_mut(), bx, tabs_room.y, label, 3, head_style.fg(t.fg));
        app.hits.push(Rect { x: bx, y: tabs_room.y, width: 3, height: 1 }, hit);
        bx += 3;
    }

    if app.terms.terms.is_empty() {
        put_str(
            f.buffer_mut(),
            body.x + 2,
            body.y,
            "No terminal. Press Enter or click + to open one.",
            body.width.saturating_sub(2),
            Style::default().fg(t.dim).bg(t.panel_bg),
        );
        return;
    }
    let active = app.terms.active.min(app.terms.terms.len() - 1);
    match app.terms.split.filter(|s| *s < app.terms.terms.len() && *s != active) {
        Some(other) => {
            let lw = body.width / 2;
            let left = Rect { width: lw, ..body };
            let right = Rect { x: body.x + lw + 1, width: body.width.saturating_sub(lw + 1), ..body };
            let st = Style::default().fg(t.border).bg(t.panel_bg);
            for y in body.y..body.y + body.height {
                put_str(f.buffer_mut(), body.x + lw, y, "│", 1, st);
            }
            // Keep a stable left/right order by index.
            let (a, b) = if other < active { (other, active) } else { (active, other) };
            draw_terminal(f, app, a, left);
            draw_terminal(f, app, b, right);
        }
        None => draw_terminal(f, app, active, body),
    }
}

fn draw_terminal(f: &mut Frame, app: &mut App, idx: usize, r: Rect) {
    let t = app.theme.clone();
    let focused = app.focus == Focus::Panel && idx == app.terms.active && app.overlay.is_none();
    app.hits.push(r, Hit::TermArea(idx));
    let find = if idx == app.terms.active { app.terms.find.as_ref() } else { None };
    let find_info = find.map(|fd| (fd.query.chars().count(), fd.matches.clone(), fd.idx));
    let Some(term) = app.terms.terms.get_mut(idx) else { return };
    if r.width < 2 || r.height < 1 {
        return;
    }
    let (rows, cols) = term.with_screen(|s| s.size());
    if rows.get() != r.height || cols.get() != r.width {
        term.resize(r.height, r.width);
    }
    let scrolled = term.scroll_offset();
    // Map find matches (text_lines indices) onto screen rows.
    let mut marks: Vec<(u16, u16, u16, bool)> = Vec::new();
    if let Some((qlen, matches, cur)) = &find_info {
        let total = term.text_lines().len();
        let first = total.saturating_sub(r.height as usize + scrolled);
        for (i, (line, col)) in matches.iter().enumerate() {
            if *line >= first && *line < first + r.height as usize {
                marks.push(((*line - first) as u16, *col as u16, *qlen as u16, i == *cur));
            }
        }
    }
    let bg = t.panel_bg;
    let fg = t.fg;
    let buf = f.buffer_mut();
    let cursor = term.with_screen(|screen| {
        for row in 0..r.height {
            for col in 0..r.width {
                let Some(cell) = screen.cell(row, col) else { continue };
                if cell.is_wide_continuation() {
                    continue;
                }
                let mut style = Style::default().fg(vt_color(cell.fgcolor(), fg)).bg(vt_color(cell.bgcolor(), bg));
                if cell.bold() {
                    style = style.add_modifier(Modifier::BOLD);
                }
                if cell.italic() {
                    style = style.add_modifier(Modifier::ITALIC);
                }
                if cell.underline() {
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                if cell.inverse() {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                for (mr, mc, ml, cur) in &marks {
                    if *mr == row && col >= *mc && col < mc + ml {
                        style = if *cur { style.bg(t.accent).fg(t.bg) } else { style.bg(t.search).fg(t.search_fg) };
                    }
                }
                let contents = cell.contents();
                if let Some(c) = buf.cell_mut((r.x + col, r.y + row)) {
                    c.set_symbol(if contents.is_empty() { " " } else { contents });
                    c.set_style(style);
                }
            }
        }
        (!screen.hide_cursor()).then(|| screen.cursor_position())
    });
    if scrolled > 0 {
        let label = format!(" ↑ {scrolled} lines · Shift-PgDn ");
        let w = label.chars().count() as u16;
        put_str(buf, r.x + r.width.saturating_sub(w), r.y, &label, w, Style::default().bg(t.accent).fg(t.bg));
    }
    if focused
        && scrolled == 0
        && let Some((cy, cx)) = cursor
        && cy < r.height
        && cx < r.width
    {
        f.set_cursor_position(Position { x: r.x + cx, y: r.y + cy });
    }
    if !term_alive(app, idx) {
        let msg = " Process exited · press any key to close ";
        let w = msg.chars().count() as u16;
        fill(
            f.buffer_mut(),
            Rect { x: r.x, y: r.y + r.height - 1, width: r.width, height: 1 },
            Style::default().bg(t.status_bg),
        );
        put_str(
            f.buffer_mut(),
            r.x + r.width.saturating_sub(w) / 2,
            r.y + r.height - 1,
            msg,
            w,
            Style::default().bg(t.status_bg).fg(t.dim),
        );
    }
}

fn term_alive(app: &App, idx: usize) -> bool {
    app.terms.terms.get(idx).is_some_and(|t| t.is_alive())
}
