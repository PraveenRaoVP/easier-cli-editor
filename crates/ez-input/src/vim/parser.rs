//! Parses buffered keys into Vim commands following the grammar
//! `["x][count](action | motion | operator[count](motion | textobject | operator))`.

use ez_core::{Key, KeyCode, Mods};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordStart(bool),
    WordBack(bool),
    WordEnd(bool),
    WordEndBack(bool),
    LineStart,
    FirstNonBlank,
    LineEnd,
    LastNonBlank,
    /// `gg` (count = line number)
    DocStart,
    /// `G` (count = line number)
    DocEnd,
    NextLineStart,
    PrevLineStart,
    /// `_`: first non-blank of the line `count - 1` lines down.
    CurrentLine,
    FindChar {
        ch: char,
        forward: bool,
        till: bool,
    },
    RepeatFind {
        reverse: bool,
    },
    MatchBracket,
    ParagraphForward,
    ParagraphBack,
    ScreenTop,
    ScreenMiddle,
    ScreenBottom,
    SearchNext {
        reverse: bool,
    },
    StarSearch {
        forward: bool,
    },
    HalfPageDown,
    HalfPageUp,
    PageDown,
    PageUp,
    /// `'x` (line-wise, first non-blank) or `` `x `` (`exact`, char-wise
    /// exclusive). `'` and `` ` `` as names mean the previous context mark.
    Mark {
        name: char,
        exact: bool,
    },
}

impl Motion {
    pub fn linewise(&self) -> bool {
        matches!(
            self,
            Motion::Up
                | Motion::Down
                | Motion::DocStart
                | Motion::DocEnd
                | Motion::NextLineStart
                | Motion::PrevLineStart
                | Motion::CurrentLine
                | Motion::ScreenTop
                | Motion::ScreenMiddle
                | Motion::ScreenBottom
                | Motion::HalfPageDown
                | Motion::HalfPageUp
                | Motion::PageDown
                | Motion::PageUp
                | Motion::Mark { exact: false, .. }
        )
    }

    /// Motions that are "jumps" in Vim: they record the position they
    /// leave in the jump list and the `''` mark.
    pub fn is_jump(&self) -> bool {
        matches!(
            self,
            Motion::DocStart
                | Motion::DocEnd
                | Motion::SearchNext { .. }
                | Motion::StarSearch { .. }
                | Motion::MatchBracket
                | Motion::ParagraphForward
                | Motion::ParagraphBack
                | Motion::ScreenTop
                | Motion::ScreenMiddle
                | Motion::ScreenBottom
                | Motion::Mark { .. }
        )
    }

