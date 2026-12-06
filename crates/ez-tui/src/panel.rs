//! The bottom panel: Problems, Output and Terminal tabs.

use std::collections::VecDeque;
use std::path::PathBuf;

use ez_core::{Key, KeyCode};
use ez_lsp::{Diagnostic, Severity};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::app::{App, Focus, Hit};
use crate::render::{fill, put_str};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelTab {
    Problems,
    Output,
    Terminal,
    Results,
    Debug,
    Console,
}

impl PanelTab {
    pub const ALL: [PanelTab; 6] = [
        PanelTab::Problems,
        PanelTab::Output,
        PanelTab::Terminal,
        PanelTab::Results,
        PanelTab::Debug,
        PanelTab::Console,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PanelTab::Problems => "PROBLEMS",
            PanelTab::Output => "OUTPUT",
            PanelTab::Terminal => "TERMINAL",
            PanelTab::Results => "RESULTS",
            PanelTab::Debug => "DEBUG",
            PanelTab::Console => "CONSOLE",
        }
    }
}

pub struct OutputLine {
    pub source: String,
    pub text: String,
    pub error: bool,
}

const OUTPUT_CAP: usize = 5000;

pub struct PanelState {
    pub visible: bool,
    pub tab: PanelTab,
    pub height: u16,
    pub problems_sel: usize,
    pub problems_scroll: usize,
    pub output: VecDeque<OutputLine>,
    /// Lines scrolled up from the bottom of the output (0 = follow).
    pub output_scroll: usize,
    /// Body rows visible on the last render.
    pub rows: usize,
    /// Output lines added since the Output tab was last shown.
    pub unread_output: bool,
}

impl Default for PanelState {
    fn default() -> Self {
        PanelState {
            visible: false,
            tab: PanelTab::Terminal,
            height: 12,
            problems_sel: 0,
            problems_scroll: 0,
            output: VecDeque::new(),
            output_scroll: 0,
            rows: 8,
            unread_output: false,
        }
    }
}

pub fn severity_rank(s: Severity) -> u8 {
    match s {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Information => 2,
        Severity::Hint => 3,
    }
}

pub fn severity_icon(s: Severity) -> &'static str {
    match s {
        Severity::Error => "●",
        Severity::Warning => "▲",
        Severity::Information => "■",
        Severity::Hint => "·",
    }
}

impl App {
    /// Append to the Output tab.
    pub fn log(&mut self, source: &str, text: &str, error: bool) {
        for line in text.lines() {
            if self.panel.output.len() >= OUTPUT_CAP {
                self.panel.output.pop_front();
            }
            self.panel.output.push_back(OutputLine {
                source: source.to_string(),
                text: line.replace('\t', "    "),
                error,
            });
            if self.panel.output_scroll > 0 {
                self.panel.output_scroll += 1;
            }
        }
        if !(self.panel.visible && self.panel.tab == PanelTab::Output) {
            self.panel.unread_output = true;
        }
    }

