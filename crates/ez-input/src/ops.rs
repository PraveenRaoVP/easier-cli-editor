//! Editing operations shared by every engine (and by the mouse handler).

use ez_core::regex::Regex;
use ez_core::search;
use ez_core::text;
use ez_core::{Change, Document, Range, Registers, Selection, Transaction};

#[derive(Debug, Clone, Copy)]
pub struct EditSettings {
    pub tab_width: usize,
    pub expand_tab: bool,
    pub auto_indent: bool,
    /// Line-comment token of the document's language (`//`, `#`), used by
    /// comment toggling. `None` when the language has no line comments.
    pub line_comment: Option<&'static str>,
}

impl Default for EditSettings {
    fn default() -> Self {
        EditSettings { tab_width: 4, expand_tab: true, auto_indent: true, line_comment: None }
    }
}

/// What part of the document the view shows (for `H`, `M`, `L`, `Ctrl-d`).
#[derive(Debug, Clone, Copy)]
pub struct ViewInfo {
    pub top: usize,
    pub height: usize,
}

impl Default for ViewInfo {
    fn default() -> Self {
        ViewInfo { top: 0, height: 40 }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SearchState {
    pub pattern: Option<String>,
    pub forward: bool,
    /// Whether matches should be highlighted (cleared by `:noh`).
    pub highlight: bool,
}

impl SearchState {
    pub fn regex(&self) -> Option<Regex> {
        self.pattern.as_deref().and_then(search::build_regex)
    }
    pub fn set(&mut self, pattern: &str, forward: bool) {
        self.pattern = Some(pattern.to_string());
        self.forward = forward;
        self.highlight = true;
    }
}

/// Everything an engine may touch while handling a key.
pub struct EditCtx<'a> {
    pub doc: &'a mut Document,
    pub sel: &'a mut Selection,
    pub registers: &'a mut Registers,
    pub search: &'a mut SearchState,
    /// Desired visual column for vertical movement of the primary cursor.
    pub sticky_col: &'a mut Option<usize>,
    pub view: ViewInfo,
    pub settings: EditSettings,
}

impl EditCtx<'_> {
    pub fn indent_unit(&self) -> String {
        if self.settings.expand_tab { " ".repeat(self.settings.tab_width) } else { "\t".to_string() }
    }

    /// Apply a transaction and replace the selection with its mapping.
    pub fn apply(&mut self, tx: Transaction) {
        let after = self.doc.apply(tx, self.sel);
        *self.sel = after;
    }

    /// Apply changes where each change carries the cursor offset (in chars
    /// from the start of its inserted text) that the resulting cursor
    /// should take. One cursor per change.
    pub fn apply_with_cursors(&mut self, items: Vec<(Change, usize)>) {
        if items.is_empty() {
            return;
        }
        let mut items = items;
        items.sort_by_key(|(c, _)| (c.start, c.end));
        let mut delta: isize = 0;
        let mut cursors = Vec::with_capacity(items.len());
        let mut changes = Vec::with_capacity(items.len());
        let mut last_end = 0usize;
        for (c, off) in items {
            if c.start < last_end {
                continue; // overlapping cursors: skip duplicates
            }
            last_end = c.end.max(c.start);
            let new_start = (c.start as isize + delta) as usize;
            let ins = c.text.chars().count();
            cursors.push(Range::point(new_start + off.min(ins)));
            delta += ins as isize - (c.end - c.start) as isize;
            changes.push(c);
        }
        let primary = self.sel.primary_index().min(cursors.len() - 1);
        let tx = Transaction::from_changes(changes);
        let before = self.sel.clone();
        let after = Selection::new(cursors, primary);
        *self.sel = self.doc.apply_with_selection(tx, &before, after);
    }

    pub fn len(&self) -> usize {
        self.doc.len_chars()
    }

    pub fn is_empty(&self) -> bool {
        self.doc.len_chars() == 0
    }
}

/// Replace every selection (or insert at every cursor) with `text`,
/// leaving cursors after the inserted text.
pub fn insert_text(ctx: &mut EditCtx, text: &str) {
    let n = text.chars().count();
    let items = ctx.sel.ranges().iter().map(|r| (Change::replace(r.from(), r.to(), text), n)).collect();
    ctx.apply_with_cursors(items);
}

