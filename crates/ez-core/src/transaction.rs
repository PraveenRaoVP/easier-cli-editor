//! Transactions: the only way a document's text changes.
//!
//! A transaction is a list of non-overlapping changes expressed in char
//! offsets of the document *before* the transaction is applied. Keeping
//! every edit in this form lets undo, multi-cursor edits, highlighting
//! invalidation, LSP sync and AI-proposed diffs all share one mechanism.

use ropey::Rope;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Start char offset (inclusive) in the original text.
    pub start: usize,
    /// End char offset (exclusive) in the original text.
    pub end: usize,
    /// Replacement text.
    pub text: String,
}

impl Change {
    pub fn insert(at: usize, text: impl Into<String>) -> Self {
        Change { start: at, end: at, text: text.into() }
    }
    pub fn delete(start: usize, end: usize) -> Self {
        Change { start, end, text: String::new() }
    }
    pub fn replace(start: usize, end: usize, text: impl Into<String>) -> Self {
        Change { start, end, text: text.into() }
    }
    fn inserted_len(&self) -> usize {
        self.text.chars().count()
    }
}

/// Which side of an insertion a mapped position sticks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assoc {
    Before,
    After,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transaction {
    changes: Vec<Change>,
}

impl Transaction {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build from arbitrary changes: they are sorted, and overlapping or
    /// adjacent-duplicate changes are merged so the result is valid.
    pub fn from_changes(mut changes: Vec<Change>) -> Self {
        changes.sort_by_key(|c| (c.start, c.end));
        let mut out: Vec<Change> = Vec::with_capacity(changes.len());
        for c in changes {
            if let Some(last) = out.last_mut()
                && (c.start < last.end || (c.start == last.start && c.end == last.end && c.start != c.end))
            {
                // Overlap: extend the previous change to cover both.
                // The overlapped replacement text is concatenated, which
                // is the least surprising result for multi-cursor edits
                // whose ranges touch.
                last.end = last.end.max(c.end);
                last.text.push_str(&c.text);
                continue;
            }
            out.push(c);
        }
        Transaction { changes: out }
    }

    pub fn single(change: Change) -> Self {
        Transaction { changes: vec![change] }
    }

    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    pub fn is_empty(&self) -> bool {
        self.changes.iter().all(|c| c.start == c.end && c.text.is_empty())
    }

    /// Apply to a rope. Changes are applied back to front so earlier
    /// offsets stay valid.
    pub fn apply(&self, rope: &mut Rope) {
        for c in self.changes.iter().rev() {
            let end = c.end.min(rope.len_chars());
            let start = c.start.min(end);
            if start < end {
                rope.remove(start..end);
            }
            if !c.text.is_empty() {
                rope.insert(start, &c.text);
            }
        }
    }

    /// The transaction that undoes `self`, given the rope *before* `self`
    /// was applied.
    pub fn invert(&self, original: &Rope) -> Transaction {
        let mut delta: isize = 0;
        let mut out = Vec::with_capacity(self.changes.len());
        for c in &self.changes {
            let new_start = (c.start as isize + delta) as usize;
            let ins = c.inserted_len();
            let end = c.end.min(original.len_chars());
            let start = c.start.min(end);
            out.push(Change { start: new_start, end: new_start + ins, text: original.slice(start..end).to_string() });
            delta += ins as isize - (end - start) as isize;
        }
        Transaction { changes: out }
    }

    /// Map a position in the original text to the transformed text.
    pub fn map_pos(&self, pos: usize, assoc: Assoc) -> usize {
        let mut delta: isize = 0;
        for c in &self.changes {
            let ins = c.inserted_len() as isize;
            let removed = (c.end - c.start) as isize;
            if pos < c.start || (pos == c.start && c.start == c.end && assoc == Assoc::Before) {
                break;
            }
            if pos < c.end || (pos == c.start && c.start == c.end) {
                // Inside a replaced region (or at a pure insertion point).
                let new_start = c.start as isize + delta;
                return match assoc {
                    Assoc::Before => new_start as usize,
                    Assoc::After => (new_start + ins) as usize,
                };
            }
            delta += ins - removed;
        }
        (pos as isize + delta).max(0) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_and_invert() {
        let mut r = Rope::from_str("hello world");
        let orig = r.clone();
        let tx = Transaction::from_changes(vec![Change::replace(0, 5, "HEY"), Change::insert(11, "!")]);
        tx.apply(&mut r);
        assert_eq!(r.to_string(), "HEY world!");
        tx.invert(&orig).apply(&mut r);
        assert_eq!(r.to_string(), "hello world");
    }

    #[test]
    fn map_positions() {
        let tx = Transaction::from_changes(vec![Change::insert(2, "xx"), Change::delete(5, 7)]);
        assert_eq!(tx.map_pos(0, Assoc::After), 0);
        assert_eq!(tx.map_pos(2, Assoc::After), 4);
        assert_eq!(tx.map_pos(2, Assoc::Before), 2);
        assert_eq!(tx.map_pos(4, Assoc::After), 6);
        assert_eq!(tx.map_pos(6, Assoc::Before), 7);
        assert_eq!(tx.map_pos(9, Assoc::After), 9);
    }
}
