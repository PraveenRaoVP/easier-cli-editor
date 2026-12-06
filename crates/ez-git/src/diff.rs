//! Unified diff parsing and minimal patch construction for hunk/line staging.

use std::path::{Path, PathBuf};

use similar::{Algorithm, DiffOp, capture_diff_slices};

use crate::{DiffLine, FileDiff, Hunk, LineKind};

#[derive(Default)]
struct Pending {
    git_a: Option<String>,
    git_b: Option<String>,
    minus: Option<String>,
    plus: Option<String>,
    minus_null: bool,
    plus_null: bool,
    rename_from: Option<String>,
    rename_to: Option<String>,
    new_file: bool,
    deleted_file: bool,
    binary: bool,
    hunks: Vec<Hunk>,
}

impl Pending {
    fn finish(mut self) -> Option<FileDiff> {
        let new = self.rename_to.or(if self.plus_null { None } else { self.plus }).or(self.git_b);
        let old = self.rename_from.or(if self.minus_null { None } else { self.minus }).or(self.git_a);
        let deleted = self.deleted_file || self.plus_null;
        let created = self.new_file || self.minus_null;
        let path = if deleted { old.clone().or(new.clone()) } else { new.clone().or(old.clone()) }?;
        let old_path = match (&old, &new) {
            (Some(o), Some(n)) if o != n && !deleted && !created => Some(PathBuf::from(o)),
            _ => None,
        };
        for hunk in &mut self.hunks {
            compute_inline_diffs(&mut hunk.lines);
        }
        let added = self.hunks.iter().flat_map(|h| &h.lines).filter(|l| l.kind == LineKind::Added).count();
        let removed = self.hunks.iter().flat_map(|h| &h.lines).filter(|l| l.kind == LineKind::Removed).count();
        Some(FileDiff { path: PathBuf::from(path), old_path, binary: self.binary, hunks: self.hunks, added, removed })
    }
}

