//! Recent projects, stored in `~/.local/share/ez/recent.toml`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const MAX_RECENT: usize = 30;

#[derive(Debug, Default, Serialize, Deserialize)]
struct RecentFile {
    #[serde(default)]
    projects: Vec<PathBuf>,
}

fn store_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("ez").join("recent.toml"))
}

pub fn load() -> Vec<PathBuf> {
    let Some(p) = store_path() else { return Vec::new() };
    let Ok(s) = fs::read_to_string(p) else { return Vec::new() };
    let rf: RecentFile = toml::from_str(&s).unwrap_or_default();
    rf.projects.into_iter().filter(|p| p.is_dir()).collect()
}

/// Move `root` to the front of the recent list.
pub fn push(root: &Path) {
    let Some(store) = store_path() else { return };
    let mut list = load();
    list.retain(|p| p != root);
    list.insert(0, root.to_path_buf());
    list.truncate(MAX_RECENT);
    if let Some(parent) = store.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(s) = toml::to_string(&RecentFile { projects: list }) {
        let _ = fs::write(store, s);
    }
}
