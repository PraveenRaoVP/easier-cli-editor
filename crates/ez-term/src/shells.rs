//! Shell discovery.

use std::path::{Path, PathBuf};

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// `$SHELL` if set and executable, else `/bin/bash`, else `/bin/sh`.
pub fn default_shell() -> String {
    if let Ok(sh) = std::env::var("SHELL")
        && !sh.is_empty()
        && is_executable(Path::new(&sh))
    {
        return sh;
    }
    if is_executable(Path::new("/bin/bash")) {
        return "/bin/bash".into();
    }
    "/bin/sh".into()
}

/// Installed shells among bash, zsh, fish and sh, as `(name, path)`. Common
/// install locations are checked first, then `$PATH`.
pub fn available_shells() -> Vec<(String, String)> {
    let mut dirs: Vec<PathBuf> =
        ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"].iter().map(PathBuf::from).collect();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    ["bash", "zsh", "fish", "sh"]
        .iter()
        .filter_map(|name| {
            dirs.iter()
                .map(|d| d.join(name))
                .find(|p| is_executable(p))
                .map(|p| (name.to_string(), p.to_string_lossy().into_owned()))
        })
        .collect()
}
