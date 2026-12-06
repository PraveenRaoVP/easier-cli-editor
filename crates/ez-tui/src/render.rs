//! Drawing. Every clickable element registers its rectangle in the
//! app's `HitMap` so mouse events can be resolved on the next event.

use ez_config::{InteractionMode, LineNumbers};
use ez_core::{Document, text};
use ez_input::{CursorStyle, SelectionKind};
use ez_syntax::{Span, SyntaxEngine};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span as TSpan};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use crate::app::{App, Focus, Hit, MsgKind, SidebarView, WelcomeAction};
use crate::editor::{Dir, PaneId};
use crate::ui::{Overlay, Picker};

pub fn put_str(buf: &mut Buffer, x: u16, y: u16, s: &str, max_w: u16, style: Style) -> u16 {
    if max_w == 0 {
        return x;
    }
    let (nx, _) = buf.set_stringn(x, y, s, max_w as usize, style);
    nx
}

pub fn fill(buf: &mut Buffer, r: Rect, style: Style) {
    for y in r.y..r.y + r.height {
        for x in r.x..r.x + r.width {
            if let Some(c) = buf.cell_mut((x, y)) {
                c.set_symbol(" ");
                c.set_style(style);
            }
        }
    }
}

/// Compute `(thumb_top, thumb_len)` in `[0, track_h)` for a vertical scrollbar.
pub fn scrollbar_thumb(track_h: u16, total: usize, visible: usize, offset: usize) -> Option<(u16, u16)> {
    if track_h == 0 || visible == 0 || total <= visible {
        return None;
    }
    let th = track_h as usize;
    let len = ((visible * th + total / 2) / total).clamp(1, th);
    let max_off = total - visible;
    let max_top = th - len;
    let top = (offset.min(max_off) * max_top + max_off / 2) / max_off;
    Some((top as u16, len as u16))
}

/// Draw a 1-column vertical scrollbar in `rect`.
pub fn draw_scrollbar(
    buf: &mut Buffer,
    rect: Rect,
    total: usize,
    visible: usize,
    offset: usize,
    track_style: Style,
    thumb_style: Style,
) {
    let thumb = scrollbar_thumb(rect.height, total, visible, offset);
    for row in 0..rect.height {
        let y = rect.y + row;
        let is_thumb = thumb.is_some_and(|(top, len)| row >= top && row < top + len);
        let (sym, st) = if is_thumb { ("┃", thumb_style) } else { ("│", track_style) };
        put_str(buf, rect.x, y, sym, 1, st);
    }
}

/// Highlight spans overlapping `[start, end)`. Never blocks: highlighting runs
/// on the syntax worker, and until a result for the current version lands
/// this returns the previous one (clamped to the text), which is safe to
/// draw with.
fn visible_spans(syntax: &mut SyntaxEngine, doc: &Document, start: usize, end: usize) -> Vec<Span> {
    let Some(lang) = doc.language.as_deref() else { return Vec::new() };
    let all = syntax.highlights(doc.id.0, doc.version(), lang, doc.rope());
    let s = all.partition_point(|sp| sp.end <= start);
    all[s..].iter().take_while(|sp| sp.start < end).copied().collect()
}

/// Lay `top` (semantic tokens) over `base` (tree-sitter): the result is
/// sorted and non-overlapping, with `top` winning where both cover a char.
fn overlay_spans(base: Vec<Span>, top: &[Span]) -> Vec<Span> {
    if top.is_empty() {
        return base;
    }
    let mut tops: Vec<Span> = Vec::with_capacity(top.len());
    for t in top {
        let start = tops.last().map_or(t.start, |p: &Span| t.start.max(p.end));
        if start < t.end {
            tops.push(Span { start, ..*t });
        }
    }
    let mut out = tops.clone();
    let mut j = 0;
    for b in base {
        while j < tops.len() && tops[j].end <= b.start {
            j += 1;
        }
        let mut cur = b.start;
        let mut k = j;
        while k < tops.len() && tops[k].start < b.end {
            if tops[k].start > cur {
                out.push(Span { start: cur, end: tops[k].start, ..b });
            }
            cur = cur.max(tops[k].end);
            k += 1;
        }
        if cur < b.end {
            out.push(Span { start: cur, end: b.end, ..b });
        }
    }
    out.sort_by_key(|s| s.start);
    out
}

pub fn draw(f: &mut Frame, app: &mut App) {
    app.hits.clear();
    app.cursor_screen = None;
    app.highlight_pending = false;
    let area = f.area();
    let base = app.theme.base();
    fill(f.buffer_mut(), area, base);
    if area.height < 4 || area.width < 20 {
        return;
    }
    app.screen_height = area.height;
    let main = Rect { height: area.height - 2, ..area };

    // Sidebar: explorer or project search (hidden while the Git screen is open).
    let mut editor_area = main;
    let tool_screen = app.git.open || app.docker.open;
    if app.explorer.visible && !tool_screen {
        let w = app.explorer.width.min(main.width / 2).max(12);
        let side = Rect { width: w, ..main };
        draw_sidebar(f, app, side);
        let border = Rect { x: main.x + w, width: 1, ..main };
        let bstyle = Style::default().fg(app.theme.border).bg(app.theme.panel_bg);
        for y in border.y..border.y + border.height {
            put_str(f.buffer_mut(), border.x, y, "│", 1, bstyle);
        }
        app.hits.push(border, Hit::SidebarBorder);
        editor_area = Rect { x: main.x + w + 1, width: main.width.saturating_sub(w + 1), ..main };
    }

    // Bottom panel below the editor area.
    if app.panel.visible && editor_area.height > 8 {
        let ph = app.panel.height.clamp(4, editor_area.height - 4);
        let panel = Rect { y: editor_area.y + editor_area.height - ph, height: ph, ..editor_area };
        editor_area.height -= ph;
        crate::panel::draw_panel(f, app, panel);
    }

    if tool_screen {
        app.editor.pane_rects.clear();
        if app.docker.open {
            crate::docker_ui::draw_docker(f, app, editor_area);
        } else {
            crate::git_ui::draw_git(f, app, editor_area);
        }
        draw_status(f, app, Rect { y: area.height - 2, height: 1, ..area });
        draw_cmdline(f, app, Rect { y: area.height - 1, height: 1, ..area });
        draw_overlay(f, app, area);
        return;
    }

    // Split panes.
    let mut panes = Vec::new();
    let mut borders = Vec::new();
    app.editor.layout.compute(editor_area, &mut panes, &mut borders);
    app.editor.pane_rects = panes.iter().copied().collect();
    for (id, rect) in &panes {
        draw_pane(f, app, *id, *rect);
    }
    for (id, dir, rect, split_area) in borders {
        if dir == Dir::Vertical {
            let st = Style::default().fg(app.theme.border).bg(app.theme.bg);
            for y in rect.y..rect.y + rect.height {
                put_str(f.buffer_mut(), rect.x, y, "│", 1, st);
            }
        }
        app.hits.push(rect, Hit::Split { id, dir, area: split_area });
    }

    draw_status(f, app, Rect { y: area.height - 2, height: 1, ..area });
    draw_cmdline(f, app, Rect { y: area.height - 1, height: 1, ..area });
    draw_completion(f, app);
    draw_signature(f, app);
    draw_overlay(f, app, area);
}

