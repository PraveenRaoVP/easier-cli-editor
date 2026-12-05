//! Behavioural tests: `|` in the input marks the cursor; the output is the
//! resulting text with `|` at the primary cursor.

use super::*;
use crate::ops::{EditSettings, SearchState, ViewInfo};
use ez_core::{Document, Registers};

struct Harness {
    doc: Document,
    sel: Selection,
    regs: Registers,
    search: SearchState,
    sticky: Option<usize>,
    vim: VimEngine,
    effects: Vec<Effect>,
}

impl Harness {
    fn new(input: &str) -> Self {
        let pos = input.find('|').map(|b| input[..b].chars().count()).unwrap_or(0);
        let text = input.replacen('|', "", 1);
        Harness {
            doc: Document::from_str(&text),
            sel: Selection::point(pos),
            regs: Registers::new(),
            search: SearchState::default(),
            sticky: None,
            vim: VimEngine::new(),
            effects: Vec::new(),
        }
    }

    fn keys(&mut self, keys: &str) -> &mut Self {
        for k in Key::parse_seq(keys) {
            let mut ctx = EditCtx {
                doc: &mut self.doc,
                sel: &mut self.sel,
                registers: &mut self.regs,
                search: &mut self.search,
                sticky_col: &mut self.sticky,
                view: ViewInfo { top: 0, height: 10 },
                settings: EditSettings { tab_width: 4, expand_tab: true, auto_indent: true },
            };
            let fx = self.vim.handle_key(k, &mut ctx);
            self.effects.extend(fx);
        }
        self
    }

    fn show(&self) -> String {
        let mut t = self.doc.text();
        let pos = self.sel.primary().head.min(t.chars().count());
        let byte = t.char_indices().nth(pos).map(|(b, _)| b).unwrap_or(t.len());
        t.insert(byte, '|');
        t
    }
}

fn t(input: &str, keys: &str) -> String {
    Harness::new(input).keys(keys).show()
}

#[test]
fn motions() {
    assert_eq!(t("|foo bar baz", "w"), "foo |bar baz");
    assert_eq!(t("|foo bar baz", "2w"), "foo bar |baz");
    assert_eq!(t("foo bar |baz", "b"), "foo |bar baz");
    assert_eq!(t("|foo bar", "e"), "fo|o bar");
    assert_eq!(t("|foo bar", "$"), "foo ba|r");
    assert_eq!(t("  foo| bar", "^"), "  |foo bar");
    assert_eq!(t("foo |bar", "0"), "|foo bar");
    assert_eq!(t("|a\nb\nc\nd", "G"), "a\nb\nc\n|d");
    assert_eq!(t("a\nb\nc\n|d", "gg"), "|a\nb\nc\nd");
    assert_eq!(t("|a\nb\nc\nd", "3G"), "a\nb\n|c\nd");
    assert_eq!(t("|call(a, b)", "f,"), "call(a|, b)");
    assert_eq!(t("|call(a, b)", "t,"), "call(|a, b)");
    assert_eq!(t("|a,b,c,d", "f,;"), "a,b|,c,d");
    assert_eq!(t("|a,b,c,d", "f,;,"), "a|,b,c,d");
    assert_eq!(t("|if (x) { y }", "%"), "if (x|) { y }");
    assert_eq!(t("|a\nb\n\nc", "}"), "a\nb\n|\nc");
}

#[test]
fn vertical_sticky_column() {
    assert_eq!(t("abc|def\nx\nabcdef", "jj"), "abcdef\nx\nabc|def");
    assert_eq!(t("ab|c\nabcdef", "$j"), "abc\nabcde|f");
}

