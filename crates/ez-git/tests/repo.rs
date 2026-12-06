//! Integration tests against real temporary repositories.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ez_git::{FileState, GutterChange, LineKind, Repo, RepoState, Resolution};
use tempfile::TempDir;

/// Run git in `dir` (test setup only), isolated from the user's global config where it matters.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn configure(dir: &Path) {
    for (k, v) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        ("rerere.enabled", "false"),
        ("core.autocrlf", "false"),
        ("merge.conflictstyle", "merge"),
    ] {
        git(dir, &["config", k, v]);
    }
}

fn setup() -> (TempDir, Repo) {
    let tmp = TempDir::new().unwrap();
    let repo = Repo::init(tmp.path()).unwrap();
    configure(repo.root());
    (tmp, repo)
}

fn write(repo: &Repo, name: &str, content: &str) {
    let p = repo.root().join(name);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, content).unwrap();
}

fn read(repo: &Repo, name: &str) -> String {
    fs::read_to_string(repo.root().join(name)).unwrap()
}

fn commit_all(repo: &Repo, msg: &str) -> String {
    repo.stage_all().unwrap();
    repo.commit(msg, false).unwrap()
}

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

fn entry<'a>(st: &'a ez_git::Status, path: &str) -> &'a ez_git::StatusEntry {
    st.entries.iter().find(|e| e.path == Path::new(path)).unwrap_or_else(|| panic!("no entry {path}: {st:?}"))
}

fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

#[test]
fn discover_and_init() {
    let (tmp, repo) = setup();
    fs::create_dir_all(tmp.path().join("sub/dir")).unwrap();
    let found = Repo::discover(&tmp.path().join("sub/dir")).unwrap();
    assert_eq!(found.root().canonicalize().unwrap(), repo.root().canonicalize().unwrap());
    let outside = TempDir::new().unwrap();
    assert!(Repo::discover(outside.path()).is_none());
    let st = repo.status().unwrap();
    assert_eq!(st.branch.as_deref(), Some("main"));
    assert!(st.head.is_none());
}

#[test]
fn status_states() {
    let (_t, repo) = setup();
    write(&repo, "mod.txt", "a\n");
    write(&repo, "del.txt", "d\n");
    write(&repo, "ren.txt", "rename me please, long enough content\n");
    write(&repo, "staged.txt", "s\n");
    commit_all(&repo, "init");

    write(&repo, "mod.txt", "a\nb\n");
    fs::remove_file(repo.root().join("del.txt")).unwrap();
    git(repo.root(), &["mv", "ren.txt", "renamed.txt"]);
    write(&repo, "staged.txt", "s2\n");
    repo.stage(&[p("staged.txt")]).unwrap();
    write(&repo, "dir/new file.txt", "n\n");

    let st = repo.status().unwrap();
    assert!(st.head.is_some());
    assert_eq!(st.state, RepoState::Normal);
    let m = entry(&st, "mod.txt");
    assert_eq!((m.index, m.worktree), (FileState::Unmodified, FileState::Modified));
    assert!(m.is_unstaged() && !m.is_staged());
    assert_eq!(entry(&st, "del.txt").worktree, FileState::Deleted);
    let r = entry(&st, "renamed.txt");
    assert_eq!(r.index, FileState::Renamed);
    assert_eq!(r.orig_path.as_deref(), Some(Path::new("ren.txt")));
    let s = entry(&st, "staged.txt");
    assert!(s.is_staged() && !s.is_unstaged());
    assert_eq!(entry(&st, "dir/new file.txt").worktree, FileState::Untracked);

    // Unstaging the new side of a rename unstages both sides.
    repo.unstage(&[p("renamed.txt")]).unwrap();
    let st = repo.status().unwrap();
    assert_eq!(entry(&st, "renamed.txt").worktree, FileState::Untracked);
    assert_eq!(entry(&st, "ren.txt").worktree, FileState::Deleted);
}