    /// All diagnostics, most severe first.
    pub fn problems(&self) -> Vec<(PathBuf, Diagnostic)> {
        let mut v: Vec<(PathBuf, Diagnostic)> =
            self.lsp.diagnostics.iter().flat_map(|(p, ds)| ds.iter().map(move |d| (p.clone(), d.clone()))).collect();
        for doc in self.editor.docs.values() {
            if !self.has_lsp_diagnostics(doc) {
                let path = doc.path().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from(doc.display_name()));
                for (_, _, d) in self.doc_syntax_diagnostics(doc.id) {
                    v.push((path.clone(), d));
                }
            }
        }
        v.sort_by(|a, b| {
            severity_rank(a.1.severity)
                .cmp(&severity_rank(b.1.severity))
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.range.start.line.cmp(&b.1.range.start.line))
        });
        v
    }

    pub fn show_panel(&mut self, tab: PanelTab, focus: bool) {
        self.panel.visible = true;
        self.panel.tab = tab;
        if tab == PanelTab::Output {
            self.panel.unread_output = false;
        }
        if tab == PanelTab::Console {
            self.debug.unread = false;
        }
        if tab == PanelTab::Terminal && self.terms.terms.is_empty() {
            self.new_terminal(None, None, None);
        }
        if focus {
            self.blur();
            self.focus = Focus::Panel;
        }
    }

    /// Alt-J: show and focus the panel, or hide it when it has focus.
    pub fn toggle_panel(&mut self) {
        if self.panel.visible && self.focus == Focus::Panel {
            self.panel.visible = false;
            self.focus = Focus::Editor;
        } else {
            let tab = self.panel.tab;
            self.show_panel(tab, true);
        }
    }

    pub fn hide_panel(&mut self) {
        self.panel.visible = false;
        if self.focus == Focus::Panel {
            self.focus = Focus::Editor;
        }
    }

    pub fn cycle_panel_tab(&mut self, delta: isize) {
        let i = PanelTab::ALL.iter().position(|t| *t == self.panel.tab).unwrap_or(0) as isize;
        let n = PanelTab::ALL.len() as isize;
        let tab = PanelTab::ALL[((i + delta).rem_euclid(n)) as usize];
        self.show_panel(tab, true);
    }

    pub fn panel_key(&mut self, key: Key) {
        if self.panel.tab == PanelTab::Terminal {
            self.terminal_key(key);
            return;
        }
        if self.panel.tab == PanelTab::Results
            && !matches!(
                key.code,
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char(':')
            )
        {
            return self.results_key(key);
        }
        if self.panel.tab == PanelTab::Console && !matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            return self.console_key(key);
        }
        if self.panel.tab == PanelTab::Debug
            && !matches!(
                key.code,
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char(':')
            )
        {
            return self.debug_panel_key(key);
        }
        let rows = self.panel.rows.max(1);
        match key.code {
            KeyCode::Esc => self.focus = Focus::Editor,
            KeyCode::Char('q') => self.hide_panel(),
            KeyCode::Char('h') | KeyCode::Left | KeyCode::BackTab => self.cycle_panel_tab(-1),
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Tab => self.cycle_panel_tab(1),
            KeyCode::Char(':') => self.open_cmdline(':', ""),
            _ => {}
        }
        match self.panel.tab {
            PanelTab::Problems => {
                let n = self.problems().len();
                let sel = &mut self.panel.problems_sel;
                match key.code {
                    KeyCode::Char('j') | KeyCode::Down => *sel = (*sel + 1).min(n.saturating_sub(1)),
                    KeyCode::Char('k') | KeyCode::Up => *sel = sel.saturating_sub(1),
                    KeyCode::Char('g') | KeyCode::Home => *sel = 0,
                    KeyCode::Char('G') | KeyCode::End => *sel = n.saturating_sub(1),
                    KeyCode::PageDown => *sel = (*sel + rows).min(n.saturating_sub(1)),
                    KeyCode::PageUp => *sel = sel.saturating_sub(rows),
                    KeyCode::Enter | KeyCode::Char('o') => self.open_problem(self.panel.problems_sel),
                    _ => {}
                }
            }
            PanelTab::Output => {
                let max = self.panel.output.len().saturating_sub(rows);
                let sc = &mut self.panel.output_scroll;
                match key.code {
                    KeyCode::Char('k') | KeyCode::Up => *sc = (*sc + 1).min(max),
                    KeyCode::Char('j') | KeyCode::Down => *sc = sc.saturating_sub(1),
                    KeyCode::PageUp => *sc = (*sc + rows).min(max),
                    KeyCode::PageDown => *sc = sc.saturating_sub(rows),
                    KeyCode::Char('g') | KeyCode::Home => *sc = max,
                    KeyCode::Char('G') | KeyCode::End => *sc = 0,
                    KeyCode::Char('c') => {
                        self.panel.output.clear();
                        self.panel.output_scroll = 0;
                    }
                    _ => {}
                }
            }
            PanelTab::Terminal | PanelTab::Results | PanelTab::Debug | PanelTab::Console => {}
        }
    }

    pub fn open_problem(&mut self, idx: usize) {
        let probs = self.problems();
        let Some((path, d)) = probs.get(idx).cloned() else { return };
        self.panel.problems_sel = idx;
        self.goto_lsp_location(&path, d.range.start);
    }

    pub fn panel_scroll(&mut self, down: bool) {
        let n = 3;
        match self.panel.tab {
            PanelTab::Problems => {
                let max = self.problems().len().saturating_sub(self.panel.rows);
                let s = &mut self.panel.problems_scroll;
                *s = if down { (*s + n).min(max) } else { s.saturating_sub(n) };
            }
            PanelTab::Output => {
                let max = self.panel.output.len().saturating_sub(self.panel.rows);
                let s = &mut self.panel.output_scroll;
                *s = if down { s.saturating_sub(n) } else { (*s + n).min(max) };
            }
            PanelTab::Results => self.db_scroll(down, false),
            PanelTab::Debug | PanelTab::Console => self.debug_scroll(down),
            PanelTab::Terminal => {
                if let Some(t) = self.terms.terms.get_mut(self.terms.active) {
                    t.scroll_by(if down { n as isize } else { -(n as isize) });
                }
            }
        }
    }
}

