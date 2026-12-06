//! Workspace services: file tree, file operations, fuzzy finding and
//! recent projects.

pub mod fuzzy;
pub mod recent;
pub mod search;
pub mod tree;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

pub use tree::{FileTree, Node};

/// List files under `root` for the fuzzy finder, honouring `.gitignore`.
/// Paths are returned relative to `root`.
pub fn list_files(root: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .require_git(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();
    for entry in walker.flatten() {
        if entry.file_type().is_some_and(|t| t.is_file())
            && let Ok(rel) = entry.path().strip_prefix(root)
        {
            out.push(rel.to_string_lossy().into_owned());
            if out.len() >= limit {
                break;
            }
        }
    }
    out.sort();
    out
}

pub fn create_file(path: &Path) -> Result<()> {
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
    Ok(())
}

pub fn create_dir(path: &Path) -> Result<()> {
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    Ok(())
}

pub fn rename(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        bail!("{} already exists", to.display());
    }
    if let Some(p) = to.parent() {
        fs::create_dir_all(p)?;
    }
    fs::rename(from, to).with_context(|| format!("renaming {}", from.display()))?;
    Ok(())
}

/// Move a file or folder to the desktop trash when `gio` or `trash-put`
/// is available; otherwise delete it permanently. Returns whether it went
/// to the trash.
pub fn delete(path: &Path) -> Result<bool> {
    for (cmd, args) in [("gio", vec!["trash"]), ("trash-put", vec![]), ("trash", vec![])] {
        let ok = Command::new(cmd)
            .args(&args)
            .arg(path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return Ok(true);
        }
    }
    if path.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(false)
}

/// Resolve a user-typed path relative to a base directory, expanding `~`.
pub fn resolve(base: &Path, input: &str) -> PathBuf {
    let input = input.trim();
    if let Some(rest) = input.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    if input == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home;
    }
    let p = Path::new(input);
    if p.is_absolute() { p.to_path_buf() } else { base.join(p) }
}

/// Shorten a path for display: relative to `root` if inside it, else with
/// the home directory replaced by `~`.
pub fn display_path(path: &Path, root: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        return rel.to_string_lossy().into_owned();
    }
    if let Some(home) = dirs::home_dir()
        && let Ok(rel) = path.strip_prefix(&home)
    {
        return format!("~/{}", rel.to_string_lossy());
    }
    path.to_string_lossy().into_owned()
}