fn draw_sidebar(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let panel = Style::default().bg(t.panel_bg).fg(t.fg);
    fill(f.buffer_mut(), r, panel);
    // View switcher.
    let focused = matches!(app.focus, Focus::Explorer | Focus::Search | Focus::Database);
    let title = app.root.file_name().map(|n| n.to_string_lossy().to_uppercase()).unwrap_or_else(|| "/".into());
    let mut x = r.x + 1;
    for (view, label) in [
        (SidebarView::Explorer, format!("EXPLORER: {title}")),
        (SidebarView::Search, "SEARCH".into()),
        (SidebarView::Database, "DATABASE".into()),
    ] {
        let active = app.sidebar == view;
        let label = match view {
            SidebarView::Explorer if !active => "FILES".into(),
            SidebarView::Database if !active => "DB".into(),
            _ => label,
        };
        let style = if active {
            Style::default().bg(t.panel_bg).fg(if focused { t.accent } else { t.fg }).add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(t.panel_bg).fg(t.dim)
        };
        let start = x;
        x = put_str(f.buffer_mut(), x, r.y, &label, (r.x + r.width).saturating_sub(x), style);
        app.hits.push(Rect { x: start, y: r.y, width: x - start, height: 1 }, Hit::SidebarTab(view));
        x += 2;
    }
    let body = Rect { y: r.y + 1, height: r.height.saturating_sub(1), ..r };
    match app.sidebar {
        SidebarView::Explorer => draw_explorer(f, app, body),
        SidebarView::Search => crate::search_ui::draw_search(f, app, body),
        SidebarView::Database => crate::db_ui::draw_db_sidebar(f, app, body),
    }
}

// ----------------------------------------------------------------------
// Editor panes
// ----------------------------------------------------------------------

fn file_icon(name: &str, is_dir: bool, expanded: bool, icons: bool) -> &'static str {
    if !icons {
        return if is_dir { if expanded { "▾ " } else { "▸ " } } else { "  " };
    }
    if is_dir {
        return if expanded { "\u{f07c} " } else { "\u{f07b} " };
    }
    let ext = name.rsplit('.').next().unwrap_or("");
    match ext {
        "rs" => "\u{e7a8} ",
        "java" => "\u{e738} ",
        "py" => "\u{e73c} ",
        "php" => "\u{e73d} ",
        "js" | "mjs" | "cjs" => "\u{e74e} ",
        "ts" | "mts" => "\u{e628} ",
        "tsx" | "jsx" => "\u{e7ba} ",
        "c" | "h" => "\u{e61e} ",
        "cpp" | "cc" | "hpp" | "hh" | "cxx" => "\u{e61d} ",
        "json" => "\u{e60b} ",
        "yml" | "yaml" | "toml" => "\u{e615} ",
        "md" => "\u{e73e} ",
        "html" => "\u{e736} ",
        "css" | "scss" => "\u{e749} ",
        "sh" | "bash" | "zsh" => "\u{e795} ",
        "lock" => "\u{f023} ",
        _ => "\u{f15b} ",
    }
}

fn draw_pane(f: &mut Frame, app: &mut App, id: PaneId, rect: Rect) {
    let focused = id == app.editor.focused && app.focus == Focus::Editor;
    let tab_rect = Rect { height: 1, ..rect };
    let text_rect = Rect { y: rect.y + 1, height: rect.height.saturating_sub(1), ..rect };
    draw_tabs(f, app, id, tab_rect, focused);
    let has_view = app.editor.panes.get(&id).and_then(|p| p.view()).is_some();
    if has_view {
        app.hits.push(text_rect, Hit::Text { pane: id, rect: text_rect });
        if let Some(gw) = app
            .editor
            .panes
            .get(&id)
            .and_then(|p| p.view())
            .and_then(|v| app.editor.docs.get(&v.doc))
            .map(|d| app.gutter_width(d))
        {
            app.hits
                .push(Rect { width: gw.min(text_rect.width), ..text_rect }, Hit::Gutter { pane: id, rect: text_rect });
        }
        draw_text(f, app, id, text_rect, focused);
    } else {
        draw_welcome(f, app, text_rect);
    }
}

fn draw_tabs(f: &mut Frame, app: &mut App, id: PaneId, r: Rect, focused: bool) {
    let t = &app.theme;
    let bar = Style::default().bg(t.tab_inactive_bg).fg(t.dim);
    fill(f.buffer_mut(), r, bar);
    let Some(pane) = app.editor.panes.get(&id) else { return };
    let icons = app.config.ui.icons;
    let labels: Vec<(String, bool)> = pane
        .tabs
        .iter()
        .map(|v| {
            let d = app.editor.docs.get(&v.doc);
            let name = d.map(|d| d.display_name()).unwrap_or_default();
            let icon = if icons { file_icon(&name, false, false, true) } else { "" };
            let dirty = d.is_some_and(|d| d.is_modified());
            (format!(" {icon}{name}{} ", if dirty { " ●" } else { "" }), dirty)
        })
        .collect();
    let btn_w = if id == app.editor.focused && r.width >= 26 { 9 } else { 0 };
    let tabs_end = r.x + r.width.saturating_sub(btn_w);
    let widths: Vec<u16> = labels.iter().map(|(l, _)| l.chars().count() as u16 + 2).collect();
    // Scroll the bar so the active tab is visible.
    let mut start = 0;
    while start < pane.active {
        let w: u16 = widths[start..=pane.active].iter().sum();
        if w <= tabs_end.saturating_sub(r.x) {
            break;
        }
        start += 1;
    }
    let mut x = r.x;
    let mut pushes = Vec::new();
    for (i, (label, _dirty)) in labels.iter().enumerate().skip(start) {
        if x >= tabs_end {
            break;
        }
        let active = i == pane.active;
        let style = if active {
            let s = Style::default().bg(t.tab_active_bg).fg(if focused { t.fg } else { t.gutter_active });
            if focused { s.add_modifier(Modifier::BOLD) } else { s }
        } else {
            bar
        };
        let remaining = tabs_end - x;
        let start_x = x;
        if active && focused {
            put_str(f.buffer_mut(), x, r.y, "▎", 1, Style::default().fg(t.accent).bg(t.tab_active_bg));
            x += 1;
        }
        x = put_str(f.buffer_mut(), x, r.y, label, remaining.saturating_sub(x - start_x), style);
        let close_x = x;
        if x < tabs_end {
            x = put_str(f.buffer_mut(), x, r.y, "×", 1, style.fg(t.dim));
        }
        if x < tabs_end {
            x = put_str(f.buffer_mut(), x, r.y, " ", 1, style);
        }
        pushes.push((Rect { x: start_x, y: r.y, width: close_x - start_x, height: 1 }, Hit::Tab { pane: id, idx: i }));
        pushes.push((Rect { x: close_x, y: r.y, width: 1, height: 1 }, Hit::TabClose { pane: id, idx: i }));
    }
    for (rect, h) in pushes {
        app.hits.push(rect, h);
    }
    if btn_w > 0 {
        let bx = r.x + r.width - 8;
        let btn_style = Style::default().bg(t.border).fg(t.fg);
        put_str(f.buffer_mut(), bx, r.y, " Find… ", 7, btn_style);
        app.hits.push(Rect { x: bx, y: r.y, width: 7, height: 1 }, Hit::TabFind);
    }
}