// ----------------------------------------------------------------------
// Drawing
// ----------------------------------------------------------------------

pub fn draw_panel(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let focused = app.focus == Focus::Panel;
    let panel_bg = Style::default().bg(t.panel_bg).fg(t.fg);
    fill(f.buffer_mut(), r, panel_bg);
    app.hits.push(r, Hit::PanelArea);
    // Header: tabs on the left, panel actions on the right. The whole row
    // doubles as the resize handle.
    let head = Rect { height: 1, ..r };
    let head_style = Style::default().bg(t.status_bg).fg(t.dim);
    fill(f.buffer_mut(), head, head_style);
    app.hits.push(head, Hit::PanelBorder);
    let mut x = r.x + 1;
    let n_problems = {
        let (e, w) = app.diag_counts();
        let other: usize = app
            .lsp
            .diagnostics
            .values()
            .flatten()
            .filter(|d| !matches!(d.severity, ez_lsp::Severity::Error | ez_lsp::Severity::Warning))
            .count();
        e + w + other
    };
    for tab in PanelTab::ALL {
        let mut label = tab.label().to_string();
        if tab == PanelTab::Problems && n_problems > 0 {
            label.push_str(&format!(" {n_problems}"));
        }
        if (tab == PanelTab::Output && app.panel.unread_output) || (tab == PanelTab::Console && app.debug.unread) {
            label.push_str(" •");
        }
        let active = tab == app.panel.tab;
        let style = if active {
            Style::default()
                .bg(t.status_bg)
                .fg(if focused { t.accent } else { t.fg })
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            head_style
        };
        let start = x;
        x = put_str(f.buffer_mut(), x, r.y, &format!(" {label} "), r.width.saturating_sub(x - r.x), style);
        app.hits.push(Rect { x: start, y: r.y, width: x - start, height: 1 }, Hit::PanelTab(tab));
        x += 1;
    }
    // Close button.
    let close_x = r.x + r.width.saturating_sub(3);
    put_str(f.buffer_mut(), close_x, r.y, " × ", 3, head_style);
    app.hits.push(Rect { x: close_x, y: r.y, width: 3, height: 1 }, Hit::PanelClose);
    let body = Rect { y: r.y + 1, height: r.height.saturating_sub(1), ..r };
    app.panel.rows = body.height as usize;
    match app.panel.tab {
        PanelTab::Problems => draw_problems(f, app, body),
        PanelTab::Output => draw_output(f, app, body),
        PanelTab::Results => crate::db_ui::draw_results(f, app, body),
        PanelTab::Debug => crate::dap_ui::draw_debug(f, app, body),
        PanelTab::Console => crate::dap_ui::draw_console(f, app, body),
        PanelTab::Terminal => {
            let tabs_room = Rect { x, y: r.y, width: close_x.saturating_sub(x), height: 1 };
            crate::term_ui::draw_terminals(f, app, tabs_room, body);
        }
    }
}

