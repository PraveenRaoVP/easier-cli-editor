//! Docker Compose: file discovery, service parsing (YAML) and `compose` actions.
//!
//! The compose CLI is `<engine> compose` (the docker v2 plugin, or podman's wrapper) with
//! `docker-compose` / `podman-compose` as fallbacks; `EZ_COMPOSE_CLI` (whitespace-separated argv,
//! e.g. `podman-compose`) forces one. Files are always passed explicitly with `-f`, so the
//! result does not depend on compose's own lookup rules.

use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use serde_norway::Value as Yaml;

use crate::cmd::Cmd;
use crate::parse::parse_containers;
use crate::profiles::ResolvedProfile;
use crate::{Container, ContainerState, EngineKind, Output, Result, Runtime, dotenv};

/// Environment variable that forces the compose command line (whitespace-separated).
pub const COMPOSE_CLI_ENV: &str = "EZ_COMPOSE_CLI";

/// Default compose file names, in compose's precedence order.
const DEFAULT_FILES: [&str; 4] = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"];

/// Result of [`discover`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposeDiscovery {
    /// The files compose would use by default: `COMPOSE_FILE` from `<dir>/.env`, or the first
    /// default file plus its `.override` file.
    pub files: Vec<PathBuf>,
    /// Other `compose.*.y[a]ml` / `docker-compose.*.y[a]ml` files (environment variants such as
    /// `compose.dev.yaml`) that the user may add with `-f`.
    pub variants: Vec<PathBuf>,
    /// `files` came from `COMPOSE_FILE`.
    pub from_env: bool,
}

/// Find compose files in `dir`. Missing `COMPOSE_FILE` entries are still returned (compose
/// would report them), so the UI can show the error.
pub fn discover(dir: &Path) -> ComposeDiscovery {
    let mut d = ComposeDiscovery::default();
    let dotenv_vars = std::fs::read_to_string(dir.join(".env")).map(|s| dotenv::parse(&s)).unwrap_or_default();
    let var = |k: &str| dotenv_vars.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
    if let Some(cf) = var("COMPOSE_FILE").filter(|s| !s.trim().is_empty()) {
        let sep = var("COMPOSE_PATH_SEPARATOR").unwrap_or_else(|| if cfg!(windows) { ";" } else { ":" }.into());
        d.files = cf.split(sep.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(|f| dir.join(f)).collect();
        d.from_env = true;
    } else if let Some(primary) = DEFAULT_FILES.iter().map(|f| dir.join(f)).find(|p| p.is_file()) {
        let stem = if primary.file_name().is_some_and(|n| n.to_string_lossy().starts_with("docker-")) {
            "docker-compose"
        } else {
            "compose"
        };
        d.files.push(primary);
        if let Some(ov) =
            ["yaml", "yml"].iter().map(|ext| dir.join(format!("{stem}.override.{ext}"))).find(|p| p.is_file())
        {
            d.files.push(ov);
        }
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut variants: Vec<PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file() && is_variant_name(&p.file_name().unwrap_or_default().to_string_lossy()))
            .filter(|p| !d.files.contains(p))
            .collect();
        variants.sort();
        d.variants = variants;
    }
    d
}

/// `compose.<x>.yaml`, `docker-compose.<x>.yml`, ...
fn is_variant_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("docker-compose.").or_else(|| name.strip_prefix("compose.")) else {
        return false;
    };
    let Some(mid) = rest.strip_suffix(".yaml").or_else(|| rest.strip_suffix(".yml")) else { return false };
    !mid.is_empty()
}

/// A service as declared in the compose file(s).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceDef {
    pub name: String,
    pub image: Option<String>,
    /// Build context (`build: .` or `build: { context: ./app }`).
    pub build: Option<String>,
    pub dockerfile: Option<String>,
    pub container_name: Option<String>,
    /// Port specs normalised to the short syntax: `[host_ip:]published:target[/proto]`.
    pub ports: Vec<String>,
    pub depends_on: Vec<String>,
    /// Compose profiles; a service with profiles only starts when one of them is active.
    pub profiles: Vec<String>,
}

