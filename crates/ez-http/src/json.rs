//! JSON helpers: order-preserving pretty printing and a small JSONPath subset.

use serde_json::Value;

/// Pretty-print JSON text with two-space indentation, preserving key order and number
/// spelling exactly. Returns `None` if `text` is not valid JSON.
pub fn pretty_json(text: &str) -> Option<String> {
    serde_json::from_str::<Value>(text).ok()?;
    Some(reindent(text.trim()))
}

fn reindent(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut indent = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let newline = |out: &mut String, indent: usize| {
        out.push('\n');
        for _ in 0..indent {
            out.push_str("  ");
        }
    };
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '{' | '[' => {
                // Empty container stays on one line.
                let close = if c == '{' { '}' } else { ']' };
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if j < chars.len() && chars[j] == close {
                    out.push(c);
                    out.push(close);
                    i = j + 1;
                    continue;
                }
                out.push(c);
                indent += 1;
                newline(&mut out, indent);
            }
            '}' | ']' => {
                indent = indent.saturating_sub(1);
                newline(&mut out, indent);
                out.push(c);
            }
            ',' => {
                out.push(c);
                newline(&mut out, indent);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
        i += 1;
    }
    out
}

/// Evaluate a JSONPath subset against `value`: `$`, `$.a.b`, `$.a[0].c`, `$['a b']`, `$.a[-1]`.
/// `*` alone (VS Code style) means the whole document.
pub fn json_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let path = path.trim();
    if path == "*" || path == "$" {
        return Some(value);
    }
    let mut rest = path.strip_prefix('$').unwrap_or(path);
    let mut cur = value;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('.') {
            let end = r.find(['.', '[']).unwrap_or(r.len());
            let key = &r[..end];
            if key.is_empty() {
                return None;
            }
            cur = index_key(cur, key)?;
            rest = &r[end..];
        } else if let Some(r) = rest.strip_prefix('[') {
            let end = r.find(']')?;
            let inner = r[..end].trim();
            if let Some(q) = inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
                cur = cur.get(q)?;
            } else if let Some(q) = inner.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                cur = cur.get(q)?;
            } else {
                let n: i64 = inner.parse().ok()?;
                let arr = cur.as_array()?;
                let idx = if n < 0 { arr.len().checked_sub(n.unsigned_abs() as usize)? } else { n as usize };
                cur = arr.get(idx)?;
            }
            rest = &r[end + 1..];
        } else {
            // A path without a leading `$.` such as `data.id`.
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            cur = index_key(cur, &rest[..end])?;
            rest = &rest[end..];
        }
    }
    Some(cur)
}

fn index_key<'a>(cur: &'a Value, key: &str) -> Option<&'a Value> {
    match cur {
        Value::Object(map) => map.get(key),
        Value::Array(arr) => arr.get(key.parse::<usize>().ok()?),
        _ => None,
    }
}

/// Render a JSON value as a variable substitution: strings unquoted, everything else as JSON.
pub fn value_to_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
