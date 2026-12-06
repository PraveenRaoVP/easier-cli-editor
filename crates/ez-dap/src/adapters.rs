//! Built-in debug adapter registry.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Map, Value};

use crate::Connection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    LldbDap,
    Gdb,
    CodeLldb,
    Debugpy,
    JsDebug,
    PhpDebug,
    Java,
}

/// A known debug adapter.
#[derive(Debug, Clone)]
pub struct Adapter {
    /// Stable id, also sent as `adapterID`: "lldb-dap", "gdb", "codelldb", "debugpy", "js-debug", "php-debug",
    /// "java".
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// Launch-config `type` values this adapter serves (VS Code names included).
    pub types: &'static [&'static str],
    /// ez language ids.
    pub languages: &'static [&'static str],
    /// How to install it, shown when [`Adapter::resolve`] fails.
    pub install_hint: &'static str,
    kind: Kind,
}

/// All built-in adapters, in preference order (earlier entries win when several serve the same `type`).
pub fn builtin_adapters() -> Vec<Adapter> {
    vec![
        Adapter {
            id: "lldb-dap",
            name: "LLDB (lldb-dap)",
            types: &["lldb-dap", "lldb-vscode", "lldb"],
            languages: &["c", "cpp", "rust"],
            install_hint: "install LLVM's lldb (it ships lldb-dap, formerly lldb-vscode), or set EZ_LLDB_DAP to its path",
            kind: Kind::LldbDap,
        },
        Adapter {
            id: "gdb",
            name: "GDB (native DAP, gdb 14+)",
            types: &["gdb", "cppdbg"],
            languages: &["c", "cpp", "rust"],
            install_hint: "install gdb 14 or newer built with Python support (it speaks DAP via `gdb -i dap`)",
            kind: Kind::Gdb,
        },
        Adapter {
            id: "codelldb",
            name: "CodeLLDB",
            types: &["codelldb", "lldb"],
            languages: &["c", "cpp", "rust"],
            install_hint: "download codelldb-<platform>.vsix from github.com/vadimcn/codelldb/releases, unzip it into \
                           <data dir>/ez/dap/codelldb (so extension/adapter/codelldb exists) or set EZ_CODELLDB",
            kind: Kind::CodeLldb,
        },
        Adapter {
            id: "debugpy",
            name: "Python (debugpy)",
            types: &["debugpy", "python"],
            languages: &["python"],
            install_hint: "pip install debugpy (into the project's .venv, or set EZ_DEBUGPY_PYTHON to an interpreter that \
                           has it)",
            kind: Kind::Debugpy,
        },
        Adapter {
            id: "js-debug",
            name: "JavaScript (vscode-js-debug)",
            types: &["pwa-node", "node", "js-debug", "pwa-chrome", "chrome", "pwa-msedge", "msedge"],
            languages: &["javascript", "typescript", "jsx", "tsx"],
            install_hint: "download js-debug-dap-<version>.tar.gz from github.com/microsoft/vscode-js-debug/releases and \
                           extract it into <data dir>/ez/dap (so js-debug/src/dapDebugServer.js exists), or set \
                           EZ_JS_DEBUG to dapDebugServer.js; node must be on PATH",
            kind: Kind::JsDebug,
        },
        Adapter {
            id: "php-debug",
            name: "PHP (Xdebug via vscode-php-debug)",
            types: &["php"],
            languages: &["php"],
            install_hint: "download php-debug-<version>.vsix from github.com/xdebug/vscode-php-debug/releases, unzip it \
                           into <data dir>/ez/dap/php-debug (so extension/out/phpDebug.js exists) or set EZ_PHP_DEBUG to \
                           phpDebug.js; node must be on PATH and Xdebug enabled in PHP",
            kind: Kind::PhpDebug,
        },
        Adapter {
            id: "java",
            name: "Java (java-debug)",
            types: &["java"],
            languages: &["java"],
            install_hint: "java-debug runs inside jdtls: the editor must load the java-debug plugin bundle into jdtls, \
                           ask it for a port with the `vscode.java.startDebugSession` command and connect with \
                           Connection::Tcp",
            kind: Kind::Java,
        },
    ]
}

/// The adapter for a launch-config `type`: the first available one, else the first that serves the type
/// (so that [`Adapter::resolve`] can explain how to install it).
pub fn find_adapter<'a>(adapters: &'a [Adapter], ty: &str, workspace: &Path) -> Option<&'a Adapter> {
    let mut matching = adapters.iter().filter(|a| a.types.contains(&ty) || a.id == ty).peekable();
    let first = *matching.peek()?;
    let found = matching.find(|a| a.resolve(workspace).is_ok());
    Some(found.unwrap_or(first))
}

/// `<data dir>/ez/dap`, where downloaded adapters are looked for (`~/.local/share/ez/dap` on Linux).
pub fn dap_data_dir() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("ez").join("dap"))
}

