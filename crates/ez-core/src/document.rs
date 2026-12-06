//! A text document: rope + metadata + history.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ropey::Rope;

use crate::history::History;
use crate::selection::Selection;
use crate::text;
use crate::transaction::{Assoc, Transaction};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DocId(pub u64);

static NEXT_DOC_ID: AtomicU64 = AtomicU64::new(1);

impl DocId {
    pub fn next() -> Self {
        DocId(NEXT_DOC_ID.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug)]
pub struct Document {
    pub id: DocId,
    rope: Rope,
    path: Option<PathBuf>,
    /// Language identifier such as `rust` or `java`, set by the syntax layer.
    pub language: Option<String>,
    /// Whether the file used CRLF line endings on disk. The rope always
    /// holds `\n`; CRLF is restored on save.
    pub crlf: bool,
    /// Incremented on every change; used to invalidate caches.
    version: u64,
    history: History,
    saved_rev: u64,
    pub readonly: bool,
    /// Recent transactions as applied to the rope, tagged with the version
    /// they produced, so observers (folds, LSP sync) can follow edits.
    log: VecDeque<(u64, Transaction)>,
    /// Highest version whose log entries were (at least partly) dropped.
    log_floor: u64,
    /// Document-local marks (`a`-`z`, `'` for the previous context, `<`
    /// and `>` for the last Visual selection) as char offsets. They are
    /// mapped through every applied transaction, undo and redo included.
    marks: BTreeMap<char, usize>,
}

/// How many applied transactions [`Document::changes_since`] can replay.
const LOG_CAP: usize = 256;

impl Document {
    pub fn new() -> Self {
        Self::from_str("")
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        let crlf = text::detect_crlf(s);
        let normalized = if s.contains('\r') { s.replace("\r\n", "\n") } else { s.to_string() };
        Document {
            id: DocId::next(),
            rope: Rope::from_str(&normalized),
            path: None,
            language: None,
            crlf,
            version: 0,
            history: History::new(),
            saved_rev: 0,
            readonly: false,
            log: VecDeque::new(),
            log_floor: 0,
            marks: BTreeMap::new(),
        }
    }

    /// Open a file. A path that does not exist yet yields an empty document
    /// bound to that path (saving creates it).
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let mut doc = match fs::read(path) {
            Ok(bytes) => {
                let s = String::from_utf8(bytes)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "file is not valid UTF-8"))?;
                Document::from_str(&s)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Document::new(),
            Err(e) => return Err(e),
        };
        doc.path = Some(path.to_path_buf());
        if let Ok(meta) = fs::metadata(path) {
            doc.readonly = meta.permissions().readonly();
        }
        Ok(doc)
    }

    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn set_path(&mut self, p: PathBuf) {
        self.path = Some(p);
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn display_name(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "[No Name]".to_string())
    }

    pub fn is_modified(&self) -> bool {
        self.history.current_id() != self.saved_rev
    }

    pub fn history_mut(&mut self) -> &mut History {
        &mut self.history
    }

    pub fn begin_undo_group(&mut self) {
        self.history.begin_group();
    }

    pub fn end_undo_group(&mut self) {
        self.history.end_group();
    }

    /// Apply a transaction, record it in history and return the selection
    /// mapped through it.
    pub fn apply(&mut self, tx: Transaction, sel: &Selection) -> Selection {
        if tx.is_empty() {
            return sel.clone();
        }
        let inverse = tx.invert(&self.rope);
        tx.apply(&mut self.rope);
        let after = sel.map(&tx);
        self.version += 1;
        self.log_change(tx.clone());
        self.history.record(tx, inverse, sel, &after);
        after
    }

    /// Like [`Document::apply`] but with an explicit resulting selection.
    pub fn apply_with_selection(&mut self, tx: Transaction, before: &Selection, after: Selection) -> Selection {
        if tx.is_empty() {
            return after;
        }
        let inverse = tx.invert(&self.rope);
        tx.apply(&mut self.rope);
        self.version += 1;
        self.log_change(tx.clone());
        self.history.record(tx, inverse, before, &after);
        after
    }

    /// Undo the last revision; returns the selection to restore.
    pub fn undo(&mut self) -> Option<Selection> {
        let rev = self.history.take_undo()?;
        self.version += 1;
        for (_, inv) in rev.steps.iter().rev() {
            inv.apply(&mut self.rope);
            self.log_change(inv.clone());
        }
        let sel = rev.sel_before.clone();
        self.history.push_redo(rev);
        Some(sel)
    }

    pub fn redo(&mut self) -> Option<Selection> {
        let rev = self.history.take_redo()?;
        self.version += 1;
        for (tx, _) in rev.steps.iter() {
            tx.apply(&mut self.rope);
            self.log_change(tx.clone());
        }
        let sel = rev.sel_after.clone();
        self.history.push_undo(rev);
        Some(sel)
    }

    fn log_change(&mut self, tx: Transaction) {
        if !self.marks.is_empty() {
            let len = self.rope.len_chars();
            for p in self.marks.values_mut() {
                *p = map_mark(&tx, *p).min(len);
            }
        }
        if self.log.len() >= LOG_CAP
            && let Some((v, _)) = self.log.pop_front()
        {
            self.log_floor = v;
        }
        self.log.push_back((self.version, tx));
    }

    /// Set a document-local mark to a char offset.
    pub fn set_mark(&mut self, name: char, pos: usize) {
        self.marks.insert(name, pos.min(self.rope.len_chars()));
    }

    /// The char offset of a document-local mark, if it is set.
    pub fn mark(&self, name: char) -> Option<usize> {
        self.marks.get(&name).copied()
    }

    pub fn remove_mark(&mut self, name: char) {
        self.marks.remove(&name);
    }

    /// Every set mark, ordered by name.
    pub fn marks(&self) -> impl Iterator<Item = (char, usize)> + '_ {
        self.marks.iter().map(|(c, p)| (*c, *p))
    }

    /// The transactions applied since `version`, in order, each expressed
    /// against the text as it was just before it. `None` when the log no
    /// longer reaches back that far (the caller should resynchronise fully).
    pub fn changes_since(&self, version: u64) -> Option<Vec<&Transaction>> {
        if version == self.version {
            return Some(Vec::new());
        }
        if version > self.version {
            return None;
        }
        // An undo or redo logs several entries under one version, so a
        // version is only complete if none of its entries were dropped.
        if version < self.log_floor {
            return None;
        }
        Some(self.log.iter().filter(|(v, _)| *v > version).map(|(_, tx)| tx).collect())
    }

    /// Start offset of the most recent edit on the undo stack (Vim puts the
    /// cursor there after redo).
    pub fn last_edit_start(&self) -> Option<usize> {
        self.history.last_revision()?.steps.first()?.0.changes().first().map(|c| c.start)
    }

    pub fn save(&mut self) -> io::Result<usize> {
        let path = self.path.clone().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        self.save_to(&path)
    }

    pub fn save_to(&mut self, path: &Path) -> io::Result<usize> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            fs::create_dir_all(parent)?;
        }
        let mut contents = self.rope.to_string();
        if self.crlf {
            contents = contents.replace('\n', "\r\n");
        }
        // Write atomically: temp file next to the target, then rename.
        let tmp = path.with_file_name(format!(
            ".{}.ez-tmp",
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        ));
        fs::write(&tmp, contents.as_bytes())?;
        if let Ok(meta) = fs::metadata(path) {
            let _ = fs::set_permissions(&tmp, meta.permissions());
        }
        fs::rename(&tmp, path)?;
        self.path = Some(path.to_path_buf());
        self.saved_rev = self.history.current_id();
        Ok(contents.len())
    }

    /// Replace the whole content (e.g. reload from disk) as one undoable step.
    pub fn replace_all(&mut self, new_text: &str, sel: &Selection) -> Selection {
        let tx = Transaction::single(crate::transaction::Change::replace(0, self.rope.len_chars(), new_text));
        let mut after = self.apply(tx, sel);
        after.clamp(self.rope.len_chars());
        after
    }
}