/// Insert a newline at every cursor, carrying indentation forward and
/// splitting bracket pairs onto separate lines.
pub fn newline(ctx: &mut EditCtx) {
    let unit = ctx.indent_unit();
    let rope = ctx.doc.rope().clone();
    let python = ctx.doc.language.as_deref() == Some("python");
    let items = ctx
        .sel
        .ranges()
        .iter()
        .map(|r| {
            let pos = r.from();
            let line = rope.char_to_line(pos);
            let ls = text::line_start(&rope, line);
            let mut indent = if ctx.settings.auto_indent { text::indent_of(&rope, line) } else { String::new() };
            // Cursor inside the leading whitespace: keep only what is left of it.
            if pos - ls < indent.chars().count() {
                indent = indent.chars().take(pos - ls).collect();
            }
            let before = rope.slice(ls..pos).to_string();
            let prev = before.trim_end().chars().last();
            let next = text::char_at(&rope, r.to());
            let opens = matches!(prev, Some('{') | Some('(') | Some('[')) || (python && prev == Some(':'));
            let closes =
                matches!((prev, next), (Some('{'), Some('}')) | (Some('('), Some(')')) | (Some('['), Some(']')));
            if ctx.settings.auto_indent && opens {
                let inner = format!("\n{indent}{unit}");
                let off = inner.chars().count();
                let text = if closes { format!("{inner}\n{indent}") } else { inner };
                (Change::replace(pos, r.to(), text), off)
            } else {
                let t = format!("\n{indent}");
                let off = t.chars().count();
                (Change::replace(pos, r.to(), t), off)
            }
        })
        .collect();
    ctx.apply_with_cursors(items);
}

/// Backspace at every cursor. Deletes selections when present; in leading
/// space-indentation deletes back to the previous indent stop.
pub fn backspace(ctx: &mut EditCtx) {
    let rope = ctx.doc.rope().clone();
    let tw = ctx.settings.tab_width.max(1);
    let items = ctx
        .sel
        .ranges()
        .iter()
        .filter_map(|r| {
            if !r.is_empty() {
                return Some((Change::delete(r.from(), r.to()), 0));
            }
            let pos = r.head;
            if pos == 0 {
                return None;
            }
            let line = rope.char_to_line(pos);
            let ls = text::line_start(&rope, line);
            let before = rope.slice(ls..pos).to_string();
            if pos > ls && ctx.settings.expand_tab && !before.is_empty() && before.chars().all(|c| c == ' ') {
                let col = before.chars().count();
                let remove = match col % tw {
                    0 => tw,
                    m => m,
                }
                .min(col);
                return Some((Change::delete(pos - remove, pos), 0));
            }
            Some((Change::delete(pos - 1, pos), 0))
        })
        .collect::<Vec<_>>();
    ctx.apply_with_cursors(items);
}

pub fn delete_forward(ctx: &mut EditCtx) {
    let len = ctx.len();
    let items = ctx
        .sel
        .ranges()
        .iter()
        .filter_map(|r| {
            if !r.is_empty() {
                Some((Change::delete(r.from(), r.to()), 0))
            } else if r.head < len {
                Some((Change::delete(r.head, r.head + 1), 0))
            } else {
                None
            }
        })
        .collect();
    ctx.apply_with_cursors(items);
}

/// Insert-mode `Ctrl-w`: delete the word before each cursor.
pub fn delete_word_back(ctx: &mut EditCtx) {
    let rope = ctx.doc.rope().clone();
    let items = ctx
        .sel
        .ranges()
        .iter()
        .filter_map(|r| {
            let pos = r.head;
            if pos == 0 {
                return None;
            }
            let ls = text::line_start(&rope, rope.char_to_line(pos));
            let mut start =
                if pos == ls { pos - 1 } else { ez_core::movement::prev_word_start(&rope, pos, false).max(ls) };
            if start == pos {
                start = pos - 1;
            }
            Some((Change::delete(start, pos), 0))
        })
        .collect();
    ctx.apply_with_cursors(items);
}

/// Insert-mode `Ctrl-u`: delete from each cursor back to the indentation.
pub fn delete_to_line_start(ctx: &mut EditCtx) {
    let rope = ctx.doc.rope().clone();
    let items = ctx
        .sel
        .ranges()
        .iter()
        .filter_map(|r| {
            let pos = r.head;
            let line = rope.char_to_line(pos);
            let fnb = text::first_non_blank(&rope, line);
            let start = if pos > fnb { fnb } else { text::line_start(&rope, line) };
            (start < pos).then(|| (Change::delete(start, pos), 0))
        })
        .collect();
    ctx.apply_with_cursors(items);
}