/// Parse `git diff`-style unified diff text into per-file diffs.
pub fn parse_unified_diff(text: &str) -> Vec<FileDiff> {
    let mut files = Vec::new();
    let mut cur: Option<Pending> = None;
    let (mut old_rem, mut new_rem) = (0usize, 0usize);
    let (mut old_ln, mut new_ln) = (0usize, 0usize);

    let flush = |cur: &mut Option<Pending>, files: &mut Vec<FileDiff>| {
        if let Some(p) = cur.take()
            && let Some(f) = p.finish()
        {
            files.push(f);
        }
    };

    for line in text.split('\n') {
        if old_rem > 0 || new_rem > 0 {
            let hunk = cur.as_mut().and_then(|p| p.hunks.last_mut());
            if let Some(hunk) = hunk {
                let (kind, body) = match line.as_bytes().first() {
                    Some(b' ') => (Some(LineKind::Context), &line[1..]),
                    Some(b'+') => (Some(LineKind::Added), &line[1..]),
                    Some(b'-') => (Some(LineKind::Removed), &line[1..]),
                    None => (Some(LineKind::Context), ""),
                    Some(b'\\') => {
                        if let Some(l) = hunk.lines.last_mut() {
                            l.no_newline = true;
                        }
                        continue;
                    }
                    _ => (None, ""),
                };
                if let Some(kind) = kind {
                    let (o, n) = match kind {
                        LineKind::Context => {
                            old_rem = old_rem.saturating_sub(1);
                            new_rem = new_rem.saturating_sub(1);
                            old_ln += 1;
                            new_ln += 1;
                            (Some(old_ln - 1), Some(new_ln - 1))
                        }
                        LineKind::Added => {
                            new_rem = new_rem.saturating_sub(1);
                            new_ln += 1;
                            (None, Some(new_ln - 1))
                        }
                        LineKind::Removed => {
                            old_rem = old_rem.saturating_sub(1);
                            old_ln += 1;
                            (Some(old_ln - 1), None)
                        }
                    };
                    hunk.lines.push(DiffLine {
                        kind,
                        text: body.to_string(),
                        old_line: o,
                        new_line: n,
                        no_newline: false,
                        inline: Vec::new(),
                    });
                    continue;
                }
            }
            // Malformed / truncated hunk: fall through to header handling.
            old_rem = 0;
            new_rem = 0;
        }

        let hline = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = hline.strip_prefix("diff --git ") {
            flush(&mut cur, &mut files);
            let (a, b) = parse_git_header(rest);
            cur = Some(Pending { git_a: a, git_b: b, ..Default::default() });
        } else if hline.starts_with("diff --cc ") || hline.starts_with("diff --combined ") {
            flush(&mut cur, &mut files);
            let rest = hline.split_once(' ').map(|x| x.1).unwrap_or("");
            let rest = rest.split_once(' ').map(|x| x.1).unwrap_or("");
            let p = unquote(rest);
            cur = Some(Pending { git_a: Some(p.clone()), git_b: Some(p), ..Default::default() });
        } else if let Some(rest) = hline.strip_prefix("--- ") {
            let p = cur.get_or_insert_with(Pending::default);
            if !p.hunks.is_empty() {
                // A new file in a plain (non-git) unified diff.
                flush(&mut cur, &mut files);
                cur = Some(Pending::default());
            }
            let p = cur.as_mut().expect("pending set above");
            match header_path(rest, "a/") {
                None => p.minus_null = true,
                Some(s) => p.minus = Some(s),
            }
        } else if let Some(rest) = hline.strip_prefix("+++ ") {
            let p = cur.get_or_insert_with(Pending::default);
            match header_path(rest, "b/") {
                None => p.plus_null = true,
                Some(s) => p.plus = Some(s),
            }
        } else if let Some(p) = cur.as_mut() {
            if let Some(rest) = hline.strip_prefix("rename from ").or_else(|| hline.strip_prefix("copy from ")) {
                p.rename_from = Some(unquote(rest));
            } else if let Some(rest) = hline.strip_prefix("rename to ").or_else(|| hline.strip_prefix("copy to ")) {
                p.rename_to = Some(unquote(rest));
            } else if hline.starts_with("new file mode") {
                p.new_file = true;
            } else if hline.starts_with("deleted file mode") {
                p.deleted_file = true;
            } else if (hline.starts_with("Binary files ") && hline.ends_with(" differ")) || hline == "GIT binary patch"
            {
                p.binary = true;
            } else if hline.starts_with("@@ ") {
                if let Some(h) = parse_hunk_header(hline) {
                    old_rem = h.old_count;
                    new_rem = h.new_count;
                    old_ln = h.old_start;
                    new_ln = h.new_start;
                    p.hunks.push(h);
                }
            } else if hline.starts_with('\\')
                && let Some(l) = p.hunks.last_mut().and_then(|h| h.lines.last_mut())
            {
                l.no_newline = true;
            }
        }
    }
    flush(&mut cur, &mut files);
    files
}

fn parse_hunk_header(line: &str) -> Option<Hunk> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |s: &str| -> Option<(usize, usize)> {
        match s.split_once(',') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (old_start, old_count) = range(old)?;
    let (new_start, new_count) = range(new)?;
    Some(Hunk { header: line.to_string(), old_start, old_count, new_start, new_count, lines: Vec::new() })
}

/// Path from a `---`/`+++` line. None for /dev/null.
fn header_path(rest: &str, prefix: &str) -> Option<String> {
    let raw = if rest.starts_with('"') {
        unquote(rest)
    } else {
        // git appends a TAB when the name contains a space; other tools add a timestamp after a TAB.
        rest.split('\t').next().unwrap_or(rest).to_string()
    };
    if raw == "/dev/null" {
        return None;
    }
    Some(raw.strip_prefix(prefix).map(str::to_string).unwrap_or(raw))
}

