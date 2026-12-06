//! Parser for `.http` / `.rest` request files.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::HttpError;

/// A parsed request file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HttpFile {
    /// Where the file lives; relative `< ./body.json` paths and `.env` lookup use its directory.
    pub path: Option<PathBuf>,
    /// File variables (`@name = value`) in file order.
    pub variables: Vec<FileVariable>,
    /// Requests in file order.
    pub requests: Vec<HttpRequest>,
}

/// `@name = value`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileVariable {
    pub name: String,
    /// Raw value; may contain `{{...}}` references, resolved lazily.
    pub value: String,
    /// 0-based line of the definition. A variable is visible to requests below it.
    pub line: usize,
}

/// Per-request settings given as comment directives (`# @no-redirect`, `# @timeout 5`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestSettings {
    /// `# @no-redirect`: do not follow redirects.
    pub no_redirect: bool,
    /// `# @timeout 5` (seconds; `500 ms`, `2 m` also accepted).
    pub timeout: Option<Duration>,
    /// `# @connection-timeout 2`.
    pub connection_timeout: Option<Duration>,
}

/// One request block, unresolved (variables still in place).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// `# @name foo` or the text after `###`.
    pub name: Option<String>,
    /// Upper-cased method; `GET` when omitted.
    pub method: String,
    /// Raw URL with continuation lines joined.
    pub url: String,
    /// `HTTP/1.1` etc. if given on the request line.
    pub http_version: Option<String>,
    /// Raw headers in order.
    pub headers: Vec<(String, String)>,
    /// Raw body text (lines joined with `\n`), possibly containing `< file` lines.
    pub body: Option<String>,
    pub settings: RequestSettings,
    /// 0-based, half-open range of lines belonging to this block (separator line included).
    pub lines: Range<usize>,
    /// 0-based line of the request line.
    pub request_line: usize,
}

impl HttpRequest {
    /// The name, or `METHOD url` when unnamed (for lists and tabs).
    pub fn label(&self) -> String {
        match &self.name {
            Some(n) => n.clone(),
            None => format!("{} {}", self.method, self.url),
        }
    }
}

impl HttpFile {
    /// Index and request whose block contains the 0-based `line`.
    pub fn request_at_line(&self, line: usize) -> Option<(usize, &HttpRequest)> {
        self.requests.iter().enumerate().find(|(_, r)| r.lines.contains(&line))
    }

    /// Index of the request named `name`.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.requests.iter().position(|r| r.name.as_deref() == Some(name))
    }

    /// Directory of the file, if known.
    pub fn dir(&self) -> Option<&Path> {
        self.path.as_deref().and_then(Path::parent)
    }
}

/// Index and request whose block contains the 0-based `line` ("run the request under the cursor").
pub fn request_at_line(file: &HttpFile, line: usize) -> Option<(usize, &HttpRequest)> {
    file.request_at_line(line)
}

/// Read and parse a request file.
pub fn parse_file(path: &Path) -> Result<HttpFile, HttpError> {
    let text = std::fs::read_to_string(path).map_err(|e| HttpError::io(path, e))?;
    let mut file = parse(&text);
    file.path = Some(path.to_path_buf());
    Ok(file)
}

const KNOWN_METHODS: [&str; 15] = [
    "GET",
    "POST",
    "PUT",
    "PATCH",
    "DELETE",
    "HEAD",
    "OPTIONS",
    "TRACE",
    "CONNECT",
    "PROPFIND",
    "PROPPATCH",
    "MKCOL",
    "COPY",
    "MOVE",
    "LOCK",
];

fn is_separator(line: &str) -> bool {
    line.trim_start().starts_with("###")
}

fn comment_text(line: &str) -> Option<&str> {
    let t = line.trim_start();
    t.strip_prefix('#').or_else(|| t.strip_prefix("//")).map(str::trim)
}

/// `@name = value` (also `@name=value`).
fn file_variable(line: &str) -> Option<(String, String)> {
    let t = line.trim_start().strip_prefix('@')?;
    let eq = t.find('=')?;
    let name = t[..eq].trim();
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '$')) {
        return None;
    }
    Some((name.to_string(), t[eq + 1..].trim().to_string()))
}

fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let (num, unit) = match s.find(|c: char| !c.is_ascii_digit() && c != '.') {
        Some(i) => (s[..i].trim(), s[i..].trim()),
        None => (s, ""),
    };
    let n: f64 = num.parse().ok()?;
    let secs = match unit {
        "" | "s" | "sec" => n,
        "ms" => n / 1000.0,
        "m" | "min" => n * 60.0,
        _ => return None,
    };
    (secs >= 0.0).then(|| Duration::from_secs_f64(secs))
}

/// Header line: `Name: value` where `Name` is an HTTP token.
fn header_line(line: &str) -> Option<(String, String)> {
    let colon = line.find(':')?;
    let name = line[..colon].trim_end();
    if name.is_empty()
        || name.starts_with(char::is_whitespace)
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~{}".contains(&b))
    {
        return None;
    }
    // `{{var}}: value` is allowed, but `{` alone (a JSON body) is not a header.
    if name.contains(['{', '}']) && !(name.starts_with("{{") && name.ends_with("}}")) {
        return None;
    }
    Some((name.to_string(), line[colon + 1..].trim().to_string()))
}