#[test]
fn ahead_behind_with_bare_remote_and_network_ops() {
    let (_t, repo) = setup();
    write(&repo, "f.txt", "1\n");
    commit_all(&repo, "one");
    // Keep the bare remote outside the working tree.
    let remotes_dir = TempDir::new().unwrap();
    let bare_path = remotes_dir.path().join("remote.git");
    git(remotes_dir.path(), &["init", "-q", "--bare", "-b", "main", bare_path.to_str().unwrap()]);
    repo.add_remote("origin", bare_path.to_str().unwrap()).unwrap();
    let remotes = repo.remotes().unwrap();
    assert_eq!(remotes.len(), 1);
    assert_eq!(remotes[0].fetch_url, bare_path.to_str().unwrap());
    assert_eq!(remotes[0].push_url, bare_path.to_str().unwrap());

    repo.push("origin", "main", true, false).unwrap();
    let st = repo.status().unwrap();
    assert_eq!(st.upstream.as_deref(), Some("origin/main"));
    assert_eq!((st.ahead, st.behind), (0, 0));

    write(&repo, "f.txt", "1\n2\n");
    commit_all(&repo, "two");
    let st = repo.status().unwrap();
    assert_eq!((st.ahead, st.behind), (1, 0));
    let b = repo.branches().unwrap();
    let main = b.iter().find(|b| b.name == "main").unwrap();
    assert!(main.is_current && !main.is_remote);
    assert_eq!((main.ahead, main.behind), (1, 0));
    assert_eq!(main.upstream.as_deref(), Some("origin/main"));
    assert!(b.iter().any(|b| b.name == "origin/main" && b.is_remote));
    repo.push("origin", "main", false, false).unwrap();

    // Another clone pushes a commit; we fetch and see we're behind, then pull.
    let other_dir = TempDir::new().unwrap();
    let other = other_dir.path().join("other");
    git(other_dir.path(), &["clone", "-q", bare_path.to_str().unwrap(), other.to_str().unwrap()]);
    fs::write(other.join("g.txt"), "from other\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-q", "-m", "other commit"]);
    git(&other, &["push", "-q", "origin", "main"]);

    repo.fetch(None).unwrap();
    repo.fetch(Some("origin")).unwrap();
    let st = repo.status().unwrap();
    assert_eq!((st.ahead, st.behind), (0, 1));
    repo.pull(false).unwrap();
    assert_eq!(repo.log(1, 0, None).unwrap()[0].subject, "other commit");
    assert_eq!(read(&repo, "g.txt"), "from other\n");

    // Pull with rebase on top of a local commit.
    fs::write(other.join("g.txt"), "from other\nagain\n").unwrap();
    git(&other, &["commit", "-q", "-am", "other again"]);
    git(&other, &["push", "-q", "origin", "main"]);
    write(&repo, "local.txt", "x\n");
    commit_all(&repo, "local");
    repo.pull(true).unwrap();
    let log = repo.log(3, 0, None).unwrap();
    assert_eq!(log[0].subject, "local");
    assert_eq!(log[1].subject, "other again");

    // Force-with-lease push after amending a pushed commit.
    repo.push("origin", "main", false, false).unwrap();
    repo.commit("local amended", true).unwrap();
    assert!(repo.push("origin", "main", false, false).is_err());
    repo.push("origin", "main", false, true).unwrap();

    // Checkout a remote branch creates a tracking branch.
    git(&other, &["switch", "-q", "-c", "feature"]);
    git(&other, &["push", "-q", "origin", "feature"]);
    repo.fetch(None).unwrap();
    repo.checkout("origin/feature").unwrap();
    let st = repo.status().unwrap();
    assert_eq!(st.branch.as_deref(), Some("feature"));
    assert_eq!(st.upstream.as_deref(), Some("origin/feature"));

    repo.remove_remote("origin").unwrap();
    assert!(repo.remotes().unwrap().is_empty());
}

