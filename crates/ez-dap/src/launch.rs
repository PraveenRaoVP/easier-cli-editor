//! Launch configurations: `.ez/launch.toml`, `.vscode/launch.json`, variable substitution, synthesized
//! defaults and [`prepare`].

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::adapters::{Adapter, find_adapter};
use crate::jsonc::strip_jsonc;
use crate::{RequestType, StartOptions};

/// Location of ez launch configurations relative to the workspace root.
pub const LAUNCH_TOML: &str = ".ez/launch.toml";
/// VS Code launch configurations, read for compatibility.
pub const VSCODE_LAUNCH_JSON: &str = ".vscode/launch.json";

/// Keys that configure ez rather than the adapter; removed by [`prepare`].
const EZ_ONLY_KEYS: &[&str] = &["preLaunchTask", "postDebugTask", "presentation", "internalConsoleOptions"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    /// From `.ez/launch.toml` at this path.
    Ez(PathBuf),
    /// From `.vscode/launch.json` at this path.
    VsCode(PathBuf),
    /// Synthesized by [`default_configs`].
    Default,
}

/// One launch configuration, before variable substitution.
#[derive(Debug, Clone)]
pub struct LaunchConfig {
    pub name: String,
    /// The `type` key: which adapter to use (see [`Adapter::types`]).
    pub adapter_type: String,
    pub request: RequestType,
    pub source: ConfigSource,
    /// `preLaunchTask`, for the UI to run first (e.g. through ez-tasks).
    pub pre_launch_task: Option<String>,
    /// Explanation for synthesized configs whose guesses the user should check (e.g. the program path).
    pub note: Option<String>,
    /// Every key of the configuration, including name/type/request, as JSON. This is what the adapter receives
    /// (after [`prepare`] substitutes variables and drops ez-only keys).
    pub body: Map<String, Value>,
}

impl LaunchConfig {
    /// Build from a JSON object; `type` and `name` are required, `request` defaults to "launch".
    pub fn from_json(mut body: Map<String, Value>, source: ConfigSource) -> Result<LaunchConfig, String> {
        let name =
            body.get("name").and_then(Value::as_str).map(str::to_string).ok_or("configuration without a name")?;
        let adapter_type = body
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("configuration {name:?}: missing type"))?;
        let request = match body.get("request") {
            None => RequestType::Launch,
            Some(Value::String(s)) => RequestType::parse(s).ok_or_else(|| {
                format!("configuration {name:?}: request must be \"launch\" or \"attach\", not {s:?}")
            })?,
            Some(other) => return Err(format!("configuration {name:?}: invalid request {other}")),
        };
        body.insert("request".into(), Value::String(request.as_str().into()));
        let pre_launch_task = body.get("preLaunchTask").and_then(Value::as_str).map(str::to_string);
        Ok(LaunchConfig { name, adapter_type, request, source, pre_launch_task, note: None, body })
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.body.get(key).and_then(Value::as_str)
    }

    pub fn program(&self) -> Option<&str> {
        self.get_str("program")
    }
}