/// Parsed compose file(s).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposeModel {
    /// Top-level `name:` (project name), if set.
    pub name: Option<String>,
    /// Services in declaration order.
    pub services: Vec<ServiceDef>,
}

fn y_str(v: &Yaml) -> Option<String> {
    match v {
        Yaml::String(s) => Some(s.clone()),
        Yaml::Number(n) => Some(n.to_string()),
        Yaml::Bool(b) => Some(b.to_string()),
        Yaml::Tagged(t) => y_str(&t.value),
        _ => None,
    }
}

fn y_get<'a>(v: &'a Yaml, key: &str) -> Option<&'a Yaml> {
    v.as_mapping()?.get(key).filter(|x| !x.is_null())
}

fn y_list(v: Option<&Yaml>) -> Vec<String> {
    match v {
        Some(Yaml::Sequence(items)) => items.iter().filter_map(y_str).collect(),
        Some(Yaml::Mapping(m)) => m.keys().filter_map(y_str).collect(),
        Some(other) => y_str(other).into_iter().collect(),
        None => Vec::new(),
    }
}

fn port_spec(v: &Yaml) -> Option<String> {
    if let Some(s) = y_str(v) {
        return Some(s);
    }
    let target = y_get(v, "target").and_then(y_str)?;
    let mut s = String::new();
    if let Some(published) = y_get(v, "published").and_then(y_str) {
        if let Some(ip) = y_get(v, "host_ip").and_then(y_str) {
            s.push_str(&ip);
            s.push(':');
        }
        s.push_str(&published);
        s.push(':');
    }
    s.push_str(&target);
    if let Some(proto) = y_get(v, "protocol").and_then(y_str).filter(|p| p != "tcp") {
        s.push('/');
        s.push_str(&proto);
    }
    Some(s)
}

fn service_def(name: &str, v: &Yaml) -> ServiceDef {
    let (build, dockerfile) = match y_get(v, "build") {
        Some(b @ Yaml::Mapping(_)) => (
            Some(y_get(b, "context").and_then(y_str).unwrap_or_else(|| ".".into())),
            y_get(b, "dockerfile").and_then(y_str),
        ),
        Some(b) => (y_str(b), None),
        None => (None, None),
    };
    ServiceDef {
        name: name.to_string(),
        image: y_get(v, "image").and_then(y_str),
        build,
        dockerfile,
        container_name: y_get(v, "container_name").and_then(y_str),
        ports: match y_get(v, "ports") {
            Some(Yaml::Sequence(items)) => items.iter().filter_map(port_spec).collect(),
            _ => Vec::new(),
        },
        depends_on: y_list(y_get(v, "depends_on")),
        profiles: y_list(y_get(v, "profiles")),
    }
}

/// Parse one compose file's text (YAML anchors and `<<` merge keys are supported).
pub fn parse_compose(src: &str) -> Result<ComposeModel> {
    let mut doc: Yaml = serde_norway::from_str(src)?;
    doc.apply_merge()?;
    if doc.is_null() {
        return Ok(ComposeModel::default());
    }
    if !doc.is_mapping() {
        bail!("compose file is not a mapping");
    }
    let mut model = ComposeModel { name: y_get(&doc, "name").and_then(y_str), services: Vec::new() };
    if let Some(Yaml::Mapping(services)) = y_get(&doc, "services") {
        for (k, v) in services {
            if let Some(name) = y_str(k) {
                model.services.push(service_def(&name, v));
            }
        }
    }
    Ok(model)
}

fn merge_list(into: &mut Vec<String>, from: Vec<String>) {
    for x in from {
        if !into.contains(&x) {
            into.push(x);
        }
    }
}

/// Merge `over` into `base` like compose does for multiple `-f` files: scalars are replaced,
/// lists (ports, depends_on, profiles) are combined without duplicates.
pub fn merge_models(base: &mut ComposeModel, over: ComposeModel) {
    if over.name.is_some() {
        base.name = over.name;
    }
    for s in over.services {
        match base.services.iter_mut().find(|b| b.name == s.name) {
            Some(b) => {
                if s.image.is_some() {
                    b.image = s.image;
                }
                if s.build.is_some() {
                    b.build = s.build;
                }
                if s.dockerfile.is_some() {
                    b.dockerfile = s.dockerfile;
                }
                if s.container_name.is_some() {
                    b.container_name = s.container_name;
                }
                merge_list(&mut b.ports, s.ports);
                merge_list(&mut b.depends_on, s.depends_on);
                merge_list(&mut b.profiles, s.profiles);
            }
            None => base.services.push(s),
        }
    }
}