/// Map a mark through a transaction. A mark keeps pointing at the same
/// character: text typed at the mark goes after it, except an insertion
/// that contains a line break (`O`, `P` of lines, Enter), which pushes the
/// mark down with its line as Vim does.
fn map_mark(tx: &Transaction, pos: usize) -> usize {
    let pushed = tx.changes().iter().any(|c| c.start == pos && c.end == pos && c.text.contains('\n'));
    tx.map_pos(pos, if pushed { Assoc::After } else { Assoc::Before })
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction::Change;

    #[test]
    fn undo_redo_and_groups() {
        let mut d = Document::from_str("abc");
        let s = Selection::point(0);
        let s = d.apply(Transaction::single(Change::insert(3, "d")), &s);
        d.begin_undo_group();
        let s = d.apply(Transaction::single(Change::insert(4, "e")), &s);
        let _ = d.apply(Transaction::single(Change::insert(5, "f")), &s);
        d.end_undo_group();
        assert_eq!(d.text(), "abcdef");
        assert!(d.is_modified());
        d.undo();
        assert_eq!(d.text(), "abcd");
        d.undo();
        assert_eq!(d.text(), "abc");
        assert!(!d.is_modified());
        d.redo();
        d.redo();
        assert_eq!(d.text(), "abcdef");
    }

    #[test]
    fn change_log_replays_edits() {
        let mut d = Document::from_str("abc");
        let v0 = d.version();
        let s = d.apply(Transaction::single(Change::insert(0, "x")), &Selection::point(0));
        d.apply(Transaction::single(Change::delete(2, 3)), &s);
        d.undo();
        let mut r = Rope::from_str("abc");
        for tx in d.changes_since(v0).unwrap() {
            tx.apply(&mut r);
        }
        assert_eq!(r.to_string(), d.text());
        assert!(d.changes_since(d.version()).unwrap().is_empty());
    }

    #[test]
    fn marks_follow_edits_and_undo() {
        let mut d = Document::from_str("one\ntwo\nthree");
        d.set_mark('a', 4); // "two"
        d.set_mark('b', 8); // "three"
        let s = d.apply(Transaction::single(Change::insert(0, "zero\n")), &Selection::point(0));
        assert_eq!(d.mark('a'), Some(9));
        assert_eq!(d.mark('b'), Some(13));
        // Typing at the mark keeps it on the same character.
        let s = d.apply(Transaction::single(Change::insert(9, "x")), &s);
        assert_eq!(d.mark('a'), Some(9));
        // Deleting the line above moves the mark up.
        d.apply(Transaction::single(Change::delete(0, 5)), &s);
        assert_eq!(d.mark('a'), Some(4));
        d.undo();
        assert_eq!(d.mark('a'), Some(9));
        d.undo();
        d.undo();
        assert_eq!(d.mark('a'), Some(4));
        assert_eq!(d.mark('b'), Some(8));
        d.redo();
        assert_eq!(d.mark('a'), Some(9));
        assert_eq!(d.mark('z'), None);
    }

    #[test]
    fn crlf_roundtrip_detection() {
        let d = Document::from_str("a\r\nb\r\n");
        assert!(d.crlf);
        assert_eq!(d.text(), "a\nb\n");
    }
}
