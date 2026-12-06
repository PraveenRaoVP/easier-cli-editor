//! User tasks in `<root>/.ez/tasks.toml`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use toml::Spanned;

use crate::{Task, TaskGroup, TaskSource, detect};

/// Location of the task file relative to the workspace root.
pub const CONFIG_PATH: &str = ".ez/tasks.toml";

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    tasks: BTreeMap<String, Spanned<TaskSpec>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskSpec {
    command: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

/// Load user tasks from `<root>/.ez/tasks.toml`, in file order. A missing file
/// yields an empty list; a malformed one an error naming the file.
pub fn load_config(root: &Path) -> Result<Vec<Task>> {
    let path = root.join(CONFIG_PATH);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    parse_config(&text).with_context(|| format!("invalid task file {}", path.display()))
}

fn parse_config(text: &str) -> Result<Vec<Task>> {
    let file: ConfigFile = toml::from_str(text).map_err(|e| anyhow!("{e}"))?;
    let mut specs: Vec<(String, Spanned<TaskSpec>)> = file.tasks.into_iter().collect();
    specs.sort_by_key(|(_, s)| s.span().start);
    let mut tasks = Vec::with_capacity(specs.len());
    for (name, spec) in specs {
        let spec = spec.into_inner();
        if spec.command.trim().is_empty() {
            bail!("task {name:?}: command is empty");
        }
        let group = match spec.group.as_deref() {
            None => TaskGroup::Other,
            Some(g) => TaskGroup::parse(g).ok_or_else(|| {
                anyhow!("task {name:?}: unknown group {g:?} (expected build, test, run, lint, format, clean, deploy or other)")
            })?,
        };
        tasks.push(Task {
            name,
            command: spec.command,
            cwd: spec.cwd.filter(|c| !c.trim().is_empty() && c.trim() != ".").map(PathBuf::from),
            env: spec.env.into_iter().collect(),
            depends_on: spec.depends_on,
            group,
            source: TaskSource::Config,
            description: spec.description,
        });
    }
    Ok(tasks)
}

/// Quote a string as a TOML basic string.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn key(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        s.to_string()
    } else {
        quote(s)
    }
}

const HEADER: &str = "\
# ez tasks. Each [tasks.<name>] table defines a task that can be run from the
# task picker. Tasks defined here override detected tasks with the same name.
#
# [tasks.run]
# command = \"./mvnw spring-boot:run\"           # shell command line (required)
# cwd = \"service-a\"                            # optional, relative to the project root
# depends_on = [\"build\"]                       # optional, run these first
# env = { SPRING_PROFILES_ACTIVE = \"dev\" }     # optional environment variables
# group = \"run\"                                # build|test|run|lint|format|clean|deploy|other
# description = \"Start the service\"            # optional
";

/// Render tasks as `tasks.toml` content.
fn render(tasks: &[Task]) -> String {
    let mut out = String::from(HEADER);
    if tasks.is_empty() {
        out.push_str("\n# No tasks were detected for this project; add your own above.\n");
    }
    for t in tasks {
        out.push_str(&format!("\n[tasks.{}]\n", key(&t.name)));
        if let Some(d) = &t.description {
            out.push_str(&format!("description = {}\n", quote(d)));
        }
        out.push_str(&format!("command = {}\n", quote(&t.command)));
        if let Some(cwd) = &t.cwd {
            out.push_str(&format!("cwd = {}\n", quote(&cwd.to_string_lossy())));
        }
        if !t.depends_on.is_empty() {
            let deps: Vec<String> = t.depends_on.iter().map(|d| quote(d)).collect();
            out.push_str(&format!("depends_on = [{}]\n", deps.join(", ")));
        }
        if !t.env.is_empty() {
            let env: Vec<String> = t.env.iter().map(|(k, v)| format!("{} = {}", key(k), quote(v))).collect();
            out.push_str(&format!("env = {{ {} }}\n", env.join(", ")));
        }
        out.push_str(&format!("group = {}\n", quote(t.group.as_str())));
    }
    out
}

/// Write a starter `.ez/tasks.toml` containing the detected tasks for the
/// root, with a commented header explaining the format. Errors if the file
/// already exists.
pub fn write_starter_config(root: &Path) -> Result<PathBuf> {
    let path = root.join(CONFIG_PATH);
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    let (_, mut tasks) = detect(root);
    tasks.sort_by(|a, b| a.group.display_rank().cmp(&b.group.display_rank()).then_with(|| a.name.cmp(&b.name)));
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("creating {}", path.display()))?;
    std::io::Write::write_all(&mut f, render(&tasks).as_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::all_tasks;

    fn write(root: &Path, rel: &str, contents: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, contents).unwrap();
    }

    #[test]
    fn missing_file_is_empty() {
        let d = tempfile::tempdir().unwrap();
        assert!(load_config(d.path()).unwrap().is_empty());
    }

    #[test]
    fn parses_in_file_order_with_env() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            CONFIG_PATH,
            r#"
