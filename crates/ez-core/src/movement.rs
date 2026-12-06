//! Pure cursor-movement functions over a rope. All positions are char
//! indices. These are shared by the Vim engine, the standard engine and
//! mouse handling.

use ropey::Rope;

use crate::text::{self, CharClass, big_class, char_class};

fn class_fn(big: bool) -> fn(char) -> CharClass {
    if big { big_class } else { char_class }
}

/// Move left by `n` grapheme clusters within the line.
pub fn left(rope: &Rope, pos: usize, n: usize) -> usize {
    let line = rope.char_to_line(pos.min(rope.len_chars()));
    let start = text::line_start(rope, line);
    let mut p = text::grapheme_start(rope, pos.min(rope.len_chars()));
    for _ in 0..n {
        if p <= start {
            break;
        }
        p = text::prev_grapheme(rope, p);
    }
    p.max(start)
}

/// Move right within the line. `allow_eol` lets the cursor sit just past
/// the last char (Insert mode); otherwise it stops on the last char.
pub fn right(rope: &Rope, pos: usize, n: usize, allow_eol: bool) -> usize {
    let line = rope.char_to_line(pos.min(rope.len_chars()));
    let end = text::line_end(rope, line);
    let start = text::line_start(rope, line);
    let max = if allow_eol || end == start { end } else { text::grapheme_start(rope, end - 1) };
    let mut p = pos;
    for _ in 0..n {
        if p >= max {
            break;
        }
        p = text::next_grapheme(rope, p);
    }
    p.min(max)
}

/// Vim `w` / `W`.
pub fn next_word_start(rope: &Rope, pos: usize, big: bool) -> usize {
    let cls = class_fn(big);
    let len = rope.len_chars();
    if pos >= len {
        return len;
    }
    let mut i = pos;
    let c0 = cls(rope.char(i));
    if matches!(c0, CharClass::Word | CharClass::Punct) {
        while i < len && cls(rope.char(i)) == c0 {
            i += 1;
        }
    }
    while i < len {
        let c = rope.char(i);
        if c == '\n' {
            i += 1;
            if i < len && rope.char(i) == '\n' {
                return i; // empty line counts as a word
            }
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        break;
    }
    i
}

/// Vim `b` / `B`.
pub fn prev_word_start(rope: &Rope, pos: usize, big: bool) -> usize {
    let cls = class_fn(big);
    if pos == 0 {
        return 0;
    }
    let mut i = pos.min(rope.len_chars()) - 1;
    while i > 0 && rope.char(i).is_whitespace() {
        if rope.char(i) == '\n' && rope.char(i - 1) == '\n' {
            return i;
        }
        i -= 1;
    }
    if rope.char(i).is_whitespace() {
        return i;
    }
    let c0 = cls(rope.char(i));
    while i > 0 && cls(rope.char(i - 1)) == c0 {
        i -= 1;
    }
    i
}

/// Vim `e` / `E`.
pub fn word_end(rope: &Rope, pos: usize, big: bool) -> usize {
    let cls = class_fn(big);
    let len = rope.len_chars();
    if len == 0 {
        return 0;
    }
    let mut i = pos + 1;
    if i >= len {
        return len - 1;
    }
    while i < len && rope.char(i).is_whitespace() {
        i += 1;
    }
    if i >= len {
        return len - 1;
    }
    let c0 = cls(rope.char(i));
    while i + 1 < len && cls(rope.char(i + 1)) == c0 {
        i += 1;
    }
    i
}

/// Vim `ge` / `gE`.
pub fn prev_word_end(rope: &Rope, pos: usize, big: bool) -> usize {
    let cls = class_fn(big);
    let len = rope.len_chars();
    if len == 0 || pos == 0 {
        return 0;
    }
    let mut i = pos.min(len - 1);
    let c0 = cls(rope.char(i));
    if matches!(c0, CharClass::Word | CharClass::Punct) {
        while i > 0 && cls(rope.char(i - 1)) == c0 {
            i -= 1;
        }
    }
    if i == 0 {
        return 0;
    }
    i -= 1;
    while i > 0 && rope.char(i).is_whitespace() {
        if rope.char(i) == '\n' && rope.char(i - 1) == '\n' {
            return i;
        }
        i -= 1;
    }
    i
}

/// Move `delta` lines up/down, aiming for visual column `col`.
pub fn vertical(rope: &Rope, pos: usize, delta: isize, col: usize, tab_width: usize) -> usize {
    let line = rope.char_to_line(pos.min(rope.len_chars()));
    let last = text::line_count(rope) - 1;
    let target = (line as isize + delta).clamp(0, last as isize) as usize;
    text::pos_at_visual_col(rope, target, col, tab_width)
}

pub fn goto_line(rope: &Rope, line: usize) -> usize {
    let last = text::line_count(rope) - 1;
    text::first_non_blank(rope, line.min(last))
}

fn is_blank_line(rope: &Rope, line: usize) -> bool {
    text::line_text(rope, line).trim().is_empty()
}

/// Vim `}` (forward) / `{` (backward): next/previous blank line.
pub fn paragraph(rope: &Rope, pos: usize, forward: bool) -> usize {
    let last = text::line_count(rope) - 1;
    let mut line = rope.char_to_line(pos.min(rope.len_chars()));
    if forward {
        while line < last && is_blank_line(rope, line) {
            line += 1;
        }
        while line < last && !is_blank_line(rope, line) {
            line += 1;
        }
        if line == last && !is_blank_line(rope, line) {
            return text::line_end(rope, line).saturating_sub(1).max(text::line_start(rope, line));
        }
    } else {
        while line > 0 && is_blank_line(rope, line) {
            line -= 1;
        }
        while line > 0 && !is_blank_line(rope, line) {
            line -= 1;
        }
    }
    text::line_start(rope, line)
}

/// Vim `f`/`F`/`t`/`T` within the current line. Returns `None` if the
/// char is not found `count` times.
pub fn find_char(rope: &Rope, pos: usize, ch: char, forward: bool, till: bool, count: usize) -> Option<usize> {
    let line = rope.char_to_line(pos.min(rope.len_chars()));
    let start = text::line_start(rope, line);
    let end = text::line_end(rope, line);
    let mut found = 0;
    if forward {
        let mut i = pos + 1;
        while i < end {
            if rope.char(i) == ch {
                found += 1;
                if found == count {
                    return Some(if till { i - 1 } else { i });
                }
            }
            i += 1;
        }
    } else {
        let mut i = pos;
        while i > start {
            i -= 1;
            if rope.char(i) == ch {
                found += 1;
                if found == count {
                    return Some(if till { i + 1 } else { i });
                }
            }
        }
    }
    None
}

const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];

