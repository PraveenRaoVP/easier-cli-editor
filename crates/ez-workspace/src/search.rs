//! Project-wide search and replace.
//!
//! The walker honours `.gitignore`/`.ignore`, includes hidden files (but never
//! descends into `.git`), skips binary and oversized files, and reports matches
//! in a deterministic order: by path, then by line, then by column.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use regex::{NoExpand, Regex, RegexBuilder};

/// Default limit for files considered by [`search`] when `max_file_size` is 0.
pub const DEFAULT_MAX_FILE_SIZE: u64 = 4 * 1024 * 1024;
/// Longest `line_text` reported, in chars.
pub const MAX_LINE_CHARS: usize = 500;
/// How much of a file is inspected for NUL bytes to detect binaries.
const BINARY_PROBE: usize = 8 * 1024;

#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    pub pattern: String,
    /// `false` = literal.
    pub regex: bool,
    /// `None` = smart case (sensitive iff the pattern has an uppercase char).
    pub case_sensitive: Option<bool>,
    pub whole_word: bool,
    /// Glob patterns relative to the root, e.g. `src/**/*.java`, `*.py`; empty = all.
    pub include: Vec<String>,
    /// Globs to skip (in addition to `.gitignore`).
    pub exclude: Vec<String>,
    /// 0 = unlimited; stop walking once reached.
    pub max_results: usize,
    /// 0 = default 4 MiB; larger files are skipped.
    pub max_file_size: u64,
    /// Text to search instead of the file on disk, keyed by absolute path
    /// (unsaved editor buffers). Only files the walk visits are searched.
    pub overlay: std::collections::HashMap<PathBuf, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// Absolute path.
    pub path: PathBuf,
    /// 0-based line.
    pub line: usize,
    /// Full line without newline, truncated to [`MAX_LINE_CHARS`] chars.
    pub line_text: String,
    /// Char columns within the line, `[start_col, end_col)`.
    pub start_col: usize,
    pub end_col: usize,
}

#[derive(Debug, Clone, Default)]
pub struct SearchStats {
    pub files_searched: usize,
    pub files_matched: usize,
    pub matches: usize,
    /// The search stopped because `max_results` was reached.
    pub truncated: bool,
}

/// Build the regex used for searching (shared with replace).
pub fn build_matcher(opts: &SearchOptions) -> Result<Regex> {
    if opts.pattern.is_empty() {
        bail!("empty search pattern");
    }
    let body = if opts.regex { opts.pattern.clone() } else { regex::escape(&opts.pattern) };
    let body = if opts.whole_word { format!(r"\b(?:{body})\b") } else { body };
    let sensitive = opts.case_sensitive.unwrap_or_else(|| opts.pattern.chars().any(char::is_uppercase));
    RegexBuilder::new(&body)
        .case_insensitive(!sensitive)
        .multi_line(true)
        .build()
        .with_context(|| format!("invalid search pattern {:?}", opts.pattern))
}

fn build_overrides(root: &Path, opts: &SearchOptions) -> Result<ignore::overrides::Override> {
    let mut b = ignore::overrides::OverrideBuilder::new(root);
    for g in opts.include.iter().map(|g| g.trim()).filter(|g| !g.is_empty()) {
        b.add(g).with_context(|| format!("invalid include glob {g:?}"))?;
    }
    for g in opts.exclude.iter().map(|g| g.trim()).filter(|g| !g.is_empty()) {
        let g = g.strip_prefix('!').unwrap_or(g);
        b.add(&format!("!{g}")).with_context(|| format!("invalid exclude glob {g:?}"))?;
    }
    Ok(b.build()?)
}

