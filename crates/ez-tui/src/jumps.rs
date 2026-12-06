//! The jump list (Ctrl-o / Ctrl-i) and global marks (`m{A-Z}`), which span files.
//!
//! Positions are char offsets recorded with the document version they belong
//! to; they are moved through later edits when used, so they stay on the same
//! text. Global marks are also stored as document marks while the file is
//! open (the document keeps them in step with edits).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use ez_core::{DocId, Document, Selection, text};

use crate::app::App;

const MAX_JUMPS: usize = 100;

#[derive(Debug, Clone)]
pub struct Spot {
    doc: DocId,
    path: Option<PathBuf>,
    pos: usize,
    version: u64,
}

impl Spot {
    fn new(doc: &Document, pos: usize) -> Self {
        Spot { doc: doc.id, path: doc.path().map(|p| p.to_path_buf()), pos, version: doc.version() }
    }

    /// The position in the document's current text.
    fn current_pos(&self, doc: &Document) -> usize {
        let mut pos = self.pos;
        if doc.id == self.doc
            && let Some(txs) = doc.changes_since(self.version)
        {
            for tx in txs {
                pos = tx.map_pos(pos, ez_core::transaction::Assoc::Before);
            }
        }
        pos.min(doc.len_chars())
    }

    fn line(&self, doc: &Document) -> usize {
        doc.rope().char_to_line(self.current_pos(doc))
    }
}

#[derive(Debug, Default)]
pub struct Jumps {
    list: Vec<Spot>,
    /// Index of the entry Ctrl-o/Ctrl-i last went to; `list.len()` = past the end.
    idx: usize,
    globals: HashMap<char, Spot>,
}

impl Jumps {
    /// Append a jump, dropping older entries on the same line (as Vim does).
    fn push(&mut self, spot: Spot, docs: &BTreeMap<DocId, Document>) {
        let same_line = |s: &Spot| match (docs.get(&s.doc), docs.get(&spot.doc)) {
            (Some(a), Some(b)) if s.doc == spot.doc => s.line(a) == spot.line(b),
            _ => s.doc == spot.doc && s.pos == spot.pos,
        };
        self.list.retain(|s| !same_line(s));
        self.list.push(spot);
        if self.list.len() > MAX_JUMPS {
            self.list.remove(0);
        }
        self.idx = self.list.len();
    }
}

impl App {
    fn current_spot(&self) -> Option<Spot> {
        let doc = self.editor.doc()?;
        let pos = self.editor.view()?.sel.primary().head;
        Some(Spot::new(doc, pos))
    }

    /// Record `pos` in the focused document as a jump origin.
    pub fn push_jump(&mut self, pos: usize) {
        let Some(doc) = self.editor.doc() else { return };
        let spot = Spot::new(doc, pos.min(doc.len_chars()));
        self.jumps.push(spot, &self.editor.docs);
    }

    /// Record the cursor position before a jump made outside the engine
    /// (`:{n}`, go to definition, picking a search result...).
    pub fn push_jump_here(&mut self) {
        if let Some(pos) = self.editor.view().map(|v| v.sel.primary().head) {
            if let Some(doc) = self.editor.doc_mut() {
                doc.set_mark('\'', pos);
            }
            self.push_jump(pos);
        }
    }

    /// Ctrl-o (`older`) / Ctrl-i.
    pub fn jump_list(&mut self, older: bool, count: usize) {
        let count = count.max(1);
        let target = if older {
            if self.jumps.idx >= self.jumps.list.len() {
                // Leaving the newest position: remember it so Ctrl-i can return.
                let Some(here) = self.current_spot() else { return };
                self.jumps.push(here, &self.editor.docs);
                self.jumps.idx = self.jumps.list.len() - 1;
            }
            self.jumps.idx.checked_sub(count)
        } else {
            Some(self.jumps.idx + count).filter(|i| *i < self.jumps.list.len())
        };
        let Some(target) = target else { return };
        self.jumps.idx = target;
        let spot = self.jumps.list[target].clone();
        if !self.go_to_spot(&spot, true) {
            self.jumps.list.remove(target);
            self.jumps.idx = target.min(self.jumps.list.len());
        }
    }

    /// Show a spot; false if its file is gone.
    fn go_to_spot(&mut self, spot: &Spot, exact: bool) -> bool {
        if let Some(here) = self.editor.view().map(|v| v.sel.primary().head)
            && let Some(doc) = self.editor.doc_mut()
        {
            doc.set_mark('\'', here);
        }
        if self.editor.docs.contains_key(&spot.doc) {
            self.blur();
            self.editor.show_doc(spot.doc);
            self.focus = crate::app::Focus::Editor;
        } else if let Some(path) = &spot.path {
            if !path.exists() {
                return false;
            }
            self.open_path(path);
        } else {
            return false;
        }
        let Some(doc) = self.editor.doc() else { return false };
        let pos = if doc.id == spot.doc { spot.current_pos(doc) } else { spot.pos.min(doc.len_chars()) };
        let pos = if exact { pos } else { text::first_non_blank(doc.rope(), doc.rope().char_to_line(pos)) };
        if let Some(v) = self.editor.view_mut() {
            v.sel = Selection::point(pos);
        }
        self.reveal_cursor_centered();
        true
    }

    pub fn set_global_mark(&mut self, mark: char, pos: usize) {
        let Some(doc) = self.editor.doc_mut() else { return };
        doc.set_mark(mark, pos);
        let spot = Spot::new(doc, pos.min(doc.len_chars()));
        // A mark names one place: drop it from the document that had it before.
        if let Some(old) = self.jumps.globals.insert(mark, spot.clone())
            && old.doc != spot.doc
            && let Some(d) = self.editor.docs.get_mut(&old.doc)
        {
            d.remove_mark(mark);
        }
    }

    /// Global marks as `(mark, path, char offset)` for saving the session.
    pub fn global_marks_for_session(&self) -> Vec<(char, PathBuf, usize)> {
        let mut out: Vec<_> = self
            .jumps
            .globals
            .iter()
            .filter_map(|(m, spot)| {
                let pos = match self.editor.docs.get(&spot.doc) {
                    Some(doc) => doc.mark(*m).unwrap_or_else(|| spot.current_pos(doc)),
                    None => spot.pos,
                };
                Some((*m, spot.path.clone()?, pos))
            })
            .collect();
        out.sort();
        out
    }

    pub fn restore_global_mark(&mut self, mark: char, path: PathBuf, pos: usize) {
        if !mark.is_ascii_uppercase() {
            return;
        }
        let doc = self.editor.find_doc_by_path(&path);
        if let Some(d) = doc.and_then(|id| self.editor.docs.get_mut(&id)) {
            d.set_mark(mark, pos);
        }
        // An id no open document has: the spot is found again by path.
        let spot = Spot { doc: doc.unwrap_or(DocId(u64::MAX)), path: Some(path), pos, version: 0 };
        self.jumps.globals.insert(mark, spot);
    }

    pub fn goto_global_mark(&mut self, mark: char, exact: bool) {
        let Some(mut spot) = self.jumps.globals.get(&mark).cloned() else {
            self.err("E20: Mark not set");
            return;
        };
        // The open document has kept the mark in step with edits.
        if let Some(doc) = self.editor.docs.get(&spot.doc)
            && let Some(pos) = doc.mark(mark)
        {
            spot = Spot::new(doc, pos);
        }
        if !self.go_to_spot(&spot, exact) {
            self.err("E20: Mark not set");
        }
    }
}
