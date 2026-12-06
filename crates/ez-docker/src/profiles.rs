//! Environment profiles: named sets of environment variables applied to terminals, tasks, debug
//! sessions and compose commands.
//!
//! Profiles are not Docker-specific; they live in this crate because compose is their main
//! consumer besides plain env injection, and to share the [`crate::dotenv`] parser. Remembering
//! the active profile is UI state and is left to the caller.
//!
//! File: `<workspace>/.ez/profiles.toml`
//!
//! ```toml
//! default = "dev"                      # optional; must name a profile
//!
//! [profile.dev]
//! description = "Local development"    # optional
//! env_files = [".env", ".env.dev"]     # relative to the workspace; missing files are warnings
//! env = { RUST_LOG = "debug", PATH = "${PATH}:./bin" }
//! compose_files = ["compose.yaml", "compose.dev.yaml"]
//! compose_profiles = ["debug"]
//!
//! [profile.prod]
//! env_files = [".env", ".env.prod"]
//! ```
//!
//! Resolution order (later sources override earlier ones, keeping the first position of a key):
//! each `env_files` entry in order, then the inline `env` table. `${VAR}` references in env files
//! see the keys loaded so far, then the process environment (see [`crate::dotenv`]). Inline `env`
//! values are expanded the same way, against the env files and the process environment but not
//! against each other (TOML tables are unordered).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use serde::Deserialize;

use crate::{Result, dotenv};

/// Path of the profiles file relative to the workspace root.
pub const PROFILES_FILE: &str = ".ez/profiles.toml";

/// One `[profile.<name>]` table as written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_files: Vec<String>,
    #[serde(default)]
    pub compose_files: Vec<String>,
    #[serde(default)]
    pub compose_profiles: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    profile: BTreeMap<String, Profile>,
}

/// The profiles of one workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profiles {
    root: PathBuf,
    default: Option<String>,
    profiles: BTreeMap<String, Profile>,
}

/// A profile with its env files read and merged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedProfile {
    pub name: String,
    /// Final variables, without duplicates, in first-definition order.
    pub env: Vec<(String, String)>,
    /// Absolute compose files (empty: let compose discovery decide).
    pub compose_files: Vec<PathBuf>,
    pub compose_profiles: Vec<String>,
    /// Non-fatal problems, e.g. a missing env file.
    pub warnings: Vec<String>,
}

impl ResolvedProfile {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

fn set(env: &mut Vec<(String, String)>, k: String, v: String) {
    match env.iter_mut().find(|(ek, _)| *ek == k) {
        Some(slot) => slot.1 = v,
        None => env.push((k, v)),
    }
}

impl Profiles {
    /// `<workspace>/.ez/profiles.toml`.
    pub fn path(workspace: &Path) -> PathBuf {
        workspace.join(PROFILES_FILE)
    }

