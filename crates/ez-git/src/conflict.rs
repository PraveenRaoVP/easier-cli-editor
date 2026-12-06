//! Conflict-marker parsing/resolution and gutter change signs.

use similar::{Algorithm, DiffOp, capture_diff_slices};

use crate::{Conflict, GutterChange, Resolution};

/// Gutter signs: compare `base` (e.g. the HEAD version) to `current` line by line.
///
/// Returns (0-based line in `current`, change), sorted by line with at most one sign per line.
/// A deletion is reported on the line after the deleted block (or on the last line).
pub fn gutter_diff(base: &str, current: &str) -> Vec<(usize, GutterChange)> {
    let old: Vec<&str> = base.lines().collect();
    let new: Vec<&str> = current.lines().collect();
    let mut out: Vec<(usize, GutterChange)> = Vec::new();
    for op in capture_diff_slices(Algorithm::Myers, &old, &new) {
        match op {
            DiffOp::Equal { .. } => {}
            DiffOp::Insert { new_index, new_len, .. } => {
                out.extend((new_index..new_index + new_len).map(|i| (i, GutterChange::Added)));
            }
            DiffOp::Replace { new_index, new_len, .. } => {
                out.extend((new_index..new_index + new_len).map(|i| (i, GutterChange::Modified)));
            }
            DiffOp::Delete { new_index, .. } => {
                let line = if new.is_empty() { 0 } else { new_index.min(new.len() - 1) };
                out.push((line, GutterChange::Deleted));
            }
        }
    }
    out.sort_by_key(|(l, _)| *l);
    let mut dedup: Vec<(usize, GutterChange)> = Vec::with_capacity(out.len());
    for (line, change) in out {
        match dedup.last_mut() {
            Some(last) if last.0 == line => {
                if last.1 == GutterChange::Deleted {
                    last.1 = change;
                }
            }
            _ => dedup.push((line, change)),
        }
    }
    dedup
}

/// If `line` is a 7-char conflict marker made of `ch` (optionally followed by a space and a label),
/// return the label.
fn marker(line: &str, ch: u8) -> Option<String> {
    let b = line.as_bytes();
    if b.len() < 7 || !b[..7].iter().all(|&c| c == ch) {
        return None;
    }
    match b.get(7) {
        None => Some(String::new()),
        Some(b' ') | Some(b'\t') => Some(line[8..].trim().to_string()),
        _ => None,
    }
}

/// Parse conflict markers (merge and diff3/zdiff3 styles).
pub fn parse_conflicts(text: &str) -> Vec<Conflict> {
    let mut out = Vec::new();
    let mut start: Option<(usize, String)> = None;
    let mut base: Option<usize> = None;
    let mut sep: Option<usize> = None;
    for (i, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(label) = marker(line, b'<') {
            start = Some((i, label));
            base = None;
            sep = None;
        } else if start.is_none() {
            continue;
        } else if sep.is_none() && base.is_none() && marker(line, b'|').is_some() {
            base = Some(i);
        } else if sep.is_none() && marker(line, b'=').is_some_and(|l| l.is_empty()) {
            sep = Some(i);
        } else if let Some(separator) = sep
            && let Some(theirs_label) = marker(line, b'>')
        {
            let (s, ours_label) = start.take().expect("checked above");
            out.push(Conflict { start: s, base_marker: base, separator, end: i, ours_label, theirs_label });
            base = None;
            sep = None;
        }
    }
    out
}

