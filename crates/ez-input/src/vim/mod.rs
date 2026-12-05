//! A modal Vim editing engine.
//!
//! Keys are buffered until [`parser::parse`] recognises a complete command,
//! which is then executed against every cursor in the selection. Dot-repeat
//! and macros are implemented by replaying recorded keys through this same
//! engine, so they behave exactly like typing.

pub mod parser;
#[cfg(test)]
mod tests;

use ez_core::register::RegisterValue;
use ez_core::{Change, Key, KeyCode, Range, Selection, movement as mv, text, textobject as to};

use crate::ops::{self, EditCtx};
use crate::{CursorStyle, Effect, InputEngine, LspRequest, Scroll, SelectionKind};
use parser::{Action, Cmd, CmdKind, Motion, ObjKind, Operator, Parse, Target};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    Replace,
    Visual,
    VisualLine,
}

#[derive(Debug, Clone, Default)]
struct RecordedChange {
    register: Option<char>,
    count: Option<usize>,
    body: Vec<Key>,
}

#[derive(Debug, Clone, Copy)]
struct InsertRepeat {
    times: usize,
    kind: Option<Action>,
}

/// A planned operator application: `[start, end)`, line-wise flag and the
/// cursor head it came from.
#[derive(Debug, Clone, Copy)]
struct OpRange {
    start: usize,
    end: usize,
    linewise: bool,
    head: usize,
}

#[derive(Debug)]
pub struct VimEngine {
    mode: Mode,
    pending: Vec<Key>,
    last_find: Option<(char, bool, bool)>,
    last_change: Option<RecordedChange>,
    change_rec: Option<RecordedChange>,
    insert_keys: Vec<Key>,
    insert_repeat: Option<InsertRepeat>,
    replaying_insert: bool,
    dot_replaying: bool,
    group_open: bool,
    macro_rec: Option<(char, Vec<Key>)>,
    last_macro: Option<char>,
    replay_depth: usize,
    last_visual_lines: Option<(usize, usize)>,
    insert_reg_pending: bool,
}

impl Default for VimEngine {
    fn default() -> Self {
        Self::new()
    }
}

fn is_esc(k: Key) -> bool {
    k.code == KeyCode::Esc || k == Key::ctrl('c') || k == Key::ctrl('[')
}

fn toggle_case(s: &str) -> String {
    s.chars()
        .flat_map(|c| -> Vec<char> {
            if c.is_uppercase() { c.to_lowercase().collect() } else { c.to_uppercase().collect() }
        })
        .collect()
}

