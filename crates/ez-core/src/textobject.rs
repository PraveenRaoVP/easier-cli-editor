//! Text objects (`iw`, `a"`, `i{`, `ap`, ...). Each function returns an
//! exclusive char range `(start, end)` and whether it is line-wise.

use ropey::Rope;

use crate::text::{self, big_class, char_class};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextObject {
    pub start: usize,
    pub end: usize,
    pub linewise: bool,
}

pub fn word(rope: &Rope, pos: usize, big: bool, around: bool) -> Option<TextObject> {
    let len = rope.len_chars();
    if len == 0 {
        return None;
    }
    let pos = pos.min(len - 1);
    let cls = if big { big_class } else { char_class };
    let line = rope.char_to_line(pos);
    let ls = text::line_start(rope, line);
    let le = text::line_end(rope, line);
    if ls == le {
        return Some(TextObject { start: ls, end: ls, linewise: false });
    }
    let c0 = cls(rope.char(pos));
    let mut s = pos;
    while s > ls && cls(rope.char(s - 1)) == c0 {
        s -= 1;
    }
    let mut e = pos + 1;
    while e < le && cls(rope.char(e)) == c0 {
        e += 1;
    }
    if around {
        let on_space = rope.char(pos).is_whitespace();
        if on_space {
            // `aw` on whitespace: the whitespace plus the following word.
            if e < le {
                let c1 = cls(rope.char(e));
                while e < le && cls(rope.char(e)) == c1 {
                    e += 1;
                }
            }
        } else {
            let mut e2 = e;
            while e2 < le && rope.char(e2).is_whitespace() {
                e2 += 1;
            }
            if e2 > e {
                e = e2;
            } else {
                while s > ls && rope.char(s - 1).is_whitespace() {
                    s -= 1;
                }
            }
        }
    }
    Some(TextObject { start: s, end: e, linewise: false })
}

/// Bracket pairs: `i(`/`a(` etc. Handles nesting and multi-line blocks.
pub fn pair(rope: &Rope, pos: usize, open: char, close: char, around: bool) -> Option<TextObject> {
    let len = rope.len_chars();
    if len == 0 {
        return None;
    }
    let pos = pos.min(len - 1);
    // Find the enclosing opener.
    let open_pos = if rope.char(pos) == open {
        pos
    } else {
        let mut depth = 0usize;
        let mut i = if rope.char(pos) == close { pos } else { pos + 1 };
        let mut found = None;
        while i > 0 {
            i -= 1;
            let c = rope.char(i);
            if c == close && i != pos {
                depth += 1;
            } else if c == open {
                if depth == 0 {
                    found = Some(i);
                    break;
                }
                depth -= 1;
            }
        }
        found?
    };
    // Find its closer.
    let mut depth = 0usize;
    let mut close_pos = None;
    for (k, c) in rope.chars_at(open_pos).enumerate() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                close_pos = Some(open_pos + k);
                break;
            }
        }
    }
    let close_pos = close_pos?;
    if around {
        return Some(TextObject { start: open_pos, end: close_pos + 1, linewise: false });
    }
    let mut s = open_pos + 1;
    let mut e = close_pos;
    // Multi-line block: exclude the newline after the opener and the
    // indentation before the closer, as Vim does.
    if s < len && rope.char(s) == '\n' && rope.char_to_line(open_pos) != rope.char_to_line(close_pos) {
        s += 1;
        let close_line = rope.char_to_line(close_pos);
        let cls = text::line_start(rope, close_line);
        if rope.slice(cls..close_pos).chars().all(|c| c == ' ' || c == '\t') && cls >= s {
            e = cls;
        }
    }
    Some(TextObject { start: s, end: e.max(s), linewise: false })
}

/// Quote objects: `i"`, `a'`, `` i` ``. Works within the cursor line.
pub fn quote(rope: &Rope, pos: usize, q: char, around: bool) -> Option<TextObject> {
    let len = rope.len_chars();
    if len == 0 {
        return None;
    }
    let pos = pos.min(len - 1);
    let line = rope.char_to_line(pos);
    let ls = text::line_start(rope, line);
    let le = text::line_end(rope, line);
    let mut quotes = Vec::new();
    let mut i = ls;
    while i < le {
        let c = rope.char(i);
        if c == '\\' {
            i += 2;
            continue;
        }
        if c == q {
            quotes.push(i);
        }
        i += 1;
    }
    let mut chosen = None;
    for pair in quotes.chunks(2) {
        if let [a, b] = *pair {
            if pos >= a && pos <= b {
                chosen = Some((a, b));
                break;
            }
            if a > pos && chosen.is_none() {
                chosen = Some((a, b));
                break;
            }
        }
    }
    let (a, b) = chosen?;
    if around {
        let mut e = b + 1;
        while e < le && rope.char(e).is_whitespace() {
            e += 1;
        }
        let mut s = a;
        if e == b + 1 {
            while s > ls && rope.char(s - 1).is_whitespace() {
                s -= 1;
            }
        }
        Some(TextObject { start: s, end: e, linewise: false })
    } else {
        Some(TextObject { start: a + 1, end: b, linewise: false })
    }
}

/// Paragraph object `ip` / `ap` (line-wise).
pub fn paragraph(rope: &Rope, pos: usize, around: bool) -> Option<TextObject> {
    let last = text::line_count(rope) - 1;
    let line = rope.char_to_line(pos.min(rope.len_chars()));
    let blank = |l: usize| text::line_text(rope, l).trim().is_empty();
    let kind = blank(line);
    let mut s = line;
    while s > 0 && blank(s - 1) == kind {
        s -= 1;
    }
    let mut e = line;
    while e < last && blank(e + 1) == kind {
        e += 1;
    }
    if around {
        while e < last && blank(e + 1) != kind {
            e += 1;
        }
    }
    Some(TextObject { start: text::line_start(rope, s), end: text::line_end_incl(rope, e), linewise: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        let r = Rope::from_str("foo bar  baz");
        assert_eq!(word(&r, 5, false, false).map(|t| (t.start, t.end)), Some((4, 7)));
        assert_eq!(word(&r, 5, false, true).map(|t| (t.start, t.end)), Some((4, 9)));
        assert_eq!(word(&r, 10, false, true).map(|t| (t.start, t.end)), Some((7, 12)));
    }

    #[test]
    fn pairs_and_quotes() {
        let r = Rope::from_str("f(a, (b), \"x y\")");
        assert_eq!(pair(&r, 3, '(', ')', false).map(|t| (t.start, t.end)), Some((2, 15)));
        assert_eq!(pair(&r, 6, '(', ')', false).map(|t| (t.start, t.end)), Some((6, 7)));
        assert_eq!(pair(&r, 6, '(', ')', true).map(|t| (t.start, t.end)), Some((5, 8)));
        assert_eq!(quote(&r, 12, '"', false).map(|t| (t.start, t.end)), Some((11, 14)));
        let b = Rope::from_str("fn x() {\n    a;\n    b;\n}\n");
        let t = pair(&b, 14, '{', '}', false).unwrap();
        assert_eq!(b.slice(t.start..t.end).to_string(), "    a;\n    b;\n");
    }

    #[test]
    fn paragraphs() {
        let r = Rope::from_str("a\nb\n\nc\n");
        let t = paragraph(&r, 0, false).unwrap();
        assert_eq!((t.start, t.end), (0, 4));
        let t = paragraph(&r, 0, true).unwrap();
        assert_eq!((t.start, t.end), (0, 5));
    }
}