/// Return `text` with `conflict` replaced according to `how`.
pub fn resolve_conflict(text: &str, conflict: &Conflict, how: Resolution) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let c = conflict;
    let valid = c.start < c.separator
        && c.separator < c.end
        && c.end < lines.len()
        && c.base_marker.is_none_or(|b| c.start < b && b < c.separator);
    if !valid {
        return text.to_string();
    }
    let ours = &lines[c.start + 1..c.base_marker.unwrap_or(c.separator)];
    let base: &[&str] = match c.base_marker {
        Some(b) => &lines[b + 1..c.separator],
        None => &[],
    };
    let theirs = &lines[c.separator + 1..c.end];
    let mut out = String::with_capacity(text.len());
    for l in &lines[..c.start] {
        out.push_str(l);
    }
    let mut push_block = |block: &[&str]| {
        for l in block {
            out.push_str(l);
        }
    };
    match how {
        Resolution::Ours => push_block(ours),
        Resolution::Theirs => push_block(theirs),
        Resolution::Base => push_block(base),
        Resolution::Both => {
            push_block(ours);
            push_block(theirs);
        }
    }
    let at_end = c.end + 1 == lines.len();
    if at_end && !lines[c.end].ends_with('\n') && out.ends_with('\n') {
        // The file had no trailing newline after the end marker; keep it that way.
        out.pop();
        if out.ends_with('\r') {
            out.pop();
        }
    }
    for l in &lines[c.end + 1..] {
        out.push_str(l);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gutter_cases() {
        let base = "a\nb\nc\nd\n";
        assert_eq!(gutter_diff(base, base), vec![]);
        assert_eq!(gutter_diff(base, "a\nb\nX\nc\nd\n"), vec![(2, GutterChange::Added)]);
        assert_eq!(gutter_diff(base, "a\nB\nc\nd\n"), vec![(1, GutterChange::Modified)]);
        assert_eq!(gutter_diff(base, "a\nd\n"), vec![(1, GutterChange::Deleted)]);
        assert_eq!(gutter_diff(base, "a\nb\nc\n"), vec![(2, GutterChange::Deleted)]);
        assert_eq!(gutter_diff(base, ""), vec![(0, GutterChange::Deleted)]);
        assert_eq!(gutter_diff("", "x\ny"), vec![(0, GutterChange::Added), (1, GutterChange::Added)]);
    }

    #[test]
    fn conflicts_two_way() {
        let t = "top\n<<<<<<< HEAD\nours\n=======\ntheirs1\ntheirs2\n>>>>>>> feature\nbottom\n";
        let c = parse_conflicts(t);
        assert_eq!(c.len(), 1);
        let c0 = &c[0];
        assert_eq!((c0.start, c0.base_marker, c0.separator, c0.end), (1, None, 3, 6));
        assert_eq!(c0.ours_label, "HEAD");
        assert_eq!(c0.theirs_label, "feature");
        assert_eq!(resolve_conflict(t, c0, Resolution::Ours), "top\nours\nbottom\n");
        assert_eq!(resolve_conflict(t, c0, Resolution::Theirs), "top\ntheirs1\ntheirs2\nbottom\n");
        assert_eq!(resolve_conflict(t, c0, Resolution::Both), "top\nours\ntheirs1\ntheirs2\nbottom\n");
        assert_eq!(resolve_conflict(t, c0, Resolution::Base), "top\nbottom\n");
    }

    #[test]
    fn conflicts_diff3_and_multiple() {
        let t =
            "<<<<<<< ours\na\n||||||| base\nb\n=======\nc\n>>>>>>> theirs\nmid\n<<<<<<< x\n1\n=======\n2\n>>>>>>> y";
        let c = parse_conflicts(t);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].base_marker, Some(2));
        assert_eq!(resolve_conflict(t, &c[0], Resolution::Base), "b\nmid\n<<<<<<< x\n1\n=======\n2\n>>>>>>> y");
        assert_eq!(
            resolve_conflict(t, &c[1], Resolution::Theirs),
            "<<<<<<< ours\na\n||||||| base\nb\n=======\nc\n>>>>>>> theirs\nmid\n2"
        );
        // Resolving the last conflict keeps the missing trailing newline.
        let r = resolve_conflict(t, &c[1], Resolution::Ours);
        assert!(r.ends_with("mid\n1"), "{r:?}");
    }

    #[test]
    fn ignores_non_markers() {
        assert!(parse_conflicts("<<<<<<<< too long\n=======\n>>>>>>> x\n").is_empty());
        assert!(parse_conflicts("=======\n>>>>>>> x\n").is_empty());
    }
}
