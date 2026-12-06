//! Spawning container CLI processes (no shell, stdin closed, stderr captured).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, anyhow};

use crate::{Output, Result};

/// Builder around a single CLI invocation. `argv[0]` is the program.
#[derive(Debug, Clone)]
pub(crate) struct Cmd {
    argv: Vec<String>,
    dir: Option<PathBuf>,
    env: Vec<(String, String)>,
}

impl Cmd {
    pub(crate) fn new(argv: Vec<String>) -> Self {
        Cmd { argv, dir: None, env: Vec::new() }
    }

    pub(crate) fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.argv.extend(args.into_iter().map(Into::into));
        self
    }

    pub(crate) fn dir(mut self, dir: &Path) -> Self {
        self.dir = Some(dir.to_path_buf());
        self
    }

    pub(crate) fn envs(mut self, env: &[(String, String)]) -> Self {
        self.env.extend(env.iter().cloned());
        self
    }

    /// Run and capture output; only fails if the program could not be spawned.
    pub(crate) fn output(&self) -> Result<Output> {
        let (prog, rest) = self.argv.split_first().ok_or_else(|| anyhow!("empty command line"))?;
        let mut cmd = Command::new(prog);
        cmd.args(rest)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Keep the CLIs' output plain and stable.
            .env("NO_COLOR", "1")
            .env("COMPOSE_ANSI", "never")
            .env("COMPOSE_PROGRESS", "plain")
            .env("PODMAN_COMPOSE_WARNING_LOGS", "false");
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        if let Some(d) = &self.dir {
            cmd.current_dir(d);
        }
        let out = cmd.output().with_context(|| format!("failed to run {prog} (is it installed?)"))?;
        Ok(Output {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    /// Run; on success return the output, otherwise Err with stderr (or stdout).
    pub(crate) fn run(&self) -> Result<Output> {
        let out = self.output()?;
        if out.success() { Ok(out) } else { Err(failure(&self.argv[0], &out)) }
    }

    /// Run and return stdout on success.
    pub(crate) fn stdout(&self) -> Result<String> {
        self.run().map(|o| o.stdout)
    }

    /// Does the command exit 0? False if it cannot be spawned.
    pub(crate) fn succeeds(&self) -> bool {
        self.output().map(|o| o.success()).unwrap_or(false)
    }
}

pub(crate) fn failure(prog: &str, out: &Output) -> anyhow::Error {
    let err = out.stderr.trim();
    if !err.is_empty() {
        return anyhow!("{err}");
    }
    let so = out.stdout.trim();
    if !so.is_empty() {
        return anyhow!("{so}");
    }
    match out.code {
        Some(c) => anyhow!("{prog} exited with status {c}"),
        None => anyhow!("{prog} was terminated by a signal"),
    }
}