/// Split the `diff --git a/X b/Y` header into (X, Y).
fn parse_git_header(rest: &str) -> (Option<String>, Option<String>) {
    let strip = |s: String, p: &str| s.strip_prefix(p).map(str::to_string).unwrap_or(s);
    if rest.starts_with('"') {
        let (a, tail) = unquote_prefix(rest);
        let tail = tail.trim_start();
        let b = if tail.starts_with('"') { unquote_prefix(tail).0 } else { tail.to_string() };
        return (Some(strip(a, "a/")), Some(strip(b, "b/")));
    }
    // Unquoted: prefer the symmetric split (same name on both sides), which handles spaces.
    if rest.len() % 2 == 1 {
        let mid = rest.len() / 2;
        if rest.is_char_boundary(mid) && rest.as_bytes()[mid] == b' ' {
            let (a, b) = (&rest[..mid], &rest[mid + 1..]);
            if let (Some(x), Some(y)) = (a.strip_prefix("a/"), b.strip_prefix("b/"))
                && x == y
            {
                return (Some(x.to_string()), Some(y.to_string()));
            }
        }
    }
    if let Some(i) = rest.find(" \"b/") {
        let a = rest[..i].to_string();
        let b = unquote(&rest[i + 1..]);
        return (Some(strip(a, "a/")), Some(strip(b, "b/")));
    }
    if let Some(i) = rest.find(" b/") {
        return (Some(strip(rest[..i].to_string(), "a/")), Some(strip(rest[i + 1..].to_string(), "b/")));
    }
    (None, None)
}

/// Unquote a C-style quoted git path; unquoted input is returned as is.
pub(crate) fn unquote(s: &str) -> String {
    if s.starts_with('"') { unquote_prefix(s).0 } else { s.to_string() }
}

