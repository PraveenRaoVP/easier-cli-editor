//! Container engine detection and the [`Runtime`] API (containers, images, volumes, networks).

use std::path::Path;

use anyhow::{Context, anyhow, bail};
use serde_json::Value;

use crate::cmd::Cmd;
use crate::parse::{
    parse_containers, parse_images, parse_inspect, parse_json_records, parse_networks, parse_stats, parse_volumes,
};
use crate::{Container, Image, Inspect, Network, Output, Result, Stats, Volume};

/// Environment variable that forces the container CLI: `docker`, `podman` or a path to either.
pub const CLI_ENV: &str = "EZ_CONTAINER_CLI";

/// Shell snippet used by [`Runtime::exec_shell_argv`]: bash when available, else sh.
const SHELL_SNIPPET: &str = "command -v bash >/dev/null && exec bash || exec sh";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Docker,
    Podman,
}

impl EngineKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EngineKind::Docker => "docker",
            EngineKind::Podman => "podman",
        }
    }
}

/// Actions on a single container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerAction {
    Start,
    Stop,
    Restart,
    Pause,
    Unpause,
    Kill,
    /// `rm`, with `-f` when `force` (removes a running container).
    Remove {
        force: bool,
    },
}

/// A working container CLI. Cheap to clone; every method spawns the CLI and blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runtime {
    kind: EngineKind,
    program: String,
    version: String,
}

/// Guess the engine from a program name or path.
fn kind_from_program(program: &str) -> EngineKind {
    let base = Path::new(program).file_name().and_then(|s| s.to_str()).unwrap_or(program);
    if base.contains("podman") { EngineKind::Podman } else { EngineKind::Docker }
}