/// Configurations from `.ez/launch.toml` followed by `.vscode/launch.json`, plus one error message per file that
/// could not be read or parsed (or per invalid configuration).
pub fn load_configs(workspace: &Path) -> (Vec<LaunchConfig>, Vec<String>) {
    let mut configs = Vec::new();
    let mut errors = Vec::new();
    type Parser = fn(&str, &Path) -> Result<Vec<LaunchConfig>, String>;
    let files: [(&str, Parser); 2] = [(LAUNCH_TOML, parse_launch_toml), (VSCODE_LAUNCH_JSON, parse_launch_json)];
    for (rel, parse) in files {
        let path = workspace.join(rel);
        match fs::read_to_string(&path) {
            Ok(text) => match parse(&text, &path) {
                Ok(c) => configs.extend(c),
                Err(e) => errors.push(format!("{}: {e}", path.display())),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    }
    (configs, errors)
}

/// Parse `.ez/launch.toml` text: `[[configuration]]` tables (see the crate docs).
pub fn parse_launch_toml(text: &str, path: &Path) -> Result<Vec<LaunchConfig>, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (key, value) in table {
        if key != "configuration" {
            return Err(format!("unknown top-level key {key:?} (expected [[configuration]] tables)"));
        }
        let toml::Value::Array(items) = value else {
            return Err("`configuration` must be an array of tables: write [[configuration]]".into());
        };
        for item in items {
            let json = serde_json::to_value(&item).map_err(|e| e.to_string())?;
            let Value::Object(obj) = json else { return Err("each [[configuration]] must be a table".into()) };
            out.push(LaunchConfig::from_json(obj, ConfigSource::Ez(path.to_path_buf()))?);
        }
    }
    Ok(out)
}

/// Parse `.vscode/launch.json` text (comments and trailing commas allowed). Compounds are ignored.
pub fn parse_launch_json(text: &str, path: &Path) -> Result<Vec<LaunchConfig>, String> {
    let v: Value = serde_json::from_str(&strip_jsonc(text)).map_err(|e| e.to_string())?;
    let list = v.get("configurations").and_then(Value::as_array).ok_or("no \"configurations\" array")?;
    list.iter()
        .map(|c| match c {
            Value::Object(o) => LaunchConfig::from_json(o.clone(), ConfigSource::VsCode(path.to_path_buf())),
            _ => Err("configurations must be objects".to_string()),
        })
        .collect()
}

/// Values for `${…}` substitution.
#[derive(Debug, Clone, Default)]
pub struct SubstVars {
    pub workspace_folder: PathBuf,
    /// The file in the active editor, if any.
    pub file: Option<PathBuf>,
    /// 0-based cursor line in that file (`${lineNumber}` is 1-based).
    pub line: Option<usize>,
}

impl SubstVars {
    pub fn new(workspace_folder: &Path, file: Option<&Path>) -> Self {
        Self { workspace_folder: workspace_folder.to_path_buf(), file: file.map(Path::to_path_buf), line: None }
    }

    fn lookup(&self, name: &str) -> Result<String, String> {
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let file = || self.file.as_deref().ok_or_else(|| format!("${{{name}}} needs an open file"));
        Ok(match name {
            "workspaceFolder" | "workspaceRoot" => s(&self.workspace_folder),
            "workspaceFolderBasename" => {
                self.workspace_folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            }
            "file" => s(file()?),
            "relativeFile" => {
                let f = file()?;
                s(f.strip_prefix(&self.workspace_folder).unwrap_or(f))
            }
            "fileBasename" => file()?.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            "fileBasenameNoExtension" => {
                file()?.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            }
            "fileDirname" => file()?.parent().map(s).unwrap_or_default(),
            "fileExtname" => file()?.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default(),
            "lineNumber" => match self.line {
                Some(l) => (l + 1).to_string(),
                None => return Err("${lineNumber} needs a cursor position".into()),
            },
            "cwd" => std::env::current_dir().map(|d| s(&d)).unwrap_or_default(),
            "userHome" => dirs::home_dir().map(|d| s(&d)).unwrap_or_default(),
            "pathSeparator" => std::path::MAIN_SEPARATOR.to_string(),
            _ => {
                if let Some(var) = name.strip_prefix("env:") {
                    return Ok(std::env::var(var).unwrap_or_default());
                }
                if name.starts_with("input:") || name.starts_with("command:") || name.starts_with("config:") {
                    return Err(format!("${{{name}}} is not supported by ez; replace it with a literal value"));
                }
                return Err(format!("unknown variable ${{{name}}}"));
            }
        })
    }
}

/// Replace every `${…}` in `s`. Unknown and unsupported variables are errors.
pub fn substitute(s: &str, vars: &SubstVars) -> Result<String, String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(j) = after.find('}') else {
            return Err(format!("unterminated variable in {s:?}"));
        };
        out.push_str(&vars.lookup(&after[..j])?);
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// [`substitute`] applied to every string inside `v` (object keys are left alone).
pub fn substitute_value(v: &Value, vars: &SubstVars) -> Result<Value, String> {
    Ok(match v {
        Value::String(s) => Value::String(substitute(s, vars)?),
        Value::Array(a) => Value::Array(a.iter().map(|x| substitute_value(x, vars)).collect::<Result<_, _>>()?),
        Value::Object(o) => Value::Object(
            o.iter().map(|(k, x)| Ok((k.clone(), substitute_value(x, vars)?))).collect::<Result<_, String>>()?,
        ),
        other => other.clone(),
    })
}

/// Merge VS Code's per-OS section for this platform into the top level and drop all of them.
fn merge_os_section(body: &mut Map<String, Value>) {
    let ours = if cfg!(target_os = "macos") {
        "osx"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    };
    let section = body.get(ours).cloned();
    for os in ["linux", "osx", "windows"] {
        body.remove(os);
    }
    if let Some(Value::Object(o)) = section {
        body.extend(o);
    }
}

/// Translate MS cpptools (`cppdbg`) keys to their common equivalents.
fn cpptools_compat(body: &mut Map<String, Value>) {
    if body.get("type").and_then(Value::as_str) != Some("cppdbg") {
        return;
    }
    if body.get("MIMode").and_then(Value::as_str) == Some("lldb") {
        body.insert("type".into(), Value::String("lldb-dap".into()));
    }
    if let Some(Value::Array(list)) = body.remove("environment")
        && !body.contains_key("env")
    {
        let env: Map<String, Value> = list
            .iter()
            .filter_map(|e| Some((e.get("name")?.as_str()?.to_string(), e.get("value").cloned().unwrap_or_default())))
            .collect();
        body.insert("env".into(), Value::Object(env));
    }
    if let Some(stop) = body.remove("stopAtEntry") {
        body.entry("stopOnEntry").or_insert(stop);
    }
}

/// Turn a launch configuration into [`StartOptions`]: pick and resolve the adapter, substitute variables, drop
/// ez-only keys and adapt the arguments to the adapter's dialect. Errors are user-facing messages (missing adapter
/// with install hint, unsupported variable, …). Breakpoints are left empty for the caller to fill in.
pub fn prepare(config: &LaunchConfig, vars: &SubstVars, adapters: &[Adapter]) -> Result<StartOptions, String> {
    let workspace = &vars.workspace_folder;
    let mut body = config.body.clone();
    merge_os_section(&mut body);
    cpptools_compat(&mut body);
    let ty = body.get("type").and_then(Value::as_str).unwrap_or(&config.adapter_type).to_string();
    let adapter =
        find_adapter(adapters, &ty, workspace).ok_or_else(|| format!("no debug adapter for type \"{ty}\""))?;
    let connection = adapter.resolve(workspace)?;
    for k in EZ_ONLY_KEYS {
        body.remove(*k);
    }
    let Value::Object(mut body) =
        substitute_value(&Value::Object(body), vars).map_err(|e| format!("configuration {:?}: {e}", config.name))?
    else {
        unreachable!("substitution preserves objects")
    };
    adapter.normalize(&mut body);
    let cwd = body
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| workspace.clone());
    let mut opts = StartOptions::new(adapter.id, connection, config.request, Value::Object(body));
    opts.cwd = Some(cwd);
    Ok(opts)
}