impl VimEngine {
    pub fn new() -> Self {
        VimEngine {
            mode: Mode::Normal,
            pending: Vec::new(),
            last_find: None,
            last_change: None,
            change_rec: None,
            insert_keys: Vec::new(),
            insert_repeat: None,
            replaying_insert: false,
            dot_replaying: false,
            group_open: false,
            macro_rec: None,
            last_macro: None,
            replay_depth: 0,
            last_visual_lines: None,
            insert_reg_pending: false,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Line range of the last Visual selection (for `:'<,'>`).
    pub fn last_visual_lines(&self) -> Option<(usize, usize)> {
        self.last_visual_lines
    }

    fn is_visual(&self) -> bool {
        matches!(self.mode, Mode::Visual | Mode::VisualLine)
    }

    // ------------------------------------------------------------------
    // Undo grouping
    // ------------------------------------------------------------------

    fn open_group(&mut self, ctx: &mut EditCtx) {
        if !self.group_open {
            ctx.doc.begin_undo_group();
            self.group_open = true;
        }
    }

    fn close_group(&mut self, ctx: &mut EditCtx) {
        if self.group_open {
            ctx.doc.end_undo_group();
            self.group_open = false;
        }
    }

    // ------------------------------------------------------------------
    // Cursor helpers
    // ------------------------------------------------------------------

    fn clamp_normal(ctx: &mut EditCtx) {
        let rope = ctx.doc.rope().clone();
        let len = rope.len_chars();
        ctx.sel.transform(|r| {
            let mut h = r.head.min(len);
            let line = rope.char_to_line(h);
            let ls = text::line_start(&rope, line);
            let le = text::line_end(&rope, line);
            if h >= le && le > ls {
                h = le - 1;
            }
            Range::point(h)
        });
    }

    fn clamp_visual(ctx: &mut EditCtx) {
        let len = ctx.len();
        let max = len.saturating_sub(1);
        ctx.sel.transform(|r| Range::new(r.anchor.min(max), r.head.min(max)));
    }

    fn enter_insert(&mut self, ctx: &mut EditCtx) {
        self.mode = Mode::Insert;
        self.insert_keys.clear();
        ctx.sel.transform(|r| Range::point(r.head));
    }

    // ------------------------------------------------------------------
    // Motions
    // ------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn motion_target(
        &mut self,
        ctx: &mut EditCtx,
        pos: usize,
        m: Motion,
        count: Option<usize>,
        for_op: bool,
        primary: bool,
        fx: &mut Vec<Effect>,
    ) -> Option<usize> {
        let rope = ctx.doc.rope().clone();
        let rope = &rope;
        let n = count.unwrap_or(1).max(1);
        let tw = ctx.settings.tab_width;
        let len = rope.len_chars();
        let line = rope.char_to_line(pos.min(len));
        let last_line = text::line_count(rope) - 1;
        let repeat = |f: &dyn Fn(usize) -> usize| (0..n).fold(pos, |p, _| f(p));
        let vertical = |ctx: &mut EditCtx, delta: isize| {
            let col = if primary {
                ctx.sticky_col.unwrap_or_else(|| text::visual_col(rope, pos, tw))
            } else {
                text::visual_col(rope, pos, tw)
            };
            if primary {
                *ctx.sticky_col = Some(col);
            }
            mv::vertical(rope, pos, delta, col, tw)
        };
        let target = match m {
            Motion::Left => mv::left(rope, pos, n),
            Motion::Right => mv::right(rope, pos, n, for_op),
            Motion::Up => vertical(ctx, -(n as isize)),
            Motion::Down => vertical(ctx, n as isize),
            Motion::HalfPageDown | Motion::HalfPageUp | Motion::PageDown | Motion::PageUp => {
                let h = ctx.view.height.max(2);
                let amount = match m {
                    Motion::HalfPageDown | Motion::HalfPageUp => (h / 2).max(1),
                    _ => h.saturating_sub(2).max(1),
                };
                let down = matches!(m, Motion::HalfPageDown | Motion::PageDown);
                if primary {
                    fx.push(Effect::Scroll(if down { Scroll::LinesDown(amount) } else { Scroll::LinesUp(amount) }));
                }
                vertical(ctx, if down { amount as isize } else { -(amount as isize) })
            }
            Motion::WordStart(big) => repeat(&|p| mv::next_word_start(rope, p, big)),
            Motion::WordBack(big) => repeat(&|p| mv::prev_word_start(rope, p, big)),
            Motion::WordEnd(big) => repeat(&|p| mv::word_end(rope, p, big)),
            Motion::WordEndBack(big) => repeat(&|p| mv::prev_word_end(rope, p, big)),
            Motion::LineStart => text::line_start(rope, line),
            Motion::FirstNonBlank => text::first_non_blank(rope, line),
            Motion::LineEnd => {
                let l = (line + n - 1).min(last_line);
                let ls = text::line_start(rope, l);
                let le = text::line_end(rope, l);
                if primary {
                    *ctx.sticky_col = Some(usize::MAX);
                }
                if le > ls { le - 1 } else { ls }
            }
            Motion::LastNonBlank => {
                let l = (line + n - 1).min(last_line);
                let ls = text::line_start(rope, l);
                let t = text::line_text(rope, l);
                let trimmed = t.trim_end().chars().count();
                ls + trimmed.saturating_sub(1)
            }
            Motion::DocStart => mv::goto_line(rope, count.map(|c| c.saturating_sub(1)).unwrap_or(0)),
            Motion::DocEnd => mv::goto_line(rope, count.map(|c| c.saturating_sub(1)).unwrap_or(last_line)),
            Motion::NextLineStart => text::first_non_blank(rope, (line + n).min(last_line)),
            Motion::PrevLineStart => text::first_non_blank(rope, line.saturating_sub(n)),
            Motion::CurrentLine => text::first_non_blank(rope, (line + n - 1).min(last_line)),
            Motion::FindChar { ch, forward, till } => {
                self.last_find = Some((ch, forward, till));
                mv::find_char(rope, pos, ch, forward, till, n)?
            }
            Motion::RepeatFind { reverse } => {
                let (ch, f, till) = self.last_find?;
                let fwd = f != reverse;
                let start = if till { if fwd { pos + 1 } else { pos.saturating_sub(1) } } else { pos };
                mv::find_char(rope, start, ch, fwd, till, n)?
            }
            Motion::MatchBracket => mv::match_bracket(rope, pos)?,
            Motion::ParagraphForward => repeat(&|p| mv::paragraph(rope, p, true)),
            Motion::ParagraphBack => repeat(&|p| mv::paragraph(rope, p, false)),
            Motion::ScreenTop => {
                let l = (ctx.view.top + n - 1).min(last_line);
                text::first_non_blank(rope, l)
            }
            Motion::ScreenMiddle => {
                let visible = (last_line + 1).saturating_sub(ctx.view.top).min(ctx.view.height);
                text::first_non_blank(rope, (ctx.view.top + visible / 2).min(last_line))
            }
            Motion::ScreenBottom => {
                let bottom = (ctx.view.top + ctx.view.height).saturating_sub(1).min(last_line);
                text::first_non_blank(rope, bottom.saturating_sub(n - 1).max(ctx.view.top.min(last_line)))
            }
            Motion::SearchNext { reverse } => {
                let forward = ctx.search.forward != reverse;
                let mut p = pos;
                for _ in 0..n {
                    match ops::search_jump(ctx, p, forward) {
                        Ok((s, _, wrapped)) => {
                            if wrapped && primary {
                                fx.push(Effect::Message(
                                    if forward {
                                        "search hit BOTTOM, continuing at TOP"
                                    } else {
                                        "search hit TOP, continuing at BOTTOM"
                                    }
                                    .into(),
                                ));
                            }
                            p = s;
                        }
                        Err(e) => {
                            if primary {
                                fx.push(Effect::Error(e));
                            }
                            return None;
                        }
                    }
                }
                p
            }
            Motion::StarSearch { forward } => {
                let (s, e) = mv::word_at(rope, pos).or_else(|| {
                    let le = text::line_end(rope, line);
                    (pos..le).find(|&i| text::is_word_char(rope.char(i))).and_then(|i| mv::word_at(rope, i))
                })?;
                let word = rope.slice(s..e).to_string();
                ctx.search.set(&format!(r"\b{}\b", ez_core::regex::escape(&word)), forward);
                match ops::search_jump(ctx, s, forward) {
                    Ok((ms, _, _)) => ms,
                    Err(err) => {
                        fx.push(Effect::Error(err));
                        return None;
                    }
                }
            }
        };
        Some(target)
    }

    fn do_motion(&mut self, m: Motion, count: Option<usize>, ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        let ranges: Vec<Range> = ctx.sel.ranges().to_vec();
        let primary = ctx.sel.primary_index();
        let visual = self.is_visual();
        let mut out = Vec::with_capacity(ranges.len());
        for (i, r) in ranges.iter().enumerate() {
            let t = self.motion_target(ctx, r.head, m, count, false, i == primary, fx).unwrap_or(r.head);
            out.push(if visual { Range::new(r.anchor, t) } else { Range::point(t) });
        }
        *ctx.sel = Selection::new(out, primary);
        let keeps_sticky = matches!(
            m,
            Motion::Up
                | Motion::Down
                | Motion::LineEnd
                | Motion::HalfPageDown
                | Motion::HalfPageUp
                | Motion::PageDown
                | Motion::PageUp
        );
        if !keeps_sticky {
            *ctx.sticky_col = None;
        }
    }

    // ------------------------------------------------------------------
    // Operators
    // ------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn op_range(
        &mut self,
        ctx: &mut EditCtx,
        head: usize,
        op: Operator,
        target: Target,
        count: Option<usize>,
        primary: bool,
        fx: &mut Vec<Effect>,
    ) -> Option<OpRange> {
        let rope = ctx.doc.rope().clone();
        let len = rope.len_chars();
        let n = count.unwrap_or(1).max(1);
        let line = rope.char_to_line(head.min(len));
        let last_line = text::line_count(&rope) - 1;
        let lines = |a: usize, b: usize| OpRange {
            start: text::line_start(&rope, a.min(b)),
            end: text::line_end_incl(&rope, a.max(b)),
            linewise: true,
            head,
        };
        match target {
            Target::Line => Some(lines(line, (line + n - 1).min(last_line))),
            Target::Visual => None,
            Target::Object { kind, around } => {
                let obj = match kind {
                    ObjKind::Word => to::word(&rope, head, false, around),
                    ObjKind::BigWord => to::word(&rope, head, true, around),
                    ObjKind::Paragraph => to::paragraph(&rope, head, around),
                    ObjKind::Pair(o, c) => to::pair(&rope, head, o, c, around),
                    ObjKind::Quote(q) => to::quote(&rope, head, q, around),
                }?;
                Some(OpRange { start: obj.start, end: obj.end, linewise: obj.linewise, head })
            }
            Target::Motion(m) => {
                // `cw` on a non-blank behaves like `ce`.
                if op == Operator::Change
                    && let Motion::WordStart(big) = m
                    && text::char_at(&rope, head).is_some_and(|c| !c.is_whitespace())
                {
                    let cls = if big { text::big_class } else { text::char_class };
                    let mut e = head;
                    for i in 0..n {
                        let at_end = text::char_at(&rope, e + 1).is_none_or(|c| cls(c) != cls(rope.char(e)));
                        if !(i == 0 && at_end) {
                            e = mv::word_end(&rope, e, big);
                        }
                    }
                    return Some(OpRange { start: head, end: (e + 1).min(len), linewise: false, head });
                }
                let t = self.motion_target(ctx, head, m, count, true, primary, fx)?;
                if m.linewise() {
                    let tl = rope.char_to_line(t.min(len));
                    return Some(lines(line, tl));
                }
                let (lo, hi) = (head.min(t), head.max(t));
                if m.inclusive() {
                    let end = if text::char_at(&rope, hi) == Some('\n') { hi } else { (hi + 1).min(len) };
                    return Some(OpRange { start: lo, end, linewise: false, head });
                }
                let mut end = hi;
                // `dw` on the last word of a line stops at the line end.
                if matches!(m, Motion::WordStart(_)) && t > head {
                    let tl = rope.char_to_line(t.min(len));
                    if tl > line {
                        let e = text::line_end(&rope, tl - 1);
                        if e > head {
                            end = e;
                        }
                    }
                }
                // Exclusive motion ending in column 0 (Vim `:help exclusive`).
                let end_line = rope.char_to_line(end.min(len));
                if end > lo && end_line > rope.char_to_line(lo) && end == text::line_start(&rope, end_line) && end < len
                {
                    let lo_line = rope.char_to_line(lo);
                    if lo <= text::first_non_blank(&rope, lo_line) {
                        return Some(lines(lo_line, end_line - 1));
                    }
                    end = text::line_end(&rope, end_line - 1);
                }
                Some(OpRange { start: lo, end, linewise: false, head })
            }
        }
    }

