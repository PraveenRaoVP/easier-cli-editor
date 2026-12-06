//! HTTP responses and helpers to display or save them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::json::pretty_json;
use crate::{HttpError, util};

/// A received response. 4xx/5xx statuses are responses, not errors.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// Reason phrase as sent by the server (`OK`, `Not Found`, ...).
    pub reason: String,
    /// `HTTP/1.1`, `HTTP/1.0`, ...
    pub http_version: String,
    /// Headers in the order received; repeated headers appear repeatedly.
    pub headers: Vec<(String, String)>,
    /// Body bytes (already gunzipped if the server compressed it).
    pub body: Vec<u8>,
    /// Time from sending the request until the body was read completely.
    pub elapsed: Duration,
    /// Body size in bytes.
    pub size: usize,
    /// URL after following redirects.
    pub final_url: String,
    /// `Content-Type` header value, if any.
    pub content_type: Option<String>,
}

impl Response {
    /// First header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Media type without parameters, lower-cased (`application/json`).
    pub fn mime(&self) -> Option<String> {
        self.content_type.as_deref().map(|c| c.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
    }

    /// `charset=` parameter of the content type, lower-cased.
    pub fn charset(&self) -> Option<String> {
        let ct = self.content_type.as_deref()?;
        ct.split(';').skip(1).find_map(|p| {
            let (k, v) = p.split_once('=')?;
            k.trim().eq_ignore_ascii_case("charset").then(|| v.trim().trim_matches('"').to_ascii_lowercase())
        })
    }

    /// True for `application/json`, `*/*+json` and friends, or a body that parses as JSON when
    /// no content type was sent.
    pub fn is_json(&self) -> bool {
        match self.mime() {
            Some(m) => m == "application/json" || m.ends_with("+json") || m == "text/json" || m.ends_with("/x-json"),
            None => serde_json::from_slice::<serde_json::Value>(&self.body).is_ok(),
        }
    }

    /// True for `2xx`.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Body decoded as text: honours `charset` (UTF-8, UTF-16LE/BE, ISO-8859-1/Latin-1,
    /// Windows-1252 approximated as Latin-1, US-ASCII); anything else is decoded as lossy UTF-8.
    pub fn body_text(&self) -> String {
        decode(&self.body, self.charset().as_deref())
    }

    /// Body for display: JSON pretty-printed (key order preserved), everything else as text.
    pub fn pretty(&self) -> String {
        let text = self.body_text();
        if (self.is_json() || text.trim_start().starts_with(['{', '[']))
            && let Some(p) = pretty_json(&text)
        {
            return p;
        }
        text
    }

    /// `HTTP/1.1 200 OK` followed by the headers, one per line.
    pub fn head_text(&self) -> String {
        let mut s = format!("{} {} {}\n", self.http_version, self.status, self.reason);
        for (k, v) in &self.headers {
            s.push_str(&format!("{k}: {v}\n"));
        }
        s
    }

    /// Suggested file extension for the body.
    pub fn extension(&self) -> &'static str {
        if self.is_json() {
            return "json";
        }
        match self.mime().as_deref() {
            Some("text/html") => "html",
            Some(m) if m.contains("xml") => "xml",
            Some("text/csv") => "csv",
            Some("application/javascript") | Some("text/javascript") => "js",
            Some("text/css") => "css",
            Some("image/png") => "png",
            Some("image/jpeg") => "jpg",
            Some("image/gif") => "gif",
            Some("image/svg+xml") => "svg",
            Some("application/pdf") => "pdf",
            Some(m) if m.starts_with("text/") => "txt",
            None => "txt",
            _ => "bin",
        }
    }
}

fn decode(bytes: &[u8], charset: Option<&str>) -> String {
    match charset {
        Some("iso-8859-1" | "latin1" | "latin-1" | "iso8859-1" | "windows-1252" | "cp1252" | "us-ascii" | "ascii") => {
            bytes.iter().map(|&b| b as char).collect()
        }
        Some("utf-16le" | "utf-16") if bytes.len().is_multiple_of(2) => {
            let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units).trim_start_matches('\u{feff}').to_string()
        }
        Some("utf-16be") if bytes.len().is_multiple_of(2) => {
            let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units).trim_start_matches('\u{feff}').to_string()
        }
        _ => {
            let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            String::from_utf8_lossy(b).into_owned()
        }
    }
}

/// Save `resp` into `dir` (created if needed; usually [`crate::responses_dir`]) as
/// `<name>-<YYYYMMDD-HHMMSS>.<ext>` (JSON pretty-printed, other bodies raw) plus
/// `<name>-<timestamp>.headers` with the status line and headers. Returns the body file path.
/// `name` is sanitised to `[A-Za-z0-9._-]`; empty means `response`.
pub fn save_response(resp: &Response, name: &str, dir: &Path) -> Result<PathBuf, HttpError> {
    std::fs::create_dir_all(dir).map_err(|e| HttpError::io(dir, e))?;
    let mut clean: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
    if clean.trim_matches('_').is_empty() {
        clean = "response".into();
    }
    let stem = format!("{clean}-{}", util::compact_timestamp(util::now_millis()));
    let mut stem_n = stem.clone();
    let mut n = 1;
    while dir.join(format!("{stem_n}.headers")).exists() {
        n += 1;
        stem_n = format!("{stem}-{n}");
    }
    let body_path = dir.join(format!("{stem_n}.{}", resp.extension()));
    let body: Vec<u8> = if resp.is_json() {
        pretty_json(&resp.body_text()).map(String::into_bytes).unwrap_or_else(|| resp.body.clone())
    } else {
        resp.body.clone()
    };
    std::fs::write(&body_path, body).map_err(|e| HttpError::io(&body_path, e))?;
    let head_path = dir.join(format!("{stem_n}.headers"));
    let head =
        format!("{}\n# {} ms, {} bytes, {}\n", resp.head_text(), resp.elapsed.as_millis(), resp.size, resp.final_url);
    std::fs::write(&head_path, head).map_err(|e| HttpError::io(&head_path, e))?;
    Ok(body_path)
}