fn synth(name: &str, body: Value, note: Option<String>) -> LaunchConfig {
    let Value::Object(obj) = body else { unreachable!("synthesized configs are objects") };
    let mut obj = obj;
    obj.insert("name".into(), Value::String(name.into()));
    let mut c = LaunchConfig::from_json(obj, ConfigSource::Default).expect("synthesized config is valid");
    c.note = note;
    c
}

/// The first of `types` whose adapter is available, else the first.
fn preferred_type<'a>(types: &[&'a str], adapters: &[Adapter], workspace: &Path) -> &'a str {
    types
        .iter()
        .copied()
        .find(|t| find_adapter(adapters, t, workspace).is_some_and(|a| a.available(workspace)))
        .unwrap_or(types[0])
}

/// The binary Cargo builds for the package that owns `file` (or the workspace root package): the first `[[bin]]`
/// name, else the package name.
fn cargo_binary(file: Option<&Path>, workspace: &Path) -> Option<String> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(f) = file {
        let mut d = f.parent();
        while let Some(dir) = d {
            dirs.push(dir.to_path_buf());
            if dir == workspace || !dir.starts_with(workspace) {
                break;
            }
            d = dir.parent();
        }
    }
    dirs.push(workspace.to_path_buf());
    for dir in dirs {
        let Ok(text) = fs::read_to_string(dir.join("Cargo.toml")) else { continue };
        let Ok(t) = toml::from_str::<toml::Table>(&text) else { continue };
        let bin = t
            .get("bin")
            .and_then(|b| b.as_array())
            .and_then(|a| a.first())
            .and_then(|b| b.get("name"))
            .and_then(|n| n.as_str());
        let pkg = t.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str());
        if let Some(name) = bin.or(pkg) {
            return Some(name.to_string());
        }
    }
    None
}

