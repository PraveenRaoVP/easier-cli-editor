//! Git integration (via the git CLI) for the ez editor.
//!
//! Everything shells out to `git` (and `gh` for GitHub) without a shell, with prompts disabled
//! and NUL-separated output wherever paths or free text are parsed.

use std::path::PathBuf;

pub use anyhow::Result;

mod cmd;
mod conflict;
mod diff;
pub mod github;
mod repo;

pub use conflict::{gutter_diff, parse_conflicts, resolve_conflict};
pub use diff::parse_unified_diff;

/// A git working tree. Cheap to clone; all methods spawn `git`.
#[derive(Debug, Clone)]
pub struct Repo {
    root: PathBuf,
    git_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    Unmodified,
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Untracked,
    Ignored,
    Conflicted,
}

#[derive(Debug, Clone)]
pub struct StatusEntry {
    /// Relative to the repository root.
    pub path: PathBuf,
    /// Source path of a rename/copy.
    pub orig_path: Option<PathBuf>,
    pub index: FileState,
    pub worktree: FileState,
}

impl StatusEntry {
    /// Has changes in the index (relative to HEAD).
    pub fn is_staged(&self) -> bool {
        !matches!(self.index, FileState::Unmodified | FileState::Untracked | FileState::Ignored | FileState::Conflicted)
    }

    /// Has worktree changes not in the index (including untracked files).
    pub fn is_unstaged(&self) -> bool {
        !matches!(self.worktree, FileState::Unmodified | FileState::Ignored | FileState::Conflicted)
    }

    pub fn is_conflicted(&self) -> bool {
        self.index == FileState::Conflicted || self.worktree == FileState::Conflicted
    }
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    /// None when detached.
    pub branch: Option<String>,
    /// Commit oid; None on an unborn branch.
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub entries: Vec<StatusEntry>,
    pub state: RepoState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepoState {
    #[default]
    Normal,
    Merging,
    Rebasing,
    CherryPicking,
    Reverting,
    Bisecting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone)]
pub struct DiffLine {
    pub kind: LineKind,
    /// Line content without the leading +/-/space and without the newline.
    pub text: String,
    /// 1-based line number in the old file (context/removed lines).
    pub old_line: Option<usize>,
    /// 1-based line number in the new file (context/added lines).
    pub new_line: Option<usize>,
    /// Followed by "\ No newline at end of file" (needed to rebuild exact patches).
    pub no_newline: bool,
    /// Char ranges `[start, end)` within `text` changed relative to a paired line.
    pub inline: Vec<(usize, usize)>,
}

#[derive(Debug, Clone)]
pub struct Hunk {
    pub header: String,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone)]
pub struct FileDiff {
    pub path: PathBuf,
    pub old_path: Option<PathBuf>,
    pub binary: bool,
    pub hunks: Vec<Hunk>,
    pub added: usize,
    pub removed: usize,
}

#[derive(Debug, Clone)]
pub struct Branch {
    pub name: String,
    pub is_remote: bool,
    pub is_current: bool,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    /// Subject of the tip commit.
    pub last_commit: String,
    pub last_commit_time: i64,
}

#[derive(Debug, Clone)]
pub struct Commit {
    pub hash: String,
    pub short: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Author time, unix seconds.
    pub time: i64,
    pub subject: String,
    pub body: String,
    /// Decorations like "HEAD -> main", "origin/main", "tag: v1".
    pub refs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct GraphRow {
    /// The ASCII graph prefix from `git log --graph`, e.g. "* | " or "|/  ".
    pub graph: String,
    /// None for graph-only connector rows.
    pub commit: Option<Commit>,
}

#[derive(Debug, Clone)]
pub struct Stash {
    pub index: usize,
    /// `stash@{0}`
    pub name: String,
    pub message: String,
    pub time: i64,
}

#[derive(Debug, Clone)]
pub struct Remote {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GutterChange {
    Added,
    Modified,
    /// Lines were deleted just above this line.
    Deleted,
}

/// 0-based line indices of the `<<<<<<<`, `|||||||`, `=======` and `>>>>>>>` lines.
#[derive(Debug, Clone)]
pub struct Conflict {
    pub start: usize,
    pub base_marker: Option<usize>,
    pub separator: usize,
    pub end: usize,
    pub ours_label: String,
    pub theirs_label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Ours,
    Theirs,
    /// Ours then theirs.
    Both,
    Base,
}
