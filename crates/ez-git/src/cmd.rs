//! Spawning `git` processes safely (no shell, no prompts, stable output).

use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, anyhow};

/// Builder around a single `git` invocation.
pub(crate) struct GitCmd {
    cmd: Command,
    stdin: Option<Vec<u8>>,
}

impl GitCmd {
    pub(crate) fn new(dir: &Path) -> Self {
        let mut cmd = Command::new("git");
        cmd.current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("GIT_PAGER", "cat")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args(["-c", "core.quotepath=off", "-c", "color.ui=false"])
            .stdin(Stdio::null());
        GitCmd { cmd, stdin: None }
    }

    /// Mark as read-only: avoid taking optional locks (e.g. index refresh in `status`).
    pub(crate) fn readonly(mut self) -> Self {
        self.cmd.env("GIT_OPTIONAL_LOCKS", "0");
        self
    }

    /// Settings for commands that talk to remotes: never block on an SSH passphrase/host prompt.
    pub(crate) fn network(mut self, dir: &Path) -> Self {
        let has_env = std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some();
        if !has_env {
            let configured = GitCmd::new(dir)
                .readonly()
                .args(["config", "--get", "core.sshCommand"])
                .run()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            if !configured {
                self.cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
            }
        }
        self
    }

    /// Supply ephemeral HTTPS credentials or fall back to `gh auth git-credential` when logged in.
    pub(crate) fn https_auth(mut self, auth: Option<&(String, String)>, dir: &Path) -> Self {
        if let Some((user, pass)) = auth {
            self.cmd
                .env("EZ_GIT_USER", user)
                .env("EZ_GIT_PASS", pass)
                .args([
                    "-c",
                    "credential.helper=",
                    "-c",
                    "credential.helper=!f() { [ \"$1\" = get ] && printf \"username=%s\\npassword=%s\\n\" \"$EZ_GIT_USER\" \"$EZ_GIT_PASS\"; }; f",
                ]);
            return self;
        }
        let has_helper = GitCmd::new(dir)
            .readonly()
            .args(["config", "--get-all", "credential.helper"])
            .run()
            .is_ok_and(|s| s.lines().any(|l| !l.trim().is_empty()));
        if !has_helper
            && Command::new("gh")
                .args(["auth", "status"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        {
            self.cmd.args(["-c", "credential.helper=", "-c", "credential.helper=!gh auth git-credential"]);
        }
        self
    }

    pub(crate) fn arg(mut self, a: impl AsRef<OsStr>) -> Self {
        self.cmd.arg(a);
        self
    }

    pub(crate) fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.cmd.args(args);
        self
    }

    pub(crate) fn env(mut self, k: &str, v: &str) -> Self {
        self.cmd.env(k, v);
        self
    }

    pub(crate) fn stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(data.into());
        self
    }

    /// Run and return the raw output; only fails if git could not be spawned.
    pub(crate) fn output(mut self) -> Result<Output> {
        self.cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        if self.stdin.is_some() {
            self.cmd.stdin(Stdio::piped());
        }
        let mut child = self.cmd.spawn().context("failed to run git (is it installed?)")?;
        let writer = match (self.stdin.take(), child.stdin.take()) {
            (Some(data), Some(mut pipe)) => Some(std::thread::spawn(move || {
                let _ = pipe.write_all(&data);
            })),
            _ => None,
        };
        let out = child.wait_with_output().context("failed to wait for git")?;
        if let Some(w) = writer {
            let _ = w.join();
        }
        Ok(out)
    }

    /// Run; on success return stdout, otherwise Err with stderr.
    pub(crate) fn run(self) -> Result<String> {
        let out = self.output()?;
        if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) } else { Err(failure(&out)) }
    }

    /// Run; on success return stdout followed by stderr, otherwise Err with stderr.
    pub(crate) fn run_combined(self) -> Result<String> {
        let out = self.output()?;
        if out.status.success() { Ok(combined(&out)) } else { Err(failure(&out)) }
    }

    /// Run and report only success.
    pub(crate) fn ok(self) -> Result<()> {
        self.run().map(|_| ())
    }
}

pub(crate) fn combined(out: &Output) -> String {
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !s.is_empty() && !err.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    s.push_str(&err);
    s
}

pub(crate) fn failure(out: &Output) -> anyhow::Error {
    let err = String::from_utf8_lossy(&out.stderr);
    let err = err.trim();
    if !err.is_empty() {
        return anyhow!("{err}");
    }
    let so = String::from_utf8_lossy(&out.stdout);
    let so = so.trim();
    if !so.is_empty() {
        return anyhow!("{so}");
    }
    anyhow!("git exited with {}", out.status)
}
