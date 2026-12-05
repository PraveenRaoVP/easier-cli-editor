//! Undo/redo history.
//!
//! Each revision stores one or more applied transactions together with
//! their inverses and the selections before and after. Callers may open a
//! group (for example for a whole Insert-mode session) so a single undo
//! reverts everything typed in it.

use crate::selection::Selection;
use crate::transaction::Transaction;

#[derive(Debug, Clone)]
pub struct Revision {
    pub id: u64,
    pub steps: Vec<(Transaction, Transaction)>,
    pub sel_before: Selection,
    pub sel_after: Selection,
}

#[derive(Debug, Default)]
pub struct History {
    undo: Vec<Revision>,
    redo: Vec<Revision>,
    group_depth: usize,
    group_open: bool,
    next_id: u64,
}

impl History {
    pub fn new() -> Self {
        History { next_id: 1, ..Default::default() }
    }

    /// Id of the revision the document is currently at (0 = pristine).
    pub fn current_id(&self) -> u64 {
        self.undo.last().map(|r| r.id).unwrap_or(0)
    }

    pub fn begin_group(&mut self) {
        self.group_depth += 1;
    }

    pub fn end_group(&mut self) {
        self.group_depth = self.group_depth.saturating_sub(1);
        if self.group_depth == 0 {
            self.group_open = false;
        }
    }

    pub fn in_group(&self) -> bool {
        self.group_depth > 0
    }

    pub fn record(&mut self, tx: Transaction, inverse: Transaction, before: &Selection, after: &Selection) {
        self.redo.clear();
        if self.group_depth > 0
            && self.group_open
            && let Some(rev) = self.undo.last_mut()
        {
            rev.steps.push((tx, inverse));
            rev.sel_after = after.clone();
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.undo.push(Revision {
            id,
            steps: vec![(tx, inverse)],
            sel_before: before.clone(),
            sel_after: after.clone(),
        });
        if self.group_depth > 0 {
            self.group_open = true;
        }
    }

    /// Pop the latest revision for undoing. The caller applies the inverses
    /// in reverse order and then calls [`History::push_redo`].
    pub fn take_undo(&mut self) -> Option<Revision> {
        self.group_open = false;
        self.undo.pop()
    }

    pub fn push_redo(&mut self, rev: Revision) {
        self.redo.push(rev);
    }

    pub fn take_redo(&mut self) -> Option<Revision> {
        self.group_open = false;
        self.redo.pop()
    }

    pub fn push_undo(&mut self, rev: Revision) {
        self.undo.push(rev);
    }

    pub fn last_revision(&self) -> Option<&Revision> {
        self.undo.last()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}