impl Adapter {
    /// Whether the adapter can be started right now.
    pub fn available(&self, workspace: &Path) -> bool {
        self.resolve(workspace).is_ok()
    }

    /// How to start the adapter, or why it cannot be started (with the install hint).
    pub fn resolve(&self, workspace: &Path) -> Result<Connection, String> {
        let missing = |what: &str| Err(format!("{}: {what} not found; {}", self.name, self.install_hint));
        let stdio = |command: String, args: &[&str]| Connection::Stdio {
            command,
            args: args.iter().map(|s| s.to_string()).collect(),
        };
        match self.kind {
            Kind::LldbDap => {
                let mut cands: Vec<String> = env_path("EZ_LLDB_DAP").into_iter().collect();
                cands.extend(["lldb-dap".to_string(), "lldb-vscode".to_string()]);
                cands.extend((14..=24).rev().flat_map(|v| [format!("lldb-dap-{v}"), format!("lldb-vscode-{v}")]));
                match cands.into_iter().find(|c| command_exists(c)) {
                    Some(c) => Ok(stdio(c, &[])),
                    None => missing("lldb-dap"),
                }
            }
            Kind::Gdb => {
                let Some(gdb) = find_command("gdb") else { return missing("gdb") };
                match gdb_major_version(&gdb) {
                    Some(v) if v >= 14 => Ok(stdio(gdb.to_string_lossy().into_owned(), &["-q", "-i", "dap"])),
                    Some(v) => Err(format!("{}: gdb {v} is too old for DAP; {}", self.name, self.install_hint)),
                    None => Err(format!("{}: could not determine the gdb version; {}", self.name, self.install_hint)),
                }
            }
            Kind::CodeLldb => {
                let found = env_path("EZ_CODELLDB")
                    .filter(|p| command_exists(p))
                    .or_else(|| find_command("codelldb").map(|p| p.to_string_lossy().into_owned()))
                    .or_else(|| {
                        data_file(&["codelldb/extension/adapter/codelldb", "codelldb/adapter/codelldb"])
                            .filter(|p| is_executable(p))
                            .map(|p| p.to_string_lossy().into_owned())
                    });
                match found {
                    Some(c) => Ok(Connection::SpawnTcp {
                        command: c,
                        args: vec!["--port".into(), "${port}".into()],
                        host: "127.0.0.1".into(),
                    }),
                    None => missing("codelldb"),
                }
            }
            Kind::Debugpy => match debugpy_python(workspace) {
                Some(py) => Ok(stdio(py, &["-m", "debugpy.adapter"])),
                None => missing("a Python interpreter with debugpy"),
            },
            Kind::JsDebug => {
                if !command_exists("node") {
                    return missing("node");
                }
                let script = env_path("EZ_JS_DEBUG")
                    .map(PathBuf::from)
                    .map(|p| if p.is_dir() { p.join("src/dapDebugServer.js") } else { p })
                    .filter(|p| p.is_file())
                    .or_else(|| data_file(&["js-debug/src/dapDebugServer.js"]));
                match script {
                    Some(s) => Ok(Connection::SpawnTcp {
                        command: "node".into(),
                        args: vec![s.to_string_lossy().into_owned(), "${port}".into(), "127.0.0.1".into()],
                        host: "127.0.0.1".into(),
                    }),
                    None => missing("dapDebugServer.js"),
                }
            }
            Kind::PhpDebug => {
                if !command_exists("node") {
                    return missing("node");
                }
                let script = env_path("EZ_PHP_DEBUG")
                    .map(PathBuf::from)
                    .map(|p| if p.is_dir() { p.join("out/phpDebug.js") } else { p })
                    .filter(|p| p.is_file())
                    .or_else(|| data_file(&["php-debug/extension/out/phpDebug.js", "php-debug/out/phpDebug.js"]));
                match script {
                    Some(s) => Ok(Connection::Stdio { command: "node".into(), args: vec![s.to_string_lossy().into()] }),
                    None => missing("phpDebug.js"),
                }
            }
            Kind::Java => Err(format!("{}: not available as a standalone adapter; {}", self.name, self.install_hint)),
        }
    }

