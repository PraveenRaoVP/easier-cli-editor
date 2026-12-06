//! cURL command line import and export.

use crate::json::pretty_json;
use crate::util::{shell_quote, url_encode};
use crate::{HttpError, ResolvedRequest};

/// Split a shell command line into words: `'single'`, `"double"` (with `\"`, `\\`, `\$`, `` \` ``
/// escapes), `$'ANSI-C'` quoting, backslash escapes and backslash-newline continuations, and
/// `^`-newline continuations from Windows `cmd`. Variables and globbing are not expanded.
pub fn split_shell(cmd: &str) -> Result<Vec<String>, HttpError> {
    let chars: Vec<char> = cmd.chars().collect();
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' => {
                match chars.get(i + 1) {
                    Some('\n') => {}
                    Some('\r') if chars.get(i + 2) == Some(&'\n') => i += 1,
                    Some(&n) => {
                        cur.push(n);
                        has = true;
                    }
                    None => {}
                }
                i += 2;
                continue;
            }
            '^' if matches!(chars.get(i + 1), Some('\n') | Some('\r')) => {
                i += if chars.get(i + 1) == Some(&'\r') { 3 } else { 2 };
                continue;
            }
            '\'' => {
                has = true;
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    cur.push(chars[i]);
                    i += 1;
                }
                if i >= chars.len() {
                    return Err(HttpError::Import("unterminated single quote".into()));
                }
            }
            '$' if chars.get(i + 1) == Some(&'\'') => {
                has = true;
                i += 2;
                loop {
                    let Some(&c) = chars.get(i) else {
                        return Err(HttpError::Import("unterminated $'...' quote".into()));
                    };
                    if c == '\'' {
                        break;
                    }
                    if c == '\\' {
                        i += 1;
                        let e = chars.get(i).copied().unwrap_or('\\');
                        match e {
                            'n' => cur.push('\n'),
                            't' => cur.push('\t'),
                            'r' => cur.push('\r'),
                            '0' => cur.push('\0'),
                            'e' | 'E' => cur.push('\u{1b}'),
                            'x' | 'u' | 'U' => {
                                let max = match e {
                                    'x' => 2,
                                    'u' => 4,
                                    _ => 8,
                                };
                                let mut hex = String::new();
                                while hex.len() < max && chars.get(i + 1).is_some_and(|c| c.is_ascii_hexdigit()) {
                                    i += 1;
                                    hex.push(chars[i]);
                                }
                                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                                    Some(ch) => cur.push(ch),
                                    None => {
                                        cur.push('\\');
                                        cur.push(e);
                                    }
                                }
                            }
                            other => cur.push(other),
                        }
                    } else {
                        cur.push(c);
                    }
                    i += 1;
                }
            }
            '"' => {
                has = true;
                i += 1;
                loop {
                    let Some(&c) = chars.get(i) else {
                        return Err(HttpError::Import("unterminated double quote".into()));
                    };
                    if c == '"' {
                        break;
                    }
                    if c == '\\' && matches!(chars.get(i + 1), Some('"' | '\\' | '$' | '`' | '\n')) {
                        if chars[i + 1] != '\n' {
                            cur.push(chars[i + 1]);
                        }
                        i += 2;
                        continue;
                    }
                    cur.push(c);
                    i += 1;
                }
            }
            c if c.is_whitespace() => {
                if has {
                    words.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
        i += 1;
    }
    if has {
        words.push(cur);
    }
    Ok(words)
}

/// A request reconstructed from a cURL command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CurlImport {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// Body text; a `< path` line for `-d @file`.
    pub body: Option<String>,
    /// Options that were ignored or only partly translated.
    pub notes: Vec<String>,
    /// `-m/--max-time` seconds.
    pub timeout: Option<String>,
}