#[test]
fn delete_operators() {
    assert_eq!(t("|foo bar baz", "dw"), "|bar baz");
    assert_eq!(t("|foo bar baz", "d2w"), "|baz");
    assert_eq!(t("|foo bar baz", "2dw"), "|baz");
    assert_eq!(t("foo |bar\nbaz", "dw"), "foo| \nbaz");
    assert_eq!(t("|foo bar", "de"), "| bar");
    assert_eq!(t("foo |bar", "d$"), "foo| ");
    assert_eq!(t("foo |bar", "D"), "foo| ");
    assert_eq!(t("a\n|b\nc", "dd"), "a\n|c");
    assert_eq!(t("a\nb\n|c", "dd"), "a\n|b");
    assert_eq!(t("|a\nb\nc\nd", "2dd"), "|c\nd");
    assert_eq!(t("|a\nb\nc\nd", "dj"), "|c\nd");
    assert_eq!(t("a\nb\n|c\nd", "dk"), "a\n|d");
    assert_eq!(t("|abc", "x"), "|bc");
    assert_eq!(t("|abc", "3x"), "|");
    assert_eq!(t("ab|c", "X"), "a|c");
    assert_eq!(t("|a\n\nb\nc", "d}"), "|\nb\nc");
}

#[test]
fn dw_at_end_of_line_keeps_newline() {
    assert_eq!(t("foo ba|r\nbaz", "dw"), "foo b|a\nbaz");
}

#[test]
fn text_objects() {
    assert_eq!(t("call(a, |b)", "di("), "call(|)");
    assert_eq!(t("call(a, |b)", "da("), "cal|l");
    assert_eq!(t("x = \"he|llo\";", "ci\"bye<Esc>"), "x = \"by|e\";");
    assert_eq!(t("foo b|ar baz", "daw"), "foo |baz");
    assert_eq!(t("foo b|ar baz", "ciwqux<Esc>"), "foo qu|x baz");
    assert_eq!(t("fn x() {\n    a|;\n    b;\n}", "di{"), "fn x() {\n|}");
}

#[test]
fn change_and_insert() {
    assert_eq!(t("|foo bar", "cwbaz<Esc>"), "ba|z bar");
    assert_eq!(t("|foo bar", "ihi <Esc>"), "hi| foo bar");
    assert_eq!(t("|foo", "Abar<Esc>"), "fooba|r");
    assert_eq!(t("  |foo", "Ix<Esc>"), "  |xfoo");
    assert_eq!(t("|foo", "obar<Esc>"), "foo\nba|r");
    assert_eq!(t("|foo", "Obar<Esc>"), "ba|r\nfoo");
    assert_eq!(t("    |foo", "ccbar<Esc>"), "    ba|r");
    assert_eq!(t("|foo", "3ia<Esc>"), "aa|afoo");
    assert_eq!(t("|x", "2oy<Esc>"), "x\ny\n|y");
    assert_eq!(t("fn x() {|}", "i<CR>a<Esc>"), "fn x() {\n    |a\n}");
    assert_eq!(t("|abc", "Rxy<Esc>"), "x|yc");
    assert_eq!(t("|foo bar", "Cx<Esc>"), "|x");
    assert_eq!(t("a|b", "sX<Esc>"), "a|X");
}

#[test]
fn backspace_softtab() {
    assert_eq!(t("|", "i        <BS>x<Esc>"), "    |x");
}

#[test]
fn yank_and_paste() {
    assert_eq!(t("|foo bar", "yiwP"), "fo|ofoo bar");
    assert_eq!(t("|foo bar", "yiw$p"), "foo barfo|o");
    assert_eq!(t("|a\nb", "yyp"), "a\n|a\nb");
    assert_eq!(t("a\n|b", "yyp"), "a\nb\n|b");
    assert_eq!(t("|a\nb", "ddp"), "b\n|a");
    assert_eq!(t("|a\nb", "yyP"), "|a\na\nb");
    assert_eq!(t("|one two", "\"ayiww\"ap"), "one ton|ewo");
    assert_eq!(t("|ab", "yl3p"), "aaa|ab");
}

#[test]
fn undo_redo_and_groups() {
    assert_eq!(t("|foo", "ihello <Esc>u"), "|foo");
    assert_eq!(t("|foo", "ihello <Esc>u<C-r>"), "|hello foo");
    assert_eq!(t("|a b c", "dwdwuu"), "|a b c");
    assert_eq!(t("|foo bar", "cwbaz<Esc>u"), "|foo bar");
}

