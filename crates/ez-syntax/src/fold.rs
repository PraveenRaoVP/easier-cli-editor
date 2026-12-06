//! Fold ranges from the syntax tree.
//!
//! None of the bundled grammars ship a `folds.scm`, so folds come from a
//! per-language list of node kinds that represent blocks (bodies, object and
//! array literals, argument and parameter lists, multi-line comments ...),
//! plus runs of consecutive single-line comments and of import statements.
//!
//! A range is `(header, last)`, 0-based rope lines, inclusive, with
//! `last > header`; folding it keeps `header` visible and hides
//! `header + 1 ..= last`. The header is the node's first line (for Python's
//! `block`, which starts after the colon, the line of the statement that owns
//! it). The last line is the node's last line, except that when the node
//! ends with a closing token (`}`, `)`, `]`, `fi`, `done`, `#endif`, an HTML
//! end tag ...) that is the first thing on its line, that line stays visible:
//! `last = end_line - 1`, matching what indentation folding does for brace
//! languages. Only one range is kept per header line (the largest).

use ropey::Rope;
use tree_sitter::{Language, Node, Tree};

/// Node kinds of interest for one language, indexed by kind id.
pub(crate) struct FoldKinds {
    /// Nodes that fold from their own first line.
    nodes: Vec<bool>,
    /// Nodes whose header is their parent's first line.
    from_parent: Vec<bool>,
    comments: Vec<bool>,
    imports: Vec<bool>,
}

struct Lists {
    nodes: &'static [&'static str],
    from_parent: &'static [&'static str],
    imports: &'static [&'static str],
}

const C_NODES: &[&str] = &[
    "compound_statement",
    "field_declaration_list",
    "enumerator_list",
    "initializer_list",
    "argument_list",
    "parameter_list",
    "preproc_if",
    "preproc_ifdef",
    "preproc_function_def",
];
const CPP_NODES: &[&str] = &[
    "compound_statement",
    "field_declaration_list",
    "enumerator_list",
    "initializer_list",
    "argument_list",
    "parameter_list",
    "preproc_if",
    "preproc_ifdef",
    "preproc_function_def",
    "declaration_list",
    "requirement_seq",
];
const JS_NODES: &[&str] = &[
    "statement_block",
    "class_body",
    "object",
    "array",
    "arguments",
    "formal_parameters",
    "object_pattern",
    "array_pattern",
    "switch_body",
    "template_string",
    "jsx_element",
    "named_imports",
];
const TS_NODES: &[&str] = &[
    "statement_block",
    "class_body",
    "object",
    "array",
    "arguments",
    "formal_parameters",
    "object_pattern",
    "array_pattern",
    "switch_body",
    "template_string",
    "named_imports",
    "object_type",
    "interface_body",
    "enum_body",
];
const TSX_NODES: &[&str] = &[
    "statement_block",
    "class_body",
    "object",
    "array",
    "arguments",
    "formal_parameters",
    "object_pattern",
    "array_pattern",
    "switch_body",
    "template_string",
    "named_imports",
    "object_type",
    "interface_body",
    "enum_body",
    "jsx_element",
];

fn lists(id: &str) -> Lists {
    let (nodes, from_parent, imports): (&'static [&'static str], &'static [&'static str], &'static [&'static str]) =
        match id {
            "rust" => (
                &[
                    "block",
                    "declaration_list",
                    "field_declaration_list",
                    "ordered_field_declaration_list",
                    "enum_variant_list",
                    "match_block",
                    "macro_definition",
                    "token_tree",
                    "use_list",
                    "arguments",
                    "parameters",
                    "array_expression",
                    "tuple_expression",
                    "field_initializer_list",
                    "string_literal",
                    "raw_string_literal",
                ],
                &[],
                &["use_declaration", "extern_crate_declaration"],
            ),
            "c" => (C_NODES, &[], &["preproc_include"]),
            "cpp" => (CPP_NODES, &[], &["preproc_include", "using_declaration"]),
            "java" => (
                &[
                    "block",
                    "class_body",
                    "interface_body",
                    "enum_body",
                    "annotation_type_body",
                    "constructor_body",
                    "switch_block",
                    "array_initializer",
                    "element_value_array_initializer",
                    "argument_list",
                    "formal_parameters",
                    "module_body",
                ],
                &[],
                &["import_declaration"],
            ),
            "python" => (
                &[
                    "dictionary",
                    "list",
                    "tuple",
                    "set",
                    "argument_list",
                    "parameters",
                    "string",
                    "list_comprehension",
                    "dictionary_comprehension",
                    "set_comprehension",
                    "generator_expression",
                ],
                &["block"],
                &["import_statement", "import_from_statement", "future_import_statement"],
            ),
            "javascript" | "jsx" => (JS_NODES, &[], &["import_statement"]),
            "typescript" => (TS_NODES, &[], &["import_statement"]),
            "tsx" => (TSX_NODES, &[], &["import_statement"]),
            "php" => (
                &[
                    "compound_statement",
                    "declaration_list",
                    "enum_declaration_list",
                    "switch_block",
                    "array_creation_expression",
                    "arguments",
                    "formal_parameters",
                ],
                &[],
                &["namespace_use_declaration"],
            ),
            "json" => (&["object", "array"], &[], &[]),
            "yaml" => (&["block_mapping_pair", "block_sequence_item", "flow_mapping", "flow_sequence"], &[], &[]),
            "html" => (&["element", "script_element", "style_element"], &[], &[]),
            "css" => (&["block"], &[], &["import_statement"]),
            "bash" => (
                &["compound_statement", "do_group", "if_statement", "case_statement", "case_item", "subshell"],
                &[],
                &[],
            ),
            "markdown" => (&["section", "fenced_code_block", "block_quote", "list", "html_block"], &[], &[]),
            _ => (&[], &[], &[]),
        };
    Lists { nodes, from_parent, imports }
}