    fn visual_ranges(&self, ctx: &EditCtx, force_lines: bool) -> Vec<OpRange> {
        let rope = ctx.doc.rope();
        let len = rope.len_chars();
        ctx.sel
            .ranges()
            .iter()
            .map(|r| {
                if self.mode == Mode::VisualLine || force_lines {
                    let a = rope.char_to_line(r.from().min(len));
                    let b = rope.char_to_line(r.to().min(len));
                    OpRange {
                        start: text::line_start(rope, a),
                        end: text::line_end_incl(rope, b),
                        linewise: true,
                        head: r.from(),
                    }
                } else {
                    OpRange { start: r.from(), end: r.to_inclusive(len), linewise: false, head: r.from() }
                }
            })
            .collect()
    }

    fn remember_visual(&mut self, ctx: &EditCtx) {
        let rope = ctx.doc.rope();
        let len = rope.len_chars();
        let p = ctx.sel.primary();
        self.last_visual_lines = Some((rope.char_to_line(p.from().min(len)), rope.char_to_line(p.to().min(len))));
    }

    fn do_operator(&mut self, op: Operator, target: Target, cmd: &Cmd, ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        let visual = self.is_visual();
        let ranges: Vec<OpRange> = if visual {
            self.remember_visual(ctx);
            self.visual_ranges(ctx, target == Target::Line)
        } else {
            let heads: Vec<usize> = ctx.sel.ranges().iter().map(|r| r.head).collect();
            let primary = ctx.sel.primary_index();
            let mut v = Vec::new();
            for (i, h) in heads.into_iter().enumerate() {
                if let Some(r) = self.op_range(ctx, h, op, target, cmd.count, i == primary, fx) {
                    v.push(r);
                }
            }
            v
        };
        if visual {
            self.mode = Mode::Normal;
        }
        if ranges.is_empty() {
            return;
        }
        let times = if visual { cmd.count1() } else { 1 };
        self.apply_operator(op, ranges, cmd.register, times, ctx, fx);
    }

