//! `.env` file parser (compatible with the common subset of docker compose and dotenv).
//!
//! Rules, in order:
//!
//! * The file is split into lines (`\n` or `\r\n`). Blank lines and lines whose first
//!   non-blank character is `#` are ignored.
//! * An optional `export ` prefix is stripped.
//! * The key is the text before the first `=`, trimmed. It must match
//!   `[A-Za-z_][A-Za-z0-9_.-]*`; lines with an invalid key or without `=` are skipped.
//! * The value starts after `=` with leading blanks removed:
//!   * `'single quoted'`: taken literally up to the next `'` (may span lines); no escapes and
//!     no expansion.
//!   * `"double quoted"`: up to the next unescaped `"` (may span lines). Escapes `\n`, `\r`,
//!     `\t`, `\\`, `\"`, `\'` and `\$` are decoded; any other `\x` is kept as is. Variables are
//!     expanded.
//!   * Unquoted: up to the end of the line; a `#` preceded by a blank starts a comment
//!     (`A=b#c` is `b#c`, `A=b #c` is `b`). Trailing blanks are trimmed. Variables are expanded.
//!   * Text after a closing quote is ignored (e.g. a trailing comment).
//! * Expansion: `${VAR}`, `$VAR`, `${VAR:-default}` (default when unset or empty) and
//!   `${VAR-default}` (default when unset). Defaults are themselves expanded. Names are looked up
//!   in the keys defined earlier in the same file, then via the caller's lookup (by default the
//!   process environment); unknown names expand to the empty string. A `$` not followed by a name
//!   or `{` is literal.
//! * A later definition of a key replaces the earlier one (keeping the first position).

use std::path::Path;

use anyhow::Context;

use crate::Result;

/// Parse `.env` text, expanding variables from earlier keys and the process environment.
pub fn parse(src: &str) -> Vec<(String, String)> {
    parse_with(src, &|k| std::env::var(k).ok())
}

/// Parse `.env` text, expanding variables from earlier keys and then `lookup`.
pub fn parse_with(src: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let chars: Vec<char> = src.chars().collect();
    let mut vars: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        // Start of a line: skip leading blanks.
        while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        let line_end = |from: usize| chars[from..].iter().position(|&c| c == '\n').map_or(chars.len(), |p| from + p);
        if i >= chars.len() {
            break;
        }
        if chars[i] == '\n' || chars[i] == '\r' || chars[i] == '#' {
            i = line_end(i) + 1;
            continue;
        }
        let end = line_end(i);
        let line: String = chars[i..end].iter().collect();
        let Some(eq) = line.find('=') else {
            i = end + 1;
            continue;
        };
        let mut key = line[..eq].trim();
        if let Some(rest) = key.strip_prefix("export ").or_else(|| key.strip_prefix("export\t")) {
            key = rest.trim();
        }
        if !valid_key(key) {
            i = end + 1;
            continue;
        }
        let key = key.to_string();
        // Value: position just after '=' in char units.
        let val_start = i + line[..eq].chars().count() + 1;
        let mut j = val_start;
        while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
            j += 1;
        }
        let lookup_all = |name: &str| -> Option<String> {
            vars.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone()).or_else(|| lookup(name))
        };
        let value;
        match chars.get(j) {
            Some('\'') => {
                let start = j + 1;
                let close = chars[start..].iter().position(|&c| c == '\'').map(|p| start + p);
                match close {
                    Some(c) => {
                        value = chars[start..c].iter().collect();
                        i = line_end(c) + 1;
                    }
                    None => {
                        // Unterminated: take the rest of the line literally.
                        value = chars[start..end].iter().collect::<String>().trim_end().to_string();
                        i = end + 1;
                    }
                }
            }
            Some('"') => {
                let mut k = j + 1;
                let mut raw = String::new();
                let mut closed = false;
                while k < chars.len() {
                    match chars[k] {
                        '\\' if k + 1 < chars.len() => {
                            let n = chars[k + 1];
                            match n {
                                'n' => raw.push('\n'),
                                'r' => raw.push('\r'),
                                't' => raw.push('\t'),
                                '\\' => raw.push('\\'),
                                '"' => raw.push('"'),
                                '\'' => raw.push('\''),
                                // Marker so expansion leaves it as a literal '$'.
                                '$' => raw.push('\u{0}'),
                                other => {
                                    raw.push('\\');
                                    raw.push(other);
                                }
                            }
                            k += 2;
                        }
                        '"' => {
                            closed = true;
                            break;
                        }
                        c => {
                            raw.push(c);
                            k += 1;
                        }
                    }
                }
                if closed {
                    value = expand(&raw, &lookup_all).replace('\u{0}', "$");
                    i = line_end(k) + 1;
                } else {
                    let rest: String = chars[j + 1..end].iter().collect();
                    value = expand(rest.trim_end(), &lookup_all);
                    i = end + 1;
                }
            }
            _ => {
                let rest: String = chars[j.min(end)..end].iter().collect();
                let mut cut = rest.len();
                let mut prev_blank = true;
                for (idx, c) in rest.char_indices() {
                    if c == '#' && prev_blank && idx > 0 {
                        cut = idx;
                        break;
                    }
                    prev_blank = c == ' ' || c == '\t';
                }
                // A value that is only a comment (`A= #x`) is empty.
                let v = if rest.starts_with('#') && j > val_start { "" } else { &rest[..cut] };
                value = expand(v.trim_end().trim_end_matches('\r').trim_end(), &lookup_all);
                i = end + 1;
            }
        }
        match vars.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => vars.push((key, value)),
        }
    }
    vars
}