fn draw_text(f: &mut Frame, app: &mut App, id: PaneId, r: Rect, focused: bool) {
    let Some(view) = app.editor.panes.get(&id).and_then(|p| p.view()).cloned() else { return };
    let Some(doc) = app.editor.docs.get(&view.doc) else { return };
    let rope = doc.rope().clone();
    let gutter = app.gutter_width(doc);
    let tw = app.config.editor.tab_width.max(1);
    let last = text::line_count(&rope) - 1;
    let h = r.height as usize;
    // Folds: the displayed lines, skipping closed fold bodies.
    let mut folds = view.folds.clone();
    folds.sync(doc);
    let fm = folds.map(&rope);
    let sb_w = app.scrollbar_width(r, doc);
    let first_line = fm.display_line(view.scroll_line.min(last));
    let wrap_w = app.config.editor.wrap.then(|| (r.width.saturating_sub(gutter + sb_w) as usize).max(1));
    let rows = crate::wrap::Layout { rope: &rope, folds: &fm, tab_width: tw, wrap: wrap_w }.rows_from(first_line, h);
    let end_line =
        rows.last().map(|rw| fm.closed_at(rw.line).unwrap_or(rw.line) + 1).unwrap_or(first_line).min(last + 1);
    let start_char = text::line_start(&rope, first_line);
    let end_char = if end_line > last { rope.len_chars() } else { text::line_start(&rope, end_line) };
    let mut spans = visible_spans(&mut app.syntax, doc, start_char, end_char);
    if let Some(sem) = app.lsp.semantic_spans(doc) {
        let s = sem.partition_point(|sp| sp.end <= start_char);
        let visible: Vec<Span> = sem[s..].iter().take_while(|sp| sp.start < end_char).copied().collect();
        spans = overlay_spans(spans, &visible);
    }
    // The worker's notifier triggers the redraw when the result lands; this
    // only keeps a slow fallback wake-up while one is outstanding.
    if app.syntax.is_stale(doc.id.0, doc.version()) {
        app.highlight_pending = true;
    }
    let matches = if app.search.highlight {
        app.search.regex().map(|re| ez_core::search::matches_in(&rope, &re, start_char, end_char)).unwrap_or_default()
    } else {
        Vec::new()
    };
    let diags: Vec<(usize, usize, ez_lsp::Diagnostic)> =
        app.doc_diagnostics(view.doc).into_iter().filter(|(s, e, _)| *e >= start_char && *s <= end_char).collect();
    let (breakpoints, stop_line) = match doc.path() {
        Some(p) => {
            (app.debug.breakpoints_for(p), app.debug.stopped.as_ref().filter(|(sp, _)| sp == p).map(|(_, l)| *l))
        }
        None => (Vec::new(), None),
    };
    let debug_session = app.debug.active();
    let (signs, conflicts) = match app.git.gutter.get(&view.doc) {
        Some(g) => (g.signs.clone(), g.conflicts.clone()),
        None => (Vec::new(), Vec::new()),
    };
    let t = &app.theme;
    let sev_color = |s: ez_lsp::Severity| match s {
        ez_lsp::Severity::Error => t.error,
        ez_lsp::Severity::Warning => t.warning,
        ez_lsp::Severity::Information => t.info,
        ez_lsp::Severity::Hint => t.dim,
    };
    let styles = &app.syntax_styles;
    let kind = if focused {
        app.engine().selection_kind()
    } else if app.mode == InteractionMode::Mouse {
        SelectionKind::Exclusive
    } else {
        SelectionKind::CursorOnly
    };
    let primary = view.sel.primary();
    let cur_line = rope.char_to_line(primary.head.min(rope.len_chars()));
    let ranges = view.sel.ranges().to_vec();
    let prim_idx = view.sel.primary_index();
    let sel_lines: Vec<(usize, usize)> = ranges
        .iter()
        .map(|rg| {
            (rope.char_to_line(rg.from().min(rope.len_chars())), rope.char_to_line(rg.to().min(rope.len_chars())))
        })
        .collect();
    let selected = |pos: usize, line: usize| -> bool {
        match kind {
            SelectionKind::CursorOnly => false,
            SelectionKind::Exclusive => ranges.iter().any(|rg| rg.from() <= pos && pos < rg.to()),
            SelectionKind::Inclusive => ranges.iter().any(|rg| rg.from() <= pos && pos <= rg.to()),
            SelectionKind::Lines => sel_lines.iter().any(|(a, b)| *a <= line && line <= *b),
        }
    };
    let secondary: Vec<usize> =
        ranges.iter().enumerate().filter(|(i, _)| *i != prim_idx).map(|(_, rg)| rg.head).collect();
    let text_x = r.x + gutter;
    let text_w = r.width.saturating_sub(gutter + sb_w) as usize;
    let ln_mode = app.config.editor.line_numbers;
    let cursorline = app.config.editor.cursorline && focused;
    let buf = f.buffer_mut();
    let mut span_i = 0;
    let mut match_i = 0;

    for row in 0..h {
        let y = r.y + row as u16;
        let Some(&rw) = rows.get(row) else {
            fill(buf, Rect { x: r.x, y, width: r.width, height: 1 }, Style::default().bg(t.bg));
            put_str(buf, r.x + 1, y, "~", 1, Style::default().fg(t.gutter).bg(t.bg));
            continue;
        };
        let line = rw.line;
        // Without wrap, the view scrolls horizontally; wrapped rows start at their own column.
        let hscroll = if wrap_w.is_some() { rw.col } else { view.scroll_col };
        let is_cur = line == cur_line || fm.display_line(cur_line) == line;
        // Conflict regions get a background per side.
        let conflict_bg = conflicts.iter().find(|c| c.start <= line && line <= c.end).map(|c| {
            if line == c.start || line == c.separator || line == c.end || Some(line) == c.base_marker {
                t.border
            } else if line < c.base_marker.unwrap_or(c.separator) {
                t.diff_add_bg
            } else if line > c.separator {
                t.selection
            } else {
                t.panel_bg
            }
        });
        let mut line_bg = if cursorline && is_cur && kind == SelectionKind::CursorOnly { t.cursorline } else { t.bg };
        if let Some(bg) = conflict_bg {
            line_bg = bg;
        }
        if stop_line == Some(line) {
            line_bg = t.debug_line;
        }
        let base = Style::default().fg(t.fg).bg(line_bg);
        fill(buf, Rect { x: r.x, y, width: r.width, height: 1 }, Style::default().bg(t.bg));
        fill(buf, Rect { x: text_x, y, width: text_w as u16, height: 1 }, base);
        // Gutter: git sign, line number (coloured by diagnostics), fold marker.
        let line_diag = diags
            .iter()
            .filter(|(s, _, _)| rope.char_to_line(*s) == line)
            .min_by_key(|(_, _, d)| crate::panel::severity_rank(d.severity))
            .map(|(_, _, d)| d.clone());
        if let Some((_, ch)) = signs.iter().find(|(l, _)| *l == line && rw.first) {
            let (sym, col) = match ch {
                ez_git::GutterChange::Added => ("▎", t.git_added),
                ez_git::GutterChange::Modified => ("▎", t.git_modified),
                ez_git::GutterChange::Deleted => ("▁", t.git_deleted),
            };
            put_str(buf, r.x, y, sym, 1, Style::default().fg(col).bg(t.bg));
        }
        if rw.first {
            if stop_line == Some(line) {
                put_str(buf, r.x, y, "▶", 1, Style::default().fg(t.warning).bg(t.bg));
            } else if let Some(b) = breakpoints.iter().find(|b| b.line == line) {
                let sym = match () {
                    _ if debug_session && !b.verified => "○",
                    _ if b.log_message.is_some() => "◆",
                    _ if b.condition.is_some() || b.hit_condition.is_some() => "◉",
                    _ => "●",
                };
                put_str(buf, r.x, y, sym, 1, Style::default().fg(t.error).bg(t.bg));
            }
        }
        let fold_col = r.x + gutter - 2;
        if ln_mode != LineNumbers::Off && rw.first {
            let num = match ln_mode {
                LineNumbers::Absolute => line + 1,
                LineNumbers::Relative => line.abs_diff(cur_line),
                LineNumbers::Hybrid if is_cur => line + 1,
                LineNumbers::Hybrid => line.abs_diff(cur_line),
                LineNumbers::Off => 0,
            };
            let digits = (gutter - 3) as usize;
            let s = format!("{:>w$}", num, w = digits);
            let fg = match &line_diag {
                Some(d) if matches!(d.severity, ez_lsp::Severity::Error | ez_lsp::Severity::Warning) => {
                    sev_color(d.severity)
                }
                _ if is_cur => t.gutter_active,
                _ => t.gutter,
            };
            put_str(buf, r.x + 1, y, &s, digits as u16, Style::default().fg(fg).bg(t.bg));
        }
        let folded = fm.closed_at(line).filter(|_| rw.last);
        if folded.is_some() {
            put_str(buf, fold_col, y, "▸", 1, Style::default().fg(t.accent).bg(t.bg));
        }
        // Text.
        let ls = text::line_start(&rope, line);
        let len = text::line_len(&rope, line);
        let line_selected_bg = kind == SelectionKind::Lines && selected(ls, line);
        if line_selected_bg {
            fill(buf, Rect { x: text_x, y, width: text_w as u16, height: 1 }, base.bg(t.selection));
        }
        let mut col = rw.col;
        let mut prev = if rw.start > ls { text::char_at(&rope, rw.start - 1) } else { None };
        // Cell of the last drawn char, which zero-width chars (combining marks) join.
        let mut last_cell: Option<(u16, u16)> = None;
        for (i, ch) in rope.slice(rw.start..rw.end).chars().enumerate() {
            let pos = rw.start + i;
            let w = text::cell_width(prev, ch, col, tw);
            prev = Some(ch);
            if w == 0 {
                if let Some(c) = last_cell.and_then(|xy| buf.cell_mut(xy)) {
                    let joined = format!("{}{ch}", c.symbol());
                    c.set_symbol(&joined);
                }
                continue;
            }
            if col + w <= hscroll {
                col += w;
                continue;
            }
            if col >= hscroll + text_w {
                break;
            }
            let mut style = base;
            while span_i < spans.len() && spans[span_i].end <= pos {
                span_i += 1;
            }
            if let Some(sp) = spans.get(span_i)
                && sp.start <= pos
                && let Some(Some(s)) = styles.get(sp.highlight)
            {
                style = style.patch(*s);
            }
            while match_i < matches.len() && matches[match_i].1 <= pos {
                match_i += 1;
            }
            if let Some(m) = matches.get(match_i)
                && m.0 <= pos
            {
                style = style.bg(t.search).fg(t.search_fg);
            }
            // Diagnostics: coloured underline (the most severe wins; list is sorted).
            if let Some((_, _, d)) =
                diags.iter().rev().find(|(s, e, _)| *s <= pos && (pos < *e || (*s == *e && pos == *s)))
            {
                style = style.add_modifier(Modifier::UNDERLINED).underline_color(sev_color(d.severity));
            }
            if selected(pos, line) {
                style = style.bg(t.selection);
            }
            if secondary.contains(&pos) {
                style = style.add_modifier(Modifier::REVERSED);
            }
            if !focused && pos == primary.head {
                style = style.bg(t.gutter);
            }
            let x = text_x + (col.saturating_sub(hscroll)) as u16;
            let visible_w = w.min(hscroll + text_w - col.max(hscroll));
            last_cell = (ch != '\t' && !ch.is_control()).then_some((x, y));
            if ch == '\t' {
                for k in 0..visible_w {
                    if let Some(c) = buf.cell_mut((x + k as u16, y)) {
                        c.set_symbol(" ");
                        c.set_style(style);
                    }
                }
            } else if ch.is_control() {
                if let Some(c) = buf.cell_mut((x, y)) {
                    c.set_symbol("·");
                    c.set_style(style.fg(t.dim));
                }
            } else if let Some(c) = buf.cell_mut((x, y)) {
                c.set_char(ch);
                c.set_style(style);
                if w == 2 {
                    if visible_w < 2 {
                        c.set_symbol(" ");
                    } else if let Some(c2) = buf.cell_mut((x + 1, y)) {
                        c2.reset();
                        c2.set_style(style);
                    }
                }
            }
            col += w;
        }
        if !rw.last {
            continue;
        }
        // End-of-line cell: selected newline or a secondary cursor at EOL.
        let eol = ls + len;
        let eol_col = text::visual_col(&rope, eol, tw);
        if eol_col >= hscroll && eol_col < hscroll + text_w {
            let x = text_x + (eol_col - hscroll) as u16;
            let mut style = base;
            let mut paint = false;
            if (kind == SelectionKind::Inclusive && selected(eol, line) && eol < rope.len_chars())
                || (kind == SelectionKind::Exclusive && selected(eol, line) && eol < rope.len_chars())
            {
                style = style.bg(t.selection);
                paint = true;
            }
            if secondary.contains(&eol) {
                style = style.add_modifier(Modifier::REVERSED);
                paint = true;
            }
            if !focused && primary.head == eol {
                style = style.bg(t.gutter);
                paint = true;
            }
            if paint && let Some(c) = buf.cell_mut((x, y)) {
                c.set_symbol(" ");
                c.set_style(style);
            }
        }
        // After the text: fold summary, conflict hint or the diagnostic message.
        let after_x = text_x + (eol_col.saturating_sub(hscroll) as u16).min(text_w as u16) + 2;
        let room = (text_x + text_w as u16).saturating_sub(after_x);
        if room > 3 {
            if let Some(end) = folded {
                let s = format!(" ⋯ {} lines ", end - line);
                put_str(buf, after_x, y, &s, room, Style::default().bg(t.popup_bg).fg(t.dim));
            } else if let Some(c) = conflicts.iter().find(|c| c.start == line) {
                let s = format!(":conflict ours ({}) | theirs ({}) | both", c.ours_label, c.theirs_label);
                put_str(
                    buf,
                    after_x,
                    y,
                    &s,
                    room,
                    Style::default().bg(line_bg).fg(t.dim).add_modifier(Modifier::ITALIC),
                );
            } else if let Some(d) = &line_diag {
                let msg = d.message.lines().next().unwrap_or("");
                let s = format!("{} {msg}", crate::panel::severity_icon(d.severity));
                put_str(
                    buf,
                    after_x,
                    y,
                    &s,
                    room,
                    Style::default().bg(line_bg).fg(sev_color(d.severity)).add_modifier(Modifier::ITALIC),
                );
            }
        }
    }

    // Vertical side scrollbar on the right edge of the pane.
    if sb_w > 0 && r.height > 0 {
        let sb_rect = Rect { x: r.x + r.width - 1, y: r.y, width: 1, height: r.height };
        let total_vis = fm.rows_between(0, last + 1);
        let offset_vis = fm.rows_between(0, first_line);
        let track = Style::default().fg(t.border).bg(t.bg);
        let thumb = Style::default().fg(if focused { t.accent } else { t.gutter_active }).bg(t.bg);
        draw_scrollbar(buf, sb_rect, total_vis, h, offset_vis, track, thumb);
        app.hits.push(sb_rect, Hit::Scrollbar { pane: id, rect: sb_rect });
    }

    // Terminal cursor for the focused pane.
    if focused && app.overlay.is_none() {
        let head = primary.head.min(rope.len_chars());
        let head_line = rope.char_to_line(head);
        let line = fm.display_line(head_line);
        let hidden = line != head_line;
        if let Some(row) = rows
            .iter()
            .position(|rw| rw.line == line && (hidden || head < rw.end || rw.last) && (hidden || head >= rw.start))
        {
            let rw = rows[row];
            let col = if hidden { 0 } else { text::visual_col(&rope, head, tw) };
            let hscroll = if wrap_w.is_some() { rw.col } else { view.scroll_col };
            if col >= hscroll && col < hscroll + text_w {
                let x = text_x + (col - hscroll) as u16;
                let y = r.y + row as u16;
                f.set_cursor_position(Position { x, y });
                app.cursor_screen = Some((x, y));
            }
        }
    }
}