    fn apply_operator(
        &mut self,
        op: Operator,
        mut ranges: Vec<OpRange>,
        register: Option<char>,
        times: usize,
        ctx: &mut EditCtx,
        fx: &mut Vec<Effect>,
    ) {
        let rope = ctx.doc.rope().clone();
        let len = rope.len_chars();
        let linewise = ranges.iter().all(|r| r.linewise);
        ranges.sort_by_key(|r| r.start);
        let primary = ctx.sel.primary_index().min(ranges.len() - 1);
        match op {
            Operator::Yank => {
                let parts: Vec<String> = ranges.iter().map(|r| rope.slice(r.start..r.end).to_string()).collect();
                let nlines: usize = parts.iter().map(|p| p.matches('\n').count()).sum();
                ctx.registers.yank(register, RegisterValue { parts, linewise });
                let cursors: Vec<Range> = ranges
                    .iter()
                    .map(|r| {
                        if r.linewise {
                            if rope.char_to_line(r.head) == rope.char_to_line(r.start) {
                                Range::point(r.head)
                            } else {
                                Range::point(text::first_non_blank(&rope, rope.char_to_line(r.start)))
                            }
                        } else {
                            Range::point(r.start)
                        }
                    })
                    .collect();
                *ctx.sel = Selection::new(cursors, primary);
                if nlines > 2 {
                    fx.push(Effect::Message(format!("{nlines} lines yanked")));
                }
            }
            Operator::Delete | Operator::Change => {
                let mut parts = Vec::new();
                let mut items = Vec::new();
                for r in &ranges {
                    let (mut s, e) = (r.start, r.end);
                    let mut t = rope.slice(s..e).to_string();
                    if op == Operator::Change && r.linewise {
                        // `cc`: keep the line and its indentation.
                        let first = rope.char_to_line(s);
                        let last = rope.char_to_line(e.saturating_sub(1).max(s));
                        let indent =
                            if ctx.settings.auto_indent { text::indent_of(&rope, first) } else { String::new() };
                        let off = indent.chars().count();
                        items.push((
                            Change::replace(text::line_start(&rope, first), text::line_end(&rope, last), indent),
                            off,
                        ));
                        if !t.ends_with('\n') {
                            t.push('\n');
                        }
                        parts.push(t);
                        continue;
                    }
                    if r.linewise && e == len && s > 0 && !t.ends_with('\n') {
                        // Deleting the last line: take the preceding newline with it.
                        s -= 1;
                        t.push('\n');
                    }
                    parts.push(t);
                    items.push((Change::delete(s, e), 0));
                }
                ctx.registers.delete(register, RegisterValue { parts, linewise });
                ctx.apply_with_cursors(items);
                if op == Operator::Delete {
                    if linewise {
                        let r2 = ctx.doc.rope().clone();
                        ctx.sel.transform(|r| {
                            Range::point(text::first_non_blank(&r2, r2.char_to_line(r.head.min(r2.len_chars()))))
                        });
                    }
                } else {
                    self.enter_insert(ctx);
                }
            }
            Operator::Indent | Operator::Dedent => {
                let lines: Vec<(usize, usize)> = ranges
                    .iter()
                    .map(|r| (rope.char_to_line(r.start), rope.char_to_line(r.end.saturating_sub(1).max(r.start))))
                    .collect();
                ops::shift_lines(ctx, &lines, op == Operator::Dedent, times);
                let r2 = ctx.doc.rope().clone();
                let cursors = lines.iter().map(|(a, _)| Range::point(text::first_non_blank(&r2, *a))).collect();
                *ctx.sel = Selection::new(cursors, primary);
            }
            Operator::Upper | Operator::Lower | Operator::ToggleCase => {
                let items = ranges
                    .iter()
                    .map(|r| {
                        let t = rope.slice(r.start..r.end).to_string();
                        let new = match op {
                            Operator::Upper => t.to_uppercase(),
                            Operator::Lower => t.to_lowercase(),
                            _ => toggle_case(&t),
                        };
                        (Change::replace(r.start, r.end, new), 0)
                    })
                    .collect();
                ctx.apply_with_cursors(items);
            }
        }
    }

    // ------------------------------------------------------------------
    // Actions
    // ------------------------------------------------------------------

    fn open_line(&mut self, ctx: &mut EditCtx, below: bool) {
        let rope = ctx.doc.rope().clone();
        let unit = ctx.indent_unit();
        let python = ctx.doc.language.as_deref() == Some("python");
        let auto = ctx.settings.auto_indent;
        let items = ctx
            .sel
            .ranges()
            .iter()
            .map(|r| {
                let line = rope.char_to_line(r.head.min(rope.len_chars()));
                let mut indent = if auto { text::indent_of(&rope, line) } else { String::new() };
                let trimmed = text::line_text(&rope, line);
                let last = trimmed.trim_end().chars().last();
                if below && auto && (matches!(last, Some('{') | Some('(') | Some('[')) || (python && last == Some(':')))
                {
                    indent.push_str(&unit);
                }
                if below {
                    let t = format!("\n{indent}");
                    let off = t.chars().count();
                    (Change::insert(text::line_end(&rope, line), t), off)
                } else {
                    let off = indent.chars().count();
                    (Change::insert(text::line_start(&rope, line), format!("{indent}\n")), off)
                }
            })
            .collect();
        ctx.apply_with_cursors(items);
    }