/// Vim `%`: jump to the bracket matching the first bracket at or after the
/// cursor on the current line.
pub fn match_bracket(rope: &Rope, pos: usize) -> Option<usize> {
    let line = rope.char_to_line(pos.min(rope.len_chars()));
    let end = text::line_end(rope, line);
    let mut i = pos;
    while i < end {
        let c = rope.char(i);
        for (o, cl) in PAIRS {
            if c == o {
                return scan_match(rope, i, o, cl, true);
            }
            if c == cl {
                return scan_match(rope, i, o, cl, false);
            }
        }
        i += 1;
    }
    None
}

fn scan_match(rope: &Rope, at: usize, open: char, close: char, forward: bool) -> Option<usize> {
    let mut depth = 0usize;
    if forward {
        for (i, c) in rope.chars_at(at).enumerate() {
            if c == open {
                depth += 1;
            } else if c == close {
                depth -= 1;
                if depth == 0 {
                    return Some(at + i);
                }
            }
        }
    } else {
        let mut i = at + 1;
        while i > 0 {
            i -= 1;
            let c = rope.char(i);
            if c == close {
                depth += 1;
            } else if c == open {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
    }
    None
}

/// Word boundaries around `pos` (used by double-click and `*`).
pub fn word_at(rope: &Rope, pos: usize) -> Option<(usize, usize)> {
    let len = rope.len_chars();
    if pos >= len || !text::is_word_char(rope.char(pos)) {
        return None;
    }
    let mut s = pos;
    while s > 0 && text::is_word_char(rope.char(s - 1)) {
        s -= 1;
    }
    let mut e = pos;
    while e < len && text::is_word_char(rope.char(e)) {
        e += 1;
    }
    Some((s, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> Rope {
        Rope::from_str(s)
    }

    #[test]
    fn word_motions() {
        let t = r("foo.bar  baz\n\nqux");
        assert_eq!(next_word_start(&t, 0, false), 3);
        assert_eq!(next_word_start(&t, 3, false), 4);
        assert_eq!(next_word_start(&t, 0, true), 9);
        assert_eq!(next_word_start(&t, 9, false), 13); // empty line
        assert_eq!(next_word_start(&t, 13, false), 14);
        assert_eq!(prev_word_start(&t, 14, false), 13);
        assert_eq!(prev_word_start(&t, 13, false), 9);
        assert_eq!(prev_word_start(&t, 9, true), 0);
        assert_eq!(word_end(&t, 0, false), 2);
        assert_eq!(word_end(&t, 2, false), 3);
        assert_eq!(word_end(&t, 0, true), 6);
        assert_eq!(prev_word_end(&t, 9, false), 6);
    }

    #[test]
    fn find_and_match() {
        let t = r("call(a, (b), c)");
        assert_eq!(find_char(&t, 0, ',', true, false, 1), Some(6));
        assert_eq!(find_char(&t, 0, ',', true, false, 2), Some(11));
        assert_eq!(find_char(&t, 0, ',', true, true, 1), Some(5));
        assert_eq!(find_char(&t, 14, '(', false, false, 1), Some(8));
        assert_eq!(match_bracket(&t, 0), Some(14));
        assert_eq!(match_bracket(&t, 14), Some(4));
    }

    #[test]
    fn paragraphs() {
        let t = r("a\nb\n\nc\nd\n");
        assert_eq!(paragraph(&t, 0, true), 4);
        assert_eq!(paragraph(&t, 7, false), 4);
    }
}
