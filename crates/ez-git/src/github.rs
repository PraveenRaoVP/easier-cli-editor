//! GitHub integration through the `gh` CLI.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

/// A pull request as reported by `gh`.
#[derive(Debug, Clone)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub head: String,
    pub base: String,
    pub state: String,
    pub url: String,
    pub is_draft: bool,
    pub body: String,
    pub review_decision: Option<String>,
    /// Summarised check status, e.g. "3/4 passing".
    pub checks: Option<String>,
}

const PR_FIELDS: &str =
    "number,title,author,headRefName,baseRefName,state,url,isDraft,body,reviewDecision,statusCheckRollup";
const TIMEOUT: Duration = Duration::from_secs(120);

/// Whether `gh` is on PATH.
pub fn available() -> bool {
    let Some(path) = std::env::var_os("PATH") else { return false };
    std::env::split_paths(&path).any(|dir| dir.join("gh").is_file())
}

/// Run gh in `dir`; returns (stdout, stderr) on success, Err(stderr) on failure or timeout.
fn gh(dir: &Path, args: &[&str]) -> Result<(String, String)> {
    let mut child = Command::new("gh")
        .args(args)
        .current_dir(dir)
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_SPINNER_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to run gh (is the GitHub CLI installed?)")?;
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
    let t_out = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = so.read_to_end(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = se.read_to_end(&mut s);
        s
    });
    let started = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if started.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = String::from_utf8_lossy(&t_out.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&t_err.join().unwrap_or_default()).into_owned();
    match status {
        None => Err(anyhow!("gh {} timed out", args.first().copied().unwrap_or(""))),
        Some(st) if st.success() => Ok((stdout, stderr)),
        Some(st) => {
            let msg = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
            if msg.is_empty() { Err(anyhow!("gh exited with {st}")) } else { Err(anyhow!("{msg}")) }
        }
    }
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn summarize_checks(v: &Value) -> Option<String> {
    let items = v.as_array()?;
    if items.is_empty() {
        return None;
    }
    let passing = items
        .iter()
        .filter(|c| {
            let concl = c.get("conclusion").and_then(Value::as_str).unwrap_or("");
            let state = c.get("state").and_then(Value::as_str).unwrap_or("");
            matches!(concl, "SUCCESS" | "NEUTRAL" | "SKIPPED") || state == "SUCCESS"
        })
        .count();
    Some(format!("{passing}/{} passing", items.len()))
}

pub(crate) fn parse_pr(v: &Value) -> PullRequest {
    let review = str_field(v, "reviewDecision");
    PullRequest {
        number: v.get("number").and_then(Value::as_u64).unwrap_or(0),
        title: str_field(v, "title"),
        author: v.get("author").map(|a| str_field(a, "login")).unwrap_or_default(),
        head: str_field(v, "headRefName"),
        base: str_field(v, "baseRefName"),
        state: str_field(v, "state"),
        url: str_field(v, "url"),
        is_draft: v.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        body: str_field(v, "body"),
        review_decision: if review.is_empty() { None } else { Some(review) },
        checks: v.get("statusCheckRollup").and_then(summarize_checks),
    }
}

/// `gh auth status` output.
pub fn auth_status(repo_root: &Path) -> Result<String> {
    let (o, e) = gh(repo_root, &["auth", "status"])?;
    Ok(format!("{o}{e}"))
}

/// List pull requests. `state`: open|closed|merged|all.
pub fn list_prs(repo_root: &Path, state: &str, limit: usize) -> Result<Vec<PullRequest>> {
    let limit = limit.max(1).to_string();
    let (o, _) = gh(repo_root, &["pr", "list", "--state", state, "--limit", &limit, "--json", PR_FIELDS])?;
    let v: Value = serde_json::from_str(&o).context("unexpected output from gh pr list")?;
    Ok(v.as_array().map(|a| a.iter().map(parse_pr).collect()).unwrap_or_default())
}

pub fn view_pr(repo_root: &Path, number: u64) -> Result<PullRequest> {
    let n = number.to_string();
    let (o, _) = gh(repo_root, &["pr", "view", &n, "--json", PR_FIELDS])?;
    let v: Value = serde_json::from_str(&o).context("unexpected output from gh pr view")?;
    Ok(parse_pr(&v))
}

pub fn pr_diff(repo_root: &Path, number: u64) -> Result<Vec<super::FileDiff>> {
    let n = number.to_string();
    let (o, _) = gh(repo_root, &["pr", "diff", &n, "--color=never"])?;
    Ok(super::parse_unified_diff(&o))
}

/// Create a PR for the current branch; returns its URL.
pub fn create_pr(repo_root: &Path, title: &str, body: &str, base: Option<&str>, draft: bool) -> Result<String> {
    let mut args = vec!["pr", "create", "--title", title, "--body", body];
    if let Some(b) = base {
        args.extend(["--base", b]);
    }
    if draft {
        args.push("--draft");
    }
    let (o, e) = gh(repo_root, &args)?;
    let url = o.lines().chain(e.lines()).rev().find(|l| l.trim_start().starts_with("http"));
    Ok(url.map(|u| u.trim().to_string()).unwrap_or_else(|| o.trim().to_string()))
}

pub fn checkout_pr(repo_root: &Path, number: u64) -> Result<()> {
    let n = number.to_string();
    gh(repo_root, &["pr", "checkout", &n]).map(|_| ())
}

/// `action`: approve|comment|request-changes.
pub fn review_pr(repo_root: &Path, number: u64, action: &str, body: &str) -> Result<()> {
    let flag = match action {
        "approve" => "--approve",
        "comment" => "--comment",
        "request-changes" => "--request-changes",
        other => return Err(anyhow!("unknown review action: {other}")),
    };
    let n = number.to_string();
    let mut args = vec!["pr", "review", &n, flag];
    if !body.is_empty() {
        args.extend(["--body", body]);
    }
    gh(repo_root, &args).map(|_| ())
}

/// `method`: merge|squash|rebase.
pub fn merge_pr(repo_root: &Path, number: u64, method: &str) -> Result<()> {
    let flag = match method {
        "merge" => "--merge",
        "squash" => "--squash",
        "rebase" => "--rebase",
        other => return Err(anyhow!("unknown merge method: {other}")),
    };
    let n = number.to_string();
    gh(repo_root, &["pr", "merge", &n, flag]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pr_json() {
        let v: Value = serde_json::from_str(
            r#"{"number":7,"title":"Fix","author":{"login":"bob"},"headRefName":"fix","baseRefName":"main",
            "state":"OPEN","url":"https://x/7","isDraft":true,"body":"b","reviewDecision":"",
            "statusCheckRollup":[{"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"},
            {"__typename":"CheckRun","status":"COMPLETED","conclusion":"FAILURE"},
            {"__typename":"StatusContext","state":"SUCCESS"}]}"#,
        )
        .unwrap();
        let pr = parse_pr(&v);
        assert_eq!(pr.number, 7);
        assert_eq!(pr.author, "bob");
        assert!(pr.is_draft);
        assert_eq!(pr.review_decision, None);
        assert_eq!(pr.checks.as_deref(), Some("2/3 passing"));
    }
}
