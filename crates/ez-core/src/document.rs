//! A text document: rope + metadata + history.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ropey::Rope;

use crate::history::History;
use crate::selection::Selection;
use crate::text;
use crate::transaction::Transaction;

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
}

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
        self.history.record(tx, inverse, sel, &after);
        self.version += 1;
        after
    }

    /// Like [`Document::apply`] but with an explicit resulting selection.
    pub fn apply_with_selection(&mut self, tx: Transaction, before: &Selection, after: Selection) -> Selection {
        if tx.is_empty() {
            return after;
        }
        let inverse = tx.invert(&self.rope);
        tx.apply(&mut self.rope);
        self.history.record(tx, inverse, before, &after);
        self.version += 1;
        after
    }

    /// Undo the last revision; returns the selection to restore.
    pub fn undo(&mut self) -> Option<Selection> {
        let rev = self.history.take_undo()?;
        for (_, inv) in rev.steps.iter().rev() {
            inv.apply(&mut self.rope);
        }
        self.version += 1;
        let sel = rev.sel_before.clone();
        self.history.push_redo(rev);
        Some(sel)
    }

    pub fn redo(&mut self) -> Option<Selection> {
        let rev = self.history.take_redo()?;
        for (tx, _) in rev.steps.iter() {
            tx.apply(&mut self.rope);
        }
        self.version += 1;
        let sel = rev.sel_after.clone();
        self.history.push_undo(rev);
        Some(sel)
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
    fn crlf_roundtrip_detection() {
        let d = Document::from_str("a\r\nb\r\n");
        assert!(d.crlf);
        assert_eq!(d.text(), "a\nb\n");
    }
}