fn draw_welcome(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let buf = f.buffer_mut();
    fill(buf, r, t.base());
    let logo = [
        "                 ",
        "   ███████ ███████",
        "   ██         ███ ",
        "   █████     ███  ",
        "   ██       ███   ",
        "   ███████ ███████",
        "                 ",
    ];
    let mut lines: Vec<(String, Style, Option<WelcomeAction>)> = Vec::new();
    for l in logo {
        lines.push((l.to_string(), Style::default().fg(t.accent).add_modifier(Modifier::BOLD), None));
    }
    lines.push(("a terminal-native IDE".into(), Style::default().fg(t.dim), None));
    lines.push((String::new(), Style::default(), None));
    lines.push((format!("Interaction mode: {}   (F2 to switch)", app.mode.label()), Style::default().fg(t.fg), None));
    lines.push((String::new(), Style::default(), None));
    let link = Style::default().fg(t.accent);
    lines.push(("Open file            Ctrl-P".into(), link, Some(WelcomeAction::Finder)));
    lines.push(("Command palette      F1    ".into(), link, Some(WelcomeAction::Palette)));
    lines.push(("New file             :enew ".into(), link, Some(WelcomeAction::NewFile)));
    lines.push(("Open folder          :cd   ".into(), link, Some(WelcomeAction::OpenFolder)));
    lines.push(("New project from template  ".into(), link, Some(WelcomeAction::NewProject)));
    lines.push(("Key reference        :help ".into(), link, Some(WelcomeAction::Help)));
    if !app.recent.is_empty() {
        lines.push((String::new(), Style::default(), None));
        lines.push(("Recent workspaces".into(), Style::default().fg(t.dim).add_modifier(Modifier::BOLD), None));
        for (i, p) in app.recent.iter().take(6).enumerate() {
            let s = ez_workspace::display_path(p, std::path::Path::new("/nonexistent"));
            lines.push((s, link, Some(WelcomeAction::Recent(i))));
        }
    }
    let h = lines.len() as u16;
    let top = r.y + r.height.saturating_sub(h) / 2;
    for (i, (s, style, action)) in lines.into_iter().enumerate() {
        let y = top + i as u16;
        if y >= r.y + r.height {
            break;
        }
        let w = s.chars().count() as u16;
        let x = r.x + r.width.saturating_sub(w) / 2;
        put_str(buf, x, y, &s, r.width, style.bg(t.bg));
        if let Some(a) = action {
            app.hits.push(Rect { x, y, width: w.min(r.width), height: 1 }, Hit::Welcome(a));
        }
    }
}

