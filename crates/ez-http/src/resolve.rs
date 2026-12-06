//! Variable resolution: turns an [`HttpRequest`] into a concrete [`ResolvedRequest`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::json::{json_path, value_to_text};
use crate::util;
use crate::{Environment, HttpError, HttpFile, Response};

/// Last responses of named requests, for `{{name.response.body.$.x}}` chaining.
#[derive(Debug, Clone, Default)]
pub struct ResponseStore {
    responses: HashMap<String, Response>,
}

impl ResponseStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Remember `response` as the last response of the request called `name`.
    pub fn insert(&mut self, name: impl Into<String>, response: Response) {
        self.responses.insert(name.into(), response);
    }

    pub fn get(&self, name: &str) -> Option<&Response> {
        self.responses.get(name)
    }

    pub fn remove(&mut self, name: &str) -> Option<Response> {
        self.responses.remove(name)
    }

    pub fn clear(&mut self) {
        self.responses.clear();
    }
}

/// A request with every variable substituted, ready to send.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedRequest {
    pub name: Option<String>,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// From `# @no-redirect`.
    pub no_redirect: bool,
    /// From `# @timeout`.
    pub timeout: Option<Duration>,
    /// From `# @connection-timeout`.
    pub connection_timeout: Option<Duration>,
}

impl ResolvedRequest {
    /// First header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

const MAX_DEPTH: usize = 16;

struct Resolver<'a> {
    file: &'a HttpFile,
    env: &'a Environment,
    responses: &'a ResponseStore,
}

/// Resolve request number `index` of `file`.
///
/// Lookup order for `{{name}}`: system variables (`$...`), chained responses
/// (`req.response.body.<jsonpath>` / `req.response.headers.<Name>`), file variables defined above
/// the request (the nearest definition wins), then environment variables. Values may themselves
/// contain `{{...}}`; a file variable's value sees only variables defined above it, so
/// `@host = {{host}}` reads the environment's `host`.
///
/// Body lines `< path` are replaced by the file's bytes, `<@ path` by its text with variables
/// substituted; relative paths are relative to the `.http` file's directory.
/// `Authorization: Basic user:password` (or `user password`) is base64-encoded automatically.
pub fn resolve(
    file: &HttpFile,
    index: usize,
    env: &Environment,
    responses: &ResponseStore,
) -> Result<ResolvedRequest, HttpError> {
    let req =
        file.requests.get(index).ok_or_else(|| HttpError::InvalidRequest(format!("no request #{index} in file")))?;
    let r = Resolver { file, env, responses };
    let line = req.request_line;
    let mut url = r.substitute(&req.url, line, 0)?;
    if !url.contains("://") {
        if url.starts_with('/') {
            // `GET /path` with a `Host:` header.
            if let Some((_, host)) = req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("host")) {
                url = format!("http://{}{url}", r.substitute(host, line, 0)?);
            }
        } else {
            url = format!("http://{url}");
        }
    }
    let mut headers = Vec::with_capacity(req.headers.len());
    for (k, v) in &req.headers {
        let k = r.substitute(k, line, 0)?;
        let mut v = r.substitute(v, line, 0)?;
        if k.eq_ignore_ascii_case("authorization") {
            v = basic_auth(&v);
        }
        headers.push((k, v));
    }
    let body = match &req.body {
        Some(b) => r.body(b, line)?,
        None => Vec::new(),
    };
    Ok(ResolvedRequest {
        name: req.name.clone(),
        method: req.method.clone(),
        url,
        headers,
        body,
        no_redirect: req.settings.no_redirect,
        timeout: req.settings.timeout,
        connection_timeout: req.settings.connection_timeout,
    })
}

/// `Basic user:pass` / `Basic user pass` -> `Basic base64(user:pass)`; anything else unchanged.
fn basic_auth(value: &str) -> String {
    let Some(rest) = value.strip_prefix("Basic ").or_else(|| value.strip_prefix("basic ")) else {
        return value.to_string();
    };
    let rest = rest.trim();
    let creds = if rest.contains(':') {
        rest.to_string()
    } else if let Some((u, p)) = rest.split_once(char::is_whitespace) {
        format!("{u}:{}", p.trim())
    } else {
        return value.to_string();
    };
    format!("Basic {}", util::base64(creds.as_bytes()))
}