fn draw_problems(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let probs = app.problems();
    let h = r.height as usize;
    if probs.is_empty() {
        let msg = if app.lsp.any_running() {
            "No problems have been detected in the workspace."
        } else {
            "No problems. Diagnostics appear here once a language server is running (:lsp)."
        };
        put_str(
            f.buffer_mut(),
            r.x + 2,
            r.y,
            msg,
            r.width.saturating_sub(2),
            Style::default().fg(t.dim).bg(t.panel_bg),
        );
        return;
    }
    let sel = app.panel.problems_sel.min(probs.len() - 1);
    app.panel.problems_sel = sel;
    let scroll = &mut app.panel.problems_scroll;
    if sel < *scroll {
        *scroll = sel;
    } else if sel >= *scroll + h {
        *scroll = sel + 1 - h;
    }
    let scroll = *scroll;
    let focused = app.focus == Focus::Panel;
    for (row, (i, (path, d))) in probs.iter().enumerate().skip(scroll).take(h).enumerate() {
        let y = r.y + row as u16;
        let is_sel = i == sel;
        let bg = if is_sel && focused {
            t.popup_sel
        } else if is_sel {
            t.cursorline
        } else {
            t.panel_bg
        };
        let row_rect = Rect { x: r.x, y, width: r.width, height: 1 };
        fill(f.buffer_mut(), row_rect, Style::default().bg(bg));
        let color = match d.severity {
            Severity::Error => t.error,
            Severity::Warning => t.warning,
            _ => t.accent,
        };
        let mut x =
            put_str(f.buffer_mut(), r.x + 1, y, severity_icon(d.severity), 1, Style::default().fg(color).bg(bg));
        let loc = format!(
            " {}:{}:{} ",
            ez_workspace::display_path(path, &app.root),
            d.range.start.line + 1,
            d.range.start.character + 1
        );
        x = put_str(f.buffer_mut(), x, y, &loc, r.width.saturating_sub(x - r.x), Style::default().fg(t.dim).bg(bg));
        let msg = d.message.lines().next().unwrap_or("");
        x = put_str(f.buffer_mut(), x, y, msg, r.width.saturating_sub(x - r.x), Style::default().fg(t.fg).bg(bg));
        if let Some(src) = &d.source {
            let tag = match &d.code {
                Some(c) => format!("  {src}({c})"),
                None => format!("  {src}"),
            };
            put_str(f.buffer_mut(), x, y, &tag, r.width.saturating_sub(x - r.x), Style::default().fg(t.dim).bg(bg));
        }
        app.hits.push(row_rect, Hit::PanelRow(i));
    }
}

fn draw_output(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let h = r.height as usize;
    let n = app.panel.output.len();
    if n == 0 {
        put_str(
            f.buffer_mut(),
            r.x + 2,
            r.y,
            "Output from language servers, Git and tasks appears here.",
            r.width.saturating_sub(2),
            Style::default().fg(t.dim).bg(t.panel_bg),
        );
        return;
    }
    let scroll = app.panel.output_scroll.min(n.saturating_sub(h));
    let end = n - scroll;
    let start = end.saturating_sub(h);
    for (row, line) in app.panel.output.range(start..end).enumerate() {
        let y = r.y + row as u16;
        let x = put_str(
            f.buffer_mut(),
            r.x + 1,
            y,
            &format!("[{}] ", line.source),
            r.width.saturating_sub(1),
            Style::default().fg(t.dim).bg(t.panel_bg),
        );
        let style = Style::default().fg(if line.error { t.error } else { t.fg }).bg(t.panel_bg);
        put_str(f.buffer_mut(), x, y, &line.text, r.width.saturating_sub(x - r.x), style);
    }
}