/// Read and parse a `.env` file; `base` (earlier sources) is consulted for expansion before the
/// process environment.
pub fn load(path: &Path, base: &[(String, String)]) -> Result<Vec<(String, String)>> {
    let src = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let lookup =
        |k: &str| base.iter().rev().find(|(bk, _)| bk == k).map(|(_, v)| v.clone()).or_else(|| std::env::var(k).ok());
    Ok(parse_with(&src, &lookup))
}

fn valid_key(k: &str) -> bool {
    let mut cs = k.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Expand `${VAR}`, `${VAR:-d}`, `${VAR-d}` and `$VAR` in `s`.
pub fn expand(s: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if chars.get(i + 1) == Some(&'{') {
            // Find the matching '}' (defaults may contain nested ${...}).
            let mut depth = 0;
            let mut close = None;
            for (k, &c) in chars.iter().enumerate().skip(i + 1) {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(k);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(close) = close else {
                out.extend(&chars[i..]);
                break;
            };
            let inner: String = chars[i + 2..close].iter().collect();
            let name_len = inner.find(|c: char| !is_name_char(c)).unwrap_or(inner.len());
            let (name, op) = inner.split_at(name_len);
            let val = lookup(name);
            let rendered = if let Some(d) = op.strip_prefix(":-") {
                match val {
                    Some(v) if !v.is_empty() => v,
                    _ => expand(d, lookup),
                }
            } else if let Some(d) = op.strip_prefix('-') {
                val.unwrap_or_else(|| expand(d, lookup))
            } else {
                val.unwrap_or_default()
            };
            out.push_str(&rendered);
            i = close + 1;
        } else if chars.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == '_') {
            let start = i + 1;
            let mut k = start;
            while k < chars.len() && is_name_char(chars[k]) {
                k += 1;
            }
            let name: String = chars[start..k].iter().collect();
            out.push_str(&lookup(&name).unwrap_or_default());
            i = k;
        } else {
            out.push('$');
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(src: &str) -> Vec<(String, String)> {
        parse_with(src, &|k| match k {
            "HOME" => Some("/home/u".into()),
            "EMPTY" => Some(String::new()),
            _ => None,
        })
    }

    fn get<'a>(vars: &'a [(String, String)], k: &str) -> Option<&'a str> {
        vars.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str())
    }

    #[test]
    fn basics() {
        let v = p("# comment\n\nA=1\n  B = two words  \nexport C=3\r\nD=\nE\n1BAD=x\nF.G-H=ok\n");
        assert_eq!(get(&v, "A"), Some("1"));
        assert_eq!(get(&v, "B"), Some("two words"));
        assert_eq!(get(&v, "C"), Some("3"));
        assert_eq!(get(&v, "D"), Some(""));
        assert_eq!(get(&v, "E"), None);
        assert_eq!(get(&v, "1BAD"), None);
        assert_eq!(get(&v, "F.G-H"), Some("ok"));
        assert_eq!(v.len(), 5);
    }

    #[test]
    fn comments() {
        let v = p("A=b#c\nB=b #c\nC= # only comment\nD=\"x # y\" # z\nE='p#q' #r\n");
        assert_eq!(get(&v, "A"), Some("b#c"));
        assert_eq!(get(&v, "B"), Some("b"));
        assert_eq!(get(&v, "C"), Some(""));
        assert_eq!(get(&v, "D"), Some("x # y"));
        assert_eq!(get(&v, "E"), Some("p#q"));
    }

    #[test]
    fn quotes_and_escapes() {
        let v = p(concat!(
            "S='lit $HOME \\n'\n",
            "D=\"tab\\tnl\\nq\\\"bs\\\\ \\$HOME $HOME \\x\"\n",
            "M=\"line1\nline2\"\n",
            "N='multi\nline'\n",
            "AFTER=ok\n",
            "U=\"unterminated $HOME\n",
            "V=next\n",
        ));
        assert_eq!(get(&v, "S"), Some("lit $HOME \\n"));
        assert_eq!(get(&v, "D"), Some("tab\tnl\nq\"bs\\ $HOME /home/u \\x"));
        assert_eq!(get(&v, "M"), Some("line1\nline2"));
        assert_eq!(get(&v, "N"), Some("multi\nline"));
        assert_eq!(get(&v, "AFTER"), Some("ok"));
        assert_eq!(get(&v, "U"), Some("unterminated /home/u"));
        assert_eq!(get(&v, "V"), Some("next"));
    }

    #[test]
    fn expansion() {
        let v = p(concat!(
            "BASE=/srv\n",
            "A=${BASE}/app\n",
            "B=$BASE/b$\n",
            "C=${MISSING:-fallback}\n",
            "D=${EMPTY:-def}\n",
            "E=${EMPTY-def}\n",
            "F=${MISSING-${BASE}/x}\n",
            "G=$MISSING.end\n",
            "H=${HOME}\n",
            "BASE=/override\n",
            "I=$BASE\n",
            "J=100$ cost\n",
        ));
        assert_eq!(get(&v, "A"), Some("/srv/app"));
        assert_eq!(get(&v, "B"), Some("/srv/b$"));
        assert_eq!(get(&v, "C"), Some("fallback"));
        assert_eq!(get(&v, "D"), Some("def"));
        assert_eq!(get(&v, "E"), Some(""));
        assert_eq!(get(&v, "F"), Some("/srv/x"));
        assert_eq!(get(&v, "G"), Some(".end"));
        assert_eq!(get(&v, "H"), Some("/home/u"));
        // Redefinition keeps position, updates value, affects later references.
        assert_eq!(v[0], ("BASE".into(), "/override".into()));
        assert_eq!(get(&v, "I"), Some("/override"));
        assert_eq!(get(&v, "J"), Some("100$ cost"));
    }

    #[test]
    fn earlier_keys_shadow_lookup() {
        let v = p("HOME=/mine\nX=$HOME\n");
        assert_eq!(get(&v, "X"), Some("/mine"));
    }
}
