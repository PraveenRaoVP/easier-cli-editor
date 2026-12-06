//! `impl Repo`: all repository operations.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, anyhow, bail};

use crate::cmd::{GitCmd, combined, failure};
use crate::diff::{PatchDir, build_patch, parse_unified_diff};
use crate::{
    Branch, Commit, FileDiff, FileState, GraphRow, LineKind, Remote, Repo, RepoState, Result, Stash, Status,
    StatusEntry,
};

/// `git log` format: hash, short, parents, author, email, time, decorations, subject, body.
const LOG_FIELDS: &str = "%H%x00%h%x00%P%x00%an%x00%ae%x00%at%x00%D%x00%s%x00%b";
const LOG_FIELDS_NO_BODY: &str = "%H%x00%h%x00%P%x00%an%x00%ae%x00%at%x00%D%x00%s";
const DIFF_OPTS: [&str; 5] = ["--no-color", "--no-ext-diff", "-U3", "--src-prefix=a/", "--dst-prefix=b/"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum HunkOp {
    Stage,
    Unstage,
    Discard,
}

fn commit_from_fields(f: &[&str]) -> Commit {
    let get = |i: usize| f.get(i).copied().unwrap_or("");
    Commit {
        hash: get(0).to_string(),
        short: get(1).to_string(),
        parents: get(2).split_whitespace().map(str::to_string).collect(),
        author: get(3).to_string(),
        email: get(4).to_string(),
        time: get(5).trim().parse().unwrap_or(0),
        refs: get(6).split(", ").filter(|s| !s.is_empty()).map(str::to_string).collect(),
        subject: get(7).to_string(),
        body: get(8).trim_end().to_string(),
    }
}

/// Parse `git log -z --format=LOG_FIELDS` output.
fn parse_log(out: &str) -> Vec<Commit> {
    let fields: Vec<&str> = out.split('\0').map(|s| s.strip_prefix('\n').unwrap_or(s)).collect();
    fields.as_chunks::<9>().0.iter().map(|f| commit_from_fields(f)).collect()
}

fn state_char(c: u8) -> FileState {
    match c {
        b'M' => FileState::Modified,
        b'A' => FileState::Added,
        b'D' => FileState::Deleted,
        b'R' => FileState::Renamed,
        b'C' => FileState::Copied,
        b'T' => FileState::TypeChanged,
        b'U' => FileState::Conflicted,
        b'?' => FileState::Untracked,
        b'!' => FileState::Ignored,
        _ => FileState::Unmodified,
    }
}

fn parse_status(out: &str) -> Status {
    let mut st = Status::default();
    let mut it = out.split('\0');
    while let Some(rec) = it.next() {
        if rec.is_empty() {
            continue;
        }
        if let Some(h) = rec.strip_prefix("# ") {
            let (k, v) = h.split_once(' ').unwrap_or((h, ""));
            match k {
                "branch.oid" if v != "(initial)" => st.head = Some(v.to_string()),
                "branch.head" if v != "(detached)" => st.branch = Some(v.to_string()),
                "branch.upstream" => st.upstream = Some(v.to_string()),
                "branch.ab" => {
                    for part in v.split_whitespace() {
                        if let Some(a) = part.strip_prefix('+') {
                            st.ahead = a.parse().unwrap_or(0);
                        } else if let Some(b) = part.strip_prefix('-') {
                            st.behind = b.parse().unwrap_or(0);
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        let kind = rec.as_bytes()[0];
        let entry = match kind {
            b'1' | b'2' | b'u' => {
                let n = match kind {
                    b'1' => 9,
                    b'2' => 10,
                    _ => 11,
                };
                let parts: Vec<&str> = rec.splitn(n, ' ').collect();
                if parts.len() < n {
                    continue;
                }
                let xy = parts[1].as_bytes();
                let (index, worktree) = if kind == b'u' {
                    (FileState::Conflicted, FileState::Conflicted)
                } else {
                    (state_char(xy[0]), state_char(*xy.get(1).unwrap_or(&b'.')))
                };
                let orig_path = if kind == b'2' { it.next().map(PathBuf::from) } else { None };
                StatusEntry { path: PathBuf::from(parts[n - 1]), orig_path, index, worktree }
            }
            b'?' | b'!' => {
                let s = if kind == b'?' { FileState::Untracked } else { FileState::Ignored };
                StatusEntry { path: PathBuf::from(rec.get(2..).unwrap_or("")), orig_path: None, index: s, worktree: s }
            }
            _ => continue,
        };
        st.entries.push(entry);
    }
    st
}

impl Repo {
    /// Find the repository containing `path`. None if not in a repo or git is missing.
    pub fn discover(path: &Path) -> Option<Repo> {
        let mut dir = path.to_path_buf();
        while !dir.is_dir() {
            dir = dir.parent()?.to_path_buf();
        }
        let out =
            GitCmd::new(&dir).readonly().args(["rev-parse", "--show-toplevel", "--absolute-git-dir"]).run().ok()?;
        let mut lines = out.lines();
        let root = lines.next().filter(|s| !s.is_empty())?;
        let git_dir = lines.next().filter(|s| !s.is_empty())?;
        Some(Repo { root: PathBuf::from(root), git_dir: PathBuf::from(git_dir) })
    }

    /// `git init -b main`, then discover.
    pub fn init(path: &Path) -> Result<Repo> {
        std::fs::create_dir_all(path).with_context(|| format!("cannot create {}", path.display()))?;
        GitCmd::new(path).args(["init", "-q", "-b", "main"]).ok()?;
        Repo::discover(path).ok_or_else(|| anyhow!("git init succeeded but no repository found"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The (absolute) `.git` directory.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    fn git(&self) -> GitCmd {
        GitCmd::new(&self.root)
    }

    fn ro(&self) -> GitCmd {
        GitCmd::new(&self.root).readonly()
    }

    /// Path relative to the root (accepts absolute paths inside the repo).
    fn rel(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            if let Ok(p) = path.strip_prefix(&self.root) {
                return p.to_path_buf();
            }
            if let (Ok(cp), Ok(cr)) = (path.canonicalize(), self.root.canonicalize())
                && let Ok(p) = cp.strip_prefix(&cr)
            {
                return p.to_path_buf();
            }
            if let (Some(parent), Some(name), Ok(cr)) = (path.parent(), path.file_name(), self.root.canonicalize())
                && let Ok(cp) = parent.canonicalize()
                && let Ok(p) = cp.strip_prefix(&cr)
            {
                return p.join(name);
            }
        }
        path.to_path_buf()
    }

    fn rels(&self, paths: &[PathBuf]) -> Vec<PathBuf> {
        paths.iter().map(|p| self.rel(p)).collect()
    }

    fn has_head(&self) -> bool {
        self.ro().args(["rev-parse", "--verify", "-q", "HEAD"]).ok().is_ok()
    }

    fn state(&self) -> RepoState {
        let g = &self.git_dir;
        if g.join("rebase-merge").is_dir() || g.join("rebase-apply").is_dir() {
            RepoState::Rebasing
        } else if g.join("MERGE_HEAD").is_file() {
            RepoState::Merging
        } else if g.join("CHERRY_PICK_HEAD").is_file() {
            RepoState::CherryPicking
        } else if g.join("REVERT_HEAD").is_file() {
            RepoState::Reverting
        } else if g.join("BISECT_LOG").is_file() {
            RepoState::Bisecting
        } else {
            RepoState::Normal
        }
    }

    /// Run a command that may stop on conflicts: conflicts leave an operation in progress and
    /// are reported as Ok(output); other failures are Err.
    fn run_conflict_ok(&self, cmd: GitCmd, needs_state: bool) -> Result<String> {
        let out = cmd.output()?;
        let text = combined(&out);
        if out.status.success() {
            return Ok(text);
        }
        let conflicted = text.contains("CONFLICT") || text.contains("could not apply");
        if conflicted && (!needs_state || self.state() != RepoState::Normal) {
            return Ok(text);
        }
        Err(failure(&out))
    }

    pub fn status(&self) -> Result<Status> {
        let out = self.ro().args(["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"]).run()?;
        let mut st = parse_status(&out);
        st.state = self.state();
        Ok(st)
    }

    /// Paths that are in the index (tracked), among `paths`.
    fn tracked(&self, paths: &[PathBuf]) -> Result<HashSet<PathBuf>> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let out = self.ro().args(["ls-files", "-z", "--"]).args(paths).run()?;
        Ok(out.split('\0').filter(|s| !s.is_empty()).map(PathBuf::from).collect())
    }

    fn is_tracked(&self, rel: &Path) -> Result<bool> {
        Ok(self.tracked(&[rel.to_path_buf()])?.contains(rel))
    }

    fn untracked_diff(&self, rel: &Path) -> Result<FileDiff> {
        let out =
            self.ro().args(["diff", "--no-index"]).args(DIFF_OPTS).arg("--").arg("/dev/null").arg(rel).output()?;
        if !matches!(out.status.code(), Some(0) | Some(1)) {
            return Err(failure(&out));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut fd = parse_unified_diff(&text).into_iter().next().unwrap_or_else(|| empty_diff(rel));
        fd.path = rel.to_path_buf();
        fd.old_path = None;
        Ok(fd)
    }

    /// Diff of one file. staged: index vs HEAD; otherwise worktree vs index (untracked: whole file added).
    pub fn diff_file(&self, path: &Path, staged: bool) -> Result<FileDiff> {
        let rel = self.rel(path);
        if !staged && self.root.join(&rel).symlink_metadata().is_ok() && !self.is_tracked(&rel)? {
            return self.untracked_diff(&rel);
        }
        let mut cmd = self.ro().arg("diff");
        if staged {
            cmd = cmd.arg("--cached");
        }
        let out = cmd.args(DIFF_OPTS).arg("--").arg(&rel).run()?;
        let diffs = parse_unified_diff(&out);
        let fd = diffs.iter().position(|d| d.path == rel).unwrap_or(0);
        Ok(diffs.into_iter().nth(fd).unwrap_or_else(|| empty_diff(&rel)))
    }

    /// All diffs. Unstaged diffs include untracked files (as additions).
    pub fn diff_all(&self, staged: bool) -> Result<Vec<FileDiff>> {
        let mut cmd = self.ro().arg("diff");
        if staged {
            cmd = cmd.arg("--cached");
        }
        let out = cmd.args(DIFF_OPTS).arg("-M").run()?;
        let mut diffs = parse_unified_diff(&out);
        if !staged {
            for e in self.status()?.entries {
                if e.worktree == FileState::Untracked {
                    diffs.push(self.untracked_diff(&e.path)?);
                }
            }
        }
        Ok(diffs)
    }

    pub fn stage(&self, paths: &[PathBuf]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        self.git().args(["add", "-A", "--"]).args(self.rels(paths)).ok()
    }

    pub fn unstage(&self, paths: &[PathBuf]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut rels = self.rels(paths);
        // Unstaging one side of a staged rename should unstage both sides.
        if let Ok(st) = self.status() {
            for e in st.entries {
                if let Some(orig) = e.orig_path
                    && rels.contains(&e.path)
                    && !rels.contains(&orig)
                {
                    rels.push(orig);
                }
            }
        }
        if self.has_head() {
            self.git().args(["restore", "--staged", "--"]).args(&rels).ok()
        } else {
            self.git().args(["rm", "--cached", "-r", "-q", "--ignore-unmatch", "--"]).args(&rels).ok()
        }
    }

    pub fn stage_all(&self) -> Result<()> {
        self.git().args(["add", "-A"]).ok()
    }

    pub fn unstage_all(&self) -> Result<()> {
        if self.has_head() {
            self.git().args(["reset", "-q"]).ok()
        } else {
            self.git().args(["rm", "--cached", "-r", "-q", "--ignore-unmatch", "--", "."]).ok()
        }
    }

    /// Discard worktree changes: tracked paths are restored from the index, untracked ones deleted.
    pub fn discard(&self, paths: &[PathBuf]) -> Result<()> {
        let rels = self.rels(paths);
        for r in &rels {
            if r.is_absolute() || r.components().any(|c| matches!(c, Component::ParentDir)) {
                bail!("refusing to discard path outside the repository: {}", r.display());
            }
        }
        let tracked_files = self.tracked(&rels)?;
        let (tracked, untracked): (Vec<PathBuf>, Vec<PathBuf>) =
            rels.into_iter().partition(|r| tracked_files.iter().any(|t| t == r || t.starts_with(r)));
        if !tracked.is_empty() {
            self.git().args(["restore", "--worktree", "--"]).args(&tracked).ok()?;
        }
        for r in untracked {
            let full = self.root.join(&r);
            match full.symlink_metadata() {
                Ok(m) if m.is_dir() => std::fs::remove_dir_all(&full)?,
                Ok(_) => std::fs::remove_file(&full)?,
                Err(_) => {}
            }
        }
        Ok(())
    }

    fn apply_patch(&self, patch: String, cached: bool, reverse: bool) -> Result<()> {
        let mut cmd = self.git().args(["apply", "--whitespace=nowarn"]);
        if cached {
            cmd = cmd.arg("--cached");
        }
        if reverse {
            cmd = cmd.arg("-R");
        }
        cmd.arg("-").stdin(patch).ok()
    }

    fn hunk_op(&self, diff: &FileDiff, hunk_index: usize, sel: Option<&[usize]>, op: HunkOp) -> Result<()> {
        let path = self.rel(&diff.path);
        let paths = [path.clone()];
        if diff.binary {
            return match op {
                HunkOp::Stage => self.stage(&paths),
                HunkOp::Unstage => self.unstage(&paths),
                HunkOp::Discard => self.discard(&paths),
            };
        }
        let hunk = diff.hunks.get(hunk_index).ok_or_else(|| anyhow!("no hunk {hunk_index} in {}", path.display()))?;
        let whole = diff.hunks.len() == 1
            && sel.is_none_or(|s| {
                hunk.lines.iter().enumerate().all(|(i, l)| l.kind == LineKind::Context || s.contains(&i))
            });
        let creation = hunk.old_start == 0 && hunk.old_count == 0;
        let deletion = hunk.new_start == 0 && hunk.new_count == 0;
        let exists = self.root.join(&path).symlink_metadata().is_ok();
        let dir = if op == HunkOp::Stage { PatchDir::Forward } else { PatchDir::Reverse };
        match op {
            HunkOp::Stage => {
                if deletion && whole && !exists {
                    return self.stage(&paths);
                }
                let mode = if self.is_tracked(&path)? { None } else { Some(file_mode(&self.root.join(&path))) };
                let Some(patch) = build_patch(&path, hunk, sel, dir, mode) else { return Ok(()) };
                self.apply_patch(patch, true, false)
            }
            HunkOp::Unstage => {
                if (creation || deletion) && whole {
                    return self.unstage(&paths);
                }
                let Some(patch) = build_patch(&path, hunk, sel, dir, None) else { return Ok(()) };
                self.apply_patch(patch, true, true)
            }
            HunkOp::Discard => {
                if whole && ((deletion && !exists) || (creation && !self.is_tracked(&path)?)) {
                    return self.discard(&paths);
                }
                let Some(patch) = build_patch(&path, hunk, sel, dir, None) else { return Ok(()) };
                self.apply_patch(patch, false, true)
            }
        }
    }

    /// Stage one hunk of an unstaged diff.
    pub fn stage_hunk(&self, diff: &FileDiff, hunk_index: usize) -> Result<()> {
        self.hunk_op(diff, hunk_index, None, HunkOp::Stage)
    }

    /// Unstage one hunk of a staged diff.
    pub fn unstage_hunk(&self, diff: &FileDiff, hunk_index: usize) -> Result<()> {
        self.hunk_op(diff, hunk_index, None, HunkOp::Unstage)
    }

    /// Discard one hunk of an unstaged diff from the worktree.
    pub fn discard_hunk(&self, diff: &FileDiff, hunk_index: usize) -> Result<()> {
        self.hunk_op(diff, hunk_index, None, HunkOp::Discard)
    }

    /// Stage only the selected changed lines (indices into `hunk.lines`) of one hunk of an unstaged diff.
    pub fn stage_lines(&self, diff: &FileDiff, hunk_index: usize, line_indices: &[usize]) -> Result<()> {
        self.hunk_op(diff, hunk_index, Some(line_indices), HunkOp::Stage)
    }

    /// Unstage only the selected changed lines of one hunk of a staged diff.
    pub fn unstage_lines(&self, diff: &FileDiff, hunk_index: usize, line_indices: &[usize]) -> Result<()> {
        self.hunk_op(diff, hunk_index, Some(line_indices), HunkOp::Unstage)
    }

    /// Discard only the selected changed lines of one hunk of an unstaged diff.
    pub fn discard_lines(&self, diff: &FileDiff, hunk_index: usize, line_indices: &[usize]) -> Result<()> {
        self.hunk_op(diff, hunk_index, Some(line_indices), HunkOp::Discard)
    }

    /// Commit the index; returns the new HEAD short hash.
    pub fn commit(&self, message: &str, amend: bool) -> Result<String> {
        let mut cmd = self.git().args(["commit", "-q", "-F", "-"]);
        if amend {
            cmd = cmd.arg("--amend");
        }
        cmd.stdin(message).ok()?;
        Ok(self.ro().args(["rev-parse", "--short", "HEAD"]).run()?.trim().to_string())
    }

    pub fn last_commit_message(&self) -> Result<String> {
        Ok(self.ro().args(["log", "-1", "--format=%B"]).run()?.trim_end().to_string())
    }

    pub fn branches(&self) -> Result<Vec<Branch>> {
        let fmt = "--format=%(refname)%00%(HEAD)%00%(upstream:short)%00%(upstream:track,nobracket)%00%(subject)%00%(committerdate:unix)%00";
        let out = self.ro().args(["for-each-ref", fmt, "refs/heads", "refs/remotes"]).run()?;
        let mut branches = Vec::new();
        for line in out.split('\n') {
            let f: Vec<&str> = line.split('\0').collect();
            if f.len() < 6 {
                continue;
            }
            let (name, is_remote) = if let Some(n) = f[0].strip_prefix("refs/heads/") {
                (n, false)
            } else if let Some(n) = f[0].strip_prefix("refs/remotes/") {
                (n, true)
            } else {
                continue;
            };
            if is_remote && (name.ends_with("/HEAD") || !name.contains('/')) {
                continue;
            }
            let (mut ahead, mut behind) = (0, 0);
            for part in f[3].split(", ") {
                if let Some(n) = part.strip_prefix("ahead ") {
                    ahead = n.trim().parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix("behind ") {
                    behind = n.trim().parse().unwrap_or(0);
                }
            }
            branches.push(Branch {
                name: name.to_string(),
                is_remote,
                is_current: f[1] == "*",
                upstream: if f[2].is_empty() { None } else { Some(f[2].to_string()) },
                ahead,
                behind,
                last_commit: f[4].to_string(),
                last_commit_time: f[5].trim().parse().unwrap_or(0),
            });
        }
        Ok(branches)
    }

    fn ref_exists(&self, r: &str) -> bool {
        self.ro().args(["show-ref", "--verify", "-q", r]).ok().is_ok()
    }

    /// Switch to `branch`. For a remote branch like "origin/x" with no local "x", create a tracking branch.
    pub fn checkout(&self, branch: &str) -> Result<()> {
        if self.ref_exists(&format!("refs/heads/{branch}")) {
            return self.git().args(["switch", "-q", branch]).ok();
        }
        if self.ref_exists(&format!("refs/remotes/{branch}")) {
            let remote = self
                .remotes()?
                .into_iter()
                .map(|r| r.name)
                .filter(|r| branch.starts_with(&format!("{r}/")))
                .max_by_key(String::len);
            if let Some(remote) = remote {
                let local = &branch[remote.len() + 1..];
                if self.ref_exists(&format!("refs/heads/{local}")) {
                    return self.git().args(["switch", "-q", local]).ok();
                }
                return self.git().args(["switch", "-q", "-c", local, "--track", branch]).ok();
            }
        }
        self.git().args(["switch", "-q", branch]).ok()
    }

    pub fn create_branch(&self, name: &str, start: Option<&str>, checkout: bool) -> Result<()> {
        let mut cmd =
            if checkout { self.git().args(["switch", "-q", "-c", name]) } else { self.git().args(["branch", name]) };
        if let Some(s) = start {
            cmd = cmd.arg(s);
        }
        cmd.ok()
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        self.git().args(["branch", if force { "-D" } else { "-d" }, name]).ok()
    }

    pub fn rename_branch(&self, old: &str, new: &str) -> Result<()> {
        self.git().args(["branch", "-m", old, new]).ok()
    }

    /// Merge `branch` into the current branch. Conflicts are Ok (state becomes Merging).
    pub fn merge(&self, branch: &str) -> Result<String> {
        self.run_conflict_ok(self.git().args(["merge", "--no-edit", branch]).env("GIT_EDITOR", "true"), true)
    }

    /// Rebase the current branch onto `onto`. Conflicts are Ok (state becomes Rebasing).
    pub fn rebase(&self, onto: &str) -> Result<String> {
        self.run_conflict_ok(self.git().args(["rebase", onto]).env("GIT_EDITOR", "true"), true)
    }

    /// Abort the merge/rebase/cherry-pick/revert (or bisect) in progress.
    pub fn abort(&self) -> Result<()> {
        let args: &[&str] = match self.state() {
            RepoState::Merging => &["merge", "--abort"],
            RepoState::Rebasing => &["rebase", "--abort"],
            RepoState::CherryPicking => &["cherry-pick", "--abort"],
            RepoState::Reverting => &["revert", "--abort"],
            RepoState::Bisecting => &["bisect", "reset"],
            RepoState::Normal => bail!("no operation in progress"),
        };
        self.git().args(args).ok()
    }

    /// Continue the operation in progress after conflicts were resolved and staged.
    pub fn continue_op(&self) -> Result<String> {
        let args: &[&str] = match self.state() {
            RepoState::Merging => &["commit", "--no-edit"],
            RepoState::Rebasing => &["rebase", "--continue"],
            RepoState::CherryPicking => &["cherry-pick", "--continue"],
            RepoState::Reverting => &["revert", "--continue"],
            RepoState::Bisecting | RepoState::Normal => bail!("no operation to continue"),
        };
        self.run_conflict_ok(self.git().args(args).env("GIT_EDITOR", "true"), true)
    }

    pub fn cherry_pick(&self, hash: &str) -> Result<String> {
        self.run_conflict_ok(self.git().args(["cherry-pick", hash]).env("GIT_EDITOR", "true"), true)
    }

    pub fn revert(&self, hash: &str) -> Result<String> {
        self.run_conflict_ok(self.git().args(["revert", "--no-edit", hash]).env("GIT_EDITOR", "true"), true)
    }

    /// `mode`: "soft" | "mixed" | "hard".
    pub fn reset(&self, hash: &str, mode: &str) -> Result<()> {
        if !matches!(mode, "soft" | "mixed" | "hard") {
            bail!("invalid reset mode: {mode}");
        }
        self.git().args(["reset", "-q", &format!("--{mode}"), hash]).ok()
    }

    pub fn log(&self, limit: usize, skip: usize, path: Option<&Path>) -> Result<Vec<Commit>> {
        if !self.has_head() {
            return Ok(Vec::new());
        }
        let mut cmd = self.ro().args([
            "log".to_string(),
            "-z".into(),
            format!("--format={LOG_FIELDS}"),
            format!("-n{limit}"),
            format!("--skip={skip}"),
        ]);
        if let Some(p) = path {
            cmd = cmd.arg("--").arg(self.rel(p));
        }
        Ok(parse_log(&cmd.run()?))
    }

    /// `git log --graph` rows; commit rows carry parsed commits (without body), connector rows don't.
    pub fn log_graph(&self, limit: usize, all: bool) -> Result<Vec<GraphRow>> {
        if !self.has_head() && !all {
            return Ok(Vec::new());
        }
        let mut cmd = self.ro().args([
            "log".to_string(),
            "--graph".into(),
            "--color=never".into(),
            format!("--format=%x00{LOG_FIELDS_NO_BODY}"),
            format!("-n{limit}"),
        ]);
        if all {
            cmd = cmd.arg("--all");
        }
        let out = cmd.run()?;
        Ok(out
            .lines()
            .map(|line| match line.split_once('\0') {
                Some((graph, rest)) => {
                    let f: Vec<&str> = rest.split('\0').collect();
                    GraphRow { graph: graph.to_string(), commit: Some(commit_from_fields(&f)) }
                }
                None => GraphRow { graph: line.to_string(), commit: None },
            })
            .collect())
    }

    fn commit_info(&self, rev: &str) -> Result<Commit> {
        let out = self.ro().args(["log", "-1", "-z", &format!("--format={LOG_FIELDS}"), rev, "--"]).run()?;
        parse_log(&out).into_iter().next().ok_or_else(|| anyhow!("unknown revision: {rev}"))
    }

    fn empty_tree(&self) -> Result<String> {
        Ok(self.ro().args(["hash-object", "-t", "tree", "--stdin"]).stdin(Vec::new()).run()?.trim().to_string())
    }

    /// A commit and its diff against its first parent (root commits: against the empty tree).
    pub fn show(&self, hash: &str) -> Result<(Commit, Vec<FileDiff>)> {
        let c = self.commit_info(hash)?;
        let base = match c.parents.first() {
            Some(p) => p.clone(),
            None => self.empty_tree()?,
        };
        let out = self.ro().arg("diff").args(DIFF_OPTS).args(["-M", &base, &c.hash, "--"]).run()?;
        Ok((c, parse_unified_diff(&out)))
    }

    /// Contents of `path` at `rev`; Ok(None) if it doesn't exist there.
    pub fn file_at(&self, rev: &str, path: &Path) -> Result<Option<String>> {
        let rel = self.rel(path).to_string_lossy().replace('\\', "/");
        let spec = format!("{rev}:{rel}");
        if self.ro().args(["cat-file", "-e", &spec]).ok().is_err() {
            return Ok(None);
        }
        let out = self.ro().args(["cat-file", "-p", &spec]).output()?;
        if !out.status.success() {
            return Err(failure(&out));
        }
        Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
    }

    pub fn file_history(&self, path: &Path, limit: usize) -> Result<Vec<Commit>> {
        if !self.has_head() {
            return Ok(Vec::new());
        }
        let out = self
            .ro()
            .args([
                "log".to_string(),
                "-z".into(),
                "--follow".into(),
                format!("--format={LOG_FIELDS}"),
                format!("-n{limit}"),
            ])
            .arg("--")
            .arg(self.rel(path))
            .run()?;
        Ok(parse_log(&out))
    }

    /// One (short hash, author, time) per line of the worktree file.
    pub fn blame(&self, path: &Path) -> Result<Vec<(String, String, i64)>> {
        let out = self.ro().args(["blame", "--porcelain", "--"]).arg(self.rel(path)).run()?;
        let mut info: HashMap<String, (String, i64)> = HashMap::new();
        let mut cur = String::new();
        let mut res = Vec::new();
        for line in out.split('\n') {
            if line.starts_with('\t') {
                let (a, t) = info.get(&cur).cloned().unwrap_or_default();
                res.push((cur.chars().take(7).collect(), a, t));
                continue;
            }
            let mut words = line.split(' ');
            let first = words.next().unwrap_or("");
            if (first.len() == 40 || first.len() == 64) && first.bytes().all(|b| b.is_ascii_hexdigit()) {
                cur = first.to_string();
                info.entry(cur.clone()).or_default();
            } else if let Some(a) = line.strip_prefix("author ") {
                info.entry(cur.clone()).or_default().0 = a.to_string();
            } else if let Some(t) = line.strip_prefix("author-time ") {
                info.entry(cur.clone()).or_default().1 = t.trim().parse().unwrap_or(0);
            }
        }
        Ok(res)
    }

    pub fn stashes(&self) -> Result<Vec<Stash>> {
        if !self.ref_exists("refs/stash") {
            return Ok(Vec::new());
        }
        let out = self.ro().args(["stash", "list", "-z", "--format=%gd%x00%gs%x00%ct"]).run()?;
        let fields: Vec<&str> = out.split('\0').map(|s| s.strip_prefix('\n').unwrap_or(s)).collect();
        Ok(fields
            .as_chunks::<3>()
            .0
            .iter()
            .enumerate()
            .map(|(i, f)| Stash {
                index: f[0]
                    .strip_prefix("stash@{")
                    .and_then(|s| s.strip_suffix('}'))
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(i),
                name: f[0].to_string(),
                message: f[1].to_string(),
                time: f[2].trim().parse().unwrap_or(0),
            })
            .collect())
    }

    pub fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<()> {
        let mut cmd = self.git().args(["stash", "push", "-q"]);
        if include_untracked {
            cmd = cmd.arg("--include-untracked");
        }
        if let Some(m) = message {
            cmd = cmd.args(["-m", m]);
        }
        cmd.ok()
    }

    /// Apply (or pop) a stash. Conflicts are Ok(output).
    pub fn stash_apply(&self, index: usize, pop: bool) -> Result<String> {
        let name = format!("stash@{{{index}}}");
        self.run_conflict_ok(self.git().args(["stash", if pop { "pop" } else { "apply" }, &name]), false)
    }

    pub fn stash_drop(&self, index: usize) -> Result<()> {
        self.git().args(["stash", "drop", "-q", &format!("stash@{{{index}}}")]).ok()
    }

    pub fn stash_show(&self, index: usize) -> Result<Vec<FileDiff>> {
        let out = self
            .ro()
            .args(["stash", "show", "-p", "--include-untracked"])
            .args(DIFF_OPTS)
            .arg(format!("stash@{{{index}}}"))
            .run()?;
        Ok(parse_unified_diff(&out))
    }

    pub fn remotes(&self) -> Result<Vec<Remote>> {
        let out = self.ro().args(["remote", "-v"]).run()?;
        let mut remotes: Vec<Remote> = Vec::new();
        for line in out.lines() {
            let Some((name, rest)) = line.split_once('\t') else { continue };
            let (url, kind) = rest.rsplit_once(' ').unwrap_or((rest, ""));
            let idx = match remotes.iter().position(|r| r.name == name) {
                Some(i) => i,
                None => {
                    remotes.push(Remote { name: name.to_string(), fetch_url: String::new(), push_url: String::new() });
                    remotes.len() - 1
                }
            };
            match kind {
                "(push)" => remotes[idx].push_url = url.to_string(),
                _ => remotes[idx].fetch_url = url.to_string(),
            }
        }
        Ok(remotes)
    }

    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        self.git().args(["remote", "add", name, url]).ok()
    }

    pub fn remove_remote(&self, name: &str) -> Result<()> {
        self.git().args(["remote", "remove", name]).ok()
    }

    /// `git fetch --prune` (None = all remotes).
    pub fn fetch(&self, remote: Option<&str>) -> Result<String> {
        self.fetch_with(remote, None)
    }

    pub fn fetch_with(&self, remote: Option<&str>, auth: Option<&(String, String)>) -> Result<String> {
        let cmd = self.git().network(&self.root).https_auth(auth, &self.root).args(["fetch", "--prune"]);
        match remote {
            Some(r) => cmd.arg(r),
            None => cmd.arg("--all"),
        }
        .run_combined()
    }

    /// `git pull --ff-only`, or `--rebase` (rebase conflicts are Ok, state becomes Rebasing).
    pub fn pull(&self, rebase: bool) -> Result<String> {
        self.pull_with(rebase, None)
    }

    pub fn pull_with(&self, rebase: bool, auth: Option<&(String, String)>) -> Result<String> {
        let cmd = self.git().network(&self.root).https_auth(auth, &self.root).env("GIT_EDITOR", "true");
        if rebase {
            self.run_conflict_ok(cmd.args(["pull", "--rebase"]), true)
        } else {
            cmd.args(["pull", "--no-rebase", "--ff-only"]).run_combined()
        }
    }

    pub fn push(&self, remote: &str, branch: &str, set_upstream: bool, force_with_lease: bool) -> Result<String> {
        self.push_with(remote, branch, set_upstream, force_with_lease, None)
    }

    pub fn push_with(
        &self,
        remote: &str,
        branch: &str,
        set_upstream: bool,
        force_with_lease: bool,
        auth: Option<&(String, String)>,
    ) -> Result<String> {
        let mut cmd = self.git().network(&self.root).https_auth(auth, &self.root).arg("push");
        if set_upstream {
            cmd = cmd.arg("--set-upstream");
        }
        if force_with_lease {
            cmd = cmd.arg("--force-with-lease");
        }
        cmd.args([remote, branch]).run_combined()
    }

    pub fn conflicted_files(&self) -> Result<Vec<PathBuf>> {
        let out = self.ro().args(["diff", "--name-only", "--diff-filter=U", "-z"]).run()?;
        let mut v: Vec<PathBuf> = out.split('\0').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
        v.dedup();
        Ok(v)
    }
}

fn empty_diff(path: &Path) -> FileDiff {
    FileDiff { path: path.to_path_buf(), old_path: None, binary: false, hunks: Vec::new(), added: 0, removed: 0 }
}

fn file_mode(path: &Path) -> &'static str {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = path.metadata()
            && m.permissions().mode() & 0o111 != 0
        {
            return "100755";
        }
    }
    let _ = path;
    "100644"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_records() {
        let out = "# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 a b src/a b.rs\0\
2 R. N... 100644 100644 100644 a b R100 new.rs\0old.rs\0\
u UU N... 100644 100644 100644 100644 a b c conf.txt\0? new file.txt\0";
        let st = parse_status(out);
        assert_eq!(st.branch.as_deref(), Some("main"));
        assert_eq!((st.ahead, st.behind), (2, 1));
        assert_eq!(st.entries.len(), 4);
        assert_eq!(st.entries[0].path, PathBuf::from("src/a b.rs"));
        assert!(st.entries[0].is_unstaged() && !st.entries[0].is_staged());
        assert_eq!(st.entries[1].orig_path, Some(PathBuf::from("old.rs")));
        assert_eq!(st.entries[1].index, FileState::Renamed);
        assert!(st.entries[2].is_conflicted());
        assert_eq!(st.entries[3].worktree, FileState::Untracked);
    }
}