#[test]
fn diff_parsing_untracked_and_binary() {
    let (_t, repo) = setup();
    write(&repo, "a.txt", &numbered(5));
    fs::write(repo.root().join("bin.dat"), [0u8, 1, 2, 0, 255]).unwrap();
    commit_all(&repo, "init");

    write(&repo, "a.txt", "line 1\nline two\nline 3\nline 4\nline 5\nline 6\n");
    fs::write(repo.root().join("bin.dat"), [0u8, 9, 9, 0, 255]).unwrap();
    write(&repo, "new file.txt", "hello\nworld");

    let d = repo.diff_file(Path::new("a.txt"), false).unwrap();
    assert_eq!(d.path, p("a.txt"));
    assert_eq!((d.added, d.removed), (2, 1));
    let h = &d.hunks[0];
    assert_eq!(h.old_start, 1);
    let removed = h.lines.iter().find(|l| l.kind == LineKind::Removed).unwrap();
    assert_eq!(removed.text, "line 2");
    assert_eq!(removed.old_line, Some(2));
    let added = h.lines.iter().find(|l| l.kind == LineKind::Added).unwrap();
    assert_eq!((added.text.as_str(), added.new_line), ("line two", Some(2)));

    let u = repo.diff_file(Path::new("new file.txt"), false).unwrap();
    assert_eq!(u.path, p("new file.txt"));
    assert_eq!(u.added, 2);
    assert!(u.hunks[0].lines[1].no_newline);

    // Absolute paths are accepted too.
    let abs = repo.diff_file(&repo.root().join("a.txt"), false).unwrap();
    assert_eq!(abs.path, p("a.txt"));

    let b = repo.diff_file(Path::new("bin.dat"), false).unwrap();
    assert!(b.binary);
    assert!(b.hunks.is_empty());

    let all = repo.diff_all(false).unwrap();
    let names: Vec<_> = all.iter().map(|d| d.path.clone()).collect();
    assert!(names.contains(&p("a.txt")) && names.contains(&p("bin.dat")) && names.contains(&p("new file.txt")));
    assert!(repo.diff_all(true).unwrap().is_empty());

    repo.stage(&[p("a.txt")]).unwrap();
    let staged = repo.diff_file(Path::new("a.txt"), true).unwrap();
    assert_eq!(staged.added, 2);
    assert!(repo.diff_file(Path::new("a.txt"), false).unwrap().hunks.is_empty());
}

#[test]
fn stage_unstage_discard_files() {
    let (_t, repo) = setup();
    write(&repo, "a.txt", "a\n");
    write(&repo, "gone.txt", "g\n");
    commit_all(&repo, "init");
    write(&repo, "a.txt", "changed\n");
    fs::remove_file(repo.root().join("gone.txt")).unwrap();
    write(&repo, "u.txt", "u\n");

    repo.stage(&[p("a.txt"), p("gone.txt"), p("u.txt")]).unwrap();
    let st = repo.status().unwrap();
    assert!(st.entries.iter().all(|e| e.is_staged() && !e.is_unstaged()), "{st:?}");
    assert_eq!(entry(&st, "gone.txt").index, FileState::Deleted);
    assert_eq!(entry(&st, "u.txt").index, FileState::Added);

    repo.unstage(&[p("a.txt")]).unwrap();
    assert!(!entry(&repo.status().unwrap(), "a.txt").is_staged());
    repo.unstage_all().unwrap();
    assert!(repo.status().unwrap().entries.iter().all(|e| !e.is_staged()));

    repo.discard(&[p("a.txt"), p("gone.txt"), p("u.txt")]).unwrap();
    assert_eq!(read(&repo, "a.txt"), "a\n");
    assert_eq!(read(&repo, "gone.txt"), "g\n");
    assert!(!repo.root().join("u.txt").exists());
    assert!(repo.status().unwrap().entries.is_empty());
}

#[test]
fn unstage_on_unborn_branch() {
    let (_t, repo) = setup();
    write(&repo, "x.txt", "x\n");
    write(&repo, "y.txt", "y\n");
    repo.stage_all().unwrap();
    repo.unstage(&[p("x.txt")]).unwrap();
    let st = repo.status().unwrap();
    assert_eq!(entry(&st, "x.txt").worktree, FileState::Untracked);
    assert_eq!(entry(&st, "y.txt").index, FileState::Added);
    let staged = repo.diff_all(true).unwrap();
    assert_eq!(staged.len(), 1);
    repo.unstage_all().unwrap();
    assert!(repo.status().unwrap().entries.iter().all(|e| e.worktree == FileState::Untracked));
}

