//! Project-wide search and replace (sidebar view).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ez_core::{Key, KeyCode, Selection};
use ez_workspace::search::{SearchMatch, SearchOptions, SearchStats};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};

use crate::app::{App, Focus, Hit, SidebarView};
use crate::render::{fill, put_str};
use crate::ui::{Confirm, ConfirmAction, LineInput, Overlay};

pub const FIND: usize = 0;
pub const REPLACE: usize = 1;
pub const INCLUDE: usize = 2;
pub const EXCLUDE: usize = 3;
pub const RESULTS: usize = 4;

const MAX_RESULTS: usize = 20_000;

#[derive(Default)]
pub struct SearchView {
    pub fields: [LineInput; 4],
    /// Focused field (0-3) or the result list (4).
    pub field: usize,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub results: Vec<SearchMatch>,
    pub collapsed: HashSet<PathBuf>,
    /// Selected row in [`SearchView::rows`].
    pub sel: usize,
    pub scroll: usize,
    pub height: usize,
    pub stats: Option<SearchStats>,
    pub error: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
    generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchRow {
    File { path: PathBuf, count: usize },
    Match(usize),
}

impl SearchView {
    pub fn options(&self) -> SearchOptions {
        let globs = |s: &str| s.split(',').map(str::trim).filter(|g| !g.is_empty()).map(String::from).collect();
        SearchOptions {
            pattern: self.fields[FIND].text.clone(),
            regex: self.regex,
            case_sensitive: if self.case_sensitive { Some(true) } else { None },
            whole_word: self.whole_word,
            include: globs(&self.fields[INCLUDE].text),
            exclude: globs(&self.fields[EXCLUDE].text),
            max_results: MAX_RESULTS,
            max_file_size: 0,
            overlay: Default::default(),
        }
    }

    /// Rows of the result tree: a header per file, then its matches.
    pub fn rows(&self) -> Vec<SearchRow> {
        let mut rows = Vec::new();
        let mut i = 0;
        while i < self.results.len() {
            let path = self.results[i].path.clone();
            let mut j = i;
            while j < self.results.len() && self.results[j].path == path {
                j += 1;
            }
            let collapsed = self.collapsed.contains(&path);
            rows.push(SearchRow::File { path, count: j - i });
            if !collapsed {
                rows.extend((i..j).map(SearchRow::Match));
            }
            i = j;
        }
        rows
    }

    fn cancel_running(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
    }

    pub fn is_running(&self) -> bool {
        self.cancel.is_some()
    }

    pub fn file_count(&self) -> usize {
        let mut n = 0;
        let mut last: Option<&PathBuf> = None;
        for m in &self.results {
            if last != Some(&m.path) {
                n += 1;
                last = Some(&m.path);
            }
        }
        n
    }
}

impl App {
    /// Alt-F / `:grep`: show the search view, optionally with a pattern.
    pub fn open_search(&mut self, pattern: Option<&str>) {
        self.blur();
        self.explorer.visible = true;
        self.sidebar = SidebarView::Search;
        self.focus = Focus::Search;
        self.search_view.field = FIND;
        let prefill = pattern.map(str::to_string).or_else(|| self.selected_text_single_line());
        if let Some(p) = prefill {
            self.search_view.fields[FIND].set(&p);
            self.run_project_search();
        }
    }

    /// The primary selection if it is non-empty and on one line.
    fn selected_text_single_line(&self) -> Option<String> {
        let v = self.editor.view()?;
        let d = self.editor.doc()?;
        let r = v.sel.primary();
        if r.is_empty() {
            return None;
        }
        let inclusive = self.mode != ez_config::InteractionMode::Mouse;
        let end = if inclusive { r.to() + 1 } else { r.to() }.min(d.len_chars());
        let s = d.rope().slice(r.from()..end).to_string();
        (!s.contains('\n') && !s.trim().is_empty()).then_some(s)
    }

