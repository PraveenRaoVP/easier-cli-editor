//! Highlighting a parsed tree with the language's highlights query.
//!
//! This reproduces what `tree_sitter_highlight` does for a single layer
//! (no injections, no locals), but runs over an existing — possibly
//! incrementally re-parsed — [`Tree`] and reads text straight from the rope:
//!
//! * captures are visited in the order the query cursor yields them;
//! * when several patterns capture the *same* node, the last one in the query
//!   wins (tree-sitter-highlight 0.27 consumes the later captures for that
//!   node and keeps the final one), and the losing matches are removed so
//!   their other captures do not show up later;
//! * nested captures form a stack, so the innermost highlight colours its
//!   range and the outer one resumes after it;
//! * `#eq?`, `#match?`, `#any-of?` (and their `not-` forms) are evaluated by
//!   the query cursor; `#set!` and `#is-not? local` only matter for locals
//!   tracking, which is not configured, so they are ignored.
//!
//! The one deliberate difference: touching spans with the same highlight are
//! merged, so a partial re-highlight spliced into older spans yields exactly
//! what a full pass would.

use std::collections::HashSet;
use std::ops::Range;

use ropey::Rope;
use tree_sitter::{Language, Node, Query, QueryCursor, QueryMatch, StreamingIterator, Tree};

use crate::fold::FoldKinds;
use crate::{HIGHLIGHT_NAMES, Span, SyntaxError};

/// Everything the worker needs for one language.
pub(crate) struct LangConfig {
    pub language: Language,
    pub query: Query,
    /// Capture index -> index into [`HIGHLIGHT_NAMES`].
    pub highlight_indices: Vec<Option<usize>>,
    pub folds: FoldKinds,
}

pub(crate) fn build_config(id: &str) -> Option<LangConfig> {
    let js = tree_sitter_javascript::HIGHLIGHT_QUERY;
    let jsx = tree_sitter_javascript::JSX_HIGHLIGHT_QUERY;
    let ts = tree_sitter_typescript::HIGHLIGHTS_QUERY;
    let (language, source): (Language, String) = match id {
        "rust" => (tree_sitter_rust::LANGUAGE.into(), tree_sitter_rust::HIGHLIGHTS_QUERY.into()),
        "java" => (tree_sitter_java::LANGUAGE.into(), tree_sitter_java::HIGHLIGHTS_QUERY.into()),
        "python" => (tree_sitter_python::LANGUAGE.into(), tree_sitter_python::HIGHLIGHTS_QUERY.into()),
        "php" => (tree_sitter_php::LANGUAGE_PHP.into(), tree_sitter_php::HIGHLIGHTS_QUERY.into()),
        "javascript" | "jsx" => (tree_sitter_javascript::LANGUAGE.into(), format!("{jsx}\n{js}")),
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
    let query = Query::new(&language, &source).ok()?;
    let highlight_indices = query.capture_names().iter().map(|c| resolve_capture(c)).collect();
    let folds = FoldKinds::new(&language, id);
    Some(LangConfig { language, query, highlight_indices, folds })
}

/// Map a capture name such as `function.method.call` to the recognised name
/// with the most dot-separated parts that all occur in it (the rule of
/// `HighlightConfiguration::configure`).
fn resolve_capture(capture: &str) -> Option<usize> {
    let parts: Vec<&str> = capture.split('.').collect();
    let mut best = None;
    let mut best_len = 0;
    for (i, name) in HIGHLIGHT_NAMES.iter().enumerate() {
        let mut len = 0;
        let mut all = true;
        for part in name.split('.') {
            len += 1;
            if !parts.contains(&part) {
                all = false;
                break;
            }
        }
        if all && len > best_len {
            best = Some(i);
            best_len = len;
        }
    }
    best
}

#[derive(Clone, Copy)]
struct Cap<'t> {
    node: Node<'t>,
    index: u32,
    match_id: u32,
}

/// A peekable view of the cursor's captures that can drop whole matches.
struct Captures<'t, S> {
    inner: S,
    peeked: Option<Cap<'t>>,
    removed: HashSet<u32>,
}

impl<'q, 't: 'q, S: StreamingIterator<Item = (QueryMatch<'q, 't>, usize)>> Captures<'t, S> {
    fn pull(&mut self) -> Option<Cap<'t>> {
        loop {
            let (m, i) = self.inner.next()?;
            if self.removed.contains(&m.id()) {
                continue;
            }
            let c = m.captures()[*i];
            return Some(Cap { node: c.node, index: c.index, match_id: m.id() });
        }
    }

    fn peek(&mut self) -> Option<Cap<'t>> {
        if self.peeked.is_none() {
            self.peeked = self.pull();
        }
        self.peeked
    }

    fn next(&mut self) -> Option<Cap<'t>> {
        self.peeked.take().or_else(|| self.pull())
    }

    fn remove(&mut self, match_id: u32) {
        self.removed.insert(match_id);
    }
}

