//! Syntax highlighting with tree-sitter.
//!
//! The engine is UI-agnostic: it returns char ranges tagged with an index
//! into [`HIGHLIGHT_NAMES`]. Front-ends map those names to colours.
//!
//! Parsing and highlighting run on a background thread owned by
//! [`SyntaxEngine`]; the front-end asks for spans every frame, gets the latest
//! finished result immediately, and is told through a notifier callback when
//! a newer one is ready. Trees are kept per document and re-parsed
//! incrementally. The same parse also yields syntax-based fold ranges.

mod fold;
mod highlight;
mod worker;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use ropey::Rope;

use worker::{Job, Shared};

/// Capture names we ask grammars for. A capture such as
/// `function.method.call` resolves to the entry with the most matching parts.
pub const HIGHLIGHT_NAMES: &[&str] = &[
    "attribute",
    "boolean",
    "comment",
    "comment.documentation",
    "constant",
    "constant.builtin",
    "constructor",
    "embedded",
    "escape",
    "function",
    "function.builtin",
    "function.macro",
    "function.method",
    "keyword",
    "label",
    "module",
    "namespace",
    "number",
    "operator",
    "property",
    "punctuation",
    "punctuation.bracket",
    "punctuation.delimiter",
    "punctuation.special",
    "string",
    "string.special",
    "string.escape",
    "tag",
    "type",
    "type.builtin",
    "variable",
    "variable.builtin",
    "variable.parameter",
    "text.title",
    "text.literal",
    "text.uri",
    "text.reference",
    "text.emphasis",
    "text.strong",
    "markup.heading",
    "markup.raw",
    "markup.link",
    "markup.list",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Char offsets, `[start, end)`.
    pub start: usize,
    pub end: usize,
    /// Index into [`HIGHLIGHT_NAMES`].
    pub highlight: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    /// Char offsets, `[start, end)`. Missing tokens have `start == end`.
    pub start: usize,
    pub end: usize,
    pub message: String,
}

#[derive(Debug, Clone, Copy)]
pub struct LanguageInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub line_comment: Option<&'static str>,
}

pub const LANGUAGES: &[LanguageInfo] = &[
    LanguageInfo { id: "rust", name: "Rust", line_comment: Some("//") },
    LanguageInfo { id: "java", name: "Java", line_comment: Some("//") },
    LanguageInfo { id: "python", name: "Python", line_comment: Some("#") },
    LanguageInfo { id: "php", name: "PHP", line_comment: Some("//") },
    LanguageInfo { id: "javascript", name: "JavaScript", line_comment: Some("//") },
    LanguageInfo { id: "jsx", name: "JavaScript React", line_comment: Some("//") },
    LanguageInfo { id: "typescript", name: "TypeScript", line_comment: Some("//") },
    LanguageInfo { id: "tsx", name: "TypeScript React", line_comment: Some("//") },
    LanguageInfo { id: "c", name: "C", line_comment: Some("//") },
    LanguageInfo { id: "cpp", name: "C++", line_comment: Some("//") },
    LanguageInfo { id: "json", name: "JSON", line_comment: None },
    LanguageInfo { id: "yaml", name: "YAML", line_comment: Some("#") },
    LanguageInfo { id: "html", name: "HTML", line_comment: None },
    LanguageInfo { id: "css", name: "CSS", line_comment: None },
    LanguageInfo { id: "bash", name: "Shell", line_comment: Some("#") },
    LanguageInfo { id: "markdown", name: "Markdown", line_comment: None },
];

pub fn language_info(id: &str) -> Option<&'static LanguageInfo> {
    LANGUAGES.iter().find(|l| l.id == id)
}

/// Guess the language of a file from its name and (optionally) its first line.
pub fn detect(path: &Path, first_line: Option<&str>) -> Option<&'static str> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let by_name = match name.as_str() {
        ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" | "pkgbuild" | ".envrc" => Some("bash"),
        "composer.lock" | ".prettierrc" | ".eslintrc" | "tsconfig.json" => Some("json"),
        _ => None,
    };
    if by_name.is_some() {
        return by_name;
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let by_ext = match ext.as_str() {
        "rs" => Some("rust"),
        "java" => Some("java"),
        "py" | "pyi" | "pyw" => Some("python"),
        "php" | "phtml" => Some("php"),
        "js" | "mjs" | "cjs" => Some("javascript"),
        "jsx" => Some("jsx"),
        "ts" | "mts" | "cts" => Some("typescript"),
        "tsx" => Some("tsx"),
        "c" | "h" => Some("c"),
        "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "tpp" => Some("cpp"),
        "json" | "jsonc" | "json5" => Some("json"),
        "yaml" | "yml" => Some("yaml"),
        "html" | "htm" | "xhtml" | "vue" | "svelte" => Some("html"),
        "css" | "scss" | "less" => Some("css"),
        "sh" | "bash" | "zsh" | "ksh" => Some("bash"),
        "md" | "markdown" | "mdx" => Some("markdown"),
        _ => None,
    };
    if by_ext.is_some() {
        return by_ext;
    }
    let first = first_line?;
    if first.starts_with("#!") {
        if first.contains("python") {
            return Some("python");
        }
        if first.contains("bash") || first.contains("/sh") || first.contains("zsh") {
            return Some("bash");
        }
        if first.contains("node") {
            return Some("javascript");
        }
        if first.contains("php") {
            return Some("php");
        }
    }
    if first.starts_with("<?php") {
        return Some("php");
    }
    None
}

/// Files above this size are not highlighted (keeps the editor responsive).
pub const MAX_HIGHLIGHT_BYTES: usize = 4 * 1024 * 1024;

