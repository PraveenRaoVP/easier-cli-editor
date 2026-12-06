//! Code folding.
//!
//! Fold ranges come from a [`FoldSource`]: explicit ranges (from a syntax
//! tree or a language server) or indentation (Vim's `foldmethod=indent`,
//! VS Code's indentation strategy), where a line whose next non-blank line is
//! indented deeper starts a fold that runs until the indentation returns.
//! Closed folds are stored as char offsets of their first and last line
//! starts, so they follow edits through [`Document::changes_since`].

use ropey::Rope;

use crate::document::Document;
use crate::text;
use crate::transaction::Assoc;

/// Visual indentation of a line, or `None` for a blank line.
fn indent(rope: &Rope, line: usize, tab_width: usize) -> Option<usize> {
    let mut col = 0;
    for c in rope.line(line).chars() {
        match c {
            ' ' => col += 1,
            '\t' => col += tab_width - col % tab_width,
            '\n' | '\r' => return None,
            _ => return Some(col),
        }
    }
    None
}

fn next_nonblank(rope: &Rope, from: usize, tab_width: usize) -> Option<(usize, usize)> {
    (from..text::line_count(rope)).find_map(|l| indent(rope, l, tab_width).map(|i| (l, i)))
}

/// End line of the fold headed by `header` (whose indentation is `ind`), if any.
fn fold_end(rope: &Rope, header: usize, ind: usize, tab_width: usize) -> Option<usize> {
    let count = text::line_count(rope);
    let mut end = header;
    for l in header + 1..count {
        match indent(rope, l, tab_width) {
            None => {}
            Some(i) if i > ind => end = l,
            Some(_) => break,
        }
    }
    (end > header).then_some(end)
}

/// The fold a command on `line` acts on: the block `line` heads, or else
/// the innermost block containing it. Returns `(header, last_line)`.
pub fn indent_fold_at(rope: &Rope, line: usize, tab_width: usize) -> Option<(usize, usize)> {
    let tab_width = tab_width.max(1);
    let count = text::line_count(rope);
    if line >= count {
        return None;
    }
    // A blank line belongs to the block of the next non-blank line.
    let (line, ind) = match indent(rope, line, tab_width) {
        Some(i) => (line, i),
        None => next_nonblank(rope, line, tab_width)?,
    };
    if let Some((_, next)) = next_nonblank(rope, line + 1, tab_width)
        && next > ind
        && let Some(end) = fold_end(rope, line, ind, tab_width)
    {
        return Some((line, end));
    }
    enclosing_fold(rope, line, ind, tab_width)
}

/// The block that contains `line` (indentation `ind`) in its body.
fn enclosing_fold(rope: &Rope, line: usize, ind: usize, tab_width: usize) -> Option<(usize, usize)> {
    let header = (0..line).rev().find(|&l| indent(rope, l, tab_width).is_some_and(|i| i < ind))?;
    let hind = indent(rope, header, tab_width)?;
    fold_end(rope, header, hind, tab_width).map(|end| (header, end))
}

/// Every indentation fold in the document, ordered by header line.
pub fn all_indent_folds(rope: &Rope, tab_width: usize) -> Vec<(usize, usize)> {
    let tab_width = tab_width.max(1);
    let count = text::line_count(rope);
    let indents: Vec<Option<usize>> = (0..count).map(|l| indent(rope, l, tab_width)).collect();
    let mut out = Vec::new();
    // Stack of open headers: (line, indent).
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut last_nonblank = 0;
    for (l, ind) in indents.iter().enumerate() {
        let Some(ind) = *ind else { continue };
        while let Some(&(h, hi)) = stack.last() {
            if ind <= hi {
                stack.pop();
                if last_nonblank > h {
                    out.push((h, last_nonblank));
                }
            } else {
                break;
            }
        }
        stack.push((l, ind));
        last_nonblank = l;
    }
    while let Some((h, _)) = stack.pop() {
        if last_nonblank > h {
            out.push((h, last_nonblank));
        }
    }
    out.sort_unstable();
    out
}

/// Where fold ranges come from.
#[derive(Debug, Clone, Copy)]
pub enum FoldSource<'a> {
    /// Indentation, with this tab width.
    Indent(usize),
    /// `(header, last_line)` ranges, 0-based, sorted by header (as from a
    /// syntax tree or LSP `foldingRange`).
    Ranges(&'a [(usize, usize)]),
}

