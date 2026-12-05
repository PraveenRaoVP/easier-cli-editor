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
    for c in rope.slice(start..pos).chars() {
        col += if c == '\t' { tab_width - (col % tab_width) } else { char_width(c) };
    }
    col
}

/// Char position on `line` closest to visual column `col`.
pub fn pos_at_visual_col(rope: &Rope, line: usize, col: usize, tab_width: usize) -> usize {
    let start = line_start(rope, line);
    let len = line_len(rope, line);
    let mut vc = 0;
    for (i, c) in rope.slice(start..start + len).chars().enumerate() {
        let w = if c == '\t' { tab_width - (vc % tab_width) } else { char_width(c) };
        if vc + w > col {
            return start + i;
        }
        vc += w;
    }
    start + len
}

/// Terminal cell width of a char. Kept dependency-free in core with a
/// conservative approximation; the TUI uses unicode-width for rendering.
pub fn char_width(c: char) -> usize {
    let cp = c as u32;
    if cp < 0x20 {
        return 0;
    }
    // Common wide ranges: CJK, Hangul, fullwidth forms, emoji.
    if (0x1100..=0x115F).contains(&cp)
        || (0x2E80..=0xA4CF).contains(&cp)
        || (0xAC00..=0xD7A3).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE30..=0xFE4F).contains(&cp)
        || (0xFF00..=0xFF60).contains(&cp)
        || (0xFFE0..=0xFFE6).contains(&cp)
        || (0x1F300..=0x1F64F).contains(&cp)
        || (0x1F900..=0x1F9FF).contains(&cp)
        || (0x20000..=0x3FFFD).contains(&cp)
    {
        2
    } else {
        1
    }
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
}