struct Cached {
    version: u64,
    lang: String,
    spans: Vec<Span>,
    errors: Vec<SyntaxError>,
    folds: Option<Vec<(usize, usize)>>,
}

/// Highlighting and fold ranges for open documents, computed on a worker
/// thread. Documents are identified by a caller-chosen `key`.
pub struct SyntaxEngine {
    shared: Arc<Shared>,
    cache: HashMap<u64, Cached>,
    /// The last (version, language) posted to the worker, per key.
    requested: HashMap<u64, (u64, String)>,
}

impl Default for SyntaxEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SyntaxEngine {
    fn drop(&mut self) {
        self.shared.shutdown();
    }
}

impl SyntaxEngine {
    /// Create an engine and start its worker thread.
    pub fn new() -> Self {
        let shared = Arc::new(Shared::default());
        worker::spawn(shared.clone());
        SyntaxEngine { shared, cache: HashMap::new(), requested: HashMap::new() }
    }

    /// Install a callback the worker calls (on its own thread) whenever a
    /// result is ready; the front-end should schedule a redraw, after which
    /// [`highlights`](Self::highlights) returns the new spans.
    pub fn set_notifier(&mut self, notify: impl Fn() + Send + Sync + 'static) {
        *self.shared.notifier.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(notify));
    }

    /// Whether `lang` has a grammar and its queries compile.
    pub fn supports(&self, lang: &str) -> bool {
        self.shared.config(lang).is_some()
    }

    /// Move finished results from the worker into the cache.
    fn collect(&mut self) {
        let (done, folds): (Vec<_>, Vec<_>) = {
            let mut q = self.shared.queue();
            (q.results.drain().collect(), q.folds.drain().collect())
        };
        for (key, d) in done {
            self.cache.insert(
                key,
                Cached { version: d.version, lang: d.lang, spans: d.spans, errors: d.errors, folds: None },
            );
        }
        for (key, (version, f)) in folds {
            if let Some(c) = self.cache.get_mut(&key)
                && c.version == version
            {
                c.folds = Some(f);
            }
        }
    }

    /// Highlight spans for a document: sorted, non-overlapping char ranges.
    ///
    /// Never blocks. If the cached result is older than `version` (or was
    /// made for another language) a job is posted to the worker and the
    /// previous spans are returned, clamped to the current text length
    /// (empty the first time). When the job finishes the notifier fires and
    /// the next call returns the fresh spans.
    pub fn highlights(&mut self, key: u64, version: u64, lang: &str, rope: &Rope) -> &[Span] {
        self.collect();
        let fresh = self.cache.get(&key).is_some_and(|c| c.version == version && c.lang == lang);
        if !fresh {
            let posted = self.requested.get(&key).is_some_and(|(v, l)| *v == version && l == lang);
            if !posted {
                if rope.len_bytes() > MAX_HIGHLIGHT_BYTES || language_info(lang).is_none() {
                    self.requested.remove(&key);
                    self.shared.forget(key);
                    let c =
                        Cached { version, lang: lang.to_string(), spans: Vec::new(), errors: Vec::new(), folds: None };
                    self.cache.insert(key, c);
                } else {
                    self.requested.insert(key, (version, lang.to_string()));
                    self.shared.submit(key, Job { version, lang: lang.to_string(), rope: rope.clone() });
                }
            }
        }
        let Some(c) = self.cache.get_mut(&key) else { return &[] };
        if c.version != version {
            // Spans of an older version may run past the end of the text.
            let len = rope.len_chars();
            let n = c.spans.partition_point(|s| s.start < len);
            c.spans.truncate(n);
            if let Some(last) = c.spans.last_mut() {
                last.end = last.end.min(len);
            }
        }
        &c.spans
    }

    /// Whether a result for `key` is still being computed, i.e. the spans
    /// [`highlights`](Self::highlights) returned are older than `version`.
    pub fn is_stale(&self, key: u64, version: u64) -> bool {
        self.requested.contains_key(&key) && self.cache.get(&key).is_none_or(|c| c.version != version)
    }

    /// Syntax errors (`ERROR` / `MISSING` nodes) from the latest parsed tree
    /// for `key`, clamped to `rope_len` chars.
    pub fn errors(&self, key: u64, rope_len: usize) -> Vec<SyntaxError> {
        let Some(c) = self.cache.get(&key) else { return Vec::new() };
        c.errors
            .iter()
            .filter_map(|e| {
                let s = e.start.min(rope_len);
                let end = e.end.min(rope_len).max(s);
                (s <= rope_len).then(|| SyntaxError { start: s, end, message: e.message.clone() })
            })
            .collect()
    }

    /// Fold ranges from the syntax tree for `version` of the document:
    /// 0-based `(header_line, last_line)` pairs, inclusive, sorted by header,
    /// at most one per header. Folding a range keeps the header visible and
    /// hides the lines after it up to `last_line`; a closing `}`/`)`/`]`/end
    /// tag that starts the node's last line stays visible (it is excluded
    /// from the range).
    ///
    /// Returns `None` when no tree for exactly this version is available yet
    /// (or the language has no grammar, or the file is too large), so the
    /// caller can fall back to indentation folding. Cheap: the ranges are
    /// computed on the worker together with the highlights.
    pub fn fold_ranges(&self, key: u64, version: u64) -> Option<Vec<(usize, usize)>> {
        if let Some((v, f)) = self.shared.queue().folds.get(&key)
            && *v == version
        {
            return Some(f.clone());
        }
        self.cache.get(&key).filter(|c| c.version == version).and_then(|c| c.folds.clone())
    }

    /// Drop everything kept for a closed document.
    pub fn forget(&mut self, key: u64) {
        self.cache.remove(&key);
        self.requested.remove(&key);
        self.shared.forget(key);
    }
}

#[cfg(test)]
mod tests;
