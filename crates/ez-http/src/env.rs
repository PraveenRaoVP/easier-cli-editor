//! Environments: `http-client.env.json`, `http-client.private.env.json`, `.ez/http-env.toml`,
//! VS Code `rest-client.environmentVariables`, and `.env` files for `{{$dotenv NAME}}`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::HttpError;

/// JetBrains-style public environment file.
pub const ENV_FILE: &str = "http-client.env.json";
/// JetBrains-style private environment file (secrets; merged over the public one).
pub const PRIVATE_ENV_FILE: &str = "http-client.private.env.json";
/// ez-native TOML environment file, relative to a directory: `.ez/http-env.toml`.
pub const TOML_ENV_FILE: &str = ".ez/http-env.toml";

/// Name of the section whose variables apply to every environment (VS Code REST Client).
const SHARED: &str = "$shared";

/// Variables available to a request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    /// Selected environment name, if any.
    pub name: Option<String>,
    /// Environment variables (`$shared` merged under the selected environment). Nested JSON
    /// objects are also flattened to dotted keys (`auth.user`).
    pub variables: BTreeMap<String, String>,
    /// Values from `.env` files, for `{{$dotenv NAME}}`.
    pub dotenv: BTreeMap<String, String>,
}

impl Environment {
    /// An environment from plain variables (no files involved).
    pub fn from_vars<I, K, V>(vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        Environment {
            name: None,
            variables: vars.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
            dotenv: BTreeMap::new(),
        }
    }
}

/// Directories searched for environment files, farthest (workspace root) first: the request
/// file's directory and its ancestors up to and including `workspace`. When the file is outside
/// the workspace only its own directory and the workspace root are used.
fn search_dirs(workspace: &Path, file: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = file.and_then(Path::parent) {
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        if dir.starts_with(workspace) {
            let mut cur = Some(dir);
            while let Some(d) = cur {
                dirs.push(d.to_path_buf());
                if d == workspace {
                    break;
                }
                cur = d.parent();
            }
        } else {
            dirs.push(dir.to_path_buf());
        }
    }
    if !dirs.iter().any(|d| d == workspace) {
        dirs.push(workspace.to_path_buf());
    }
    dirs.reverse();
    dirs
}

/// One environment file's content: env name -> flattened vars.
type EnvSet = BTreeMap<String, BTreeMap<String, String>>;

/// Existing environment files that apply to `file`, in merge order (later wins).
pub fn environment_files(workspace: &Path, file: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let vscode = workspace.join(".vscode").join("settings.json");
    if vscode.is_file() {
        out.push(vscode);
    }
    for dir in search_dirs(workspace, file) {
        for name in [TOML_ENV_FILE, ENV_FILE, PRIVATE_ENV_FILE] {
            let p = dir.join(name);
            if p.is_file() {
                out.push(p);
            }
        }
    }
    out
}

fn is_private(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == PRIVATE_ENV_FILE)
}

fn read_env_file(path: &Path) -> Result<EnvSet, HttpError> {
    let text = std::fs::read_to_string(path).map_err(|e| HttpError::io(path, e))?;
    let bad = |m: String| HttpError::Parse(format!("{}: {m}", path.display()));
    let root: Value = if path.extension().is_some_and(|e| e == "toml") {
        let t: toml::Table = toml::from_str(&text).map_err(|e| bad(e.to_string()))?;
        serde_json::to_value(t).map_err(|e| bad(e.to_string()))?
    } else if path.file_name().is_some_and(|n| n == "settings.json") {
        let v: Value = serde_json::from_str(&strip_jsonc(&text)).map_err(|e| bad(e.to_string()))?;
        v.get("rest-client.environmentVariables").cloned().unwrap_or(Value::Object(Default::default()))
    } else {
        serde_json::from_str(&text).map_err(|e| bad(e.to_string()))?
    };
    let Value::Object(envs) = root else { return Err(bad("expected an object of environments".into())) };
    let mut set = EnvSet::new();
    for (name, vars) in envs {
        let mut flat = BTreeMap::new();
        if let Value::Object(map) = vars {
            for (k, v) in map {
                flatten(&k, &v, &mut flat);
            }
        }
        set.insert(name, flat);
    }
    Ok(set)
}

fn flatten(key: &str, v: &Value, out: &mut BTreeMap<String, String>) {
    match v {
        Value::String(s) => {
            out.insert(key.to_string(), s.clone());
        }
        Value::Null => {
            out.insert(key.to_string(), String::new());
        }
        Value::Object(map) => {
            out.insert(key.to_string(), v.to_string());
            for (k, child) in map {
                flatten(&format!("{key}.{k}"), child, out);
            }
        }
        other => {
            out.insert(key.to_string(), other.to_string());
        }
    }
}

/// Remove `//` and `/* */` comments and trailing commas from JSONC (VS Code settings).
fn strip_jsonc(text: &str) -> String {
    let b: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 1;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        } else if c == ',' {
            let mut j = i + 1;
            while j < b.len() && b[j].is_whitespace() {
                j += 1;
            }
            if !matches!(b.get(j), Some('}') | Some(']')) {
                out.push(c);
            }
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// Names of all environments defined for `file` (sorted, `$shared` excluded). Unreadable files
/// are skipped.
pub fn environments(workspace: &Path, file: &Path) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for path in environment_files(workspace, Some(file)) {
        if let Ok(set) = read_env_file(&path) {
            names.extend(set.into_keys().filter(|k| k != SHARED));
        }
    }
    names.into_iter().collect()
}

/// Load the variables for `file` in environment `name` (`None`: only `$shared` and `.env`).
///
/// Merge order, later wins: `$shared` sections of all files, then the selected environment of
/// all files. Within each group files are applied workspace-root first, nearest directory last,
/// and a private file after its public sibling.
pub fn load_environment(workspace: &Path, file: Option<&Path>, name: Option<&str>) -> Result<Environment, HttpError> {
    let files = environment_files(workspace, file);
    let mut public = Vec::new();
    let mut private = Vec::new();
    for path in &files {
        let set = read_env_file(path)?;
        if is_private(path) { private.push(set) } else { public.push(set) }
    }
    let mut vars = BTreeMap::new();
    let sections: Vec<&str> = std::iter::once(SHARED).chain(name).collect();
    let mut found = name.is_none();
    for section in sections {
        for set in public.iter().chain(private.iter()) {
            if let Some(v) = set.get(section) {
                found |= Some(section) == name;
                vars.extend(v.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
        }
    }
    if !found {
        return Err(HttpError::Parse(format!("unknown environment `{}`", name.unwrap_or_default())));
    }
    let dotenv_dir = file.and_then(Path::parent).unwrap_or(workspace);
    Ok(Environment { name: name.map(str::to_string), variables: vars, dotenv: load_dotenv(dotenv_dir, workspace) })
}

/// `.env` values for requests in `dir`: `.env` files from `workspace` down to `dir`, nearer
/// files overriding. Supports `KEY=value`, `export KEY=value`, quotes and `#` comments.
pub fn load_dotenv(dir: &Path, workspace: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for d in search_dirs(workspace, Some(&dir.join("x"))) {
        let Ok(text) = std::fs::read_to_string(d.join(".env")) else { continue };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            let v = if v.len() >= 2
                && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
            {
                let inner = &v[1..v.len() - 1];
                if v.starts_with('"') { inner.replace("\\n", "\n").replace("\\\"", "\"") } else { inner.to_string() }
            } else {
                v.split(" #").next().unwrap_or(v).trim().to_string()
            };
            out.insert(k.trim().to_string(), v);
        }
    }
    out
}