// ----------------------------------------------------------------------
// Explorer
// ----------------------------------------------------------------------

fn draw_explorer(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let panel = Style::default().bg(t.panel_bg).fg(t.fg);
    fill(f.buffer_mut(), r, panel);
    app.hits.push(r, Hit::ExplorerArea);
    let focused = app.focus == Focus::Explorer;
    let body = r;
    let h = body.height as usize;
    app.explorer.height = h;
    let n = app.tree.rows().len();
    let sb_w = u16::from(n > h && r.width > 4 && body.height > 0);
    let content_w = r.width.saturating_sub(sb_w);
    app.explorer.selected = app.explorer.selected.min(n.saturating_sub(1));
    if app.explorer.selected < app.explorer.scroll {
        app.explorer.scroll = app.explorer.selected;
    } else if app.explorer.selected >= app.explorer.scroll + h {
        app.explorer.scroll = app.explorer.selected + 1 - h;
    }
    app.explorer.scroll = app.explorer.scroll.min(n.saturating_sub(h.min(n)));
    let current = app.editor.doc().and_then(|d| d.path().map(|p| p.to_path_buf()));
    let icons = app.config.ui.icons;
    let rows: Vec<_> =
        app.tree.rows().iter().enumerate().skip(app.explorer.scroll).take(h).map(|(i, n)| (i, n.clone())).collect();
    for (row, (i, node)) in rows.into_iter().enumerate() {
        let y = body.y + row as u16;
        let is_sel = i == app.explorer.selected;
        let is_open = current.as_deref() == Some(node.path.as_path());
        let bg = if is_sel && focused {
            t.popup_sel
        } else if is_sel {
            t.cursorline
        } else {
            t.panel_bg
        };
        let fg = if node.ignored {
            t.dim
        } else if is_open {
            t.accent
        } else {
            t.fg
        };
        let style = Style::default().bg(bg).fg(fg);
        let style = if node.is_dir { style.add_modifier(Modifier::BOLD) } else { style };
        fill(f.buffer_mut(), Rect { x: r.x, y, width: content_w, height: 1 }, Style::default().bg(bg));
        let s = format!(
            " {}{}{}",
            "  ".repeat(node.depth),
            file_icon(&node.name, node.is_dir, node.expanded, icons),
            node.name
        );
        put_str(f.buffer_mut(), r.x, y, &s, content_w, style);
        app.hits.push(Rect { x: r.x, y, width: content_w, height: 1 }, Hit::ExplorerRow(i));
    }
    if sb_w > 0 {
        let sb_rect = Rect { x: r.x + r.width - 1, y: body.y, width: 1, height: body.height };
        let track = Style::default().fg(t.border).bg(t.panel_bg);
        let thumb = Style::default().fg(if focused { t.accent } else { t.gutter_active }).bg(t.panel_bg);
        draw_scrollbar(f.buffer_mut(), sb_rect, n, h, app.explorer.scroll, track, thumb);
        app.hits.push(sb_rect, Hit::ExplorerScrollbar { rect: sb_rect });
    }
    if n == 0 {
        put_str(
            f.buffer_mut(),
            r.x + 1,
            body.y,
            "(empty folder)",
            r.width.saturating_sub(1),
            Style::default().fg(t.dim).bg(t.panel_bg),
        );
    }
}

// ----------------------------------------------------------------------
// Status line and command line
// ----------------------------------------------------------------------

fn draw_status(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let bar = Style::default().bg(t.status_bg).fg(t.fg);
    fill(f.buffer_mut(), r, bar);
    let (mode, color) = if app.focus == Focus::Explorer {
        ("EXPLORER", t.accent)
    } else if app.focus == Focus::Search {
        ("SEARCH", t.accent)
    } else if app.focus == Focus::Panel {
        (if app.panel.tab == crate::panel::PanelTab::Terminal { "TERMINAL" } else { "PANEL" }, t.mode_edit)
    } else if app.docker.open {
        ("DOCKER", t.accent)
    } else if app.git.open {
        ("GIT", t.git_added)
    } else {
        let m = app.engine().mode_name();
        let c = match m {
            "INSERT" => t.mode_insert,
            "VISUAL" | "V-LINE" | "V-BLOCK" => t.mode_visual,
            "REPLACE" => t.mode_replace,
            "EDIT" => t.mode_edit,
            _ => t.mode_normal,
        };
        (m, c)
    };
    let dark = if matches!(t.bg, Color::Reset) { Color::Black } else { t.bg };
    let mut x = r.x;
    x = put_str(
        f.buffer_mut(),
        x,
        r.y,
        &format!(" {mode} "),
        r.width,
        Style::default().bg(color).fg(dark).add_modifier(Modifier::BOLD),
    );
    let im = format!(" {} ", app.mode.label());
    let mx = x;
    x = put_str(f.buffer_mut(), x, r.y, &im, r.width.saturating_sub(x - r.x), Style::default().bg(t.border).fg(t.fg));
    app.hits.push(Rect { x: mx, y: r.y, width: x - mx, height: 1 }, Hit::StatusMode);
    if let Some(reg) = app.engine().recording() {
        x = put_str(
            f.buffer_mut(),
            x,
            r.y,
            &format!(" ● REC @{reg} "),
            r.width.saturating_sub(x - r.x),
            Style::default().bg(t.status_bg).fg(t.error).add_modifier(Modifier::BOLD),
        );
    }
    // Branch and diagnostics, clickable.
    if let Some(b) = crate::git_ui::status_branch(app) {
        let bx = x + 1;
        x = put_str(
            f.buffer_mut(),
            bx,
            r.y,
            &b,
            r.width.saturating_sub(bx - r.x),
            Style::default().bg(t.status_bg).fg(t.fg),
        );
        app.hits.push(Rect { x: bx, y: r.y, width: x - bx, height: 1 }, Hit::StatusBranch);
    }
    let (ne, nw) = app.diag_counts();
    if ne + nw > 0 {
        let dx = x + 2;
        let mut xx = put_str(
            f.buffer_mut(),
            dx,
            r.y,
            &format!("● {ne}"),
            6,
            Style::default().bg(t.status_bg).fg(if ne > 0 { t.error } else { t.dim }),
        );
        xx = put_str(
            f.buffer_mut(),
            xx + 1,
            r.y,
            &format!("▲ {nw}"),
            6,
            Style::default().bg(t.status_bg).fg(if nw > 0 { t.warning } else { t.dim }),
        );
        app.hits.push(Rect { x: dx, y: r.y, width: xx - dx, height: 1 }, Hit::StatusDiagnostics);
        x = xx;
    }
    let mut right = Vec::new();
    if let Some(p) = &app.docker.profile {
        right.push(format!("⚙ {p}"));
    }
    if let Some(d) = app.db_status() {
        right.push(d);
    }
    if let Some(d) = app.debug_status() {
        right.push(d);
    }
    if let Some((name, p)) = app.lsp.progress.iter().next() {
        let p: String = p.chars().take(40).collect();
        right.push(format!("⟳ {name}: {p}"));
    }
    if app.git.open || app.docker.open {
        // Tool screens have no file of their own.
    } else if let (Some(v), Some(d)) = (app.editor.view(), app.editor.doc()) {
        let name = d.path().map(|p| ez_workspace::display_path(p, &app.root)).unwrap_or_else(|| "[No Name]".into());
        let flags = format!("{}{}", if d.is_modified() { " ●" } else { "" }, if d.readonly { " [RO]" } else { "" });
        put_str(f.buffer_mut(), x + 1, r.y, &format!("{name}{flags}"), r.width.saturating_sub(x - r.x + 1), bar);
        let _ = x;
        let rope = d.rope();
        let head = v.sel.primary().head.min(rope.len_chars());
        let line = rope.char_to_line(head);
        let col = head - rope.line_to_char(line) + 1;
        let pending = app.engine().pending_keys();
        if !pending.is_empty() {
            right.push(pending);
        }
        if v.sel.len() > 1 {
            right.push(format!("{} cursors", v.sel.len()));
        }
        right.push(format!("Ln {}, Col {}", line + 1, col));
        let indent = if app.config.editor.expand_tab {
            format!("Spaces: {}", app.config.editor.tab_width)
        } else {
            "Tabs".into()
        };
        right.push(indent);
        right.push("UTF-8".into());
        right.push(if d.crlf { "CRLF".into() } else { "LF".into() });
        let lang = d.language.as_deref().and_then(ez_syntax::language_info).map(|l| l.name).unwrap_or("Plain Text");
        let lsp_on = d.language.as_deref().is_some_and(|l| app.lsp.manager.as_ref().is_some_and(|m| m.supports(l)))
            && app.lsp.any_running();
        right.push(if lsp_on { format!("{lang} ✓") } else { lang.into() });
    }
    let rs = right.join("  ");
    let rw = rs.chars().count() as u16 + 1;
    if rw < r.width {
        put_str(f.buffer_mut(), r.x + r.width - rw, r.y, &rs, rw, Style::default().bg(t.status_bg).fg(t.gutter_active));
    }
}

