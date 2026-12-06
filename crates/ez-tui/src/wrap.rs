//! Screen-row layout of a view: buffer lines, closed folds and soft wrap.
//!
//! Every place that maps between buffer lines and screen rows (drawing,
//! scrolling, mouse hits) goes through [`Layout`], so they agree.

use ez_core::fold::FoldMap;
use ez_core::{Rope, text};

/// One screen row: the part of buffer line `line` from char `start` to `end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub line: usize,
    /// Char offsets in the document; `end` is the line end (before the newline) on the last row.
    pub start: usize,
    pub end: usize,
    /// Visual column of `start` within the line.
    pub col: usize,
    pub first: bool,
    pub last: bool,
}

pub struct Layout<'a> {
    pub rope: &'a Rope,
    pub folds: &'a FoldMap,
    pub tab_width: usize,
    /// Text width when soft wrap is on.
    pub wrap: Option<usize>,
}

impl Layout<'_> {
    fn last_line(&self) -> usize {
        text::line_count(self.rope) - 1
    }

    /// The screen rows of one buffer line (one row without wrap).
    pub fn line_rows(&self, line: usize) -> Vec<Row> {
        let ls = text::line_start(self.rope, line);
        let len = text::line_len(self.rope, line);
        let whole = Row { line, start: ls, end: ls + len, col: 0, first: true, last: true };
        let Some(width) = self.wrap.filter(|w| *w > 1) else { return vec![whole] };
        let tw = self.tab_width.max(1);
        let mut rows = Vec::new();
        let (mut seg_start, mut seg_col) = (ls, 0usize);
        // Position and column just after the last blank in the current row.
        let mut brk: Option<(usize, usize)> = None;
        let mut col = 0usize;
        let mut prev = None;
        for (i, ch) in self.rope.slice(ls..ls + len).chars().enumerate() {
            let pos = ls + i;
            let w = text::cell_width(prev, ch, col, tw);
            prev = Some(ch);
            if w > 0 && col + w > seg_col + width && pos > seg_start {
                // Break after the last blank if there is one, else here.
                let (at, at_col) = brk.filter(|(p, _)| *p > seg_start).unwrap_or((pos, col));
                rows.push(Row { line, start: seg_start, end: at, col: seg_col, first: rows.is_empty(), last: false });
                seg_start = at;
                seg_col = at_col;
                brk = None;
            }
            col += w;
            if ch == ' ' || ch == '\t' {
                brk = Some((pos + 1, col));
            }
        }
        rows.push(Row { line, start: seg_start, end: ls + len, col: seg_col, first: rows.is_empty(), last: true });
        rows
    }

    pub fn row_count(&self, line: usize) -> usize {
        if self.wrap.is_none() { 1 } else { self.line_rows(line).len() }
    }

    /// Index of the row of `line` that shows `pos`.
    pub fn row_of(&self, line: usize, pos: usize) -> usize {
        let rows = self.line_rows(line);
        rows.iter().position(|r| pos < r.end || r.last).unwrap_or(0).min(rows.len() - 1)
    }

    /// Up to `n` rows starting at the top of buffer line `top`.
    pub fn rows_from(&self, top: usize, n: usize) -> Vec<Row> {
        let last = self.last_line();
        let mut out = Vec::with_capacity(n);
        let mut l = Some(self.folds.display_line(top.min(last)));
        while let Some(line) = l {
            for r in self.line_rows(line) {
                if out.len() >= n {
                    return out;
                }
                out.push(r);
            }
            l = self.folds.next_visible(line, last + 1);
        }
        out
    }

    /// Rows from the top of line `top` to row `seg` of line `line`, stopping at `cap`.
    pub fn rows_between(&self, top: usize, line: usize, seg: usize, cap: usize) -> usize {
        if self.wrap.is_none() {
            return self.folds.rows_between(top, line) + seg;
        }
        let last = self.last_line();
        let mut n = 0;
        let mut l = Some(self.folds.display_line(top));
        while let Some(x) = l {
            if x >= line || n > cap {
                break;
            }
            n += self.row_count(x);
            l = self.folds.next_visible(x, last + 1);
        }
        n + seg
    }

    /// The top line that puts row `seg` of `line` about `above` rows down
    /// (never more): the scroll position for "cursor N rows from the top".
    pub fn top_for(&self, line: usize, seg: usize, above: usize) -> usize {
        if self.wrap.is_none() {
            return self.folds.retreat(line, above.saturating_sub(seg));
        }
        let mut room = above.saturating_sub(seg);
        let mut top = line;
        while room > 0 {
            let Some(prev) = self.folds.prev_visible(top) else { break };
            let n = self.row_count(prev);
            if n > room {
                break;
            }
            room -= n;
            top = prev;
        }
        top
    }

    /// The last buffer line whose first row is within `n` rows from `top`.
    pub fn line_at_row(&self, top: usize, n: usize) -> usize {
        let rows = self.rows_from(top, n + 1);
        rows.last().map(|r| r.line).unwrap_or(top)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout_rows(src: &str, width: usize) -> Vec<(usize, usize, usize)> {
        let rope = Rope::from_str(src);
        let fm = FoldMap::default();
        let l = Layout { rope: &rope, folds: &fm, tab_width: 4, wrap: Some(width) };
        l.rows_from(0, 100).iter().map(|r| (r.line, r.start, r.end)).collect()
    }

    #[test]
    fn wraps_at_word_boundaries() {
        // "hello world foo" at width 8: "hello " | "world " | "foo"
        assert_eq!(layout_rows("hello world foo\nx\n", 8), [(0, 0, 6), (0, 6, 12), (0, 12, 15), (1, 16, 17)]);
        // A word longer than the width is split.
        assert_eq!(layout_rows("abcdefghij", 4), [(0, 0, 4), (0, 4, 8), (0, 8, 10)]);
    }

    #[test]
    fn scrolling_helpers() {
        let rope = Rope::from_str("aaaa aaaa aaaa\nb\nc\n");
        let fm = FoldMap::default();
        let l = Layout { rope: &rope, folds: &fm, tab_width: 4, wrap: Some(5) };
        assert_eq!(l.row_count(0), 3);
        assert_eq!(l.row_of(0, 11), 2);
        assert_eq!(l.rows_between(0, 2, 0, 100), 4);
        // Two rows above line 2: only line 1 fits (line 0 needs three).
        assert_eq!(l.top_for(2, 0, 2), 1);
        assert_eq!(l.top_for(2, 0, 4), 0);
        assert_eq!(l.line_at_row(0, 3), 1);
    }
}