fn two_hunk_repo() -> (TempDir, Repo) {
    let (t, repo) = setup();
    write(&repo, "f.txt", &numbered(20));
    commit_all(&repo, "init");
    let mut s = numbered(20).replace("line 2\n", "line 2 changed\n");
    s = s.replace("line 18\n", "line 18 changed\nline 18b\n");
    write(&repo, "f.txt", &s);
    (t, repo)
}

#[test]
fn stage_unstage_hunk() {
    let (_t, repo) = two_hunk_repo();
    let d = repo.diff_file(Path::new("f.txt"), false).unwrap();
    assert_eq!(d.hunks.len(), 2);
    repo.stage_hunk(&d, 1).unwrap();

    let staged = repo.diff_file(Path::new("f.txt"), true).unwrap();
    assert_eq!(staged.hunks.len(), 1);
    assert!(staged.hunks[0].lines.iter().any(|l| l.text == "line 18b"));
    assert!(!staged.hunks[0].lines.iter().any(|l| l.text == "line 2 changed"));
    let unstaged = repo.diff_file(Path::new("f.txt"), false).unwrap();
    assert_eq!(unstaged.hunks.len(), 1);
    assert!(unstaged.hunks[0].lines.iter().any(|l| l.text == "line 2 changed"));

    repo.unstage_hunk(&staged, 0).unwrap();
    assert!(repo.diff_file(Path::new("f.txt"), true).unwrap().hunks.is_empty());
    assert_eq!(repo.diff_file(Path::new("f.txt"), false).unwrap().hunks.len(), 2);
}

#[test]
fn discard_hunk_keeps_other() {
    let (_t, repo) = two_hunk_repo();
    let d = repo.diff_file(Path::new("f.txt"), false).unwrap();
    repo.discard_hunk(&d, 0).unwrap();
    let text = read(&repo, "f.txt");
    assert!(text.contains("line 2\n") && !text.contains("line 2 changed"));
    assert!(text.contains("line 18b"));
}

#[test]
fn stage_selected_lines() {
    let (_t, repo) = setup();
    write(&repo, "f.txt", "a\nb\nc\n");
    commit_all(&repo, "init");
    write(&repo, "f.txt", "a\nB\nX\nc\n");
    let d = repo.diff_file(Path::new("f.txt"), false).unwrap();
    let h = &d.hunks[0];
    // lines: a, -b, +B, +X, c — stage only "-b" and "+B".
    let idx: Vec<usize> =
        h.lines.iter().enumerate().filter(|(_, l)| l.text == "b" || l.text == "B").map(|(i, _)| i).collect();
    assert_eq!(idx.len(), 2);
    repo.stage_lines(&d, 0, &idx).unwrap();
    assert_eq!(repo.file_at(":0", Path::new("f.txt")).unwrap().unwrap(), "a\nB\nc\n");
    assert_eq!(read(&repo, "f.txt"), "a\nB\nX\nc\n");

    // Stage just one added line of an untracked file.
    write(&repo, "n.txt", "one\ntwo\n");
    let d = repo.diff_file(Path::new("n.txt"), false).unwrap();
    repo.stage_lines(&d, 0, &[1]).unwrap();
    assert_eq!(repo.file_at(":0", Path::new("n.txt")).unwrap().unwrap(), "two\n");

    // Unstage a selected line from the staged diff.
    let sd = repo.diff_file(Path::new("f.txt"), true).unwrap();
    let i = sd.hunks[0].lines.iter().position(|l| l.text == "b").unwrap();
    repo.unstage_lines(&sd, 0, &[i]).unwrap();
    assert_eq!(repo.file_at(":0", Path::new("f.txt")).unwrap().unwrap(), "a\nb\nB\nc\n");
}

