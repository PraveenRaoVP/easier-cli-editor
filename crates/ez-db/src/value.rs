//! Cell values and query results.

use std::time::Duration;

/// A single cell of a result grid.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    /// Text, and any type without a dedicated variant (numeric, dates, uuids, ...)
    /// rendered in the database's text form.
    Text(String),
    Bytes(Vec<u8>),
    Json(serde_json::Value),
}

/// Default display width used by [`Value::display`].
pub const DISPLAY_MAX_CHARS: usize = 120;

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Single-line text for a grid cell, at most [`DISPLAY_MAX_CHARS`] chars.
    pub fn display(&self) -> String {
        self.display_max(DISPLAY_MAX_CHARS)
    }

    /// Single-line text for a grid cell, truncated to `max` chars with `…`.
    /// Newlines and tabs are shown as `↵` and spaces; binary values as a hex preview.
    pub fn display_max(&self, max: usize) -> String {
        let s = match self {
            Value::Null => return "NULL".into(),
            Value::Bool(b) => return b.to_string(),
            Value::Int(i) => return i.to_string(),
            Value::Float(f) => return f.to_string(),
            Value::Text(s) => s.clone(),
            Value::Json(j) => j.to_string(),
            Value::Bytes(b) => {
                let shown = b.len().min(max.saturating_sub(16) / 2).min(32);
                let mut s = String::from("0x");
                for byte in &b[..shown] {
                    s.push_str(&format!("{byte:02x}"));
                }
                if shown < b.len() {
                    s.push_str(&format!("… ({})", human_bytes(b.len())));
                }
                return s;
            }
        };
        let mut out = String::with_capacity(s.len().min(max * 4));
        let truncate = s.chars().nth(max).is_some();
        for (n, c) in s.chars().enumerate() {
            if truncate && n + 1 >= max {
                out.push('…');
                break;
            }
            match c {
                '\n' => out.push('↵'),
                '\r' => {}
                '\t' => out.push(' '),
                c if c.is_control() => out.push('?'),
                c => out.push(c),
            }
        }
        out
    }

    /// Full text form (no truncation), used by exports. `None` for NULL.
    pub fn to_text(&self) -> Option<String> {
        Some(match self {
            Value::Null => return None,
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Float(f) => f.to_string(),
            Value::Text(s) => s.clone(),
            Value::Json(j) => j.to_string(),
            Value::Bytes(b) => format!("\\x{}", hex(b)),
        })
    }

    /// Conversion to JSON for exports. Bytes become a `\x..` hex string.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => (*b).into(),
            Value::Int(i) => (*i).into(),
            Value::Float(f) => {
                serde_json::Number::from_f64(*f).map(serde_json::Value::Number).unwrap_or_else(|| f.to_string().into())
            }
            Value::Text(s) => s.clone().into(),
            Value::Json(j) => j.clone(),
            Value::Bytes(b) => format!("\\x{}", hex(b)).into(),
        }
    }

    /// True for values a grid usually right-aligns.
    pub fn is_numeric(&self) -> bool {
        matches!(self, Value::Int(_) | Value::Float(_))
    }
}

pub(crate) fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for byte in b {
        s.push_str(&format!("{byte:02x}"));
    }
    s
}

fn human_bytes(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
    }
}

/// The outcome of one statement.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueryResult {
    /// Column names; empty for statements that return no rows.
    pub columns: Vec<String>,
    /// Database type name per column (best effort, may be empty strings).
    pub column_types: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// More rows were available than were fetched (limit reached or the sink stopped).
    pub truncated: bool,
    /// Rows affected for INSERT/UPDATE/DELETE and similar.
    pub affected: Option<u64>,
    pub elapsed: Duration,
}

impl QueryResult {
    /// A short status line: "3 rows", "500+ rows", "2 rows affected".
    pub fn summary(&self) -> String {
        let ms = self.elapsed.as_secs_f64() * 1000.0;
        if self.columns.is_empty() {
            match self.affected {
                Some(n) => format!("{n} row{} affected ({ms:.0} ms)", if n == 1 { "" } else { "s" }),
                None => format!("OK ({ms:.0} ms)"),
            }
        } else {
            let n = self.rows.len();
            format!(
                "{n}{} row{} ({ms:.0} ms)",
                if self.truncated { "+" } else { "" },
                if n == 1 && !self.truncated { "" } else { "s" }
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_truncates_and_flattens() {
        assert_eq!(Value::Text("a\nb\tc".into()).display(), "a↵b c");
        assert_eq!(Value::Text("abcdef".into()).display_max(4), "abc…");
        assert_eq!(Value::Text("abcd".into()).display_max(4), "abcd");
        assert_eq!(Value::Null.display(), "NULL");
        let b = Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(b.display(), "0xdeadbeef");
        let big = Value::Bytes(vec![0; 4096]);
        assert!(big.display().ends_with("… (4.0 KiB)"), "{}", big.display());
    }

    #[test]
    fn summary_text() {
        let mut r = QueryResult { columns: vec!["a".into()], rows: vec![vec![Value::Int(1)]], ..Default::default() };
        assert!(r.summary().starts_with("1 row "));
        r.truncated = true;
        assert!(r.summary().starts_with("1+ rows"));
        let w = QueryResult { affected: Some(2), ..Default::default() };
        assert!(w.summary().starts_with("2 rows affected"));
    }
}
