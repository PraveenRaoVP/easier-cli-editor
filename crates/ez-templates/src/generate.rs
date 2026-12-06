//! Writing a plan to disk.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::template::{Plan, PostCreateStep};

/// What happened with `git init`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitStatus {
    /// `git init` and `git add -A` ran (no commit is made).
    Initialized,
    /// The template has `git_init = false`.
    Disabled,
    /// `git` is not on PATH.
    NotInstalled,
    /// The destination is already inside a work tree.
    InsideRepository,
    /// A git command failed; files were still written.
    Failed(String),
}

/// Result of [`generate`].
#[derive(Debug, Clone)]
pub struct Report {
    pub dest: PathBuf,
    /// Absolute paths of the files written, in plan order.
    pub files: Vec<PathBuf>,
    pub git: GitStatus,
    /// Steps the UI should offer to run (in `dest`), already filtered and substituted.
    pub post_create: Vec<PostCreateStep>,
}

/// Write `plan` to disk. The destination must be missing or empty unless `overwrite`, in which
/// case existing files at planned paths are replaced (other files are left alone). Never writes
/// outside `plan.dest` and never follows a symlink inside it.
pub fn generate(plan: &Plan, overwrite: bool) -> Result<Report> {
    let dest = &plan.dest;
    match fs::symlink_metadata(dest) {
        Ok(m) if !m.is_dir() => bail!("{} exists and is not a directory", dest.display()),
        Ok(_) => {
            let not_empty = fs::read_dir(dest)?.next().is_some();
            if not_empty && !overwrite {
                bail!("{} is not empty", dest.display());
            }
        }
        Err(_) => fs::create_dir_all(dest).with_context(|| format!("creating {}", dest.display()))?,
    }
    let root = dest.canonicalize().with_context(|| format!("resolving {}", dest.display()))?;
    let mut written = Vec::with_capacity(plan.files.len());
    for f in &plan.files {
        let target = write_file(&root, &f.rel_path, &f.contents, f.executable, overwrite)
            .with_context(|| format!("writing {}", f.rel_path.display()))?;
        written.push(target);
    }
    let git = if plan.git_init { git_init(&root) } else { GitStatus::Disabled };
    Ok(Report { dest: root, files: written, git, post_create: plan.post_create.clone() })
}

fn write_file(root: &Path, rel: &Path, contents: &[u8], executable: bool, overwrite: bool) -> Result<PathBuf> {
    // Plans are built from checked relative paths, but a Plan's fields are public: check again.
    if rel.is_absolute() || rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        bail!("unsafe path {}", rel.display());
    }
    let mut dir = root.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for c in &comps[..comps.len() - 1] {
        dir.push(c);
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_symlink() => bail!("{} is a symlink", dir.display()),
            Ok(m) if !m.is_dir() => bail!("{} is not a directory", dir.display()),
            Ok(_) => {}
            Err(_) => fs::create_dir(&dir).with_context(|| format!("creating {}", dir.display()))?,
        }
    }
    let target = root.join(rel);
    if let Ok(m) = fs::symlink_metadata(&target) {
        if m.is_dir() {
            bail!("{} is a directory", target.display());
        }
        if !overwrite {
            bail!("{} already exists", target.display());
        }
        fs::remove_file(&target)?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(if executable { 0o755 } else { 0o644 });
    }
    let mut file = opts.open(&target)?;
    file.write_all(contents)?;
    #[cfg(unix)]
    if executable {
        // The umask may have cleared bits; make sure owner can execute.
        use std::os::unix::fs::PermissionsExt;
        let mode = file.metadata()?.permissions().mode() | 0o100;
        fs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(target)
}

fn git(dir: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).output()
}

fn git_init(dir: &Path) -> GitStatus {
    match git(dir, &["rev-parse", "--is-inside-work-tree"]) {
        Err(_) => return GitStatus::NotInstalled,
        Ok(o) if o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true" => {
            return GitStatus::InsideRepository;
        }
        Ok(_) => {}
    }
    for args in [&["init", "-q"][..], &["add", "-A"][..]] {
        match git(dir, args) {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                return GitStatus::Failed(format!(
                    "git {}: {}",
                    args.join(" "),
                    String::from_utf8_lossy(&o.stderr).trim()
                ));
            }
            Err(e) => return GitStatus::Failed(format!("git {}: {e}", args.join(" "))),
        }
    }
    GitStatus::Initialized
}