fn draw_cmdline(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let base = Style::default().bg(t.bg).fg(t.fg);
    fill(f.buffer_mut(), r, base);
    if let Overlay::CommandLine(c) = &app.overlay {
        let prompt = c.kind.to_string();
        put_str(f.buffer_mut(), r.x, r.y, &prompt, 1, base.fg(t.accent).add_modifier(Modifier::BOLD));
        put_str(f.buffer_mut(), r.x + 1, r.y, &c.input.text, r.width.saturating_sub(1), base);
        let cx = r.x + 1 + c.input.text.chars().take(c.input.cursor).map(|ch| text::char_width(ch) as u16).sum::<u16>();
        f.set_cursor_position(Position { x: cx.min(r.x + r.width - 1), y: r.y });
        // Completion list above the command line.
        if !c.completions.is_empty() {
            let n = c.completions.len().min(10) as u16;
            let w = c.completions.iter().map(|s| s.len()).max().unwrap_or(0) as u16 + 4;
            let w = w.max(24).min(r.width);
            let top = r.y.saturating_sub(1 + n);
            for (i, name) in c.completions.iter().take(n as usize).enumerate() {
                let y = top + i as u16;
                let sel = c.comp_sel == Some(i);
                let style = Style::default().bg(if sel { t.popup_sel } else { t.popup_bg }).fg(if sel {
                    t.fg
                } else {
                    t.gutter_active
                });
                fill(f.buffer_mut(), Rect { x: r.x, y, width: w, height: 1 }, style);
                let desc = crate::commands::lookup(name.trim_start_matches(|ch: char| !ch.is_ascii_alphabetic()))
                    .map(|s| s.desc)
                    .unwrap_or("");
                put_str(f.buffer_mut(), r.x + 1, y, name, w - 1, style.add_modifier(Modifier::BOLD));
                let nx = r.x + 2 + name.len() as u16;
                if nx < r.x + r.width {
                    let dw = r.width.saturating_sub(nx - r.x + 1).min(60);
                    fill(
                        f.buffer_mut(),
                        Rect { x: r.x + w, y, width: dw.min(r.width.saturating_sub(w)), height: 1 },
                        style,
                    );
                    put_str(f.buffer_mut(), nx.max(r.x + 16), y, desc, dw, style.fg(t.dim));
                }
            }
        }
        return;
    }
    if let Some((m, kind, _)) = &app.message {
        let st = if *kind == MsgKind::Error { base.fg(t.error) } else { base.fg(t.fg) };
        put_str(f.buffer_mut(), r.x, r.y, m, r.width, st);
        return;
    }
    if app.editor.view().is_none() && app.focus == Focus::Editor {
        put_str(
            f.buffer_mut(),
            r.x,
            r.y,
            "F1 palette · Ctrl-P files · Alt-E explorer · F2 interaction mode · :help",
            r.width,
            base.fg(t.dim),
        );
    }
}

fn draw_completion(f: &mut Frame, app: &mut App) {
    let Some(comp) = &app.completion else { return };
    let Some((x, y)) = app.cursor_screen else { return };
    let t = app.theme.clone();
    let area = f.area();
    let n = comp.items.len().min(10) as u16;
    let label_w = comp.items.iter().map(|s| s.label.chars().count()).max().unwrap_or(0).min(50) as u16;
    let kind_w = comp.items.iter().map(|s| s.kind.chars().count()).max().unwrap_or(0).min(12) as u16;
    let w = (label_w + kind_w + 6).min(area.width);
    let prefix_w = comp.prefix.chars().count() as u16;
    let px = x.saturating_sub(prefix_w + 1).min(area.width.saturating_sub(w));
    let below = y + 1 + n <= area.height.saturating_sub(2);
    let top = if below { y + 1 } else { y.saturating_sub(n) };
    let items = comp.items.clone();
    let selected = comp.selected;
    // Scroll the window so the selection is visible.
    let first = selected.saturating_sub(n as usize - 1);
    for (row, (i, item)) in items.iter().enumerate().skip(first).take(n as usize).enumerate() {
        let yy = top + row as u16;
        let sel = i == selected;
        let style = Style::default().bg(if sel { t.popup_sel } else { t.popup_bg }).fg(t.fg);
        let rect = Rect { x: px, y: yy, width: w, height: 1 };
        fill(f.buffer_mut(), rect, style);
        let (icon, col) = completion_icon(&item.kind, &t);
        put_str(f.buffer_mut(), px + 1, yy, icon, 1, style.fg(col));
        put_str(
            f.buffer_mut(),
            px + 3,
            yy,
            &item.label,
            label_w.min(w.saturating_sub(3)),
            if sel { style.add_modifier(Modifier::BOLD) } else { style },
        );
        let kx = px + w - kind_w - 1;
        if kx > px + 3 {
            put_str(f.buffer_mut(), kx, yy, &item.kind, kind_w, style.fg(t.dim));
        }
        app.hits.push(rect, Hit::CompletionItem(i));
    }
    // Detail of the selected LSP item beside the list.
    if let Some(item) = items.get(selected)
        && let Some(detail) = &item.detail
    {
        let dx = px + w + 1;
        let dw = area.width.saturating_sub(dx).min(60);
        let sel_row = top + (selected - first) as u16;
        if dw > 10 {
            let s = format!(" {} ", detail.lines().next().unwrap_or(""));
            let sw = (s.chars().count() as u16).min(dw);
            put_str(f.buffer_mut(), dx, sel_row, &s, sw, Style::default().bg(t.popup_bg).fg(t.dim));
        }
    }
}