/// Sensible configurations when the project defines none, for the language of the active file (ez language ids:
/// "c", "cpp", "rust", "python", "javascript", "typescript", "jsx", "tsx", "php"). The program path is a guess:
///
/// * Rust: `${workspaceFolder}/target/debug/<bin>` where `<bin>` is the first `[[bin]]` or the package name of the
///   nearest `Cargo.toml` (build with `cargo build` first).
/// * C/C++: `${workspaceFolder}/a.out` when there is a Makefile or CMakeLists.txt (with a note to adjust it), else
///   `${fileDirname}/${fileBasenameNoExtension}` (the output of `cc -g file.c -o file`).
/// * Python: the current file with debugpy, plus attaching to `localhost:5678`.
/// * JavaScript/TypeScript: the current file with js-debug, plus attaching to port 9229.
/// * PHP: listening for Xdebug on port 9003, plus running the current script.
///
/// C-family configs use the first available of lldb-dap, gdb and codelldb. Other languages yield nothing.
pub fn default_configs(
    language: &str,
    file: Option<&Path>,
    workspace: &Path,
    adapters: &[Adapter],
) -> Vec<LaunchConfig> {
    match language {
        "rust" => {
            let ty = preferred_type(&["lldb-dap", "gdb", "codelldb"], adapters, workspace);
            let (program, note) = match cargo_binary(file, workspace) {
                Some(bin) => {
                    (format!("${{workspaceFolder}}/target/debug/{bin}"), "run `cargo build` first".to_string())
                }
                None => (
                    "${workspaceFolder}/target/debug/${workspaceFolderBasename}".to_string(),
                    "no package name found in Cargo.toml; set `program` in .ez/launch.toml".to_string(),
                ),
            };
            vec![synth(
                "Rust: debug binary",
                json!({ "type": ty, "request": "launch", "program": program, "args": [], "cwd": "${workspaceFolder}" }),
                Some(note),
            )]
        }
        "c" | "cpp" => {
            let ty = preferred_type(&["lldb-dap", "gdb", "codelldb"], adapters, workspace);
            let has_build =
                ["Makefile", "makefile", "GNUmakefile", "CMakeLists.txt"].iter().any(|f| workspace.join(f).is_file());
            let (program, note) = if has_build || file.is_none() {
                (
                    "${workspaceFolder}/a.out",
                    "guessed program path: set `program` to the binary your build produces in .ez/launch.toml",
                )
            } else {
                (
                    "${fileDirname}/${fileBasenameNoExtension}",
                    "build with debug info first, e.g. `cc -g file.c -o file`",
                )
            };
            vec![synth(
                "C/C++: debug program",
                json!({ "type": ty, "request": "launch", "program": program, "args": [], "cwd": "${workspaceFolder}" }),
                Some(note.to_string()),
            )]
        }
        "python" => {
            let mut v = Vec::new();
            if file.is_some() {
                v.push(synth(
                    "Python: current file",
                    json!({ "type": "debugpy", "request": "launch", "program": "${file}", "cwd": "${workspaceFolder}",
                            "console": "internalConsole", "justMyCode": true }),
                    None,
                ));
            }
            v.push(synth(
                "Python: attach to localhost:5678",
                json!({ "type": "debugpy", "request": "attach", "connect": { "host": "localhost", "port": 5678 } }),
                Some("start the program with `python -m debugpy --listen 5678 --wait-for-client …`".into()),
            ));
            v
        }
        "javascript" | "typescript" | "jsx" | "tsx" => {
            let mut v = Vec::new();
            if file.is_some() {
                v.push(synth(
                    "Node: current file",
                    json!({ "type": "pwa-node", "request": "launch", "program": "${file}", "cwd": "${workspaceFolder}" }),
                    None,
                ));
            }
            v.push(synth(
                "Node: attach to port 9229",
                json!({ "type": "pwa-node", "request": "attach", "port": 9229 }),
                Some("start node with --inspect".into()),
            ));
            v
        }
        "php" => {
            let mut v = vec![synth(
                "PHP: listen for Xdebug",
                json!({ "type": "php", "request": "launch", "port": 9003 }),
                Some("needs Xdebug with xdebug.mode=debug and xdebug.start_with_request=yes".into()),
            )];
            if file.is_some() {
                v.push(synth(
                    "PHP: current script",
                    json!({ "type": "php", "request": "launch", "program": "${file}", "cwd": "${fileDirname}",
                            "port": 0, "runtimeArgs": ["-dxdebug.start_with_request=yes"] }),
                    None,
                ));
            }
            v
        }
        _ => Vec::new(),
    }
}

