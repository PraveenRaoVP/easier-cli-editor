//! Syntax highlighting with tree-sitter.
//!
//! The engine is UI-agnostic: it returns char ranges tagged with an index
//! into [`HIGHLIGHT_NAMES`]. Front-ends map those names to colours.

use std::collections::HashMap;
use std::path::Path;

use ropey::Rope;
use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

/// Capture names we ask grammars for. tree-sitter-highlight resolves a
/// capture such as `function.method.call` to the longest matching prefix.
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

fn build_config(id: &str) -> Option<HighlightConfiguration> {
    let js = tree_sitter_javascript::HIGHLIGHT_QUERY;
    let jsx = tree_sitter_javascript::JSX_HIGHLIGHT_QUERY;
    let ts = tree_sitter_typescript::HIGHLIGHTS_QUERY;
    let (lang, query): (tree_sitter::Language, String) = match id {
        "rust" => (tree_sitter_rust::LANGUAGE.into(), tree_sitter_rust::HIGHLIGHTS_QUERY.into()),
        "java" => (tree_sitter_java::LANGUAGE.into(), tree_sitter_java::HIGHLIGHTS_QUERY.into()),
        "python" => (tree_sitter_python::LANGUAGE.into(), tree_sitter_python::HIGHLIGHTS_QUERY.into()),
        "php" => (tree_sitter_php::LANGUAGE_PHP.into(), tree_sitter_php::HIGHLIGHTS_QUERY.into()),
        "javascript" => (tree_sitter_javascript::LANGUAGE.into(), format!("{jsx}\n{js}")),
        "jsx" => (tree_sitter_javascript::LANGUAGE.into(), format!("{jsx}\n{js}")),
        "typescript" => (tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(), format!("{ts}\n{js}")),
        "tsx" => (tree_sitter_typescript::LANGUAGE_TSX.into(), format!("{ts}\n{jsx}\n{js}")),
        "c" => (tree_sitter_c::LANGUAGE.into(), tree_sitter_c::HIGHLIGHT_QUERY.into()),
        "cpp" => (
            tree_sitter_cpp::LANGUAGE.into(),
            format!("{}\n{}", tree_sitter_cpp::HIGHLIGHT_QUERY, tree_sitter_c::HIGHLIGHT_QUERY),
        ),
        "json" => (tree_sitter_json::LANGUAGE.into(), tree_sitter_json::HIGHLIGHTS_QUERY.into()),
        "yaml" => (tree_sitter_yaml::LANGUAGE.into(), tree_sitter_yaml::HIGHLIGHTS_QUERY.into()),
        "html" => (tree_sitter_html::LANGUAGE.into(), tree_sitter_html::HIGHLIGHTS_QUERY.into()),
        "css" => (tree_sitter_css::LANGUAGE.into(), tree_sitter_css::HIGHLIGHTS_QUERY.into()),
        "bash" => (tree_sitter_bash::LANGUAGE.into(), tree_sitter_bash::HIGHLIGHT_QUERY.into()),
        "markdown" => (tree_sitter_md::LANGUAGE.into(), tree_sitter_md::HIGHLIGHT_QUERY_BLOCK.into()),
        _ => return None,
    };
    let mut cfg = HighlightConfiguration::new(lang, id, &query, "", "").ok()?;
    cfg.configure(HIGHLIGHT_NAMES);
    Some(cfg)
}

/// Files above this size are not highlighted (keeps the editor responsive).
pub const MAX_HIGHLIGHT_BYTES: usize = 4 * 1024 * 1024;

struct Cached {
    version: u64,
    spans: Vec<Span>,
}

pub struct SyntaxEngine {
    configs: HashMap<String, Option<HighlightConfiguration>>,
    highlighter: Highlighter,
    cache: HashMap<u64, Cached>,
}

impl Default for SyntaxEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl SyntaxEngine {
    pub fn new() -> Self {
        SyntaxEngine { configs: HashMap::new(), highlighter: Highlighter::new(), cache: HashMap::new() }
    }

    pub fn supports(&mut self, lang: &str) -> bool {
        self.config(lang).is_some()
    }

    fn config(&mut self, lang: &str) -> Option<&HighlightConfiguration> {
        self.configs.entry(lang.to_string()).or_insert_with(|| build_config(lang)).as_ref()
    }

    /// Highlight spans for a document, recomputed only when `version`
    /// changes. `key` identifies the document (e.g. its id).
    ///
    /// With `allow_recompute == false` a stale result is returned if one
    /// exists; front-ends use this to defer re-highlighting large files
    /// until typing pauses.
    pub fn highlights(&mut self, key: u64, version: u64, lang: &str, rope: &Rope, allow_recompute: bool) -> &[Span] {
        let cached = self.cache.get(&key);
        let fresh = cached.is_some_and(|c| c.version == version);
        if !fresh && (allow_recompute || cached.is_none()) {
            let spans = self.compute(lang, rope).unwrap_or_default();
            self.cache.insert(key, Cached { version, spans });
        }
        &self.cache[&key].spans
    }

    /// Whether the cached highlights for `key` are older than `version`.
    pub fn is_stale(&self, key: u64, version: u64) -> bool {
        self.cache.get(&key).is_some_and(|c| c.version != version)
    }

    pub fn forget(&mut self, key: u64) {
        self.cache.remove(&key);
    }

    fn compute(&mut self, lang: &str, rope: &Rope) -> Option<Vec<Span>> {
        if rope.len_bytes() > MAX_HIGHLIGHT_BYTES {
            return None;
        }
        let source = rope.to_string();
        // Borrow juggling: take the config out while highlighting.
        self.config(lang)?;
        let cfg = self.configs.get(lang)?.as_ref()?;
        let events = self.highlighter.highlight(cfg, source.as_bytes(), None, None, |_| None).ok()?;
        let mut stack: Vec<usize> = Vec::new();
        let mut spans = Vec::new();
        for ev in events {
            match ev.ok()? {
                HighlightEvent::HighlightStart(h) => stack.push(h.0),
                HighlightEvent::HighlightEnd => {
                    stack.pop();
                }
                HighlightEvent::Source { start, end } => {
                    if let Some(&h) = stack.last()
                        && end > start
                    {
                        spans.push(Span { start: rope.byte_to_char(start), end: rope.byte_to_char(end), highlight: h });
                    }
                }
            }
        }
        Some(spans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_languages() {
        assert_eq!(detect(Path::new("src/Main.java"), None), Some("java"));
        assert_eq!(detect(Path::new("app/main.py"), None), Some("python"));
        assert_eq!(detect(Path::new("x.component.ts"), None), Some("typescript"));
        assert_eq!(detect(Path::new("script"), Some("#!/usr/bin/env python3")), Some("python"));
        assert_eq!(detect(Path::new("CMakeLists.txt"), None), None);
    }

    #[test]
    fn all_grammars_build() {
        let mut eng = SyntaxEngine::new();
        for l in LANGUAGES {
            assert!(eng.supports(l.id), "grammar {} failed to build", l.id);
        }
    }

    #[test]
    fn highlights_java() {
        let mut eng = SyntaxEngine::new();
        let rope = Rope::from_str("public class A { // hi\n  String s = \"x\"; }");
        let spans = eng.highlights(1, 0, "java", &rope, true).to_vec();
        let kw = HIGHLIGHT_NAMES.iter().position(|n| *n == "keyword").unwrap();
        let comment = HIGHLIGHT_NAMES.iter().position(|n| *n == "comment").unwrap();
        assert!(spans.iter().any(|s| s.highlight == kw && s.start == 0));
        assert!(spans.iter().any(|s| s.highlight == comment));
    }
}