/// Indent (`dir > 0`) or dedent every line in `[first, last]`, `times` times.
pub fn shift_lines(ctx: &mut EditCtx, lines: &[(usize, usize)], dedent: bool, times: usize) {
    let rope = ctx.doc.rope().clone();
    let unit = ctx.indent_unit();
    let tw = ctx.settings.tab_width.max(1);
    let mut changes = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for &(a, b) in lines {
        for line in a..=b {
            if !seen.insert(line) {
                continue;
            }
            let ls = text::line_start(&rope, line);
            let len = text::line_len(&rope, line);
            if len == 0 {
                continue;
            }
            if dedent {
                let mut remove = 0;
                let mut width = 0;
                for c in rope.slice(ls..ls + len).chars() {
                    if width >= tw * times {
                        break;
                    }
                    match c {
                        ' ' => width += 1,
                        '\t' => width += tw,
                        _ => break,
                    }
                    remove += 1;
                }
                if remove > 0 {
                    changes.push(Change::delete(ls, ls + remove));
                }
            } else {
                changes.push(Change::insert(ls, unit.repeat(times)));
            }
        }
    }
    if changes.is_empty() {
        return;
    }
    let before = ctx.sel.clone();
    let tx = Transaction::from_changes(changes);
    let after = before.map(&tx);
    *ctx.sel = ctx.doc.apply_with_selection(tx, &before, after);
}

/// Message shown when comment toggling is used on a language without
/// line comments.
pub const NO_COMMENTS: &str = "Comments are not supported for this file type";

/// Toggle line comments on each span of lines `[first, last]`, the way
/// vim-commentary and Neovim's `gc` do: when every non-blank line of a span
/// is commented, the token (and one following space) is removed; otherwise
/// `token + " "` is inserted on every non-blank line at the span's minimum
/// indentation. Blank lines are left alone. The selection is mapped
/// through the edit, which is a single transaction (one undo step).
pub fn toggle_comment(ctx: &mut EditCtx, spans: &[(usize, usize)]) -> Result<(), &'static str> {
    let token = ctx.settings.line_comment.ok_or(NO_COMMENTS)?;
    let rope = ctx.doc.rope().clone();
    let tlen = token.chars().count();
    let mut seen = std::collections::BTreeSet::new();
    let mut changes = Vec::new();
    for &(a, b) in spans {
        // (line start, indentation width in chars, text after the indentation)
        let lines: Vec<(usize, usize, String)> = (a.min(b)..=a.max(b))
            .filter(|l| *l < text::line_count(&rope) && seen.insert(*l))
            .filter_map(|l| {
                let t = text::line_text(&rope, l);
                let body = t.trim_start_matches([' ', '\t']);
                (!body.trim().is_empty()).then(|| {
                    let indent = t.chars().count() - body.chars().count();
                    (text::line_start(&rope, l), indent, body.to_string())
                })
            })
            .collect();
        if lines.is_empty() {
            continue;
        }
        if lines.iter().all(|(_, _, body)| body.starts_with(token)) {
            for (ls, indent, body) in &lines {
                let at = ls + indent;
                let space = usize::from(body.chars().nth(tlen) == Some(' '));
                changes.push(Change::delete(at, at + tlen + space));
            }
        } else {
            let min = lines.iter().map(|(_, i, _)| *i).min().unwrap_or(0);
            for (ls, _, _) in &lines {
                changes.push(Change::insert(ls + min, format!("{token} ")));
            }
        }
    }
    if changes.is_empty() {
        return Ok(());
    }
    let tx = Transaction::from_changes(changes);
    let before = ctx.sel.clone();
    let after = before.map(&tx);
    *ctx.sel = ctx.doc.apply_with_selection(tx, &before, after);
    Ok(())
}

/// Jump to the next/previous search match. Returns `(start, end)` of the
/// match and whether the search wrapped.
pub fn search_jump(ctx: &mut EditCtx, from: usize, forward: bool) -> Result<(usize, usize, bool), String> {
    let pattern = ctx.search.pattern.clone().ok_or_else(|| "No previous search pattern".to_string())?;
    let re = search::build_regex(&pattern).ok_or_else(|| format!("Invalid pattern: {pattern}"))?;
    ctx.search.highlight = true;
    search::find(ctx.doc.rope(), &re, from, forward).ok_or_else(|| format!("Pattern not found: {pattern}"))
}

/// Add a cursor/selection at the next occurrence of `needle` after the
/// last range (multi-cursor "add next match").
pub fn add_next_occurrence(ctx: &mut EditCtx, needle: &str, inclusive: bool) -> bool {
    if needle.is_empty() {
        return false;
    }
    let text_all = ctx.doc.text();
    let rope = ctx.doc.rope();
    let last = ctx.sel.ranges().iter().map(|r| r.to()).max().unwrap_or(0);
    let start_byte = rope.char_to_byte((last + usize::from(inclusive)).min(rope.len_chars()));
    let found = text_all[start_byte..].find(needle).map(|b| b + start_byte).or_else(|| text_all.find(needle));
    let Some(b) = found else { return false };
    let s = rope.byte_to_char(b);
    let e = rope.byte_to_char(b + needle.len());
    if ctx.sel.ranges().iter().any(|r| r.from() == s) {
        return false;
    }
    let end = if inclusive { e - 1 } else { e };
    ctx.sel.push(Range::new(s, end));
    true
}