#[test]
fn hunk_ops_on_whole_files() {
    let (_t, repo) = setup();
    write(&repo, "keep.txt", "k\n");
    write(&repo, "del.txt", "1\n2\n");
    commit_all(&repo, "init");
    fs::remove_file(repo.root().join("del.txt")).unwrap();
    write(&repo, "with space.txt", "s\n");

    let d = repo.diff_file(Path::new("del.txt"), false).unwrap();
    repo.stage_hunk(&d, 0).unwrap();
    assert_eq!(entry(&repo.status().unwrap(), "del.txt").index, FileState::Deleted);
    let sd = repo.diff_file(Path::new("del.txt"), true).unwrap();
    repo.unstage_hunk(&sd, 0).unwrap();
    let d = repo.diff_file(Path::new("del.txt"), false).unwrap();
    repo.discard_hunk(&d, 0).unwrap();
    assert_eq!(read(&repo, "del.txt"), "1\n2\n");

    let n = repo.diff_file(Path::new("with space.txt"), false).unwrap();
    repo.stage_hunk(&n, 0).unwrap();
    assert_eq!(entry(&repo.status().unwrap(), "with space.txt").index, FileState::Added);
    let sn = repo.diff_file(Path::new("with space.txt"), true).unwrap();
    repo.unstage_hunk(&sn, 0).unwrap();
    assert_eq!(entry(&repo.status().unwrap(), "with space.txt").worktree, FileState::Untracked);
    let n = repo.diff_file(Path::new("with space.txt"), false).unwrap();
    repo.discard_hunk(&n, 0).unwrap();
    assert!(!repo.root().join("with space.txt").exists());

    // Partial hunk staging on a path with a space.
    write(&repo, "sp ace.txt", &numbered(20));
    commit_all(&repo, "space");
    write(&repo, "sp ace.txt", &numbered(20).replace("line 1\n", "L1\n").replace("line 20\n", "L20\n"));
    let d = repo.diff_file(Path::new("sp ace.txt"), false).unwrap();
    repo.stage_hunk(&d, 0).unwrap();
    assert_eq!(repo.diff_file(Path::new("sp ace.txt"), true).unwrap().hunks.len(), 1);
}

#[test]
fn commit_and_amend() {
    let (_t, repo) = setup();
    write(&repo, "a.txt", "a\n");
    repo.stage_all().unwrap();
    let h1 = repo.commit("first\n\nbody text", false).unwrap();
    assert!(!h1.is_empty());
    assert_eq!(repo.last_commit_message().unwrap(), "first\n\nbody text");
    let c = &repo.log(1, 0, None).unwrap()[0];
    assert_eq!(c.subject, "first");
    assert_eq!(c.body, "body text");
    assert_eq!(c.author, "Test");
    assert_eq!(c.email, "test@example.com");
    assert!(c.refs.iter().any(|r| r == "HEAD -> main"), "{:?}", c.refs);

    write(&repo, "b.txt", "b\n");
    repo.stage_all().unwrap();
    let h2 = repo.commit("first amended", true).unwrap();
    assert_ne!(h1, h2);
    let log = repo.log(10, 0, None).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].subject, "first amended");
    assert!(repo.commit("nothing staged", false).is_err());
}

#[test]
fn branch_management() {
    let (_t, repo) = setup();
    write(&repo, "a.txt", "a\n");
    commit_all(&repo, "init");
    repo.create_branch("feature", None, false).unwrap();
    assert_eq!(repo.status().unwrap().branch.as_deref(), Some("main"));
    repo.create_branch("topic", Some("main"), true).unwrap();
    assert_eq!(repo.status().unwrap().branch.as_deref(), Some("topic"));
    repo.checkout("feature").unwrap();
    assert_eq!(repo.status().unwrap().branch.as_deref(), Some("feature"));
    let b = repo.branches().unwrap();
    assert_eq!(b.len(), 3);
    let f = b.iter().find(|b| b.name == "feature").unwrap();
    assert!(f.is_current);
    assert_eq!(f.last_commit, "init");
    assert!(f.last_commit_time > 0);
    repo.rename_branch("topic", "topic2").unwrap();
    assert!(repo.branches().unwrap().iter().any(|b| b.name == "topic2"));
    repo.delete_branch("topic2", false).unwrap();
    assert!(repo.delete_branch("feature", false).is_err(), "cannot delete current branch");
    repo.checkout("main").unwrap();
    repo.delete_branch("feature", true).unwrap();
    assert_eq!(repo.branches().unwrap().len(), 1);
}