impl FoldSource<'_> {
    /// The fold a command on `line` acts on: a block starting on `line`, or
    /// else the innermost block containing it.
    pub fn fold_at(&self, rope: &Rope, line: usize) -> Option<(usize, usize)> {
        match *self {
            FoldSource::Indent(tw) => indent_fold_at(rope, line, tw),
            FoldSource::Ranges(rs) => rs
                .iter()
                .filter(|r| r.0 == line && r.1 > r.0)
                .max_by_key(|r| r.1)
                .or_else(|| innermost(rs, |r| r.0 < line && line <= r.1))
                .copied(),
        }
    }

    /// A block starting exactly on `line` (for gutter clicks).
    pub fn fold_starting_at(&self, rope: &Rope, line: usize) -> Option<(usize, usize)> {
        self.fold_at(rope, line).filter(|r| r.0 == line)
    }

    /// The innermost fold strictly enclosing `r`.
    fn enclosing(&self, rope: &Rope, r: (usize, usize)) -> Option<(usize, usize)> {
        match *self {
            FoldSource::Indent(tw) => {
                let tw = tw.max(1);
                indent(rope, r.0, tw).and_then(|i| enclosing_fold(rope, r.0, i, tw))
            }
            FoldSource::Ranges(rs) => innermost(rs, |c| *c != r && c.0 <= r.0 && r.1 <= c.1).copied(),
        }
    }

    /// Every fold in the document.
    pub fn all(&self, rope: &Rope) -> Vec<(usize, usize)> {
        match *self {
            FoldSource::Indent(tw) => all_indent_folds(rope, tw),
            FoldSource::Ranges(rs) => {
                let mut v: Vec<_> = rs.iter().copied().filter(|r| r.1 > r.0).collect();
                v.sort_unstable();
                v.dedup();
                v
            }
        }
    }
}