#[test]
fn dot_repeat() {
    assert_eq!(t("|a b c d", "dw."), "|c d");
    assert_eq!(t("|a b c d e", "dw2."), "|d e");
    assert_eq!(t("|foo foo", "cwbar<Esc>w."), "bar ba|r");
    assert_eq!(t("|x\ny", "A;<Esc>j."), "x;\ny|;");
    assert_eq!(t("|a\nb", ">>j."), "    a\n    |b");
}

#[test]
fn visual_mode() {
    assert_eq!(t("|foo bar", "vlld"), "| bar");
    assert_eq!(t("|foo bar", "veyP"), "fo|ofoo bar");
    assert_eq!(t("|a\nb\nc", "Vjd"), "|c");
    assert_eq!(t("|foo bar", "vlU"), "|FOo bar");
    assert_eq!(t("|foo bar", "viwcx<Esc>"), "|x bar");
    assert_eq!(t("|a\nb\nc", "VjJ"), "a| b\nc");
    assert_eq!(t("|a\nb", "Vj>"), "    |a\n    b");
    assert_eq!(t("x |foo y", "yiwwviwp"), "x foo fo|o");
}

#[test]
fn misc_actions() {
    assert_eq!(t("|a\nb\nc", "J"), "a| b\nc");
    assert_eq!(t("|a\nb\nc", "3J"), "a b| c");
    assert_eq!(t("|abc", "rx"), "|xbc");
    assert_eq!(t("|abc", "2rx"), "x|xc");
    assert_eq!(t("|abc", "~~"), "AB|c");
    assert_eq!(t("x = |41;", "<C-a>"), "x = 4|2;");
    assert_eq!(t("|x = 5;", "10<C-x>"), "x = -|5;");
    assert_eq!(t("|foo", "gUiw"), "|FOO");
    assert_eq!(t("|Foo Bar", "g~~"), "|fOO bAR");
    assert_eq!(t("|a\nb", ">>"), "    |a\nb");
    assert_eq!(t("    |a", "<<"), "|a");
}

#[test]
fn search_motions() {
    let mut h = Harness::new("|foo bar foo baz foo");
    h.search.set("foo", true);
    h.keys("n");
    assert_eq!(h.show(), "foo bar |foo baz foo");
    h.keys("n");
    assert_eq!(h.show(), "foo bar foo baz |foo");
    h.keys("N");
    assert_eq!(h.show(), "foo bar |foo baz foo");
    assert_eq!(t("|bar foo bar", "*"), "bar foo |bar");
    assert_eq!(t("|bar foo bar", "d*"), "|bar");
}

#[test]
fn macros() {
    assert_eq!(t("|a\nb\nc", "qqA!<Esc>jq@q@@"), "a!\nb!\nc|!");
    assert_eq!(t("|1\n2\n3\n4", "qaA.<Esc>jq2@a"), "1.\n2.\n3.\n|4");
}

#[test]
fn registers_numbered() {
    let mut h = Harness::new("|one\ntwo\nthree");
    h.keys("dddd\"2p");
    assert_eq!(h.show(), "three\n|one");
}

#[test]
fn multi_cursor_insert_and_delete() {
    let mut h = Harness::new("|foo\nfoo\nfoo");
    h.sel = Selection::new(vec![Range::point(0), Range::point(4), Range::point(8)], 0);
    h.keys("ix<Esc>");
    assert_eq!(h.doc.text(), "xfoo\nxfoo\nxfoo");
    h.keys("x");
    assert_eq!(h.doc.text(), "foo\nfoo\nfoo");
    h.keys("u");
    assert_eq!(h.doc.text(), "xfoo\nxfoo\nxfoo");
}

#[test]
fn add_next_match() {
    let mut h = Harness::new("|ab x ab y ab");
    h.keys("<A-n><A-n><A-n>cZ<Esc>");
    assert_eq!(h.doc.text(), "Z x Z y Z");
}

#[test]
fn effects() {
    let mut h = Harness::new("|a");
    h.keys(":");
    assert_eq!(h.effects, vec![Effect::OpenCommandLine(String::new())]);
    let mut h = Harness::new("|a");
    h.keys("ZZ<C-w>v");
    assert_eq!(h.effects, vec![Effect::Command("x".into()), Effect::Window(crate::WindowCmd::SplitVertical)]);
}
