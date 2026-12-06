//! Git: a GitHub-Desktop-style screen (changes with hunk/line staging,
//! commit box, history graph, branches, stashes, pull requests), gutter
//! signs in the editor, conflict resolution and the `:git` commands.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ez_core::{Change, DocId, Key, KeyCode, Selection, Transaction, text};
use ez_git::github::PullRequest;
use ez_git::{
    Branch, Conflict, FileDiff, FileState, GraphRow, GutterChange, LineKind, Repo, RepoState, Resolution, Stash,
    Status, StatusEntry,
};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};

use crate::app::{App, Focus, Hit};
use crate::render::{fill, put_str};
use crate::ui::{
    Confirm, ConfirmAction, InfoPopup, LineInput, Overlay, PickAction, PickItem, Picker, Prompt, PromptAction,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitTab {
    Changes,
    History,
    Branches,
    Stashes,
    PullRequests,
}

impl GitTab {
    pub const ALL: [GitTab; 5] =
        [GitTab::Changes, GitTab::History, GitTab::Branches, GitTab::Stashes, GitTab::PullRequests];

    fn index(self) -> usize {
        GitTab::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    fn label(self) -> &'static str {
        match self {
            GitTab::Changes => "Changes",
            GitTab::History => "History",
            GitTab::Branches => "Branches",
            GitTab::Stashes => "Stashes",
            GitTab::PullRequests => "Pull requests",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitFocus {
    List,
    Diff,
    Summary,
    Description,
}

/// Clickable parts of the Git screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitHit {
    Tab(GitTab),
    Row(usize),
    Check(usize),
    CheckHeader(bool),
    DiscardEntry(usize),
    FileDiscard(usize),
    DiffRow(usize),
    HunkStage(usize),
    HunkDiscard(usize),
    Summary,
    Description,
    Commit,
    Amend,
    Fetch,
    Pull,
    Push,
    Branch,
    Abort,
    Continue,
    Close,
    List,
    Diff,
}

#[derive(Debug, Clone)]
pub enum GitMenuAction {
    ToggleEntry(usize),
    DiscardEntry(usize),
    OpenEntry(usize),
    StageAll,
    UnstageAll,
}

#[derive(Debug, Clone, Copy)]
pub enum PendingGitNet {
    Fetch,
    Pull(bool),
    Push(bool),
}

#[derive(Debug, Clone)]
pub enum GitPick {
    Checkout(String),
    Reset(String, &'static str),
    PrMerge(u64, &'static str),
}

#[derive(Debug, Clone)]
pub enum GitPrompt {
    NewBranch(Option<String>),
    RenameBranch(String),
    Stash,
    CreatePr,
    Review(u64, &'static str),
    AddRemote,
    HttpsUser,
    HttpsPass(String),
}

#[derive(Debug, Clone)]
pub enum GitConfirm {
    DiscardFiles(Vec<PathBuf>),
    DiscardHunk { file: FileDiff, hunk: usize, lines: Option<Vec<usize>> },
    StageAllAndCommit,
    CherryPick(String),
    Revert(String),
    DeleteBranch(String),
    Merge(String),
    Rebase(String),
    StashDrop(usize),
    Abort,
    Init,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ChangeRow {
    Header { title: String, staged: Option<bool> },
    Entry { idx: usize, staged: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffRow {
    File(usize),
    Binary(usize),
    Hunk(usize, usize),
    Line(usize, usize, usize),
}

/// Per-document gutter signs and merge conflicts.
pub struct GutterCache {
    /// HEAD content (`None` = file not in HEAD).
    base: Option<Option<String>>,
    version: u64,
    pub signs: Vec<(usize, GutterChange)>,
    pub conflicts: Vec<Conflict>,
}

pub struct GitState {
    pub repo: Option<Repo>,
    pub open: bool,
    pub status: Option<Status>,
    pub tab: GitTab,
    pub focus: GitFocus,
    sels: [usize; 5],
    scrolls: [usize; 5],
    pub diff: Vec<FileDiff>,
    pub diff_title: String,
    /// The diff shows the index side (staged changes).
    pub diff_staged: bool,
    /// The diff can be staged/discarded (working tree changes).
    diff_editable: bool,
    pub diff_cursor: usize,
    pub diff_scroll: usize,
    /// Anchor of a line selection in the diff (`v`).
    pub diff_anchor: Option<usize>,
    pub summary: LineInput,
    pub description: LineInput,
    pub amend: bool,
    pub history: Vec<GraphRow>,
    pub branches: Vec<Branch>,
    pub stashes: Vec<Stash>,
    pub prs: Option<Result<Vec<PullRequest>, String>>,
    pub busy: Option<String>,
    refreshing: bool,
    last_refresh: Instant,
    pub gutter: HashMap<DocId, GutterCache>,
    list_h: usize,
    diff_h: usize,
    gutter_pending: bool,
    pub https_creds: Option<(String, String)>,
    pub last_https_user: String,
    pub pending_net: Option<PendingGitNet>,
}

impl GitState {
    pub fn new(root: &Path) -> Self {
        let repo = Repo::discover(root);
        let status = repo.as_ref().and_then(|r| r.status().ok());
        GitState {
            repo,
            open: false,
            status,
            tab: GitTab::Changes,
            focus: GitFocus::List,
            sels: [0; 5],
            scrolls: [0; 5],
            diff: Vec::new(),
            diff_title: String::new(),
            diff_staged: false,
            diff_editable: false,
            diff_cursor: 0,
            diff_scroll: 0,
            diff_anchor: None,
            summary: LineInput::default(),
            description: LineInput::default(),
            amend: false,
            history: Vec::new(),
            branches: Vec::new(),
            stashes: Vec::new(),
            prs: None,
            busy: None,
            refreshing: false,
            last_refresh: Instant::now(),
            gutter: HashMap::new(),
            list_h: 10,
            diff_h: 10,
            gutter_pending: false,
            https_creds: None,
            last_https_user: String::new(),
            pending_net: None,
        }
    }

    fn sel(&self) -> usize {
        self.sels[self.tab.index()]
    }

    fn set_sel(&mut self, v: usize) {
        self.sels[self.tab.index()] = v;
    }

    fn change_rows(&self) -> Vec<ChangeRow> {
        let Some(st) = &self.status else { return Vec::new() };
        let mut rows = Vec::new();
        let conflicted: Vec<usize> = (0..st.entries.len()).filter(|&i| st.entries[i].is_conflicted()).collect();
        let staged: Vec<usize> =
            (0..st.entries.len()).filter(|&i| !st.entries[i].is_conflicted() && st.entries[i].is_staged()).collect();
        let unstaged: Vec<usize> =
            (0..st.entries.len()).filter(|&i| !st.entries[i].is_conflicted() && st.entries[i].is_unstaged()).collect();
        if !conflicted.is_empty() {
            rows.push(ChangeRow::Header { title: format!("Merge conflicts ({})", conflicted.len()), staged: None });
            rows.extend(conflicted.into_iter().map(|idx| ChangeRow::Entry { idx, staged: false }));
        }
        if !staged.is_empty() {
            rows.push(ChangeRow::Header { title: format!("Staged changes ({})", staged.len()), staged: Some(true) });
            rows.extend(staged.into_iter().map(|idx| ChangeRow::Entry { idx, staged: true }));
        }
        if !unstaged.is_empty() {
            rows.push(ChangeRow::Header { title: format!("Changes ({})", unstaged.len()), staged: Some(false) });
            rows.extend(unstaged.into_iter().map(|idx| ChangeRow::Entry { idx, staged: false }));
        }
        rows
    }

    fn list_len(&self) -> usize {
        match self.tab {
            GitTab::Changes => self.change_rows().len(),
            GitTab::History => self.history.len(),
            GitTab::Branches => self.branches.len(),
            GitTab::Stashes => self.stashes.len(),
            GitTab::PullRequests => self.prs.as_ref().and_then(|r| r.as_ref().ok()).map(Vec::len).unwrap_or(0),
        }
    }

    fn diff_rows(&self) -> Vec<DiffRow> {
        let mut rows = Vec::new();
        let multi = self.diff.len() > 1;
        for (fi, fd) in self.diff.iter().enumerate() {
            if multi {
                rows.push(DiffRow::File(fi));
            }
            if fd.binary {
                rows.push(DiffRow::Binary(fi));
                continue;
            }
            for (hi, h) in fd.hunks.iter().enumerate() {
                rows.push(DiffRow::Hunk(fi, hi));
                rows.extend((0..h.lines.len()).map(|li| DiffRow::Line(fi, hi, li)));
            }
        }
        rows
    }

    fn selected_entry(&self) -> Option<(StatusEntry, bool)> {
        let rows = self.change_rows();
        match rows.get(self.sels[0])? {
            ChangeRow::Entry { idx, staged } => Some((self.status.as_ref()?.entries[*idx].clone(), *staged)),
            ChangeRow::Header { .. } => None,
        }
    }

    /// The diff row's (file, hunk) and, for a changed line, its index.
    fn hunk_at(&self, row: usize) -> Option<(usize, usize, Option<usize>)> {
        match *self.diff_rows().get(row)? {
            DiffRow::Hunk(f, h) => Some((f, h, None)),
            DiffRow::Line(f, h, l) => Some((f, h, Some(l))),
            _ => None,
        }
    }
}

fn state_letter(s: FileState) -> &'static str {
    match s {
        FileState::Modified => "M",
        FileState::Added => "A",
        FileState::Deleted => "D",
        FileState::Renamed => "R",
        FileState::Copied => "C",
        FileState::TypeChanged => "T",
        FileState::Untracked => "U",
        FileState::Conflicted => "!",
        FileState::Ignored => "I",
        FileState::Unmodified => " ",
    }
}

fn ago(t: i64) -> String {
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(t);
    let d = (now - t).max(0);
    match d {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", d / 60),
        3600..86_400 => format!("{}h ago", d / 3600),
        86_400..2_592_000 => format!("{}d ago", d / 86_400),
        2_592_000..31_536_000 => format!("{}mo ago", d / 2_592_000),
        _ => format!("{}y ago", d / 31_536_000),
    }
}

/// The smallest single change turning `old` into `new` (keeps cursors stable).
pub fn minimal_change(old: &str, new: &str) -> Change {
    let o: Vec<char> = old.chars().collect();
    let n: Vec<char> = new.chars().collect();
    let mut p = 0;
    while p < o.len() && p < n.len() && o[p] == n[p] {
        p += 1;
    }
    let mut s = 0;
    while s < o.len() - p && s < n.len() - p && o[o.len() - 1 - s] == n[n.len() - 1 - s] {
        s += 1;
    }
    Change::replace(p, o.len() - s, n[p..n.len() - s].iter().collect::<String>())
}

impl App {
    pub fn git_screen_active(&self) -> bool {
        self.git.open
    }

    fn repo(&mut self) -> Option<Repo> {
        if self.git.repo.is_none() {
            self.git.repo = Repo::discover(&self.root);
        }
        self.git.repo.clone()
    }

    pub fn git_open_workspace(&mut self) {
        let open = self.git.open;
        self.git = crate::git_ui::GitState::new(&self.root);
        self.git.open = open && self.git.repo.is_some();
    }

    /// Alt-G.
    pub fn toggle_git(&mut self) {
        if self.git.open && self.focus == Focus::Editor {
            self.close_git();
        } else {
            self.open_git();
        }
    }

    pub fn open_git(&mut self) {
        self.docker.open = false;
        if self.repo().is_none() {
            self.overlay = Overlay::Confirm(Confirm {
                title: "Git".into(),
                message: format!("{} is not a Git repository. Initialise one?", self.root.display()),
                buttons: vec![
                    ("Init repository".into(), ConfirmAction::Git(GitConfirm::Init)),
                    ("Cancel".into(), ConfirmAction::Cancel),
                ],
                selected: 0,
            });
            return;
        }
        self.blur();
        self.git.open = true;
        self.focus = Focus::Editor;
        self.git_refresh();
        self.git_load_tab();
    }

    pub fn close_git(&mut self) {
        self.git.open = false;
        self.focus = Focus::Editor;
    }

    /// Re-read status (and the lists the current tab shows).
    pub fn git_refresh(&mut self) {
        let Some(repo) = self.repo() else { return };
        match repo.status() {
            Ok(st) => self.git.status = Some(st),
            Err(e) => self.err(format!("git status: {e}")),
        }
        self.git.last_refresh = Instant::now();
        let n = self.git.list_len();
        if self.git.sel() >= n {
            self.git.set_sel(n.saturating_sub(1));
        }
    }

    /// Bases for gutter signs changed (commit, checkout, pull…).
    fn git_invalidate_bases(&mut self) {
        self.git.gutter.clear();
        self.git.gutter_pending = true;
    }

    fn git_load_tab(&mut self) {
        let Some(repo) = self.repo() else { return };
        match self.git.tab {
            GitTab::Changes => {
                self.git_skip_header(1);
            }
            GitTab::History => match repo.log_graph(500, true) {
                Ok(h) => self.git.history = h,
                Err(e) => self.err(e.to_string()),
            },
            GitTab::Branches => match repo.branches() {
                Ok(mut b) => {
                    b.sort_by_key(|b| (b.is_remote, !b.is_current, -b.last_commit_time));
                    self.git.branches = b;
                }
                Err(e) => self.err(e.to_string()),
            },
            GitTab::Stashes => match repo.stashes() {
                Ok(s) => self.git.stashes = s,
                Err(e) => self.err(e.to_string()),
            },
            GitTab::PullRequests => {
                if self.git.prs.is_none() {
                    self.git_load_prs();
                }
            }
        }
        let n = self.git.list_len();
        if self.git.sel() >= n {
            self.git.set_sel(n.saturating_sub(1));
        }
        self.git_load_diff();
    }

    fn git_load_prs(&mut self) {
        if !ez_git::github::available() {
            self.git.prs = Some(Err("The GitHub CLI (gh) is not installed: https://cli.github.com".into()));
            return;
        }
        let root = self.root.clone();
        self.git.busy = Some("Loading pull requests…".into());
        self.events.spawn(
            move || ez_git::github::list_prs(&root, "open", 50).map_err(|e| e.to_string()),
            |app, res| {
                app.git.busy = None;
                app.git.prs = Some(res);
                if app.git.tab == GitTab::PullRequests {
                    app.git_load_diff();
                }
            },
        );
    }

    /// Move the Changes selection off section headers.
    fn git_skip_header(&mut self, dir: isize) {
        if self.git.tab != GitTab::Changes {
            return;
        }
        let rows = self.git.change_rows();
        let mut i = self.git.sels[0].min(rows.len().saturating_sub(1)) as isize;
        while (0..rows.len() as isize).contains(&i) && matches!(rows[i as usize], ChangeRow::Header { .. }) {
            i += dir;
        }
        if !(0..rows.len() as isize).contains(&i) {
            i = rows.iter().position(|r| matches!(r, ChangeRow::Entry { .. })).unwrap_or(0) as isize;
        }
        self.git.sels[0] = i as usize;
    }

    /// Load the right pane for the selected list item.
    fn git_load_diff(&mut self) {
        let Some(repo) = self.repo() else { return };
        let g = &mut self.git;
        let keep_pos = (g.diff_cursor, g.diff_scroll);
        let prev_title = g.diff_title.clone();
        g.diff.clear();
        g.diff_anchor = None;
        g.diff_editable = false;
        g.diff_staged = false;
        g.diff_title.clear();
        let sel = g.sel();
        match g.tab {
            GitTab::Changes => {
                if let Some((e, staged)) = g.selected_entry() {
                    g.diff_staged = staged;
                    g.diff_editable = !e.is_conflicted();
                    g.diff_title = format!("{}{}", e.path.display(), if staged { "  (staged)" } else { "" });
                    if e.is_conflicted() {
                        g.diff_title = format!(
                            "{}: merge conflict. Press o to open it, resolve with :conflict ours|theirs|both, save, then stage it",
                            e.path.display()
                        );
                    } else {
                        match repo.diff_file(&e.path, staged) {
                            Ok(d) => g.diff = vec![d],
                            Err(err) => g.diff_title = format!("{}: {err}", e.path.display()),
                        }
                    }
                }
            }
            GitTab::History => {
                if let Some(c) = g.history.get(sel).and_then(|r| r.commit.clone())
                    && let Ok((c, files)) = repo.show(&c.hash)
                {
                    g.diff_title = format!("{} {} · {} · {}", c.short, c.subject, c.author, ago(c.time));
                    g.diff = files;
                }
            }
            GitTab::Stashes => {
                if let Some(s) = g.stashes.get(sel).cloned()
                    && let Ok(files) = repo.stash_show(s.index)
                {
                    g.diff_title = format!("{} {}", s.name, s.message);
                    g.diff = files;
                }
            }
            GitTab::Branches => {
                if let Some(b) = g.branches.get(sel) {
                    g.diff_title = format!(
                        "{}{} · {} · {}",
                        b.name,
                        b.upstream.as_ref().map(|u| format!(" → {u}")).unwrap_or_default(),
                        b.last_commit,
                        ago(b.last_commit_time)
                    );
                }
            }
            GitTab::PullRequests => {
                let pr = g.prs.as_ref().and_then(|r| r.as_ref().ok()).and_then(|v| v.get(sel)).cloned();
                if let Some(pr) = pr {
                    g.diff_title = format!("#{} {} ({} → {})", pr.number, pr.title, pr.head, pr.base);
                    let root = self.root.clone();
                    let number = pr.number;
                    self.events.spawn(
                        move || ez_git::github::pr_diff(&root, number),
                        move |app, res| {
                            let current = app
                                .git
                                .prs
                                .as_ref()
                                .and_then(|r| r.as_ref().ok())
                                .and_then(|v| v.get(app.git.sel()))
                                .map(|p| p.number);
                            if app.git.tab == GitTab::PullRequests && current == Some(number) {
                                match res {
                                    Ok(d) => app.git.diff = d,
                                    Err(e) => app.git.diff_title = format!("#{number}: {e}"),
                                }
                            }
                        },
                    );
                }
            }
        }
        let g = &mut self.git;
        if g.diff_title == prev_title {
            // Same file after staging: keep the reader's place.
            let n = g.diff_rows().len();
            g.diff_cursor = keep_pos.0.min(n.saturating_sub(1));
            g.diff_scroll = keep_pos.1.min(n.saturating_sub(1));
        } else {
            g.diff_cursor = g.diff_rows().iter().position(|r| matches!(r, DiffRow::Line(..))).unwrap_or(0);
            g.diff_scroll = 0;
        }
    }

    /// Run a quick git operation, report errors, refresh.
    fn git_do(&mut self, what: &str, f: impl FnOnce(&Repo) -> ez_git::Result<String>) -> bool {
        let Some(repo) = self.repo() else { return false };
        let res = f(&repo);
        let ok = match res {
            Ok(out) => {
                let out = out.trim().to_string();
                if !out.is_empty() {
                    self.log("git", &out, false);
                }
                if out.contains("CONFLICT") {
                    self.err(format!("{what}: conflicts, resolve them in the Changes tab"));
                } else {
                    self.msg(if out.is_empty() {
                        what.to_string()
                    } else {
                        format!("{what}: {}", out.lines().last().unwrap_or(""))
                    });
                }
                true
            }
            Err(e) => {
                let e = e.to_string();
                self.log("git", &e, true);
                self.err(format!("{what} failed: {}", e.lines().next().unwrap_or("")));
                false
            }
        };
        self.git_refresh();
        self.git_invalidate_bases();
        self.git_reload_buffers();
        if self.git.open {
            self.git_load_tab();
        }
        ok
    }

    /// Reload unmodified buffers whose files git changed on disk.
    fn git_reload_buffers(&mut self) {
        let ids: Vec<DocId> = self.editor.docs.keys().copied().collect();
        for id in ids {
            let doc = &self.editor.docs[&id];
            if doc.is_modified() || doc.readonly {
                continue;
            }
            let Some(path) = doc.path().map(Path::to_path_buf) else { continue };
            let Ok(disk) = std::fs::read_to_string(&path) else { continue };
            let disk = disk.replace("\r\n", "\n");
            let cur = doc.text();
            if disk != cur {
                let change = minimal_change(&cur, &disk);
                self.apply_transaction(id, Transaction::single(change));
                if let Some(d) = self.editor.docs.get_mut(&id) {
                    let _ = d.save_to(&path);
                }
            }
        }
    }

    /// Run a network operation in the background.
    fn git_network(
        &mut self,
        label: &str,
        retry: Option<PendingGitNet>,
        f: impl FnOnce(&Repo) -> ez_git::Result<String> + Send + 'static,
    ) {
        let Some(repo) = self.repo() else { return };
        if let Some(b) = &self.git.busy {
            self.err(format!("Busy: {b}"));
            return;
        }
        self.git.busy = Some(format!("{label}…"));
        let label = label.to_string();
        self.events.spawn(
            move || f(&repo),
            move |app, res| {
                app.git.busy = None;
                match res {
                    Ok(out) => {
                        app.log("git", out.trim(), false);
                        let last = out.trim().lines().last().unwrap_or("done").to_string();
                        if out.contains("CONFLICT") {
                            app.err(format!("{label}: conflicts, resolve them in the Changes tab"));
                        } else {
                            app.msg(format!("{label}: {last}"));
                        }
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        app.log("git", &msg, true);
                        if is_git_auth_error(&msg)
                            && let Some(op) = retry
                        {
                            app.git.https_creds = None;
                            app.git.pending_net = Some(op);
                            app.prompt_git_https_user();
                        } else {
                            app.err(format!("{label} failed: {}", msg.lines().next().unwrap_or("")));
                        }
                    }
                }
                app.git_refresh();
                app.git_invalidate_bases();
                app.git_reload_buffers();
                if app.git.open {
                    app.git_load_tab();
                }
            },
        );
    }

    fn prompt_git_https_user(&mut self) {
        let prefill = self.git.last_https_user.clone();
        self.overlay = Overlay::Prompt(Prompt {
            title: "Git HTTPS username (or run `gh auth login`)".into(),
            input: LineInput::with(&prefill),
            action: PromptAction::Git(GitPrompt::HttpsUser),
        });
    }

    pub fn git_fetch(&mut self) {
        let auth = self.git.https_creds.clone();
        self.git_network("Fetch", Some(PendingGitNet::Fetch), move |r| r.fetch_with(None, auth.as_ref()));
    }

    pub fn git_pull(&mut self, rebase: bool) {
        let auth = self.git.https_creds.clone();
        self.git_network("Pull", Some(PendingGitNet::Pull(rebase)), move |r| r.pull_with(rebase, auth.as_ref()));
    }

    pub fn git_push(&mut self, force: bool) {
        let Some(st) = self.git.status.clone() else { return };
        let Some(branch) = st.branch.clone() else {
            self.err("Cannot push a detached HEAD");
            return;
        };
        let remotes = self.repo().and_then(|r| r.remotes().ok()).unwrap_or_default();
        let Some(remote) = remotes.first().map(|r| r.name.clone()) else {
            self.overlay = Overlay::Prompt(Prompt {
                title: "No remote. Add one: <name> <url>".into(),
                input: LineInput::with("origin "),
                action: PromptAction::Git(GitPrompt::AddRemote),
            });
            return;
        };
        let remote = st.upstream.as_deref().and_then(|u| u.split('/').next()).map(String::from).unwrap_or(remote);
        let set_upstream = st.upstream.is_none();
        let auth = self.git.https_creds.clone();
        self.git_network("Push", Some(PendingGitNet::Push(force)), move |r| {
            r.push_with(&remote, &branch, set_upstream, force, auth.as_ref())
        });
    }

    /// Commit with the summary/description from the commit box.
    pub fn git_commit(&mut self) {
        let summary = self.git.summary.text.trim().to_string();
        let desc = self.git.description.text.trim().to_string();
        if summary.is_empty() && !self.git.amend {
            self.err("Enter a commit summary first");
            self.git.focus = GitFocus::Summary;
            return;
        }
        let staged = self.git.status.as_ref().is_some_and(|s| s.entries.iter().any(|e| e.is_staged()));
        if !staged && !self.git.amend {
            let any = self.git.status.as_ref().is_some_and(|s| !s.entries.is_empty());
            if any {
                self.overlay = Overlay::Confirm(Confirm {
                    title: "Nothing staged".into(),
                    message: "No changes are staged. Stage all changes and commit them?".into(),
                    buttons: vec![
                        ("Stage all & commit".into(), ConfirmAction::Git(GitConfirm::StageAllAndCommit)),
                        ("Cancel".into(), ConfirmAction::Cancel),
                    ],
                    selected: 0,
                });
            } else {
                self.err("Nothing to commit");
            }
            return;
        }
        let msg = if self.git.amend && summary.is_empty() {
            self.repo().and_then(|r| r.last_commit_message().ok()).unwrap_or_default()
        } else if desc.is_empty() {
            summary
        } else {
            format!("{summary}\n\n{desc}")
        };
        let amend = self.git.amend;
        if self.git_do(if amend { "Amended" } else { "Committed" }, |r| r.commit(&msg, amend)) {
            self.git.summary = LineInput::default();
            self.git.description = LineInput::default();
            self.git.amend = false;
            self.git.focus = GitFocus::List;
        }
    }

    fn git_toggle_amend(&mut self) {
        self.git.amend = !self.git.amend;
        if self.git.amend && self.git.summary.is_empty() {
            let last = self.repo().and_then(|r| r.last_commit_message().ok()).unwrap_or_default();
            let mut parts = last.splitn(2, '\n');
            self.git.summary.set(parts.next().unwrap_or("").trim());
            self.git.description.set(parts.next().unwrap_or("").trim().replace('\n', " ").as_str());
        }
    }

    fn confirm_discard_entry(&mut self, e: StatusEntry, staged: bool) {
        if staged {
            self.err("Unstage the file first (Space), then discard it");
            return;
        }
        let what =
            if e.worktree == FileState::Untracked { "Delete the untracked file" } else { "Discard all changes to" };
        self.overlay = Overlay::Confirm(Confirm {
            title: "Discard changes".into(),
            message: format!("{what} {}? This cannot be undone.", e.path.display()),
            buttons: vec![
                ("Discard".into(), ConfirmAction::Git(GitConfirm::DiscardFiles(vec![e.path]))),
                ("Cancel".into(), ConfirmAction::Cancel),
            ],
            selected: 1,
        });
    }

    pub fn git_discard_entry(&mut self, row: usize) {
        let rows = self.git.change_rows();
        let Some(ChangeRow::Entry { idx, staged }) = rows.get(row).cloned() else { return };
        let Some(e) = self.git.status.as_ref().map(|s| s.entries[idx].clone()) else { return };
        self.confirm_discard_entry(e, staged);
    }

    pub fn git_discard_file(&mut self, file_idx: usize) {
        if !self.git.diff_editable || self.git.diff_staged {
            self.err("Unstage the file first, then discard it");
            return;
        }
        let Some(fd) = self.git.diff.get(file_idx) else { return };
        let path = fd.path.clone();
        let entry =
            self.git.status.as_ref().and_then(|s| s.entries.iter().find(|e| e.path == path).cloned()).unwrap_or(
                StatusEntry {
                    path: path.clone(),
                    orig_path: fd.old_path.clone(),
                    index: FileState::Unmodified,
                    worktree: FileState::Modified,
                },
            );
        self.confirm_discard_entry(entry, false);
    }

    /// Stage/unstage the selected file (Space).
    fn git_toggle_entry(&mut self, row: usize) {
        let rows = self.git.change_rows();
        let Some(ChangeRow::Entry { idx, staged }) = rows.get(row).cloned() else { return };
        let Some(e) = self.git.status.as_ref().map(|s| s.entries[idx].clone()) else { return };
        let mut paths = vec![e.path.clone()];
        if let Some(o) = &e.orig_path {
            paths.push(o.clone());
        }
        let name = e.path.display().to_string();
        if staged {
            self.git_do(&format!("Unstaged {name}"), |r| r.unstage(&paths).map(|_| String::new()));
        } else {
            self.git_do(&format!("Staged {name}"), |r| r.stage(&paths).map(|_| String::new()));
        }
        // Keep the cursor near where it was.
        let n = self.git.change_rows().len();
        self.git.sels[0] = row.min(n.saturating_sub(1));
        self.git_skip_header(-1);
        self.git_load_diff();
    }

    /// Stage/unstage/discard the hunk (or selected lines) at the diff cursor.
    fn git_hunk_op(&mut self, discard: bool) {
        if !self.git.diff_editable {
            self.err("This diff is read-only");
            return;
        }
        let cursor = self.git.diff_cursor;
        let Some((fi, hi, _)) = self.git.hunk_at(cursor) else {
            self.err("Move the cursor into a hunk");
            return;
        };
        let file = self.git.diff[fi].clone();
        let lines = self.git.diff_anchor.map(|a| {
            let (lo, hi_row) = (a.min(cursor), a.max(cursor));
            let rows = self.git.diff_rows();
            (lo..=hi_row)
                .filter_map(|r| match rows.get(r) {
                    Some(DiffRow::Line(f, h, l)) if *f == fi && *h == hi => Some(*l),
                    _ => None,
                })
                .filter(|l| file.hunks[hi].lines[*l].kind != LineKind::Context)
                .collect::<Vec<usize>>()
        });
        if lines.as_ref().is_some_and(|l| l.is_empty()) {
            self.err("No changed lines selected");
            return;
        }
        if discard {
            if self.git.diff_staged {
                self.err("Unstage the hunk first (u), then discard it");
                return;
            }
            self.overlay = Overlay::Confirm(Confirm {
                title: "Discard changes".into(),
                message: format!(
                    "Discard {} in {}? This cannot be undone.",
                    if lines.is_some() { "the selected lines" } else { "this hunk" },
                    file.path.display()
                ),
                buttons: vec![
                    ("Discard".into(), ConfirmAction::Git(GitConfirm::DiscardHunk { file, hunk: hi, lines })),
                    ("Cancel".into(), ConfirmAction::Cancel),
                ],
                selected: 1,
            });
            return;
        }
        let staged = self.git.diff_staged;
        let label = match (staged, lines.is_some()) {
            (false, false) => "Staged hunk",
            (false, true) => "Staged lines",
            (true, false) => "Unstaged hunk",
            (true, true) => "Unstaged lines",
        };
        self.git_do(label, |r| {
            match (staged, &lines) {
                (false, None) => r.stage_hunk(&file, hi),
                (false, Some(l)) => r.stage_lines(&file, hi, l),
                (true, None) => r.unstage_hunk(&file, hi),
                (true, Some(l)) => r.unstage_lines(&file, hi, l),
            }
            .map(|_| String::new())
        });
        self.git.diff_anchor = None;
        // If the file vanished from this section, the selection moves on.
        self.git_skip_header(1);
        self.git_load_diff();
    }

    // ------------------------------------------------------------------
    // Keys
    // ------------------------------------------------------------------

    pub fn git_key(&mut self, key: Key) {
        match self.git.focus {
            GitFocus::Summary | GitFocus::Description => return self.git_input_key(key),
            GitFocus::Diff => {
                if self.git_diff_key(key) {
                    return;
                }
            }
            GitFocus::List => {
                if self.git_list_key(key) {
                    return;
                }
            }
        }
        // Keys shared by the list and the diff.
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_git(),
            KeyCode::Char(c @ '1'..='5') => {
                self.git.tab = GitTab::ALL[(c as u8 - b'1') as usize];
                self.git.focus = GitFocus::List;
                self.git_load_tab();
            }
            KeyCode::Char('[') => self.git_cycle_tab(-1),
            KeyCode::Char(']') => self.git_cycle_tab(1),
            KeyCode::Tab => {
                self.git.focus = match self.git.focus {
                    GitFocus::List => GitFocus::Diff,
                    GitFocus::Diff if self.git.tab == GitTab::Changes => GitFocus::Summary,
                    _ => GitFocus::List,
                }
            }
            KeyCode::Char('F') => self.git_fetch(),
            KeyCode::Char('p') => self.git_pull(false),
            KeyCode::Char('P') => self.git_push(false),
            KeyCode::Char('r') if !key.mods.ctrl => {
                self.git_refresh();
                self.git_load_tab();
                self.msg("Refreshed");
            }
            KeyCode::Char('c') => self.git.focus = GitFocus::Summary,
            KeyCode::Char('b') => self.git_branch_picker(),
            KeyCode::Char('z') => self.git_prompt_stash(),
            KeyCode::Char(':') => self.open_cmdline(':', ""),
            KeyCode::Char('?') => self.git_help(),
            _ => {}
        }
    }

    fn git_cycle_tab(&mut self, d: isize) {
        let i = self.git.tab.index() as isize;
        self.git.tab = GitTab::ALL[((i + d).rem_euclid(5)) as usize];
        self.git.focus = GitFocus::List;
        self.git_load_tab();
    }

    fn git_help(&mut self) {
        let text = "\
Everywhere   1-5 / [ ] tabs · Tab next pane · F fetch · p pull · P push · b branches
             z stash · c commit box · r refresh · Esc/q close (Alt-G toggles)
Changes      Space/s stage or unstage file · S stage all · U unstage all
             d discard file · o open in editor · Enter diff · A amend
Diff         j/k move · n/N next/previous hunk · s stage (u unstage) hunk
             v select lines, then s/u/d acts on them · d discard hunk
Commit box   type the summary · Tab description · Enter commits
History      Enter diff · y copy hash · C cherry-pick · R revert · x reset · B branch here
Branches     Enter switch · n new · m merge into current · e rebase onto · D delete · R rename
Stashes      Enter diff · a apply · O pop · D drop
Pulls        Enter diff · o open in browser · C check out · m merge · a approve · n new PR
Conflicts    open the file and use :conflict ours|theirs|both, then stage it; A abort, X continue";
        self.overlay = Overlay::Info(InfoPopup::new("Git keys", text, false));
    }

    fn git_list_key(&mut self, key: Key) -> bool {
        let n = self.git.list_len();
        let sel = self.git.sel().min(n.saturating_sub(1));
        let h = self.git.list_h.max(1);
        let moved = match key.code {
            KeyCode::Char('j') | KeyCode::Down => Some((sel + 1).min(n.saturating_sub(1))),
            KeyCode::Char('k') | KeyCode::Up => Some(sel.saturating_sub(1)),
            KeyCode::Char('g') | KeyCode::Home => Some(0),
            KeyCode::Char('G') | KeyCode::End => Some(n.saturating_sub(1)),
            KeyCode::PageDown => Some((sel + h).min(n.saturating_sub(1))),
            KeyCode::PageUp => Some(sel.saturating_sub(h)),
            _ => None,
        };
        if let Some(m) = moved {
            let dir = if m < sel { -1 } else { 1 };
            self.git.set_sel(m);
            self.git_skip_header(dir);
            self.git_load_diff();
            return true;
        }
        if matches!(key.code, KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right) && self.git.tab != GitTab::Branches
        {
            self.git.focus = GitFocus::Diff;
            return true;
        }
        // Repository-state actions.
        match key.code {
            KeyCode::Char('A') if self.git.status.as_ref().is_some_and(|s| s.state != RepoState::Normal) => {
                self.git_confirm_abort();
                return true;
            }
            KeyCode::Char('X') if self.git.status.as_ref().is_some_and(|s| s.state != RepoState::Normal) => {
                self.git_do("Continued", |r| r.continue_op());
                return true;
            }
            _ => {}
        }
        match self.git.tab {
            GitTab::Changes => self.git_changes_key(key, sel),
            GitTab::History => self.git_history_key(key, sel),
            GitTab::Branches => self.git_branches_key(key, sel),
            GitTab::Stashes => self.git_stashes_key(key, sel),
            GitTab::PullRequests => self.git_prs_key(key, sel),
        }
    }

    fn git_changes_key(&mut self, key: Key, sel: usize) -> bool {
        match key.code {
            KeyCode::Char(' ') | KeyCode::Char('s') | KeyCode::Char('u') => self.git_toggle_entry(sel),
            KeyCode::Char('S') => {
                self.git_do("Staged all changes", |r| r.stage_all().map(|_| String::new()));
            }
            KeyCode::Char('U') => {
                self.git_do("Unstaged all changes", |r| r.unstage_all().map(|_| String::new()));
            }
            KeyCode::Char('A') => self.git_toggle_amend(),
            KeyCode::Char('d') => {
                if let Some((e, staged)) = self.git.selected_entry() {
                    self.confirm_discard_entry(e, staged);
                }
            }
            KeyCode::Char('o') | KeyCode::Char('e') => {
                if let Some((e, _)) = self.git.selected_entry() {
                    let path = self.root_of_repo().join(&e.path);
                    self.close_git();
                    self.open_path(&path);
                }
            }
            _ => return false,
        }
        true
    }

    fn root_of_repo(&self) -> PathBuf {
        self.git.repo.as_ref().map(|r| r.root().to_path_buf()).unwrap_or_else(|| self.root.clone())
    }

    fn selected_commit(&self, sel: usize) -> Option<ez_git::Commit> {
        self.git.history.get(sel).and_then(|r| r.commit.clone())
    }

    fn git_history_key(&mut self, key: Key, sel: usize) -> bool {
        let Some(c) = self.selected_commit(sel) else { return false };
        let confirm = |title: &str, msg: String, action: GitConfirm| {
            Overlay::Confirm(Confirm {
                title: title.into(),
                message: msg,
                buttons: vec![("Yes".into(), ConfirmAction::Git(action)), ("Cancel".into(), ConfirmAction::Cancel)],
                selected: 0,
            })
        };
        match key.code {
            KeyCode::Char('y') => {
                self.registers.yank(Some('+'), ez_core::register::RegisterValue::new(c.hash.clone(), false));
                self.msg(format!("Copied {}", c.hash));
            }
            KeyCode::Char('C') => {
                self.overlay = confirm(
                    "Cherry-pick",
                    format!("Apply {} \"{}\" to the current branch?", c.short, c.subject),
                    GitConfirm::CherryPick(c.hash),
                )
            }
            KeyCode::Char('R') => {
                self.overlay = confirm(
                    "Revert",
                    format!("Create a commit reverting {} \"{}\"?", c.short, c.subject),
                    GitConfirm::Revert(c.hash),
                )
            }
            KeyCode::Char('x') => {
                let items = [
                    ("soft", "keep changes staged"),
                    ("mixed", "keep changes unstaged"),
                    ("hard", "discard all changes"),
                ]
                .into_iter()
                .map(|(m, d)| PickItem {
                    label: format!("Reset {m} to {}", c.short),
                    detail: d.into(),
                    action: PickAction::Git(GitPick::Reset(c.hash.clone(), m)),
                })
                .collect();
                self.overlay = Overlay::Picker(Picker::new("Reset current branch", items, false));
            }
            KeyCode::Char('B') => {
                self.overlay = Overlay::Prompt(Prompt {
                    title: format!("New branch at {}", c.short),
                    input: LineInput::default(),
                    action: PromptAction::Git(GitPrompt::NewBranch(Some(c.hash))),
                })
            }
            _ => return false,
        }
        true
    }

    fn git_branches_key(&mut self, key: Key, sel: usize) -> bool {
        let Some(b) = self.git.branches.get(sel).cloned() else {
            if key.code == KeyCode::Char('n') {
                self.git_prompt_new_branch();
                return true;
            }
            return false;
        };
        let confirm = |title: &str, msg: String, action: GitConfirm| {
            Overlay::Confirm(Confirm {
                title: title.into(),
                message: msg,
                buttons: vec![("Yes".into(), ConfirmAction::Git(action)), ("Cancel".into(), ConfirmAction::Cancel)],
                selected: 0,
            })
        };
        let current = self.git.status.as_ref().and_then(|s| s.branch.clone()).unwrap_or_default();
        match key.code {
            KeyCode::Enter | KeyCode::Char(' ') => self.git_checkout(&b.name),
            KeyCode::Char('n') => self.git_prompt_new_branch(),
            KeyCode::Char('m') => {
                self.overlay = confirm("Merge", format!("Merge {} into {current}?", b.name), GitConfirm::Merge(b.name))
            }
            KeyCode::Char('e') => {
                self.overlay =
                    confirm("Rebase", format!("Rebase {current} onto {}?", b.name), GitConfirm::Rebase(b.name))
            }
            KeyCode::Char('D') if !b.is_remote => {
                self.overlay =
                    confirm("Delete branch", format!("Delete branch {}?", b.name), GitConfirm::DeleteBranch(b.name))
            }
            KeyCode::Char('R') if !b.is_remote => {
                self.overlay = Overlay::Prompt(Prompt {
                    title: format!("Rename branch {}", b.name),
                    input: LineInput::with(&b.name),
                    action: PromptAction::Git(GitPrompt::RenameBranch(b.name)),
                })
            }
            _ => return false,
        }
        true
    }

    fn git_stashes_key(&mut self, key: Key, sel: usize) -> bool {
        let Some(s) = self.git.stashes.get(sel).cloned() else { return false };
        match key.code {
            KeyCode::Char('a') => {
                self.git_do("Applied stash", |r| r.stash_apply(s.index, false));
            }
            KeyCode::Char('O') => {
                self.git_do("Popped stash", |r| r.stash_apply(s.index, true));
            }
            KeyCode::Char('D') => {
                self.overlay = Overlay::Confirm(Confirm {
                    title: "Drop stash".into(),
                    message: format!("Drop {} \"{}\"?", s.name, s.message),
                    buttons: vec![
                        ("Drop".into(), ConfirmAction::Git(GitConfirm::StashDrop(s.index))),
                        ("Cancel".into(), ConfirmAction::Cancel),
                    ],
                    selected: 1,
                });
            }
            _ => return false,
        }
        true
    }

    fn git_prs_key(&mut self, key: Key, sel: usize) -> bool {
        if key.code == KeyCode::Char('n') {
            self.git_prompt_create_pr();
            return true;
        }
        let pr = self.git.prs.as_ref().and_then(|r| r.as_ref().ok()).and_then(|v| v.get(sel)).cloned();
        let Some(pr) = pr else {
            if key.code == KeyCode::Char('R') {
                self.git.prs = None;
                self.git_load_prs();
                return true;
            }
            return false;
        };
        let root = self.root.clone();
        match key.code {
            KeyCode::Char('o') => {
                let url = pr.url.clone();
                let _ = std::process::Command::new("xdg-open")
                    .arg(&url)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                self.msg(format!("Opened {url}"));
            }
            KeyCode::Char('C') => {
                let n = pr.number;
                self.git_network(&format!("Check out #{n}"), None, move |_| {
                    ez_git::github::checkout_pr(&root, n).map(|_| format!("checked out #{n}"))
                });
            }
            KeyCode::Char('m') => {
                let items = [
                    ("merge", "create a merge commit"),
                    ("squash", "squash and merge"),
                    ("rebase", "rebase and merge"),
                ]
                .into_iter()
                .map(|(m, d)| PickItem {
                    label: format!("{m} #{}", pr.number),
                    detail: d.into(),
                    action: PickAction::Git(GitPick::PrMerge(pr.number, m)),
                })
                .collect();
                self.overlay = Overlay::Picker(Picker::new("Merge pull request", items, false));
            }
            KeyCode::Char('a') | KeyCode::Char('K') => {
                let action = if key.code == KeyCode::Char('a') { "approve" } else { "comment" };
                self.overlay = Overlay::Prompt(Prompt {
                    title: format!("{action} #{}: review comment", pr.number),
                    input: LineInput::default(),
                    action: PromptAction::Git(GitPrompt::Review(pr.number, action)),
                });
            }
            KeyCode::Char('R') => {
                self.git.prs = None;
                self.git_load_prs();
            }
            _ => return false,
        }
        true
    }

    fn git_diff_key(&mut self, key: Key) -> bool {
        let rows = self.git.diff_rows();
        let n = rows.len();
        let c = self.git.diff_cursor.min(n.saturating_sub(1));
        let h = self.git.diff_h.max(1);
        let set = |app: &mut App, v: usize| app.git.diff_cursor = v.min(n.saturating_sub(1));
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => set(self, c + 1),
            KeyCode::Char('k') | KeyCode::Up => set(self, c.saturating_sub(1)),
            KeyCode::PageDown | KeyCode::Char('d') if key.mods.ctrl || key.code == KeyCode::PageDown => {
                set(self, c + h / 2)
            }
            KeyCode::PageUp | KeyCode::Char('u') if key.mods.ctrl || key.code == KeyCode::PageUp => {
                set(self, c.saturating_sub(h / 2))
            }
            KeyCode::Char('g') | KeyCode::Home => set(self, 0),
            KeyCode::Char('G') | KeyCode::End => set(self, n),
            KeyCode::Char('n') | KeyCode::Char('N') => {
                let fwd = key.code == KeyCode::Char('n');
                let pos = if fwd {
                    rows.iter().enumerate().skip(c + 1).find(|(_, r)| matches!(r, DiffRow::Hunk(..))).map(|(i, _)| i)
                } else {
                    rows.iter().enumerate().take(c).rev().find(|(_, r)| matches!(r, DiffRow::Hunk(..))).map(|(i, _)| i)
                };
                if let Some(p) = pos {
                    set(self, p);
                    self.git.diff_scroll = p.saturating_sub(2);
                }
            }
            KeyCode::Char('v') | KeyCode::Char('V') => {
                self.git.diff_anchor = if self.git.diff_anchor.is_some() { None } else { Some(c) };
            }
            KeyCode::Char('s') | KeyCode::Char(' ') | KeyCode::Char('u') => self.git_hunk_op(false),
            KeyCode::Char('d') => self.git_hunk_op(true),
            KeyCode::Esc if self.git.diff_anchor.is_some() => self.git.diff_anchor = None,
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left => self.git.focus = GitFocus::List,
            KeyCode::Char('o') | KeyCode::Enter => {
                // Open the file at the line under the cursor.
                if let Some(DiffRow::Line(f, hk, l)) = rows.get(c).copied() {
                    let fd = &self.git.diff[f];
                    let line = fd.hunks[hk].lines[l].new_line.or(fd.hunks[hk].lines[l].old_line).unwrap_or(1);
                    let path = self.root_of_repo().join(&fd.path);
                    self.close_git();
                    self.goto_line_col(&path, line.saturating_sub(1), 0);
                }
            }
            _ => return false,
        }
        true
    }

    fn git_input_key(&mut self, key: Key) {
        let summary = self.git.focus == GitFocus::Summary;
        match key.code {
            KeyCode::Esc => self.git.focus = GitFocus::List,
            KeyCode::Enter => self.git_commit(),
            KeyCode::Tab | KeyCode::Down if summary => self.git.focus = GitFocus::Description,
            KeyCode::BackTab | KeyCode::Up if !summary => self.git.focus = GitFocus::Summary,
            KeyCode::Tab => self.git.focus = GitFocus::List,
            KeyCode::BackTab => self.git.focus = GitFocus::Diff,
            _ => {
                let input = if summary { &mut self.git.summary } else { &mut self.git.description };
                input.handle(key);
            }
        }
    }

    pub fn git_paste(&mut self, s: &str) {
        match self.git.focus {
            GitFocus::Summary => self.git.summary.insert_str(s),
            GitFocus::Description => self.git.description.insert_str(&s.replace('\n', " ")),
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Branches, stashes, prompts, confirmations
    // ------------------------------------------------------------------

    pub fn git_checkout(&mut self, name: &str) {
        let n = name.to_string();
        self.git_do(&format!("Switched to {name}"), |r| r.checkout(&n).map(|_| String::new()));
    }

    pub fn git_branch_picker(&mut self) {
        let Some(repo) = self.repo() else { return };
        let mut branches = repo.branches().unwrap_or_default();
        branches.sort_by_key(|b| (b.is_remote, !b.is_current, -b.last_commit_time));
        let mut items: Vec<PickItem> = branches
            .into_iter()
            .map(|b| PickItem {
                label: format!("{}{}", if b.is_current { "● " } else { "  " }, b.name),
                detail: format!("{} · {}", b.last_commit, ago(b.last_commit_time)),
                action: PickAction::Git(GitPick::Checkout(b.name)),
            })
            .collect();
        items.insert(
            0,
            PickItem {
                label: "+ New branch…".into(),
                detail: "create from the current HEAD".into(),
                action: PickAction::RunCommand("branch".into()),
            },
        );
        self.overlay = Overlay::Picker(Picker::new("Switch branch", items, false));
    }

    fn git_prompt_new_branch(&mut self) {
        self.overlay = Overlay::Prompt(Prompt {
            title: "New branch name".into(),
            input: LineInput::default(),
            action: PromptAction::Git(GitPrompt::NewBranch(None)),
        });
    }

    fn git_prompt_stash(&mut self) {
        self.overlay = Overlay::Prompt(Prompt {
            title: "Stash message (includes untracked files)".into(),
            input: LineInput::with("WIP"),
            action: PromptAction::Git(GitPrompt::Stash),
        });
    }

    fn git_prompt_create_pr(&mut self) {
        let title = self.repo().and_then(|r| r.log(1, 0, None).ok()).and_then(|c| c.first().map(|c| c.subject.clone()));
        self.overlay = Overlay::Prompt(Prompt {
            title: "Pull request title (the branch must be pushed)".into(),
            input: LineInput::with(&title.unwrap_or_default()),
            action: PromptAction::Git(GitPrompt::CreatePr),
        });
    }

    fn git_confirm_abort(&mut self) {
        let what = match self.git.status.as_ref().map(|s| s.state) {
            Some(RepoState::Merging) => "merge",
            Some(RepoState::Rebasing) => "rebase",
            Some(RepoState::CherryPicking) => "cherry-pick",
            Some(RepoState::Reverting) => "revert",
            _ => "operation",
        };
        self.overlay = Overlay::Confirm(Confirm {
            title: "Abort".into(),
            message: format!("Abort the {what} in progress and restore the previous state?"),
            buttons: vec![
                ("Abort".into(), ConfirmAction::Git(GitConfirm::Abort)),
                ("Cancel".into(), ConfirmAction::Cancel),
            ],
            selected: 1,
        });
    }

    pub fn git_pick(&mut self, p: GitPick) {
        match p {
            GitPick::Checkout(b) => self.git_checkout(&b),
            GitPick::Reset(hash, mode) => {
                self.git_do(&format!("Reset ({mode})"), |r| r.reset(&hash, mode).map(|_| String::new()));
            }
            GitPick::PrMerge(n, method) => {
                let root = self.root.clone();
                self.git_network(&format!("Merge #{n}"), None, move |_| {
                    ez_git::github::merge_pr(&root, n, method).map(|_| format!("merged #{n}"))
                });
                self.git.prs = None;
            }
        }
    }

    pub fn git_prompt_submit(&mut self, p: GitPrompt, input: String) {
        let input = input.trim().to_string();
        match p {
            GitPrompt::NewBranch(start) => {
                if input.is_empty() {
                    return;
                }
                self.git_do(&format!("Created branch {input}"), |r| {
                    r.create_branch(&input, start.as_deref(), true).map(|_| String::new())
                });
            }
            GitPrompt::RenameBranch(old) => {
                self.git_do(&format!("Renamed {old} to {input}"), |r| {
                    r.rename_branch(&old, &input).map(|_| String::new())
                });
            }
            GitPrompt::Stash => {
                let msg = (!input.is_empty()).then_some(input);
                self.git_do("Stashed changes", |r| r.stash_push(msg.as_deref(), true).map(|_| String::new()));
            }
            GitPrompt::CreatePr => {
                if input.is_empty() {
                    return;
                }
                let root = self.root.clone();
                self.git_network("Create pull request", None, move |_| {
                    ez_git::github::create_pr(&root, &input, "", None, false)
                });
                self.git.prs = None;
            }
            GitPrompt::Review(n, action) => {
                let root = self.root.clone();
                self.git_network(&format!("Review #{n}"), None, move |_| {
                    ez_git::github::review_pr(&root, n, action, &input).map(|_| format!("{action} sent"))
                });
            }
            GitPrompt::AddRemote => {
                let mut parts = input.split_whitespace();
                match (parts.next(), parts.next()) {
                    (Some(name), Some(url)) => {
                        let (name, url) = (name.to_string(), url.to_string());
                        self.git_do(&format!("Added remote {name}"), |r| {
                            r.add_remote(&name, &url).map(|_| String::new())
                        });
                    }
                    _ => self.err("Usage: <name> <url>"),
                }
            }
            GitPrompt::HttpsUser => {
                if input.is_empty() {
                    self.git.pending_net = None;
                    return;
                }
                self.git.last_https_user = input.clone();
                self.overlay = Overlay::Prompt(Prompt {
                    title: format!("Git HTTPS token / password for {input}"),
                    input: LineInput::default(),
                    action: PromptAction::Git(GitPrompt::HttpsPass(input)),
                });
            }
            GitPrompt::HttpsPass(user) => {
                let pass = input;
                if pass.is_empty() {
                    self.git.pending_net = None;
                    return;
                }
                self.git.https_creds = Some((user, pass));
                match self.git.pending_net.take() {
                    Some(PendingGitNet::Fetch) => self.git_fetch(),
                    Some(PendingGitNet::Pull(rebase)) => self.git_pull(rebase),
                    Some(PendingGitNet::Push(force)) => self.git_push(force),
                    None => {}
                }
            }
        }
    }

    pub fn git_confirm(&mut self, c: GitConfirm) {
        match c {
            GitConfirm::DiscardFiles(paths) => {
                self.git_do("Discarded changes", |r| r.discard(&paths).map(|_| String::new()));
            }
            GitConfirm::DiscardHunk { file, hunk, lines } => {
                self.git_do("Discarded", |r| {
                    match &lines {
                        Some(l) => r.discard_lines(&file, hunk, l),
                        None => r.discard_hunk(&file, hunk),
                    }
                    .map(|_| String::new())
                });
                self.git.diff_anchor = None;
            }
            GitConfirm::StageAllAndCommit => {
                if self.git_do("Staged all changes", |r| r.stage_all().map(|_| String::new())) {
                    self.git_commit();
                }
            }
            GitConfirm::CherryPick(h) => {
                self.git_do("Cherry-picked", |r| r.cherry_pick(&h));
            }
            GitConfirm::Revert(h) => {
                self.git_do("Reverted", |r| r.revert(&h));
            }
            GitConfirm::DeleteBranch(b) => {
                if !self.git_do(&format!("Deleted {b}"), |r| r.delete_branch(&b, false).map(|_| String::new())) {
                    self.msg("Use :branch! to force-delete an unmerged branch");
                }
            }
            GitConfirm::Merge(b) => {
                self.git_do(&format!("Merged {b}"), |r| r.merge(&b));
            }
            GitConfirm::Rebase(b) => {
                self.git_do(&format!("Rebased onto {b}"), |r| r.rebase(&b));
            }
            GitConfirm::StashDrop(i) => {
                self.git_do("Dropped stash", |r| r.stash_drop(i).map(|_| String::new()));
            }
            GitConfirm::Abort => {
                self.git_do("Aborted", |r| r.abort().map(|_| String::new()));
            }
            GitConfirm::Init => match Repo::init(&self.root) {
                Ok(r) => {
                    self.git.repo = Some(r);
                    self.msg("Initialised an empty Git repository");
                    self.open_git();
                }
                Err(e) => self.err(format!("git init: {e}")),
            },
        }
    }

    // ------------------------------------------------------------------
    // Ex commands
    // ------------------------------------------------------------------

    pub fn git_command(&mut self, name: &str, args: &str, bang: bool) {
        if self.repo().is_none() && name != "git" {
            self.err("Not a Git repository (use :git to initialise one)");
            return;
        }
        match name {
            "git" => {
                if args.is_empty() {
                    self.open_git();
                } else {
                    self.git_subcommand(args);
                }
            }
            "commit" => {
                if !args.is_empty() {
                    self.git.summary.set(args);
                }
                self.git.amend = bang;
                if self.git.summary.is_empty() && !bang {
                    self.open_git();
                    self.git.tab = GitTab::Changes;
                    self.git.focus = GitFocus::Summary;
                } else {
                    self.git_refresh();
                    self.git_commit();
                }
            }
            "push" => self.git_push(bang),
            "pull" => self.git_pull(bang),
            "fetch" => self.git_fetch(),
            "branch" => {
                if args.is_empty() {
                    self.git_branch_picker();
                } else if bang {
                    let b = args.to_string();
                    self.git_do(&format!("Deleted {b}"), |r| r.delete_branch(&b, true).map(|_| String::new()));
                } else {
                    let exists =
                        self.repo().and_then(|r| r.branches().ok()).is_some_and(|bs| bs.iter().any(|b| b.name == args));
                    if exists {
                        self.git_checkout(args);
                    } else {
                        let b = args.to_string();
                        self.git_do(&format!("Created branch {b}"), |r| {
                            r.create_branch(&b, None, true).map(|_| String::new())
                        });
                    }
                }
            }
            "stash" => {
                let msg = (!args.is_empty()).then(|| args.to_string());
                self.git_do("Stashed changes", |r| r.stash_push(msg.as_deref(), bang).map(|_| String::new()));
            }
            "blame" => self.git_blame(),
            "conflict" => self.resolve_conflict_at_cursor(args),
            "pr" => {
                if args == "create" || args == "new" {
                    self.git_prompt_create_pr();
                } else {
                    self.open_git();
                    self.git.tab = GitTab::PullRequests;
                    self.git_load_tab();
                }
            }
            _ => {}
        }
    }

    fn git_subcommand(&mut self, args: &str) {
        let mut it = args.split_whitespace();
        let sub = it.next().unwrap_or("");
        let rest: Vec<String> = it.map(String::from).collect();
        let arg = rest.first().cloned().unwrap_or_default();
        match sub {
            "status" | "s" => self.open_git(),
            "log" | "history" => {
                self.open_git();
                self.git.tab = GitTab::History;
                self.git_load_tab();
            }
            "stage" | "add" => {
                let p = self.current_rel_path();
                if let Some(p) = p {
                    self.git_do(&format!("Staged {}", p.display()), |r| r.stage(std::slice::from_ref(&p)).map(|_| String::new()));
                }
            }
            "unstage" | "reset" if rest.is_empty() => {
                let p = self.current_rel_path();
                if let Some(p) = p {
                    self.git_do(&format!("Unstaged {}", p.display()), |r| r.unstage(std::slice::from_ref(&p)).map(|_| String::new()));
                }
            }
            "checkout" | "switch" if !arg.is_empty() => self.git_checkout(&arg),
            "merge" if !arg.is_empty() => {
                self.git_do(&format!("Merged {arg}"), |r| r.merge(&arg));
            }
            "rebase" if !arg.is_empty() => {
                self.git_do(&format!("Rebased onto {arg}"), |r| r.rebase(&arg));
            }
            "cherry-pick" if !arg.is_empty() => {
                self.git_do("Cherry-picked", |r| r.cherry_pick(&arg));
            }
            "revert" if !arg.is_empty() => {
                self.git_do("Reverted", |r| r.revert(&arg));
            }
            "abort" => self.git_confirm_abort(),
            "continue" => {
                self.git_do("Continued", |r| r.continue_op());
            }
            "remote" => {
                self.overlay = Overlay::Prompt(Prompt {
                    title: "Add remote: <name> <url>".into(),
                    input: LineInput::with("origin "),
                    action: PromptAction::Git(GitPrompt::AddRemote),
                });
            }
            "init" => self.git_confirm(GitConfirm::Init),
            _ => self.err(format!(
                "Unknown :git {sub} (status, log, stage, unstage, checkout, merge, rebase, cherry-pick, revert, abort, continue, remote, init)"
            )),
        }
    }

    fn current_rel_path(&mut self) -> Option<PathBuf> {
        let root = self.root_of_repo();
        let p = self.editor.doc().and_then(|d| d.path().map(Path::to_path_buf));
        match p.as_ref().and_then(|p| p.strip_prefix(&root).ok()) {
            Some(r) => Some(r.to_path_buf()),
            None => {
                self.err("The current file is not inside the repository");
                None
            }
        }
    }

    fn git_blame(&mut self) {
        let Some(rel) = self.current_rel_path() else { return };
        let Some(repo) = self.repo() else { return };
        let Some(doc) = self.editor.doc() else { return };
        let text = doc.text();
        let lang = doc.language.clone();
        match repo.blame(&rel) {
            Ok(lines) => {
                let width = lines.iter().map(|(_, a, _)| a.chars().count()).max().unwrap_or(4).min(18);
                let mut out = String::new();
                for (i, src) in text.lines().enumerate() {
                    let (h, a, t) = lines.get(i).cloned().unwrap_or_default();
                    let a: String = a.chars().take(width).collect();
                    out.push_str(&format!("{h:<8} {a:<width$} {:>8} │ {src}\n", ago(t)));
                }
                let name = format!("[Blame] {}", rel.display());
                let _ = lang;
                self.open_scratch(&name, &out, None);
            }
            Err(e) => self.err(format!("blame: {e}")),
        }
    }

    /// `:conflict ours|theirs|both|base` on the conflict under the cursor.
    pub fn resolve_conflict_at_cursor(&mut self, how: &str) {
        let how = match how {
            "ours" | "o" | "current" => Resolution::Ours,
            "theirs" | "t" | "incoming" => Resolution::Theirs,
            "both" | "b" => Resolution::Both,
            "base" => Resolution::Base,
            _ => {
                self.err("Usage: :conflict ours|theirs|both|base");
                return;
            }
        };
        let Some(line) = self
            .editor
            .view()
            .zip(self.editor.doc())
            .map(|(v, d)| d.rope().char_to_line(v.sel.primary().head.min(d.len_chars())))
        else {
            return;
        };
        let Some(doc) = self.editor.doc() else { return };
        let id = doc.id;
        let text = doc.text();
        let conflicts = ez_git::parse_conflicts(&text);
        let Some(c) = conflicts
            .iter()
            .find(|c| c.start <= line && line <= c.end)
            .or_else(|| conflicts.iter().find(|c| c.start >= line))
        else {
            self.err("No merge conflict at or after the cursor");
            return;
        };
        if how == Resolution::Base && c.base_marker.is_none() {
            self.err("This conflict has no base section (enable merge.conflictStyle=diff3)");
            return;
        }
        let new = ez_git::resolve_conflict(&text, c, how);
        self.apply_transaction(id, Transaction::single(minimal_change(&text, &new)));
        let left = conflicts.len() - 1;
        if left == 0 {
            self.msg("All conflicts resolved: save and stage the file (:git stage)");
        } else {
            self.msg(format!("{left} conflict(s) left"));
        }
    }

    // ------------------------------------------------------------------
    // Gutter signs and background refresh
    // ------------------------------------------------------------------

    pub fn git_after_events(&mut self) {
        let Some(repo) = self.git.repo.clone() else { return };
        // Refresh the status in the background now and then.
        let idle = self.last_input.elapsed() > Duration::from_millis(800);
        let interval = if self.git.open { Duration::from_secs(2) } else { Duration::from_secs(5) };
        if idle && !self.git.refreshing && self.git.last_refresh.elapsed() > interval {
            self.git.refreshing = true;
            self.git.last_refresh = Instant::now();
            let r = repo.clone();
            self.events.spawn(
                move || r.status(),
                |app, res| {
                    app.git.refreshing = false;
                    if let Ok(st) = res {
                        let changed = app.git.status.as_ref().map(|s| (s.head.clone(), s.entries.len()))
                            != Some((st.head.clone(), st.entries.len()));
                        if app.git.status.as_ref().map(|s| &s.head) != Some(&st.head) {
                            app.git_invalidate_bases();
                        }
                        app.git.status = Some(st);
                        if changed && app.git.open {
                            let n = app.git.list_len();
                            if app.git.sel() >= n {
                                app.git.set_sel(n.saturating_sub(1));
                            }
                            app.git_skip_header(-1);
                        }
                    }
                },
            );
        }
        self.git_update_gutters(&repo);
    }

    pub fn git_wants_wakeup(&self) -> bool {
        self.git.gutter_pending
    }

    /// Recompute signs for visible documents whose text changed.
    fn git_update_gutters(&mut self, repo: &Repo) {
        let idle = self.last_input.elapsed() > Duration::from_millis(150);
        let visible: Vec<DocId> = self.editor.panes.values().filter_map(|p| p.view().map(|v| v.doc)).collect();
        let root = repo.root().to_path_buf();
        let mut pending = false;
        for id in visible {
            let Some(doc) = self.editor.docs.get(&id) else { continue };
            let Some(path) = doc.path() else { continue };
            let Ok(rel) = path.strip_prefix(&root) else { continue };
            let cache = self.git.gutter.entry(id).or_insert(GutterCache {
                base: None,
                version: u64::MAX,
                signs: Vec::new(),
                conflicts: Vec::new(),
            });
            if cache.version == doc.version() {
                continue;
            }
            if !idle && doc.len_chars() > 200_000 {
                pending = true;
                continue;
            }
            if cache.base.is_none() {
                cache.base = Some(repo.file_at("HEAD", rel).ok().flatten());
            }
            let current = doc.text();
            cache.signs = match cache.base.as_ref().unwrap() {
                Some(base) => ez_git::gutter_diff(base, &current),
                // Untracked or new: every line is added (unless git ignores it).
                None => {
                    let tracked_or_new =
                        self.git.status.as_ref().is_some_and(|s| {
                            s.entries.iter().any(|e| e.path == rel && e.worktree != FileState::Ignored)
                        });
                    if tracked_or_new {
                        (0..text::line_count(doc.rope())).map(|l| (l, GutterChange::Added)).collect()
                    } else {
                        Vec::new()
                    }
                }
            };
            cache.conflicts = if current.contains("<<<<<<<") { ez_git::parse_conflicts(&current) } else { Vec::new() };
            cache.version = doc.version();
        }
        self.git.gutter_pending = pending;
    }

    /// `]c` / `[c`: next/previous block of changed lines.
    pub fn jump_hunk(&mut self, forward: bool) {
        let Some(id) = self.editor.view().map(|v| v.doc) else { return };
        let Some(cur) = self
            .editor
            .view()
            .zip(self.editor.doc())
            .map(|(v, d)| d.rope().char_to_line(v.sel.primary().head.min(d.len_chars())))
        else {
            return;
        };
        let Some(cache) = self.git.gutter.get(&id) else {
            self.msg("No changes");
            return;
        };
        // Starts of contiguous runs of signs.
        let mut starts = Vec::new();
        let mut prev: Option<usize> = None;
        for (l, _) in &cache.signs {
            if prev.is_none_or(|p| *l != p + 1) {
                starts.push(*l);
            }
            prev = Some(*l);
        }
        if starts.is_empty() {
            self.msg("No changes");
            return;
        }
        let target = if forward {
            starts.iter().find(|l| **l > cur).or(starts.first())
        } else {
            starts.iter().rev().find(|l| **l < cur).or(starts.last())
        };
        if let Some(&l) = target {
            let Some(doc) = self.editor.doc() else { return };
            let p = text::first_non_blank(doc.rope(), l.min(text::line_count(doc.rope()).saturating_sub(1)));
            if let Some(v) = self.editor.view_mut() {
                v.sel = Selection::point(p);
            }
            self.ensure_visible();
        }
    }

    // ------------------------------------------------------------------
    // Mouse
    // ------------------------------------------------------------------

    pub fn git_click(&mut self, h: GitHit, x: u16, y: u16) {
        self.blur();
        self.focus = Focus::Editor;
        match h {
            GitHit::Tab(t) => {
                self.git.tab = t;
                self.git.focus = GitFocus::List;
                self.git_load_tab();
            }
            GitHit::Row(i) => {
                let double = self.git.sel() == i && self.git.focus == GitFocus::List;
                self.git.focus = GitFocus::List;
                self.git.set_sel(i);
                self.git_skip_header(1);
                self.git_load_diff();
                if double {
                    match self.git.tab {
                        GitTab::Changes => self.git_changes_key(Key::char('o'), i),
                        GitTab::Branches => self.git_branches_key(Key::plain(KeyCode::Enter), i),
                        _ => {
                            self.git.focus = GitFocus::Diff;
                            true
                        }
                    };
                }
            }
            GitHit::Check(i) => self.git_toggle_entry(i),
            GitHit::CheckHeader(staged) => {
                if staged {
                    self.git_do("Unstaged all changes", |r| r.unstage_all().map(|_| String::new()));
                } else {
                    self.git_do("Staged all changes", |r| r.stage_all().map(|_| String::new()));
                }
                self.git_skip_header(1);
                self.git_load_diff();
            }
            GitHit::DiscardEntry(i) => {
                self.git.focus = GitFocus::List;
                self.git.set_sel(i);
                self.git_load_diff();
                self.git_discard_entry(i);
            }
            GitHit::FileDiscard(fi) => self.git_discard_file(fi),
            GitHit::DiffRow(i) => {
                self.git.focus = GitFocus::Diff;
                self.git.diff_cursor = i;
            }
            GitHit::HunkStage(i) => {
                self.git.diff_cursor = i;
                self.git.diff_anchor = None;
                self.git_hunk_op(false);
            }
            GitHit::HunkDiscard(i) => {
                self.git.diff_cursor = i;
                self.git.diff_anchor = None;
                self.git_hunk_op(true);
            }
            GitHit::Summary => self.git.focus = GitFocus::Summary,
            GitHit::Description => self.git.focus = GitFocus::Description,
            GitHit::Commit => self.git_commit(),
            GitHit::Amend => self.git_toggle_amend(),
            GitHit::Fetch => self.git_fetch(),
            GitHit::Pull => self.git_pull(false),
            GitHit::Push => self.git_push(false),
            GitHit::Branch => self.git_branch_picker(),
            GitHit::Abort => self.git_confirm_abort(),
            GitHit::Continue => {
                self.git_do("Continued", |r| r.continue_op());
            }
            GitHit::Close => self.close_git(),
            GitHit::List => self.git.focus = GitFocus::List,
            GitHit::Diff => self.git.focus = GitFocus::Diff,
        }
        let _ = (x, y);
    }

    pub fn git_context_menu_items(&mut self, h: GitHit) -> Vec<(String, String, crate::ui::MenuAction)> {
        if !self.git.open || self.git.tab != GitTab::Changes {
            return Vec::new();
        }
        let row = match h {
            GitHit::Row(i) | GitHit::Check(i) | GitHit::DiscardEntry(i) => i,
            _ => return Vec::new(),
        };
        let rows = self.git.change_rows();
        let Some(ChangeRow::Entry { idx, staged }) = rows.get(row).cloned() else {
            return Vec::new();
        };
        let Some(e) = self.git.status.as_ref().map(|s| s.entries[idx].clone()) else {
            return Vec::new();
        };
        self.git.focus = GitFocus::List;
        self.git.set_sel(row);
        self.git_load_diff();
        let mut items = Vec::new();
        if !e.is_conflicted() {
            items.push((
                if staged { "Unstage file".into() } else { "Stage file".into() },
                "Space".into(),
                crate::ui::MenuAction::Git(GitMenuAction::ToggleEntry(row)),
            ));
            if !staged {
                let label = if e.worktree == FileState::Untracked {
                    "Delete untracked file...".into()
                } else {
                    "Discard changes...".into()
                };
                items.push((label, "d".into(), crate::ui::MenuAction::Git(GitMenuAction::DiscardEntry(row))));
            }
        }
        items.push(("Open file".into(), "o".into(), crate::ui::MenuAction::Git(GitMenuAction::OpenEntry(row))));
        items.push(("Stage all".into(), "S".into(), crate::ui::MenuAction::Git(GitMenuAction::StageAll)));
        items.push(("Unstage all".into(), "U".into(), crate::ui::MenuAction::Git(GitMenuAction::UnstageAll)));
        items
    }

    pub fn git_menu_action(&mut self, action: GitMenuAction) {
        match action {
            GitMenuAction::ToggleEntry(i) => self.git_toggle_entry(i),
            GitMenuAction::DiscardEntry(i) => self.git_discard_entry(i),
            GitMenuAction::OpenEntry(i) => {
                self.git_changes_key(Key::char('o'), i);
            }
            GitMenuAction::StageAll => {
                self.git_do("Staged all changes", |r| r.stage_all().map(|_| String::new()));
            }
            GitMenuAction::UnstageAll => {
                self.git_do("Unstaged all changes", |r| r.unstage_all().map(|_| String::new()));
            }
        }
    }

    pub fn git_scroll(&mut self, h: GitHit, down: bool) {
        let n = 3;
        match h {
            GitHit::DiffRow(_) | GitHit::Diff | GitHit::HunkStage(_) | GitHit::HunkDiscard(_) => {
                let max = self.git.diff_rows().len().saturating_sub(self.git.diff_h);
                let s = &mut self.git.diff_scroll;
                *s = if down { (*s + n).min(max) } else { s.saturating_sub(n) };
                let (lo, hi) = (*s, *s + self.git.diff_h.saturating_sub(1));
                self.git.diff_cursor = self.git.diff_cursor.clamp(lo, hi.max(lo));
            }
            _ => {
                let i = self.git.tab.index();
                let max = self.git.list_len().saturating_sub(self.git.list_h);
                let s = &mut self.git.scrolls[i];
                *s = if down { (*s + n).min(max) } else { s.saturating_sub(n) };
            }
        }
    }
}

// ----------------------------------------------------------------------
// Drawing
// ----------------------------------------------------------------------

pub fn draw_git(f: &mut Frame, app: &mut App, area: Rect) {
    let t = app.theme.clone();
    fill(f.buffer_mut(), area, Style::default().bg(t.bg));
    if area.height < 6 || area.width < 40 {
        return;
    }
    // Row 0: repository bar.
    let bar = Rect { height: 1, ..area };
    draw_repo_bar(f, app, bar);
    // Row 1: tabs.
    let tabs = Rect { y: area.y + 1, height: 1, ..area };
    draw_git_tabs(f, app, tabs);
    let body = Rect { y: area.y + 2, height: area.height - 2, ..area };
    let left_w = (body.width * 2 / 5).clamp(30.min(body.width), 70);
    let left = Rect { width: left_w, ..body };
    let right = Rect { x: body.x + left_w + 1, width: body.width.saturating_sub(left_w + 1), ..body };
    let sep = Style::default().fg(t.border).bg(t.bg);
    for y in body.y..body.y + body.height {
        put_str(f.buffer_mut(), body.x + left_w, y, "│", 1, sep);
    }
    let commit_h: u16 = if app.git.tab == GitTab::Changes { 5 } else { 0 };
    let list = Rect { height: left.height.saturating_sub(commit_h), ..left };
    app.hits.push(list, Hit::Git(GitHit::List));
    match app.git.tab {
        GitTab::Changes => draw_changes(f, app, list),
        GitTab::History => draw_history(f, app, list),
        GitTab::Branches => draw_branches(f, app, list),
        GitTab::Stashes => draw_stashes(f, app, list),
        GitTab::PullRequests => draw_prs(f, app, list),
    }
    if commit_h > 0 {
        draw_commit_box(f, app, Rect { y: left.y + list.height, height: commit_h, ..left });
    }
    app.hits.push(right, Hit::Git(GitHit::Diff));
    draw_diff(f, app, right);
}

fn draw_repo_bar(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let st = Style::default().bg(t.status_bg).fg(t.fg);
    fill(f.buffer_mut(), r, st);
    let name = app
        .git
        .repo
        .as_ref()
        .and_then(|r| r.root().file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut x =
        put_str(f.buffer_mut(), r.x + 1, r.y, &format!("\u{e702} {name}"), r.width, st.add_modifier(Modifier::BOLD));
    let status = app.git.status.clone().unwrap_or_default();
    let branch = status.branch.clone().unwrap_or_else(|| {
        format!("detached at {}", status.head.as_deref().map(|h| &h[..h.len().min(7)]).unwrap_or("?"))
    });
    x += 2;
    let bx = x;
    x = put_str(
        f.buffer_mut(),
        x,
        r.y,
        &format!(" \u{e725} {branch} ▾ "),
        r.width.saturating_sub(x - r.x),
        Style::default().bg(t.border).fg(t.fg),
    );
    app.hits.push(Rect { x: bx, y: r.y, width: x - bx, height: 1 }, Hit::Git(GitHit::Branch));
    x += 1;
    let mut buttons: Vec<(String, GitHit)> = vec![(" ⟳ Fetch ".into(), GitHit::Fetch)];
    if status.behind > 0 {
        buttons.push((format!(" ↓ Pull {} ", status.behind), GitHit::Pull));
    } else {
        buttons.push((" ↓ Pull ".into(), GitHit::Pull));
    }
    if status.upstream.is_none() && status.branch.is_some() {
        buttons.push((" ↑ Publish ".into(), GitHit::Push));
    } else {
        buttons.push((
            if status.ahead > 0 { format!(" ↑ Push {} ", status.ahead) } else { " ↑ Push ".into() },
            GitHit::Push,
        ));
    }
    for (label, hit) in buttons {
        let start = x;
        let hl = (hit == GitHit::Push && status.ahead > 0) || (hit == GitHit::Pull && status.behind > 0);
        let style = if hl { Style::default().bg(t.accent).fg(t.bg) } else { Style::default().bg(t.border).fg(t.fg) };
        x = put_str(f.buffer_mut(), x, r.y, &label, (r.x + r.width).saturating_sub(x), style);
        app.hits.push(Rect { x: start, y: r.y, width: x - start, height: 1 }, Hit::Git(hit));
        x += 1;
    }
    if status.state != RepoState::Normal {
        let what = format!(" {:?} in progress ", status.state).to_uppercase();
        x = put_str(
            f.buffer_mut(),
            x + 1,
            r.y,
            &what,
            (r.x + r.width).saturating_sub(x + 1),
            Style::default().bg(t.warning).fg(t.bg).add_modifier(Modifier::BOLD),
        );
        for (label, hit) in [(" Abort ", GitHit::Abort), (" Continue ", GitHit::Continue)] {
            let start = x + 1;
            x = put_str(
                f.buffer_mut(),
                start,
                r.y,
                label,
                (r.x + r.width).saturating_sub(start),
                Style::default().bg(t.border).fg(t.fg),
            );
            app.hits.push(Rect { x: start, y: r.y, width: x - start, height: 1 }, Hit::Git(hit));
        }
    }
    let right = match &app.git.busy {
        Some(b) => format!(" {b} "),
        None => " ? keys · Esc close ".into(),
    };
    let w = right.chars().count() as u16 + 3;
    if x + w < r.x + r.width {
        put_str(
            f.buffer_mut(),
            r.x + r.width - w,
            r.y,
            &right,
            w,
            st.fg(if app.git.busy.is_some() { t.warning } else { t.dim }),
        );
        put_str(f.buffer_mut(), r.x + r.width - 3, r.y, " × ", 3, st.fg(t.dim));
        app.hits.push(Rect { x: r.x + r.width - 3, y: r.y, width: 3, height: 1 }, Hit::Git(GitHit::Close));
    }
}

fn draw_git_tabs(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let base = Style::default().bg(t.tab_inactive_bg).fg(t.dim);
    fill(f.buffer_mut(), r, base);
    let mut x = r.x + 1;
    let n_changes = app.git.status.as_ref().map(|s| s.entries.len()).unwrap_or(0);
    for (i, tab) in GitTab::ALL.iter().enumerate() {
        let label = if *tab == GitTab::Changes && n_changes > 0 {
            format!(" {} {} {n_changes} ", i + 1, tab.label())
        } else {
            format!(" {} {} ", i + 1, tab.label())
        };
        let active = *tab == app.git.tab;
        let style = if active {
            Style::default().bg(t.tab_active_bg).fg(t.fg).add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            base
        };
        let start = x;
        x = put_str(f.buffer_mut(), x, r.y, &label, (r.x + r.width).saturating_sub(x), style);
        app.hits.push(Rect { x: start, y: r.y, width: x - start, height: 1 }, Hit::Git(GitHit::Tab(*tab)));
        x += 1;
    }
}

/// Selection/scroll bookkeeping shared by the lists. Returns (sel, scroll).
fn list_window(app: &mut App, h: usize) -> (usize, usize) {
    let n = app.git.list_len();
    let i = app.git.tab.index();
    let sel = app.git.sels[i].min(n.saturating_sub(1));
    let sc = &mut app.git.scrolls[i];
    if sel < *sc {
        *sc = sel;
    } else if h > 0 && sel >= *sc + h {
        *sc = sel + 1 - h;
    }
    *sc = (*sc).min(n.saturating_sub(h.min(n)));
    app.git.list_h = h;
    (sel, *sc)
}

fn row_style(app: &App, is_sel: bool) -> Style {
    let t = &app.theme;
    let focused = app.git.focus == GitFocus::List && app.focus == Focus::Editor;
    let bg = if is_sel && focused {
        t.popup_sel
    } else if is_sel {
        t.cursorline
    } else {
        t.bg
    };
    Style::default().bg(bg).fg(t.fg)
}

/// Greedy word wrap to `width` chars; words longer than a line are split.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        while word.len() > width {
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            out.push(word.drain(..width).collect());
        }
        let word: String = word.into_iter().collect();
        let len = line.chars().count();
        if len > 0 && len + 1 + word.chars().count() > width {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

fn empty_note(f: &mut Frame, app: &App, r: Rect, msg: &str) {
    put_str(
        f.buffer_mut(),
        r.x + 2,
        r.y + 1,
        msg,
        r.width.saturating_sub(3),
        Style::default().fg(app.theme.dim).bg(app.theme.bg),
    );
}

fn draw_changes(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let rows = app.git.change_rows();
    if rows.is_empty() {
        empty_note(f, app, r, "No local changes. Edit files and they appear here.");
        return;
    }
    let (sel, scroll) = list_window(app, r.height as usize);
    let st = app.git.status.clone().unwrap_or_default();
    for (i, row) in rows.iter().enumerate().skip(scroll).take(r.height as usize) {
        let y = r.y + (i - scroll) as u16;
        let style = row_style(app, i == sel);
        let rect = Rect { x: r.x, y, width: r.width, height: 1 };
        fill(f.buffer_mut(), rect, style);
        match row {
            ChangeRow::Header { title, staged } => {
                let title_x = match staged {
                    Some(s) => {
                        let (chk, fg) = if *s { (" ☑ ", t.git_added) } else { (" ☐ ", t.fg) };
                        put_str(f.buffer_mut(), r.x, y, chk, 3, Style::default().bg(t.bg).fg(fg));
                        app.hits.push(rect, Hit::Git(GitHit::CheckHeader(*s)));
                        r.x + 3
                    }
                    None => r.x + 1,
                };
                put_str(
                    f.buffer_mut(),
                    title_x,
                    y,
                    title,
                    (r.x + r.width).saturating_sub(title_x),
                    Style::default().bg(t.bg).fg(t.dim).add_modifier(Modifier::BOLD),
                );
            }
            ChangeRow::Entry { idx, staged } => {
                app.hits.push(rect, Hit::Git(GitHit::Row(i)));
                let e = &st.entries[*idx];
                let check = if e.is_conflicted() {
                    " ! "
                } else if *staged {
                    " ☑ "
                } else {
                    " ☐ "
                };
                let check_style = style.fg(if *staged { t.git_added } else { t.fg });
                put_str(f.buffer_mut(), r.x, y, check, 3, check_style);
                app.hits.push(Rect { x: r.x, y, width: 3, height: 1 }, Hit::Git(GitHit::Check(i)));
                let state = if *staged { e.index } else { e.worktree };
                let state = if e.is_conflicted() { FileState::Conflicted } else { state };
                let color = match state {
                    FileState::Added | FileState::Untracked => t.git_added,
                    FileState::Deleted => t.git_deleted,
                    FileState::Conflicted => t.warning,
                    _ => t.git_modified,
                };
                let can_discard = !*staged && !e.is_conflicted() && r.width >= 10;
                let right_pad = if can_discard { 6 } else { 3 };
                let name = e.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let dir = e.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                let mut x = put_str(f.buffer_mut(), r.x + 3, y, &name, r.width.saturating_sub(3 + right_pad), style);
                if let Some(o) = &e.orig_path {
                    x = put_str(
                        f.buffer_mut(),
                        x,
                        y,
                        &format!(" ← {}", o.display()),
                        (r.x + r.width).saturating_sub(x + right_pad),
                        style.fg(t.dim),
                    );
                }
                if !dir.is_empty() && x + 1 + right_pad < r.x + r.width {
                    put_str(
                        f.buffer_mut(),
                        x + 1,
                        y,
                        &dir,
                        (r.x + r.width).saturating_sub(x + 1 + right_pad),
                        style.fg(t.dim),
                    );
                }
                if can_discard {
                    let dx = r.x + r.width - 4;
                    put_str(f.buffer_mut(), dx, y, "✕", 1, style.fg(t.git_deleted));
                    app.hits.push(
                        Rect { x: dx.saturating_sub(1), y, width: 2, height: 1 },
                        Hit::Git(GitHit::DiscardEntry(i)),
                    );
                }
                put_str(
                    f.buffer_mut(),
                    r.x + r.width - 2,
                    y,
                    state_letter(state),
                    1,
                    style.fg(color).add_modifier(Modifier::BOLD),
                );
            }
        }
    }
}

fn draw_history(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    if app.git.history.is_empty() {
        empty_note(f, app, r, "No commits yet.");
        return;
    }
    let (sel, scroll) = list_window(app, r.height as usize);
    let colors = [t.accent, t.git_added, t.warning, t.mode_visual, t.info, t.git_deleted];
    for (i, row) in app.git.history.clone().iter().enumerate().skip(scroll).take(r.height as usize) {
        let y = r.y + (i - scroll) as u16;
        let style = row_style(app, i == sel);
        let rect = Rect { x: r.x, y, width: r.width, height: 1 };
        fill(f.buffer_mut(), rect, style);
        app.hits.push(rect, Hit::Git(GitHit::Row(i)));
        // Graph, one colour per column.
        let mut x = r.x + 1;
        for (ci, ch) in row.graph.chars().enumerate() {
            if x >= r.x + r.width {
                break;
            }
            let c = match ch {
                '*' => "●".to_string(),
                o => o.to_string(),
            };
            put_str(f.buffer_mut(), x, y, &c, 1, style.fg(colors[(ci / 2) % colors.len()]));
            x += 1;
        }
        if let Some(c) = &row.commit {
            x = put_str(f.buffer_mut(), x + 1, y, &c.short, (r.x + r.width).saturating_sub(x + 1), style.fg(t.dim));
            for rf in &c.refs {
                let label = format!(" {} ", rf.replace("HEAD -> ", "▶ "));
                let col = if rf.starts_with("tag:") {
                    t.warning
                } else if rf.contains('/') {
                    t.git_deleted
                } else {
                    t.git_added
                };
                x = put_str(
                    f.buffer_mut(),
                    x + 1,
                    y,
                    &label,
                    (r.x + r.width).saturating_sub(x + 1),
                    Style::default().bg(t.border).fg(col),
                );
            }
            x = put_str(f.buffer_mut(), x + 1, y, &c.subject, (r.x + r.width).saturating_sub(x + 1), style);
            let tail = format!(" {} · {} ", c.author, ago(c.time));
            let tw = tail.chars().count() as u16;
            if x + tw + 1 < r.x + r.width {
                put_str(f.buffer_mut(), r.x + r.width - tw, y, &tail, tw, style.fg(t.dim));
            }
        }
    }
}

fn draw_branches(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    if app.git.branches.is_empty() {
        empty_note(f, app, r, "No branches yet (n creates one).");
        return;
    }
    let (sel, scroll) = list_window(app, r.height as usize);
    for (i, b) in app.git.branches.clone().iter().enumerate().skip(scroll).take(r.height as usize) {
        let y = r.y + (i - scroll) as u16;
        let style = row_style(app, i == sel);
        let rect = Rect { x: r.x, y, width: r.width, height: 1 };
        fill(f.buffer_mut(), rect, style);
        app.hits.push(rect, Hit::Git(GitHit::Row(i)));
        let mark = if b.is_current {
            "● "
        } else if b.is_remote {
            "☁ "
        } else {
            "  "
        };
        let mut x = put_str(f.buffer_mut(), r.x + 1, y, mark, 2, style.fg(t.git_added));
        let name_style = if b.is_current { style.add_modifier(Modifier::BOLD) } else { style };
        x = put_str(f.buffer_mut(), x, y, &b.name, r.width.saturating_sub(x - r.x), name_style);
        let track = match (b.ahead, b.behind) {
            (0, 0) => String::new(),
            (a, 0) => format!(" ↑{a}"),
            (0, bh) => format!(" ↓{bh}"),
            (a, bh) => format!(" ↑{a} ↓{bh}"),
        };
        x = put_str(f.buffer_mut(), x, y, &track, (r.x + r.width).saturating_sub(x), style.fg(t.warning));
        let tail = format!(" {} ", ago(b.last_commit_time));
        let tw = tail.chars().count() as u16;
        if x + tw + 2 < r.x + r.width {
            put_str(f.buffer_mut(), r.x + r.width - tw, y, &tail, tw, style.fg(t.dim));
        }
    }
}

fn draw_stashes(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    if app.git.stashes.is_empty() {
        empty_note(f, app, r, "No stashes. Press z to stash your changes.");
        return;
    }
    let (sel, scroll) = list_window(app, r.height as usize);
    for (i, s) in app.git.stashes.clone().iter().enumerate().skip(scroll).take(r.height as usize) {
        let y = r.y + (i - scroll) as u16;
        let style = row_style(app, i == sel);
        let rect = Rect { x: r.x, y, width: r.width, height: 1 };
        fill(f.buffer_mut(), rect, style);
        app.hits.push(rect, Hit::Git(GitHit::Row(i)));
        let x = put_str(f.buffer_mut(), r.x + 1, y, &s.name, r.width, style.fg(t.dim));
        put_str(
            f.buffer_mut(),
            x + 1,
            y,
            &format!("{} · {}", s.message, ago(s.time)),
            (r.x + r.width).saturating_sub(x + 1),
            style,
        );
    }
}

fn draw_prs(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let prs = match &app.git.prs {
        None => {
            empty_note(f, app, r, "Loading pull requests…");
            return;
        }
        Some(Err(e)) => {
            let width = (r.width as usize).saturating_sub(3).max(10);
            let lines: Vec<String> = e
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .flat_map(|l| wrap_words(l, width))
                .take((r.height as usize).saturating_sub(3))
                .collect();
            for (i, l) in lines.iter().enumerate() {
                empty_note(f, app, Rect { y: r.y + i as u16, ..r }, l);
            }
            empty_note(f, app, Rect { y: r.y + lines.len() as u16 + 1, ..r }, "R retries");
            return;
        }
        Some(Ok(v)) => v.clone(),
    };
    if prs.is_empty() {
        empty_note(f, app, r, "No open pull requests. n creates one.");
        return;
    }
    let (sel, scroll) = list_window(app, r.height as usize);
    for (i, pr) in prs.iter().enumerate().skip(scroll).take(r.height as usize) {
        let y = r.y + (i - scroll) as u16;
        let style = row_style(app, i == sel);
        let rect = Rect { x: r.x, y, width: r.width, height: 1 };
        fill(f.buffer_mut(), rect, style);
        app.hits.push(rect, Hit::Git(GitHit::Row(i)));
        let mut x = put_str(f.buffer_mut(), r.x + 1, y, &format!("#{}", pr.number), r.width, style.fg(t.git_added));
        if pr.is_draft {
            x = put_str(f.buffer_mut(), x + 1, y, "draft", 5, style.fg(t.dim));
        }
        x = put_str(f.buffer_mut(), x + 1, y, &pr.title, (r.x + r.width).saturating_sub(x + 1), style);
        let mut tail = format!(" {} ", pr.author);
        if let Some(c) = &pr.checks {
            tail = format!(" {c} ·{tail}");
        }
        if let Some(d) = &pr.review_decision {
            tail = format!(" {} ·{tail}", d.to_lowercase().replace('_', " "));
        }
        let tw = tail.chars().count() as u16;
        if x + tw + 2 < r.x + r.width {
            put_str(f.buffer_mut(), r.x + r.width - tw, y, &tail, tw, style.fg(t.dim));
        }
    }
}

fn draw_commit_box(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    fill(f.buffer_mut(), r, Style::default().bg(t.panel_bg));
    put_str(
        f.buffer_mut(),
        r.x,
        r.y,
        &"─".repeat(r.width as usize),
        r.width,
        Style::default().fg(t.border).bg(t.panel_bg),
    );
    let inputs = [
        (GitFocus::Summary, "Summary (required)", GitHit::Summary),
        (GitFocus::Description, "Description", GitHit::Description),
    ];
    for (i, (focus, placeholder, hit)) in inputs.into_iter().enumerate() {
        let y = r.y + 1 + i as u16;
        let row = Rect { x: r.x + 1, y, width: r.width.saturating_sub(2), height: 1 };
        let active = app.git.focus == focus && app.focus == Focus::Editor && app.overlay.is_none();
        let bg = if active { t.popup_sel } else { t.popup_bg };
        fill(f.buffer_mut(), row, Style::default().bg(bg));
        app.hits.push(row, Hit::Git(hit));
        let input = if focus == GitFocus::Summary { &app.git.summary } else { &app.git.description };
        let w = row.width.saturating_sub(2);
        if input.is_empty() {
            put_str(f.buffer_mut(), row.x + 1, y, placeholder, w, Style::default().bg(bg).fg(t.dim));
        } else {
            let skip = input.cursor.saturating_sub(w.saturating_sub(1) as usize);
            let shown: String = input.text.chars().skip(skip).collect();
            put_str(f.buffer_mut(), row.x + 1, y, &shown, w, Style::default().bg(bg).fg(t.fg));
        }
        if active {
            let skip = input.cursor.saturating_sub(w.saturating_sub(1) as usize);
            f.set_cursor_position(Position { x: row.x + 1 + (input.cursor - skip) as u16, y });
        }
    }
    let y = r.y + 3;
    let branch = app.git.status.as_ref().and_then(|s| s.branch.clone()).unwrap_or_else(|| "HEAD".into());
    let staged = app.git.status.as_ref().map(|s| s.entries.iter().filter(|e| e.is_staged()).count()).unwrap_or(0);
    let label = if app.git.amend {
        format!(" Amend last commit on {branch} ")
    } else {
        format!(" Commit {staged} to {branch} ")
    };
    let enabled = staged > 0 || app.git.amend;
    let style = if enabled {
        Style::default().bg(t.accent).fg(t.bg).add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(t.border).fg(t.dim)
    };
    let x = put_str(f.buffer_mut(), r.x + 1, y, &label, r.width.saturating_sub(12), style);
    app.hits.push(Rect { x: r.x + 1, y, width: x - r.x - 1, height: 1 }, Hit::Git(GitHit::Commit));
    let amend = if app.git.amend { "☑ amend" } else { "☐ amend" };
    let ax = x + 2;
    put_str(
        f.buffer_mut(),
        ax,
        y,
        amend,
        (r.x + r.width).saturating_sub(ax),
        Style::default().bg(t.panel_bg).fg(t.dim),
    );
    app.hits.push(Rect { x: ax, y, width: 7, height: 1 }, Hit::Git(GitHit::Amend));
}

fn draw_diff(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let head = Rect { height: 1, ..r };
    fill(f.buffer_mut(), head, Style::default().bg(t.status_bg));
    let (added, removed) = app.git.diff.iter().fold((0, 0), |(a, d), fd| (a + fd.added, d + fd.removed));
    let stats = if added + removed > 0 { format!("  +{added} -{removed}") } else { String::new() };
    let can_discard_file =
        app.git.tab == GitTab::Changes && app.git.diff_editable && !app.git.diff_staged && !app.git.diff.is_empty();
    let btn_label = " Discard file ";
    let btn_reserve = if can_discard_file { btn_label.chars().count() as u16 + 2 } else { 0 };
    let x = put_str(
        f.buffer_mut(),
        r.x + 1,
        r.y,
        &app.git.diff_title,
        r.width.saturating_sub(stats.len() as u16 + btn_reserve + 2),
        Style::default().bg(t.status_bg).fg(t.fg).add_modifier(Modifier::BOLD),
    );
    put_str(
        f.buffer_mut(),
        x,
        r.y,
        &stats,
        (r.x + r.width).saturating_sub(x + btn_reserve),
        Style::default().bg(t.status_bg).fg(t.dim),
    );
    if can_discard_file && r.width > btn_reserve + 4 {
        let bw = btn_label.chars().count() as u16;
        let bx = r.x + r.width - bw - 1;
        put_str(f.buffer_mut(), bx, r.y, btn_label, bw, Style::default().bg(t.border).fg(t.git_deleted));
        app.hits.push(Rect { x: bx, y: r.y, width: bw, height: 1 }, Hit::Git(GitHit::FileDiscard(0)));
    }
    let body = Rect { y: r.y + 1, height: r.height.saturating_sub(1), ..r };
    let rows = app.git.diff_rows();
    let h = body.height as usize;
    app.git.diff_h = h;
    if rows.is_empty() {
        let msg = match app.git.tab {
            GitTab::Branches => "Enter switches to the branch · n new · m merge · e rebase · D delete",
            _ if app.git.diff_title.is_empty() => "Select an item to see its changes.",
            _ => "No textual changes.",
        };
        put_str(
            f.buffer_mut(),
            body.x + 2,
            body.y + 1,
            msg,
            body.width.saturating_sub(3),
            Style::default().fg(t.dim).bg(t.bg),
        );
        return;
    }
    let focused = app.git.focus == GitFocus::Diff && app.focus == Focus::Editor;
    let cur = app.git.diff_cursor.min(rows.len() - 1);
    app.git.diff_cursor = cur;
    let sc = &mut app.git.diff_scroll;
    if cur < *sc {
        *sc = cur;
    } else if h > 0 && cur >= *sc + h {
        *sc = cur + 1 - h;
    }
    let scroll = *sc;
    let sel_range = app.git.diff_anchor.map(|a| (a.min(cur), a.max(cur)));
    let editable = app.git.diff_editable;
    let staged = app.git.diff_staged;
    let num_w = 5u16;
    for (i, row) in rows.iter().enumerate().skip(scroll).take(h) {
        let y = body.y + (i - scroll) as u16;
        let rect = Rect { x: body.x, y, width: body.width, height: 1 };
        let in_sel = sel_range.is_some_and(|(a, b)| i >= a && i <= b);
        let is_cur = focused && i == cur;
        app.hits.push(rect, Hit::Git(GitHit::DiffRow(i)));
        match *row {
            DiffRow::File(fi) => {
                let fd = &app.git.diff[fi];
                fill(f.buffer_mut(), rect, Style::default().bg(t.border));
                let name = match &fd.old_path {
                    Some(o) if *o != fd.path => format!("{} → {}", o.display(), fd.path.display()),
                    _ => fd.path.display().to_string(),
                };
                put_str(
                    f.buffer_mut(),
                    body.x + 1,
                    y,
                    &format!("{name}  +{} -{}", fd.added, fd.removed),
                    body.width,
                    Style::default().bg(t.border).fg(t.fg).add_modifier(Modifier::BOLD),
                );
            }
            DiffRow::Binary(_) => {
                put_str(
                    f.buffer_mut(),
                    body.x + 2,
                    y,
                    "Binary file changed",
                    body.width,
                    Style::default().fg(t.dim).bg(t.bg),
                );
            }
            DiffRow::Hunk(fi, hi) => {
                let hk = &app.git.diff[fi].hunks[hi];
                let bg = if is_cur { t.popup_sel } else { t.panel_bg };
                fill(f.buffer_mut(), rect, Style::default().bg(bg));
                put_str(
                    f.buffer_mut(),
                    body.x + 1,
                    y,
                    &hk.header,
                    body.width.saturating_sub(24),
                    Style::default().bg(bg).fg(t.info),
                );
                if editable {
                    let mut bx = body.x + body.width;
                    let mut buttons =
                        vec![(if staged { " Unstage hunk " } else { " Stage hunk " }, GitHit::HunkStage(i))];
                    if !staged {
                        buttons.push((" Discard ", GitHit::HunkDiscard(i)));
                    }
                    for (label, hit) in buttons.into_iter().rev() {
                        let w = label.chars().count() as u16;
                        bx = bx.saturating_sub(w + 1);
                        put_str(f.buffer_mut(), bx, y, label, w, Style::default().bg(t.border).fg(t.fg));
                        app.hits.push(Rect { x: bx, y, width: w, height: 1 }, Hit::Git(hit));
                    }
                }
            }
            DiffRow::Line(fi, hi, li) => {
                let l = &app.git.diff[fi].hunks[hi].lines[li];
                let (bg, sign, fg) = match l.kind {
                    LineKind::Added => (t.diff_add_bg, "+", t.git_added),
                    LineKind::Removed => (t.diff_del_bg, "-", t.git_deleted),
                    LineKind::Context => (t.bg, " ", t.fg),
                };
                let bg = if is_cur {
                    t.popup_sel
                } else if in_sel {
                    t.selection
                } else {
                    bg
                };
                fill(f.buffer_mut(), rect, Style::default().bg(bg));
                let nums = |n: Option<usize>| n.map(|n| format!("{n:>4} ")).unwrap_or_else(|| "     ".into());
                let ns = Style::default().bg(bg).fg(t.gutter);
                put_str(f.buffer_mut(), body.x, y, &nums(l.old_line), num_w, ns);
                put_str(f.buffer_mut(), body.x + num_w, y, &nums(l.new_line), num_w, ns);
                put_str(
                    f.buffer_mut(),
                    body.x + num_w * 2,
                    y,
                    sign,
                    1,
                    Style::default().bg(bg).fg(fg).add_modifier(Modifier::BOLD),
                );
                let mut x = body.x + num_w * 2 + 2;
                let max_x = body.x + body.width;
                let base_st = Style::default().bg(bg).fg(t.fg);
                let hl_st = if l.inline.is_empty() {
                    base_st
                } else if is_cur || in_sel {
                    Style::default().bg(bg).fg(fg).add_modifier(Modifier::BOLD)
                } else {
                    match l.kind {
                        LineKind::Added => {
                            Style::default().bg(t.diff_add_hl).fg(t.git_added).add_modifier(Modifier::BOLD)
                        }
                        LineKind::Removed => {
                            Style::default().bg(t.diff_del_hl).fg(t.git_deleted).add_modifier(Modifier::BOLD)
                        }
                        LineKind::Context => base_st,
                    }
                };
                let mut inline_i = 0;
                for (ci, ch) in l.text.chars().enumerate() {
                    if x >= max_x {
                        break;
                    }
                    while inline_i < l.inline.len() && l.inline[inline_i].1 <= ci {
                        inline_i += 1;
                    }
                    let changed = l.inline.get(inline_i).is_some_and(|&(s, e)| s <= ci && ci < e);
                    let st = if changed { hl_st } else { base_st };
                    if ch == '\t' {
                        let w = 4u16.min(max_x - x);
                        x = put_str(f.buffer_mut(), x, y, "    ", w, st);
                    } else {
                        let mut buf = [0u8; 4];
                        let s = ch.encode_utf8(&mut buf);
                        let cw = ez_core::text::char_width(ch) as u16;
                        if cw > 0 && x + cw <= max_x {
                            x = put_str(f.buffer_mut(), x, y, s, cw, st);
                        } else if cw > 0 {
                            break;
                        }
                    }
                }
                if l.no_newline {
                    put_str(
                        f.buffer_mut(),
                        body.x + body.width.saturating_sub(2),
                        y,
                        "⏎̸",
                        1,
                        Style::default().bg(bg).fg(t.dim),
                    );
                }
            }
        }
    }
}

/// Branch summary for the status line: (label, has changes).
pub fn status_branch(app: &App) -> Option<String> {
    let st = app.git.status.as_ref()?;
    let mut s = match &st.branch {
        Some(b) => format!("\u{e725} {b}"),
        None => format!("\u{e725} {}", st.head.as_deref().map(|h| &h[..h.len().min(7)]).unwrap_or("?")),
    };
    if st.ahead > 0 {
        s.push_str(&format!(" ↑{}", st.ahead));
    }
    if st.behind > 0 {
        s.push_str(&format!(" ↓{}", st.behind));
    }
    if !st.entries.is_empty() {
        s.push('*');
    }
    Some(s)
}

fn is_git_auth_error(msg: &str) -> bool {
    let low = msg.to_lowercase();
    low.contains("could not read username")
        || low.contains("username not found")
        || low.contains("could not read password")
        || low.contains("terminal prompts disabled")
        || low.contains("authentication failed")
        || low.contains("invalid username or token")
        || low.contains("invalid username or password")
}

#[cfg(test)]
mod tests {
    use super::{is_git_auth_error, wrap_words};

    #[test]
    fn wraps_on_word_boundaries() {
        assert_eq!(wrap_words("please run: gh auth login", 12), ["please run:", "gh auth", "login"]);
        assert_eq!(wrap_words("abcdefghij xy", 4), ["abcd", "efgh", "ij", "xy"]);
        assert!(wrap_words("   ", 5).is_empty());
    }

    #[test]
    fn detects_https_auth_errors() {
        assert!(is_git_auth_error(
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled"
        ));
        assert!(is_git_auth_error("Username not found for https://github.com"));
        assert!(!is_git_auth_error("error: failed to push some refs"));
    }
}
