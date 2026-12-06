//! Docker / Podman / Compose manager and environment profiles for the ez editor.
//!
//! Everything shells out to the container CLI (`docker` or `podman`) without a shell, with stdin
//! closed and `--format json` output parsed by `serde_json`. All calls block; the UI runs them on
//! background threads. Long-running or interactive commands (log following, `exec` shells,
//! `compose up`) are also offered as plain argv vectors so the UI can run them in a terminal pane.
//!
//! * [`Runtime`]: engine detection (`EZ_CONTAINER_CLI`), containers, images, volumes, networks,
//!   inspect, stats, logs and exec.
//! * [`compose`]: compose file discovery, YAML service parsing and `compose` actions.
//! * [`profiles`]: environment profiles from `.ez/profiles.toml` (not Docker-specific).
//! * [`dotenv`]: the `.env` parser shared by compose discovery and profiles.

pub use anyhow::Result;

mod cmd;
pub mod compose;
pub mod dotenv;
mod engine;
mod parse;
pub mod profiles;

pub use compose::{Compose, ComposeAction, ComposeDiscovery, ComposeModel, ComposeService, ServiceDef};
pub use engine::{CLI_ENV, ContainerAction, EngineKind, Runtime};
pub use parse::{
    parse_containers, parse_images, parse_inspect, parse_json_records, parse_networks, parse_ports, parse_stats,
    parse_volumes,
};
pub use profiles::{Profile, Profiles, ResolvedProfile};

/// Captured result of a finished command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// Exit code; None if killed by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// stdout followed by stderr (compose and `logs` write progress / container stderr there).
    pub fn combined(&self) -> String {
        let mut s = self.stdout.clone();
        if !s.is_empty() && !self.stderr.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str(&self.stderr);
        s
    }
}

/// A published (or exposed) port.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Port {
    /// Host address (`0.0.0.0`, `::`, `127.0.0.1`); None when not published.
    pub host_ip: Option<String>,
    /// Host port; None when the port is only exposed.
    pub host_port: Option<u16>,
    pub container_port: u16,
    /// `tcp`, `udp` or `sctp`.
    pub protocol: String,
}

impl std::fmt::Display for Port {
    /// Docker's notation: `0.0.0.0:8080->80/tcp`, `[::]:8080->80/tcp` or `80/tcp`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(hp) = self.host_port {
            match self.host_ip.as_deref() {
                Some(ip) if ip.contains(':') => write!(f, "[{ip}]:{hp}->")?,
                Some(ip) if !ip.is_empty() => write!(f, "{ip}:{hp}->")?,
                _ => write!(f, "{hp}->")?,
            }
        }
        write!(f, "{}/{}", self.container_port, self.protocol)
    }
}

/// Container lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerState {
    Created,
    Running,
    Paused,
    Restarting,
    Removing,
    Exited,
    Dead,
    /// Anything else the engine reported (lowercased).
    Other(String),
}

impl ContainerState {
    pub fn parse(s: &str) -> ContainerState {
        match s.trim().to_ascii_lowercase().as_str() {
            "created" | "configured" | "initialized" => ContainerState::Created,
            "running" | "up" => ContainerState::Running,
            "paused" => ContainerState::Paused,
            "restarting" => ContainerState::Restarting,
            "removing" => ContainerState::Removing,
            "exited" | "stopped" => ContainerState::Exited,
            "dead" => ContainerState::Dead,
            other => ContainerState::Other(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            ContainerState::Created => "created",
            ContainerState::Running => "running",
            ContainerState::Paused => "paused",
            ContainerState::Restarting => "restarting",
            ContainerState::Removing => "removing",
            ContainerState::Exited => "exited",
            ContainerState::Dead => "dead",
            ContainerState::Other(s) => s,
        }
    }
}

/// One row of `ps -a`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    /// Full ID.
    pub id: String,
    pub names: Vec<String>,
    pub image: String,
    pub command: String,
    pub state: ContainerState,
    /// Human status, e.g. `Up 2 hours (healthy)`, `Exited (0) 3 weeks ago`.
    pub status: String,
    pub ports: Vec<Port>,
    /// Creation time as the engine printed it.
    pub created: String,
    /// Creation time as Unix seconds, when it could be determined.
    pub created_unix: Option<i64>,
    /// `healthy`, `unhealthy`, `starting`; None when there is no health check.
    pub health: Option<String>,
    pub labels: Vec<(String, String)>,
    /// `com.docker.compose.project` (or `io.podman.compose.project`).
    pub compose_project: Option<String>,
    /// `com.docker.compose.service` (or `io.podman.compose.service`).
    pub compose_service: Option<String>,
}

impl Container {
    /// First name, or the short ID.
    pub fn name(&self) -> &str {
        self.names.first().map(String::as_str).unwrap_or_else(|| self.short_id())
    }

    /// First 12 characters of the ID.
    pub fn short_id(&self) -> &str {
        let id = self.id.strip_prefix("sha256:").unwrap_or(&self.id);
        id.get(..12).unwrap_or(id)
    }

    pub fn label(&self, key: &str) -> Option<&str> {
        self.labels.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, ContainerState::Running | ContainerState::Restarting)
    }
}

/// One row of `images`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub id: String,
    /// `<none>` for dangling images.
    pub repository: String,
    /// `<none>` for dangling images.
    pub tag: String,
    /// Human size as printed by the engine (docker) or formatted from bytes (podman).
    pub size: String,
    pub size_bytes: Option<u64>,
    pub created: String,
    pub created_unix: Option<i64>,
    /// Number of containers using the image, when reported.
    pub containers: Option<u64>,
    /// Untagged image (prunable by `image prune`).
    pub dangling: bool,
}

impl Image {
    /// `repository:tag`, or the short ID for dangling images.
    pub fn reference(&self) -> String {
        if self.dangling || self.repository == "<none>" {
            let id = self.id.strip_prefix("sha256:").unwrap_or(&self.id);
            id.get(..12).unwrap_or(id).to_string()
        } else {
            format!("{}:{}", self.repository, self.tag)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
    pub scope: String,
    pub labels: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub scope: String,
    pub internal: bool,
}

/// One row of `stats --no-stream`.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub id: String,
    pub name: String,
    pub cpu_percent: Option<f64>,
    /// e.g. `12.5MiB / 15.5GiB`.
    pub mem_usage: String,
    pub mem_percent: Option<f64>,
    pub net_io: String,
    pub block_io: String,
    pub pids: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// `bind`, `volume`, `tmpfs`, ...
    pub kind: String,
    /// Volume name, when `kind == "volume"`.
    pub name: Option<String>,
    pub source: String,
    pub destination: String,
    pub read_write: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    /// `healthy`, `unhealthy`, `starting`.
    pub status: String,
    pub failing_streak: u64,
    /// Output of the most recent health check.
    pub last_output: Option<String>,
}

/// `inspect` of one container: the pretty-printed JSON plus a few parsed fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspect {
    /// Pretty-printed JSON object.
    pub raw: String,
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: ContainerState,
    pub env: Vec<(String, String)>,
    pub mounts: Vec<Mount>,
    pub ports: Vec<Port>,
    pub health: Option<Health>,
}
