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
use ez_core::{Change, Key, KeyCode, Range, Selection, Transaction, movement as mv, text, textobject as to};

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
    VisualBlock,
}

/// The size of the Visual area a change was made on, so `.` can apply it
/// to an area of the same size at the cursor.
#[derive(Debug, Clone, Copy)]
enum VisualRepeat {
    /// Char-wise: on one line `last` is the number of extra chars; across
    /// lines it is the char column the area ended at.
    Chars {
        lines: usize,
        last: usize,
    },
    Lines(usize),
    Block {
        lines: usize,
        width: usize,
        dollar: bool,
    },
}

#[derive(Debug, Clone, Default)]
struct RecordedChange {
    register: Option<char>,
    count: Option<usize>,
    body: Vec<Key>,
    visual: Option<VisualRepeat>,
}

/// One line of a Visual-Block selection: `[start, end)` and whether the
/// line ends before the block's left column.
#[derive(Debug, Clone, Copy)]
struct BlockSpan {
    line: usize,
    start: usize,
    end: usize,
    short: bool,
}

/// Where the cursor goes when a block insert (`I`, `A`, `c`) ends.
#[derive(Debug, Clone, Copy)]
enum BlockReturn {
    /// `(line, char column)`: the block's top-left corner (`I`, `A`).
    Corner(usize, usize),
    /// Stay on the first line's cursor (`c`).
    First,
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
    /// Visual-Block anchor (char offset); the head is the primary head.
    block_anchor: usize,
    /// Visual-Block extends to the end of every line (`$`).
    block_dollar: bool,
    block_return: Option<BlockReturn>,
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
            block_anchor: 0,
            block_dollar: false,
            block_return: None,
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
        matches!(self.mode, Mode::Visual | Mode::VisualLine | Mode::VisualBlock)
    }

    // ------------------------------------------------------------------
    // Visual-Block mode
    // ------------------------------------------------------------------

    /// `(top line, bottom line, left column, right column)` of the block,
    /// in visual (tab-expanded) columns, right inclusive.
    fn block_bounds(&self, ctx: &EditCtx) -> (usize, usize, usize, usize) {
        let rope = ctx.doc.rope();
        let tw = ctx.settings.tab_width;
        let len = rope.len_chars();
        let a = self.block_anchor.min(len);
        let h = ctx.sel.primary().head.min(len);
        let (al, hl) = (rope.char_to_line(a), rope.char_to_line(h));
        let (av, hv) = (text::visual_col(rope, a, tw), text::visual_col(rope, h, tw));
        (al.min(hl), al.max(hl), av.min(hv), av.max(hv))
    }

    fn block_spans(&self, ctx: &EditCtx) -> Vec<BlockSpan> {
        let (top, bot, left, right) = self.block_bounds(ctx);
        let rope = ctx.doc.rope();
        let tw = ctx.settings.tab_width;
        (top..=bot)
            .map(|line| {
                let le = text::line_end(rope, line);
                let width = text::visual_col(rope, le, tw);
                let start = text::pos_at_visual_col(rope, line, left, tw);
                let end =
                    if self.block_dollar { le } else { (text::pos_at_visual_col(rope, line, right, tw) + 1).min(le) };
                BlockSpan { line, start, end: end.max(start), short: width < left }
            })
            .collect()
    }

    /// Rebuild the selection (one range per line) from the block anchor and
    /// the primary head.
    fn sync_block(&self, ctx: &mut EditCtx) {
        let head = ctx.sel.primary().head.min(ctx.len());
        let hl = ctx.doc.rope().char_to_line(head);
        let mut ranges = Vec::new();
        let mut primary = 0;
        for s in self.block_spans(ctx) {
            if s.line == hl {
                primary = ranges.len();
                let other = if s.end <= s.start {
                    head
                } else if head <= s.start {
                    s.end - 1
                } else {
                    s.start
                };
                ranges.push(Range::new(other, head));
            } else if s.end > s.start {
                ranges.push(Range::new(s.start, s.end - 1));
            }
        }
        *ctx.sel = Selection::new(ranges, primary);
    }

    /// Clamp a position to the last char of its line (Normal-mode rule).
    fn clamp_to_line(ctx: &EditCtx, pos: usize) -> usize {
        let rope = ctx.doc.rope();
        let pos = pos.min(rope.len_chars());
        let line = rope.char_to_line(pos);
        let (ls, le) = (text::line_start(rope, line), text::line_end(rope, line));
        if pos >= le && le > ls { le - 1 } else { pos }
    }

    /// Leave any Visual mode, remembering the area for `'<` / `'>` / `gv`.
    fn exit_visual(&mut self, ctx: &mut EditCtx) {
        self.remember_visual(ctx);
        if self.mode == Mode::VisualBlock {
            *ctx.sel = Selection::point(ctx.sel.primary().head);
        } else {
            ctx.sel.transform(|r| Range::point(r.head));
        }
        self.mode = Mode::Normal;
    }

    fn visual_region(&self, ctx: &EditCtx) -> Option<VisualRepeat> {
        let rope = ctx.doc.rope();
        let len = rope.len_chars();
        let p = ctx.sel.primary();
        let (a, b) = (rope.char_to_line(p.from().min(len)), rope.char_to_line(p.to().min(len)));
        match self.mode {
            Mode::Visual if a == b => Some(VisualRepeat::Chars { lines: 0, last: p.to() - p.from() }),
            Mode::Visual => {
                Some(VisualRepeat::Chars { lines: b - a, last: p.to().min(len) - text::line_start(rope, b) })
            }
            Mode::VisualLine => Some(VisualRepeat::Lines(b - a)),
            Mode::VisualBlock => {
                let (top, bot, left, right) = self.block_bounds(ctx);
                Some(VisualRepeat::Block { lines: bot - top, width: right - left, dollar: self.block_dollar })
            }
            _ => None,
        }
    }

    /// Select an area of the recorded size starting at the cursor (for `.`).
    fn reselect(&mut self, v: VisualRepeat, ctx: &mut EditCtx) {
        let rope = ctx.doc.rope().clone();
        let tw = ctx.settings.tab_width;
        let head = ctx.sel.primary().head.min(rope.len_chars());
        let line = rope.char_to_line(head);
        let last_line = text::line_count(&rope) - 1;
        let at_col = |l: usize, col: usize| {
            let ls = text::line_start(&rope, l);
            ls + col.min(text::line_len(&rope, l).saturating_sub(1))
        };
        match v {
            VisualRepeat::Chars { lines: 0, last } => {
                let end = Self::clamp_to_line(ctx, head + last).max(head);
                *ctx.sel = Selection::single(Range::new(head, end));
                self.mode = Mode::Visual;
            }
            VisualRepeat::Chars { lines, last } => {
                let end = at_col((line + lines).min(last_line), last);
                *ctx.sel = Selection::single(Range::new(head, end));
                self.mode = Mode::Visual;
            }
            VisualRepeat::Lines(n) => {
                let end = text::line_start(&rope, (line + n).min(last_line));
                *ctx.sel = Selection::single(Range::new(head, end));
                self.mode = Mode::VisualLine;
            }
            VisualRepeat::Block { lines, width, dollar } => {
                let l2 = (line + lines).min(last_line);
                let col = text::visual_col(&rope, head, tw) + width;
                let h2 = Self::clamp_to_line(ctx, text::pos_at_visual_col(&rope, l2, col, tw));
                self.block_anchor = head;
                self.block_dollar = dollar;
                self.mode = Mode::VisualBlock;
                *ctx.sel = Selection::point(h2);
                self.sync_block(ctx);
            }
        }
    }

    fn block_operator(&mut self, op: Operator, target: Target, cmd: &Cmd, ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        if target == (Target::VisualLines { eol: true }) {
            self.block_dollar = true;
        }
        let spans = self.block_spans(ctx);
        let top_left = spans[0].start;
        if target == Target::Line || op == Operator::Comment {
            // `S`, `R` and `gc` work on whole lines.
            let rope = ctx.doc.rope();
            let last = text::line_start(rope, spans[spans.len() - 1].line);
            *ctx.sel = Selection::single(Range::new(top_left, last));
            self.mode = Mode::VisualLine;
            self.do_operator(op, target, cmd, ctx, fx);
            return;
        }
        self.remember_visual(ctx);
        self.mode = Mode::Normal;
        *ctx.sticky_col = None;
        let rope = ctx.doc.rope().clone();
        let parts: Vec<String> = spans.iter().map(|s| rope.slice(s.start..s.end).to_string()).collect();
        let value = RegisterValue { parts, linewise: false, blockwise: true };
        // Undo restores a single cursor at the corner, not the block.
        let corner = Selection::point(top_left);
        *ctx.sel = corner.clone();
        let apply = |ctx: &mut EditCtx, changes: Vec<Change>| {
            let tx = Transaction::from_changes(changes);
            *ctx.sel = ctx.doc.apply_with_selection(tx, &corner, corner.clone());
        };
        match op {
            Operator::Yank => {
                ctx.registers.yank(cmd.register, value);
            }
            Operator::Delete => {
                ctx.registers.delete(cmd.register, value);
                let changes =
                    spans.iter().filter(|s| s.end > s.start).map(|s| Change::delete(s.start, s.end)).collect();
                apply(ctx, changes);
            }
            Operator::Change => {
                ctx.registers.delete(cmd.register, value);
                let items: Vec<(Change, usize)> =
                    spans.iter().filter(|s| !s.short).map(|s| (Change::delete(s.start, s.end), 0)).collect();
                ctx.apply_with_cursors(items);
                self.block_return = Some(BlockReturn::First);
                self.enter_insert(ctx);
            }
            Operator::Indent | Operator::Dedent => {
                let times = cmd.count1();
                let tw = ctx.settings.tab_width.max(1);
                let unit = ctx.indent_unit();
                let mut changes = Vec::new();
                for s in spans.iter().filter(|s| !s.short) {
                    let le = text::line_end(&rope, s.line);
                    if op == Operator::Indent {
                        // Text from the first non-blank at or after the
                        // block's left edge moves right.
                        let mut p = s.start;
                        while p < le && matches!(rope.char(p), ' ' | '\t') {
                            p += 1;
                        }
                        if p < le {
                            changes.push(Change::insert(p, unit.repeat(times)));
                        }
                    } else {
                        // Remove whitespace that starts at the left edge.
                        let (mut p, mut width) = (s.start, 0);
                        while p < le && width < tw * times {
                            match rope.char(p) {
                                ' ' => width += 1,
                                '\t' => width += tw,
                                _ => break,
                            }
                            p += 1;
                        }
                        if p > s.start {
                            changes.push(Change::delete(s.start, p));
                        }
                    }
                }
                apply(ctx, changes);
            }
            Operator::Upper | Operator::Lower | Operator::ToggleCase => {
                let changes = spans
                    .iter()
                    .filter(|s| s.end > s.start)
                    .map(|s| {
                        let t = rope.slice(s.start..s.end).to_string();
                        let new = match op {
                            Operator::Upper => t.to_uppercase(),
                            Operator::Lower => t.to_lowercase(),
                            _ => toggle_case(&t),
                        };
                        Change::replace(s.start, s.end, new)
                    })
                    .collect();
                apply(ctx, changes);
            }
            Operator::Comment => unreachable!("handled line-wise above"),
        }
    }

    /// Visual `I` / `A`. In block mode the insert happens on every line of
    /// the block (multi-cursor); `A` pads short lines with spaces.
    fn visual_insert(&mut self, append: bool, ctx: &mut EditCtx) {
        let rope = ctx.doc.rope().clone();
        let len = rope.len_chars();
        if self.mode != Mode::VisualBlock {
            let p = ctx.sel.primary();
            let line_mode = self.mode == Mode::VisualLine;
            self.exit_visual(ctx);
            let pos = match (append, line_mode) {
                (false, false) => p.from(),
                (false, true) => text::line_start(&rope, rope.char_to_line(p.from().min(len))),
                (true, false) => p.to_inclusive_in(&rope),
                (true, true) => text::line_end(&rope, rope.char_to_line(p.to().min(len))),
            };
            *ctx.sel = Selection::point(pos);
            self.enter_insert(ctx);
            return;
        }
        let tw = ctx.settings.tab_width;
        let (_, _, _, right) = self.block_bounds(ctx);
        let spans = self.block_spans(ctx);
        let top = spans[0];
        self.remember_visual(ctx);
        let items: Vec<(Change, usize)> = spans
            .iter()
            .filter_map(|s| {
                let le = text::line_end(&rope, s.line);
                if !append {
                    return (!s.short).then(|| (Change::insert(s.start, ""), 0));
                }
                if self.block_dollar {
                    return Some((Change::insert(le, ""), 0));
                }
                let width = text::visual_col(&rope, le, tw);
                if width <= right {
                    let pad = " ".repeat(right + 1 - width);
                    let n = pad.len();
                    Some((Change::insert(le, pad), n))
                } else {
                    Some((Change::insert(s.end, ""), 0))
                }
            })
            .collect();
        self.mode = Mode::Normal;
        *ctx.sticky_col = None;
        *ctx.sel = Selection::point(top.start);
        ctx.apply_with_cursors(items);
        self.block_return = Some(BlockReturn::Corner(top.line, top.start - text::line_start(&rope, top.line)));
        self.enter_insert(ctx);
    }

    /// Paste a block register as a rectangle at the cursor.
    fn paste_block(&mut self, val: &RegisterValue, before: bool, n: usize, ctx: &mut EditCtx) {
        let rope = ctx.doc.rope().clone();
        let tw = ctx.settings.tab_width;
        let len = rope.len_chars();
        let head = ctx.sel.primary().head.min(len);
        let line = rope.char_to_line(head);
        let le = text::line_end(&rope, line);
        let col = if !before && head < le {
            text::visual_col(&rope, head + 1, tw)
        } else {
            text::visual_col(&rope, head, tw)
        };
        let w = |s: &str| s.chars().map(text::char_width).sum::<usize>();
        let width = val.parts.iter().map(|p| w(p)).max().unwrap_or(0);
        let last_line = text::line_count(&rope) - 1;
        let mut changes = Vec::new();
        let mut tail = String::new();
        let mut cursor = head;
        for (i, part) in val.parts.iter().enumerate() {
            let pad = " ".repeat(width - w(part));
            let mut chunk = String::new();
            for k in 0..n {
                chunk.push_str(part);
                if k + 1 < n {
                    chunk.push_str(&pad);
                }
            }
            let l = line + i;
            if l > last_line {
                tail.push('\n');
                tail.push_str(&" ".repeat(col));
                tail.push_str(&chunk);
                continue;
            }
            let lend = text::line_end(&rope, l);
            let lw = text::visual_col(&rope, lend, tw);
            let (at, prefix) = if lw < col {
                (lend, " ".repeat(col - lw))
            } else {
                (text::pos_at_visual_col(&rope, l, col, tw), String::new())
            };
            if i == 0 {
                cursor = at + prefix.len();
            }
            let suffix = if at < lend { pad } else { String::new() };
            changes.push(Change::insert(at, format!("{prefix}{chunk}{suffix}")));
        }
        if !tail.is_empty() {
            let end = text::line_end(&rope, last_line);
            changes.push(Change::insert(end, tail));
        }
        let before_sel = ctx.sel.clone();
        let tx = Transaction::from_changes(changes);
        *ctx.sel = ctx.doc.apply_with_selection(tx, &before_sel, Selection::point(cursor));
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
            Range::point(text::grapheme_start(&rope, h))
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
                if le > ls { text::grapheme_start(rope, le - 1) } else { ls }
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
            Motion::Mark { name, exact } => {
                let name = if name == '`' { '\'' } else { name };
                if name.is_ascii_uppercase() {
                    // Global marks are resolved by the front-end.
                    return None;
                }
                let Some(p) = ctx.doc.mark(name) else {
                    if primary {
                        fx.push(Effect::Error("E20: Mark not set".into()));
                    }
                    return None;
                };
                let p = p.min(len);
                if exact { p } else { text::first_non_blank(rope, rope.char_to_line(p)) }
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

    /// A cursor movement command: handles jumps (jump list and `''`),
    /// global marks and Visual-Block mode around [`Self::do_motion`].
    fn move_cmd(&mut self, m: Motion, count: Option<usize>, ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        let old = ctx.sel.primary().head;
        if let Motion::Mark { name, exact } = m
            && name.is_ascii_uppercase()
        {
            fx.push(Effect::PushJump(old));
            fx.push(Effect::GotoGlobalMark { mark: name, exact });
            return;
        }
        let fx_start = fx.len();
        let moved = if self.mode == Mode::VisualBlock {
            self.block_motion(m, count, ctx, fx)
        } else {
            self.do_motion(m, count, ctx, fx)
        };
        if m.is_jump() && moved {
            ctx.doc.set_mark('\'', old);
            fx.insert(fx_start, Effect::PushJump(old));
        }
    }

    fn block_motion(&mut self, m: Motion, count: Option<usize>, ctx: &mut EditCtx, fx: &mut Vec<Effect>) -> bool {
        let head = ctx.sel.primary().head;
        let target = self.motion_target(ctx, head, m, count, false, true, fx);
        let t = Self::clamp_to_line(ctx, target.unwrap_or(head));
        let vertical = matches!(
            m,
            Motion::Up | Motion::Down | Motion::HalfPageDown | Motion::HalfPageUp | Motion::PageDown | Motion::PageUp
        );
        if m == Motion::LineEnd {
            self.block_dollar = true;
        } else if !vertical {
            self.block_dollar = false;
        }
        if !vertical && m != Motion::LineEnd {
            *ctx.sticky_col = None;
        }
        *ctx.sel = Selection::point(t);
        self.sync_block(ctx);
        target.is_some()
    }

    /// Move every cursor; returns whether the primary cursor's motion
    /// succeeded.
    fn do_motion(&mut self, m: Motion, count: Option<usize>, ctx: &mut EditCtx, fx: &mut Vec<Effect>) -> bool {
        let ranges: Vec<Range> = ctx.sel.ranges().to_vec();
        let primary = ctx.sel.primary_index();
        let visual = self.is_visual();
        let mut out = Vec::with_capacity(ranges.len());
        let mut ok = false;
        for (i, r) in ranges.iter().enumerate() {
            let target = self.motion_target(ctx, r.head, m, count, false, i == primary, fx);
            if i == primary {
                ok = target.is_some();
            }
            let t = target.unwrap_or(r.head);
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
        ok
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
            Target::Visual | Target::VisualLines { .. } => None,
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
                    let end = if text::char_at(&rope, hi) == Some('\n') {
                        hi
                    } else {
                        text::next_grapheme(&rope, hi).min(len)
                    };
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
                    OpRange { start: r.from(), end: r.to_inclusive_in(rope), linewise: false, head: r.from() }
                }
            })
            .collect()
    }

    /// Record the Visual area for `:'<,'>` and the `<` / `>` marks.
    fn remember_visual(&mut self, ctx: &mut EditCtx) {
        let rope = ctx.doc.rope();
        let len = rope.len_chars();
        let p = ctx.sel.primary();
        let (from, to) = if self.mode == Mode::VisualBlock {
            let a = self.block_anchor.min(len);
            (a.min(p.head), a.max(p.head))
        } else {
            (p.from().min(len), p.to().min(len))
        };
        let (a, b) = (rope.char_to_line(from), rope.char_to_line(to));
        let (from, to) = if self.mode == Mode::VisualLine {
            let le = text::line_end(rope, b);
            (text::line_start(rope, a), if le > text::line_start(rope, b) { le - 1 } else { le })
        } else {
            (from, to)
        };
        self.last_visual_lines = Some((a, b));
        ctx.doc.set_mark('<', from);
        ctx.doc.set_mark('>', to);
    }

    fn do_operator(&mut self, op: Operator, target: Target, cmd: &Cmd, ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        if self.mode == Mode::VisualBlock {
            self.block_operator(op, target, cmd, ctx, fx);
            return;
        }
        let visual = self.is_visual();
        let ranges: Vec<OpRange> = if visual {
            self.remember_visual(ctx);
            self.visual_ranges(ctx, matches!(target, Target::Line | Target::VisualLines { .. }))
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
                ctx.registers.yank(register, RegisterValue { parts, linewise, blockwise: false });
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
                ctx.registers.delete(register, RegisterValue { parts, linewise, blockwise: false });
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
            Operator::Comment => {
                let spans: Vec<(usize, usize)> = ranges
                    .iter()
                    .map(|r| (rope.char_to_line(r.start), rope.char_to_line(r.end.saturating_sub(1).max(r.start))))
                    .collect();
                // The cursor stays put when it is on the first line, else it
                // goes to the first line of the range (like other operators).
                let cursors: Vec<Range> = ranges
                    .iter()
                    .map(|r| {
                        let first = rope.char_to_line(r.start);
                        if rope.char_to_line(r.head.min(len)) == first {
                            Range::point(r.head)
                        } else {
                            Range::point(text::first_non_blank(&rope, first))
                        }
                    })
                    .collect();
                *ctx.sel = Selection::new(cursors, primary);
                if let Err(e) = ops::toggle_comment(ctx, &spans) {
                    fx.push(Effect::Message(e.into()));
                }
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

        if val.blockwise && !self.is_visual() && ranges.len() == 1 {
            self.paste_block(&val, before, n, ctx);
            return;
        }

        if self.is_visual() {
            // Replace the selection with the register contents.
            let block = self.mode == Mode::VisualBlock;
            if block {
                self.remember_visual(ctx);
            }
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
                .collect::<Vec<_>>();
            ctx.registers.delete(None, RegisterValue { parts: deleted, linewise: line_sel, blockwise: false });
            if block && let Some(first) = vr.first() {
                *ctx.sel = Selection::point(first.start);
            }
            ctx.apply_with_cursors(items);
            if block {
                let first = ctx.sel.ranges()[0];
                *ctx.sel = Selection::single(first);
            }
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
        if self.mode == Mode::VisualBlock {
            let (top, bot, _, _) = self.block_bounds(ctx);
            self.remember_visual(ctx);
            *ctx.sel = Selection::single(Range::new(text::line_start(&rope, top), text::line_start(&rope, bot)));
            self.mode = Mode::Visual;
        }
        if self.is_visual() {
            self.remember_visual(ctx);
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
        if self.mode == Mode::VisualBlock {
            let spans = self.block_spans(ctx);
            self.remember_visual(ctx);
            let items: Vec<Change> = spans
                .iter()
                .filter(|s| s.end > s.start)
                .map(|s| Change::replace(s.start, s.end, c.to_string().repeat(s.end - s.start)))
                .collect();
            let corner = Selection::point(spans[0].start);
            *ctx.sel = ctx.doc.apply_with_selection(Transaction::from_changes(items), &corner, corner.clone());
            self.mode = Mode::Normal;
            return;
        }
        if self.is_visual() {
            self.remember_visual(ctx);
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
        if self.mode == Mode::VisualBlock {
            return;
        }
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
                if let Some(v) = lc.visual {
                    ctx.sel.collapse_to_primary();
                    self.reselect(v, ctx);
                }
                self.dot_replaying = true;
                self.replay_depth += 1;
                for k in keys {
                    let more = self.handle_key(k, ctx);
                    fx.extend(more);
                }
                self.replay_depth -= 1;
                self.dot_replaying = false;
            }
            Action::Visual | Action::VisualLine | Action::VisualBlock => {
                let want = match a {
                    Action::Visual => Mode::Visual,
                    Action::VisualLine => Mode::VisualLine,
                    _ => Mode::VisualBlock,
                };
                if self.mode == want {
                    self.exit_visual(ctx);
                } else if want == Mode::VisualBlock {
                    let p = ctx.sel.primary();
                    self.block_anchor = if self.is_visual() { p.anchor } else { p.head };
                    self.block_dollar = false;
                    self.mode = Mode::VisualBlock;
                    *ctx.sel = Selection::point(p.head);
                    self.sync_block(ctx);
                } else {
                    if self.mode == Mode::VisualBlock {
                        let head = ctx.sel.primary().head;
                        *ctx.sel = Selection::single(Range::new(self.block_anchor, head));
                    }
                    self.mode = want;
                }
            }
            Action::Escape => {
                if self.is_visual() {
                    self.exit_visual(ctx);
                } else {
                    ctx.sel.collapse_to_primary();
                }
            }
            Action::CommandLine => {
                if self.is_visual() {
                    self.exit_visual(ctx);
                    fx.push(Effect::OpenCommandLine("'<,'>".into()));
                } else if n > 1 {
                    fx.push(Effect::OpenCommandLine(format!(".,.+{}", n - 1)));
                } else {
                    fx.push(Effect::OpenCommandLine(String::new()));
                }
            }
            Action::Search { forward } => {
                // The search itself runs in the front-end; record the jump
                // origin now (a cancelled search leaves the cursor here).
                let head = ctx.sel.primary().head;
                ctx.doc.set_mark('\'', head);
                fx.push(Effect::PushJump(head));
                fx.push(Effect::OpenSearch { forward });
            }
            Action::SetMark(c) => {
                let head = ctx.sel.primary().head;
                match c {
                    'a'..='z' | '<' | '>' => ctx.doc.set_mark(c, head),
                    '\'' | '`' => ctx.doc.set_mark('\'', head),
                    'A'..='Z' => fx.push(Effect::SetGlobalMark { mark: c, pos: head }),
                    _ => fx.push(Effect::Error("E191: Argument must be a letter or forward/backward quote".into())),
                }
            }
            Action::JumpOlder => fx.push(Effect::JumpOlder(n)),
            Action::JumpNewer => fx.push(Effect::JumpNewer(n)),
            Action::VisualInsert { append } => self.visual_insert(append, ctx),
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
            Action::Fold(f) => fx.push(Effect::Fold(f)),
            Action::Jump { target, forward } => fx.push(Effect::Jump { target, forward }),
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
                    let needle = rope.slice(p.from()..p.to_inclusive_in(&rope)).to_string();
                    if !ops::add_next_occurrence(ctx, &needle, true) {
                        fx.push(Effect::Message("No more matches".into()));
                    }
                } else if let Some((s, e)) = mv::word_at(&rope, ctx.sel.primary().head) {
                    ctx.sel.set_primary(Range::new(s, e - 1));
                    self.mode = Mode::Visual;
                }
            }
            Action::SwapEnds if self.mode == Mode::VisualBlock => {
                let head = ctx.sel.primary().head;
                *ctx.sel = Selection::point(self.block_anchor);
                self.block_anchor = head;
                self.sync_block(ctx);
            }
            Action::SwapEnds => ctx.sel.transform(|r| Range::new(r.head, r.anchor)),
            Action::SwapCorners if self.mode == Mode::VisualBlock => {
                let tw = ctx.settings.tab_width;
                let head = ctx.sel.primary().head;
                let anchor = self.block_anchor.min(len);
                let (hl, al) = (rope.char_to_line(head), rope.char_to_line(anchor));
                let (hv, av) = (text::visual_col(&rope, head, tw), text::visual_col(&rope, anchor, tw));
                self.block_anchor = Self::clamp_to_line(ctx, text::pos_at_visual_col(&rope, al, hv, tw));
                let new_head = Self::clamp_to_line(ctx, text::pos_at_visual_col(&rope, hl, av, tw));
                *ctx.sel = Selection::point(new_head);
                self.sync_block(ctx);
            }
            Action::SwapCorners => ctx.sel.transform(|r| Range::new(r.head, r.anchor)),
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
                    | Action::VisualInsert { .. }
            ),
        }
    }

    fn execute(&mut self, cmd: Cmd, keys: &[Key], ctx: &mut EditCtx, fx: &mut Vec<Effect>) {
        let change = Self::is_change(&cmd);
        let record_dot = change && !self.dot_replaying;
        let visual = if record_dot { self.visual_region(ctx) } else { None };
        if change {
            self.open_group(ctx);
        }
        match cmd.kind {
            CmdKind::Move(m) => self.move_cmd(m, cmd.count, ctx, fx),
            CmdKind::Operate(op, target) => self.do_operator(op, target, &cmd, ctx, fx),
            CmdKind::Act(a) => self.do_action(a, &cmd, ctx, fx),
        }
        let (register, count, body) = parser::split_prefix(keys);
        let rec = RecordedChange { register, count, body, visual };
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
        match self.block_return.take() {
            Some(BlockReturn::Corner(line, col)) => {
                let line = line.min(text::line_count(&rope) - 1);
                let pos = text::line_start(&rope, line) + col.min(text::line_len(&rope, line));
                *ctx.sel = Selection::point(pos);
            }
            Some(BlockReturn::First) => {
                let first = ctx.sel.ranges()[0];
                *ctx.sel = Selection::single(first);
            }
            None => {}
        }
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
            Mode::VisualBlock => "V-BLOCK",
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
            Mode::Visual | Mode::VisualBlock => SelectionKind::Inclusive,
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
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock => self.exit_visual(ctx),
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
            if !matches!(self.mode, Mode::Visual | Mode::VisualLine) {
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