    /// Adapt launch arguments to this adapter's dialect (env shape, stop-on-entry key, console, type names).
    pub(crate) fn normalize(&self, body: &mut Map<String, Value>) {
        // Common: env values must be strings.
        if let Some(Value::Object(env)) = body.get_mut("env") {
            for v in env.values_mut() {
                if !v.is_string() && !v.is_null() {
                    let s = match &*v {
                        Value::Bool(b) => b.to_string(),
                        Value::Number(n) => n.to_string(),
                        other => other.to_string(),
                    };
                    *v = Value::String(s);
                }
            }
        }
        match self.kind {
            Kind::LldbDap => {
                // Older lldb-dap versions only accept ["K=V", ...].
                if let Some(Value::Object(env)) = body.get("env") {
                    let list: Vec<Value> = env
                        .iter()
                        .map(|(k, v)| Value::String(format!("{k}={}", v.as_str().unwrap_or_default())))
                        .collect();
                    body.insert("env".into(), Value::Array(list));
                }
            }
            Kind::Gdb => {
                if let Some(stop) = body.remove("stopOnEntry")
                    && !body.contains_key("stopAtBeginningOfMainSubprogram")
                {
                    body.insert("stopAtBeginningOfMainSubprogram".into(), stop);
                }
            }
            Kind::Debugpy => {
                body.entry("console").or_insert_with(|| Value::String("internalConsole".into()));
            }
            Kind::JsDebug => {
                let ty = body.get("type").and_then(Value::as_str).unwrap_or("pwa-node");
                let ty = match ty {
                    "node" | "js-debug" => "pwa-node",
                    "chrome" => "pwa-chrome",
                    "msedge" => "pwa-msedge",
                    other => other,
                }
                .to_string();
                body.insert("type".into(), Value::String(ty));
                body.entry("console").or_insert_with(|| Value::String("internalConsole".into()));
            }
            Kind::CodeLldb | Kind::PhpDebug | Kind::Java => {}
        }
    }
}

fn env_path(var: &str) -> Option<String> {
    std::env::var(var).ok().filter(|v| !v.trim().is_empty())
}

fn data_file(rel: &[&str]) -> Option<PathBuf> {
    let dir = dap_data_dir()?;
    rel.iter().map(|r| dir.join(r)).find(|p| p.is_file())
}

fn gdb_major_version(gdb: &Path) -> Option<u32> {
    let out = Command::new(gdb).arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    parse_gdb_version(text.lines().next()?)
}

/// "GNU gdb (GDB) 18.1" / "GNU gdb (Ubuntu 15.0.50.20240403-0ubuntu1) 15.0.50.20240403-git" → major.
fn parse_gdb_version(line: &str) -> Option<u32> {
    let last = line.split_whitespace().last()?;
    last.split('.').next()?.parse().ok()
}

/// The interpreter to run `-m debugpy.adapter` with: `EZ_DEBUGPY_PYTHON`, the project's virtualenv, the active
/// `VIRTUAL_ENV`, then `python3`/`python` — the first that can import debugpy.
fn debugpy_python(workspace: &Path) -> Option<String> {
    let mut cands: Vec<String> = env_path("EZ_DEBUGPY_PYTHON").into_iter().collect();
    for venv in [".venv", "venv", "env"] {
        let p = workspace.join(venv).join("bin").join("python");
        if p.is_file() {
            cands.push(p.to_string_lossy().into_owned());
        }
    }
    if let Some(v) = env_path("VIRTUAL_ENV") {
        cands.push(format!("{v}/bin/python"));
    }
    cands.extend(["python3".to_string(), "python".to_string()]);
    cands.into_iter().filter(|c| command_exists(c)).find(|c| {
        Command::new(c)
            .args(["-c", "import debugpy"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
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

fn find_command(command: &str) -> Option<PathBuf> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn adapter(id: &str) -> Adapter {
        builtin_adapters().into_iter().find(|a| a.id == id).unwrap()
    }

    #[test]
    fn gdb_versions() {
        assert_eq!(parse_gdb_version("GNU gdb (GDB) 18.1"), Some(18));
        assert_eq!(parse_gdb_version("GNU gdb (Ubuntu 15.0.50.20240403-0ubuntu1) 15.0.50.20240403-git"), Some(15));
        assert_eq!(parse_gdb_version("GNU gdb (GDB) Red Hat Enterprise Linux 8.2-20.el8"), Some(8));
    }

    #[test]
    fn normalize_dialects() {
        let mut b = json!({ "env": { "A": "1", "N": 2 }, "stopOnEntry": true }).as_object().unwrap().clone();
        adapter("lldb-dap").normalize(&mut b);
        assert_eq!(b["env"], json!(["A=1", "N=2"]));
        assert_eq!(b["stopOnEntry"], json!(true));

        let mut b = json!({ "stopOnEntry": true }).as_object().unwrap().clone();
        adapter("gdb").normalize(&mut b);
        assert_eq!(b.get("stopOnEntry"), None);
        assert_eq!(b["stopAtBeginningOfMainSubprogram"], json!(true));

        let mut b = json!({ "type": "node" }).as_object().unwrap().clone();
        adapter("js-debug").normalize(&mut b);
        assert_eq!(b["type"], json!("pwa-node"));
        assert_eq!(b["console"], json!("internalConsole"));
    }

    #[test]
    fn java_explains() {
        let err = adapter("java").resolve(Path::new("/")).unwrap_err();
        assert!(err.contains("jdtls"), "{err}");
    }

    #[test]
    fn find_by_type() {
        let all = builtin_adapters();
        assert_eq!(find_adapter(&all, "python", Path::new("/")).unwrap().id, "debugpy");
        assert_eq!(find_adapter(&all, "cppdbg", Path::new("/")).unwrap().id, "gdb");
        assert!(find_adapter(&all, "nope", Path::new("/")).is_none());
    }
}