    pub fn inclusive(&self) -> bool {
        matches!(
            self,
            Motion::WordEnd(_)
                | Motion::WordEndBack(_)
                | Motion::LineEnd
                | Motion::LastNonBlank
                | Motion::FindChar { .. }
                | Motion::RepeatFind { .. }
                | Motion::MatchBracket
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Delete,
    Change,
    Yank,
    Indent,
    Dedent,
    Upper,
    Lower,
    ToggleCase,
    /// `gc`: toggle line comments.
    Comment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjKind {
    Word,
    BigWord,
    Paragraph,
    Pair(char, char),
    Quote(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Motion(Motion),
    Object {
        kind: ObjKind,
        around: bool,
    },
    /// Doubled operator: `dd`, `yy`, `>>`, `gUU`...
    Line,
    /// Operator typed in Visual mode.
    Visual,
    /// Visual-mode `X Y D C`: line-wise in Visual and Visual-Line mode; in
    /// Visual-Block mode they act on the block, `eol` extending it to the
    /// end of every line (`D`, `C`).
    VisualLines {
        eol: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Insert,
    Append,
    InsertLineStart,
    AppendLineEnd,
    OpenBelow,
    OpenAbove,
    ReplaceMode,
    Paste {
        before: bool,
    },
    Join,
    ReplaceChar(char),
    ToggleCaseChar,
    Undo,
    Redo,
    Repeat,
    Visual,
    VisualLine,
    VisualBlock,
    Escape,
    CommandLine,
    Search {
        forward: bool,
    },
    RecordMacro(char),
    StopRecord,
    PlayMacro(char),
    Increment(i64),
    ScrollCenter,
    ScrollTop,
    ScrollBottom,
    ScrollLineDown,
    ScrollLineUp,
    Window(crate::WindowCmd),
    NextTab,
    PrevTab,
    Fold(crate::FoldCmd),
    Jump {
        target: crate::JumpTarget,
        forward: bool,
    },
    GotoDefinition,
    References,
    Hover,
    Rename,
    CodeAction,
    WriteQuit,
    QuitForce,
    AddNextMatch,
    /// Visual-mode: swap anchor and head.
    SwapEnds,
    /// Visual-mode `O`: in block mode move to the other corner of the
    /// same line; otherwise like `o`.
    SwapCorners,
    /// Visual-mode `I` / `A`; in block mode inserts on every line.
    VisualInsert {
        append: bool,
    },
    /// `m{x}`
    SetMark(char),
    /// `Ctrl-o`
    JumpOlder,
    /// `Ctrl-i` / `Tab`
    JumpNewer,
    /// Visual-mode: `iw`, `a(`... extends the selection.
    SelectObject {
        kind: ObjKind,
        around: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmdKind {
    Move(Motion),
    Operate(Operator, Target),
    Act(Action),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cmd {
    pub register: Option<char>,
    /// Combined count; `None` if no count was typed.
    pub count: Option<usize>,
    pub kind: CmdKind,
}

impl Cmd {
    pub fn count1(&self) -> usize {
        self.count.unwrap_or(1).max(1)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parse {
    Done(Cmd),
    More,
    Invalid,
}

struct Cursor<'a> {
    keys: &'a [Key],
    i: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<Key> {
        self.keys.get(self.i).copied()
    }
    fn next(&mut self) -> Option<Key> {
        let k = self.peek();
        if k.is_some() {
            self.i += 1;
        }
        k
    }
    fn count(&mut self) -> Option<usize> {
        let mut n: Option<usize> = None;
        while let Some(k) = self.peek() {
            match k.printable() {
                Some(c @ '1'..='9') => n = Some(n.unwrap_or(0).saturating_mul(10) + c.to_digit(10).unwrap() as usize),
                Some('0') if n.is_some() => n = Some(n.unwrap().saturating_mul(10)),
                _ => break,
            }
            self.i += 1;
        }
        n
    }
}

fn ch(k: Key) -> Option<char> {
    k.printable()
}

/// A char argument key (for `f`, `r`, `q`, `"`...).
fn char_arg(k: Key) -> Option<char> {
    match k.code {
        KeyCode::Char(c) if !k.mods.ctrl && !k.mods.alt => Some(c),
        KeyCode::Tab => Some('\t'),
        _ => None,
    }
}

enum Step<T> {
    Got(T),
    More,
    No,
}

fn parse_motion(c: &mut Cursor) -> Step<Motion> {
    let start = c.i;
    let Some(k) = c.next() else { return Step::More };
    let m = match (k.code, k.mods) {
        (KeyCode::Left, _) | (KeyCode::Backspace, _) => Motion::Left,
        (KeyCode::Right, _) => Motion::Right,
        (KeyCode::Up, _) => Motion::Up,
        (KeyCode::Down, _) => Motion::Down,
        (KeyCode::Home, _) => Motion::LineStart,
        (KeyCode::End, _) => Motion::LineEnd,
        (KeyCode::Enter, _) => Motion::NextLineStart,
        (KeyCode::PageDown, _) => Motion::PageDown,
        (KeyCode::PageUp, _) => Motion::PageUp,
        (KeyCode::Char('d'), m) if m.ctrl => Motion::HalfPageDown,
        (KeyCode::Char('u'), m) if m.ctrl => Motion::HalfPageUp,
        (KeyCode::Char('f'), m) if m.ctrl => Motion::PageDown,
        (KeyCode::Char('b'), m) if m.ctrl => Motion::PageUp,
        (KeyCode::Char('n'), m) if m.ctrl => Motion::Down,
        (KeyCode::Char('p'), m) if m.ctrl => Motion::Up,
        (KeyCode::Char(_), m) if m.ctrl || m.alt => {
            c.i = start;
            return Step::No;
        }
        (KeyCode::Char(x), _) => match x {
            'h' => Motion::Left,
            'l' | ' ' => Motion::Right,
            'j' => Motion::Down,
            'k' => Motion::Up,
            'w' => Motion::WordStart(false),
            'W' => Motion::WordStart(true),
            'b' => Motion::WordBack(false),
            'B' => Motion::WordBack(true),
            'e' => Motion::WordEnd(false),
            'E' => Motion::WordEnd(true),
            '0' => Motion::LineStart,
            '^' => Motion::FirstNonBlank,
            '$' => Motion::LineEnd,
            'G' => Motion::DocEnd,
            '+' => Motion::NextLineStart,
            '-' => Motion::PrevLineStart,
            '_' => Motion::CurrentLine,
            ';' => Motion::RepeatFind { reverse: false },
            ',' => Motion::RepeatFind { reverse: true },
            '%' => Motion::MatchBracket,
            '}' => Motion::ParagraphForward,
            '{' => Motion::ParagraphBack,
            'H' => Motion::ScreenTop,
            'M' => Motion::ScreenMiddle,
            'L' => Motion::ScreenBottom,
            'n' => Motion::SearchNext { reverse: false },
            'N' => Motion::SearchNext { reverse: true },
            '*' => Motion::StarSearch { forward: true },
            '#' => Motion::StarSearch { forward: false },
            '\'' | '`' => {
                let Some(a) = c.next() else { return Step::More };
                match char_arg(a) {
                    Some(name @ ('a'..='z' | 'A'..='Z' | '\'' | '`' | '<' | '>')) => {
                        Motion::Mark { name, exact: x == '`' }
                    }
                    _ => {
                        c.i = start;
                        return Step::No;
                    }
                }
            }
            'f' | 'F' | 't' | 'T' => {
                let Some(a) = c.next() else { return Step::More };
                let Some(chr) = char_arg(a) else { return Step::No };
                Motion::FindChar { ch: chr, forward: x == 'f' || x == 't', till: x == 't' || x == 'T' }
            }
            'g' => {
                let Some(a) = c.next() else { return Step::More };
                match ch(a) {
                    Some('g') => Motion::DocStart,
                    Some('e') => Motion::WordEndBack(false),
                    Some('E') => Motion::WordEndBack(true),
                    Some('_') => Motion::LastNonBlank,
                    Some('j') => Motion::Down,
                    Some('k') => Motion::Up,
                    _ => {
                        c.i = start;
                        return Step::No;
                    }
                }
            }
            _ => {
                c.i = start;
                return Step::No;
            }
        },
        _ => {
            c.i = start;
            return Step::No;
        }
    };
    Step::Got(m)
}

fn parse_object(c: &mut Cursor) -> Step<(ObjKind, bool)> {
    let start = c.i;
    let Some(k) = c.next() else { return Step::More };
    let around = match ch(k) {
        Some('i') => false,
        Some('a') => true,
        _ => {
            c.i = start;
            return Step::No;
        }
    };
    let Some(k2) = c.next() else { return Step::More };
    let kind = match ch(k2) {
        Some('w') => ObjKind::Word,
        Some('W') => ObjKind::BigWord,
        Some('p') => ObjKind::Paragraph,
        Some('(') | Some(')') | Some('b') => ObjKind::Pair('(', ')'),
        Some('{') | Some('}') | Some('B') => ObjKind::Pair('{', '}'),
        Some('[') | Some(']') => ObjKind::Pair('[', ']'),
        Some('<') | Some('>') => ObjKind::Pair('<', '>'),
        Some(q @ ('"' | '\'' | '`')) => ObjKind::Quote(q),
        _ => return Step::No,
    };
    Step::Got((kind, around))
}

/// Recognise an operator at the cursor. Returns the operator and the key
/// that repeats it for the line-wise form (`d` for `dd`, `U` for `gUU`).
fn parse_operator(c: &mut Cursor) -> Step<(Operator, char)> {
    let start = c.i;
    let Some(k) = c.next() else { return Step::More };
    if k.mods.ctrl || k.mods.alt {
        c.i = start;
        return Step::No;
    }
    let r = match ch(k) {
        Some('d') => (Operator::Delete, 'd'),
        Some('c') => (Operator::Change, 'c'),
        Some('y') => (Operator::Yank, 'y'),
        Some('>') => (Operator::Indent, '>'),
        Some('<') => (Operator::Dedent, '<'),
        Some('g') => {
            let Some(k2) = c.next() else { return Step::More };
            match ch(k2) {
                Some('U') => (Operator::Upper, 'U'),
                Some('u') => (Operator::Lower, 'u'),
                Some('~') => (Operator::ToggleCase, '~'),
                Some('c') => (Operator::Comment, 'c'),
                _ => {
                    c.i = start;
                    return Step::No;
                }
            }
        }
        _ => {
            c.i = start;
            return Step::No;
        }
    };
    Step::Got(r)
}

fn window_cmd(k: Key) -> Option<crate::WindowCmd> {
    use crate::WindowCmd::*;
    Some(match k.code {
        KeyCode::Left => Left,
        KeyCode::Right => Right,
        KeyCode::Up => Up,
        KeyCode::Down => Down,
        KeyCode::Char(c) => match c.to_ascii_lowercase() {
            'h' => Left,
            'l' => Right,
            'k' => Up,
            'j' => Down,
            'w' if c == 'W' => Prev,
            'w' => Next,
            'p' => Prev,
            'v' => SplitVertical,
            's' => SplitHorizontal,
            'q' | 'c' => Close,
            'o' => Only,
            _ => return None,
        },
        _ => return None,
    })
}

fn parse_action(c: &mut Cursor, visual: bool) -> Step<CmdKind> {
    let Some(k) = c.next() else { return Step::More };
    use Action::*;
    let act = |a: Action| Step::Got(CmdKind::Act(a));
    let op = |o: Operator, m: Motion| Step::Got(CmdKind::Operate(o, Target::Motion(m)));
    let line = |o: Operator| Step::Got(CmdKind::Operate(o, Target::Line));
    if k.code == KeyCode::Esc || k == Key::ctrl('c') || k == Key::ctrl('[') {
        return act(Escape);
    }
    if k.mods.ctrl {
        return match k.code {
            KeyCode::Char('r') => act(Redo),
            KeyCode::Char('a') => act(Increment(1)),
            KeyCode::Char('x') => act(Increment(-1)),
            KeyCode::Char('e') => act(ScrollLineDown),
            KeyCode::Char('y') => act(ScrollLineUp),
            KeyCode::Char('w') => {
                let Some(k2) = c.next() else { return Step::More };
                match window_cmd(k2) {
                    Some(w) => act(Window(w)),
                    None => Step::No,
                }
            }
            KeyCode::Char(']') => act(GotoDefinition),
            KeyCode::Char('v') => act(VisualBlock),
            KeyCode::Char('o') if !visual => act(JumpOlder),
            KeyCode::Char('i') if !visual => act(JumpNewer),
            _ => Step::No,
        };
    }
    if k.mods.alt {
        return match k.code {
            KeyCode::Char('n') => act(AddNextMatch),
            _ => Step::No,
        };
    }
    let Some(x) = ch(k) else {
        return match k.code {
            KeyCode::Delete => op(Operator::Delete, Motion::Right),
            KeyCode::Insert => act(Insert),
            // Terminals without the kitty protocol send Ctrl-i as Tab.
            KeyCode::Tab if !visual && k.mods == Mods::NONE => act(JumpNewer),
            _ => Step::No,
        };
    };
    if visual {
        return match x {
            'o' => act(SwapEnds),
            'O' => act(SwapCorners),
            'v' => act(Visual),
            'V' => act(VisualLine),
            'I' => act(VisualInsert { append: false }),
            'A' => act(VisualInsert { append: true }),
            'x' => Step::Got(CmdKind::Operate(Operator::Delete, Target::Visual)),
            's' => Step::Got(CmdKind::Operate(Operator::Change, Target::Visual)),
            'X' => Step::Got(CmdKind::Operate(Operator::Delete, Target::VisualLines { eol: false })),
            'D' => Step::Got(CmdKind::Operate(Operator::Delete, Target::VisualLines { eol: true })),
            'Y' => Step::Got(CmdKind::Operate(Operator::Yank, Target::VisualLines { eol: false })),
            'C' => Step::Got(CmdKind::Operate(Operator::Change, Target::VisualLines { eol: true })),
            'S' | 'R' => Step::Got(CmdKind::Operate(Operator::Change, Target::Line)),
            'u' => Step::Got(CmdKind::Operate(Operator::Lower, Target::Visual)),
            'U' => Step::Got(CmdKind::Operate(Operator::Upper, Target::Visual)),
            '~' => Step::Got(CmdKind::Operate(Operator::ToggleCase, Target::Visual)),
            'J' => act(Join),
            'p' | 'P' => act(Paste { before: x == 'P' }),
            ':' => act(CommandLine),
            'r' => {
                let Some(a) = c.next() else { return Step::More };
                match char_arg(a) {
                    Some(r) => act(ReplaceChar(r)),
                    None => Step::No,
                }
            }
            'i' | 'a' => {
                c.i -= 1;
                match parse_object(c) {
                    Step::Got((kind, around)) => act(SelectObject { kind, around }),
                    Step::More => Step::More,
                    Step::No => Step::No,
                }
            }
            _ => Step::No,
        };
    }
    match x {
        'i' => act(Insert),
        'a' => act(Append),
        'I' => act(InsertLineStart),
        'A' => act(AppendLineEnd),
        'o' => act(OpenBelow),
        'O' => act(OpenAbove),
        'R' => act(ReplaceMode),
        'p' => act(Paste { before: false }),
        'P' => act(Paste { before: true }),
        'J' => act(Join),
        '~' => act(ToggleCaseChar),
        'u' => act(Undo),
        '.' => act(Repeat),
        'v' => act(Visual),
        'V' => act(VisualLine),
        ':' => act(CommandLine),
        '/' => act(Search { forward: true }),
        '?' => act(Search { forward: false }),
        'K' => act(Hover),
        'x' => op(Operator::Delete, Motion::Right),
        'X' => op(Operator::Delete, Motion::Left),
        'D' => op(Operator::Delete, Motion::LineEnd),
        'C' => op(Operator::Change, Motion::LineEnd),
        's' => op(Operator::Change, Motion::Right),
        'S' => line(Operator::Change),
        'Y' => line(Operator::Yank),
        'r' => {
            let Some(a) = c.next() else { return Step::More };
            match char_arg(a) {
                Some(r) => act(ReplaceChar(r)),
                None => Step::No,
            }
        }
        'm' => {
            let Some(a) = c.next() else { return Step::More };
            match char_arg(a) {
                Some(r) => act(SetMark(r)),
                None => Step::No,
            }
        }
        'q' => {
            let Some(a) = c.next() else { return Step::More };
            match char_arg(a) {
                Some(r) if r.is_ascii_alphanumeric() || r == '"' => act(RecordMacro(r)),
                _ => Step::No,
            }
        }
        '@' => {
            let Some(a) = c.next() else { return Step::More };
            match char_arg(a) {
                Some(r) => act(PlayMacro(r)),
                None => Step::No,
            }
        }
        'z' => {
            let Some(a) = c.next() else { return Step::More };
            match a.code {
                KeyCode::Char('z') | KeyCode::Char('.') => act(ScrollCenter),
                KeyCode::Char('t') | KeyCode::Enter => act(ScrollTop),
                KeyCode::Char('b') | KeyCode::Char('-') => act(ScrollBottom),
                KeyCode::Char('c') | KeyCode::Char('C') => act(Fold(crate::FoldCmd::Close)),
                KeyCode::Char('o') | KeyCode::Char('O') | KeyCode::Char('v') => act(Fold(crate::FoldCmd::Open)),
                KeyCode::Char('a') | KeyCode::Char('A') => act(Fold(crate::FoldCmd::Toggle)),
                KeyCode::Char('R') => act(Fold(crate::FoldCmd::OpenAll)),
                KeyCode::Char('M') => act(Fold(crate::FoldCmd::CloseAll)),
                _ => Step::No,
            }
        }
        '[' | ']' => {
            let Some(a) = c.next() else { return Step::More };
            let forward = x == ']';
            match ch(a) {
                Some('d') => act(Jump { target: crate::JumpTarget::Diagnostic, forward }),
                Some('c') => act(Jump { target: crate::JumpTarget::GitHunk, forward }),
                _ => Step::No,
            }
        }
        'Z' => {
            let Some(a) = c.next() else { return Step::More };
            match ch(a) {
                Some('Z') => act(WriteQuit),
                Some('Q') => act(QuitForce),
                _ => Step::No,
            }
        }
        'g' => {
            let Some(a) = c.next() else { return Step::More };
            match ch(a) {
                Some('t') => act(NextTab),
                Some('T') => act(PrevTab),
                Some('d') | Some('D') => act(GotoDefinition),
                Some('r') => act(References),
                Some('h') => act(Hover),
                Some('a') => act(CodeAction),
                Some('R') => act(Rename),
                _ => Step::No,
            }
        }
        _ => Step::No,
    }
}

fn lift<T>(s: Step<T>) -> Result<Option<T>, Parse> {
    match s {
        Step::Got(t) => Ok(Some(t)),
        Step::More => Err(Parse::More),
        Step::No => Ok(None),
    }
}

fn combine(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (None, None) => None,
        _ => Some(a.unwrap_or(1).saturating_mul(b.unwrap_or(1))),
    }
}

/// Parse a buffered key sequence. `visual` changes how operators and some
/// keys behave.
pub fn parse(keys: &[Key], visual: bool) -> Parse {
    match parse_inner(keys, visual) {
        Ok(p) => p,
        Err(p) => p,
    }
}

fn parse_inner(keys: &[Key], visual: bool) -> Result<Parse, Parse> {
    let mut c = Cursor { keys, i: 0 };
    let mut register = None;
    if c.peek().and_then(ch) == Some('"') {
        c.next();
        let Some(r) = c.next() else { return Ok(Parse::More) };
        let Some(r) = char_arg(r) else { return Ok(Parse::Invalid) };
        register = Some(r);
    }
    let count1 = c.count();
    if c.peek().is_none() {
        return Ok(Parse::More);
    }
    // Operators
    if let Some((op, line_key)) = lift(parse_operator(&mut c))? {
        if visual {
            return Ok(Parse::Done(Cmd { register, count: count1, kind: CmdKind::Operate(op, Target::Visual) }));
        }
        let count2 = c.count();
        let count = combine(count1, count2);
        let Some(next) = c.peek() else { return Ok(Parse::More) };
        if ch(next) == Some(line_key) {
            return Ok(Parse::Done(Cmd { register, count, kind: CmdKind::Operate(op, Target::Line) }));
        }
        // `gUgU` style doubled g-operators
        if ch(next) == Some('g')
            && matches!(op, Operator::Upper | Operator::Lower | Operator::ToggleCase | Operator::Comment)
        {
            match keys.get(c.i + 1).and_then(|k| ch(*k)) {
                None => return Ok(Parse::More),
                Some(k2) if k2 == line_key => {
                    return Ok(Parse::Done(Cmd { register, count, kind: CmdKind::Operate(op, Target::Line) }));
                }
                _ => {}
            }
        }
        if let Some((kind, around)) = lift(parse_object(&mut c))? {
            return Ok(Parse::Done(Cmd {
                register,
                count,
                kind: CmdKind::Operate(op, Target::Object { kind, around }),
            }));
        }
        if let Some(m) = lift(parse_motion(&mut c))? {
            return Ok(Parse::Done(Cmd { register, count, kind: CmdKind::Operate(op, Target::Motion(m)) }));
        }
        return Ok(Parse::Invalid);
    }
    // In visual mode `i`/`a` start text objects rather than motions.
    if (!visual || !matches!(c.peek().and_then(ch), Some('i') | Some('a')))
        && let Some(m) = lift(parse_motion(&mut c))?
    {
        return Ok(Parse::Done(Cmd { register, count: count1, kind: CmdKind::Move(m) }));
    }
    match parse_action(&mut c, visual) {
        Step::Got(kind) => Ok(Parse::Done(Cmd { register, count: count1, kind })),
        Step::More => Ok(Parse::More),
        Step::No => Ok(Parse::Invalid),
    }
}

/// Split a command's keys into `(register, count, body)` so `.` can replay
/// the body with a different count.
pub fn split_prefix(keys: &[Key]) -> (Option<char>, Option<usize>, Vec<Key>) {
    let mut c = Cursor { keys, i: 0 };
    let mut register = None;
    if c.peek().and_then(ch) == Some('"') && keys.len() >= 2 {
        c.next();
        register = c.next().and_then(char_arg);
    }
    let count = c.count();
    (register, count, keys[c.i..].to_vec())
}

pub fn keys_with_prefix(register: Option<char>, count: Option<usize>, body: &[Key]) -> Vec<Key> {
    let mut out = Vec::new();
    if let Some(r) = register {
        out.push(Key::char('"'));
        out.push(Key::char(r));
    }
    if let Some(n) = count {
        out.extend(n.to_string().chars().map(Key::char));
    }
    out.extend_from_slice(body);
    out
}

#[allow(dead_code)]
pub(crate) fn is_plain(k: Key) -> bool {
    k.mods == Mods::NONE || k.mods == Mods::SHIFT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Parse {
        parse(&Key::parse_seq(s), false)
    }

    #[test]
    fn grammar() {
        assert_eq!(p("d"), Parse::More);
        assert_eq!(p("2d3"), Parse::More);
        assert!(matches!(
            p("2d3w"),
            Parse::Done(Cmd {
                count: Some(6),
                kind: CmdKind::Operate(Operator::Delete, Target::Motion(Motion::WordStart(false))),
                ..
            })
        ));
        assert!(matches!(
            p("\"ayy"),
            Parse::Done(Cmd { register: Some('a'), kind: CmdKind::Operate(Operator::Yank, Target::Line), .. })
        ));
        assert!(matches!(
            p("ci("),
            Parse::Done(Cmd { kind: CmdKind::Operate(Operator::Change, Target::Object { around: false, .. }), .. })
        ));
        assert!(matches!(p("gUU"), Parse::Done(Cmd { kind: CmdKind::Operate(Operator::Upper, Target::Line), .. })));
        assert!(matches!(p("gUgU"), Parse::Done(Cmd { kind: CmdKind::Operate(Operator::Upper, Target::Line), .. })));
        assert!(matches!(p("0"), Parse::Done(Cmd { kind: CmdKind::Move(Motion::LineStart), .. })));
        assert!(matches!(p("10j"), Parse::Done(Cmd { count: Some(10), kind: CmdKind::Move(Motion::Down), .. })));
        assert_eq!(p("f"), Parse::More);
        assert_eq!(p("dQ"), Parse::Invalid);
        assert_eq!(p("<C-w>"), Parse::More);
        assert!(matches!(p("gcc"), Parse::Done(Cmd { kind: CmdKind::Operate(Operator::Comment, Target::Line), .. })));
        assert!(matches!(p("gcgc"), Parse::Done(Cmd { kind: CmdKind::Operate(Operator::Comment, Target::Line), .. })));
        assert!(matches!(
            p("d'a"),
            Parse::Done(Cmd {
                kind: CmdKind::Operate(Operator::Delete, Target::Motion(Motion::Mark { name: 'a', exact: false })),
                ..
            })
        ));
        assert!(matches!(p("`a"), Parse::Done(Cmd { kind: CmdKind::Move(Motion::Mark { exact: true, .. }), .. })));
        assert!(matches!(p("mx"), Parse::Done(Cmd { kind: CmdKind::Act(Action::SetMark('x')), .. })));
        assert!(matches!(p("<Tab>"), Parse::Done(Cmd { kind: CmdKind::Act(Action::JumpNewer), .. })));
        assert!(matches!(p("3<C-o>"), Parse::Done(Cmd { count: Some(3), kind: CmdKind::Act(Action::JumpOlder), .. })));
        assert_eq!(p("'1"), Parse::Invalid);
    }
}
