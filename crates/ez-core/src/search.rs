//! Regex search over a rope.

use regex::{Regex, RegexBuilder};
use ropey::Rope;

/// Build a search regex. Uses smart-case (case-insensitive unless the
/// pattern contains an uppercase letter). An invalid regex falls back to a
/// literal search so users can type `foo(` without errors.
pub fn build_regex(pattern: &str) -> Option<Regex> {
    if pattern.is_empty() {
        return None;
    }
    let insensitive = !pattern.chars().any(|c| c.is_uppercase());
    RegexBuilder::new(pattern)
        .case_insensitive(insensitive)
        .multi_line(true)
        .build()
        .or_else(|_| RegexBuilder::new(&regex::escape(pattern)).case_insensitive(insensitive).build())
        .ok()
}

/// Find the next match starting strictly after (`forward`) or strictly
/// before (`!forward`) `from`, wrapping around the document.
/// Returns `(start, end, wrapped)` in char indices.
pub fn find(rope: &Rope, re: &Regex, from: usize, forward: bool) -> Option<(usize, usize, bool)> {
    let text = rope.to_string();
    let from_byte = rope.char_to_byte(from.min(rope.len_chars()));
    let to_chars = |s: usize, e: usize| (rope.byte_to_char(s), rope.byte_to_char(e));
    if forward {
        let start_byte = next_char_boundary(&text, from_byte);
        if let Some(m) = re.find_at(&text, start_byte) {
            let (s, e) = to_chars(m.start(), m.end());
            return Some((s, e, false));
        }
        re.find(&text).map(|m| {
            let (s, e) = to_chars(m.start(), m.end());
            (s, e, true)
        })
    } else {
        let mut last_before = None;
        let mut last_any = None;
        for m in re.find_iter(&text) {
            if m.start() < from_byte {
                last_before = Some(m);
            }
            last_any = Some(m);
        }
        if let Some(m) = last_before {
            let (s, e) = to_chars(m.start(), m.end());
            Some((s, e, false))
        } else {
            last_any.map(|m| {
                let (s, e) = to_chars(m.start(), m.end());
                (s, e, true)
            })
        }
    }
}

fn next_char_boundary(text: &str, byte: usize) -> usize {
    let mut b = byte + 1;
    while b < text.len() && !text.is_char_boundary(b) {
        b += 1;
    }
    b.min(text.len())
}

/// All matches whose start lies in the char range `[start, end)`; used to
/// highlight matches in the visible viewport.
pub fn matches_in(rope: &Rope, re: &Regex, start: usize, end: usize) -> Vec<(usize, usize)> {
    let end = end.min(rope.len_chars());
    if start >= end {
        return Vec::new();
    }
    let slice = rope.slice(start..end).to_string();
    let base_byte = rope.char_to_byte(start);
    re.find_iter(&slice)
        .filter(|m| m.end() > m.start())
        .map(|m| (rope.byte_to_char(base_byte + m.start()), rope.byte_to_char(base_byte + m.end())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_backward_wrap() {
        let r = Rope::from_str("foo bar foo baz");
        let re = build_regex("foo").unwrap();
        assert_eq!(find(&r, &re, 0, true), Some((8, 11, false)));
        assert_eq!(find(&r, &re, 8, true), Some((0, 3, true)));
        assert_eq!(find(&r, &re, 8, false), Some((0, 3, false)));
        assert_eq!(find(&r, &re, 0, false), Some((8, 11, true)));
        let re = build_regex("Foo(").unwrap();
        assert_eq!(find(&r, &re, 0, true), None);
    }
}