impl FoldKinds {
    pub(crate) fn new(language: &Language, id: &str) -> Self {
        let l = lists(id);
        let count = language.node_kind_count();
        let mut k = FoldKinds {
            nodes: vec![false; count],
            from_parent: vec![false; count],
            comments: vec![false; count],
            imports: vec![false; count],
        };
        for i in 0..count {
            let kid = i as u16;
            if !language.node_kind_is_named(kid) {
                continue;
            }
            let Some(name) = language.node_kind_for_id(kid) else { continue };
            k.nodes[i] = l.nodes.contains(&name);
            k.from_parent[i] = l.from_parent.contains(&name);
            k.imports[i] = l.imports.contains(&name);
            k.comments[i] = name.contains("comment");
        }
        k
    }

    fn get(v: &[bool], node: Node) -> bool {
        v.get(node.kind_id() as usize).copied().unwrap_or(false)
    }

    /// Kind names that were asked for but do not exist in the grammar.
    #[cfg(test)]
    pub(crate) fn missing(language: &Language, id: &str) -> Vec<&'static str> {
        let l = lists(id);
        let count = language.node_kind_count();
        let exists = |n: &str| {
            (0..count).any(|i| language.node_kind_is_named(i as u16) && language.node_kind_for_id(i as u16) == Some(n))
        };
        l.nodes.iter().chain(l.from_parent).chain(l.imports).copied().filter(|n| !exists(n)).collect()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum RunKind {
    Comment,
    Import,
}

struct Run {
    kind: RunKind,
    first: usize,
    last: usize,
}

struct Level {
    parent_start: usize,
    run: Option<Run>,
}

fn line_of(rope: &Rope, byte: usize) -> usize {
    rope.byte_to_line(byte.min(rope.len_bytes()))
}

/// Last line of a node (a trailing newline belongs to the line it ends).
fn end_line(rope: &Rope, node: Node) -> usize {
    let end = node.end_byte();
    line_of(rope, if end > node.start_byte() { end - 1 } else { end })
}

/// Whether only whitespace precedes `byte` on its line.
fn starts_line(rope: &Rope, byte: usize) -> bool {
    let byte = byte.min(rope.len_bytes());
    let line = rope.byte_to_line(byte);
    let s = rope.line_to_char(line);
    let e = rope.byte_to_char(byte);
    rope.slice(s..e.max(s)).chars().all(char::is_whitespace)
}

/// Whether `node` ends with a closing token that starts its last line.
fn ends_with_closer(rope: &Rope, node: Node, last_line: usize) -> bool {
    let n = node.child_count();
    if n == 0 {
        return false;
    }
    let Some(last) = node.child(n - 1) else { return false };
    if last.is_missing() || last.start_byte() == last.end_byte() {
        return false;
    }
    let closer_kind = !last.is_named() || last.kind().ends_with("end_tag") || last.kind() == "jsx_closing_element";
    closer_kind && line_of(rope, last.start_byte()) == last_line && starts_line(rope, last.start_byte())
}

fn flush(run: Option<Run>, out: &mut Vec<(usize, usize)>) {
    if let Some(r) = run
        && r.last > r.first
    {
        out.push((r.first, r.last));
    }
}

fn visit(node: Node, level: &mut Level, kinds: &FoldKinds, rope: &Rope, out: &mut Vec<(usize, usize)>) {
    if !node.is_named() {
        return;
    }
    let is_comment = FoldKinds::get(&kinds.comments, node);
    let is_import = FoldKinds::get(&kinds.imports, node);
    let is_node = FoldKinds::get(&kinds.nodes, node);
    let from_parent = FoldKinds::get(&kinds.from_parent, node);
    if !(is_comment || is_import || is_node || from_parent) {
        flush(level.run.take(), out);
        return;
    }
    let first = line_of(rope, node.start_byte());
    let last = end_line(rope, node);

    // Runs of single-line comments (on lines of their own) and of imports.
    let run_kind = if is_import {
        Some(RunKind::Import)
    } else if is_comment && first == last && starts_line(rope, node.start_byte()) {
        Some(RunKind::Comment)
    } else {
        None
    };
    match run_kind {
        Some(kind) => match &mut level.run {
            Some(r) if r.kind == kind && first <= r.last + 1 => r.last = r.last.max(last),
            _ => {
                flush(level.run.take(), out);
                level.run = Some(Run { kind, first, last });
            }
        },
        None => flush(level.run.take(), out),
    }

    if is_node || from_parent || (is_comment && last > first) {
        let header = if from_parent { line_of(rope, level.parent_start) } else { first };
        let mut end = last;
        if end > header && ends_with_closer(rope, node, last) {
            end -= 1;
        }
        if end > header {
            out.push((header, end));
        }
    }
}

/// All fold ranges of `tree` (a parse of `rope`), sorted by header line.
pub(crate) fn fold_ranges(kinds: &FoldKinds, tree: &Tree, rope: &Rope) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut cursor = tree.walk();
    let mut stack = vec![Level { parent_start: 0, run: None }];
    'walk: loop {
        let node = cursor.node();
        if let Some(level) = stack.last_mut() {
            visit(node, level, kinds, rope, &mut out);
        }
        if cursor.goto_first_child() {
            stack.push(Level { parent_start: node.start_byte(), run: None });
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                continue 'walk;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
            if let Some(level) = stack.pop() {
                flush(level.run, &mut out);
            }
        }
    }
    while let Some(level) = stack.pop() {
        flush(level.run, &mut out);
    }
    // One range per header: the largest.
    out.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    out.dedup_by_key(|r| r.0);
    out
}
