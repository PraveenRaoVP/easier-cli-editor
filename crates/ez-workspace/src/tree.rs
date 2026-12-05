//! A lazily expanded, flattened file tree for the explorer panel.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

#[derive(Debug, Clone)]
pub struct Node {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
    pub expanded: bool,
    /// Matched by `.gitignore` (shown dimmed).
    pub ignored: bool,
}

pub struct FileTree {
    root: PathBuf,
    expanded: HashSet<PathBuf>,
    rows: Vec<Node>,
    gitignore: Option<Gitignore>,
}

impl FileTree {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let mut t = FileTree { expanded: HashSet::new(), rows: Vec::new(), gitignore: None, root };
        t.expanded.insert(t.root.clone());
        t.refresh();
        t
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn rows(&self) -> &[Node] {
        &self.rows
    }

    fn load_gitignore(&mut self) {
        let mut b = GitignoreBuilder::new(&self.root);
        let mut any = false;
        for f in [".gitignore", ".ignore", ".git/info/exclude"] {
            let p = self.root.join(f);
            if p.exists() {
                b.add(p);
                any = true;
            }
        }
        self.gitignore = if any { b.build().ok() } else { None };
    }

    /// Re-read the file system, keeping expansion state.
    pub fn refresh(&mut self) {
        self.load_gitignore();
        let mut rows = Vec::new();
        let root = self.root.clone();
        self.walk(&root, 0, false, &mut rows);
        self.rows = rows;
    }

    fn is_ignored(&self, path: &Path, is_dir: bool, parent_ignored: bool) -> bool {
        parent_ignored
            || self.gitignore.as_ref().is_some_and(|g| g.matched_path_or_any_parents(path, is_dir).is_ignore())
    }

    fn walk(&self, dir: &Path, depth: usize, parent_ignored: bool, out: &mut Vec<Node>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut entries: Vec<(PathBuf, String, bool)> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name == ".git" {
                    return None;
                }
                let path = e.path();
                // Follow symlinks for the dir check.
                let is_dir = fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false);
                Some((path, name, is_dir))
            })
            .collect();
        entries.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
        for (path, name, is_dir) in entries {
            let ignored = self.is_ignored(&path, is_dir, parent_ignored);
            let expanded = is_dir && self.expanded.contains(&path);
            out.push(Node { path: path.clone(), name, is_dir, depth, expanded, ignored });
            if expanded {
                self.walk(&path, depth + 1, ignored, out);
            }
        }
    }

    /// Expand or collapse the directory at `idx`.
    pub fn toggle(&mut self, idx: usize) {
        if let Some(n) = self.rows.get(idx)
            && n.is_dir
        {
            let p = n.path.clone();
            if !self.expanded.remove(&p) {
                self.expanded.insert(p);
            }
            self.refresh();
        }
    }

    pub fn set_expanded(&mut self, idx: usize, expanded: bool) {
        if let Some(n) = self.rows.get(idx)
            && n.is_dir
            && n.expanded != expanded
        {
            self.toggle(idx);
        }
    }

    /// Expand every ancestor of `path` and return its row index.
    pub fn reveal(&mut self, path: &Path) -> Option<usize> {
        let rel = path.strip_prefix(&self.root).ok()?;
        let mut cur = self.root.clone();
        let comps: Vec<_> = rel.components().collect();
        for c in comps.iter().take(comps.len().saturating_sub(1)) {
            cur = cur.join(c);
            self.expanded.insert(cur.clone());
        }
        self.refresh();
        self.rows.iter().position(|n| n.path == path)
    }

    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|n| n.path == path)
    }

    /// Index of the parent directory row of `idx`.
    pub fn parent_of(&self, idx: usize) -> Option<usize> {
        let depth = self.rows.get(idx)?.depth;
        if depth == 0 {
            return None;
        }
        (0..idx).rev().find(|&i| self.rows[i].depth < depth)
    }

    /// Directory in which a new entry relative to row `idx` should go.
    pub fn target_dir(&self, idx: Option<usize>) -> PathBuf {
        match idx.and_then(|i| self.rows.get(i)) {
            Some(n) if n.is_dir => n.path.clone(),
            Some(n) => n.path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| self.root.clone()),
            None => self.root.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_lists_and_expands() {
        let dir = std::env::temp_dir().join(format!("ez-tree-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src/nested")).unwrap();
        fs::write(dir.join("src/nested/a.rs"), "").unwrap();
        fs::write(dir.join("README.md"), "").unwrap();
        fs::write(dir.join(".gitignore"), "target/\n").unwrap();
        fs::create_dir_all(dir.join("target")).unwrap();
        let mut t = FileTree::new(&dir);
        let names: Vec<_> = t.rows().iter().map(|n| n.name.clone()).collect();
        assert_eq!(names, vec!["src", "target", ".gitignore", "README.md"]);
        assert!(t.rows()[1].ignored);
        let idx = t.reveal(&dir.join("src/nested/a.rs")).unwrap();
        assert_eq!(t.rows()[idx].depth, 2);
        assert_eq!(t.parent_of(idx), Some(1));
        let _ = fs::remove_dir_all(&dir);
    }
}