impl CurlImport {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Render as a `.http` request block (without a `###` separator).
    pub fn to_http(&self) -> String {
        let mut s = String::new();
        for n in &self.notes {
            s.push_str(&format!("# note: {n}\n"));
        }
        if let Some(t) = &self.timeout {
            s.push_str(&format!("# @timeout {t}\n"));
        }
        s.push_str(&format!("{} {}\n", self.method, self.url));
        for (k, v) in &self.headers {
            s.push_str(&format!("{k}: {v}\n"));
        }
        if let Some(b) = &self.body {
            let is_json = self.header("content-type").is_some_and(|c| c.contains("json"));
            let body = if is_json { pretty_json(b).unwrap_or_else(|| b.clone()) } else { b.clone() };
            s.push('\n');
            s.push_str(&body);
            s.push('\n');
        }
        s
    }
}

/// Convert a `curl ...` command line into `.http` text.
pub fn curl_to_http(cmd: &str) -> Result<String, HttpError> {
    Ok(parse_curl(cmd)?.to_http())
}

const BOUNDARY: &str = "WebAppBoundary";

/// Parse a `curl` command line.
///
/// Supported: `-X/--request`, `-H/--header`, `-d/--data/--data-ascii/--data-raw/--data-binary/
/// --data-urlencode` (repeated values joined with `&`; `@file` becomes a `< file` body),
/// `--json`, `-u/--user` (Basic auth header), `-b/--cookie`, `-A/--user-agent`, `-e/--referer`,
/// `-F/--form` and `--form-string` (multipart), `-G/--get`, `-I/--head`, `--url`, `-m/--max-time`,
/// `-L`, and short-flag clusters (`-sSL`). TLS, output and proxy options are ignored with a note.
pub fn parse_curl(cmd: &str) -> Result<CurlImport, HttpError> {
    let words = split_shell(cmd.trim())?;
    let mut it = words.into_iter().peekable();
    if it.peek().is_some_and(|w| w == "curl" || w.ends_with("/curl") || w == "curl.exe") {
        it.next();
    }
    let mut out = CurlImport::default();
    let mut method: Option<String> = None;
    let mut data: Vec<String> = Vec::new();
    let mut data_file: Option<String> = None;
    let mut forms: Vec<(String, String, bool)> = Vec::new(); // name, value, value-is-literal
    let mut json = false;
    let mut get = false;
    let mut head = false;
    let mut url: Option<String> = None;

    // Options that take a value we ignore.
    const IGNORED_WITH_VALUE: [&str; 20] = [
        "-o",
        "--output",
        "-w",
        "--write-out",
        "--connect-timeout",
        "--max-redirs",
        "--retry",
        "-c",
        "--cookie-jar",
        "--cacert",
        "--capath",
        "-E",
        "--cert",
        "--key",
        "-x",
        "--proxy",
        "--resolve",
        "-T",
        "--upload-file",
        "--limit-rate",
    ];

    while let Some(word) = it.next() {
        // Split `--opt=value` and attached short values like `-XPOST`.
        let (flag, inline): (String, Option<String>) = if word.starts_with("--") {
            match word.split_once('=') {
                Some((f, v)) => (f.to_string(), Some(v.to_string())),
                None => (word.clone(), None),
            }
        } else if word.starts_with('-') && word.len() > 2 {
            let f = &word[..2];
            if "XHdubAeFmoxwcET".contains(&f[1..]) && !word[1..].chars().all(|c| "sSLkvigGIfN".contains(c)) {
                (f.to_string(), Some(word[2..].to_string()))
            } else {
                // Cluster of boolean flags such as `-sSL`.
                for c in word[1..].chars() {
                    apply_bool(c, &mut get, &mut head, &mut out.notes);
                }
                continue;
            }
        } else {
            (word.clone(), None)
        };
        let mut value = |name: &str| -> Result<String, HttpError> {
            match inline.clone() {
                Some(v) => Ok(v),
                None => it.next().ok_or_else(|| HttpError::Import(format!("{name} needs a value"))),
            }
        };
        match flag.as_str() {
            "-X" | "--request" => method = Some(value(&flag)?.to_ascii_uppercase()),
            "-H" | "--header" => {
                let h = value(&flag)?;
                if let Some((k, v)) = h.split_once(':') {
                    let v = v.trim();
                    if !v.is_empty() {
                        out.headers.push((k.trim().to_string(), v.to_string()));
                    }
                } else if let Some(k) = h.strip_suffix(';') {
                    out.headers.push((k.trim().to_string(), String::new()));
                }
            }
            "-d" | "--data" | "--data-ascii" | "--data-binary" => {
                let v = value(&flag)?;
                match v.strip_prefix('@') {
                    Some(path) if path != "-" => data_file = Some(path.to_string()),
                    Some(_) => out.notes.push("data from stdin (@-) is not supported".into()),
                    None => {
                        data.push(if flag == "--data-binary" { v } else { v.replace(['\r', '\n'], "") });
                    }
                }
            }
            "--data-raw" => data.push(value(&flag)?),
            "--data-urlencode" => {
                let v = value(&flag)?;
                data.push(match v.split_once('=') {
                    Some(("", val)) => url_encode(val),
                    Some((name, val)) => format!("{name}={}", url_encode(val)),
                    None if v.contains('@') => {
                        out.notes.push(format!("--data-urlencode {v}: file contents are not inlined"));
                        v
                    }
                    None => url_encode(&v),
                });
            }
            "--json" => {
                json = true;
                let v = value(&flag)?;
                match v.strip_prefix('@') {
                    Some(path) => data_file = Some(path.to_string()),
                    None => data.push(v),
                }
            }
            "-u" | "--user" => {
                let v = value(&flag)?;
                let creds = if v.contains(':') { v } else { format!("{v}:") };
                // Written readable; the resolver base64-encodes `Basic user:pass` when sending.
                out.headers.push(("Authorization".into(), format!("Basic {creds}")));
            }
            "--oauth2-bearer" => out.headers.push(("Authorization".into(), format!("Bearer {}", value(&flag)?))),
            "-b" | "--cookie" => {
                let v = value(&flag)?;
                if v.contains('=') {
                    out.headers.push(("Cookie".into(), v));
                } else {
                    out.notes.push(format!("cookie file `{v}` is not read"));
                }
            }
            "-A" | "--user-agent" => out.headers.push(("User-Agent".into(), value(&flag)?)),
            "-e" | "--referer" => out.headers.push(("Referer".into(), value(&flag)?)),
            "-F" | "--form" | "--form-string" => {
                let v = value(&flag)?;
                let (name, val) = v.split_once('=').unwrap_or((v.as_str(), ""));
                forms.push((name.to_string(), val.to_string(), flag == "--form-string"));
            }
            "-G" | "--get" => get = true,
            "-I" | "--head" => head = true,
            "--url" => url = Some(value(&flag)?),
            "-m" | "--max-time" => out.timeout = Some(value(&flag)?),
            "-k" | "--insecure" => out.notes.push("-k/--insecure ignored: TLS certificates are always verified".into()),
            "-L" | "--location" | "--compressed" | "-s" | "--silent" | "-S" | "--show-error" | "-v" | "--verbose"
            | "-i" | "--include" | "-f" | "--fail" | "-N" | "--no-buffer" | "--http1.1" | "--http2" | "-g"
            | "--globoff" | "--location-trusted" | "--fail-with-body" | "-#" | "--progress-bar" => {}
            f if IGNORED_WITH_VALUE.contains(&f) => {
                let v = value(f)?;
                if matches!(f, "-x" | "--proxy" | "-E" | "--cert" | "--key" | "--cacert" | "-T" | "--upload-file") {
                    out.notes.push(format!("{f} {v} ignored"));
                }
            }
            f if f.starts_with('-') && f.len() > 1 => out.notes.push(format!("unsupported option {f} ignored")),
            _ => {
                if url.is_none() {
                    url = Some(word);
                } else {
                    out.notes.push(format!("extra argument `{word}` ignored"));
                }
            }
        }
    }

    let mut url = url.ok_or_else(|| HttpError::Import("no URL in curl command".into()))?;
    if !url.contains("://") {
        url = format!("http://{url}");
    }
    let has_data = !data.is_empty() || data_file.is_some();
    if get && !data.is_empty() {
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&data.join("&"));
        data.clear();
    }

    if !forms.is_empty() {
        let mut body = String::new();
        for (name, val, literal) in &forms {
            body.push_str(&format!("--{BOUNDARY}\n"));
            match val.strip_prefix('@').or_else(|| val.strip_prefix('<')).filter(|_| !literal) {
                Some(spec) => {
                    let mut parts = spec.split(';');
                    let path = parts.next().unwrap_or_default();
                    let ty = parts.find_map(|p| p.trim().strip_prefix("type="));
                    let file_name = path.rsplit('/').next().unwrap_or(path);
                    if val.starts_with('@') {
                        body.push_str(&format!(
                            "Content-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\n"
                        ));
                    } else {
                        body.push_str(&format!("Content-Disposition: form-data; name=\"{name}\"\n"));
                    }
                    if let Some(ty) = ty {
                        body.push_str(&format!("Content-Type: {ty}\n"));
                    }
                    body.push_str(&format!("\n< {path}\n"));
                }
                None => {
                    body.push_str(&format!("Content-Disposition: form-data; name=\"{name}\"\n\n{val}\n"));
                }
            }
        }
        body.push_str(&format!("--{BOUNDARY}--"));
        out.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
        out.headers.push(("Content-Type".into(), format!("multipart/form-data; boundary={BOUNDARY}")));
        out.body = Some(body);
    } else if let Some(path) = data_file {
        out.body = Some(format!("< {path}"));
    } else if !data.is_empty() {
        out.body = Some(data.join("&"));
    }

    if json {
        if out.header("content-type").is_none() {
            out.headers.push(("Content-Type".into(), "application/json".into()));
        }
        if out.header("accept").is_none() {
            out.headers.push(("Accept".into(), "application/json".into()));
        }
    } else if out.body.is_some() && forms.is_empty() && out.header("content-type").is_none() {
        out.headers.push(("Content-Type".into(), "application/x-www-form-urlencoded".into()));
    }

    out.method = match method {
        Some(m) => m,
        None if head => "HEAD".into(),
        None if get => "GET".into(),
        None if has_data || !forms.is_empty() => "POST".into(),
        None => "GET".into(),
    };
    out.url = url;
    Ok(out)
}