const STARTER: &str = r#"# ez debug configurations. Each [[configuration]] appears in the debug picker.
#
# Required keys: name, type. `request` is "launch" (default) or "attach".
# Every other key is passed to the debug adapter as-is (camelCase, as the adapter documents it),
# except preLaunchTask, which names a task to run first.
#
# Variables: ${workspaceFolder} ${workspaceFolderBasename} ${file} ${relativeFile} ${fileBasename}
#            ${fileBasenameNoExtension} ${fileDirname} ${fileExtname} ${lineNumber} ${userHome} ${env:NAME}
#
# Adapter types: lldb-dap (C/C++/Rust), gdb (gdb 14+), codelldb, debugpy (Python),
#                pwa-node (JavaScript/TypeScript, vscode-js-debug), php (Xdebug).

# --- Rust / C / C++ with lldb-dap -------------------------------------------
# [[configuration]]
# name = "Debug binary"
# type = "lldb-dap"
# program = "${workspaceFolder}/target/debug/my-app"
# args = []
# cwd = "${workspaceFolder}"
# env = { RUST_BACKTRACE = "1" }
# stopOnEntry = false
# preLaunchTask = "cargo build"

# --- C with gdb --------------------------------------------------------------
# [[configuration]]
# name = "gdb: a.out"
# type = "gdb"
# program = "${workspaceFolder}/a.out"
# stopOnEntry = true            # becomes stopAtBeginningOfMainSubprogram

# --- Attach to a running process ---------------------------------------------
# [[configuration]]
# name = "Attach"
# type = "lldb-dap"
# request = "attach"
# pid = 12345

# --- Python ------------------------------------------------------------------
# [[configuration]]
# name = "Python: current file"
# type = "debugpy"
# program = "${file}"
# args = []
# justMyCode = true

# [[configuration]]
# name = "Python: module"
# type = "debugpy"
# module = "my_package.main"

# --- Node.js -----------------------------------------------------------------
# [[configuration]]
# name = "Node: current file"
# type = "pwa-node"
# program = "${file}"

# --- PHP (Xdebug) ------------------------------------------------------------
# [[configuration]]
# name = "Listen for Xdebug"
# type = "php"
# port = 9003
"#;

