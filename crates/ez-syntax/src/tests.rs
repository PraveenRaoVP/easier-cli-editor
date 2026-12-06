use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::*;

/// Ask for highlights until the worker has delivered `version`.
fn wait_spans(eng: &mut SyntaxEngine, key: u64, version: u64, lang: &str, rope: &Rope) -> Vec<Span> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let spans = eng.highlights(key, version, lang, rope).to_vec();
        if !eng.is_stale(key, version) {
            return spans;
        }
        assert!(Instant::now() < deadline, "worker did not deliver {lang} v{version}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Fold ranges arrive shortly after the highlights of the same version.
fn wait_fold_ranges(eng: &SyntaxEngine, key: u64, version: u64) -> Vec<(usize, usize)> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(f) = eng.fold_ranges(key, version) {
            return f;
        }
        assert!(Instant::now() < deadline, "no fold ranges for v{version}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn wait_folds(eng: &mut SyntaxEngine, key: u64, lang: &str, text: &str) -> Vec<(usize, usize)> {
    let rope = Rope::from_str(text);
    wait_spans(eng, key, 0, lang, &rope);
    wait_fold_ranges(eng, key, 0)
}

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
    let eng = SyntaxEngine::new();
    for l in LANGUAGES {
        assert!(eng.supports(l.id), "grammar {} failed to build", l.id);
    }
}

#[test]
fn fold_kinds_exist() {
    for l in LANGUAGES {
        let cfg = highlight::build_config(l.id).unwrap();
        let missing = fold::FoldKinds::missing(&cfg.language, l.id);
        assert!(missing.is_empty(), "{}: unknown node kinds {missing:?}", l.id);
    }
}

#[test]
fn highlights_java() {
    let mut eng = SyntaxEngine::new();
    let rope = Rope::from_str("public class A { // hi\n  String s = \"x\"; }");
    let spans = wait_spans(&mut eng, 1, 0, "java", &rope);
    let kw = HIGHLIGHT_NAMES.iter().position(|n| *n == "keyword").unwrap();
    let comment = HIGHLIGHT_NAMES.iter().position(|n| *n == "comment").unwrap();
    assert!(spans.iter().any(|s| s.highlight == kw && s.start == 0));
    assert!(spans.iter().any(|s| s.highlight == comment));
}

