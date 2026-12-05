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

use crate::app::{App, Focus, Hit, MsgKind, WelcomeAction};
use crate::editor::{Dir, PaneId};
use crate::ui::{Overlay, Picker};

fn put_str(buf: &mut Buffer, x: u16, y: u16, s: &str, max_w: u16, style: Style) -> u16 {
    if max_w == 0 {
        return x;
    }
    let (nx, _) = buf.set_stringn(x, y, s, max_w as usize, style);
    nx
}

fn fill(buf: &mut Buffer, r: Rect, style: Style) {
    for y in r.y..r.y + r.height {
        for x in r.x..r.x + r.width {
            if let Some(c) = buf.cell_mut((x, y)) {
                c.set_symbol(" ");
                c.set_style(style);
            }
        }
    }
}

/// Files larger than this are re-highlighted only after typing pauses.
const DEFER_HIGHLIGHT_BYTES: usize = 128 * 1024;
const HIGHLIGHT_IDLE: std::time::Duration = std::time::Duration::from_millis(150);

fn visible_spans(syntax: &mut SyntaxEngine, doc: &Document, start: usize, end: usize, idle: bool) -> Vec<Span> {
    let Some(lang) = doc.language.as_deref() else { return Vec::new() };
    let allow = idle || doc.rope().len_bytes() < DEFER_HIGHLIGHT_BYTES;
    let all = syntax.highlights(doc.id.0, doc.version(), lang, doc.rope(), allow);
    let s = all.partition_point(|sp| sp.end <= start);
    all[s..].iter().take_while(|sp| sp.start < end).copied().collect()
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
    let main = Rect { height: area.height - 2, ..area };

    // Explorer sidebar.
    let mut editor_area = main;
    if app.explorer.visible {
        let w = app.explorer.width.min(main.width / 2).max(12);
        let side = Rect { width: w, ..main };
        draw_explorer(f, app, side);
        let border = Rect { x: main.x + w, width: 1, ..main };
        let bstyle = Style::default().fg(app.theme.border).bg(app.theme.panel_bg);
        for y in border.y..border.y + border.height {
            put_str(f.buffer_mut(), border.x, y, "│", 1, bstyle);
        }
        app.hits.push(border, Hit::SidebarBorder);
        editor_area = Rect { x: main.x + w + 1, width: main.width.saturating_sub(w + 1), ..main };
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
    draw_overlay(f, app, area);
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
    let widths: Vec<u16> = labels.iter().map(|(l, _)| l.chars().count() as u16 + 2).collect();
    // Scroll the bar so the active tab is visible.
    let mut start = 0;
    while start < pane.active {
        let w: u16 = widths[start..=pane.active].iter().sum();
        if w <= r.width {
            break;
        }
        start += 1;
    }
    let mut x = r.x;
    let mut pushes = Vec::new();
    for (i, (label, _dirty)) in labels.iter().enumerate().skip(start) {
        if x >= r.x + r.width {
            break;
        }
        let active = i == pane.active;
        let style = if active {
            let s = Style::default().bg(t.tab_active_bg).fg(if focused { t.fg } else { t.gutter_active });
            if focused { s.add_modifier(Modifier::BOLD) } else { s }
        } else {
            bar
        };
        let remaining = r.x + r.width - x;
        let start_x = x;
        if active && focused {
            put_str(f.buffer_mut(), x, r.y, "▎", 1, Style::default().fg(t.accent).bg(t.tab_active_bg));
            x += 1;
        }
        x = put_str(f.buffer_mut(), x, r.y, label, remaining.saturating_sub(x - start_x), style);
        let close_x = x;
        if x < r.x + r.width {
            x = put_str(f.buffer_mut(), x, r.y, "×", 1, style.fg(t.dim));
        }
        if x < r.x + r.width {
            x = put_str(f.buffer_mut(), x, r.y, " ", 1, style);
        }
        pushes.push((Rect { x: start_x, y: r.y, width: close_x - start_x, height: 1 }, Hit::Tab { pane: id, idx: i }));
        pushes.push((Rect { x: close_x, y: r.y, width: 1, height: 1 }, Hit::TabClose { pane: id, idx: i }));
    }
    for (rect, h) in pushes {
        app.hits.push(rect, h);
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
    let first_line = view.scroll_line.min(last);
    let end_line = (first_line + h).min(last + 1);
    let start_char = text::line_start(&rope, first_line);
    let end_char = if end_line > last { rope.len_chars() } else { text::line_start(&rope, end_line) };
    let idle = app.last_input.elapsed() >= HIGHLIGHT_IDLE;
    let spans = visible_spans(&mut app.syntax, doc, start_char, end_char, idle);
    if app.syntax.is_stale(doc.id.0, doc.version()) {
        app.highlight_pending = true;
    }
    let matches = if app.search.highlight {
        app.search.regex().map(|re| ez_core::search::matches_in(&rope, &re, start_char, end_char)).unwrap_or_default()
    } else {
        Vec::new()
    };
    let t = &app.theme;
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
    let text_w = r.width.saturating_sub(gutter) as usize;
    let ln_mode = app.config.editor.line_numbers;
    let cursorline = app.config.editor.cursorline && focused;
    let buf = f.buffer_mut();
    let mut span_i = 0;
    let mut match_i = 0;

    for row in 0..h {
        let y = r.y + row as u16;
        let line = first_line + row;
        let is_cur = line == cur_line;
        let line_bg = if cursorline && is_cur && kind == SelectionKind::CursorOnly { t.cursorline } else { t.bg };
        let base = Style::default().fg(t.fg).bg(line_bg);
        fill(buf, Rect { x: r.x, y, width: r.width, height: 1 }, Style::default().bg(t.bg));
        fill(buf, Rect { x: text_x, y, width: text_w as u16, height: 1 }, base);
        if line > last {
            put_str(buf, r.x, y, "~", 1, Style::default().fg(t.gutter).bg(t.bg));
            continue;
        }
        // Gutter.
        if ln_mode != LineNumbers::Off {
            let num = match ln_mode {
                LineNumbers::Absolute => line + 1,
                LineNumbers::Relative => line.abs_diff(cur_line),
                LineNumbers::Hybrid if is_cur => line + 1,
                LineNumbers::Hybrid => line.abs_diff(cur_line),
                LineNumbers::Off => 0,
            };
            let s = format!("{:>w$} ", num, w = gutter as usize - 2);
            let gs = Style::default().fg(if is_cur { t.gutter_active } else { t.gutter }).bg(t.bg);
            put_str(buf, r.x, y, &s, gutter, gs);
        }
        // Text.
        let ls = text::line_start(&rope, line);
        let len = text::line_len(&rope, line);
        let line_selected_bg = kind == SelectionKind::Lines && selected(ls, line);
        if line_selected_bg {
            fill(buf, Rect { x: text_x, y, width: text_w as u16, height: 1 }, base.bg(t.selection));
        }
        let mut col = 0usize;
        for (i, ch) in rope.slice(ls..ls + len).chars().enumerate() {
            let pos = ls + i;
            let w = if ch == '\t' { tw - (col % tw) } else { text::char_width(ch).max(1) };
            if col + w <= view.scroll_col {
                col += w;
                continue;
            }
            if col >= view.scroll_col + text_w {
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
            if selected(pos, line) {
                style = style.bg(t.selection);
            }
            if secondary.contains(&pos) {
                style = style.add_modifier(Modifier::REVERSED);
            }
            if !focused && pos == primary.head {
                style = style.bg(t.gutter);
            }
            let x = text_x + (col.saturating_sub(view.scroll_col)) as u16;
            let visible_w = w.min(view.scroll_col + text_w - col.max(view.scroll_col));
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
        // End-of-line cell: selected newline or a secondary cursor at EOL.
        let eol = ls + len;
        let eol_col = text::visual_col(&rope, eol, tw);
        if eol_col >= view.scroll_col && eol_col < view.scroll_col + text_w {
            let x = text_x + (eol_col - view.scroll_col) as u16;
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
    }

    // Terminal cursor for the focused pane.
    if focused && app.overlay.is_none() {
        let head = primary.head.min(rope.len_chars());
        let line = rope.char_to_line(head);
        if line >= first_line && line < first_line + h {
            let col = text::visual_col(&rope, head, tw);
            if col >= view.scroll_col && col < view.scroll_col + text_w {
                let x = text_x + (col - view.scroll_col) as u16;
                let y = r.y + (line - first_line) as u16;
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
    let title = app.root.file_name().map(|n| n.to_string_lossy().to_uppercase()).unwrap_or_else(|| "/".into());
    let head_style =
        Style::default().bg(t.panel_bg).fg(if focused { t.accent } else { t.dim }).add_modifier(Modifier::BOLD);
    put_str(f.buffer_mut(), r.x + 1, r.y, &format!("EXPLORER: {title}"), r.width.saturating_sub(1), head_style);
    let body = Rect { y: r.y + 1, height: r.height.saturating_sub(1), ..r };
    let h = body.height as usize;
    app.explorer.height = h;
    let n = app.tree.rows().len();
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
        fill(f.buffer_mut(), Rect { x: r.x, y, width: r.width, height: 1 }, Style::default().bg(bg));
        let s = format!(
            " {}{}{}",
            "  ".repeat(node.depth),
            file_icon(&node.name, node.is_dir, node.expanded, icons),
            node.name
        );
        put_str(f.buffer_mut(), r.x, y, &s, r.width, style);
        app.hits.push(Rect { x: r.x, y, width: r.width, height: 1 }, Hit::ExplorerRow(i));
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
    } else {
        let m = app.engine().mode_name();
        let c = match m {
            "INSERT" => t.mode_insert,
            "VISUAL" | "V-LINE" => t.mode_visual,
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
    let mut right = Vec::new();
    if let (Some(v), Some(d)) = (app.editor.view(), app.editor.doc()) {
        let name = d.path().map(|p| ez_workspace::display_path(p, &app.root)).unwrap_or_else(|| "[No Name]".into());
        let flags = format!("{}{}", if d.is_modified() { " ●" } else { "" }, if d.readonly { " [RO]" } else { "" });
        put_str(f.buffer_mut(), x + 1, r.y, &format!("{name}{flags}"), r.width.saturating_sub(x - r.x + 1), bar);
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
        right.push(lang.into());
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
    let w = comp.items.iter().map(|s| s.chars().count()).max().unwrap_or(0) as u16 + 4;
    let w = w.min(area.width);
    let prefix_w = comp.prefix.chars().count() as u16;
    let px = x.saturating_sub(prefix_w + 1).min(area.width.saturating_sub(w));
    let below = y + 1 + n <= area.height.saturating_sub(2);
    let top = if below { y + 1 } else { y.saturating_sub(n) };
    let items = comp.items.clone();
    let selected = comp.selected;
    for (i, item) in items.iter().take(n as usize).enumerate() {
        let yy = top + i as u16;
        let sel = i == selected;
        let style = Style::default().bg(if sel { t.popup_sel } else { t.popup_bg }).fg(t.fg);
        let rect = Rect { x: px, y: yy, width: w, height: 1 };
        fill(f.buffer_mut(), rect, style);
        put_str(f.buffer_mut(), px + 1, yy, "≡", 1, style.fg(t.dim));
        put_str(
            f.buffer_mut(),
            px + 3,
            yy,
            item,
            w.saturating_sub(3),
            if sel { style.add_modifier(Modifier::BOLD) } else { style },
        );
        app.hits.push(rect, Hit::CompletionItem(i));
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

fn block<'a>(title: &'a str, t: &crate::theme::Theme) -> Block<'a> {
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
            put_str(
                f.buffer_mut(),
                inner.x,
                inner.y,
                &p.input.text,
                inner.width,
                Style::default().bg(t.popup_bg).fg(t.fg),
            );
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
        let row_rect = Rect { x: inner.x, y, width: inner.width, height: 1 };
        fill(f.buffer_mut(), row_rect, style);
        if sel {
            put_str(f.buffer_mut(), inner.x, y, "▌", 1, style.fg(t.accent));
        }
        let mut x = inner.x + 2;
        for (ci, ch) in item.label.chars().enumerate() {
            if x >= inner.x + inner.width {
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
        if !item.detail.is_empty() && x + 3 < inner.x + inner.width {
            put_str(f.buffer_mut(), x + 2, y, &item.detail, inner.x + inner.width - x - 2, style.fg(t.dim));
        }
        hits.push(row_rect, Hit::PickerItem(i));
    }
    let footer_y = inner.y + inner.height - 1;
    let footer =
        Line::from(vec![TSpan::styled("↑↓ select · Enter open · Ctrl-V open in split · Esc close", base.fg(t.dim))]);
    f.buffer_mut().set_line(inner.x + 1, footer_y, &footer, inner.width.saturating_sub(1));
}

/// Cursor shape for the current state.
pub fn cursor_style(app: &App) -> CursorStyle {
    match &app.overlay {
        Overlay::CommandLine(_) | Overlay::Picker(_) | Overlay::Prompt(_) => CursorStyle::Bar,
        _ if app.focus == Focus::Explorer => CursorStyle::Block,
        _ => app.engine().cursor_style(),
    }
}