    /// Load the workspace's profiles; a missing file gives an empty set.
    pub fn load(workspace: &Path) -> Result<Profiles> {
        let path = Profiles::path(workspace);
        match std::fs::read_to_string(&path) {
            Ok(src) => Profiles::parse(workspace, &src).with_context(|| format!("{}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(Profiles { root: workspace.to_path_buf(), ..Profiles::default() })
            }
            Err(e) => Err(anyhow!(e).context(format!("cannot read {}", path.display()))),
        }
    }

    /// Parse profiles text for `workspace` (paths are resolved against it).
    pub fn parse(workspace: &Path, src: &str) -> Result<Profiles> {
        let file: File = toml::from_str(src)?;
        if let Some(d) = &file.default
            && !file.profile.contains_key(d)
        {
            bail!("default profile `{d}` is not defined");
        }
        Ok(Profiles { root: workspace.to_path_buf(), default: file.default, profiles: file.profile })
    }

    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    /// Profile names, sorted.
    pub fn names(&self) -> Vec<&str> {
        self.profiles.keys().map(String::as_str).collect()
    }

    /// The `default = "..."` profile, if set.
    pub fn default_name(&self) -> Option<&str> {
        self.default.as_deref()
    }

    pub fn get(&self, name: &str) -> Option<&Profile> {
        self.profiles.get(name)
    }

    /// Read the profile's env files and merge everything (see the module docs for the order).
    pub fn resolve(&self, name: &str) -> Result<ResolvedProfile> {
        let p = self.profiles.get(name).ok_or_else(|| anyhow!("E492: Unknown profile: {name}"))?;
        let mut env: Vec<(String, String)> = Vec::new();
        let mut warnings = Vec::new();
        for f in &p.env_files {
            let path = self.root.join(f);
            if !path.is_file() {
                warnings.push(format!("env file not found: {f}"));
                continue;
            }
            for (k, v) in dotenv::load(&path, &env)? {
                set(&mut env, k, v);
            }
        }
        let base = env.clone();
        let lookup = |k: &str| {
            base.iter().rev().find(|(bk, _)| bk == k).map(|(_, v)| v.clone()).or_else(|| std::env::var(k).ok())
        };
        for (k, v) in &p.env {
            set(&mut env, k.clone(), dotenv::expand(v, &lookup));
        }
        Ok(ResolvedProfile {
            name: name.to_string(),
            env,
            compose_files: p.compose_files.iter().map(|f| self.root.join(f)).collect(),
            compose_profiles: p.compose_profiles.clone(),
            warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_order_and_expansion() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".ez")).unwrap();
        std::fs::write(root.join(".env"), "A=base\nB=base\nHOST=localhost\nURL=http://${HOST}:${PORT:-80}\n").unwrap();
        std::fs::write(root.join(".env.dev"), "B=dev\nC=$A-dev\nPORT=8080\nURL2=http://$HOST:$PORT\n").unwrap();
        std::fs::write(
            root.join(".ez/profiles.toml"),
            r#"
default = "dev"

[profile.dev]
description = "Local"
env_files = [".env", ".env.dev", ".env.missing"]
env = { C = "inline", D = "${B}+${A}", RUST_LOG = "debug" }
compose_files = ["compose.yaml", "compose.dev.yaml"]
compose_profiles = ["debug"]

[profile.bare]
"#,
        )
        .unwrap();
        let profiles = Profiles::load(root).unwrap();
        assert_eq!(profiles.names(), ["bare", "dev"]);
        assert_eq!(profiles.default_name(), Some("dev"));
        assert_eq!(profiles.get("dev").unwrap().description.as_deref(), Some("Local"));

        let r = profiles.resolve("dev").unwrap();
        let keys: Vec<&str> = r.env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["A", "B", "HOST", "URL", "C", "PORT", "URL2", "D", "RUST_LOG"]);
        assert_eq!(r.get("A"), Some("base"));
        assert_eq!(r.get("B"), Some("dev"));
        // PORT was not defined yet when .env was read.
        assert_eq!(r.get("URL"), Some("http://localhost:80"));
        assert_eq!(r.get("URL2"), Some("http://localhost:8080"));
        // Inline env overrides files and expands against them.
        assert_eq!(r.get("C"), Some("inline"));
        assert_eq!(r.get("D"), Some("dev+base"));
        assert_eq!(r.compose_files, [root.join("compose.yaml"), root.join("compose.dev.yaml")]);
        assert_eq!(r.compose_profiles, ["debug"]);
        assert_eq!(r.warnings.len(), 1);
        assert!(r.warnings[0].contains(".env.missing"));

        let bare = profiles.resolve("bare").unwrap();
        assert!(bare.env.is_empty() && bare.compose_files.is_empty());
        assert!(profiles.resolve("nope").unwrap_err().to_string().contains("nope"));
    }

    #[test]
    fn missing_file_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let p = Profiles::load(dir.path()).unwrap();
        assert!(p.is_empty() && p.default_name().is_none());
        assert!(Profiles::parse(dir.path(), "default = \"x\"\n").is_err());
        assert!(Profiles::parse(dir.path(), "[profile.a]\nenvv = {}\n").is_err());
    }
}