#[test]
fn worker_delivers_results_and_notifies() {
    let mut eng = SyntaxEngine::new();
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    eng.set_notifier(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let rope = Rope::from_str("fn main() { let x = \"hi\"; }\n");
    assert!(eng.highlights(7, 1, "rust", &rope).is_empty(), "first call cannot have results yet");
    assert!(eng.is_stale(7, 1));
    assert_eq!(eng.fold_ranges(7, 1), None);
    rx.recv_timeout(Duration::from_secs(20)).expect("notifier was not called");
    let spans = eng.highlights(7, 1, "rust", &rope).to_vec();
    assert!(!spans.is_empty());
    assert!(!eng.is_stale(7, 1));
    wait_fold_ranges(&eng, 7, 1);
    // An older version's spans are clamped to the current (shorter) text.
    let short = Rope::from_str("fn");
    let stale = eng.highlights(7, 2, "rust", &short).to_vec();
    assert!(eng.is_stale(7, 2));
    assert!(stale.iter().all(|s| s.end <= short.len_chars() && s.start < s.end));
    rx.recv_timeout(Duration::from_secs(20)).expect("notifier was not called");
    eng.highlights(7, 2, "rust", &short);
    assert_eq!(eng.fold_ranges(7, 1), None, "tree is newer than version 1 now");
    eng.forget(7);
    assert!(!eng.is_stale(7, 2));
}

#[test]
fn unsupported_and_huge_documents_get_nothing() {
    let mut eng = SyntaxEngine::new();
    let rope = Rope::from_str("hello");
    assert!(eng.highlights(1, 0, "cobol", &rope).is_empty());
    assert!(!eng.is_stale(1, 0));
    assert_eq!(eng.fold_ranges(1, 0), None);
    let big = Rope::from_str(&"x".repeat(MAX_HIGHLIGHT_BYTES + 1));
    assert!(eng.highlights(2, 0, "rust", &big).is_empty());
    assert!(!eng.is_stale(2, 0));
}

/// Apply successive edits under one key (incremental parses) and compare
/// each result with a fresh parse of the same text under a new key.
fn check_incremental(lang: &str, base: &str, edits: &[(&str, &str)]) {
    let mut inc = SyntaxEngine::new();
    let mut fresh = SyntaxEngine::new();
    let mut text = base.to_string();
    wait_spans(&mut inc, 1, 0, lang, &Rope::from_str(&text));
    for (v, (from, to)) in edits.iter().enumerate() {
        let v = v as u64 + 1;
        assert!(text.contains(from), "{from:?} not in text");
        text = text.replacen(from, to, 1);
        let rope = Rope::from_str(&text);
        let a = wait_spans(&mut inc, 1, v, lang, &rope);
        let b = wait_spans(&mut fresh, 100 + v, 0, lang, &rope);
        assert_eq!(a, b, "{lang}: spans differ after edit {v} ({from:?} -> {to:?})");
        assert_eq!(
            wait_fold_ranges(&inc, 1, v),
            wait_fold_ranges(&fresh, 100 + v, 0),
            "{lang}: folds differ after edit {v}"
        );
        assert!(a.iter().all(|s| s.end <= rope.len_chars()));
    }
}

#[test]
fn incremental_reparse_matches_fresh_parse() {
    check_incremental(
        "rust",
        include_str!("lib.rs"),
        &[
            ("pub fn language_info", "pub fn lang_info"),
            ("struct Cached {", "struct Cached { é: u8,"),
            ("é: u8,", "è: u8, /* x"),
            ("/* x", ""),
            ("const MAX_HIGHLIGHT_BYTES", "// const MAX_HIGHLIGHT_BYTES"),
            ("fn detect(", "fn detect(\"unterminated"),
            ("\"unterminated", ""),
        ],
    );
    check_incremental(
        "python",
        "import os\nimport sys\n\nclass A:\n    def f(self, x):\n        return {\n            'a': 1,\n        }\n",
        &[("return", "if x:\n            return"), ("'a': 1", "'a': \"\"\"doc\n\"\"\""), ("import sys\n", "")],
    );
}

/// Random small edits with syntax-sensitive characters; after each one the
/// incrementally re-parsed and partially re-highlighted result must equal a
/// fresh parse.
fn check_random_edits(lang: &str, base: &str, steps: u64) {
    let mut inc = SyntaxEngine::new();
    let mut fresh = SyntaxEngine::new();
    let mut rope = Rope::from_str(base);
    wait_spans(&mut inc, 1, 0, lang, &rope);
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut rand = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let pieces = ["\"", "/*", "*/", "{", "}", "\n", "//", "'", "x", "é", "(", "#", "`", "<a>", "  "];
    for v in 1..=steps {
        let at = rand(rope.len_chars() + 1);
        if rand(3) == 0 && rope.len_chars() > 0 {
            let at = at.min(rope.len_chars() - 1);
            let n = (1 + rand(4)).min(rope.len_chars() - at);
            rope.remove(at..at + n);
        } else {
            rope.insert(at, pieces[rand(pieces.len())]);
        }
        let a = wait_spans(&mut inc, 1, v, lang, &rope);
        let b = wait_spans(&mut fresh, 1000 + v, 0, lang, &rope);
        assert_eq!(a, b, "{lang}: spans differ after random edit {v}");
        fresh.forget(1000 + v);
    }
}

#[test]
fn random_edits_match_fresh_parse() {
    check_random_edits("rust", include_str!("highlight.rs"), 60);
    check_random_edits("c", "#include <x.h>\n/* c */\nint main(void) {\n  char *s = \"a\\n\";\n  return 0;\n}\n", 60);
    check_random_edits("javascript", "const a = `x${b}y`;\nfunction f(a) {\n  return <div>{a}</div>; // c\n}\n", 60);
    check_random_edits("markdown", "# T\n\ntext *em*\n\n```\ncode\n```\n- a\n- b\n", 40);
    check_random_edits("python", "def f(x):\n    '''doc'''\n    return {'a': x}  # c\n", 60);
}

#[test]
fn rust_fold_ranges() {
    let src = "\
use std::fmt;
use std::io;

/// Doc line one
/// Doc line two
pub struct P {
    x: i32,
}

impl P {
    fn new(
        x: i32,
    ) -> Self {
        let v = vec![
            1,
        ];
        if x > 0 {
            P { x }
        } else {
            P { x: 0 }
        }
    }
}
/* a
   block comment */
";
    let mut eng = SyntaxEngine::new();
    let folds = wait_folds(&mut eng, 1, "rust", src);
    assert_eq!(
        folds,
        vec![
            (0, 1),   // use run
            (3, 4),   // doc comment run
            (5, 6),   // struct fields; `}` stays visible
            (9, 21),  // impl body
            (10, 11), // multi-line parameters; `) -> Self {` stays visible
            (12, 20), // fn body
            (13, 14), // vec![ ... ];
            (16, 17), // if branch
            (18, 19), // else branch
            (23, 24), // block comment
        ]
    );
}

#[test]
fn python_fold_ranges() {
    let src = "\
import os
from sys import (
    argv,
)

class A:
    \"\"\"Doc
    string.\"\"\"

    def f(self, x):
        if x:
            return [
                1,
            ]
        else:
            pass
";
    let mut eng = SyntaxEngine::new();
    let folds = wait_folds(&mut eng, 1, "python", src);
    assert_eq!(
        folds,
        vec![
            (0, 3),   // imports, including the multi-line one
            (5, 15),  // class body
            (6, 7),   // docstring
            (9, 15),  // def body
            (10, 13), // if branch
            (11, 12), // list; `]` stays visible
            (14, 15), // else branch
        ]
    );
}

#[test]
fn json_and_c_fold_ranges() {
    let mut eng = SyntaxEngine::new();
    assert_eq!(wait_folds(&mut eng, 1, "json", "{\n  \"a\": [\n    1\n  ]\n}\n"), vec![(0, 3), (1, 2)]);
    let c = "#include <a.h>\n#include <b.h>\nint main(void)\n{\n    return 0;\n}\n";
    assert_eq!(wait_folds(&mut eng, 2, "c", c), vec![(0, 1), (3, 4)]);
}

/// Spans from the reference implementation, tree-sitter-highlight.
fn reference_spans(lang: &str, text: &str) -> Vec<Span> {
    use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};
    let js = tree_sitter_javascript::HIGHLIGHT_QUERY;
    let jsx = tree_sitter_javascript::JSX_HIGHLIGHT_QUERY;
    let ts = tree_sitter_typescript::HIGHLIGHTS_QUERY;
    let (l, q): (tree_sitter::Language, String) = match lang {
        "rust" => (tree_sitter_rust::LANGUAGE.into(), tree_sitter_rust::HIGHLIGHTS_QUERY.into()),
        "java" => (tree_sitter_java::LANGUAGE.into(), tree_sitter_java::HIGHLIGHTS_QUERY.into()),
        "python" => (tree_sitter_python::LANGUAGE.into(), tree_sitter_python::HIGHLIGHTS_QUERY.into()),
        "php" => (tree_sitter_php::LANGUAGE_PHP.into(), tree_sitter_php::HIGHLIGHTS_QUERY.into()),
        "javascript" => (tree_sitter_javascript::LANGUAGE.into(), format!("{jsx}\n{js}")),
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
        _ => unreachable!(),
    };
    let mut cfg = HighlightConfiguration::new(l, lang, &q, "", "").unwrap();
    cfg.configure(HIGHLIGHT_NAMES);
    let rope = Rope::from_str(text);
    let mut hl = Highlighter::new();
    let mut stack = Vec::new();
    let mut spans = Vec::new();
    for ev in hl.highlight(&cfg, text.as_bytes(), None, None, |_| None).unwrap() {
        match ev.unwrap() {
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
    // Our spans merge touching runs of the same highlight.
    highlight::merge_adjacent(&mut spans);
    spans
}

#[test]
fn matches_tree_sitter_highlight() {
    let samples: &[(&str, &str)] = &[
        ("rust", include_str!("lib.rs")),
        ("rust", include_str!("tests.rs")),
        (
            "java",
            "package a.b;\nimport java.util.List;\n@Deprecated\npublic class A<T> extends B implements C {\n  \
             static final int MAX = 3; // c\n  /** doc */\n  public A(int x) { super(x); this.y = \"s\" + 'c'; }\n  \
             void f() { List<String> l = new ArrayList<>(); for (var s : l) System.out.println(s.length()); }\n}\n",
        ),
        (
            "python",
            "import os\n@dec\nclass A(B):\n    \"\"\"Doc.\"\"\"\n    X = 1\n    def f(self, x: int = None) -> str:\n        \
             return f\"{x!r}\" if True else print(len(self.y), CONST, __name__)\n",
        ),
        (
            "javascript",
            "import x from 'y';\nconst A = 1, b = `t${a}`;\nclass C extends D { #p = 2; get q() { return this.#p } }\n\
             function f(a, ...r) { /re+/g.test(a); return <div className=\"x\">{a}</div>; }\n",
        ),
        ("tsx", "interface I { a?: number }\ntype T = keyof I;\nenum E { A = 1 }\nconst f = <T,>(x: T): T => x;\n"),
        (
            "c",
            "#include <stdio.h>\n#define N 3\ntypedef struct { int a; } S;\nint main(int argc, char **argv) {\n  \
             printf(\"%d\\n\", N); return NULL == 0 ? true : false;\n}\n",
        ),
        (
            "cpp",
            "namespace n { template <class T> class A : public B { public: A() = default; }; }\nauto x = std::vector<int>{1};\n",
        ),
        ("json", "{\"a\": [1, 2.5, true, null, \"s\\n\"]}\n"),
        ("yaml", "a: 1\nb:\n  - \"x\"\n  - y # c\n&anchor c: *ref\n"),
        ("html", "<!DOCTYPE html>\n<div class=\"a\"><!-- c --><p>hi &amp; bye</p></div>\n"),
        ("css", "@media screen { .a > #b:hover { color: #fff !important; margin: 1px calc(2em + 3%); } }\n"),
        ("bash", "#!/bin/bash\nfor f in *.txt; do echo \"$f ${x:-y}\" | grep -v foo > /dev/null; done\nexport A=1\n"),
        ("markdown", "# Title\n\nSome *text*.\n\n```rust\nfn x() {}\n```\n\n- item\n> quote\n"),
        (
            "php",
            "<?php\nnamespace A;\nclass B { public function c(int $d): ?string { return $this->e ?? \"f{$d}\"; } }\n",
        ),
    ];
    let mut eng = SyntaxEngine::new();
    for (i, (lang, text)) in samples.iter().enumerate() {
        let rope = Rope::from_str(text);
        let ours = wait_spans(&mut eng, i as u64, 0, lang, &rope);
        let reference = reference_spans(lang, text);
        assert!(!reference.is_empty(), "{lang}: reference produced nothing");
        if ours != reference {
            let first =
                ours.iter().zip(&reference).position(|(a, b)| a != b).unwrap_or(ours.len().min(reference.len()));
            let show =
                |s: Option<&Span>| s.map(|s| (rope.slice(s.start..s.end).to_string(), HIGHLIGHT_NAMES[s.highlight]));
            panic!(
                "{lang}: spans differ at #{first}: ours {:?} {:?}, reference {:?} {:?}",
                ours.get(first),
                show(ours.get(first)),
                reference.get(first),
                show(reference.get(first))
            );
        }
    }
}

#[test]
fn syntax_errors_detect_and_clear() {
    let mut eng = SyntaxEngine::new();
    let bad = Rope::from_str("fn main() {\n    let x = ;\n}\n");
    wait_spans(&mut eng, 1, 0, "rust", &bad);
    let errs = eng.errors(1, bad.len_chars());
    assert!(!errs.is_empty(), "expected syntax error in broken rust");
    let fixed = Rope::from_str("fn main() {\n    let x = 1;\n}\n");
    wait_spans(&mut eng, 1, 1, "rust", &fixed);
    assert!(eng.errors(1, fixed.len_chars()).is_empty());

    let bad_json = Rope::from_str("{\"a\": }");
    wait_spans(&mut eng, 2, 0, "json", &bad_json);
    assert!(!eng.errors(2, bad_json.len_chars()).is_empty());

    let bad_py = Rope::from_str("def f(\n    pass\n");
    wait_spans(&mut eng, 3, 0, "python", &bad_py);
    assert!(!eng.errors(3, bad_py.len_chars()).is_empty());
}

/// `EZ_BIG=file.c cargo test --release -p ez-syntax timing -- --ignored --nocapture`
#[test]
#[ignore]
fn timing_big_file() {
    let text = std::fs::read_to_string(std::env::var("EZ_BIG").unwrap()).unwrap();
    let mut rope = Rope::from_str(&text);
    let mut eng = SyntaxEngine::new();
    let t = Instant::now();
    wait_spans(&mut eng, 1, 0, "c", &rope);
    eprintln!("first highlight {:?}", t.elapsed());
    for v in 1..=5u64 {
        rope.insert(rope.len_chars() / 2 + v as usize * 1000, "/* x */");
        let t = Instant::now();
        wait_spans(&mut eng, 1, v, "c", &rope);
        let hl = t.elapsed();
        wait_fold_ranges(&eng, 1, v);
        eprintln!("edit {v}: highlights after {hl:?}, folds after {:?}", t.elapsed());
    }
}