#[test]
fn log_graph_with_merge() {
    let (_t, repo) = setup();
    write(&repo, "a.txt", "a\n");
    commit_all(&repo, "root");
    repo.create_branch("side", None, true).unwrap();
    write(&repo, "side.txt", "s\n");
    commit_all(&repo, "side work");
    repo.checkout("main").unwrap();
    write(&repo, "main.txt", "m\n");
    commit_all(&repo, "main work");
    let out = repo.merge("side").unwrap();
    assert!(!out.is_empty());
    assert_eq!(repo.status().unwrap().state, RepoState::Normal);

    let rows = repo.log_graph(50, false).unwrap();
    let commits: Vec<_> = rows.iter().filter_map(|r| r.commit.as_ref()).collect();
    assert_eq!(commits.len(), 4);
    assert!(rows.iter().any(|r| r.commit.is_none()), "expected connector rows: {rows:?}");
    let merge = commits[0];
    assert_eq!(merge.parents.len(), 2);
    assert!(merge.subject.starts_with("Merge branch 'side'"));
    assert!(rows[0].graph.starts_with('*'));
    assert!(commits.iter().any(|c| c.subject == "side work"));
    assert_eq!(commits.last().unwrap().subject, "root");
    assert!(commits.iter().all(|c| c.hash.len() >= 40 && !c.short.is_empty() && c.time > 0));

    let all = repo.log_graph(50, true).unwrap();
    assert!(all.iter().filter(|r| r.commit.is_some()).count() >= 4);

    let log = repo.log(2, 1, None).unwrap();
    assert_eq!(log.len(), 2);
    let path_log = repo.log(10, 0, Some(Path::new("side.txt"))).unwrap();
    assert_eq!(path_log.len(), 1);
    assert_eq!(path_log[0].subject, "side work");
}

#[test]
fn show_root_and_history_blame_file_at() {
    let (_t, repo) = setup();
    write(&repo, "a.txt", "one\ntwo\n");
    let root = commit_all(&repo, "root");
    let (c, diffs) = repo.show(&root).unwrap();
    assert!(c.parents.is_empty());
    assert_eq!(c.subject, "root");
    assert_eq!(diffs.len(), 1);
    assert_eq!(diffs[0].path, p("a.txt"));
    assert_eq!(diffs[0].added, 2);

    git(repo.root(), &["mv", "a.txt", "b.txt"]);
    repo.commit("rename", false).unwrap();
    write(&repo, "b.txt", "one\nTWO\n");
    let second = commit_all(&repo, "edit");
    let (c2, d2) = repo.show(&second).unwrap();
    assert_eq!(c2.parents.len(), 1);
    assert_eq!((d2[0].added, d2[0].removed), (1, 1));
    let (_, d_rename) = repo.show("HEAD~1").unwrap();
    assert_eq!(d_rename[0].old_path.as_deref(), Some(Path::new("a.txt")));

    assert_eq!(repo.file_at("HEAD", Path::new("b.txt")).unwrap().as_deref(), Some("one\nTWO\n"));
    assert_eq!(repo.file_at(&root, Path::new("a.txt")).unwrap().as_deref(), Some("one\ntwo\n"));
    assert_eq!(repo.file_at("HEAD", Path::new("a.txt")).unwrap(), None);

    let hist = repo.file_history(Path::new("b.txt"), 10).unwrap();
    assert_eq!(hist.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["edit", "rename", "root"]);

    write(&repo, "b.txt", "one\nTWO\nthree\n");
    let blame = repo.blame(Path::new("b.txt")).unwrap();
    assert_eq!(blame.len(), 3);
    assert_eq!(blame[0].0, &root[..7.min(root.len())]);
    assert_eq!(blame[0].1, "Test");
    assert!(blame[1].0.starts_with(&second[..7.min(second.len())]));
    assert_eq!(blame[2].0, "0000000");
}

