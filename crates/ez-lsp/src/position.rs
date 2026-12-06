//! Conversion between rope char indices and LSP positions.

use ropey::Rope;

use crate::{LspPosition, PositionEncoding};

fn units(c: char, enc: PositionEncoding) -> usize {
    match enc {
        PositionEncoding::Utf8 => c.len_utf8(),
        PositionEncoding::Utf16 => c.len_utf16(),
        PositionEncoding::Utf32 => 1,
    }
}

/// Number of chars on `line`, excluding its line break.
pub(crate) fn line_content_len(rope: &Rope, line: usize) -> usize {
    let slice = rope.line(line);
    let mut n = slice.len_chars();
    if n == 0 {
        return 0;
    }
    match slice.char(n - 1) {
        '\n' => {
            n -= 1;
            if n > 0 && slice.char(n - 1) == '\r' {
                n -= 1;
            }
        }
        '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}' => n -= 1,
        _ => {}
    }
    n
}

/// Convert a rope char index into an LSP position in the given encoding.
/// Indices past the end of the document are clamped to the end.
pub fn char_to_lsp(rope: &Rope, char_idx: usize, enc: PositionEncoding) -> LspPosition {
    let idx = char_idx.min(rope.len_chars());
    let line = rope.char_to_line(idx);
    let start = rope.line_to_char(line);
    let character = match enc {
        PositionEncoding::Utf32 => idx - start,
        PositionEncoding::Utf16 => rope.char_to_utf16_cu(idx) - rope.char_to_utf16_cu(start),
        PositionEncoding::Utf8 => rope.char_to_byte(idx) - rope.char_to_byte(start),
    };
    LspPosition { line: line as u32, character: character as u32 }
}

/// Convert an LSP position into a rope char index. A `character` past the end of the line clamps to the line end
/// (before the line break); a line past the end of the document clamps to the document end. A position that falls
/// inside a multi-unit character resolves to the end of that character.
pub fn lsp_to_char(rope: &Rope, pos: LspPosition, enc: PositionEncoding) -> usize {
    let line = pos.line as usize;
    if line >= rope.len_lines() {
        return rope.len_chars();
    }
    let start = rope.line_to_char(line);
    let len = line_content_len(rope, line);
    let target = pos.character as usize;
    if enc == PositionEncoding::Utf32 {
        return start + target.min(len);
    }
    let mut acc = 0;
    let mut i = 0;
    for c in rope.line(line).chars().take(len) {
        if acc >= target {
            break;
        }
        acc += units(c, enc);
        i += 1;
    }
    start + i
}

/// Convert an offset measured in `enc` units within `s` into a char offset (clamped to the string length).
pub(crate) fn units_to_chars(s: &str, offset: usize, enc: PositionEncoding) -> usize {
    let mut acc = 0;
    let mut i = 0;
    for c in s.chars() {
        if acc >= offset {
            break;
        }
        acc += units(c, enc);
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;
    use PositionEncoding::*;

    fn p(line: u32, character: u32) -> LspPosition {
        LspPosition { line, character }
    }

    #[test]
    fn non_ascii_all_encodings() {
        // a(1 byte, 1 cu) é(2 bytes, 1 cu) 𝄞(4 bytes, 2 cu) b
        let rope = Rope::from_str("x\naé𝄞b\nlast");
        let line_start = 2;
        let expected = [
            // (char offset within line, utf8, utf16, utf32)
            (0, 0, 0, 0),
            (1, 1, 1, 1),
            (2, 3, 2, 2),
            (3, 7, 4, 3),
            (4, 8, 5, 4),
        ];
        for (off, u8c, u16c, u32c) in expected {
            let idx = line_start + off;
            assert_eq!(char_to_lsp(&rope, idx, Utf8), p(1, u8c));
            assert_eq!(char_to_lsp(&rope, idx, Utf16), p(1, u16c));
            assert_eq!(char_to_lsp(&rope, idx, Utf32), p(1, u32c));
            assert_eq!(lsp_to_char(&rope, p(1, u8c), Utf8), idx);
            assert_eq!(lsp_to_char(&rope, p(1, u16c), Utf16), idx);
            assert_eq!(lsp_to_char(&rope, p(1, u32c), Utf32), idx);
        }
    }

    #[test]
    fn clamping() {
        let rope = Rope::from_str("ab\r\ncd\n");
        // past end of line clamps before the CRLF
        assert_eq!(lsp_to_char(&rope, p(0, 99), Utf16), 2);
        assert_eq!(lsp_to_char(&rope, p(0, 99), Utf32), 2);
        assert_eq!(lsp_to_char(&rope, p(0, 99), Utf8), 2);
        assert_eq!(lsp_to_char(&rope, p(1, 99), Utf8), 6);
        // the empty last line
        assert_eq!(lsp_to_char(&rope, p(2, 5), Utf16), 7);
        // lines past the end clamp to the document end
        assert_eq!(lsp_to_char(&rope, p(10, 0), Utf16), rope.len_chars());
        assert_eq!(char_to_lsp(&rope, 1000, Utf16), p(2, 0));
    }

    #[test]
    fn inside_surrogate_pair() {
        let rope = Rope::from_str("𝄞z");
        assert_eq!(lsp_to_char(&rope, p(0, 1), Utf16), 1);
        assert_eq!(lsp_to_char(&rope, p(0, 2), Utf8), 1);
    }

    #[test]
    fn label_units() {
        assert_eq!(units_to_chars("é𝄞x", 3, Utf16), 2);
        assert_eq!(units_to_chars("é𝄞x", 6, Utf8), 2);
        assert_eq!(units_to_chars("é𝄞x", 2, Utf32), 2);
    }
}