/// Engine kind and version from `version --format json`. Podman's client section has `OsArch`
/// (also when `docker` is the podman-docker shim).
fn kind_and_version(program: &str, v: &Value) -> (EngineKind, String) {
    let client = v.get("Client");
    let is_podman = client.and_then(|c| c.get("OsArch")).is_some() || kind_from_program(program) == EngineKind::Podman;
    let version = v
        .get("Server")
        .and_then(|s| s.get("Version"))
        .or_else(|| client.and_then(|c| c.get("Version")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    (if is_podman { EngineKind::Podman } else { EngineKind::Docker }, version)
}

impl Runtime {
    /// Detect a working engine. Honours [`CLI_ENV`]; otherwise tries `docker` (which fails when
    /// the daemon is not running or its socket is not accessible), then `podman`.
    pub fn detect() -> Result<Runtime> {
        let forced = std::env::var(CLI_ENV).ok();
        Runtime::detect_with(forced.as_deref())
    }

    /// Like [`Runtime::detect`] with an explicit preference instead of the environment. A forced
    /// program is never replaced by another one: if it does not work, its error is returned.
    pub fn detect_with(forced: Option<&str>) -> Result<Runtime> {
        if let Some(prog) = forced.map(str::trim).filter(|s| !s.is_empty()) {
            return Runtime::probe(prog).with_context(|| format!("{CLI_ENV}={prog}"));
        }
        let mut errors = Vec::new();
        for prog in ["docker", "podman"] {
            match Runtime::probe(prog) {
                Ok(rt) => return Ok(rt),
                Err(e) => errors.push(format!("{prog}: {}", first_line(&e.to_string()))),
            }
        }
        bail!("no working container engine ({})", errors.join("; "))
    }

    /// Check that `program` can talk to its engine (`version --format json` exits 0).
    pub fn probe(program: &str) -> Result<Runtime> {
        let out = Cmd::new(vec![program.to_string()]).args(["version", "--format", "json"]).run()?;
        let v = parse_json_records(&out.stdout)?.into_iter().next().unwrap_or(Value::Null);
        let (kind, version) = kind_and_version(program, &v);
        Ok(Runtime { kind, program: program.to_string(), version })
    }

    /// A runtime for `program` without probing it (kind guessed from the name).
    pub fn new(program: impl Into<String>) -> Runtime {
        let program = program.into();
        Runtime { kind: kind_from_program(&program), program, version: String::new() }
    }

    pub fn kind(&self) -> EngineKind {
        self.kind
    }

    /// The CLI program (`docker`, `podman` or a path).
    pub fn program(&self) -> &str {
        &self.program
    }

    /// Engine (server) version reported when probing; empty for [`Runtime::new`].
    pub fn version(&self) -> &str {
        &self.version
    }

    fn cmd(&self) -> Cmd {
        Cmd::new(vec![self.program.clone()])
    }

    fn argv<const N: usize>(&self, args: [&str; N]) -> Vec<String> {
        std::iter::once(self.program.as_str()).chain(args).map(str::to_string).collect()
    }

    /// The `--format` value producing JSON: docker's Go template works on old and new versions
    /// and prints one object per line; podman prints an array.
    fn json_format(&self) -> &'static str {
        match self.kind {
            EngineKind::Docker => "{{json .}}",
            EngineKind::Podman => "json",
        }
    }

    fn list(&self, args: &[&str]) -> Result<String> {
        self.cmd().args(args.iter().copied()).args(["--format", self.json_format()]).stdout()
    }

    /// `ps [-a]`: all containers (including stopped ones) when `all`.
    pub fn containers(&self, all: bool) -> Result<Vec<Container>> {
        let mut args = vec!["ps", "--no-trunc"];
        if all {
            args.push("-a");
        }
        parse_containers(&self.list(&args)?)
    }

    pub fn images(&self) -> Result<Vec<Image>> {
        parse_images(&self.list(&["images"])?)
    }

    /// `rmi [-f] <image>`.
    pub fn remove_image(&self, image: &str, force: bool) -> Result<Output> {
        let mut args = vec!["rmi"];
        if force {
            args.push("-f");
        }
        self.cmd().args(args).args([image]).run()
    }

    /// `image prune -f`: remove dangling (untagged, unused) images.
    pub fn prune_images(&self) -> Result<Output> {
        self.cmd().args(["image", "prune", "-f"]).run()
    }

    pub fn volumes(&self) -> Result<Vec<Volume>> {
        parse_volumes(&self.list(&["volume", "ls"])?)
    }

    pub fn remove_volume(&self, name: &str) -> Result<Output> {
        self.cmd().args(["volume", "rm", name]).run()
    }

    pub fn networks(&self) -> Result<Vec<Network>> {
        parse_networks(&self.list(&["network", "ls"])?)
    }

    pub fn remove_network(&self, name: &str) -> Result<Output> {
        self.cmd().args(["network", "rm", name]).run()
    }

    /// The argv for a container action (e.g. to show it or run it in a terminal).
    pub fn container_action_argv(&self, id: &str, action: ContainerAction) -> Vec<String> {
        let mut argv = match action {
            ContainerAction::Start => self.argv(["start"]),
            ContainerAction::Stop => self.argv(["stop"]),
            ContainerAction::Restart => self.argv(["restart"]),
            ContainerAction::Pause => self.argv(["pause"]),
            ContainerAction::Unpause => self.argv(["unpause"]),
            ContainerAction::Kill => self.argv(["kill"]),
            ContainerAction::Remove { force: false } => self.argv(["rm"]),
            ContainerAction::Remove { force: true } => self.argv(["rm", "-f"]),
        };
        argv.push(id.to_string());
        argv
    }

    pub fn container_action(&self, id: &str, action: ContainerAction) -> Result<Output> {
        Cmd::new(self.container_action_argv(id, action)).run()
    }

    pub fn start(&self, id: &str) -> Result<Output> {
        self.container_action(id, ContainerAction::Start)
    }

    pub fn stop(&self, id: &str) -> Result<Output> {
        self.container_action(id, ContainerAction::Stop)
    }

    pub fn restart(&self, id: &str) -> Result<Output> {
        self.container_action(id, ContainerAction::Restart)
    }

    pub fn pause(&self, id: &str) -> Result<Output> {
        self.container_action(id, ContainerAction::Pause)
    }

    pub fn unpause(&self, id: &str) -> Result<Output> {
        self.container_action(id, ContainerAction::Unpause)
    }

    pub fn kill(&self, id: &str) -> Result<Output> {
        self.container_action(id, ContainerAction::Kill)
    }

    pub fn remove(&self, id: &str, force: bool) -> Result<Output> {
        self.container_action(id, ContainerAction::Remove { force })
    }

    /// `inspect --type container <id>`: pretty JSON plus parsed env, mounts, ports and health.
    pub fn inspect(&self, id: &str) -> Result<Inspect> {
        let out = self.cmd().args(["inspect", "--type", "container", id]).stdout()?;
        parse_inspect(&out).with_context(|| format!("cannot parse inspect output for {id}"))
    }

    /// `stats --no-stream`: one snapshot of all running containers.
    pub fn stats(&self) -> Result<Vec<Stats>> {
        parse_stats(&self.list(&["stats", "--no-stream"])?)
    }

    /// Snapshot of the last `tail` log lines. The container's stdout and stderr are concatenated
    /// (stdout first), so their relative order is lost.
    pub fn logs(&self, id: &str, tail: usize) -> Result<String> {
        let out = self.cmd().args(["logs", "--tail", &tail.to_string(), id]).run()?;
        Ok(out.combined())
    }

    /// Argv following the logs, for a terminal pane: `docker logs -f --tail <tail> <id>`.
    pub fn logs_argv(&self, id: &str, tail: usize) -> Vec<String> {
        let mut argv = self.argv(["logs", "-f", "--tail"]);
        argv.push(tail.to_string());
        argv.push(id.to_string());
        argv
    }

    /// Argv for an interactive shell in the container (bash if present, else sh), for a terminal
    /// pane: `docker exec -it <id> sh -c 'command -v bash >/dev/null && exec bash || exec sh'`.
    pub fn exec_shell_argv(&self, id: &str) -> Vec<String> {
        self.exec_argv(id, &["sh", "-c", SHELL_SNIPPET])
    }

    /// Argv for an interactive `exec -it <id> <command...>`.
    pub fn exec_argv(&self, id: &str, command: &[&str]) -> Vec<String> {
        let mut argv = self.argv(["exec", "-it", id]);
        argv.extend(command.iter().map(|s| s.to_string()));
        argv
    }

    /// Run arbitrary CLI arguments (escape hatch for the UI's command line).
    pub fn run_args(&self, args: &[&str]) -> Result<Output> {
        if args.is_empty() {
            return Err(anyhow!("no arguments"));
        }
        self.cmd().args(args.iter().copied()).run()
    }
}

fn first_line(s: &str) -> &str {
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or(s).trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_detection() {
        let docker: Value = serde_json::from_str(
            r#"{"Client":{"Version":"29.10.1","Context":"default"},"Server":{"Version":"29.10.1"}}"#,
        )
        .unwrap();
        assert_eq!(kind_and_version("docker", &docker), (EngineKind::Docker, "29.10.1".into()));
        let podman: Value =
            serde_json::from_str(r#"{"Client":{"APIVersion":"6.2.1","Version":"6.2.1","OsArch":"linux/amd64"}}"#)
                .unwrap();
        assert_eq!(kind_and_version("docker", &podman), (EngineKind::Podman, "6.2.1".into()));
        assert_eq!(kind_from_program("/usr/local/bin/podman"), EngineKind::Podman);
        assert_eq!(kind_from_program("docker"), EngineKind::Docker);
    }

    #[test]
    fn argv_builders() {
        let rt = Runtime::new("docker");
        assert_eq!(rt.logs_argv("abc", 200), ["docker", "logs", "-f", "--tail", "200", "abc"]);
        assert_eq!(rt.exec_shell_argv("abc"), ["docker", "exec", "-it", "abc", "sh", "-c", SHELL_SNIPPET]);
        assert_eq!(
            rt.container_action_argv("abc", ContainerAction::Remove { force: true }),
            ["docker", "rm", "-f", "abc"]
        );
        assert_eq!(
            Runtime::new("podman").container_action_argv("x", ContainerAction::Unpause),
            ["podman", "unpause", "x"]
        );
    }

    #[test]
    fn forced_missing_cli_reports_error() {
        let err = Runtime::detect_with(Some("/nonexistent/ez-no-such-cli")).unwrap_err();
        assert!(format!("{err:#}").contains(CLI_ENV), "{err:#}");
    }
}
