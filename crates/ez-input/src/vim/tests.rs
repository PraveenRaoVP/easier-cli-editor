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
    settings: EditSettings,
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
            settings: EditSettings { tab_width: 4, expand_tab: true, auto_indent: true, line_comment: None },
        }
    }

    /// A harness whose language uses `//` line comments.
    fn commented(input: &str) -> Self {
        let mut h = Harness::new(input);
        h.settings.line_comment = Some("//");
        h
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
                settings: self.settings,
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

/// Like [`t`] with `//` as the line-comment token.
fn tc(input: &str, keys: &str) -> String {
    Harness::commented(input).keys(keys).show()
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

#[test]
fn fold_and_jump_effects() {
    use crate::{FoldCmd, JumpTarget};
    let mut h = Harness::new("|a");
    h.keys("zczozazRzM");
    assert_eq!(
        h.effects,
        vec![
            Effect::Fold(FoldCmd::Close),
            Effect::Fold(FoldCmd::Open),
            Effect::Fold(FoldCmd::Toggle),
            Effect::Fold(FoldCmd::OpenAll),
            Effect::Fold(FoldCmd::CloseAll),
        ]
    );
    let mut h = Harness::new("|a");
    h.keys("]d[c");
    assert_eq!(
        h.effects,
        vec![
            Effect::Jump { target: JumpTarget::Diagnostic, forward: true },
            Effect::Jump { target: JumpTarget::GitHunk, forward: false },
        ]
    );
    // zz still centres and the text is untouched.
    let mut h = Harness::new("|a");
    h.keys("zz");
    assert_eq!(h.effects, vec![Effect::Scroll(crate::Scroll::CursorCenter)]);
    assert_eq!(h.doc.text(), "a");
}

#[test]
fn comment_toggling() {
    assert_eq!(tc("    fo|o\n", "gcc"), "    // fo|o\n");
    assert_eq!(tc("    // fo|o", "gcc"), "    fo|o");
    assert_eq!(tc("  //|x", "gcc"), "  |x");
    // Minimum indentation, blank lines untouched.
    assert_eq!(tc("|a\n\n  b\nc", "gcG"), "// |a\n\n//   b\n// c");
    assert_eq!(tc("|    a\n  b", "gcj"), "|  //   a\n  // b");
    // Mixed commented and plain lines: comment everything.
    assert_eq!(tc("|// a\nb", "gcj"), "// |// a\n// b");
    assert_eq!(tc("|// a\n\n// b", "gcG"), "|a\n\nb");
    assert_eq!(tc("|a\nb\nc", "2gcc"), "// |a\n// b\nc");
    assert_eq!(tc("|a\nb\nc", "gcgc"), "// |a\nb\nc");
    assert_eq!(tc("a\n|b\nc", "Vjgc"), "a\n// |b\n// c");
    assert_eq!(tc("a\nb|c\nd", "vjgc"), "a\n// b|c\n// d");
    // gc{motion} from below leaves the cursor on the first line.
    assert_eq!(tc("a\n|b", "gck"), "// |a\n// b");
    // Dot repeat and a single undo step.
    assert_eq!(tc("|a\nb", "gccj."), "// a\n// |b");
    assert_eq!(tc("|a\nb", "Vjgcu"), "|a\nb");
    assert_eq!(tc("|a\nb\nc", "gcjuu"), "|a\nb\nc");
}

#[test]
fn comment_toggling_unsupported() {
    let mut h = Harness::new("|a");
    h.keys("gcc");
    assert_eq!(h.doc.text(), "a");
    assert_eq!(h.effects, vec![Effect::Message(crate::ops::NO_COMMENTS.into())]);
}

#[test]
fn local_marks() {
    assert_eq!(t("a\n|b\nc", "majjd'a"), "|a");
    assert_eq!(t("ab|cd\nxy", "majd`a"), "ab|y");
    assert_eq!(t("  fo|o\nbar", "maj'a"), "  |foo\nbar");
    assert_eq!(t("  fo|o\nbar", "maj`a"), "  fo|o\nbar");
    assert_eq!(t("a\nb\n|c", "magg`a"), "a\nb\n|c");
    // Marks follow edits made above them and undo.
    assert_eq!(t("a\n|b", "mbggOx<Esc>'b"), "x\na\n|b");
    assert_eq!(t("a\n|b", "mbggOx<Esc>u'b"), "a\n|b");
    assert_eq!(t("x\n|b", "mbggdd`b"), "|b");
    assert_eq!(t("a\n|b\nc", "majy'a"), "a\n|b\nc");
    let mut h = Harness::new("|a");
    h.keys("'z");
    assert_eq!(h.effects, vec![Effect::Error("E20: Mark not set".into())]);
    let mut h = Harness::new("|a");
    h.keys("d`q");
    assert_eq!(h.doc.text(), "a");
    assert_eq!(h.effects, vec![Effect::Error("E20: Mark not set".into())]);
}

#[test]
fn context_and_visual_marks() {
    assert_eq!(t("|a\nb\nc", "G''"), "|a\nb\nc");
    assert_eq!(t("|a\nb\nc", "G''''"), "a\nb\n|c");
    assert_eq!(t("|a\nb\nc", "G``"), "|a\nb\nc");
    assert_eq!(t("|ab\ncd\nef", "vjl<Esc>gg`>"), "ab\nc|d\nef");
    assert_eq!(t("ab\nc|d\nef", "vk<Esc>G`<"), "a|b\ncd\nef");
    assert_eq!(t("ab\n  c|d\nef", "Vj<Esc>gg'<"), "ab\n  |cd\nef");
    assert_eq!(t("ab\n|cd\nef", "Vj<Esc>gg`>"), "ab\ncd\ne|f");
    assert_eq!(t("|a\nb\nc\nd", "jVj<Esc>ggd'>"), "|d");
}

#[test]
fn global_marks_are_effects() {
    let mut h = Harness::new("a\n|b");
    h.keys("mA");
    assert_eq!(h.effects, vec![Effect::SetGlobalMark { mark: 'A', pos: 2 }]);
    let mut h = Harness::new("a\n|b");
    h.keys("'B`C");
    assert_eq!(
        h.effects,
        vec![
            Effect::PushJump(2),
            Effect::GotoGlobalMark { mark: 'B', exact: false },
            Effect::PushJump(2),
            Effect::GotoGlobalMark { mark: 'C', exact: true },
        ]
    );
}

#[test]
fn jump_list_effects() {
    let mut h = Harness::new("|a\nb\nc");
    h.keys("Gjkgg");
    assert_eq!(h.effects, vec![Effect::PushJump(0), Effect::PushJump(2)]);
    let mut h = Harness::new("|a\nb");
    h.keys("3<C-o><Tab><C-i>2<C-i>");
    assert_eq!(h.effects, vec![Effect::JumpOlder(3), Effect::JumpNewer(1), Effect::JumpNewer(1), Effect::JumpNewer(2)]);
    let mut h = Harness::new("|(a)");
    h.keys("%/");
    assert_eq!(h.effects, vec![Effect::PushJump(0), Effect::PushJump(2), Effect::OpenSearch { forward: true }]);
    // A failed search is not a jump.
    let mut h = Harness::new("|foo");
    h.search.set("zzz", true);
    h.keys("n");
    assert_eq!(h.effects, vec![Effect::Error("Pattern not found: zzz".into())]);
    // Operators with jump motions do not touch the jump list.
    let mut h = Harness::new("|a\nb");
    h.keys("dG");
    assert!(h.effects.is_empty());
    // A jump in Visual mode records the jump too.
    let mut h = Harness::new("|a\nb");
    h.keys("vG");
    assert_eq!(h.effects, vec![Effect::PushJump(0)]);
}

#[test]
fn block_visual_basics() {
    let mut h = Harness::new("|abc\ndef");
    h.keys("<C-v>");
    assert_eq!(h.vim.mode_name(), "V-BLOCK");
    h.keys("jl");
    assert_eq!(h.sel.ranges(), &[Range::new(0, 1), Range::new(4, 5)]);
    h.keys("<Esc>");
    assert_eq!(h.vim.mode_name(), "NORMAL");
    assert_eq!(h.show(), "abc\nd|ef");
    assert_eq!(t("|abc\ndef\nghi", "<C-v>jld"), "|c\nf\nghi");
    assert_eq!(t("|abcd\nx\nabcd", "<C-v>jjlld"), "|d\n\nd");
    assert_eq!(t("a|bcd\nx\nabcd", "<C-v>jjld"), "a|d\nx\nad");
    assert_eq!(t("|ab\nabcd\nabc", "<C-v>jj$d"), "|\n\n");
    assert_eq!(t("a|bcd\nefgh", "<C-v>jD"), "|a\ne");
    assert_eq!(t("|abc\ndef", "<C-v>jlo<Esc>"), "|abc\ndef");
    assert_eq!(t("|abc\ndef", "<C-v>jlO<Esc>"), "abc\n|def");
    assert_eq!(t("|abc\ndef", "<C-v>jlOd"), "|c\nf");
    // Switching between Visual modes keeps the corners.
    assert_eq!(t("|abc\ndef", "<C-v>jlvd"), "|f");
    assert_eq!(t("|abc\ndef", "vjl<C-v>d"), "|c\nf");
}

#[test]
fn block_visual_operators() {
    assert_eq!(t("|abc\ndef", "<C-v>jlrx"), "|xxc\nxxf");
    assert_eq!(t("|abc\ndef", "<C-v>jlU"), "|ABc\nDEf");
    assert_eq!(t("|ABC\nDEF", "<C-v>jlu"), "|abC\ndeF");
    assert_eq!(t("|abc\ndef", "<C-v>jl~"), "|ABc\nDEf");
    assert_eq!(t("|abc\nabc", "<C-v>jl>"), "|    abc\n    abc");
    assert_eq!(t("a|bc\nabc", "<C-v>j>"), "a|    bc\na    bc");
    assert_eq!(t("a|    bc\na    bc", "<C-v>j<"), "a|bc\nabc");
    assert_eq!(t("|a\nb\nc", "<C-v>jJ"), "a| b\nc");
    assert_eq!(t("|abc\ndef", "<C-v>jlcX<Esc>"), "|Xc\nXf");
    assert_eq!(tc("a|b\ncd\nef", "<C-v>jgc"), "// a|b\n// cd\nef");
    let mut h = Harness::new("|abc\ndef");
    h.keys("<C-v>jlcX<Esc>u");
    assert_eq!(h.show(), "|abc\ndef");
}

#[test]
fn block_visual_insert_append() {
    assert_eq!(t("|abc\ndef\nghi", "<C-v>jjI// <Esc>"), "|// abc\n// def\n// ghi");
    assert_eq!(t("ab|c\nx\nabc", "<C-v>jjI-<Esc>"), "ab|-c\nx\nab-c");
    assert_eq!(t("|ab\nabcd\nab", "<C-v>jjlA;<Esc>"), "|ab;\nab;cd\nab;");
    assert_eq!(t("|abc\na\nabc", "<C-v>jjllA;<Esc>"), "|abc;\na  ;\nabc;");
    assert_eq!(t("|ab\nabcd\na", "<C-v>jj$A;<Esc>"), "|ab;\nabcd;\na;");
    // One undo step.
    assert_eq!(t("|ab\nab", "<C-v>jI--<Esc>u"), "|ab\nab");
}

#[test]
fn block_yank_and_paste() {
    assert_eq!(t("|abc\ndef", "<C-v>jly$p"), "abc|ab\ndefde");
    assert_eq!(t("|abc\ndef", "<C-v>jylP"), "a|abc\nddef");
    assert_eq!(t("|ab\ncd", "<C-v>jyjp"), "ab\nc|ad\n c");
    // Shorter parts are padded when text follows the paste.
    assert_eq!(t("|ab\nc\nxyz\nxyz", "<C-v>j$yjjP"), "ab\nc\n|abxyz\nc xyz");
    let mut h = Harness::new("|abc\ndef");
    h.keys("<C-v>jly");
    let v = h.regs.get('"').unwrap();
    assert!(v.blockwise);
    assert_eq!(v.parts, vec!["ab".to_string(), "de".to_string()]);
    assert_eq!(h.show(), "|abc\ndef");
}

#[test]
fn visual_dot_repeat() {
    assert_eq!(t("|abcdef", "vld."), "|ef");
    assert_eq!(t("|a\nb\nc\nd\ne", "Vjd."), "|e");
    assert_eq!(t("|a\nb\nc", "Vj>."), "        |a\n        b\nc");
    assert_eq!(t("|abc abc", "vlcX<Esc>w."), "Xc |Xc");
    assert_eq!(t("|ab ab", "vlUw."), "AB |AB");
    assert_eq!(t("|AB AB", "vluw."), "ab |ab");
    assert_eq!(t("|ab ab", "vl~w."), "AB |AB");
    assert_eq!(t("|ab ab", "vlgUw."), "AB |AB");
    assert_eq!(t("|abcd", "vlrxll."), "xx|xx");
    assert_eq!(t("|a\nb\nc\nd", "VjJj."), "a b\nc| d");
    assert_eq!(tc("|a\nb\nc\nd", "Vjgcjj."), "// a\n// b\n// |c\n// d");
    assert_eq!(t("|abcd\nabcd\nabcd\nabcd", "<C-v>jldjj."), "cd\ncd\n|cd\ncd");
    assert_eq!(t("|ab\nab\nab", "<C-v>lcX<Esc>j."), "X\n|X\nab");
    // Multi-line char-wise: same number of lines, ending at the same column.
    assert_eq!(t("|abc\nabc\nxyz\nxyz", "vjdj."), "bc\n|yz");
}

#[test]
fn grapheme_clusters_move_and_delete_as_one() {
    // "é" written as e + U+0301 is one character on screen.
    assert_eq!(t("|e\u{301}ab", "x"), "|ab");
    assert_eq!(t("|e\u{301}ab", "lx"), "e\u{301}|b");
    assert_eq!(t("ae\u{301}|b", "hx"), "a|b");
    assert_eq!(t("|ab e\u{301}", "$x"), "ab| ");
}

#[test]
fn inclusive_ranges_cover_whole_clusters() {
    assert_eq!(t("ab |e\u{301}\nx", "d$"), "ab| \nx");
    assert_eq!(t("|ae\u{301}b", "lvd"), "a|b");
    assert_eq!(t("|ae\u{301}b", "fe\u{301}x"), "a|b");
}