/// Read a file as text, or `None` if it is binary (NUL byte in the first 8 KiB).
fn read_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) {
        return None;
    }
    Some(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// Walk `root` honouring .gitignore/.ignore (hidden files included, `.git`
/// excluded), skip binary files (NUL byte in the first 8 KiB) and files over
/// `max_file_size`, and report every match in order of path (sorted) then line.
/// `on_match` returning false stops the search. `cancel` is polled between files.
pub fn search(
    root: &Path,
    opts: &SearchOptions,
    cancel: &AtomicBool,
    mut on_match: impl FnMut(SearchMatch) -> bool,
) -> Result<SearchStats> {
    let re = build_matcher(opts)?;
    let root = if root.is_absolute() { root.to_path_buf() } else { std::env::current_dir()?.join(root) };
    let overrides = build_overrides(&root, opts)?;
    let max_size = if opts.max_file_size == 0 { DEFAULT_MAX_FILE_SIZE } else { opts.max_file_size };
    let walker = ignore::WalkBuilder::new(&root)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(true)
        .ignore(true)
        .parents(true)
        .require_git(false)
        .overrides(overrides)
        // Sorting each directory by name yields `PathBuf` (component-wise) order.
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(|e| e.file_name() != ".git")
        .build();

    let mut stats = SearchStats::default();
    'files: for entry in walker {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let text = match opts.overlay.get(path) {
            Some(t) => std::borrow::Cow::Borrowed(t.as_str()),
            None => {
                if entry.metadata().map(|m| m.len() > max_size).unwrap_or(true) {
                    continue;
                }
                let Some(t) = read_text(path) else { continue };
                std::borrow::Cow::Owned(t)
            }
        };
        stats.files_searched += 1;
        let mut matched_file = false;
        for (line_no, line) in text.split('\n').enumerate() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut char_pos = 0usize;
            let mut byte_pos = 0usize;
            let mut line_text: Option<String> = None;
            for m in re.find_iter(line) {
                if m.start() == m.end() {
                    continue;
                }
                if opts.max_results > 0 && stats.matches >= opts.max_results {
                    stats.truncated = true;
                    break 'files;
                }
                char_pos += line[byte_pos..m.start()].chars().count();
                let start_col = char_pos;
                char_pos += m.as_str().chars().count();
                byte_pos = m.end();
                let found = SearchMatch {
                    path: path.to_path_buf(),
                    line: line_no,
                    line_text: line_text.get_or_insert_with(|| truncate_chars(line, MAX_LINE_CHARS)).clone(),
                    start_col,
                    end_col: char_pos,
                };
                stats.matches += 1;
                if !matched_file {
                    matched_file = true;
                    stats.files_matched += 1;
                }
                if !on_match(found) {
                    break 'files;
                }
            }
        }
    }
    Ok(stats)
}

/// Replace every match in `text`; returns new text and number of replacements.
/// With `regex = true` the replacement supports `$1` / `${name}` groups; with
/// `regex = false` it is literal.
pub fn replace_in_text(text: &str, opts: &SearchOptions, replacement: &str) -> Result<(String, usize)> {
    let re = build_matcher(opts)?;
    let count = re.find_iter(text).filter(|m| m.start() != m.end()).count();
    if count == 0 {
        return Ok((text.to_string(), 0));
    }
    let out = if opts.regex {
        re.replace_all(text, replacement).into_owned()
    } else {
        re.replace_all(text, NoExpand(replacement)).into_owned()
    };
    Ok((out, count))
}

fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Write `contents` to `path` atomically (temp file in the same directory, then
/// rename), keeping the original file's permissions.
fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.ez-replace-{}.tmp", std::process::id()));
    let perms = fs::metadata(path).ok().map(|m| m.permissions());
    let result = (|| -> Result<()> {
        let mut f = fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        drop(f);
        if let Some(p) = perms {
            fs::set_permissions(&tmp, p)?;
        }
        fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Apply [`replace_in_text`] to each listed file on disk (atomic write via temp
/// file + rename, preserving permissions), skipping files listed in `skip` (the
/// UI edits open buffers itself). Returns (files changed, total replacements).
pub fn replace_in_files(
    files: &[PathBuf],
    opts: &SearchOptions,
    replacement: &str,
    skip: &[PathBuf],
) -> Result<(usize, usize)> {
    build_matcher(opts)?;
    let mut changed = 0;
    let mut total = 0;
    for file in files {
        if skip.iter().any(|s| same_path(s, file)) {
            continue;
        }
        let bytes = fs::read(file).with_context(|| format!("reading {}", file.display()))?;
        let Ok(text) = String::from_utf8(bytes) else { continue };
        let (new_text, n) = replace_in_text(&text, opts, replacement)?;
        if n == 0 || new_text == text {
            continue;
        }
        write_atomic(file, &new_text)?;
        changed += 1;
        total += n;
    }
    Ok((changed, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(pattern: &str) -> SearchOptions {
        SearchOptions { pattern: pattern.into(), ..Default::default() }
    }

    fn write(root: &Path, rel: &str, contents: impl AsRef<[u8]>) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, contents).unwrap();
    }

    fn run(root: &Path, o: &SearchOptions) -> (Vec<SearchMatch>, SearchStats) {
        let mut out = Vec::new();
        let stats = search(root, o, &AtomicBool::new(false), |m| {
            out.push(m);
            true
        })
        .unwrap();
        (out, stats)
    }

    fn rels(root: &Path, ms: &[SearchMatch]) -> Vec<(String, usize, usize)> {
        ms.iter()
            .map(|m| (m.path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), m.line, m.start_col))
            .collect()
    }

    #[test]
    fn literal_vs_regex() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.txt", "foo.bar\nfooXbar\n");
        let (ms, _) = run(d.path(), &opts("foo.bar"));
        assert_eq!(ms.len(), 1);
        assert_eq!(ms[0].line, 0);
        let (ms, _) = run(d.path(), &SearchOptions { regex: true, ..opts("foo.bar") });
        assert_eq!(ms.len(), 2);
        assert!(build_matcher(&SearchOptions { regex: true, ..opts("(") }).is_err());
        assert!(build_matcher(&opts("(")).is_ok());
    }

    #[test]
    fn overlay_replaces_disk_text() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.txt", "old needle\n");
        write(d.path(), "b.txt", "needle\n");
        let mut o = opts("needle");
        o.overlay.insert(d.path().join("a.txt"), "unsaved\nhere needle\n".into());
        let (ms, _) = run(d.path(), &o);
        assert_eq!(rels(d.path(), &ms), [("a.txt".into(), 1, 5), ("b.txt".into(), 0, 0)]);
    }

    #[test]
    fn smart_case_and_explicit() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.txt", "hello\nHello\nHELLO\n");
        assert_eq!(run(d.path(), &opts("hello")).0.len(), 3);
        assert_eq!(run(d.path(), &opts("Hello")).0.len(), 1);
        assert_eq!(run(d.path(), &SearchOptions { case_sensitive: Some(true), ..opts("hello") }).0.len(), 1);
        assert_eq!(run(d.path(), &SearchOptions { case_sensitive: Some(false), ..opts("Hello") }).0.len(), 3);
    }

    #[test]
    fn whole_word() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.txt", "cat concat cat_x cat.\n");
        let (ms, _) = run(d.path(), &SearchOptions { whole_word: true, ..opts("cat") });
        assert_eq!(ms.iter().map(|m| m.start_col).collect::<Vec<_>>(), vec![0, 17]);
        assert_eq!(run(d.path(), &opts("cat")).0.len(), 4);
    }

    #[test]
    fn include_exclude_globs() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "src/main/A.java", "needle");
        write(d.path(), "src/b.py", "needle");
        write(d.path(), "top.py", "needle");
        write(d.path(), "docs/readme.md", "needle");
        let r = |o: SearchOptions| {
            let (ms, _) = run(d.path(), &o);
            rels(d.path(), &ms).into_iter().map(|x| x.0).collect::<Vec<_>>()
        };
        assert_eq!(
            r(SearchOptions { include: vec!["src/**/*.java".into()], ..opts("needle") }),
            vec!["src/main/A.java"]
        );
        assert_eq!(r(SearchOptions { include: vec!["*.py".into()], ..opts("needle") }), vec!["src/b.py", "top.py"]);
        assert_eq!(r(SearchOptions { exclude: vec!["src".into(), "*.md".into()], ..opts("needle") }), vec!["top.py"]);
        assert_eq!(
            r(SearchOptions { include: vec!["*.py".into()], exclude: vec!["src/**".into()], ..opts("needle") }),
            vec!["top.py"]
        );
    }

    #[test]
    fn gitignored_binary_and_large_skipped_hidden_included() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), ".gitignore", "ignored/\n*.log\n");
        write(d.path(), "ignored/x.txt", "needle");
        write(d.path(), "a.log", "needle");
        write(d.path(), ".hidden/h.txt", "needle");
        write(d.path(), ".git/config", "needle");
        write(d.path(), "bin.dat", b"needle\0\x01\x02");
        write(d.path(), "big.txt", format!("needle{}", "x".repeat(200)));
        write(d.path(), "ok.txt", "needle");
        let (ms, stats) = run(d.path(), &SearchOptions { max_file_size: 100, ..opts("needle") });
        let files: Vec<_> = rels(d.path(), &ms).into_iter().map(|x| x.0).collect();
        assert_eq!(files, vec![".hidden/h.txt", "ok.txt"]);
        assert_eq!(stats.files_matched, 2);
        assert!(ms.iter().all(|m| m.path.is_absolute()));
    }

    #[test]
    fn multiple_matches_unicode_columns_sorted() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "b.txt", "x\r\nhéllo ab ünï ab\n");
        write(d.path(), "a/z.txt", "ab");
        write(d.path(), "a.txt", "ab");
        let (ms, stats) = run(d.path(), &opts("ab"));
        assert_eq!(
            rels(d.path(), &ms),
            vec![("a/z.txt".into(), 0, 0), ("a.txt".into(), 0, 0), ("b.txt".into(), 1, 6), ("b.txt".into(), 1, 13)]
        );
        assert_eq!(ms[3].end_col, 15);
        assert_eq!(ms[3].line_text, "héllo ab ünï ab");
        assert_eq!(stats.matches, 4);
        assert_eq!(stats.files_matched, 3);
        assert_eq!(stats.files_searched, 3);
    }

    #[test]
    fn long_lines_truncated() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.txt", format!("needle{}", "é".repeat(1000)));
        let (ms, _) = run(d.path(), &opts("needle"));
        assert_eq!(ms[0].line_text.chars().count(), MAX_LINE_CHARS);
    }

    #[test]
    fn max_results_and_stop() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.txt", "n n n\nn\n");
        write(d.path(), "b.txt", "n\n");
        let (ms, stats) = run(d.path(), &SearchOptions { max_results: 3, ..opts("n") });
        assert_eq!(ms.len(), 3);
        assert!(stats.truncated);
        let (_, stats) = run(d.path(), &opts("n"));
        assert_eq!(stats.matches, 5);
        assert!(!stats.truncated);
        let mut n = 0;
        search(d.path(), &opts("n"), &AtomicBool::new(false), |_| {
            n += 1;
            n < 2
        })
        .unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn cancel_flag() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.txt", "n");
        write(d.path(), "b.txt", "n");
        let cancel = AtomicBool::new(true);
        let stats = search(d.path(), &opts("n"), &cancel, |_| true).unwrap();
        assert_eq!(stats.files_searched, 0);
        let cancel = AtomicBool::new(false);
        let mut seen = 0;
        search(d.path(), &opts("n"), &cancel, |_| {
            seen += 1;
            cancel.store(true, Ordering::Relaxed);
            true
        })
        .unwrap();
        assert_eq!(seen, 1);
    }

    #[test]
    fn replace_text_groups_and_literal_dollar() {
        let o = SearchOptions { regex: true, ..opts(r"(\w+)@(?P<host>\w+)") };
        let (s, n) = replace_in_text("a@b c@d", &o, "${host}:$1").unwrap();
        assert_eq!((s.as_str(), n), ("b:a d:c", 2));
        let (s, n) = replace_in_text("price x, x", &opts("x"), "$1 ${y}").unwrap();
        assert_eq!((s.as_str(), n), ("price $1 ${y}, $1 ${y}", 2));
        let (s, n) = replace_in_text("a.b axb", &opts("a.b"), "Q").unwrap();
        assert_eq!((s.as_str(), n), ("Q axb", 1));
        let (s, n) = replace_in_text("nothing", &opts("zzz"), "Q").unwrap();
        assert_eq!((s.as_str(), n), ("nothing", 0));
    }

    #[test]
    fn replace_files_with_skip() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.txt", "foo foo\n");
        write(d.path(), "b.txt", "foo\n");
        write(d.path(), "c.txt", "bar\n");
        let a = d.path().join("a.txt");
        let b = d.path().join("b.txt");
        let c = d.path().join("c.txt");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&a, fs::Permissions::from_mode(0o751)).unwrap();
        }
        let (files, total) =
            replace_in_files(&[a.clone(), b.clone(), c.clone()], &opts("foo"), "baz", std::slice::from_ref(&b))
                .unwrap();
        assert_eq!((files, total), (1, 2));
        assert_eq!(fs::read_to_string(&a).unwrap(), "baz baz\n");
        assert_eq!(fs::read_to_string(&b).unwrap(), "foo\n");
        assert_eq!(fs::read_to_string(&c).unwrap(), "bar\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o751);
        }
        let leftovers: Vec<_> = fs::read_dir(d.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }
}
