//! Selections and multi-cursor support.
//!
//! A [`Range`] has an anchor (where the selection started) and a head
//! (where the cursor is). When `anchor == head` it is a plain cursor.
//! Whether the char under the head is included is decided by the
//! interaction engine: Vim treats visual selections as inclusive, the
//! standard engine as exclusive.

use crate::transaction::{Assoc, Transaction};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Range {
    pub anchor: usize,
    pub head: usize,
}

impl Range {
    pub fn point(pos: usize) -> Self {
        Range { anchor: pos, head: pos }
    }
    pub fn new(anchor: usize, head: usize) -> Self {
        Range { anchor, head }
    }
    pub fn from(&self) -> usize {
        self.anchor.min(self.head)
    }
    pub fn to(&self) -> usize {
        self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
    /// Inclusive end, as used by Vim visual mode.
    pub fn to_inclusive(&self, len: usize) -> usize {
        (self.to() + 1).min(len)
    }
    /// End of an inclusive range that covers the whole grapheme cluster at `to()`.
    pub fn to_inclusive_in(&self, rope: &ropey::Rope) -> usize {
        crate::text::next_grapheme(rope, self.to()).min(rope.len_chars())
    }
    pub fn map(&self, tx: &Transaction) -> Range {
        if self.is_empty() {
            let p = tx.map_pos(self.head, Assoc::After);
            Range::point(p)
        } else if self.anchor < self.head {
            Range::new(tx.map_pos(self.anchor, Assoc::Before), tx.map_pos(self.head, Assoc::After))
        } else {
            Range::new(tx.map_pos(self.anchor, Assoc::After), tx.map_pos(self.head, Assoc::Before))
        }
    }
    pub fn clamp(&self, max: usize) -> Range {
        Range::new(self.anchor.min(max), self.head.min(max))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    ranges: Vec<Range>,
    primary: usize,
}

impl Default for Selection {
    fn default() -> Self {
        Selection::point(0)
    }
}

impl Selection {
    pub fn point(pos: usize) -> Self {
        Selection { ranges: vec![Range::point(pos)], primary: 0 }
    }

    pub fn single(range: Range) -> Self {
        Selection { ranges: vec![range], primary: 0 }
    }

    pub fn new(ranges: Vec<Range>, primary: usize) -> Self {
        assert!(!ranges.is_empty(), "selection needs at least one range");
        let primary = primary.min(ranges.len() - 1);
        let mut s = Selection { ranges, primary };
        s.normalize();
        s
    }

    pub fn ranges(&self) -> &[Range] {
        &self.ranges
    }

    pub fn primary(&self) -> Range {
        self.ranges[self.primary]
    }

    pub fn primary_index(&self) -> usize {
        self.primary
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn is_multi(&self) -> bool {
        self.ranges.len() > 1
    }

    pub fn set_primary(&mut self, r: Range) {
        self.ranges[self.primary] = r;
    }

    /// Add a range (e.g. Ctrl+click) and make it primary.
    pub fn push(&mut self, r: Range) {
        self.ranges.push(r);
        self.primary = self.ranges.len() - 1;
        self.normalize();
    }

    /// Remove a range that contains `pos`, if more than one remains.
    pub fn remove_at(&mut self, pos: usize) -> bool {
        if self.ranges.len() <= 1 {
            return false;
        }
        if let Some(i) = self.ranges.iter().position(|r| r.from() <= pos && pos <= r.to()) {
            self.ranges.remove(i);
            if self.primary >= self.ranges.len() || self.primary == i {
                self.primary = self.ranges.len() - 1;
            } else if self.primary > i {
                self.primary -= 1;
            }
            return true;
        }
        false
    }

    pub fn collapse_to_primary(&mut self) {
        let p = self.primary();
        self.ranges = vec![p];
        self.primary = 0;
    }

    /// Apply `f` to every range.
    pub fn transform(&mut self, mut f: impl FnMut(Range) -> Range) {
        for r in &mut self.ranges {
            *r = f(*r);
        }
        self.normalize();
    }

    pub fn map(&self, tx: &Transaction) -> Selection {
        let mut s = Selection { ranges: self.ranges.iter().map(|r| r.map(tx)).collect(), primary: self.primary };
        s.normalize();
        s
    }

    pub fn clamp(&mut self, max: usize) {
        for r in &mut self.ranges {
            *r = r.clamp(max);
        }
    }

    /// Sort ranges and merge overlapping ones, keeping track of primary.
    pub fn normalize(&mut self) {
        if self.ranges.len() <= 1 {
            self.primary = 0;
            return;
        }
        let primary_range = self.ranges[self.primary];
        self.ranges.sort_by_key(|r| (r.from(), r.to()));
        let mut out: Vec<Range> = Vec::with_capacity(self.ranges.len());
        let mut primary = 0;
        for r in self.ranges.drain(..) {
            if let Some(last) = out.last_mut() {
                let overlaps = if last.is_empty() && r.is_empty() {
                    last.head == r.head
                } else {
                    r.from() < last.to() || (r.from() == last.from())
                };
                if overlaps {
                    let from = last.from().min(r.from());
                    let to = last.to().max(r.to());
                    *last = if last.anchor <= last.head { Range::new(from, to) } else { Range::new(to, from) };
                    if r == primary_range {
                        primary = out.len() - 1;
                    }
                    continue;
                }
            }
            if r == primary_range {
                primary = out.len();
            }
            out.push(r);
        }
        self.ranges = out;
        self.primary = primary.min(self.ranges.len() - 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction::Change;

    #[test]
    fn normalize_merges_and_tracks_primary() {
        let s = Selection::new(vec![Range::point(5), Range::point(1), Range::point(5), Range::new(8, 10)], 3);
        assert_eq!(s.ranges().len(), 3);
        assert_eq!(s.primary(), Range::new(8, 10));
    }

    #[test]
    fn maps_through_insert() {
        let s = Selection::new(vec![Range::point(2), Range::point(6)], 0);
        let tx = Transaction::from_changes(vec![Change::insert(2, "a"), Change::insert(6, "b")]);
        let m = s.map(&tx);
        assert_eq!(m.ranges(), &[Range::point(3), Range::point(8)]);
    }
}