fn apply_bool(c: char, get: &mut bool, head: &mut bool, notes: &mut Vec<String>) {
    match c {
        'G' => *get = true,
        'I' => *head = true,
        'k' => notes.push("-k/--insecure ignored: TLS certificates are always verified".into()),
        _ => {}
    }
}

/// Render a resolved request as a POSIX-shell `curl` command (multi-line with `\` continuations).
/// Non-UTF-8 bodies are written lossily.
pub fn to_curl(req: &ResolvedRequest) -> String {
    let mut parts: Vec<String> = vec!["curl".into()];
    match req.method.as_str() {
        "GET" if req.body.is_empty() => {}
        "HEAD" => parts.push("-I".into()),
        m => parts.push(format!("-X {}", shell_quote(m))),
    }
    parts.push(shell_quote(&req.url));
    if !req.no_redirect {
        parts.push("-L".into());
    }
    if let Some(t) = req.timeout {
        parts.push(format!("--max-time {}", t.as_secs_f64()));
    }
    for (k, v) in &req.headers {
        parts.push(format!("-H {}", shell_quote(&format!("{k}: {v}"))));
    }
    if !req.body.is_empty() {
        parts.push(format!("--data-raw {}", shell_quote(&String::from_utf8_lossy(&req.body))));
    }
    parts.join(" \\\n  ")
}
