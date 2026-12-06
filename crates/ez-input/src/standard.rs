//! The standard, non-modal engine used in Mouse mode: typing inserts,
//! Shift+movement selects, and familiar GUI shortcuts apply.

use ez_core::register::RegisterValue;
use ez_core::{Change, Key, KeyCode, Range, Rope, Selection, movement as mv, text};

use crate::ops::{self, EditCtx};
use crate::{CursorStyle, Effect, InputEngine, Scroll, SelectionKind};

#[derive(Debug, Default)]
pub struct StandardEngine {
    typing_group: bool,
}

impl StandardEngine {
    pub fn new() -> Self {
        Self::default()
    }

    fn end_typing(&mut self, ctx: &mut EditCtx) {
        if self.typing_group {
            ctx.doc.end_undo_group();
            self.typing_group = false;
        }
    }

    fn move_heads(ctx: &mut EditCtx, extend: bool, f: impl Fn(&Rope, usize) -> usize) {
        let rope = ctx.doc.rope().clone();
        ctx.sel.transform(|r| {
            let h = f(&rope, r.head);
            if extend { Range::new(r.anchor, h) } else { Range::point(h) }
        });
    }

    fn vertical(ctx: &mut EditCtx, delta: isize, extend: bool) {
        let rope = ctx.doc.rope().clone();
        let tw = ctx.settings.tab_width;
        let primary = ctx.sel.primary_index();
        let sticky = *ctx.sticky_col;
        let mut new_sticky = sticky;
        let ranges: Vec<Range> = ctx
            .sel
            .ranges()
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let col = if i == primary {
                    let c = sticky.unwrap_or_else(|| text::visual_col(&rope, r.head, tw));
                    new_sticky = Some(c);
                    c
                } else {
                    text::visual_col(&rope, r.head, tw)
                };
                let line = rope.char_to_line(r.head);
                let last = text::line_count(&rope) - 1;
                let h = if delta < 0 && line == 0 {
                    0
                } else if delta > 0 && line == last {
                    rope.len_chars()
                } else {
                    mv::vertical(&rope, r.head, delta, col, tw)
                };
                if extend { Range::new(r.anchor, h) } else { Range::point(h) }
            })
            .collect();
        *ctx.sel = Selection::new(ranges, primary);
        *ctx.sticky_col = new_sticky;
    }

    /// Text of each selection; empty selections copy their whole line.
    fn copy_parts(ctx: &EditCtx) -> RegisterValue {
        let rope = ctx.doc.rope();
        let all_empty = ctx.sel.ranges().iter().all(|r| r.is_empty());
        if all_empty {
            let parts = ctx
                .sel
                .ranges()
                .iter()
                .map(|r| {
                    let l = rope.char_to_line(r.head);
                    let mut t = rope.slice(text::line_start(rope, l)..text::line_end_incl(rope, l)).to_string();
                    if !t.ends_with('\n') {
                        t.push('\n');
                    }
                    t
                })
                .collect();
            RegisterValue { parts, linewise: true, blockwise: false }
        } else {
            let parts = ctx.sel.ranges().iter().map(|r| rope.slice(r.from()..r.to()).to_string()).collect();
            RegisterValue { parts, linewise: false, blockwise: false }
        }
    }

    fn cut(ctx: &mut EditCtx) {
        let val = Self::copy_parts(ctx);
        let rope = ctx.doc.rope().clone();
        let items = if val.linewise {
            ctx.sel
                .ranges()
                .iter()
                .map(|r| {
                    let l = rope.char_to_line(r.head);
                    let mut s = text::line_start(&rope, l);
                    let e = text::line_end_incl(&rope, l);
                    if e == rope.len_chars() && s > 0 && !rope.slice(s..e).to_string().ends_with('\n') {
                        s -= 1;
                    }
                    (Change::delete(s, e), 0)
                })
                .collect()
        } else {
            ctx.sel.ranges().iter().map(|r| (Change::delete(r.from(), r.to()), 0)).collect()
        };
        ctx.registers.yank(Some('+'), val);
        ctx.apply_with_cursors(items);
    }

    fn paste(ctx: &mut EditCtx) {
        let val = ctx.registers.get('+').or_else(|| ctx.registers.get('"'));
        let Some(val) = val else { return };
        let rope = ctx.doc.rope().clone();
        let ranges = ctx.sel.ranges().to_vec();
        let per_cursor = ranges.len() > 1 && val.parts.len() == ranges.len();
        let items = ranges
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let t = if per_cursor { val.parts[i].clone() } else { val.text() };
                if val.linewise && r.is_empty() {
                    let at = text::line_start(&rope, rope.char_to_line(r.head));
                    let n = t.chars().count();
                    (Change::insert(at, t), n + (r.head - at))
                } else {
                    let n = t.chars().count();
                    (Change::replace(r.from(), r.to(), t), n)
                }
            })
            .collect();
        ctx.apply_with_cursors(items);
    }

    fn move_lines(ctx: &mut EditCtx, up: bool) {
        let rope = ctx.doc.rope().clone();
        let p = ctx.sel.primary();
        let a = rope.char_to_line(p.from());
        let b = rope.char_to_line(p.to().min(rope.len_chars()));
        let last = text::line_count(&rope) - 1;
        if (up && a == 0) || (!up && b >= last) {
            return;
        }
        let block: Vec<String> = (a..=b).map(|l| text::line_text(&rope, l)).collect();
        let (s_line, e_line) = if up { (a - 1, b) } else { (a, b + 1) };
        let other = text::line_text(&rope, if up { a - 1 } else { b + 1 });
        let mut new_lines = block.clone();
        if up {
            new_lines.push(other);
        } else {
            new_lines.insert(0, other);
        }
        let s = text::line_start(&rope, s_line);
        let e = text::line_end(&rope, e_line);
        let shift: isize = if up {
            -((text::line_len(&rope, a - 1) + 1) as isize)
        } else {
            (text::line_len(&rope, b + 1) + 1) as isize
        };
        let before = ctx.sel.clone();
        let tx = ez_core::Transaction::single(Change::replace(s, e, new_lines.join("\n")));
        let after = Selection::single(Range::new(
            (p.anchor as isize + shift).max(0) as usize,
            (p.head as isize + shift).max(0) as usize,
        ));
        *ctx.sel = ctx.doc.apply_with_selection(tx, &before, after);
    }

    fn duplicate_lines(ctx: &mut EditCtx, up: bool) {
        let rope = ctx.doc.rope().clone();
        let p = ctx.sel.primary();
        let a = rope.char_to_line(p.from());
        let b = rope.char_to_line(p.to().min(rope.len_chars()));
        let block: String = (a..=b).map(|l| text::line_text(&rope, l)).collect::<Vec<_>>().join("\n");
        let at = text::line_end(&rope, b);
        let shift = if up { 0 } else { block.chars().count() + 1 };
        let before = ctx.sel.clone();
        let tx = ez_core::Transaction::single(Change::insert(at, format!("\n{block}")));
        let after = Selection::single(Range::new(p.anchor + shift, p.head + shift));
        *ctx.sel = ctx.doc.apply_with_selection(tx, &before, after);
    }
}

