//! Small helpers over [`Rope`] used throughout the editor.

use ropey::Rope;

/// Character classes used by word motions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharClass {
    Whitespace,
    Eol,
    Word,
    Punct,
}

pub fn char_class(c: char) -> CharClass {
    if c == '\n' || c == '\r' {
        CharClass::Eol
    } else if c.is_whitespace() {
        CharClass::Whitespace
    } else if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

/// For WORD motions everything that is not whitespace is one class.
pub fn big_class(c: char) -> CharClass {
    match char_class(c) {
        CharClass::Punct => CharClass::Word,
        other => other,
    }
}

pub fn is_word_char(c: char) -> bool {
    char_class(c) == CharClass::Word
}

/// Number of lines as the user sees them. A trailing newline does not
/// create an extra visible line unless the document is empty.
pub fn line_count(rope: &Rope) -> usize {
    let n = rope.len_lines();
    if n > 1 && rope.line(n - 1).len_chars() == 0 { n - 1 } else { n.max(1) }
}

/// Length of a line in chars, excluding its line terminator.
pub fn line_len(rope: &Rope, line: usize) -> usize {
    if line >= rope.len_lines() {
        return 0;
    }
    let sl = rope.line(line);
    let mut len = sl.len_chars();
    if len > 0 && sl.char(len - 1) == '\n' {
        len -= 1;
        if len > 0 && sl.char(len - 1) == '\r' {
            len -= 1;
        }
    }
    len
}

pub fn line_start(rope: &Rope, line: usize) -> usize {
    rope.line_to_char(line.min(rope.len_lines().saturating_sub(1)))
}

/// Char index just past the last non-terminator char of `line`.
pub fn line_end(rope: &Rope, line: usize) -> usize {
    line_start(rope, line) + line_len(rope, line)
}

/// Char index of the start of the next line (or the end of the document).
pub fn line_end_incl(rope: &Rope, line: usize) -> usize {
    if line + 1 >= rope.len_lines() { rope.len_chars() } else { rope.line_to_char(line + 1) }
}

pub fn char_at(rope: &Rope, pos: usize) -> Option<char> {
    if pos < rope.len_chars() { Some(rope.char(pos)) } else { None }
}

/// The text of a line without its terminator.
pub fn line_text(rope: &Rope, line: usize) -> String {
    let start = line_start(rope, line);
    rope.slice(start..start + line_len(rope, line)).to_string()
}

/// Leading whitespace of a line.
pub fn indent_of(rope: &Rope, line: usize) -> String {
    line_text(rope, line).chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

pub fn first_non_blank(rope: &Rope, line: usize) -> usize {
    let start = line_start(rope, line);
    let len = line_len(rope, line);
    let mut i = 0;
    while i < len {
        let c = rope.char(start + i);
        if c != ' ' && c != '\t' {
            break;
        }
        i += 1;
    }
    start + i
}

/// Visual column of a char position, expanding tabs.
pub fn visual_col(rope: &Rope, pos: usize, tab_width: usize) -> usize {
    let line = rope.char_to_line(pos);
    let start = rope.line_to_char(line);
    let mut col = 0;
    let mut prev = None;
    for c in rope.slice(start..pos).chars() {
        col += cell_width(prev, c, col, tab_width);
        prev = Some(c);
    }
    col
}

/// Char position on `line` closest to visual column `col`.
pub fn pos_at_visual_col(rope: &Rope, line: usize, col: usize, tab_width: usize) -> usize {
    let start = line_start(rope, line);
    let len = line_len(rope, line);
    let mut vc = 0;
    let mut prev = None;
    for (i, c) in rope.slice(start..start + len).chars().enumerate() {
        let w = cell_width(prev, c, vc, tab_width);
        if vc + w > col {
            return grapheme_start(rope, start + i);
        }
        vc += w;
        prev = Some(c);
    }
    start + len
}

/// Terminal cell width of a char: 0 for combining marks and other
/// zero-width chars (they join the previous cell), 2 for wide chars.
/// Control chars count as 1 because the editor draws them as `·`.
pub fn char_width(c: char) -> usize {
    if c.is_control() {
        return 1;
    }
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(1)
}

/// Cell width of `c` at visual column `col` when it follows `prev` on the
/// line: tabs expand, and a char joined by a zero-width joiner (emoji
/// sequences) shares the previous cell.
pub fn cell_width(prev: Option<char>, c: char, col: usize, tab_width: usize) -> usize {
    if c == '\t' {
        let tw = tab_width.max(1);
        return tw - col % tw;
    }
    if prev == Some('\u{200D}') {
        return 0;
    }
    char_width(c)
}

/// Lines longer than this are stepped by chars rather than grapheme clusters.
const MAX_GRAPHEME_LINE: usize = 20_000;

/// Grapheme cluster boundaries are looked up within the line holding `pos`.
fn line_graphemes(rope: &Rope, pos: usize) -> Option<(usize, String)> {
    let pos = pos.min(rope.len_chars());
    let line = rope.char_to_line(pos);
    let start = rope.line_to_char(line);
    let len = rope.line(line).len_chars();
    (len <= MAX_GRAPHEME_LINE).then(|| (start, rope.slice(start..start + len).to_string()))
}

/// Start of the grapheme cluster after the one at `pos` (or `pos + 1`).
pub fn next_grapheme(rope: &Rope, pos: usize) -> usize {
    let len = rope.len_chars();
    if pos >= len {
        return len;
    }
    let Some((start, s)) = line_graphemes(rope, pos) else { return pos + 1 };
    let mut chars = 0;
    for g in unicode_segmentation::UnicodeSegmentation::graphemes(s.as_str(), true) {
        chars += g.chars().count();
        if start + chars > pos {
            return start + chars;
        }
    }
    pos + 1
}

/// Start of the grapheme cluster before the one containing `pos`.
pub fn prev_grapheme(rope: &Rope, pos: usize) -> usize {
    if pos == 0 {
        return 0;
    }
    let p = grapheme_start(rope, pos);
    if p < pos {
        return p;
    }
    grapheme_start(rope, pos - 1)
}

/// Start of the grapheme cluster containing `pos`.
pub fn grapheme_start(rope: &Rope, pos: usize) -> usize {
    let Some((start, s)) = line_graphemes(rope, pos) else { return pos };
    let mut at = start;
    for g in unicode_segmentation::UnicodeSegmentation::graphemes(s.as_str(), true) {
        let n = g.chars().count();
        if at + n > pos {
            return at;
        }
        at += n;
    }
    pos
}

/// Detect the dominant line ending of a text.
pub fn detect_crlf(text: &str) -> bool {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count();
    crlf > 0 && crlf * 2 >= lf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_helpers() {
        let r = Rope::from_str("ab\n\tcd\r\n\n");
        assert_eq!(line_count(&r), 3);
        assert_eq!(line_len(&r, 0), 2);
        assert_eq!(line_len(&r, 1), 3);
        assert_eq!(line_len(&r, 2), 0);
        assert_eq!(first_non_blank(&r, 1), 4);
        assert_eq!(visual_col(&r, 4, 4), 4);
        assert_eq!(pos_at_visual_col(&r, 1, 2, 4), 3);
        assert_eq!(line_count(&Rope::from_str("")), 1);
    }

    #[test]
    fn grapheme_clusters() {
        // "e" + combining acute, then a ZWJ family emoji, then "x".
        let r = Rope::from_str("e\u{301}\u{1F468}\u{200D}\u{1F469}x\n");
        assert_eq!(next_grapheme(&r, 0), 2);
        assert_eq!(next_grapheme(&r, 2), 5);
        assert_eq!(prev_grapheme(&r, 5), 2);
        assert_eq!(prev_grapheme(&r, 2), 0);
        assert_eq!(grapheme_start(&r, 1), 0);
        assert_eq!(grapheme_start(&r, 4), 2);
        // e+accent is 1 cell, the family 2 cells.
        assert_eq!(visual_col(&r, 5, 4), 3);
        assert_eq!(pos_at_visual_col(&r, 0, 2, 4), 2);
    }
}