/// The smallest range satisfying `pred`.
fn innermost(rs: &[(usize, usize)], pred: impl Fn(&(usize, usize)) -> bool) -> Option<&(usize, usize)> {
    rs.iter().filter(|r| r.1 > r.0 && pred(r)).min_by_key(|r| (r.1 - r.0, std::cmp::Reverse(r.0)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Anchored {
    /// Char offset of the header line's start.
    start: usize,
    /// Char offset of the last line's start.
    end: usize,
}

/// The closed folds of one view.
#[derive(Debug, Clone, Default)]
pub struct Folds {
    closed: Vec<Anchored>,
    version: u64,
}

impl Folds {
    pub fn is_empty(&self) -> bool {
        self.closed.is_empty()
    }

    /// Follow edits made to `doc` since the last call.
    pub fn sync(&mut self, doc: &Document) {
        if self.version == doc.version() {
            return;
        }
        if !self.closed.is_empty() {
            match doc.changes_since(self.version) {
                Some(txs) => {
                    for tx in txs {
                        for f in &mut self.closed {
                            f.start = tx.map_pos(f.start, Assoc::Before);
                            f.end = tx.map_pos(f.end, Assoc::Before);
                        }
                    }
                    let rope = doc.rope();
                    self.closed.retain(|f| {
                        let (s, e) = (f.start.min(rope.len_chars()), f.end.min(rope.len_chars()));
                        rope.char_to_line(s) < rope.char_to_line(e)
                    });
                    // Re-anchor at line starts, so later edits inside the
                    // header line keep the fold attached to it.
                    for f in &mut self.closed {
                        f.start = rope.line_to_char(rope.char_to_line(f.start.min(rope.len_chars())));
                        f.end = rope.line_to_char(rope.char_to_line(f.end.min(rope.len_chars())));
                    }
                    self.closed.dedup();
                }
                None => self.closed.clear(),
            }
        }
        self.version = doc.version();
    }

    fn anchor(rope: &Rope, (s, e): (usize, usize)) -> Anchored {
        Anchored { start: rope.line_to_char(s), end: rope.line_to_char(e) }
    }

    /// Closed folds as `(header, last_line)` pairs, sorted.
    pub fn ranges(&self, rope: &Rope) -> Vec<(usize, usize)> {
        let len = rope.len_chars();
        let mut v: Vec<(usize, usize)> = self
            .closed
            .iter()
            .map(|f| (rope.char_to_line(f.start.min(len)), rope.char_to_line(f.end.min(len))))
            .filter(|(s, e)| s < e)
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    fn contains(&self, rope: &Rope, range: (usize, usize)) -> bool {
        self.ranges(rope).contains(&range)
    }

    /// `zc`: close the fold at `line`; on an already closed fold, close
    /// the one enclosing it. Returns false when there is nothing to fold.
    pub fn close(&mut self, rope: &Rope, line: usize, src: &FoldSource) -> bool {
        let mut target = src.fold_at(rope, line);
        while let Some(r) = target {
            if !self.contains(rope, r) {
                self.closed.push(Self::anchor(rope, r));
                return true;
            }
            target = src.enclosing(rope, r);
        }
        false
    }

    /// `zo`: open every closed fold that contains `line`. Returns whether
    /// anything opened.
    pub fn open(&mut self, rope: &Rope, line: usize) -> bool {
        let before = self.closed.len();
        let len = rope.len_chars();
        self.closed.retain(|f| {
            let s = rope.char_to_line(f.start.min(len));
            let e = rope.char_to_line(f.end.min(len));
            !(s <= line && line <= e)
        });
        self.closed.len() != before
    }

    /// `za`: open when `line` is in a closed fold, close otherwise.
    pub fn toggle(&mut self, rope: &Rope, line: usize, src: &FoldSource) -> bool {
        self.open(rope, line) || self.close(rope, line, src)
    }

    /// Close a fold given as `(header, last_line)` (restoring a session).
    pub fn close_range(&mut self, rope: &Rope, range: (usize, usize)) {
        let lines = text::line_count(rope);
        if range.0 < range.1 && range.1 < lines && !self.contains(rope, range) {
            self.closed.push(Self::anchor(rope, range));
        }
    }

    /// `zR`.
    pub fn open_all(&mut self) {
        self.closed.clear();
    }

    /// `zM`: close every fold in the document.
    pub fn close_all(&mut self, rope: &Rope, src: &FoldSource) {
        let len = text::line_count(rope);
        self.closed = src.all(rope).into_iter().filter(|r| r.1 < len).map(|r| Self::anchor(rope, r)).collect();
    }

    /// Hidden line intervals for rendering.
    pub fn map(&self, rope: &Rope) -> FoldMap {
        FoldMap::new(self.ranges(rope))
    }
}

/// Which lines are hidden by closed folds. Built once per frame.
#[derive(Debug, Clone, Default)]
pub struct FoldMap {
    /// Outermost closed folds `(header, last_line)`, sorted, disjoint.
    folds: Vec<(usize, usize)>,
}

impl FoldMap {
    pub fn new(mut ranges: Vec<(usize, usize)>) -> Self {
        ranges.sort_unstable();
        let mut folds: Vec<(usize, usize)> = Vec::new();
        for (s, e) in ranges {
            match folds.last_mut() {
                // Nested in (or overlapping the body of) the previous fold.
                Some(last) if s <= last.1 && s > last.0 => last.1 = last.1.max(e),
                Some(last) if s == last.0 => last.1 = last.1.max(e),
                _ => folds.push((s, e)),
            }
        }
        FoldMap { folds }
    }

    pub fn is_empty(&self) -> bool {
        self.folds.is_empty()
    }

    fn containing(&self, line: usize) -> Option<(usize, usize)> {
        let i = self.folds.partition_point(|&(s, _)| s <= line);
        let f = *self.folds.get(i.checked_sub(1)?)?;
        (line <= f.1).then_some(f)
    }

    /// Whether `line` is inside a closed fold's body.
    pub fn is_hidden(&self, line: usize) -> bool {
        self.containing(line).is_some_and(|(s, _)| line > s)
    }

    /// If `line` heads a closed fold, its last line.
    pub fn closed_at(&self, line: usize) -> Option<usize> {
        self.containing(line).filter(|(s, _)| *s == line).map(|(_, e)| e)
    }

    /// The line displayed for `line`: the fold header when it is hidden.
    pub fn display_line(&self, line: usize) -> usize {
        match self.containing(line) {
            Some((s, _)) => s,
            None => line,
        }
    }

    /// The next displayed line after `line`, if any (`count` = line count).
    pub fn next_visible(&self, line: usize, count: usize) -> Option<usize> {
        let line = self.display_line(line);
        let next = self.closed_at(line).unwrap_or(line) + 1;
        (next < count).then_some(next)
    }

    /// The previous displayed line before `line`, if any.
    pub fn prev_visible(&self, line: usize) -> Option<usize> {
        let line = self.display_line(line);
        line.checked_sub(1).map(|l| self.display_line(l))
    }

    /// Number of screen rows between displayed lines `a` and `b` (`a <= b`).
    pub fn rows_between(&self, a: usize, b: usize) -> usize {
        let (a, b) = (self.display_line(a), self.display_line(b));
        if b <= a {
            return 0;
        }
        let hidden: usize = self
            .folds
            .iter()
            .filter(|(s, e)| *s >= a && *s < b && *e >= *s)
            .map(|(s, e)| (*e).min(b.saturating_sub(1)).saturating_sub(*s).min(e - s))
            .sum();
        (b - a) - hidden
    }

    /// The displayed line `n` rows below `line` (clamped to the last one).
    pub fn advance(&self, line: usize, n: usize, count: usize) -> usize {
        let mut l = self.display_line(line);
        for _ in 0..n {
            match self.next_visible(l, count) {
                Some(x) => l = x,
                None => break,
            }
        }
        l
    }

    /// The displayed line `n` rows above `line`.
    pub fn retreat(&self, line: usize, n: usize) -> usize {
        let mut l = self.display_line(line);
        for _ in 0..n {
            match self.prev_visible(l) {
                Some(x) => l = x,
                None => break,
            }
        }
        l
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::Selection;
    use crate::transaction::{Change, Transaction};

    const SRC: &str = "fn a() {\n    let x = 1;\n    if x {\n        y();\n    }\n}\n\nfn b() {\n    z();\n}\n";

    #[test]
    fn indent_folds() {
        let r = Rope::from_str(SRC);
        assert_eq!(indent_fold_at(&r, 0, 4), Some((0, 4)));
        assert_eq!(indent_fold_at(&r, 1, 4), Some((0, 4)));
        assert_eq!(indent_fold_at(&r, 2, 4), Some((2, 3)));
        assert_eq!(indent_fold_at(&r, 3, 4), Some((2, 3)));
        assert_eq!(indent_fold_at(&r, 5, 4), None);
        assert_eq!(all_indent_folds(&r, 4), vec![(0, 4), (2, 3), (7, 8)]);
    }

    #[test]
    fn python_blank_lines_inside_block() {
        let r = Rope::from_str("def f():\n    a = 1\n\n    return a\n\nx = f()\n");
        assert_eq!(indent_fold_at(&r, 0, 4), Some((0, 3)));
        assert_eq!(indent_fold_at(&r, 2, 4), Some((0, 3)));
    }

    #[test]
    fn close_open_toggle() {
        let r = Rope::from_str(SRC);
        let mut f = Folds::default();
        let src = FoldSource::Indent(4);
        assert!(f.close(&r, 3, &src));
        assert_eq!(f.ranges(&r), vec![(2, 3)]);
        // Closing again on the closed fold closes the enclosing one.
        assert!(f.close(&r, 2, &src));
        assert_eq!(f.ranges(&r), vec![(0, 4), (2, 3)]);
        assert!(f.open(&r, 3));
        assert!(f.is_empty());
        assert!(f.toggle(&r, 8, &src));
        assert_eq!(f.ranges(&r), vec![(7, 8)]);
        assert!(f.toggle(&r, 7, &src));
        assert!(f.is_empty());
        f.close_all(&r, &src);
        assert_eq!(f.ranges(&r).len(), 3);
    }

    #[test]
    fn folds_follow_edits() {
        let mut d = Document::from_str(SRC);
        let mut f = Folds::default();
        f.sync(&d);
        f.close(d.rope(), 7, &FoldSource::Indent(4));
        // Insert two lines at the top: the fold moves down.
        d.apply(Transaction::single(Change::insert(0, "// a\n// b\n")), &Selection::point(0));
        f.sync(&d);
        assert_eq!(f.ranges(d.rope()), vec![(9, 10)]);
        // Delete the whole block: the fold disappears.
        let s = d.rope().line_to_char(9);
        let e = d.rope().line_to_char(11);
        d.apply(Transaction::single(Change::delete(s, e)), &Selection::point(0));
        f.sync(&d);
        assert!(f.is_empty());
    }

    #[test]
    fn explicit_ranges() {
        let r = Rope::from_str(SRC);
        // A syntax tree that keeps closing braces visible.
        let rs = [(0, 4), (2, 3), (7, 8)];
        let src = FoldSource::Ranges(&rs);
        assert_eq!(src.fold_at(&r, 0), Some((0, 4)));
        assert_eq!(src.fold_at(&r, 3), Some((2, 3)));
        assert_eq!(src.fold_at(&r, 5), None);
        assert_eq!(src.fold_starting_at(&r, 1), None);
        let mut f = Folds::default();
        assert!(f.close(&r, 3, &src));
        assert!(f.close(&r, 3, &src));
        assert_eq!(f.ranges(&r), vec![(0, 4), (2, 3)]);
        assert!(!f.close(&r, 3, &src));
    }

    #[test]
    fn fold_map_navigation() {
        let m = FoldMap::new(vec![(2, 5), (3, 4), (8, 9)]);
        assert!(!m.is_hidden(2));
        assert!(m.is_hidden(4));
        assert_eq!(m.closed_at(2), Some(5));
        assert_eq!(m.display_line(4), 2);
        assert_eq!(m.next_visible(2, 12), Some(6));
        assert_eq!(m.prev_visible(6), Some(2));
        assert_eq!(m.prev_visible(10), Some(8));
        assert_eq!(m.rows_between(0, 10), 6);
        assert_eq!(m.advance(0, 3, 12), 6);
        assert_eq!(m.retreat(10, 2), 7);
        assert_eq!(m.next_visible(8, 10), None);
    }
}