#[test]
fn stash_roundtrip() {
    let (_t, repo) = setup();
    write(&repo, "a.txt", "a\n");
    commit_all(&repo, "init");
    assert!(repo.stashes().unwrap().is_empty());
    write(&repo, "a.txt", "changed\n");
    write(&repo, "u.txt", "untracked\n");
    repo.stash_push(Some("my stash"), true).unwrap();
    assert_eq!(read(&repo, "a.txt"), "a\n");
    assert!(!repo.root().join("u.txt").exists());
    write(&repo, "a.txt", "second\n");
    repo.stash_push(None, false).unwrap();

    let s = repo.stashes().unwrap();
    assert_eq!(s.len(), 2);
    assert_eq!(s[0].index, 0);
    assert_eq!(s[1].name, "stash@{1}");
    assert!(s[1].message.contains("my stash"), "{:?}", s[1]);
    assert!(s[0].time > 0);

    let show = repo.stash_show(1).unwrap();
    let names: Vec<_> = show.iter().map(|d| d.path.clone()).collect();
    assert!(names.contains(&p("a.txt")) && names.contains(&p("u.txt")), "{names:?}");

    repo.stash_drop(0).unwrap();
    assert_eq!(repo.stashes().unwrap().len(), 1);
    repo.stash_apply(0, false).unwrap();
    assert_eq!(read(&repo, "a.txt"), "changed\n");
    assert_eq!(read(&repo, "u.txt"), "untracked\n");
    assert_eq!(repo.stashes().unwrap().len(), 1);
    repo.discard(&[p("a.txt"), p("u.txt")]).unwrap();
    repo.stash_apply(0, true).unwrap();
    assert!(repo.stashes().unwrap().is_empty());
}

#[test]
fn cherry_pick_revert_reset() {
    let (_t, repo) = setup();
    write(&repo, "a.txt", "a\n");
    commit_all(&repo, "init");
    repo.create_branch("side", None, true).unwrap();
    write(&repo, "pick.txt", "p\n");
    let pick = commit_all(&repo, "to pick");
    repo.checkout("main").unwrap();
    repo.cherry_pick(&pick).unwrap();
    assert_eq!(read(&repo, "pick.txt"), "p\n");
    assert_eq!(repo.log(1, 0, None).unwrap()[0].subject, "to pick");

    let head = repo.log(1, 0, None).unwrap()[0].hash.clone();
    repo.revert(&head).unwrap();
    assert!(!repo.root().join("pick.txt").exists());
    assert!(repo.log(1, 0, None).unwrap()[0].subject.starts_with("Revert"));

    repo.reset("HEAD~1", "soft").unwrap();
    assert_eq!(entry(&repo.status().unwrap(), "pick.txt").index, FileState::Deleted);
    repo.reset("HEAD", "hard").unwrap();
    assert!(repo.root().join("pick.txt").exists());
    assert!(repo.reset("HEAD", "bogus").is_err());
}

fn conflicting_branches() -> (TempDir, Repo) {
    let (t, repo) = setup();
    write(&repo, "c.txt", "base\n");
    commit_all(&repo, "base");
    repo.create_branch("other", None, true).unwrap();
    write(&repo, "c.txt", "theirs\n");
    commit_all(&repo, "theirs");
    repo.checkout("main").unwrap();
    write(&repo, "c.txt", "ours\n");
    commit_all(&repo, "ours");
    (t, repo)
}