    fn paste(&mut self, before: bool, cmd: &Cmd, ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        let Some(val) = ctx.registers.get(cmd.register.unwrap_or('"')) else {
            fx.push(Effect::Error("Nothing in register".into()));
            return;
        };
        let n = cmd.count1();
        let rope = ctx.doc.rope().clone();
        let len = rope.len_chars();
        let ranges = ctx.sel.ranges().to_vec();
        let per_cursor = ranges.len() > 1 && val.parts.len() == ranges.len();

        if self.is_visual() {
            // Replace the selection with the register contents.
            let force_lines = false;
            let vr = self.visual_ranges(ctx, force_lines);
            let line_sel = self.mode == Mode::VisualLine;
            let deleted: Vec<String> = vr.iter().map(|r| rope.slice(r.start..r.end).to_string()).collect();
            let items = vr
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let mut t = if per_cursor { val.parts[i].clone() } else { val.text() }.repeat(n);
                    if val.linewise && !line_sel {
                        t = format!("\n{}", t.trim_end_matches('\n'));
                        t.push('\n');
                    } else if !val.linewise && line_sel {
                        t.push('\n');
                    }
                    let off = if val.linewise || t.contains('\n') { 0 } else { t.chars().count().saturating_sub(1) };
                    (Change::replace(r.start, r.end, t), off)
                })
                .collect();
            ctx.registers.delete(None, RegisterValue { parts: deleted, linewise: line_sel });
            ctx.apply_with_cursors(items);
            self.mode = Mode::Normal;
            return;
        }

        let items = ranges
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let base = if per_cursor { val.parts[i].clone() } else { val.text() };
                let head = r.head.min(len);
                let line = rope.char_to_line(head);
                if val.linewise {
                    let mut t = base;
                    if !t.ends_with('\n') {
                        t.push('\n');
                    }
                    let t = t.repeat(n);
                    let indent = t.chars().take_while(|c| *c == ' ' || *c == '\t').count();
                    if before {
                        (Change::insert(text::line_start(&rope, line), t), indent)
                    } else {
                        let at = text::line_end_incl(&rope, line);
                        if at == len && (len == 0 || rope.char(len - 1) != '\n') {
                            let body = t.trim_end_matches('\n').to_string();
                            (Change::insert(at, format!("\n{body}")), 1 + indent)
                        } else {
                            (Change::insert(at, t), indent)
                        }
                    }
                } else {
                    let t = base.repeat(n);
                    let cnt = t.chars().count();
                    let le = text::line_end(&rope, line);
                    let at = if before || head >= le { head } else { head + 1 };
                    let off = if t.contains('\n') { 0 } else { cnt.saturating_sub(1) };
                    (Change::insert(at, t), off)
                }
            })
            .collect();
        ctx.apply_with_cursors(items);
    }

    fn join(&mut self, n: usize, ctx: &mut EditCtx) {
        let rope = ctx.doc.rope().clone();
        let last_line = text::line_count(&rope) - 1;
        let mut spans: Vec<(usize, usize)> = Vec::new();
        if self.is_visual() {
            for r in ctx.sel.ranges() {
                let a = rope.char_to_line(r.from());
                let b = rope.char_to_line(r.to().min(rope.len_chars())).max(a + 1);
                spans.push((a, b.min(last_line)));
            }
            self.mode = Mode::Normal;
        } else {
            for r in ctx.sel.ranges() {
                let a = rope.char_to_line(r.head.min(rope.len_chars()));
                spans.push((a, (a + n.max(2) - 1).min(last_line)));
            }
        }
        let mut items = Vec::new();
        let mut per_span = Vec::new();
        spans.sort();
        spans.dedup();
        for (a, b) in spans {
            if a >= b {
                continue;
            }
            per_span.push(b - a);
            for l in a..b {
                let le = text::line_end(&rope, l);
                let next_fnb = text::first_non_blank(&rope, l + 1);
                let next_empty = text::line_len(&rope, l + 1) == 0 || next_fnb == text::line_end(&rope, l + 1);
                let cur = text::line_text(&rope, l);
                let next_char = text::char_at(&rope, next_fnb);
                let sep =
                    if next_empty || cur.ends_with(' ') || cur.is_empty() || next_char == Some(')') { "" } else { " " };
                items.push((Change::replace(le, next_fnb, sep), 0));
            }
        }
        if items.is_empty() {
            return;
        }
        // apply_with_cursors leaves one cursor per join point; keep the last
        // join point of each span, which is where Vim leaves the cursor.
        let total = items.len();
        ctx.apply_with_cursors(items);
        let cursors = ctx.sel.ranges().to_vec();
        let keep: Vec<Range> = if cursors.len() == total {
            let mut out = Vec::new();
            let mut i = 0;
            for n in per_span {
                i += n;
                out.push(cursors[i - 1]);
            }
            out
        } else {
            vec![*cursors.last().unwrap()]
        };
        *ctx.sel = Selection::new(keep, 0);
    }

    fn replace_char(&mut self, c: char, n: usize, ctx: &mut EditCtx) {
        let rope = ctx.doc.rope().clone();
        let len = rope.len_chars();
        if self.is_visual() {
            let vr = self.visual_ranges(ctx, false);
            let items = vr
                .iter()
                .map(|r| {
                    let t: String =
                        rope.slice(r.start..r.end).chars().map(|ch| if ch == '\n' { ch } else { c }).collect();
                    (Change::replace(r.start, r.end, t), 0)
                })
                .collect();
            ctx.apply_with_cursors(items);
            self.mode = Mode::Normal;
            return;
        }
        let items = ctx
            .sel
            .ranges()
            .iter()
            .filter_map(|r| {
                let h = r.head.min(len);
                let le = text::line_end(&rope, rope.char_to_line(h));
                (h + n <= le).then(|| (Change::replace(h, h + n, c.to_string().repeat(n)), n - 1))
            })
            .collect::<Vec<_>>();
        ctx.apply_with_cursors(items);
    }

    fn toggle_case_chars(&mut self, n: usize, ctx: &mut EditCtx) {
        let rope = ctx.doc.rope().clone();
        let len = rope.len_chars();
        let items = ctx
            .sel
            .ranges()
            .iter()
            .filter_map(|r| {
                let h = r.head.min(len);
                let le = text::line_end(&rope, rope.char_to_line(h));
                let e = (h + n).min(le);
                (e > h).then(|| {
                    let t = toggle_case(&rope.slice(h..e).to_string());
                    let off = t.chars().count();
                    (Change::replace(h, e, t), off)
                })
            })
            .collect::<Vec<_>>();
        ctx.apply_with_cursors(items);
    }

    fn increment(&mut self, delta: i64, ctx: &mut EditCtx) {
        let rope = ctx.doc.rope().clone();
        let len = rope.len_chars();
        let items = ctx
            .sel
            .ranges()
            .iter()
            .filter_map(|r| {
                let h = r.head.min(len);
                let line = rope.char_to_line(h);
                let ls = text::line_start(&rope, line);
                let le = text::line_end(&rope, line);
                let chars: Vec<char> = rope.slice(ls..le).chars().collect();
                let mut i = h - ls;
                // Inside a number: back up to its start.
                while i > 0
                    && i <= chars.len()
                    && chars.get(i).is_some_and(|c| c.is_ascii_digit())
                    && chars[i - 1].is_ascii_digit()
                {
                    i -= 1;
                }
                while i < chars.len() && !chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i >= chars.len() {
                    return None;
                }
                let mut s = i;
                let mut e = i;
                while e < chars.len() && chars[e].is_ascii_digit() {
                    e += 1;
                }
                if s > 0 && chars[s - 1] == '-' {
                    s -= 1;
                }
                let num: String = chars[s..e].iter().collect();
                let v: i64 = num.parse().ok()?;
                let new = v.saturating_add(delta).to_string();
                let off = new.chars().count() - 1;
                Some((Change::replace(ls + s, ls + e, new), off))
            })
            .collect::<Vec<_>>();
        ctx.apply_with_cursors(items);
    }

    fn select_object(&mut self, kind: ObjKind, around: bool, ctx: &mut EditCtx) {
        let rope = ctx.doc.rope().clone();
        let mut linewise = false;
        ctx.sel.transform(|r| {
            let obj = match kind {
                ObjKind::Word => to::word(&rope, r.head, false, around),
                ObjKind::BigWord => to::word(&rope, r.head, true, around),
                ObjKind::Paragraph => to::paragraph(&rope, r.head, around),
                ObjKind::Pair(o, c) => to::pair(&rope, r.head, o, c, around),
                ObjKind::Quote(q) => to::quote(&rope, r.head, q, around),
            };
            match obj {
                Some(o) if o.end > o.start => {
                    linewise |= o.linewise;
                    Range::new(o.start, o.end - 1)
                }
                _ => r,
            }
        });
        if linewise {
            self.mode = Mode::VisualLine;
        }
    }

    fn play_macro(&mut self, reg: char, n: usize, ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        let reg = if reg == '@' {
            match self.last_macro {
                Some(r) => r,
                None => {
                    fx.push(Effect::Error("No previously used register".into()));
                    return;
                }
            }
        } else {
            reg
        };
        if reg == ':' {
            for _ in 0..n {
                fx.push(Effect::RepeatLastCommand);
            }
            return;
        }
        if self.replay_depth > 20 {
            fx.push(Effect::Error("Macro recursion too deep".into()));
            return;
        }
        let Some(val) = ctx.registers.get(reg) else {
            fx.push(Effect::Error(format!("Register {reg} is empty")));
            return;
        };
        self.last_macro = Some(reg);
        let keys = Key::parse_seq(&val.text());
        self.replay_depth += 1;
        for _ in 0..n {
            for k in &keys {
                let more = self.handle_key(*k, ctx);
                fx.extend(more);
            }
        }
        self.replay_depth -= 1;
    }

    fn do_action(&mut self, a: Action, cmd: &Cmd, ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        let n = cmd.count1();
        let rope = ctx.doc.rope().clone();
        let len = rope.len_chars();
        let set_repeat = |s: &mut Self, kind: Option<Action>| {
            if n > 1 {
                s.insert_repeat = Some(InsertRepeat { times: n - 1, kind });
            }
        };
        match a {
            Action::Insert => {
                set_repeat(self, None);
                self.enter_insert(ctx);
            }
            Action::Append => {
                ctx.sel.transform(|r| Range::point(mv::right(&rope, r.head, 1, true)));
                set_repeat(self, None);
                self.enter_insert(ctx);
            }
            Action::InsertLineStart => {
                ctx.sel.transform(|r| Range::point(text::first_non_blank(&rope, rope.char_to_line(r.head.min(len)))));
                set_repeat(self, None);
                self.enter_insert(ctx);
            }
            Action::AppendLineEnd => {
                ctx.sel.transform(|r| Range::point(text::line_end(&rope, rope.char_to_line(r.head.min(len)))));
                set_repeat(self, None);
                self.enter_insert(ctx);
            }
            Action::OpenBelow | Action::OpenAbove => {
                self.open_line(ctx, a == Action::OpenBelow);
                set_repeat(self, Some(a));
                self.enter_insert(ctx);
            }
            Action::ReplaceMode => {
                self.enter_insert(ctx);
                self.mode = Mode::Replace;
            }
            Action::Paste { before } => self.paste(before, cmd, ctx, fx),
            Action::Join => self.join(n, ctx),
            Action::ReplaceChar(c) => self.replace_char(c, n, ctx),
            Action::ToggleCaseChar => self.toggle_case_chars(n, ctx),
            Action::Increment(d) => self.increment(d * n as i64, ctx),
            Action::Undo | Action::Redo => {
                let mut done = 0;
                for _ in 0..n {
                    let r = if a == Action::Undo { ctx.doc.undo() } else { ctx.doc.redo() };
                    match r {
                        Some(mut s) => {
                            s.clamp(ctx.len());
                            if a == Action::Redo
                                && let Some(p) = ctx.doc.last_edit_start()
                            {
                                s = Selection::point(p.min(ctx.len()));
                            }
                            *ctx.sel = s;
                            done += 1;
                        }
                        None => break,
                    }
                }
                if done == 0 {
                    fx.push(Effect::Message(
                        if a == Action::Undo { "Already at oldest change" } else { "Already at newest change" }.into(),
                    ));
                }
            }
            Action::Repeat => {
                let Some(mut lc) = self.last_change.clone() else { return };
                if cmd.count.is_some() {
                    lc.count = cmd.count;
                    if let Some(l) = self.last_change.as_mut() {
                        l.count = cmd.count;
                    }
                }
                let keys = parser::keys_with_prefix(cmd.register.or(lc.register), lc.count, &lc.body);
                self.dot_replaying = true;
                self.replay_depth += 1;
                for k in keys {
                    let more = self.handle_key(k, ctx);
                    fx.extend(more);
                }
                self.replay_depth -= 1;
                self.dot_replaying = false;
            }
            Action::Visual | Action::VisualLine => {
                let want = if a == Action::Visual { Mode::Visual } else { Mode::VisualLine };
                if self.mode == want {
                    self.remember_visual(ctx);
                    self.mode = Mode::Normal;
                    ctx.sel.transform(|r| Range::point(r.head));
                } else {
                    self.mode = want;
                }
            }
            Action::Escape => {
                if self.is_visual() {
                    self.remember_visual(ctx);
                    self.mode = Mode::Normal;
                    ctx.sel.transform(|r| Range::point(r.head));
                } else {
                    ctx.sel.collapse_to_primary();
                }
            }
            Action::CommandLine => {
                if self.is_visual() {
                    self.remember_visual(ctx);
                    self.mode = Mode::Normal;
                    ctx.sel.transform(|r| Range::point(r.head));
                    fx.push(Effect::OpenCommandLine("'<,'>".into()));
                } else if n > 1 {
                    fx.push(Effect::OpenCommandLine(format!(".,.+{}", n - 1)));
                } else {
                    fx.push(Effect::OpenCommandLine(String::new()));
                }
            }
            Action::Search { forward } => fx.push(Effect::OpenSearch { forward }),
            Action::RecordMacro(r) => {
                self.macro_rec = Some((r, Vec::new()));
            }
            Action::StopRecord => {}
            Action::PlayMacro(r) => self.play_macro(r, n, ctx, fx),
            Action::ScrollCenter => fx.push(Effect::Scroll(Scroll::CursorCenter)),
            Action::ScrollTop => fx.push(Effect::Scroll(Scroll::CursorTop)),
            Action::ScrollBottom => fx.push(Effect::Scroll(Scroll::CursorBottom)),
            Action::ScrollLineDown => fx.push(Effect::Scroll(Scroll::LinesDown(n))),
            Action::ScrollLineUp => fx.push(Effect::Scroll(Scroll::LinesUp(n))),
            Action::Window(w) => fx.push(Effect::Window(w)),
            Action::NextTab => fx.push(Effect::NextTab),
            Action::PrevTab => fx.push(Effect::PrevTab),
            Action::GotoDefinition => fx.push(Effect::Lsp(LspRequest::Definition)),
            Action::References => fx.push(Effect::Lsp(LspRequest::References)),
            Action::Hover => fx.push(Effect::Lsp(LspRequest::Hover)),
            Action::Rename => fx.push(Effect::Lsp(LspRequest::Rename)),
            Action::CodeAction => fx.push(Effect::Lsp(LspRequest::CodeAction)),
            Action::WriteQuit => fx.push(Effect::Command("x".into())),
            Action::QuitForce => fx.push(Effect::Command("q!".into())),
            Action::AddNextMatch => {
                if self.is_visual() {
                    let p = ctx.sel.primary();
                    let needle = rope.slice(p.from()..p.to_inclusive(len)).to_string();
                    if !ops::add_next_occurrence(ctx, &needle, true) {
                        fx.push(Effect::Message("No more matches".into()));
                    }
                } else if let Some((s, e)) = mv::word_at(&rope, ctx.sel.primary().head) {
                    ctx.sel.set_primary(Range::new(s, e - 1));
                    self.mode = Mode::Visual;
                }
            }
            Action::SwapEnds => ctx.sel.transform(|r| Range::new(r.head, r.anchor)),
            Action::SelectObject { kind, around } => self.select_object(kind, around, ctx),
        }
    }

    fn is_change(cmd: &Cmd) -> bool {
        match cmd.kind {
            CmdKind::Move(_) => false,
            CmdKind::Operate(op, _) => op != Operator::Yank,
            CmdKind::Act(a) => matches!(
                a,
                Action::Insert
                    | Action::Append
                    | Action::InsertLineStart
                    | Action::AppendLineEnd
                    | Action::OpenBelow
                    | Action::OpenAbove
                    | Action::ReplaceMode
                    | Action::Paste { .. }
                    | Action::Join
                    | Action::ReplaceChar(_)
                    | Action::ToggleCaseChar
                    | Action::Increment(_)
            ),
        }
    }

    fn execute(&mut self, cmd: Cmd, keys: &[Key], ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        let was_visual = self.is_visual();
        let change = Self::is_change(&cmd);
        let record_dot = change && !was_visual && !self.dot_replaying;
        if change {
            self.open_group(ctx);
        }
        match cmd.kind {
            CmdKind::Move(m) => self.do_motion(m, cmd.count, ctx, fx),
            CmdKind::Operate(op, target) => self.do_operator(op, target, &cmd, ctx, fx),
            CmdKind::Act(a) => self.do_action(a, &cmd, ctx, fx),
        }
        let (register, count, body) = parser::split_prefix(keys);
        let rec = RecordedChange { register, count, body };
        if change {
            if matches!(self.mode, Mode::Insert | Mode::Replace) {
                if record_dot {
                    self.change_rec = Some(rec);
                }
            } else {
                self.close_group(ctx);
                if record_dot {
                    self.last_change = Some(rec);
                }
            }
        }
        match self.mode {
            Mode::Normal => Self::clamp_normal(ctx),
            Mode::Visual | Mode::VisualLine => Self::clamp_visual(ctx),
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Insert mode
    // ------------------------------------------------------------------

    fn leave_insert(&mut self, ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        if let Some(rep) = self.insert_repeat.take() {
            let keys: Vec<Key> = self.insert_keys.iter().copied().filter(|k| !is_esc(*k)).collect();
            self.replaying_insert = true;
            for _ in 0..rep.times {
                match rep.kind {
                    Some(Action::OpenBelow) => self.open_line(ctx, true),
                    Some(Action::OpenAbove) => self.open_line(ctx, false),
                    _ => {}
                }
                for k in &keys {
                    self.insert_key(*k, ctx, fx);
                }
            }
            self.replaying_insert = false;
        }
        self.insert_keys.clear();
        self.insert_reg_pending = false;
        self.mode = Mode::Normal;
        let rope = ctx.doc.rope().clone();
        ctx.sel.transform(|r| Range::point(mv::left(&rope, r.head, 1)));
        Self::clamp_normal(ctx);
        self.close_group(ctx);
        if let Some(rec) = self.change_rec.take() {
            self.last_change = Some(rec);
        }
        *ctx.sticky_col = None;
    }

    fn insert_key(&mut self, key: Key, ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        if !self.replaying_insert {
            self.insert_keys.push(key);
            if !self.dot_replaying
                && let Some(rec) = self.change_rec.as_mut()
            {
                rec.body.push(key);
            }
        }
        if self.insert_reg_pending {
            self.insert_reg_pending = false;
            if let Some(c) = key.printable()
                && let Some(v) = ctx.registers.get(c)
            {
                ops::insert_text(ctx, &v.text());
            }
            return;
        }
        if is_esc(key) {
            self.leave_insert(ctx, fx);
            return;
        }
        let rope = ctx.doc.rope().clone();
        match (key.code, key.mods.ctrl) {
            (KeyCode::Enter, _) => ops::newline(ctx),
            (KeyCode::Backspace, _) | (KeyCode::Char('h'), true) => {
                if self.mode == Mode::Replace {
                    ctx.sel.transform(|r| Range::point(mv::left(&rope, r.head, 1)));
                } else {
                    ops::backspace(ctx);
                }
            }
            (KeyCode::Delete, _) => ops::delete_forward(ctx),
            (KeyCode::Tab, _) => {
                let unit = ctx.indent_unit();
                ops::insert_text(ctx, &unit);
            }
            (KeyCode::Char('w'), true) => ops::delete_word_back(ctx),
            (KeyCode::Char('u'), true) => ops::delete_to_line_start(ctx),
            (KeyCode::Char('r'), true) => self.insert_reg_pending = true,
            (KeyCode::Char('t'), true) | (KeyCode::Char('d'), true) => {
                let lines: Vec<(usize, usize)> = ctx
                    .sel
                    .ranges()
                    .iter()
                    .map(|r| {
                        let l = rope.char_to_line(r.head.min(rope.len_chars()));
                        (l, l)
                    })
                    .collect();
                ops::shift_lines(ctx, &lines, key.code == KeyCode::Char('d'), 1);
            }
            (KeyCode::Left, _) => ctx.sel.transform(|r| Range::point(mv::left(&rope, r.head, 1))),
            (KeyCode::Right, _) => ctx.sel.transform(|r| Range::point(mv::right(&rope, r.head, 1, true))),
            (KeyCode::Up, _) | (KeyCode::Down, _) => {
                let tw = ctx.settings.tab_width;
                let d = if key.code == KeyCode::Up { -1 } else { 1 };
                ctx.sel.transform(|r| {
                    Range::point(mv::vertical(&rope, r.head, d, text::visual_col(&rope, r.head, tw), tw))
                });
            }
            (KeyCode::Home, _) => {
                ctx.sel.transform(|r| Range::point(text::line_start(&rope, rope.char_to_line(r.head))))
            }
            (KeyCode::End, _) => ctx.sel.transform(|r| Range::point(text::line_end(&rope, rope.char_to_line(r.head)))),
            _ => {
                if let Some(c) = key.printable() {
                    if self.mode == Mode::Replace {
                        let len = rope.len_chars();
                        let items = ctx
                            .sel
                            .ranges()
                            .iter()
                            .map(|r| {
                                let h = r.head;
                                let end = if h < len && rope.char(h) != '\n' { h + 1 } else { h };
                                (Change::replace(h, end, c.to_string()), 1)
                            })
                            .collect();
                        ctx.apply_with_cursors(items);
                    } else {
                        ops::insert_text(ctx, &c.to_string());
                    }
                }
            }
        }
    }
}

impl InputEngine for VimEngine {
    fn handle_key(&mut self, key: Key, ctx: &mut EditCtx) -> Vec<Effect> {
        let mut fx = Vec::new();
        if self.replay_depth == 0
            && let Some((_, keys)) = self.macro_rec.as_mut()
        {
            keys.push(key);
        }
        match self.mode {
            Mode::Insert | Mode::Replace => self.insert_key(key, ctx, &mut fx),
            _ => {
                // `q` ends macro recording.
                if self.pending.is_empty() && key == Key::char('q') && self.macro_rec.is_some() {
                    let (reg, mut keys) = self.macro_rec.take().unwrap();
                    keys.pop();
                    let text: String = keys.iter().map(|k| k.to_string()).collect();
                    ctx.registers.set(reg, RegisterValue::new(text, false));
                    return fx;
                }
                self.pending.push(key);
                let visual = self.is_visual();
                match parser::parse(&self.pending, visual) {
                    Parse::More => {}
                    Parse::Invalid => self.pending.clear(),
                    Parse::Done(cmd) => {
                        let keys = std::mem::take(&mut self.pending);
                        self.execute(cmd, &keys, ctx, &mut fx);
                    }
                }
            }
        }
        fx
    }

    fn mode_name(&self) -> &'static str {
        match self.mode {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Replace => "REPLACE",
            Mode::Visual => "VISUAL",
            Mode::VisualLine => "V-LINE",
        }
    }

    fn cursor_style(&self) -> CursorStyle {
        match self.mode {
            Mode::Insert => CursorStyle::Bar,
            Mode::Replace => CursorStyle::Underline,
            _ => CursorStyle::Block,
        }
    }

    fn selection_kind(&self) -> SelectionKind {
        match self.mode {
            Mode::Visual => SelectionKind::Inclusive,
            Mode::VisualLine => SelectionKind::Lines,
            _ => SelectionKind::CursorOnly,
        }
    }

    fn pending_keys(&self) -> String {
        self.pending.iter().map(|k| k.to_string()).collect()
    }

    fn is_inserting(&self) -> bool {
        self.mode == Mode::Insert
    }

    fn on_blur(&mut self, ctx: &mut EditCtx) {
        self.pending.clear();
        match self.mode {
            Mode::Insert | Mode::Replace => {
                let mut fx = Vec::new();
                self.insert_repeat = None;
                self.leave_insert(ctx, &mut fx);
            }
            Mode::Visual | Mode::VisualLine => {
                self.mode = Mode::Normal;
                ctx.sel.transform(|r| Range::point(r.head));
            }
            Mode::Normal => {}
        }
        self.close_group(ctx);
    }

    fn on_mouse_selection(&mut self, selecting: bool, ctx: &mut EditCtx) {
        self.pending.clear();
        if selecting {
            if matches!(self.mode, Mode::Insert | Mode::Replace) {
                let sel = ctx.sel.clone();
                let mut fx = Vec::new();
                self.insert_repeat = None;
                self.leave_insert(ctx, &mut fx);
                *ctx.sel = sel;
            }
            if !self.is_visual() {
                self.mode = Mode::Visual;
            }
            Self::clamp_visual(ctx);
        } else {
            if self.is_visual() {
                self.mode = Mode::Normal;
            }
            if self.mode == Mode::Normal {
                Self::clamp_normal(ctx);
            }
        }
    }

    fn recording(&self) -> Option<char> {
        self.macro_rec.as_ref().map(|(r, _)| *r)
    }
}