/// Read and merge compose files in order.
pub fn load_files(files: &[PathBuf]) -> Result<ComposeModel> {
    let mut model = ComposeModel::default();
    for f in files {
        let src = std::fs::read_to_string(f).with_context(|| format!("cannot read {}", f.display()))?;
        let m = parse_compose(&src).with_context(|| format!("{}", f.display()))?;
        merge_models(&mut model, m);
    }
    Ok(model)
}

/// A service from the file merged with its runtime containers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeService {
    pub name: String,
    /// None for containers of the project whose service is not in the files (orphans).
    pub def: Option<ServiceDef>,
    /// False when the service has `profiles:` and none of them is active.
    pub enabled: bool,
    pub containers: Vec<Container>,
}

impl ComposeService {
    /// Short state for a list: `running`, `exited`, `1/2 running`, `not created`, ...
    pub fn summary(&self) -> String {
        if self.containers.is_empty() {
            return if self.enabled { "not created".into() } else { "disabled (profile)".into() };
        }
        let running = self.containers.iter().filter(|c| c.is_running()).count();
        if self.containers.len() > 1 && running > 0 && running < self.containers.len() {
            return format!("{running}/{} running", self.containers.len());
        }
        let c = &self.containers[0];
        match (&c.state, &c.health) {
            (ContainerState::Running, Some(h)) => format!("running ({h})"),
            (s, _) => s.as_str().to_string(),
        }
    }

    pub fn is_running(&self) -> bool {
        self.containers.iter().any(Container::is_running)
    }
}

/// Merge file services with `compose ps` containers. `active_profiles` decides `enabled`.
pub fn merge_services(
    model: &ComposeModel,
    containers: &[Container],
    active_profiles: &[String],
) -> Vec<ComposeService> {
    let mut out: Vec<ComposeService> = model
        .services
        .iter()
        .map(|d| ComposeService {
            name: d.name.clone(),
            enabled: d.profiles.is_empty() || d.profiles.iter().any(|p| active_profiles.contains(p) || p == "*"),
            def: Some(d.clone()),
            containers: Vec::new(),
        })
        .collect();
    for c in containers {
        let svc = c.compose_service.clone().unwrap_or_else(|| c.name().to_string());
        match out.iter_mut().find(|s| s.name == svc) {
            Some(s) => s.containers.push(c.clone()),
            None => out.push(ComposeService { name: svc, def: None, enabled: true, containers: vec![c.clone()] }),
        }
    }
    out
}

/// A compose operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposeAction {
    /// `up -d [--build] [service]`.
    Up {
        service: Option<String>,
        build: bool,
    },
    /// `down [--volumes]`.
    Down {
        volumes: bool,
    },
    Start(Option<String>),
    Stop(Option<String>),
    Restart(Option<String>),
    Pull(Option<String>),
    Build(Option<String>),
    /// `logs [-f] [--tail N] [service]`. A following log never ends: run it in a terminal.
    Logs {
        service: Option<String>,
        follow: bool,
        tail: Option<usize>,
    },
}

impl ComposeAction {
    /// Actions that typically take a while and print progress (worth a terminal pane).
    pub fn is_long_running(&self) -> bool {
        matches!(
            self,
            ComposeAction::Up { .. } | ComposeAction::Pull(_) | ComposeAction::Build(_) | ComposeAction::Logs { .. }
        )
    }
}

/// A compose project: CLI, working directory, files, profiles and extra environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compose {
    cli: Vec<String>,
    dir: PathBuf,
    files: Vec<PathBuf>,
    profiles: Vec<String>,
    project_name: Option<String>,
    env: Vec<(String, String)>,
}