#[test]
fn merge_conflict_then_abort_and_continue() {
    let (_t, repo) = conflicting_branches();
    let out = repo.merge("other").unwrap();
    assert!(out.contains("CONFLICT"), "{out}");
    let st = repo.status().unwrap();
    assert_eq!(st.state, RepoState::Merging);
    let e = entry(&st, "c.txt");
    assert!(e.is_conflicted());
    assert!(!e.is_staged());
    assert_eq!(repo.conflicted_files().unwrap(), vec![p("c.txt")]);

    let text = read(&repo, "c.txt");
    let conflicts = ez_git::parse_conflicts(&text);
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].ours_label, "HEAD");
    assert_eq!(conflicts[0].theirs_label, "other");
    assert_eq!(ez_git::resolve_conflict(&text, &conflicts[0], Resolution::Theirs), "theirs\n");

    repo.abort().unwrap();
    let st = repo.status().unwrap();
    assert_eq!(st.state, RepoState::Normal);
    assert!(st.entries.is_empty());
    assert!(repo.abort().is_err());

    // Resolve and continue this time.
    repo.merge("other").unwrap();
    let text = read(&repo, "c.txt");
    let c = ez_git::parse_conflicts(&text);
    write(&repo, "c.txt", &ez_git::resolve_conflict(&text, &c[0], Resolution::Both));
    repo.stage(&[p("c.txt")]).unwrap();
    repo.continue_op().unwrap();
    let st = repo.status().unwrap();
    assert_eq!(st.state, RepoState::Normal);
    assert_eq!(read(&repo, "c.txt"), "ours\ntheirs\n");
    assert_eq!(repo.log(1, 0, None).unwrap()[0].parents.len(), 2);
}

#[test]
fn rebase_and_cherry_pick_conflicts() {
    let (_t, repo) = conflicting_branches();
    let out = repo.rebase("other").unwrap();
    assert!(out.contains("CONFLICT"), "{out}");
    assert_eq!(repo.status().unwrap().state, RepoState::Rebasing);
    repo.abort().unwrap();
    assert_eq!(repo.status().unwrap().state, RepoState::Normal);

    repo.cherry_pick("other").unwrap();
    assert_eq!(repo.status().unwrap().state, RepoState::CherryPicking);
    write(&repo, "c.txt", "resolved\n");
    repo.stage(&[p("c.txt")]).unwrap();
    repo.continue_op().unwrap();
    assert_eq!(repo.status().unwrap().state, RepoState::Normal);
    assert_eq!(repo.log(1, 0, None).unwrap()[0].subject, "theirs");

    // A non-conflict failure is an Err.
    assert!(repo.merge("no-such-branch").is_err());
}

#[test]
fn diff3_conflict_from_git() {
    let (_t, repo) = conflicting_branches();
    git(repo.root(), &["config", "merge.conflictstyle", "diff3"]);
    repo.merge("other").unwrap();
    let text = read(&repo, "c.txt");
    let c = ez_git::parse_conflicts(&text);
    assert_eq!(c.len(), 1);
    assert!(c[0].base_marker.is_some());
    assert_eq!(ez_git::resolve_conflict(&text, &c[0], Resolution::Base), "base\n");
    assert_eq!(ez_git::resolve_conflict(&text, &c[0], Resolution::Ours), "ours\n");
    repo.abort().unwrap();
}

#[test]
fn gutter_diff_against_head() {
    let (_t, repo) = setup();
    write(&repo, "g.txt", "a\nb\nc\nd\ne\n");
    commit_all(&repo, "init");
    let base = repo.file_at("HEAD", Path::new("g.txt")).unwrap().unwrap();
    let g = ez_git::gutter_diff(&base, "a\nB\nc\nnew\nd\n");
    assert_eq!(g, vec![(1, GutterChange::Modified), (3, GutterChange::Added), (4, GutterChange::Deleted)]);
    assert_eq!(ez_git::gutter_diff(&base, "a\nd\ne\n"), vec![(1, GutterChange::Deleted)]);
}

#[test]
fn github_without_remote_is_err() {
    let (_t, repo) = setup();
    write(&repo, "a.txt", "a\n");
    commit_all(&repo, "init");
    assert!(ez_git::github::list_prs(repo.root(), "open", 10).is_err());
    assert!(ez_git::github::view_pr(repo.root(), 1).is_err());
    let _ = ez_git::github::available();
}