fn completion_icon(kind: &str, t: &crate::theme::Theme) -> (&'static str, Color) {
    match kind {
        "Method" | "Function" | "Constructor" => ("ƒ", t.mode_visual),
        "Field" | "Property" => ("◆", t.info),
        "Variable" | "Value" | "Constant" => ("𝑥", t.accent),
        "Class" | "Struct" | "Interface" | "Enum" => ("◇", t.warning),
        "Module" | "Folder" | "File" => ("□", t.git_modified),
        "Keyword" | "Snippet" => ("⌘", t.dim),
        "word" => ("≡", t.dim),
        _ => ("•", t.dim),
    }
}

/// Signature help above the cursor while typing call arguments.
fn draw_signature(f: &mut Frame, app: &mut App) {
    let Some(sig) = app.lsp.signature.clone() else { return };
    let Some((x, y)) = app.cursor_screen else { return };
    if app.completion.is_some() && y > 0 {
        // Completion is shown below; signature stays above.
    }
    let t = app.theme.clone();
    let area = f.area();
    let w = (sig.label.chars().count() as u16 + 2).min(area.width);
    let yy = if y > 0 { y - 1 } else { y + 1 };
    let px = x.saturating_sub(2).min(area.width.saturating_sub(w));
    let base = Style::default().bg(t.popup_bg).fg(t.fg);
    fill(f.buffer_mut(), Rect { x: px, y: yy, width: w, height: 1 }, base);
    let (a, b) = sig.active_parameter.map(|(a, b)| (a as usize, b as usize)).unwrap_or((usize::MAX, usize::MAX));
    for (i, ch) in sig.label.chars().enumerate() {
        let cx = px + 1 + i as u16;
        if cx >= px + w - 1 {
            break;
        }
        let st =
            if i >= a && i < b { base.fg(t.accent).add_modifier(Modifier::BOLD | Modifier::UNDERLINED) } else { base };
        if let Some(c) = f.buffer_mut().cell_mut((cx, yy)) {
            c.set_char(ch);
            c.set_style(st);
        }
    }
}

// ----------------------------------------------------------------------
// Overlays
// ----------------------------------------------------------------------

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 3, width: w, height: h }
}

pub fn block<'a>(title: &'a str, t: &crate::theme::Theme) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.accent).bg(t.popup_bg))
        .style(Style::default().bg(t.popup_bg).fg(t.fg))
        .title(TSpan::styled(format!(" {title} "), Style::default().fg(t.accent).add_modifier(Modifier::BOLD)))
}

fn draw_overlay(f: &mut Frame, app: &mut App, area: Rect) {
    let t = app.theme.clone();
    match &mut app.overlay {
        Overlay::None | Overlay::CommandLine(_) => {}
        Overlay::Wizard(w) => crate::template_ui::draw_wizard(f, w, area, &t, &mut app.hits),
        Overlay::Picker(p) => {
            let rect = centered(area, 96, 26);
            draw_picker(f, p, rect, &t, &mut app.hits);
        }
        Overlay::Prompt(p) => {
            let w = (p.title.chars().count() as u16 + 6).max(60);
            let rect = centered(area, w, 3);
            f.render_widget(Clear, rect);
            f.render_widget(block(&p.title, &t), rect);
            let inner = Rect { x: rect.x + 2, y: rect.y + 1, width: rect.width.saturating_sub(4), height: 1 };
            let masked;
            let shown = if matches!(
                p.action,
                crate::ui::PromptAction::DbPassword(_)
                    | crate::ui::PromptAction::Git(crate::git_ui::GitPrompt::HttpsPass(_))
            ) {
                masked = "•".repeat(p.input.len());
                &masked
            } else {
                &p.input.text
            };
            put_str(f.buffer_mut(), inner.x, inner.y, shown, inner.width, Style::default().bg(t.popup_bg).fg(t.fg));
            let cx = inner.x + p.input.text.chars().take(p.input.cursor).count() as u16;
            f.set_cursor_position(Position { x: cx.min(inner.x + inner.width), y: inner.y });
            app.hits.push(rect, Hit::Overlay);
        }
        Overlay::Confirm(c) => {
            let buttons_w: u16 = c.buttons.iter().map(|(l, _)| l.chars().count() as u16 + 4).sum::<u16>() + 4;
            let w = (c.message.chars().count() as u16 + 6).max(buttons_w).clamp(40, 100);
            let lines = (c.message.chars().count() as u16 / (w - 4)) + 1;
            let rect = centered(area, w, lines + 4);
            f.render_widget(Clear, rect);
            f.render_widget(block(&c.title, &t), rect);
            let msg_rect = Rect { x: rect.x + 2, y: rect.y + 1, width: rect.width - 4, height: lines };
            f.render_widget(
                Paragraph::new(c.message.as_str())
                    .wrap(Wrap { trim: true })
                    .style(Style::default().bg(t.popup_bg).fg(t.fg)),
                msg_rect,
            );
            let y = rect.y + rect.height - 2;
            let mut x = rect.x + 2;
            let mut pushes = Vec::new();
            for (i, (label, _)) in c.buttons.iter().enumerate() {
                let s = format!(" {label} ");
                let style = if i == c.selected {
                    Style::default()
                        .bg(t.accent)
                        .fg(if matches!(t.bg, Color::Reset) { Color::Black } else { t.bg })
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().bg(t.border).fg(t.fg)
                };
                let start = x;
                x = put_str(f.buffer_mut(), x, y, &s, rect.width.saturating_sub(x - rect.x + 1), style);
                pushes.push((Rect { x: start, y, width: x - start, height: 1 }, Hit::ConfirmButton(i)));
                x += 2;
            }
            app.hits.push(rect, Hit::Overlay);
            for (r, h) in pushes {
                app.hits.push(r, h);
            }
        }
        Overlay::Info(info) => {
            let content_w = info.lines.iter().map(|l| l.chars().count()).max().unwrap_or(10) as u16;
            let w = (content_w + 4).clamp(24, 100).min(area.width.saturating_sub(2));
            let h = (info.lines.len() as u16 + 2).clamp(3, 20).min(area.height.saturating_sub(2));
            let rect = match (info.at_cursor, app.cursor_screen) {
                (true, Some((cx, cy))) => {
                    let below = cy + 1 + h <= area.height.saturating_sub(2);
                    let y = if below { cy + 1 } else { cy.saturating_sub(h) };
                    Rect { x: cx.min(area.width.saturating_sub(w)), y, width: w, height: h }
                }
                _ => centered(area, w, h),
            };
            f.render_widget(Clear, rect);
            let more = info.lines.len() > (h - 2) as usize;
            let title = if more {
                format!("{} ({}/{})", info.title, info.scroll + 1, info.lines.len())
            } else {
                info.title.clone()
            };
            f.render_widget(block(&title, &t), rect);
            app.hits.push(rect, Hit::Overlay);
            let inner_w = rect.width.saturating_sub(4);
            let mut in_code = false;
            for (i, line) in info.lines.iter().skip(info.scroll).take((h - 2) as usize).enumerate() {
                let yy = rect.y + 1 + i as u16;
                let st = if line.starts_with('#') {
                    Style::default().bg(t.popup_bg).fg(t.accent).add_modifier(Modifier::BOLD)
                } else if line.starts_with("    ") || in_code {
                    Style::default().bg(t.popup_bg).fg(t.info)
                } else {
                    Style::default().bg(t.popup_bg).fg(t.fg)
                };
                in_code = false;
                put_str(f.buffer_mut(), rect.x + 2, yy, line, inner_w, st);
            }
        }
        Overlay::Menu(m) => {
            let w =
                m.items.iter().map(|(l, h, _)| l.chars().count() + h.chars().count() + 6).max().unwrap_or(10) as u16;
            let h = m.items.len() as u16 + 2;
            let x = m.x.min(area.width.saturating_sub(w));
            let y = m.y.min(area.height.saturating_sub(h));
            let rect = Rect { x, y, width: w.min(area.width), height: h.min(area.height) };
            f.render_widget(Clear, rect);
            f.render_widget(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(t.border).bg(t.popup_bg))
                    .style(Style::default().bg(t.popup_bg)),
                rect,
            );
            app.hits.push(rect, Hit::Overlay);
            for (i, (label, hint, _)) in m.items.iter().enumerate() {
                let yy = rect.y + 1 + i as u16;
                if yy >= rect.y + rect.height - 1 {
                    break;
                }
                let sel = i == m.selected;
                let style = Style::default().bg(if sel { t.popup_sel } else { t.popup_bg }).fg(t.fg);
                let row = Rect { x: rect.x + 1, y: yy, width: rect.width - 2, height: 1 };
                fill(f.buffer_mut(), row, style);
                put_str(f.buffer_mut(), row.x + 1, yy, label, row.width, style);
                let hw = hint.chars().count() as u16;
                put_str(f.buffer_mut(), row.x + row.width - hw - 1, yy, hint, hw, style.fg(t.dim));
                app.hits.push(row, Hit::MenuItem(i));
            }
        }
    }
}