    pub fn run_project_search(&mut self) {
        let sv = &mut self.search_view;
        sv.cancel_running();
        sv.generation += 1;
        sv.results.clear();
        sv.collapsed.clear();
        sv.sel = 0;
        sv.scroll = 0;
        sv.stats = None;
        sv.error = None;
        let mut opts = sv.options();
        if opts.pattern.is_empty() {
            return;
        }
        // Search what the user sees: unsaved buffers instead of their files.
        for doc in self.editor.docs.values().filter(|d| d.is_modified()) {
            if let Some(path) = doc.path().filter(|p| p.starts_with(&self.root)) {
                opts.overlay.insert(path.to_path_buf(), doc.text());
            }
        }
        if let Err(e) = ez_workspace::search::build_matcher(&opts) {
            sv.error = Some(format!("E486: {e}"));
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        sv.cancel = Some(cancel.clone());
        let generation = sv.generation;
        let root = self.root.clone();
        let tx = self.events.clone();
        std::thread::spawn(move || {
            let mut batch = Vec::new();
            let mut last_flush = std::time::Instant::now();
            let res = ez_workspace::search::search(&root, &opts, &cancel, |m| {
                batch.push(m);
                if batch.len() >= 500 || last_flush.elapsed().as_millis() > 50 {
                    let b = std::mem::take(&mut batch);
                    tx.apply(move |app| app.search_results(generation, b, None));
                    last_flush = std::time::Instant::now();
                }
                true
            });
            let stats = res.map_err(|e| e.to_string());
            tx.apply(move |app| app.search_results(generation, batch, Some(stats)));
        });
    }

    fn search_results(&mut self, generation: u64, batch: Vec<SearchMatch>, done: Option<Result<SearchStats, String>>) {
        let sv = &mut self.search_view;
        if generation != sv.generation {
            return;
        }
        sv.results.extend(batch);
        match done {
            Some(Ok(stats)) => {
                sv.stats = Some(stats);
                sv.cancel = None;
            }
            Some(Err(e)) => {
                sv.error = Some(e);
                sv.cancel = None;
            }
            None => {}
        }
    }

    pub fn search_key(&mut self, key: Key) {
        let field = self.search_view.field;
        // Toggles work from every field.
        if key.mods.alt {
            match key.code {
                KeyCode::Char('c') => return self.search_toggle(0),
                KeyCode::Char('b') => return self.search_toggle(1),
                KeyCode::Char('r') => return self.search_toggle(2),
                _ => {}
            }
        }
        match key.code {
            KeyCode::Esc => {
                self.focus = Focus::Editor;
                return;
            }
            KeyCode::Tab => {
                self.search_view.field = (field + 1) % 5;
                return;
            }
            KeyCode::BackTab => {
                self.search_view.field = (field + 4) % 5;
                return;
            }
            _ => {}
        }
        if field == RESULTS {
            self.search_results_key(key);
            return;
        }
        match key.code {
            KeyCode::Enter => {
                self.run_project_search();
                if !self.search_view.results.is_empty() || self.search_view.is_running() {
                    self.search_view.field = RESULTS;
                }
            }
            KeyCode::Down => self.search_view.field = field + 1,
            KeyCode::Up => self.search_view.field = field.saturating_sub(1),
            _ => {
                if self.search_view.fields[field].handle(key) && field != REPLACE {
                    self.run_project_search();
                }
            }
        }
    }

    pub fn search_toggle(&mut self, which: usize) {
        let sv = &mut self.search_view;
        match which {
            0 => sv.case_sensitive = !sv.case_sensitive,
            1 => sv.whole_word = !sv.whole_word,
            _ => sv.regex = !sv.regex,
        }
        self.run_project_search();
    }

    fn search_results_key(&mut self, key: Key) {
        let rows = self.search_view.rows();
        let n = rows.len();
        let h = self.search_view.height.max(1);
        let sel = self.search_view.sel.min(n.saturating_sub(1));
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.search_view.sel = (sel + 1).min(n.saturating_sub(1)),
            KeyCode::Char('k') | KeyCode::Up => {
                if sel == 0 {
                    self.search_view.field = EXCLUDE;
                } else {
                    self.search_view.sel = sel - 1;
                }
            }
            KeyCode::Char('g') | KeyCode::Home => self.search_view.sel = 0,
            KeyCode::Char('G') | KeyCode::End => self.search_view.sel = n.saturating_sub(1),
            KeyCode::PageDown => self.search_view.sel = (sel + h).min(n.saturating_sub(1)),
            KeyCode::PageUp => self.search_view.sel = sel.saturating_sub(h),
            KeyCode::Char('/') | KeyCode::Char('i') => self.search_view.field = FIND,
            KeyCode::Char('R') => self.confirm_replace_all(),
            KeyCode::Char('h') | KeyCode::Left => {
                if let Some(path) = row_path(&self.search_view, rows.get(sel)) {
                    self.search_view.collapsed.insert(path.clone());
                    let rows = self.search_view.rows();
                    self.search_view.sel = rows
                        .iter()
                        .position(|r| matches!(r, SearchRow::File { path: p, .. } if *p == path))
                        .unwrap_or(0);
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if let Some(SearchRow::File { path, .. }) = rows.get(sel) {
                    self.search_view.collapsed.remove(path);
                }
            }
            KeyCode::Enter | KeyCode::Char('o') | KeyCode::Char(' ') => {
                let keep_focus = key.code == KeyCode::Char(' ');
                self.activate_search_row(sel, keep_focus);
            }
            KeyCode::Char(':') => self.open_cmdline(':', ""),
            _ => {}
        }
    }

    /// Open a match (or fold/unfold a file header).
    pub fn activate_search_row(&mut self, idx: usize, keep_focus: bool) {
        let rows = self.search_view.rows();
        self.search_view.sel = idx;
        match rows.get(idx) {
            Some(SearchRow::File { path, .. }) => {
                if !self.search_view.collapsed.remove(path) {
                    self.search_view.collapsed.insert(path.clone());
                }
            }
            Some(SearchRow::Match(i)) => {
                let m = self.search_view.results[*i].clone();
                self.open_path(&m.path);
                let rope = match self.editor.doc() {
                    Some(d) if d.path() == Some(m.path.as_path()) => d.rope().clone(),
                    _ => return,
                };
                let line = m.line.min(ez_core::text::line_count(&rope).saturating_sub(1));
                let start = rope.line_to_char(line) + m.start_col;
                let end = rope.line_to_char(line) + m.end_col;
                let mouse = self.mode == ez_config::InteractionMode::Mouse;
                if let Some(v) = self.editor.view_mut() {
                    v.sel = if mouse {
                        Selection::single(ez_core::Range::new(start, end))
                    } else {
                        Selection::point(start)
                    };
                }
                self.reveal_cursor_centered();
                if keep_focus {
                    self.focus = Focus::Search;
                }
            }
            None => {}
        }
    }

    pub fn confirm_replace_all(&mut self) {
        let n = self.search_view.results.len();
        if n == 0 {
            self.err("Nothing to replace: run a search first");
            return;
        }
        let files = self.search_view.file_count();
        let rep = self.search_view.fields[REPLACE].text.clone();
        self.overlay = Overlay::Confirm(Confirm {
            title: "Replace all".into(),
            message: format!("Replace {n} occurrence(s) in {files} file(s) with \"{rep}\"?"),
            buttons: vec![("Replace".into(), ConfirmAction::ReplaceAll), ("Cancel".into(), ConfirmAction::Cancel)],
            selected: 0,
        });
    }

    pub fn replace_all_results(&mut self) {
        let opts = self.search_view.options();
        let replacement = self.search_view.fields[REPLACE].text.clone();
        let mut files: Vec<PathBuf> = self.search_view.results.iter().map(|m| m.path.clone()).collect();
        files.dedup();
        // Open buffers are edited in memory (undoable, left unsaved).
        let mut open = Vec::new();
        let mut in_buffers = 0;
        for path in &files {
            let Some(id) = self.editor.find_doc_by_path(path) else { continue };
            open.push(path.clone());
            let text = self.editor.docs[&id].text();
            match ez_workspace::search::replace_in_text(&text, &opts, &replacement) {
                Ok((new, n)) if n > 0 => {
                    in_buffers += n;
                    let tx = ez_core::Transaction::single(crate::git_ui::minimal_change(&text, &new));
                    self.apply_transaction(id, tx);
                }
                Ok(_) => {}
                Err(e) => {
                    self.err(e.to_string());
                    return;
                }
            }
        }
        match ez_workspace::search::replace_in_files(&files, &opts, &replacement, &open) {
            Ok((nfiles, n)) => {
                let mut msg = format!("Replaced {} occurrence(s) in {} file(s)", n + in_buffers, nfiles + open.len());
                if in_buffers > 0 {
                    msg.push_str(" (open buffers modified, :wa to save)");
                }
                self.msg(msg);
                self.invalidate_files();
                // Results would be stale (open buffers are not saved yet).
                self.search_view.results.clear();
                self.search_view.stats = None;
            }
            Err(e) => self.err(e.to_string()),
        }
    }
}

fn row_path(sv: &SearchView, row: Option<&SearchRow>) -> Option<PathBuf> {
    match row? {
        SearchRow::File { path, .. } => Some(path.clone()),
        SearchRow::Match(i) => sv.results.get(*i).map(|m| m.path.clone()),
    }
}

// ----------------------------------------------------------------------
// Drawing
// ----------------------------------------------------------------------

const PLACEHOLDERS: [&str; 4] = ["Search", "Replace", "files to include (e.g. src/**/*.java)", "files to exclude"];

pub fn draw_search(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let focused = app.focus == Focus::Search;
    let panel = Style::default().bg(t.panel_bg).fg(t.fg);
    let mut y = r.y;
    let toggles =
        [("Aa", app.search_view.case_sensitive), ("ab", app.search_view.whole_word), (".*", app.search_view.regex)];
    for field in 0..4 {
        if y >= r.y + r.height {
            return;
        }
        let row = Rect { x: r.x + 1, y, width: r.width.saturating_sub(2), height: 1 };
        let is_cur = focused && app.search_view.field == field;
        let bg = if is_cur { t.popup_sel } else { t.popup_bg };
        fill(f.buffer_mut(), row, Style::default().bg(bg));
        app.hits.push(row, Hit::SearchField(field));
        // Room for toggles / button on the right of the first two fields.
        let right_w: u16 = match field {
            FIND => 9,
            REPLACE => 5,
            _ => 0,
        };
        let text_w = row.width.saturating_sub(right_w + 1);
        let input = &app.search_view.fields[field];
        if input.is_empty() {
            put_str(f.buffer_mut(), row.x + 1, y, PLACEHOLDERS[field], text_w, Style::default().bg(bg).fg(t.dim));
        } else {
            // Keep the cursor visible in long inputs.
            let skip = input.cursor.saturating_sub(text_w.saturating_sub(1) as usize);
            let shown: String = input.text.chars().skip(skip).collect();
            put_str(f.buffer_mut(), row.x + 1, y, &shown, text_w, Style::default().bg(bg).fg(t.fg));
        }
        if is_cur && app.overlay.is_none() {
            let skip = input.cursor.saturating_sub(text_w.saturating_sub(1) as usize);
            let cx = row.x + 1 + (input.cursor - skip) as u16;
            f.set_cursor_position(Position { x: cx.min(row.x + text_w), y });
        }
        if field == FIND {
            let mut x = row.x + row.width.saturating_sub(right_w);
            for (i, (label, on)) in toggles.iter().enumerate() {
                let st = if *on {
                    Style::default().bg(t.accent).fg(t.bg).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().bg(bg).fg(t.dim)
                };
                put_str(f.buffer_mut(), x, y, label, 2, st);
                app.hits.push(Rect { x, y, width: 2, height: 1 }, Hit::SearchToggle(i));
                x += 3;
            }
        } else if field == REPLACE {
            let x = row.x + row.width.saturating_sub(right_w);
            put_str(f.buffer_mut(), x, y, " all ", 5, Style::default().bg(t.border).fg(t.fg));
            app.hits.push(Rect { x, y, width: 5, height: 1 }, Hit::SearchReplaceAll);
        }
        y += 1;
    }
    // Summary line.
    let sv = &app.search_view;
    let summary = if let Some(e) = &sv.error {
        (e.clone(), t.error)
    } else if sv.fields[FIND].is_empty() {
        ("Type to search · Tab next field · Alt-C/B/R toggles".into(), t.dim)
    } else {
        let n = sv.results.len();
        let mut s = format!(
            "{n} result{} in {} file{}",
            if n == 1 { "" } else { "s" },
            sv.file_count(),
            if sv.file_count() == 1 { "" } else { "s" }
        );
        if sv.is_running() {
            s.push_str(" · searching…");
        } else if sv.stats.as_ref().is_some_and(|st| st.truncated) {
            s.push_str(" (limit reached)");
        }
        (s, t.dim)
    };
    if y < r.y + r.height {
        put_str(f.buffer_mut(), r.x + 1, y, &summary.0, r.width.saturating_sub(2), panel.fg(summary.1));
        y += 1;
    }
    // Results tree.
    let body = Rect { x: r.x, y, width: r.width, height: (r.y + r.height).saturating_sub(y) };
    let h = body.height as usize;
    app.search_view.height = h;
    let rows = app.search_view.rows();
    let n = rows.len();
    let sel = app.search_view.sel.min(n.saturating_sub(1));
    app.search_view.sel = sel;
    let sc = &mut app.search_view.scroll;
    if sel < *sc {
        *sc = sel;
    } else if h > 0 && sel >= *sc + h {
        *sc = sel + 1 - h;
    }
    let scroll = *sc;
    let list_focused = focused && app.search_view.field == RESULTS;
    let replace = app.search_view.fields[REPLACE].text.clone();
    for (row_i, (i, row)) in rows.iter().enumerate().skip(scroll).take(h).enumerate() {
        let yy = body.y + row_i as u16;
        let is_sel = i == sel && list_focused;
        let bg = if is_sel { t.popup_sel } else { t.panel_bg };
        let rect = Rect { x: body.x, y: yy, width: body.width, height: 1 };
        fill(f.buffer_mut(), rect, Style::default().bg(bg));
        app.hits.push(rect, Hit::SearchRow(i));
        match row {
            SearchRow::File { path, count } => {
                let arrow = if app.search_view.collapsed.contains(path) { "▸ " } else { "▾ " };
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let mut x = put_str(f.buffer_mut(), body.x + 1, yy, arrow, 2, Style::default().bg(bg).fg(t.dim));
                x = put_str(
                    f.buffer_mut(),
                    x,
                    yy,
                    &name,
                    body.width.saturating_sub(x - body.x),
                    Style::default().bg(bg).fg(t.fg).add_modifier(Modifier::BOLD),
                );
                let dir = path.parent().map(|p| ez_workspace::display_path(p, &app.root)).unwrap_or_default();
                let tail = format!(" {dir} ");
                let cnt = format!(" {count} ");
                let cw = cnt.len() as u16;
                let room = (body.x + body.width).saturating_sub(x + cw + 1);
                put_str(f.buffer_mut(), x, yy, &tail, room, Style::default().bg(bg).fg(t.dim));
                put_str(
                    f.buffer_mut(),
                    body.x + body.width - cw - 1,
                    yy,
                    &cnt,
                    cw,
                    Style::default().bg(t.border).fg(t.fg),
                );
            }
            SearchRow::Match(mi) => {
                let m = &app.search_view.results[*mi];
                draw_match_line(f, &t, body.x + 3, yy, body.width.saturating_sub(4), bg, m, &replace);
            }
        }
    }
}

/// One result line, trimmed so the match is visible, with the
/// replacement previewed after the struck-out match.
#[allow(clippy::too_many_arguments)]
fn draw_match_line(
    f: &mut Frame,
    t: &crate::theme::Theme,
    x: u16,
    y: u16,
    w: u16,
    bg: ratatui::style::Color,
    m: &SearchMatch,
    replace: &str,
) {
    let chars: Vec<char> = m.line_text.chars().collect();
    let lead = chars.iter().take_while(|c| c.is_whitespace()).count();
    let start = m.start_col.min(chars.len());
    let end = m.end_col.min(chars.len()).max(start);
    // Show some context before the match, but skip indentation.
    let ctx_start = lead.max(start.saturating_sub(12)).min(start);
    let before: String = chars[ctx_start..start].iter().collect();
    let matched: String = chars[start..end].iter().collect();
    let after: String = chars[end..].iter().collect();
    let base = Style::default().bg(bg).fg(t.fg);
    let mut cx = x;
    let limit = x + w;
    let prefix = if ctx_start > lead { "…" } else { "" };
    cx = put_str(f.buffer_mut(), cx, y, prefix, limit.saturating_sub(cx), base.fg(t.dim));
    cx = put_str(f.buffer_mut(), cx, y, &before, limit.saturating_sub(cx), base);
    if replace.is_empty() {
        cx = put_str(f.buffer_mut(), cx, y, &matched, limit.saturating_sub(cx), base.bg(t.search).fg(t.search_fg));
    } else {
        cx = put_str(
            f.buffer_mut(),
            cx,
            y,
            &matched,
            limit.saturating_sub(cx),
            base.bg(t.diff_del_bg).add_modifier(Modifier::CROSSED_OUT),
        );
        cx = put_str(f.buffer_mut(), cx, y, replace, limit.saturating_sub(cx), base.bg(t.diff_add_bg).fg(t.git_added));
    }
    put_str(f.buffer_mut(), cx, y, &after, limit.saturating_sub(cx), base);
}