/// Highlight spans (char offsets, sorted, non-overlapping, adjacent spans
/// with the same highlight merged) for `tree`, which must be a parse of
/// `rope`. With `range` (bytes) only captures touching it are visited and the
/// result is clipped to it.
pub(crate) fn highlight(cfg: &LangConfig, tree: &Tree, rope: &Rope, range: Option<Range<usize>>) -> Vec<Span> {
    let len = rope.len_bytes();
    let text = |node: Node| {
        let s = rope.byte_to_char(node.start_byte().min(len));
        let e = rope.byte_to_char(node.end_byte().min(len)).max(s);
        rope.slice(s..e).chunks()
    };
    let mut cursor = QueryCursor::new();
    let (lo, hi) = match &range {
        Some(r) => {
            cursor.set_byte_range(r.clone());
            (r.start, r.end)
        }
        None => (0, usize::MAX),
    };
    let inner = cursor.captures(&cfg.query, tree.root_node(), text);
    let mut caps = Captures { inner, peeked: None, removed: HashSet::new() };

    // Byte-offset spans first; converted to chars at the end.
    let mut out: Vec<(usize, usize, usize)> = Vec::new();
    let mut offset = 0usize;
    let mut stack: Vec<(usize, usize)> = Vec::new(); // (end byte, highlight)
    let mut emit = |offset: &mut usize, to: usize, stack: &[(usize, usize)]| {
        if *offset < to {
            if let Some(&(_, h)) = stack.last() {
                out.push((*offset, to, h));
            }
            *offset = to;
        }
    };

    loop {
        let Some(next) = caps.peek() else {
            while let Some(&(end, _)) = stack.last() {
                emit(&mut offset, end, &stack);
                stack.pop();
            }
            break;
        };
        let range = next.node.byte_range();
        // Close any highlight that ends before this capture starts.
        if let Some(&(end, _)) = stack.last()
            && end <= range.start
        {
            emit(&mut offset, end, &stack);
            stack.pop();
            continue;
        }
        let mut cap = caps.next().expect("peeked");
        // Later patterns for the same node replace earlier ones.
        while let Some(following) = caps.peek()
            && following.node == cap.node
        {
            caps.next();
            caps.remove(cap.match_id);
            cap = following;
        }
        if let Some(h) = cfg.highlight_indices.get(cap.index as usize).copied().flatten() {
            emit(&mut offset, range.start, &stack);
            stack.push((range.end, h));
        }
    }

    let mut spans: Vec<Span> = out
        .into_iter()
        .filter_map(|(s, e, h)| {
            let (s, e) = (s.max(lo).min(len), e.min(hi).min(len));
            let (s, e) = (rope.byte_to_char(s), rope.byte_to_char(e));
            (e > s).then_some(Span { start: s, end: e, highlight: h })
        })
        .collect();
    merge_adjacent(&mut spans);
    spans
}

/// Join touching spans with the same highlight, so results do not depend
/// on where a partial re-highlight was cut.
pub(crate) fn merge_adjacent(spans: &mut Vec<Span>) {
    spans.dedup_by(|cur, prev| {
        if prev.end == cur.start && prev.highlight == cur.highlight {
            prev.end = cur.end;
            true
        } else {
            false
        }
    });
}

const MAX_SYNTAX_ERRORS: usize = 100;

/// Collect tree-sitter `ERROR` and `MISSING` nodes as char-range diagnostics.
pub(crate) fn collect_errors(tree: &Tree, rope: &Rope) -> Vec<SyntaxError> {
    let root = tree.root_node();
    if !root.has_error() {
        return Vec::new();
    }
    let len = rope.len_bytes();
    let mut out: Vec<SyntaxError> = Vec::new();
    let mut cursor = root.walk();
    'walk: loop {
        let node = cursor.node();
        let descend = if node.is_missing() {
            let s = rope.byte_to_char(node.start_byte().min(len));
            let kind = node.kind().lines().next().unwrap_or("token");
            if out.last().is_none_or(|prev| prev.start != s) {
                out.push(SyntaxError { start: s, end: s, message: format!("Syntax error: missing {kind}") });
            }
            false
        } else if node.is_error() {
            let s = rope.byte_to_char(node.start_byte().min(len));
            let raw_e = rope.byte_to_char(node.end_byte().min(len)).max(s);
            let line = rope.char_to_line(s);
            let line_end = if line + 1 < rope.len_lines() {
                rope.line_to_char(line + 1).saturating_sub(1).max(s)
            } else {
                rope.len_chars()
            };
            let e = raw_e.min(line_end);
            if out.last().is_none_or(|prev| prev.start != s) {
                out.push(SyntaxError { start: s, end: e, message: "Syntax error".to_string() });
            }
            false
        } else {
            node.has_error()
        };

        if out.len() >= MAX_SYNTAX_ERRORS {
            break;
        }
        if descend && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    out
}