fn draw_picker(f: &mut Frame, p: &mut Picker, rect: Rect, t: &crate::theme::Theme, hits: &mut crate::app::HitMap) {
    f.render_widget(Clear, rect);
    f.render_widget(block(&p.title, t), rect);
    hits.push(rect, Hit::Overlay);
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    let base = Style::default().bg(t.popup_bg).fg(t.fg);
    put_str(f.buffer_mut(), inner.x + 1, inner.y, "❯", 1, base.fg(t.accent).add_modifier(Modifier::BOLD));
    put_str(f.buffer_mut(), inner.x + 3, inner.y, &p.input.text, inner.width.saturating_sub(4), base);
    let cx = inner.x + 3 + p.input.text.chars().take(p.input.cursor).count() as u16;
    f.set_cursor_position(Position { x: cx.min(inner.x + inner.width - 1), y: inner.y });
    let count = format!("{}/{}", p.filtered.len(), p.items.len());
    let cw = count.len() as u16;
    put_str(f.buffer_mut(), inner.x + inner.width - cw - 1, inner.y, &count, cw, base.fg(t.dim));
    let sep_y = inner.y + 1;
    put_str(f.buffer_mut(), inner.x, sep_y, &"─".repeat(inner.width as usize), inner.width, base.fg(t.border));
    let list_h = inner.height.saturating_sub(3) as usize;
    let sb_w = u16::from(p.filtered.len() > list_h && inner.width > 6 && list_h > 0);
    let list_w = inner.width.saturating_sub(sb_w);
    if p.selected < p.scroll {
        p.scroll = p.selected;
    } else if p.selected >= p.scroll + list_h {
        p.scroll = p.selected + 1 - list_h;
    }
    for (row, (i, m)) in p.filtered.iter().enumerate().skip(p.scroll).take(list_h).enumerate() {
        let y = sep_y + 1 + row as u16;
        let item = &p.items[m.index];
        let sel = i == p.selected;
        let style = if sel { base.bg(t.popup_sel) } else { base };
        let row_rect = Rect { x: inner.x, y, width: list_w, height: 1 };
        fill(f.buffer_mut(), row_rect, style);
        if sel {
            put_str(f.buffer_mut(), inner.x, y, "▌", 1, style.fg(t.accent));
        }
        let mut x = inner.x + 2;
        for (ci, ch) in item.label.chars().enumerate() {
            if x >= inner.x + list_w {
                break;
            }
            let hl = m.positions.binary_search(&(ci as u32)).is_ok();
            let st = if hl { style.fg(t.accent).add_modifier(Modifier::BOLD) } else { style };
            if let Some(c) = f.buffer_mut().cell_mut((x, y)) {
                c.set_char(ch);
                c.set_style(st);
            }
            x += 1;
        }
        if !item.detail.is_empty() && x + 3 < inner.x + list_w {
            put_str(f.buffer_mut(), x + 2, y, &item.detail, inner.x + list_w - x - 2, style.fg(t.dim));
        }
        hits.push(row_rect, Hit::PickerItem(i));
    }
    if sb_w > 0 {
        let sb_rect = Rect { x: inner.x + inner.width - 1, y: sep_y + 1, width: 1, height: list_h as u16 };
        let track = Style::default().fg(t.border).bg(t.popup_bg);
        let thumb = Style::default().fg(t.accent).bg(t.popup_bg);
        draw_scrollbar(f.buffer_mut(), sb_rect, p.filtered.len(), list_h, p.scroll, track, thumb);
        hits.push(sb_rect, Hit::PickerScrollbar { rect: sb_rect });
    }
    let footer_y = inner.y + inner.height - 1;
    let (hint, toggle_label) = match &p.finder {
        Some(crate::ui::FinderMode::Workspace) => {
            ("↑↓ select · Enter open · Ctrl-V split · Ctrl-B browse · Esc close", Some(" Browse folders "))
        }
        Some(crate::ui::FinderMode::Browse(_)) => {
            ("↑↓ select · Enter open/dir · Backspace up · Ctrl-B workspace · Esc close", Some(" Workspace files "))
        }
        None => ("↑↓ select · Enter open · Ctrl-V open in split · Esc close", None),
    };
    let toggle_w = toggle_label.map_or(0, |s| s.chars().count() as u16 + 1);
    let hint_w = inner.width.saturating_sub(1 + toggle_w);
    let footer = Line::from(vec![TSpan::styled(hint, base.fg(t.dim))]);
    f.buffer_mut().set_line(inner.x + 1, footer_y, &footer, hint_w);
    if let Some(label) = toggle_label
        && inner.width > toggle_w + 4
    {
        let lw = label.chars().count() as u16;
        let lx = inner.x + inner.width - lw - 1;
        put_str(f.buffer_mut(), lx, footer_y, label, lw, Style::default().bg(t.border).fg(t.accent));
        hits.push(Rect { x: lx, y: footer_y, width: lw, height: 1 }, Hit::PickerToggleMode);
    }
}

/// Cursor shape for the current state.
pub fn cursor_style(app: &App) -> CursorStyle {
    match &app.overlay {
        Overlay::CommandLine(_) | Overlay::Picker(_) | Overlay::Prompt(_) => CursorStyle::Bar,
        _ if app.focus == Focus::Explorer => CursorStyle::Block,
        _ if app.focus == Focus::Search => CursorStyle::Bar,
        _ if app.focus == Focus::Panel => CursorStyle::Block,
        _ if app.git.open || app.docker.open => CursorStyle::Bar,
        _ => app.engine().cursor_style(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sp(start: usize, end: usize, highlight: usize) -> Span {
        Span { start, end, highlight }
    }

    #[test]
    fn semantic_tokens_override_syntax_spans() {
        let base = vec![sp(0, 10, 1), sp(12, 14, 2)];
        let top = [sp(2, 4, 7), sp(3, 5, 8), sp(12, 14, 9)];
        assert_eq!(overlay_spans(base, &top), [sp(0, 2, 1), sp(2, 4, 7), sp(4, 5, 8), sp(5, 10, 1), sp(12, 14, 9)]);
    }

    #[test]
    fn scrollbar_thumb_bounds() {
        assert_eq!(scrollbar_thumb(20, 10, 20, 0), None);
        assert_eq!(scrollbar_thumb(0, 100, 20, 0), None);
        let (top0, len0) = scrollbar_thumb(20, 100, 20, 0).unwrap();
        assert_eq!(top0, 0);
        assert_eq!(len0, 4);
        let (top_end, len_end) = scrollbar_thumb(20, 100, 20, 80).unwrap();
        assert_eq!(top_end + len_end, 20);
    }
}
