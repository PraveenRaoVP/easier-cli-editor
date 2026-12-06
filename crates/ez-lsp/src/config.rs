//! Built-in language server table.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::ServerConfig;

/// An argument that is replaced at spawn time by a per-project data directory:
/// `dirs::cache_dir()/ez/<server name>/<hash of the project root>` (created if missing). Used for jdtls `-data`.
pub const DATA_DIR_ARG: &str = "${ezDataDir}";

const JAVA: &[&str] = &["pom.xml", "build.gradle", "build.gradle.kts", "settings.gradle", ".git"];
const PYTHON: &[&str] = &["pyproject.toml", "setup.py", "requirements.txt", ".git"];
const PHP: &[&str] = &["composer.json", ".git"];
const JS: &[&str] = &["tsconfig.json", "jsconfig.json", "package.json", ".git"];
const C: &[&str] = &["compile_commands.json", "CMakeLists.txt", ".clangd", ".git"];
const RUST: &[&str] = &["Cargo.toml"];
const OTHER: &[&str] = &[".git"];

fn cfg(name: &str, langs: &[&str], command: &str, args: &[&str], markers: &[&str]) -> ServerConfig {
    ServerConfig {
        name: name.to_string(),
        language_ids: langs.iter().map(|s| s.to_string()).collect(),
        command: command.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
        root_markers: markers.iter().map(|s| s.to_string()).collect(),
        initialization_options: None,
    }
}

fn with_formatter(mut c: ServerConfig) -> ServerConfig {
    c.initialization_options = Some(json!({ "provideFormatter": true }));
    c
}

/// Server alternatives grouped by language, each group in priority order.
fn groups() -> Vec<Vec<ServerConfig>> {
    let js = &["javascript", "jsx", "typescript", "tsx"];
    vec![
        vec![cfg("jdtls", &["java"], "jdtls", &["-data", DATA_DIR_ARG], JAVA)],
        vec![
            cfg("basedpyright", &["python"], "basedpyright-langserver", &["--stdio"], PYTHON),
            cfg("pyright", &["python"], "pyright-langserver", &["--stdio"], PYTHON),
            cfg("pylsp", &["python"], "pylsp", &[], PYTHON),
        ],
        vec![
            cfg("intelephense", &["php"], "intelephense", &["--stdio"], PHP),
            cfg("phpactor", &["php"], "phpactor", &["language-server"], PHP),
        ],
        vec![cfg("typescript-language-server", js, "typescript-language-server", &["--stdio"], JS)],
        vec![cfg("clangd", &["c", "cpp"], "clangd", &[], C)],
        vec![cfg("rust-analyzer", &["rust"], "rust-analyzer", &[], RUST)],
        vec![with_formatter(cfg(
            "vscode-json-language-server",
            &["json"],
            "vscode-json-language-server",
            &["--stdio"],
            OTHER,
        ))],
        vec![cfg("yaml-language-server", &["yaml"], "yaml-language-server", &["--stdio"], OTHER)],
        vec![cfg("bash-language-server", &["bash"], "bash-language-server", &["start"], OTHER)],
        vec![with_formatter(cfg(
            "vscode-html-language-server",
            &["html"],
            "vscode-html-language-server",
            &["--stdio"],
            OTHER,
        ))],
        vec![with_formatter(cfg(
            "vscode-css-language-server",
            &["css"],
            "vscode-css-language-server",
            &["--stdio"],
            OTHER,
        ))],
    ]
}

/// All built-in alternatives, installed or not.
pub fn known_servers() -> Vec<ServerConfig> {
    groups().into_iter().flatten().collect()
}

/// Per language group, the first alternative whose command is found on `PATH`.
pub fn default_servers() -> Vec<ServerConfig> {
    groups().into_iter().filter_map(|g| g.into_iter().find(|c| command_exists(&c.command))).collect()
}

fn is_executable(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else { return false };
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

/// Whether `command` resolves to an executable (directly if it contains a path separator, otherwise via `PATH`).
pub fn command_exists(command: &str) -> bool {
    find_command(command).is_some()
}

pub(crate) fn find_command(command: &str) -> Option<PathBuf> {
    if command.contains('/') || command.contains(std::path::MAIN_SEPARATOR) {
        let p = PathBuf::from(command);
        return is_executable(&p).then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(command);
        if is_executable(&cand) {
            return Some(cand);
        }
        #[cfg(windows)]
        for ext in ["exe", "cmd", "bat"] {
            let c = cand.with_extension(ext);
            if is_executable(&c) {
                return Some(c);
            }
        }
    }
    None
}

/// 64-bit FNV-1a hash.
pub(crate) fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Per-project data directory for a server (see [`DATA_DIR_ARG`]).
pub fn data_dir(server_name: &str, root: &Path) -> PathBuf {
    let hash = fnv1a(root.to_string_lossy().as_bytes());
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("ez").join(server_name).join(format!("{hash:016x}"))
}

/// Expand [`DATA_DIR_ARG`] placeholders in a server's arguments.
pub(crate) fn expand_args(config: &ServerConfig, root: &Path) -> Vec<String> {
    config
        .args
        .iter()
        .map(|a| {
            if a == DATA_DIR_ARG {
                let dir = data_dir(&config.name, root);
                let _ = std::fs::create_dir_all(&dir);
                dir.to_string_lossy().into_owned()
            } else {
                a.clone()
            }
        })
        .collect()
}

/// Project root for `file`: the nearest ancestor containing a root marker, else `workspace_root`.
/// If the file lies inside `workspace_root` and the workspace root itself contains a marker, the workspace root
/// wins, so that one server process serves the whole open project (e.g. a Cargo workspace or a monorepo).
pub(crate) fn find_root(file: &Path, markers: &[String], workspace_root: &Path) -> PathBuf {
    let has_marker = |dir: &Path| markers.iter().any(|m| dir.join(m).exists());
    if file.starts_with(workspace_root) && has_marker(workspace_root) {
        return workspace_root.to_path_buf();
    }
    let mut dir = file.parent();
    while let Some(d) = dir {
        if has_marker(d) {
            return d.to_path_buf();
        }
        dir = d.parent();
    }
    workspace_root.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_covers_languages() {
        let known = known_servers();
        for lang in [
            "rust",
            "java",
            "python",
            "php",
            "javascript",
            "jsx",
            "typescript",
            "tsx",
            "c",
            "cpp",
            "json",
            "yaml",
            "html",
            "css",
            "bash",
        ] {
            assert!(known.iter().any(|c| c.language_ids.iter().any(|l| l == lang)), "{lang}");
        }
    }

    #[test]
    fn root_detection() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws");
        let sub = ws.join("proj/src");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(ws.join("proj/Cargo.toml"), "").unwrap();
        let markers = vec!["Cargo.toml".to_string()];
        let file = sub.join("main.rs");
        assert_eq!(find_root(&file, &markers, &ws), ws.join("proj"));
        std::fs::write(ws.join("Cargo.toml"), "").unwrap();
        assert_eq!(find_root(&file, &markers, &ws), ws);
        let none = vec!["nothing-here.xyz".to_string()];
        assert_eq!(find_root(&file, &none, &ws), ws);
    }

    #[test]
    fn data_dir_stable() {
        let a = data_dir("jdtls", Path::new("/x/y"));
        assert_eq!(a, data_dir("jdtls", Path::new("/x/y")));
        assert_ne!(a, data_dir("jdtls", Path::new("/x/z")));
        assert!(a.to_string_lossy().contains("ez"));
    }
}