/// Create `<workspace>/.ez/launch.toml` with commented examples. Fails with `AlreadyExists` if the file exists.
pub fn write_starter_config(workspace: &Path) -> std::io::Result<PathBuf> {
    let path = workspace.join(LAUNCH_TOML);
    if path.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} already exists", path.display()),
        ));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(&path, STARTER)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin_adapters;

    #[test]
    fn toml_configs() {
        let text = r#"
[[configuration]]
name = "Debug ez"
type = "lldb-dap"
program = "${workspaceFolder}/target/debug/ez"
args = ["--x", "${file}"]
env = { RUST_LOG = "debug" }
stopOnEntry = true
preLaunchTask = "cargo build"
initCommands = ["a"]

[[configuration]]
name = "Attach"
type = "gdb"
request = "attach"
pid = 42
"#;
        let c = parse_launch_toml(text, Path::new("/w/.ez/launch.toml")).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].name, "Debug ez");
        assert_eq!(c[0].adapter_type, "lldb-dap");
        assert_eq!(c[0].request, RequestType::Launch);
        assert_eq!(c[0].pre_launch_task.as_deref(), Some("cargo build"));
        assert_eq!(c[0].body["initCommands"], json!(["a"]));
        assert_eq!(c[0].body["env"], json!({ "RUST_LOG": "debug" }));
        assert_eq!(c[1].request, RequestType::Attach);
        assert_eq!(c[1].body["pid"], json!(42));
    }

    #[test]
    fn toml_errors() {
        let p = Path::new("x");
        assert!(parse_launch_toml("[[configurations]]\nname='a'\ntype='gdb'", p).unwrap_err().contains("unknown"));
        assert!(parse_launch_toml("[[configuration]]\nname='a'", p).unwrap_err().contains("missing type"));
        assert!(parse_launch_toml("[[configuration]]\nname='a'\ntype='gdb'\nrequest='run'", p).is_err());
        assert!(parse_launch_toml("", p).unwrap().is_empty());
        assert!(STARTER.lines().all(|l| l.is_empty() || l.starts_with('#')));
        assert!(parse_launch_toml(STARTER, p).unwrap().is_empty());
        // The commented examples are valid once uncommented.
        let uncommented: String = STARTER
            .lines()
            .filter(|l| l.starts_with("# ") && !l.starts_with("# ---"))
            .map(|l| &l[2..])
            .filter(|l| l.starts_with('[') || l.contains(" = "))
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = parse_launch_toml(&uncommented, p).unwrap();
        assert_eq!(parsed.len(), 7);
    }

    #[test]
    fn jsonc_configs() {
        let text = r#"{
  // VS Code style
  "version": "0.2.0",
  "configurations": [
    {
      "name": "cpp", "type": "cppdbg", "request": "launch",
      "program": "${workspaceFolder}/a.out", /* trailing comma next */
      "environment": [{ "name": "A", "value": "1" }],
      "stopAtEntry": true,
      "linux": { "MIMode": "gdb" },
    },
    { "name": "py", "type": "debugpy", "request": "launch", "program": "${file}" },
  ],
}"#;
        let c = parse_launch_json(text, Path::new("/w/.vscode/launch.json")).unwrap();
        assert_eq!(c.len(), 2);
        assert!(matches!(c[0].source, ConfigSource::VsCode(_)));
        let mut body = c[0].body.clone();
        merge_os_section(&mut body);
        cpptools_compat(&mut body);
        assert_eq!(body["MIMode"], json!("gdb"));
        assert_eq!(body["env"], json!({ "A": "1" }));
        assert_eq!(body["stopOnEntry"], json!(true));
        assert!(!body.contains_key("linux"));
    }

    #[test]
    fn substitution() {
        let vars = SubstVars {
            workspace_folder: PathBuf::from("/w/proj"),
            file: Some(PathBuf::from("/w/proj/src/main.rs")),
            line: Some(9),
        };
        let s = |t: &str| substitute(t, &vars);
        assert_eq!(s("${workspaceFolder}/x").unwrap(), "/w/proj/x");
        assert_eq!(s("${workspaceFolderBasename}").unwrap(), "proj");
        assert_eq!(s("${file}").unwrap(), "/w/proj/src/main.rs");
        assert_eq!(s("${relativeFile}").unwrap(), "src/main.rs");
        assert_eq!(s("${fileBasename}").unwrap(), "main.rs");
        assert_eq!(s("${fileBasenameNoExtension}").unwrap(), "main");
        assert_eq!(s("${fileDirname}").unwrap(), "/w/proj/src");
        assert_eq!(s("${fileExtname}").unwrap(), ".rs");
        assert_eq!(s("line ${lineNumber}").unwrap(), "line 10");
        assert_eq!(s("no vars $ {x}").unwrap(), "no vars $ {x}");
        // SAFETY: tests in this module do not read this variable concurrently.
        unsafe { std::env::set_var("EZ_DAP_TEST_VAR", "hello") };
        assert_eq!(s("${env:EZ_DAP_TEST_VAR}!").unwrap(), "hello!");
        assert_eq!(s("${env:EZ_DAP_SURELY_UNSET}").unwrap(), "");
        assert!(s("${input:pickProcess}").unwrap_err().contains("not supported"));
        assert!(s("${command:pickProcess}").is_err());
        assert!(s("${bogus}").unwrap_err().contains("unknown"));
        assert!(s("${file").is_err());
        let nofile = SubstVars::new(Path::new("/w"), None);
        assert!(substitute("${file}", &nofile).unwrap_err().contains("open file"));

        let v =
            substitute_value(&json!({ "a": ["${fileBasename}", 1, { "b": "${workspaceFolder}" }] }), &vars).unwrap();
        assert_eq!(v, json!({ "a": ["main.rs", 1, { "b": "/w/proj" }] }));
    }

    #[test]
    fn defaults() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let adapters = builtin_adapters();
        fs::write(ws.join("Cargo.toml"), "[package]\nname = \"hello\"\nversion = \"0.1.0\"\n").unwrap();
        let c = default_configs("rust", Some(&ws.join("src/main.rs")), ws, &adapters);
        assert_eq!(c[0].program(), Some("${workspaceFolder}/target/debug/hello"));
        assert_eq!(c[0].source, ConfigSource::Default);

        fs::create_dir_all(ws.join("crates/app")).unwrap();
        fs::write(ws.join("crates/app/Cargo.toml"), "[package]\nname=\"app\"\n[[bin]]\nname=\"appbin\"\n").unwrap();
        let c = default_configs("rust", Some(&ws.join("crates/app/src/main.rs")), ws, &adapters);
        assert_eq!(c[0].program(), Some("${workspaceFolder}/target/debug/appbin"));

        let c = default_configs("c", Some(&ws.join("main.c")), ws, &adapters);
        assert_eq!(c[0].program(), Some("${fileDirname}/${fileBasenameNoExtension}"));
        fs::write(ws.join("Makefile"), "all:\n").unwrap();
        let c = default_configs("c", Some(&ws.join("main.c")), ws, &adapters);
        assert_eq!(c[0].program(), Some("${workspaceFolder}/a.out"));
        assert!(c[0].note.is_some());

        let c = default_configs("python", Some(&ws.join("a.py")), ws, &adapters);
        assert_eq!(c[0].adapter_type, "debugpy");
        assert_eq!(c[1].request, RequestType::Attach);
        assert!(default_configs("markdown", None, ws, &adapters).is_empty());
    }

    #[test]
    fn starter_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_starter_config(dir.path()).unwrap();
        assert!(p.ends_with(".ez/launch.toml"));
        assert_eq!(write_starter_config(dir.path()).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        let (configs, errors) = load_configs(dir.path());
        assert!(configs.is_empty() && errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn load_both_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".ez")).unwrap();
        fs::create_dir_all(dir.path().join(".vscode")).unwrap();
        fs::write(dir.path().join(LAUNCH_TOML), "[[configuration]]\nname='a'\ntype='gdb'\n").unwrap();
        fs::write(
            dir.path().join(VSCODE_LAUNCH_JSON),
            "{ \"configurations\": [ { \"name\": \"b\", \"type\": \"x\" }, ] }",
        )
        .unwrap();
        let (configs, errors) = load_configs(dir.path());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(configs.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        fs::write(dir.path().join(LAUNCH_TOML), "[[configuration]\n").unwrap();
        let (configs, errors) = load_configs(dir.path());
        assert_eq!((configs.len(), errors.len()), (1, 1));
    }

    #[test]
    fn prepare_substitutes_and_drops_ez_keys() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let text = "[[configuration]]\nname='a'\ntype='java'\n";
        let c = &parse_launch_toml(text, Path::new("x")).unwrap()[0];
        let adapters = builtin_adapters();
        assert!(prepare(c, &SubstVars::new(ws, None), &adapters).unwrap_err().contains("jdtls"));
        let text = "[[configuration]]\nname='a'\ntype='nope'\n";
        let c = &parse_launch_toml(text, Path::new("x")).unwrap()[0];
        assert!(prepare(c, &SubstVars::new(ws, None), &adapters).unwrap_err().contains("no debug adapter"));
        if builtin_adapters().iter().any(|a| a.id == "gdb" && a.available(ws)) {
            let text = "[[configuration]]\nname='a'\ntype='gdb'\nprogram='${workspaceFolder}/a.out'\n\
                        preLaunchTask='build'\nstopOnEntry=true\n";
            let c = &parse_launch_toml(text, Path::new("x")).unwrap()[0];
            let o = prepare(c, &SubstVars::new(ws, None), &adapters).unwrap();
            assert_eq!(o.adapter_id, "gdb");
            assert_eq!(o.arguments["program"], json!(format!("{}/a.out", ws.display())));
            assert!(o.arguments.get("preLaunchTask").is_none());
            assert_eq!(o.arguments["stopAtBeginningOfMainSubprogram"], json!(true));
            let text = "[[configuration]]\nname='a'\ntype='gdb'\nprogram='${input:x}'\n";
            let c = &parse_launch_toml(text, Path::new("x")).unwrap()[0];
            assert!(prepare(c, &SubstVars::new(ws, None), &adapters).is_err());
        }
    }
}