/// Parse a leading quoted string, returning (value, remaining input).
fn unquote_prefix(s: &str) -> (String, &str) {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return (String::from_utf8_lossy(&out).into_owned(), &s[i + 1..]),
            b'\\' if i + 1 < bytes.len() => {
                i += 1;
                match bytes[i] {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'a' => out.push(7),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'v' => out.push(11),
                    b'0'..=b'7' => {
                        let mut v: u32 = 0;
                        let mut n = 0;
                        while n < 3 && i < bytes.len() && (b'0'..=b'7').contains(&bytes[i]) {
                            v = v * 8 + u32::from(bytes[i] - b'0');
                            i += 1;
                            n += 1;
                        }
                        out.push(v as u8);
                        continue;
                    }
                    c => out.push(c),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    (String::from_utf8_lossy(&out).into_owned(), "")
}

/// Quote a path for a patch header if git would.
pub(crate) fn quote_path(p: &str) -> String {
    if !p.chars().any(|c| c == '"' || c == '\\' || c.is_control()) {
        return p.to_string();
    }
    let mut s = String::from("\"");
    for c in p.chars() {
        match c {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            '\n' => s.push_str("\\n"),
            '\t' => s.push_str("\\t"),
            '\r' => s.push_str("\\r"),
            c if c.is_control() => s.push_str(&format!("\\{:03o}", c as u32)),
            c => s.push(c),
        }
    }
    s.push('"');
    s
}

/// How a hunk patch will be applied.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PatchDir {
    /// Applied forwards (stage from an unstaged diff).
    Forward,
    /// Applied with `-R` (unstage from a staged diff, discard from an unstaged diff).
    Reverse,
}

/// Build a one-hunk patch. `selection` lists indices into `hunk.lines` to keep as changes;
/// None keeps all. Returns None if nothing would change.
pub(crate) fn build_patch(
    path: &Path,
    hunk: &Hunk,
    selection: Option<&[usize]>,
    dir: PatchDir,
    new_file_mode: Option<&str>,
) -> Option<String> {
    let selected = |i: usize| selection.is_none_or(|s| s.contains(&i));
    let mut body = String::new();
    let (mut old_count, mut new_count, mut changes) = (0usize, 0usize, 0usize);
    for (i, l) in hunk.lines.iter().enumerate() {
        let prefix = match (l.kind, selected(i), dir) {
            (LineKind::Context, _, _) => ' ',
            (LineKind::Added, true, _) => '+',
            (LineKind::Removed, true, _) => '-',
            (LineKind::Added, false, PatchDir::Forward) => continue,
            (LineKind::Removed, false, PatchDir::Reverse) => continue,
            (LineKind::Added, false, PatchDir::Reverse) => ' ',
            (LineKind::Removed, false, PatchDir::Forward) => ' ',
        };
        match prefix {
            ' ' => {
                old_count += 1;
                new_count += 1;
            }
            '+' => {
                new_count += 1;
                changes += 1;
            }
            _ => {
                old_count += 1;
                changes += 1;
            }
        }
        body.push(prefix);
        body.push_str(&l.text);
        body.push('\n');
        if l.no_newline {
            body.push_str("\\ No newline at end of file\n");
        }
    }
    if changes == 0 {
        return None;
    }
    let other_start = |start: usize, count: usize, other_count: usize| {
        let before = if count == 0 { start } else { start.saturating_sub(1) };
        if other_count == 0 { before } else { before + 1 }
    };
    let (old_start, new_start) = match dir {
        PatchDir::Forward => (hunk.old_start, other_start(hunk.old_start, old_count, new_count)),
        PatchDir::Reverse => (other_start(hunk.new_start, new_count, old_count), hunk.new_start),
    };
    let p = path.to_string_lossy().replace('\\', "/");
    let a = quote_path(&format!("a/{p}"));
    let b = quote_path(&format!("b/{p}"));
    let tab = if p.contains(' ') && !a.starts_with('"') { "\t" } else { "" };
    let mut out = format!("diff --git {a} {b}\n");
    if let Some(mode) = new_file_mode {
        out.push_str(&format!("new file mode {mode}\n--- /dev/null\n"));
    } else {
        out.push_str(&format!("--- {a}{tab}\n"));
    }
    out.push_str(&format!("+++ {b}{tab}\n@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"));
    out.push_str(&body);
    Some(out)
}

/// Compute inline changed char ranges for paired Removed/Added blocks in a hunk.
fn compute_inline_diffs(lines: &mut [DiffLine]) {
    let mut i = 0;
    while i < lines.len() {
        if lines[i].kind != LineKind::Removed {
            i += 1;
            continue;
        }
        let r_start = i;
        while i < lines.len() && lines[i].kind == LineKind::Removed {
            i += 1;
        }
        let r_end = i;
        let a_start = i;
        while i < lines.len() && lines[i].kind == LineKind::Added {
            i += 1;
        }
        let a_end = i;
        let r_len = r_end - r_start;
        let a_len = a_end - a_start;
        if a_len == 0 {
            continue;
        }
        if r_len == a_len {
            for k in 0..r_len {
                let (old_r, new_r) = inline_pair_diff(&lines[r_start + k].text, &lines[a_start + k].text);
                lines[r_start + k].inline = old_r;
                lines[a_start + k].inline = new_r;
            }
        } else if r_len.max(a_len) <= 8 {
            // Pair each removed line with the first unused similar added line in order.
            let mut next_a = a_start;
            for r in r_start..r_end {
                for a in next_a..a_end {
                    let (old_r, new_r) = inline_pair_diff(&lines[r].text, &lines[a].text);
                    if !old_r.is_empty() || !new_r.is_empty() {
                        lines[r].inline = old_r;
                        lines[a].inline = new_r;
                        next_a = a + 1;
                        break;
                    }
                }
            }
        }
    }
}

struct Token<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

fn tokenize_for_diff(s: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut chars = s.char_indices().enumerate().peekable();
    while let Some((ci, (bi, ch))) = chars.next() {
        if ch.is_alphanumeric() || ch == '_' {
            let mut end_ci = ci + 1;
            let mut end_bi = bi + ch.len_utf8();
            while let Some(&(nci, (nbi, nch))) = chars.peek() {
                if nch.is_alphanumeric() || nch == '_' {
                    end_ci = nci + 1;
                    end_bi = nbi + nch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            tokens.push(Token { start: ci, end: end_ci, text: &s[bi..end_bi] });
        } else if ch.is_whitespace() {
            let mut end_ci = ci + 1;
            let mut end_bi = bi + ch.len_utf8();
            while let Some(&(nci, (nbi, nch))) = chars.peek() {
                if nch.is_whitespace() {
                    end_ci = nci + 1;
                    end_bi = nbi + nch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            tokens.push(Token { start: ci, end: end_ci, text: &s[bi..end_bi] });
        } else {
            tokens.push(Token { start: ci, end: ci + 1, text: &s[bi..bi + ch.len_utf8()] });
        }
    }
    tokens
}

fn push_merged(out: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.1 == start
    {
        last.1 = end;
    } else {
        out.push((start, end));
    }
}

type InlineRanges = Vec<(usize, usize)>;

fn inline_pair_diff(old: &str, new: &str) -> (InlineRanges, InlineRanges) {
    if old == new || old.chars().count() > 2000 || new.chars().count() > 2000 {
        return (Vec::new(), Vec::new());
    }
    let old_toks = tokenize_for_diff(old);
    let new_toks = tokenize_for_diff(new);
    let old_strs: Vec<&str> = old_toks.iter().map(|t| t.text).collect();
    let new_strs: Vec<&str> = new_toks.iter().map(|t| t.text).collect();
    let ops = capture_diff_slices(Algorithm::Myers, &old_strs, &new_strs);

    let old_len = old_toks.last().map_or(0, |t| t.end);
    let new_len = new_toks.last().map_or(0, |t| t.end);
    let mut equal_chars = 0usize;
    let mut old_ranges = Vec::new();
    let mut new_ranges = Vec::new();
    for op in ops {
        match op {
            DiffOp::Equal { old_index, len, .. } => {
                for t in &old_toks[old_index..old_index + len] {
                    equal_chars += t.end - t.start;
                }
            }
            DiffOp::Delete { old_index, old_len, .. } => {
                for t in &old_toks[old_index..old_index + old_len] {
                    push_merged(&mut old_ranges, t.start, t.end);
                }
            }
            DiffOp::Insert { new_index, new_len, .. } => {
                for t in &new_toks[new_index..new_index + new_len] {
                    push_merged(&mut new_ranges, t.start, t.end);
                }
            }
            DiffOp::Replace { old_index, old_len, new_index, new_len } => {
                for t in &old_toks[old_index..old_index + old_len] {
                    push_merged(&mut old_ranges, t.start, t.end);
                }
                for t in &new_toks[new_index..new_index + new_len] {
                    push_merged(&mut new_ranges, t.start, t.end);
                }
            }
        }
    }
    let max_len = old_len.max(new_len);
    if max_len == 0 || equal_chars == 0 || equal_chars * 3 < max_len {
        return (Vec::new(), Vec::new());
    }
    (old_ranges, new_ranges)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "diff --git a/src/a b.rs b/src/a b.rs
index 1111111..2222222 100644
--- a/src/a b.rs\t
+++ b/src/a b.rs\t
@@ -1,3 +1,3 @@ fn main
 one
-two
+TWO
 three
@@ -10,2 +10,3 @@
 ten
--- not a header
+eleven
+twelve
\\ No newline at end of file
diff --git a/old.txt b/new.txt
similarity index 90%
rename from old.txt
rename to new.txt
index 1..2 100644
--- a/old.txt
+++ b/new.txt
@@ -1 +1 @@
-x
+y
diff --git a/img.png b/img.png
new file mode 100644
index 0000000..3333333
Binary files /dev/null and b/img.png differ
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 4444444..0000000
--- a/gone.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-a
-b
diff --git \"a/tab\\there\" \"b/tab\\there\"
new file mode 100644
--- /dev/null
+++ \"b/tab\\there\"
@@ -0,0 +1 @@
+t
";

    #[test]
    fn parses_sample() {
        let d = parse_unified_diff(SAMPLE);
        assert_eq!(d.len(), 5);
        let f = &d[0];
        assert_eq!(f.path, PathBuf::from("src/a b.rs"));
        assert_eq!(f.hunks.len(), 2);
        assert_eq!((f.added, f.removed), (3, 2));
        let h = &f.hunks[0];
        assert_eq!((h.old_start, h.old_count, h.new_start, h.new_count), (1, 3, 1, 3));
        assert_eq!(h.lines[1].kind, LineKind::Removed);
        assert_eq!(h.lines[1].old_line, Some(2));
        assert_eq!(h.lines[2].new_line, Some(2));
        let h2 = &f.hunks[1];
        assert_eq!(h2.lines[1].kind, LineKind::Removed);
        assert_eq!(h2.lines[1].text, "-- not a header");
        assert!(h2.lines[3].no_newline);
        assert_eq!(h2.lines[3].new_line, Some(12));

        assert_eq!(d[1].path, PathBuf::from("new.txt"));
        assert_eq!(d[1].old_path, Some(PathBuf::from("old.txt")));
        assert!(d[2].binary);
        assert_eq!(d[2].path, PathBuf::from("img.png"));
        assert_eq!(d[3].path, PathBuf::from("gone.txt"));
        assert_eq!(d[3].removed, 2);
        assert_eq!(d[4].path, PathBuf::from("tab\there"));
    }

    #[test]
    fn plain_unified_diff() {
        let d = parse_unified_diff("--- a/x\t2020-01-01\n+++ b/x\t2020-01-02\n@@ -1 +1,2 @@\n a\n+b\n");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].path, PathBuf::from("x"));
        assert_eq!(d[0].added, 1);
    }

    #[test]
    fn patch_line_selection() {
        let d = parse_unified_diff("--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@\n a\n-b\n-c\n+B\n+C\n");
        let h = &d[0].hunks[0];
        let p = build_patch(Path::new("f"), h, Some(&[1, 3]), PatchDir::Forward, None).unwrap();
        assert!(p.ends_with("@@ -1,3 +1,3 @@\n a\n-b\n c\n+B\n"), "{p}");
        let p = build_patch(Path::new("f"), h, Some(&[3]), PatchDir::Reverse, None).unwrap();
        assert!(p.ends_with("@@ -1,2 +1,3 @@\n a\n+B\n C\n"), "{p}");
        assert!(build_patch(Path::new("f"), h, Some(&[0]), PatchDir::Forward, None).is_none());
    }

    #[test]
    fn quoting_roundtrip() {
        let q = quote_path("a/x\"y\tz");
        assert_eq!(unquote(&q), "a/x\"y\tz");
        assert_eq!(unquote("\"\\303\\251\""), "é");
    }

    #[test]
    fn inline_diff_highlights_exact_changes() {
        let slice_ranges = |s: &str, ranges: &[(usize, usize)]| -> Vec<String> {
            let chars: Vec<char> = s.chars().collect();
            ranges.iter().map(|&(a, b)| chars[a..b].iter().collect()).collect()
        };
        let raw = concat!(
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -1,3 +1,3 @@\n",
            "-use crate::{HIGHLIGHT_NAMES, Span};\n",
            "+use crate::{HIGHLIGHT_NAMES, Span, SyntaxError};\n",
            "-let count = old_val + 1;\n",
            "+let count = new_val + 1;\n",
            "-completely_different_line();\n",
            "+struct BrandNew {}\n",
        );
        let d = parse_unified_diff(raw);
        let lines = &d[0].hunks[0].lines;
        assert!(lines[0].inline.is_empty());
        assert_eq!(slice_ranges(&lines[1].text, &lines[1].inline), vec![", SyntaxError"]);
        assert_eq!(slice_ranges(&lines[2].text, &lines[2].inline), vec!["old_val"]);
        assert_eq!(slice_ranges(&lines[3].text, &lines[3].inline), vec!["new_val"]);
        assert!(lines[4].inline.is_empty());
        assert!(lines[5].inline.is_empty());
    }
}
