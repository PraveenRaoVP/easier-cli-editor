//! Task runner and build manager model for the ez editor.
//!
//! This crate never executes processes: it detects project types, loads user
//! tasks from `.ez/tasks.toml`, resolves dependency order and keeps a run
//! history. The UI runs the resulting commands in its terminal.

mod config;
mod detect;
mod history;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

pub use config::{CONFIG_PATH, load_config, write_starter_config};
pub use detect::detect;
pub use history::{TaskHistory, TaskRun};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskSource {
    /// Ecosystem name, e.g. "Maven", "Gradle", "npm", "Laravel".
    Detected(String),
    Config,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TaskGroup {
    Build,
    Test,
    Run,
    Lint,
    Format,
    Clean,
    Deploy,
    Other,
}

impl TaskGroup {
    pub const ALL: [TaskGroup; 8] = [
        TaskGroup::Build,
        TaskGroup::Test,
        TaskGroup::Run,
        TaskGroup::Lint,
        TaskGroup::Format,
        TaskGroup::Clean,
        TaskGroup::Deploy,
        TaskGroup::Other,
    ];

    /// Lowercase name as used in `tasks.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskGroup::Build => "build",
            TaskGroup::Test => "test",
            TaskGroup::Run => "run",
            TaskGroup::Lint => "lint",
            TaskGroup::Format => "format",
            TaskGroup::Clean => "clean",
            TaskGroup::Deploy => "deploy",
            TaskGroup::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<TaskGroup> {
        let s = s.trim().to_ascii_lowercase();
        TaskGroup::ALL.into_iter().find(|g| g.as_str() == s)
    }

    /// Display order for detected tasks: Run, Build, Test, Lint, Format, Clean, Deploy, Other.
    pub fn display_rank(self) -> u8 {
        match self {
            TaskGroup::Run => 0,
            TaskGroup::Build => 1,
            TaskGroup::Test => 2,
            TaskGroup::Lint => 3,
            TaskGroup::Format => 4,
            TaskGroup::Clean => 5,
            TaskGroup::Deploy => 6,
            TaskGroup::Other => 7,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Task {
    /// Unique key, e.g. "build", "test", "npm: start", "artisan migrate".
    pub name: String,
    /// Shell command line.
    pub command: String,
    /// Relative to the workspace root; `None` = root.
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub depends_on: Vec<String>,
    pub group: TaskGroup,
    pub source: TaskSource,
    pub description: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Ecosystem {
    pub name: String,
    /// Directory where the ecosystem was detected.
    pub root: PathBuf,
}

/// Detected tasks merged with `.ez/tasks.toml`. Config tasks override detected
/// tasks with the same name. Result order: config tasks first (file order),
/// then detected tasks by group (Run, Build, Test, Lint, Format, Clean, Deploy,
/// Other) then name. Warnings cover config errors and unknown dependencies.
pub fn all_tasks(root: &Path) -> (Vec<Task>, Vec<String>) {
    let mut warnings = Vec::new();
    let (_, mut detected) = detect(root);
    let config = match load_config(root) {
        Ok(c) => c,
        Err(e) => {
            warnings.push(format!("{e:#}"));
            Vec::new()
        }
    };
    let config_names: HashSet<&str> = config.iter().map(|t| t.name.as_str()).collect();
    detected.retain(|t| !config_names.contains(t.name.as_str()));
    detected.sort_by(|a, b| a.group.display_rank().cmp(&b.group.display_rank()).then_with(|| a.name.cmp(&b.name)));
    let mut tasks = config;
    tasks.extend(detected);

    let names: HashSet<&str> = tasks.iter().map(|t| t.name.as_str()).collect();
    for t in &tasks {
        for d in &t.depends_on {
            if !names.contains(d.as_str()) {
                warnings.push(format!("task {:?} depends on unknown task {:?}", t.name, d));
            }
        }
    }
    (tasks, warnings)
}

/// Tasks to run, in order, to execute `name` with its dependencies
/// (depth-first, each task once). Errors on an unknown task or a dependency
/// cycle (the message names the cycle).
pub fn execution_order(tasks: &[Task], name: &str) -> Result<Vec<Task>> {
    fn visit<'a>(
        tasks: &'a [Task],
        name: &str,
        required_by: Option<&str>,
        stack: &mut Vec<&'a str>,
        done: &mut HashSet<&'a str>,
        out: &mut Vec<Task>,
    ) -> Result<()> {
        let Some(task) = tasks.iter().find(|t| t.name == name) else {
            match required_by {
                Some(parent) => bail!("task {parent:?} depends on unknown task {name:?}"),
                None => bail!("unknown task {name:?}"),
            }
        };
        if done.contains(task.name.as_str()) {
            return Ok(());
        }
        if let Some(pos) = stack.iter().position(|n| *n == task.name) {
            let mut cycle: Vec<&str> = stack[pos..].to_vec();
            cycle.push(&task.name);
            bail!("dependency cycle: {}", cycle.join(" -> "));
        }
        stack.push(&task.name);
        for dep in &task.depends_on {
            visit(tasks, dep, Some(&task.name), stack, done, out)?;
        }
        stack.pop();
        done.insert(&task.name);
        out.push(task.clone());
        Ok(())
    }

    let mut out = Vec::new();
    visit(tasks, name, None, &mut Vec::new(), &mut HashSet::new(), &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(name: &str, deps: &[&str]) -> Task {
        Task {
            name: name.into(),
            command: format!("echo {name}"),
            cwd: None,
            env: Vec::new(),
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            group: TaskGroup::Other,
            source: TaskSource::Config,
            description: None,
        }
    }

    fn names(ts: &[Task]) -> Vec<&str> {
        ts.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn order_with_shared_deps() {
        let tasks = vec![
            task("deploy", &["test", "package"]),
            task("test", &["build"]),
            task("package", &["build"]),
            task("build", &["configure"]),
            task("configure", &[]),
        ];
        let order = execution_order(&tasks, "deploy").unwrap();
        assert_eq!(names(&order), vec!["configure", "build", "test", "package", "deploy"]);
        assert_eq!(names(&execution_order(&tasks, "configure").unwrap()), vec!["configure"]);
    }

    #[test]
    fn order_errors() {
        let tasks = vec![task("a", &["b"]), task("b", &["c"]), task("c", &["a"]), task("d", &["missing"])];
        let err = execution_order(&tasks, "a").unwrap_err().to_string();
        assert!(err.contains("a -> b -> c -> a"), "{err}");
        let err = execution_order(&tasks, "nope").unwrap_err().to_string();
        assert!(err.contains("unknown task \"nope\""), "{err}");
        let err = execution_order(&tasks, "d").unwrap_err().to_string();
        assert!(err.contains("\"missing\""), "{err}");
        let selfdep = vec![task("x", &["x"])];
        assert!(execution_order(&selfdep, "x").unwrap_err().to_string().contains("x -> x"));
    }

    #[test]
    fn group_parse_roundtrip() {
        for g in TaskGroup::ALL {
            assert_eq!(TaskGroup::parse(g.as_str()), Some(g));
        }
        assert_eq!(TaskGroup::parse("Run"), Some(TaskGroup::Run));
        assert_eq!(TaskGroup::parse("bogus"), None);
    }
}