[tasks.zeta]
command = "echo z"

[tasks.run]
command = "./mvnw spring-boot:run"
cwd = "service-a"
depends_on = ["build"]
env = { SPRING_PROFILES_ACTIVE = "dev", A = "1" }
group = "run"
description = "Start it"

[tasks.alpha]
command = "echo a"
group = "Test"
"#,
        );
        let tasks = load_config(d.path()).unwrap();
        assert_eq!(tasks.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), vec!["zeta", "run", "alpha"]);
        let run = &tasks[1];
        assert_eq!(run.command, "./mvnw spring-boot:run");
        assert_eq!(run.cwd.as_deref(), Some(Path::new("service-a")));
        assert_eq!(run.depends_on, vec!["build"]);
        assert_eq!(
            run.env,
            vec![("A".to_string(), "1".to_string()), ("SPRING_PROFILES_ACTIVE".to_string(), "dev".to_string())]
        );
        assert_eq!(run.group, TaskGroup::Run);
        assert_eq!(run.source, TaskSource::Config);
        assert_eq!(run.description.as_deref(), Some("Start it"));
        assert_eq!(tasks[0].group, TaskGroup::Other);
        assert_eq!(tasks[2].group, TaskGroup::Test);
    }

    #[test]
    fn bad_toml_errors_name_file() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), CONFIG_PATH, "[tasks.x\ncommand = 1");
        let err = format!("{:#}", load_config(d.path()).unwrap_err());
        assert!(err.contains("tasks.toml"), "{err}");
        write(d.path(), CONFIG_PATH, "[tasks.x]\ncomand = \"typo\"\n");
        let err = format!("{:#}", load_config(d.path()).unwrap_err());
        assert!(err.contains("tasks.toml") && err.contains("comand"), "{err}");
        write(d.path(), CONFIG_PATH, "[tasks.x]\ncommand = \"a\"\ngroup = \"weird\"\n");
        let err = format!("{:#}", load_config(d.path()).unwrap_err());
        assert!(err.contains("unknown group"), "{err}");
        let (tasks, warnings) = all_tasks(d.path());
        assert!(tasks.is_empty());
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn config_overrides_detected_and_sorting() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "CMakeLists.txt", "project(x)\n");
        write(
            d.path(),
            CONFIG_PATH,
            "[tasks.build]\ncommand = \"ninja -C out\"\n\n[tasks.go]\ncommand = \"x\"\ndepends_on = [\"nope\"]\n",
        );
        let (tasks, warnings) = all_tasks(d.path());
        let names: Vec<_> = tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["build", "go", "configure", "test", "clean"]);
        assert_eq!(tasks[0].command, "ninja -C out");
        assert_eq!(tasks[0].source, TaskSource::Config);
        assert_eq!(tasks.iter().filter(|t| t.name == "build").count(), 1);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("nope"));
    }

    #[test]
    fn starter_config_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "CMakeLists.txt", "project(x)\n");
        write(d.path(), "web/package.json", r#"{"scripts":{"dev":"vite","build":"vite build"}}"#);
        write(d.path(), "compose.yaml", "services: {}\n");
        let path = write_starter_config(d.path()).unwrap();
        assert_eq!(path, d.path().join(CONFIG_PATH));
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# ez tasks."));
        let loaded = load_config(d.path()).unwrap();
        let (_, mut detected) = detect(d.path());
        assert_eq!(loaded.len(), detected.len());
        detected.sort_by(|a, b| a.name.cmp(&b.name));
        let mut loaded_sorted = loaded.clone();
        loaded_sorted.sort_by(|a, b| a.name.cmp(&b.name));
        for (l, t) in loaded_sorted.iter().zip(&detected) {
            assert_eq!(l.name, t.name);
            assert_eq!(l.command, t.command);
            assert_eq!(l.cwd, t.cwd);
            assert_eq!(l.depends_on, t.depends_on);
            assert_eq!(l.group, t.group);
            assert_eq!(l.env, t.env);
        }
        assert!(loaded.iter().any(|t| t.name == "web: npm: dev" && t.cwd.as_deref() == Some(Path::new("web"))));
        assert!(write_starter_config(d.path()).is_err());
    }

    #[test]
    fn quoting() {
        assert_eq!(quote("a\"b\\c\n"), r#""a\"b\\c\n""#);
        assert_eq!(key("build"), "build");
        assert_eq!(key("npm: start"), "\"npm: start\"");
    }
}