impl Resolver<'_> {
    fn base_dir(&self) -> PathBuf {
        self.file.dir().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
    }

    fn read_file(&self, path: &str) -> Result<Vec<u8>, HttpError> {
        let p = Path::new(path.trim());
        let p = if p.is_absolute() { p.to_path_buf() } else { self.base_dir().join(p) };
        std::fs::read(&p).map_err(|e| HttpError::io(&p, e))
    }

    fn body(&self, body: &str, line: usize) -> Result<Vec<u8>, HttpError> {
        let mut out = Vec::new();
        let lines: Vec<&str> = body.split('\n').collect();
        for (i, l) in lines.iter().enumerate() {
            let t = l.trim_start();
            if let Some(path) = t.strip_prefix("<@") {
                let path = self.substitute(path, line, 0)?;
                let text = String::from_utf8_lossy(&self.read_file(&path)?).into_owned();
                out.extend_from_slice(self.substitute(&text, line, 0)?.as_bytes());
            } else if let Some(path) = t.strip_prefix("< ") {
                let path = self.substitute(path, line, 0)?;
                out.extend_from_slice(&self.read_file(&path)?);
            } else {
                out.extend_from_slice(self.substitute(l, line, 0)?.as_bytes());
            }
            if i + 1 < lines.len() {
                out.push(b'\n');
            }
        }
        Ok(out)
    }

    /// Replace every `{{expr}}` in `text`, as seen from 0-based `line`.
    fn substitute(&self, text: &str, line: usize, depth: usize) -> Result<String, HttpError> {
        if depth > MAX_DEPTH {
            return Err(HttpError::InvalidRequest(format!("variable recursion too deep in `{text}`")));
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                out.push_str(&rest[start..]);
                return Ok(out);
            };
            let expr = after[..end].trim();
            out.push_str(&self.lookup(expr, line, depth)?);
            rest = &after[end + 2..];
        }
        out.push_str(rest);
        Ok(out)
    }

    fn lookup(&self, expr: &str, line: usize, depth: usize) -> Result<String, HttpError> {
        let unresolved = || HttpError::UnresolvedVariable(expr.to_string());
        if let Some(sys) = expr.strip_prefix('$') {
            return self.system(sys, line, depth).ok_or_else(unresolved)?;
        }
        if let Some(v) = self.chained(expr) {
            return v;
        }
        if let Some(var) = self.file.variables.iter().rev().find(|v| v.name == expr && v.line < line) {
            return self.substitute(&var.value, var.line, depth + 1);
        }
        if let Some(v) = self.env.variables.get(expr) {
            // Environment values may reference other environment variables only.
            return self.substitute(v, 0, depth + 1);
        }
        Err(unresolved())
    }

    /// `name.response.body.<path>` / `name.response.headers.<Header>`.
    fn chained(&self, expr: &str) -> Option<Result<String, HttpError>> {
        let (name, rest) = expr.split_once(".response.")?;
        let Some(resp) = self.responses.get(name) else {
            return Some(Err(HttpError::UnresolvedVariable(format!(
                "{expr} (request `{name}` has no response yet; run it first)"
            ))));
        };
        let missing = || Some(Err(HttpError::UnresolvedVariable(expr.to_string())));
        if let Some(h) = rest.strip_prefix("headers.") {
            return match resp.header(h) {
                Some(v) => Some(Ok(v.to_string())),
                None => missing(),
            };
        }
        let path = rest.strip_prefix("body").map(|p| p.strip_prefix('.').unwrap_or(p))?;
        let path = if path.is_empty() { "*" } else { path };
        if path == "*" {
            return Some(Ok(resp.body_text()));
        }
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&resp.body) else { return missing() };
        match json_path(&json, path) {
            Some(v) => Some(Ok(value_to_text(v))),
            None => missing(),
        }
    }

    /// System variables. `None` = unknown variable.
    fn system(&self, sys: &str, line: usize, depth: usize) -> Option<Result<String, HttpError>> {
        if let Some(rest) = sys.strip_prefix("random.integer") {
            let inner = rest.trim().trim_start_matches('(').trim_end_matches(')');
            let mut it = inner.split(',').map(|s| s.trim().parse::<i64>());
            let min = it.next().and_then(Result::ok).unwrap_or(0);
            let max = it.next().and_then(Result::ok).unwrap_or(1000);
            return Some(Ok(util::random_range(min, max).to_string()));
        }
        let (name, args) = match sys.split_once(char::is_whitespace) {
            Some((n, a)) => (n, a.trim()),
            None => (sys, ""),
        };
        let argv = split_args(args);
        let now = util::now_millis();
        let with_offset = |argv: &[String]| -> Option<i64> {
            match argv {
                [] => Some(now),
                [amount, unit, ..] => util::apply_offset(now, amount.parse().ok()?, unit),
                _ => None,
            }
        };
        let v = match name {
            "uuid" | "guid" | "random.uuid" => util::uuid_v4(),
            "timestamp" => (with_offset(&argv)? / 1000).to_string(),
            "isoTimestamp" => util::iso8601(now),
            "randomInt" => {
                let min = argv.first().and_then(|s| s.parse().ok()).unwrap_or(0);
                let max = argv.get(1).and_then(|s| s.parse().ok()).unwrap_or(1000);
                util::random_range(min, max).to_string()
            }
            "datetime" | "localDatetime" => {
                let fmt = argv.first().map(String::as_str).unwrap_or("iso8601");
                let ms = with_offset(argv.get(1..).unwrap_or_default())?;
                match fmt {
                    "iso8601" => util::iso8601(ms),
                    "rfc1123" => util::rfc1123(ms),
                    custom => util::custom_format(ms, custom),
                }
            }
            "processEnv" => {
                let key = self.indirect(argv.first()?, line, depth)?;
                return Some(
                    std::env::var(&key).map_err(|_| HttpError::UnresolvedVariable(format!("$processEnv {key}"))),
                );
            }
            "dotenv" => {
                let key = self.indirect(argv.first()?, line, depth)?;
                return Some(
                    self.env.dotenv.get(&key).cloned().ok_or(HttpError::UnresolvedVariable(format!("$dotenv {key}"))),
                );
            }
            _ => return None,
        };
        Some(Ok(v))
    }

    /// `%NAME` means "the variable NAME holds the key"; plain `NAME` is the key itself.
    fn indirect(&self, arg: &str, line: usize, depth: usize) -> Option<String> {
        match arg.strip_prefix('%') {
            Some(var) => self.lookup(var, line, depth + 1).ok(),
            None => Some(arg.to_string()),
        }
    }
}

/// Split system-variable arguments, honouring `"quoted strings"` and `'single quotes'`.
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                has = true;
            }
            None if c.is_whitespace() => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            None => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}