impl Compose {
    /// Detect the compose CLI for `runtime` and use the files [`discover`]ed in `dir`.
    pub fn new(runtime: &Runtime, dir: &Path) -> Result<Compose> {
        let cli = Compose::detect_cli(runtime)?;
        Ok(Compose::with_cli(cli, dir).files(discover(dir).files))
    }

    /// The compose argv prefix: [`COMPOSE_CLI_ENV`], else the first of `<engine> compose`,
    /// `docker-compose` / `podman-compose` whose `version` succeeds.
    pub fn detect_cli(runtime: &Runtime) -> Result<Vec<String>> {
        if let Ok(forced) = std::env::var(COMPOSE_CLI_ENV) {
            let argv: Vec<String> = forced.split_whitespace().map(str::to_string).collect();
            if !argv.is_empty() {
                return Ok(argv);
            }
        }
        let standalone = match runtime.kind() {
            EngineKind::Docker => "docker-compose",
            EngineKind::Podman => "podman-compose",
        };
        let candidates = [vec![runtime.program().to_string(), "compose".to_string()], vec![standalone.to_string()]];
        for c in candidates {
            if Cmd::new(c.clone()).args(["version"]).succeeds() {
                return Ok(c);
            }
        }
        Err(anyhow!("no compose CLI found (tried `{} compose` and `{standalone}`)", runtime.program()))
    }

    /// A project with an explicit CLI argv prefix (no probing, no file discovery).
    pub fn with_cli(cli: Vec<String>, dir: &Path) -> Compose {
        Compose {
            cli,
            dir: dir.to_path_buf(),
            files: Vec::new(),
            profiles: Vec::new(),
            project_name: None,
            env: Vec::new(),
        }
    }

    /// Replace the compose files (absolute or relative to the directory).
    pub fn files(mut self, files: Vec<PathBuf>) -> Compose {
        self.files = files;
        self
    }

    /// Active compose profiles (`--profile`).
    pub fn profiles(mut self, profiles: Vec<String>) -> Compose {
        self.profiles = profiles;
        self
    }

    /// `-p <name>`.
    pub fn project_name(mut self, name: impl Into<String>) -> Compose {
        self.project_name = Some(name.into());
        self
    }

    /// Extra environment for every compose process (used for `${VAR}` interpolation).
    pub fn env(mut self, env: Vec<(String, String)>) -> Compose {
        self.env = env;
        self
    }

    /// Apply an environment profile: its env, its compose profiles, and its compose files when
    /// it lists any.
    pub fn apply_profile(mut self, p: &ResolvedProfile) -> Compose {
        self.env = p.env.clone();
        self.profiles = p.compose_profiles.clone();
        if !p.compose_files.is_empty() {
            self.files = p.compose_files.clone();
        }
        self
    }

    pub fn cli(&self) -> &[String] {
        &self.cli
    }