fn split_request_line(line: &str) -> (String, String, Option<String>) {
    let mut line = line.trim().to_string();
    let mut version = None;
    if let Some(idx) = line.rfind(" HTTP/") {
        let v = line[idx + 1..].trim();
        if !v.contains(' ') {
            version = Some(v.to_string());
            line.truncate(idx);
        }
    }
    let line = line.trim();
    if let Some((first, rest)) = line.split_once(char::is_whitespace) {
        let upper = first.to_ascii_uppercase();
        let is_method = KNOWN_METHODS.contains(&upper.as_str())
            || (first.len() > 1 && first.bytes().all(|b| b.is_ascii_uppercase() || b == b'-'));
        if is_method {
            return (upper, rest.trim().to_string(), version);
        }
    }
    ("GET".to_string(), line.to_string(), version)
}

#[derive(PartialEq)]
enum State {
    Pre,
    Url,
    Headers,
    Body,
}

/// Parse `.http` text. Never fails: unrecognised lines are treated leniently.
pub fn parse(text: &str) -> HttpFile {
    let lines: Vec<&str> = text.lines().collect();
    let mut file = HttpFile::default();

    // Split into blocks at `###` lines.
    let mut starts = vec![0usize];
    for (i, l) in lines.iter().enumerate() {
        if i > 0 && is_separator(l) {
            starts.push(i);
        }
    }
    for (bi, &start) in starts.iter().enumerate() {
        let end = starts.get(bi + 1).copied().unwrap_or(lines.len());
        parse_block(&lines, start..end.max(start), &mut file);
    }
    // A trailing empty block (file ending in `###`) still owns its line, so nothing to do.
    file
}

fn parse_block(lines: &[&str], range: Range<usize>, file: &mut HttpFile) {
    let mut name: Option<String> = None;
    let mut settings = RequestSettings::default();
    let mut state = State::Pre;
    let mut method = String::new();
    let mut url = String::new();
    let mut version = None;
    let mut request_line = 0;
    let mut headers = Vec::new();
    let mut body: Vec<&str> = Vec::new();
    let mut in_handler = false;

    let mut i = range.start;
    if i < range.end && is_separator(lines[i]) {
        let title = lines[i].trim().trim_start_matches('#').trim();
        if !title.is_empty() {
            name = Some(title.to_string());
        }
        i += 1;
    }
    while i < range.end {
        let line = lines[i];
        let trimmed = line.trim();
        match state {
            State::Pre => {
                if trimmed.is_empty() {
                } else if let Some(c) = comment_text(line) {
                    directive(c, &mut name, &mut settings);
                } else if let Some((n, v)) = file_variable(line) {
                    file.variables.push(FileVariable { name: n, value: v, line: i });
                } else {
                    let (m, u, v) = split_request_line(trimmed);
                    method = m;
                    url = u;
                    version = v;
                    request_line = i;
                    state = State::Url;
                }
            }
            State::Url | State::Headers => {
                if state == State::Url
                    && (trimmed.starts_with('?')
                        || trimmed.starts_with('&')
                        || (line.starts_with(char::is_whitespace) && trimmed.starts_with('/')))
                {
                    url.push_str(trimmed);
                } else if trimmed.is_empty() {
                    state = State::Body;
                } else if let Some((n, v)) = header_line(line) {
                    state = State::Headers;
                    headers.push((n, v));
                } else if let Some(c) = comment_text(line) {
                    state = State::Headers;
                    directive(c, &mut name, &mut settings);
                } else {
                    // Lenient: a body without the separating blank line.
                    state = State::Body;
                    continue;
                }
            }
            State::Body => {
                if in_handler {
                    if trimmed.contains("%}") {
                        in_handler = false;
                    }
                } else if trimmed.starts_with("> {%") {
                    in_handler = !trimmed.contains("%}");
                } else if trimmed.starts_with("> ") || trimmed.starts_with(">>") || trimmed.starts_with("<> ") {
                    // Response handler script / output redirection / response reference: ignored.
                } else {
                    body.push(line);
                }
            }
        }
        i += 1;
    }
    if method.is_empty() {
        return;
    }
    while body.first().is_some_and(|l| l.trim().is_empty()) {
        body.remove(0);
    }
    while body.last().is_some_and(|l| l.trim().is_empty()) {
        body.pop();
    }
    file.requests.push(HttpRequest {
        name,
        method,
        url,
        http_version: version,
        headers,
        body: (!body.is_empty()).then(|| body.join("\n")),
        settings,
        lines: range,
        request_line,
    });
}

fn directive(comment: &str, name: &mut Option<String>, settings: &mut RequestSettings) {
    let Some(d) = comment.strip_prefix('@') else { return };
    let (key, value) = match d.split_once(|c: char| c.is_whitespace() || c == '=') {
        Some((k, v)) => (k, v.trim().trim_start_matches('=').trim()),
        None => (d, ""),
    };
    match key {
        "name" if !value.is_empty() => *name = Some(value.to_string()),
        "no-redirect" => settings.no_redirect = true,
        "timeout" => settings.timeout = parse_duration(value),
        "connection-timeout" => settings.connection_timeout = parse_duration(value),
        _ => {}
    }
}