impl InputEngine for StandardEngine {
    fn handle_key(&mut self, key: Key, ctx: &mut EditCtx) -> Vec<Effect> {
        let mut fx = Vec::new();
        let m = key.mods;
        let shift = m.shift;
        let is_typing = key.printable().is_some();
        if !is_typing {
            self.end_typing(ctx);
        }
        let vertical_key =
            matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown) && !m.alt;
        match key.code {
            KeyCode::Char(c) if m.ctrl => match c.to_ascii_lowercase() {
                's' => fx.push(Effect::Command("w".into())),
                'q' => fx.push(Effect::Command("qa".into())),
                'w' => fx.push(Effect::Command("close".into())),
                'n' => fx.push(Effect::Command("enew".into())),
                'g' => fx.push(Effect::OpenCommandLine(String::new())),
                'f' => fx.push(Effect::OpenSearch { forward: true }),
                'h' if shift => fx.push(Effect::OpenCommandLine("%s/".into())),
                'h' => ops::delete_word_back(ctx),
                'z' if shift => {
                    if let Some(s) = ctx.doc.redo() {
                        *ctx.sel = s;
                    }
                }
                'z' => {
                    if let Some(s) = ctx.doc.undo() {
                        *ctx.sel = s;
                    }
                }
                'y' => {
                    if let Some(s) = ctx.doc.redo() {
                        *ctx.sel = s;
                    }
                }
                // Ctrl-/: kitty-protocol terminals report '/', legacy ones
                // send 0x1F, which crossterm decodes as Ctrl-7 (and some
                // front-ends as Ctrl-_).
                '/' | '7' | '_' => {
                    let rope = ctx.doc.rope().clone();
                    let spans: Vec<(usize, usize)> = ctx
                        .sel
                        .ranges()
                        .iter()
                        .map(|r| {
                            let a = rope.char_to_line(r.from());
                            let mut b = rope.char_to_line(r.to());
                            if b > a && r.to() == text::line_start(&rope, b) {
                                b -= 1;
                            }
                            (a, b)
                        })
                        .collect();
                    if let Err(e) = ops::toggle_comment(ctx, &spans) {
                        fx.push(Effect::Message(e.into()));
                    }
                }
                'a' => *ctx.sel = Selection::single(Range::new(0, ctx.len())),
                'c' => {
                    let v = Self::copy_parts(ctx);
                    ctx.registers.yank(Some('+'), v);
                }
                'x' => Self::cut(ctx),
                'v' => Self::paste(ctx),
                'd' => {
                    let rope = ctx.doc.rope().clone();
                    let p = ctx.sel.primary();
                    if p.is_empty() {
                        if let Some((s, e)) = mv::word_at(&rope, p.head)
                            .or_else(|| p.head.checked_sub(1).and_then(|h| mv::word_at(&rope, h)))
                        {
                            ctx.sel.set_primary(Range::new(s, e));
                        }
                    } else {
                        let needle = rope.slice(p.from()..p.to()).to_string();
                        if !ops::add_next_occurrence(ctx, &needle, false) {
                            fx.push(Effect::Message("No more matches".into()));
                        }
                    }
                }
                'l' => {
                    let rope = ctx.doc.rope().clone();
                    ctx.sel.transform(|r| {
                        let l = rope.char_to_line(r.from());
                        let l2 = rope.char_to_line(r.to());
                        Range::new(text::line_start(&rope, l), text::line_end_incl(&rope, l2))
                    });
                }
                'k' => {
                    // Delete line(s).
                    let rope = ctx.doc.rope().clone();
                    let items = ctx
                        .sel
                        .ranges()
                        .iter()
                        .map(|r| {
                            let a = rope.char_to_line(r.from());
                            let b = rope.char_to_line(r.to().min(rope.len_chars()));
                            let mut s = text::line_start(&rope, a);
                            let e = text::line_end_incl(&rope, b);
                            if e == rope.len_chars() && s > 0 && rope.char(e.saturating_sub(1)) != '\n' {
                                s -= 1;
                            }
                            (Change::delete(s, e), 0)
                        })
                        .collect();
                    ctx.apply_with_cursors(items);
                }
                _ => {}
            },
            KeyCode::Char(c) if m.alt => {
                if c == 'n' {
                    let rope = ctx.doc.rope().clone();
                    let p = ctx.sel.primary();
                    let needle = rope.slice(p.from()..p.to()).to_string();
                    ops::add_next_occurrence(ctx, &needle, false);
                }
            }
            KeyCode::Char(c) => {
                if !self.typing_group {
                    ctx.doc.begin_undo_group();
                    self.typing_group = true;
                }
                ops::insert_text(ctx, &c.to_string());
            }
            KeyCode::Enter => ops::newline(ctx),
            KeyCode::Backspace if m.ctrl || m.alt => ops::delete_word_back(ctx),
            KeyCode::Backspace => ops::backspace(ctx),
            KeyCode::Delete if m.ctrl => {
                let rope = ctx.doc.rope().clone();
                ctx.sel.transform(|r| {
                    if r.is_empty() { Range::new(r.head, mv::next_word_start(&rope, r.head, false)) } else { r }
                });
                ops::delete_forward(ctx);
            }
            KeyCode::Delete => ops::delete_forward(ctx),
            KeyCode::Tab | KeyCode::BackTab => {
                let rope = ctx.doc.rope().clone();
                let multi_line =
                    ctx.sel.ranges().iter().any(|r| rope.char_to_line(r.from()) != rope.char_to_line(r.to()));
                let dedent = key.code == KeyCode::BackTab || shift;
                if multi_line || dedent {
                    let lines: Vec<(usize, usize)> = ctx
                        .sel
                        .ranges()
                        .iter()
                        .map(|r| {
                            let a = rope.char_to_line(r.from());
                            let mut b = rope.char_to_line(r.to());
                            if b > a && r.to() == text::line_start(&rope, b) {
                                b -= 1;
                            }
                            (a, b)
                        })
                        .collect();
                    ops::shift_lines(ctx, &lines, dedent, 1);
                } else {
                    let unit = ctx.indent_unit();
                    ops::insert_text(ctx, &unit);
                }
            }
            KeyCode::Esc => {
                if ctx.sel.is_multi() {
                    ctx.sel.collapse_to_primary();
                } else {
                    ctx.sel.transform(|r| Range::point(r.head));
                }
            }
            KeyCode::Left => {
                if !shift && ctx.sel.ranges().iter().any(|r| !r.is_empty()) {
                    ctx.sel.transform(|r| Range::point(r.from()));
                } else if m.ctrl {
                    Self::move_heads(ctx, shift, |r, p| mv::prev_word_start(r, p, false));
                } else {
                    Self::move_heads(ctx, shift, |_, p| p.saturating_sub(1));
                }
            }
            KeyCode::Right => {
                if !shift && ctx.sel.ranges().iter().any(|r| !r.is_empty()) {
                    ctx.sel.transform(|r| Range::point(r.to()));
                } else if m.ctrl {
                    Self::move_heads(ctx, shift, |r, p| {
                        let e = mv::word_end(r, p.saturating_sub(0), false);
                        if e < p { mv::next_word_start(r, p, false) } else { (e + 1).min(r.len_chars()) }
                    });
                } else {
                    Self::move_heads(ctx, shift, |r, p| (p + 1).min(r.len_chars()));
                }
            }
            KeyCode::Up if m.alt && shift => Self::duplicate_lines(ctx, true),
            KeyCode::Down if m.alt && shift => Self::duplicate_lines(ctx, false),
            KeyCode::Up if m.alt => Self::move_lines(ctx, true),
            KeyCode::Down if m.alt => Self::move_lines(ctx, false),
            KeyCode::Up => Self::vertical(ctx, -1, shift),
            KeyCode::Down => Self::vertical(ctx, 1, shift),
            KeyCode::PageUp | KeyCode::PageDown => {
                let h = ctx.view.height.saturating_sub(2).max(1);
                let up = key.code == KeyCode::PageUp;
                Self::vertical(ctx, if up { -(h as isize) } else { h as isize }, shift);
                fx.push(Effect::Scroll(if up { Scroll::LinesUp(h) } else { Scroll::LinesDown(h) }));
            }
            KeyCode::Home if m.ctrl => Self::move_heads(ctx, shift, |_, _| 0),
            KeyCode::End if m.ctrl => Self::move_heads(ctx, shift, |r, _| r.len_chars()),
            KeyCode::Home => Self::move_heads(ctx, shift, |r, p| {
                let l = r.char_to_line(p);
                let fnb = text::first_non_blank(r, l);
                if p == fnb { text::line_start(r, l) } else { fnb }
            }),
            KeyCode::End => Self::move_heads(ctx, shift, |r, p| text::line_end(r, r.char_to_line(p))),
            KeyCode::F(3) => {
                let from = if shift { ctx.sel.primary().from() } else { ctx.sel.primary().to().saturating_sub(1) };
                match ops::search_jump(ctx, from, !shift) {
                    Ok((s, e, _)) => *ctx.sel = Selection::single(Range::new(s, e)),
                    Err(err) => fx.push(Effect::Error(err)),
                }
            }
            _ => {}
        }
        if !vertical_key {
            *ctx.sticky_col = None;
        }
        fx
    }

    fn mode_name(&self) -> &'static str {
        "EDIT"
    }

    fn cursor_style(&self) -> CursorStyle {
        CursorStyle::Bar
    }

    fn selection_kind(&self) -> SelectionKind {
        SelectionKind::Exclusive
    }

    fn pending_keys(&self) -> String {
        String::new()
    }

    fn is_inserting(&self) -> bool {
        true
    }

    fn on_blur(&mut self, ctx: &mut EditCtx) {
        self.end_typing(ctx);
    }

    fn on_mouse_selection(&mut self, _selecting: bool, ctx: &mut EditCtx) {
        self.end_typing(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{EditSettings, SearchState, ViewInfo};
    use ez_core::{Document, Registers};

    fn run(text: &str, pos: usize, keys: &[Key]) -> (String, Selection) {
        run_with(text, pos, keys, EditSettings::default()).0
    }

    fn run_with(text: &str, pos: usize, keys: &[Key], settings: EditSettings) -> ((String, Selection), Vec<Effect>) {
        let mut fx = Vec::new();
        let mut doc = Document::from_str(text);
        let mut sel = Selection::point(pos);
        let mut regs = Registers::new();
        let mut search = SearchState::default();
        let mut sticky = None;
        let mut eng = StandardEngine::new();
        for k in keys {
            let mut ctx = EditCtx {
                doc: &mut doc,
                sel: &mut sel,
                registers: &mut regs,
                search: &mut search,
                sticky_col: &mut sticky,
                view: ViewInfo::default(),
                settings,
            };
            fx.extend(eng.handle_key(*k, &mut ctx));
        }
        ((doc.text(), sel), fx)
    }

    fn s(k: KeyCode) -> Key {
        Key::new(k, ez_core::Mods::SHIFT)
    }

    #[test]
    fn typing_selection_and_undo() {
        let (t, _) = run("world", 0, &Key::parse_seq("hello "));
        assert_eq!(t, "hello world");
        let (t, _) = run("abc def", 0, &[s(KeyCode::Right), s(KeyCode::Right), s(KeyCode::Right), Key::char('X')]);
        assert_eq!(t, "X def");
        let mut keys = Key::parse_seq("hello");
        keys.push(Key::ctrl('z'));
        let (t, _) = run("", 0, &keys);
        assert_eq!(t, "");
    }

    #[test]
    fn cut_paste_line_and_move() {
        let (t, _) = run("a\nb\nc", 0, &[Key::ctrl('x'), Key::plain(KeyCode::Down), Key::ctrl('v')]);
        assert_eq!(t, "b\na\nc");
        let (t, _) = run("a\nb\nc", 0, &[Key::new(KeyCode::Down, ez_core::Mods::ALT)]);
        assert_eq!(t, "b\na\nc");
        let (t, _) = run("ab x ab", 0, &[Key::ctrl('d'), Key::ctrl('d'), Key::char('Z')]);
        assert_eq!(t, "Z x Z");
    }

    #[test]
    fn ctrl_slash_toggles_comments() {
        let st = EditSettings { line_comment: Some("#"), ..EditSettings::default() };
        // Selection over two lines (kitty reports Ctrl-/).
        let ((t, sel), _) = run_with("  a\n  b", 1, &[s(KeyCode::Down), Key::ctrl('/')], st);
        assert_eq!(t, "  # a\n  # b");
        assert_eq!(sel.primary(), Range::new(1, 7));
        // Legacy terminals: Ctrl-7 / Ctrl-_; toggling back is one undo step.
        let ((t, _), _) = run_with("# x", 0, &[Key::ctrl('7')], st);
        assert_eq!(t, "x");
        let ((t, _), _) = run_with("x", 0, &[Key::ctrl('_'), Key::ctrl('z')], st);
        assert_eq!(t, "x");
        let ((t, _), fx) = run_with("x", 0, &[Key::ctrl('/')], EditSettings::default());
        assert_eq!(t, "x");
        assert_eq!(fx, vec![Effect::Message(crate::ops::NO_COMMENTS.into())]);
    }
}