    /// Working directory for every compose process (the UI should use it for terminals too).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn compose_files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn active_profiles(&self) -> &[String] {
        &self.profiles
    }

    /// Environment to add to compose processes (and to terminals running [`Compose::argv_for`]).
    pub fn extra_env(&self) -> &[(String, String)] {
        &self.env
    }

    /// `<cli> [-p name] [-f file]... [--profile p]...`.
    pub fn base_argv(&self) -> Vec<String> {
        let mut argv = self.cli.clone();
        if let Some(p) = &self.project_name {
            argv.extend(["-p".to_string(), p.clone()]);
        }
        for f in &self.files {
            argv.push("-f".into());
            argv.push(f.to_string_lossy().into_owned());
        }
        for p in &self.profiles {
            argv.extend(["--profile".to_string(), p.clone()]);
        }
        argv
    }

    /// The full argv for `action`; run it in [`Compose::dir`] with [`Compose::extra_env`].
    pub fn argv_for(&self, action: &ComposeAction) -> Vec<String> {
        let mut argv = self.base_argv();
        let svc = |argv: &mut Vec<String>, s: &Option<String>| argv.extend(s.iter().cloned());
        match action {
            ComposeAction::Up { service, build } => {
                argv.extend(["up".into(), "-d".into()]);
                if *build {
                    argv.push("--build".into());
                }
                svc(&mut argv, service);
            }
            ComposeAction::Down { volumes } => {
                argv.push("down".into());
                if *volumes {
                    argv.push("--volumes".into());
                }
            }
            ComposeAction::Start(s) => {
                argv.push("start".into());
                svc(&mut argv, s);
            }
            ComposeAction::Stop(s) => {
                argv.push("stop".into());
                svc(&mut argv, s);
            }
            ComposeAction::Restart(s) => {
                argv.push("restart".into());
                svc(&mut argv, s);
            }
            ComposeAction::Pull(s) => {
                argv.push("pull".into());
                svc(&mut argv, s);
            }
            ComposeAction::Build(s) => {
                argv.push("build".into());
                svc(&mut argv, s);
            }
            ComposeAction::Logs { service, follow, tail } => {
                argv.push("logs".into());
                if *follow {
                    argv.push("-f".into());
                }
                if let Some(t) = tail {
                    argv.extend(["--tail".into(), t.to_string()]);
                }
                svc(&mut argv, service);
            }
        }
        argv
    }

    /// Argv for `compose logs -f --tail 200 [service]` in a terminal.
    pub fn logs_argv(&self, service: Option<&str>) -> Vec<String> {
        self.argv_for(&ComposeAction::Logs { service: service.map(str::to_string), follow: true, tail: Some(200) })
    }

    fn cmd(&self, argv: Vec<String>) -> Cmd {
        Cmd::new(argv).dir(&self.dir).envs(&self.env)
    }

    /// Run with a hint for the common rootless-podman failure (`podman compose` delegates to
    /// docker-compose, which needs the podman API socket).
    fn exec(&self, argv: Vec<String>) -> Result<Output> {
        self.cmd(argv).run().map_err(|e| {
            let msg = e.to_string();
            if msg.contains("podman.sock") && (msg.contains("no such file") || msg.contains("connection refused")) {
                e.context("podman API socket is not running (start it with `systemctl --user start podman.socket`)")
            } else {
                e
            }
        })
    }

    /// Run `action` to completion. Errors (with stderr) on a non-zero exit. Following logs are
    /// rejected because they never finish.
    pub fn run(&self, action: &ComposeAction) -> Result<Output> {
        if matches!(action, ComposeAction::Logs { follow: true, .. }) {
            bail!("following logs never finishes; run argv_for() in a terminal instead");
        }
        self.exec(self.argv_for(action))
    }

    /// `ps -a --format json`: the project's containers.
    pub fn ps(&self) -> Result<Vec<Container>> {
        let mut argv = self.base_argv();
        argv.extend(["ps".into(), "-a".into(), "--format".into(), "json".into()]);
        parse_containers(&self.exec(argv)?.stdout)
    }

    /// Services declared in the compose files (merged in order).
    pub fn model(&self) -> Result<ComposeModel> {
        let files: Vec<PathBuf> =
            self.files.iter().map(|f| if f.is_absolute() { f.clone() } else { self.dir.join(f) }).collect();
        load_files(&files)
    }

    /// Profiles considered active: `--profile` values plus `COMPOSE_PROFILES` from the extra env.
    fn effective_profiles(&self) -> Vec<String> {
        let mut p = self.profiles.clone();
        if let Some((_, v)) = self.env.iter().find(|(k, _)| k == "COMPOSE_PROFILES") {
            merge_list(&mut p, v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect());
        }
        p
    }

    /// File services merged with runtime state. Fails if either side fails; use
    /// [`Compose::model`], [`Compose::ps`] and [`merge_services`] to degrade gracefully.
    pub fn services(&self) -> Result<Vec<ComposeService>> {
        let model = self.model()?;
        let containers = self.ps()?;
        Ok(merge_services(&model, &containers, &self.effective_profiles()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPOSE: &str = r#"
name: shop
x-common: &common
  restart: unless-stopped
  depends_on: [db]
services:
  web:
    <<: *common
    build:
      context: ./web
      dockerfile: Dockerfile.dev
    ports:
      - "8080:80"
      - 9229
      - target: 443
        published: "8443"
        host_ip: 127.0.0.1
      - target: 53
        protocol: udp
  db:
    image: postgres:17
    container_name: shop-db
    ports: ["127.0.0.1:5432:5432"]
  worker:
    build: .
    depends_on:
      db:
        condition: service_healthy
      cache:
        condition: service_started
    profiles: [jobs]
  cache:
    image: redis:8.6-alpine
    profiles: ["jobs", "debug"]
"#;

    #[test]
    fn parses_services() {
        let m = parse_compose(COMPOSE).unwrap();
        assert_eq!(m.name.as_deref(), Some("shop"));
        let names: Vec<&str> = m.services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["web", "db", "worker", "cache"]);
        let web = &m.services[0];
        assert_eq!(web.build.as_deref(), Some("./web"));
        assert_eq!(web.dockerfile.as_deref(), Some("Dockerfile.dev"));
        assert_eq!(web.image, None);
        assert_eq!(web.ports, ["8080:80", "9229", "127.0.0.1:8443:443", "53/udp"]);
        assert_eq!(web.depends_on, ["db"]);
        let db = &m.services[1];
        assert_eq!(db.image.as_deref(), Some("postgres:17"));
        assert_eq!(db.container_name.as_deref(), Some("shop-db"));
        assert_eq!(db.ports, ["127.0.0.1:5432:5432"]);
        let worker = &m.services[2];
        assert_eq!(worker.build.as_deref(), Some("."));
        assert_eq!(worker.depends_on, ["db", "cache"]);
        assert_eq!(worker.profiles, ["jobs"]);
        assert_eq!(m.services[3].profiles, ["jobs", "debug"]);
        assert_eq!(parse_compose("").unwrap(), ComposeModel::default());
        assert!(parse_compose("- a\n- b\n").is_err());
    }

    #[test]
    fn merges_files() {
        let mut m = parse_compose(COMPOSE).unwrap();
        let over = parse_compose(
            "services:\n  db:\n    image: postgres:18\n    ports: ['5433:5432']\n  adminer:\n    image: adminer\n",
        )
        .unwrap();
        merge_models(&mut m, over);
        let db = m.services.iter().find(|s| s.name == "db").unwrap();
        assert_eq!(db.image.as_deref(), Some("postgres:18"));
        assert_eq!(db.ports, ["127.0.0.1:5432:5432", "5433:5432"]);
        assert_eq!(db.container_name.as_deref(), Some("shop-db"));
        assert_eq!(m.services.last().unwrap().name, "adminer");
        assert_eq!(m.name.as_deref(), Some("shop"));
    }

    #[test]
    fn discovery_default_and_variants() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for f in ["compose.yaml", "docker-compose.yml", "compose.override.yml", "compose.dev.yaml", "compose.ci.yml"] {
            std::fs::write(root.join(f), "services: {}\n").unwrap();
        }
        std::fs::write(root.join("compose.txt"), "").unwrap();
        let d = discover(root);
        assert!(!d.from_env);
        assert_eq!(d.files, [root.join("compose.yaml"), root.join("compose.override.yml")]);
        assert_eq!(d.variants, [root.join("compose.ci.yml"), root.join("compose.dev.yaml")]);
    }

    #[test]
    fn discovery_docker_compose_name_and_env() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("docker-compose.yml"), "services: {}\n").unwrap();
        std::fs::write(root.join("docker-compose.override.yaml"), "services: {}\n").unwrap();
        let d = discover(root);
        assert_eq!(d.files, [root.join("docker-compose.yml"), root.join("docker-compose.override.yaml")]);
        assert!(d.variants.is_empty());

        std::fs::write(root.join(".env"), "# files\nCOMPOSE_FILE=a.yaml:sub/b.yaml\n").unwrap();
        let d = discover(root);
        assert!(d.from_env);
        assert_eq!(d.files, [root.join("a.yaml"), root.join("sub/b.yaml")]);
        // docker-compose.override.yaml is now just a variant.
        assert_eq!(d.variants, [root.join("docker-compose.override.yaml")]);

        std::fs::write(root.join(".env"), "COMPOSE_PATH_SEPARATOR=,\nCOMPOSE_FILE=\"a.yaml, b.yaml\"\n").unwrap();
        assert_eq!(discover(root).files, [root.join("a.yaml"), root.join("b.yaml")]);

        let empty = tempfile::tempdir().unwrap();
        assert_eq!(discover(empty.path()), ComposeDiscovery::default());
    }

    #[test]
    fn argv_building() {
        let c = Compose::with_cli(vec!["docker".into(), "compose".into()], Path::new("/w"))
            .files(vec!["/w/compose.yaml".into(), "/w/compose.dev.yaml".into()])
            .profiles(vec!["debug".into()]);
        let base = ["docker", "compose", "-f", "/w/compose.yaml", "-f", "/w/compose.dev.yaml", "--profile", "debug"];
        let with = |extra: &[&str]| base.iter().chain(extra).map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(c.argv_for(&ComposeAction::Up { service: None, build: false }), with(&["up", "-d"]));
        assert_eq!(
            c.argv_for(&ComposeAction::Up { service: Some("web".into()), build: true }),
            with(&["up", "-d", "--build", "web"])
        );
        assert_eq!(c.argv_for(&ComposeAction::Down { volumes: true }), with(&["down", "--volumes"]));
        assert_eq!(c.argv_for(&ComposeAction::Restart(Some("db".into()))), with(&["restart", "db"]));
        assert_eq!(c.argv_for(&ComposeAction::Pull(None)), with(&["pull"]));
        assert_eq!(c.logs_argv(Some("web")), with(&["logs", "-f", "--tail", "200", "web"]));
        assert!(c.run(&ComposeAction::Logs { service: None, follow: true, tail: None }).is_err());
        assert!(ComposeAction::Build(None).is_long_running());
        assert!(!ComposeAction::Stop(None).is_long_running());

        let p = c.clone().project_name("x");
        assert_eq!(&p.base_argv()[2..4], ["-p", "x"]);
        let rp = ResolvedProfile {
            name: "dev".into(),
            env: vec![("A".into(), "1".into())],
            compose_files: vec![],
            compose_profiles: vec!["jobs".into()],
            warnings: vec![],
        };
        let applied = c.apply_profile(&rp);
        assert_eq!(applied.compose_files().len(), 2);
        assert_eq!(applied.active_profiles(), ["jobs"]);
        assert_eq!(applied.extra_env(), [("A".to_string(), "1".to_string())]);
    }

    #[test]
    fn merge_with_runtime() {
        let m = parse_compose(COMPOSE).unwrap();
        let containers = parse_containers(concat!(
            r#"{"ID":"aaa","Name":"shop-web-1","Names":"shop-web-1","Image":"shop-web","Project":"shop","Service":"web","State":"running","Status":"Up 5 minutes (healthy)","Health":"healthy","Publishers":[{"URL":"0.0.0.0","TargetPort":80,"PublishedPort":8080,"Protocol":"tcp"}]}"#,
            "\n",
            r#"{"ID":"bbb","Name":"shop-db","Names":"shop-db","Image":"postgres:17","Project":"shop","Service":"db","State":"exited","Status":"Exited (0) 1 hour ago","Health":"","Publishers":[]}"#,
            "\n",
            r#"{"ID":"ccc","Name":"shop-old-1","Names":"shop-old-1","Image":"x","Project":"shop","Service":"old","State":"exited","Status":"Exited (1)","Publishers":null}"#,
        ))
        .unwrap();
        let s = merge_services(&m, &containers, &["debug".to_string()]);
        let by = |n: &str| s.iter().find(|x| x.name == n).unwrap();
        assert_eq!(by("web").summary(), "running (healthy)");
        assert!(by("web").is_running());
        assert_eq!(by("web").containers[0].ports[0].to_string(), "0.0.0.0:8080->80/tcp");
        assert_eq!(by("db").summary(), "exited");
        assert_eq!(by("worker").summary(), "disabled (profile)");
        assert!(by("cache").enabled);
        assert_eq!(by("cache").summary(), "not created");
        assert!(by("old").def.is_none());
        assert_eq!(s.len(), 5);
    }
}
