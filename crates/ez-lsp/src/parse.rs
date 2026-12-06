//! Parsing of LSP JSON shapes into the crate's types.

use serde_json::Value;

use crate::position::units_to_chars;
use crate::uri::uri_to_path;
use crate::{
    CodeAction, CompletionItem, Diagnostic, Location, LspPosition, LspRange, PositionEncoding, Severity, SignatureHelp,
    TextEdit, WorkspaceEdit,
};

/// Maximum number of completion items returned.
pub const MAX_COMPLETION_ITEMS: usize = 200;

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

pub fn parse_position(v: &Value) -> Option<LspPosition> {
    Some(LspPosition { line: v.get("line")?.as_u64()? as u32, character: v.get("character")?.as_u64()? as u32 })
}

pub fn parse_range(v: &Value) -> Option<LspRange> {
    Some(LspRange { start: parse_position(v.get("start")?)?, end: parse_position(v.get("end")?)? })
}

pub fn position_json(p: LspPosition) -> Value {
    serde_json::json!({ "line": p.line, "character": p.character })
}

pub fn range_json(r: LspRange) -> Value {
    serde_json::json!({ "start": position_json(r.start), "end": position_json(r.end) })
}

pub fn parse_text_edit(v: &Value) -> Option<TextEdit> {
    Some(TextEdit { range: parse_range(v.get("range")?)?, new_text: str_field(v, "newText")? })
}

fn parse_text_edits(v: Option<&Value>) -> Vec<TextEdit> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(parse_text_edit).collect()).unwrap_or_default()
}

pub fn parse_text_edit_list(v: &Value) -> Vec<TextEdit> {
    parse_text_edits(Some(v))
}

pub fn parse_diagnostic(v: &Value) -> Option<Diagnostic> {
    let severity = match v.get("severity").and_then(Value::as_u64) {
        Some(2) => Severity::Warning,
        Some(3) => Severity::Information,
        Some(4) => Severity::Hint,
        _ => Severity::Error,
    };
    let code = match v.get("code") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    Some(Diagnostic {
        range: parse_range(v.get("range")?)?,
        severity,
        message: str_field(v, "message")?,
        source: str_field(v, "source"),
        code,
    })
}

/// Flatten `MarkedString | MarkedString[] | MarkupContent` (or a plain string) into text.
pub fn flatten_markup(v: &Value) -> Option<String> {
    let text = match v {
        Value::Null => return None,
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            items.iter().filter_map(flatten_markup).filter(|s| !s.trim().is_empty()).collect::<Vec<_>>().join("\n\n")
        }
        Value::Object(o) => {
            let value = o.get("value").and_then(Value::as_str).unwrap_or_default();
            match o.get("language").and_then(Value::as_str) {
                Some(lang) => format!("```{lang}\n{value}\n```"),
                None => value.to_string(),
            }
        }
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

pub fn parse_hover(v: &Value) -> Option<String> {
    flatten_markup(v.get("contents")?)
}

fn parse_location(v: &Value) -> Option<Location> {
    if let Some(uri) = v.get("targetUri").and_then(Value::as_str) {
        let range = v.get("targetSelectionRange").or_else(|| v.get("targetRange")).and_then(parse_range)?;
        return Some(Location { path: uri_to_path(uri)?, range });
    }
    Some(Location { path: uri_to_path(v.get("uri")?.as_str()?)?, range: parse_range(v.get("range")?)? })
}

/// `Location | Location[] | LocationLink[] | null`.
pub fn parse_locations(v: &Value) -> Vec<Location> {
    match v {
        Value::Array(a) => a.iter().filter_map(parse_location).collect(),
        Value::Object(_) => parse_location(v).into_iter().collect(),
        _ => Vec::new(),
    }
}

pub fn completion_kind_name(kind: u64) -> Option<&'static str> {
    const NAMES: [&str; 25] = [
        "Text",
        "Method",
        "Function",
        "Constructor",
        "Field",
        "Variable",
        "Class",
        "Interface",
        "Module",
        "Property",
        "Unit",
        "Value",
        "Enum",
        "Keyword",
        "Snippet",
        "Color",
        "File",
        "Reference",
        "Folder",
        "EnumMember",
        "Constant",
        "Struct",
        "Event",
        "Operator",
        "TypeParameter",
    ];
    NAMES.get((kind as usize).checked_sub(1)?).copied()
}

/// Strip snippet syntax: `$1`, `$0` and variables vanish, `${1:foo}` becomes `foo`, `${1|a,b|}` becomes `a`,
/// `\$`, `\}` and `\\` unescape.
pub fn strip_snippet(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    strip_until(&chars, &mut i, &mut out, false);
    out
}

/// Copy text into `out` until the end, or (when `nested`) an unescaped `}` which is consumed.
fn strip_until(c: &[char], i: &mut usize, out: &mut String, nested: bool) {
    while *i < c.len() {
        match c[*i] {
            '\\' if *i + 1 < c.len() && matches!(c[*i + 1], '$' | '}' | '\\' | ',' | '|') => {
                out.push(c[*i + 1]);
                *i += 2;
            }
            '}' if nested => {
                *i += 1;
                return;
            }
            '$' if *i + 1 < c.len() && (c[*i + 1].is_ascii_alphanumeric() || c[*i + 1] == '_') => {
                *i += 1;
                while *i < c.len() && (c[*i].is_ascii_alphanumeric() || c[*i] == '_') {
                    *i += 1;
                }
            }
            '$' if *i + 1 < c.len() && c[*i + 1] == '{' => {
                *i += 2;
                while *i < c.len() && (c[*i].is_ascii_alphanumeric() || c[*i] == '_') {
                    *i += 1;
                }
                match c.get(*i) {
                    Some(':') => {
                        *i += 1;
                        strip_until(c, i, out, true);
                    }
                    Some('|') => {
                        // Choice: keep the first option.
                        *i += 1;
                        let mut first = true;
                        while *i < c.len() {
                            match c[*i] {
                                '\\' if *i + 1 < c.len() => {
                                    if first {
                                        out.push(c[*i + 1]);
                                    }
                                    *i += 2;
                                }
                                ',' => {
                                    first = false;
                                    *i += 1;
                                }
                                '|' if c.get(*i + 1) == Some(&'}') => {
                                    *i += 2;
                                    break;
                                }
                                ch => {
                                    if first {
                                        out.push(ch);
                                    }
                                    *i += 1;
                                }
                            }
                        }
                    }
                    Some('}') => *i += 1,
                    _ => {
                        // Transform or malformed: skip to the closing brace.
                        let mut sink = String::new();
                        strip_until(c, i, &mut sink, true);
                    }
                }
            }
            ch => {
                out.push(ch);
                *i += 1;
            }
        }
    }
}

pub fn parse_completion_item(v: &Value) -> Option<CompletionItem> {
    let label = str_field(v, "label")?;
    let is_snippet = v.get("insertTextFormat").and_then(Value::as_u64) == Some(2);
    let (edit_text, edit_range) = match v.get("textEdit") {
        Some(te) => {
            let range = te.get("range").or_else(|| te.get("insert")).and_then(parse_range);
            (str_field(te, "newText"), range)
        }
        None => (None, None),
    };
    let raw = edit_text.or_else(|| str_field(v, "insertText")).unwrap_or_else(|| label.clone());
    let insert_text = if is_snippet { strip_snippet(&raw) } else { raw };
    let detail = str_field(v, "detail").or_else(|| {
        v.get("labelDetails").and_then(|d| {
            let s = format!(
                "{}{}",
                d.get("detail").and_then(Value::as_str).unwrap_or_default(),
                d.get("description").and_then(Value::as_str).map(|s| format!(" {s}")).unwrap_or_default()
            );
            (!s.trim().is_empty()).then(|| s.trim().to_string())
        })
    });
    Some(CompletionItem {
        kind: v.get("kind").and_then(Value::as_u64).and_then(completion_kind_name).map(str::to_string),
        detail,
        documentation: v.get("documentation").and_then(flatten_markup),
        insert_text,
        edit_range,
        additional_edits: parse_text_edits(v.get("additionalTextEdits")),
        sort_text: str_field(v, "sortText"),
        filter_text: str_field(v, "filterText"),
        label,
    })
}

/// `CompletionItem[] | CompletionList | null`, capped at [`MAX_COMPLETION_ITEMS`].
pub fn parse_completion(v: &Value) -> Vec<CompletionItem> {
    let items = match v {
        Value::Array(a) => a,
        Value::Object(o) => match o.get("items").and_then(Value::as_array) {
            Some(a) => a,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    items.iter().filter_map(parse_completion_item).take(MAX_COMPLETION_ITEMS).collect()
}

pub fn parse_signature_help(v: &Value, enc: PositionEncoding) -> Option<SignatureHelp> {
    let sigs = v.get("signatures")?.as_array()?;
    let active_sig = v.get("activeSignature").and_then(Value::as_u64).unwrap_or(0) as usize;
    let sig = sigs.get(active_sig).or_else(|| sigs.first())?;
    let label = str_field(sig, "label")?;
    let active_param =
        sig.get("activeParameter").or_else(|| v.get("activeParameter")).and_then(Value::as_u64).unwrap_or(0) as usize;
    let active_parameter =
        sig.get("parameters").and_then(Value::as_array).and_then(|ps| ps.get(active_param)).and_then(|p| {
            match p.get("label")? {
                Value::String(s) => {
                    let byte = label.find(s.as_str())?;
                    let start = label[..byte].chars().count();
                    Some((start as u32, (start + s.chars().count()) as u32))
                }
                Value::Array(a) if a.len() == 2 => {
                    let s = units_to_chars(&label, a[0].as_u64()? as usize, enc);
                    let e = units_to_chars(&label, a[1].as_u64()? as usize, enc);
                    Some((s as u32, e as u32))
                }
                _ => None,
            }
        });
    Some(SignatureHelp { documentation: sig.get("documentation").and_then(flatten_markup), label, active_parameter })
}

fn push_edits(we: &mut WorkspaceEdit, uri: &str, edits: Vec<TextEdit>, logs: &mut Vec<String>) {
    let Some(path) = uri_to_path(uri) else {
        logs.push(format!("ignoring edit for non-file URI {uri}"));
        return;
    };
    match we.changes.iter_mut().find(|(p, _)| *p == path) {
        Some((_, existing)) => existing.extend(edits),
        None => we.changes.push((path, edits)),
    }
}

/// Parse a `WorkspaceEdit`, merging `changes` and `documentChanges`. Resource operations (create/rename/delete
/// file) are ignored and reported in `logs`.
pub fn parse_workspace_edit(v: &Value, logs: &mut Vec<String>) -> WorkspaceEdit {
    let mut we = WorkspaceEdit::default();
    if let Some(changes) = v.get("changes").and_then(Value::as_object) {
        for (uri, edits) in changes {
            push_edits(&mut we, uri, parse_text_edits(Some(edits)), logs);
        }
    }
    if let Some(doc_changes) = v.get("documentChanges").and_then(Value::as_array) {
        for dc in doc_changes {
            if let Some(kind) = dc.get("kind").and_then(Value::as_str) {
                logs.push(format!("ignoring unsupported workspace edit resource operation: {kind} {dc}"));
                continue;
            }
            if let Some(uri) = dc.get("textDocument").and_then(|t| t.get("uri")).and_then(Value::as_str) {
                push_edits(&mut we, uri, parse_text_edits(dc.get("edits")), logs);
            }
        }
    }
    we
}

/// `(Command | CodeAction)[] | null`.
pub fn parse_code_actions(v: &Value, logs: &mut Vec<String>) -> Vec<CodeAction> {
    let Some(items) = v.as_array() else { return Vec::new() };
    items
        .iter()
        .filter_map(|item| {
            let title = str_field(item, "title")?;
            if item.get("command").is_some_and(Value::is_string) {
                // A bare Command.
                return Some(CodeAction { title, kind: None, edit: None, command: Some(item.clone()) });
            }
            Some(CodeAction {
                title,
                kind: str_field(item, "kind"),
                edit: item.get("edit").filter(|e| e.is_object()).map(|e| parse_workspace_edit(e, logs)),
                command: item.get("command").filter(|c| c.is_object()).cloned(),
            })
        })
        .collect()
}

/// `FoldingRange[]` as `(start_line, end_line)` pairs.
pub fn parse_folding_ranges(v: &Value) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = v
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| {
                    let s = r.get("startLine")?.as_u64()? as u32;
                    let e = r.get("endLine")?.as_u64()? as u32;
                    (e > s).then_some((s, e))
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_unstable();
    out.dedup();
    out
}

/// Decode `SemanticTokens.data` (relative encoding) with the server's legend.
pub fn parse_semantic_tokens(v: &Value, legend: &Value) -> crate::LspResult {
    let names = |key: &str| -> Vec<String> {
        legend
            .get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
            .unwrap_or_default()
    };
    let data: Vec<u32> = v
        .get("data")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|n| n.as_u64().unwrap_or(0) as u32).collect())
        .unwrap_or_default();
    let mut tokens = Vec::with_capacity(data.len() / 5);
    let (mut line, mut start) = (0u32, 0u32);
    for c in data.as_chunks::<5>().0 {
        if c[0] > 0 {
            line += c[0];
            start = c[1];
        } else {
            start += c[1];
        }
        tokens.push(crate::SemanticToken { line, start, length: c[2], token_type: c[3], modifiers: c[4] });
    }
    crate::LspResult::SemanticTokens { tokens, types: names("tokenTypes"), modifiers: names("tokenModifiers") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn snippets() {
        assert_eq!(strip_snippet("foo($1, $2)$0"), "foo(, )");
        assert_eq!(strip_snippet("foo(${1:a}, ${2:b})"), "foo(a, b)");
        assert_eq!(strip_snippet("${1:outer ${2:inner}}"), "outer inner");
        assert_eq!(strip_snippet("${1|one,two|} \\$x \\}"), "one $x }");
        assert_eq!(strip_snippet("for ${1:i} in $TM_SELECTED_TEXT {\n\t$0\n}"), "for i in  {\n\t\n}");
        assert_eq!(strip_snippet("${TM_FILENAME/(.*)/$1/}x"), "x");
        assert_eq!(strip_snippet("plain $"), "plain $");
    }

    #[test]
    fn hover_shapes() {
        assert_eq!(parse_hover(&json!({"contents": "hi"})).unwrap(), "hi");
        assert_eq!(parse_hover(&json!({"contents": {"language": "c", "value": "int x"}})).unwrap(), "```c\nint x\n```");
        assert_eq!(
            parse_hover(&json!({"contents": ["doc", {"language": "rust", "value": "fn f()"}]})).unwrap(),
            "doc\n\n```rust\nfn f()\n```"
        );
        assert_eq!(
            parse_hover(&json!({"contents": {"kind": "markdown", "value": "**b**"}, "range": null})).unwrap(),
            "**b**"
        );
        assert_eq!(parse_hover(&json!({"contents": []})), None);
        assert_eq!(parse_hover(&Value::Null), None);
    }

    fn r(l1: u32, c1: u32, l2: u32, c2: u32) -> Value {
        json!({"start": {"line": l1, "character": c1}, "end": {"line": l2, "character": c2}})
    }

    #[test]
    fn location_shapes() {
        let single = parse_locations(&json!({"uri": "file:///a/b.c", "range": r(1, 2, 1, 5)}));
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].path, Path::new("/a/b.c"));
        assert_eq!(single[0].range.start, LspPosition { line: 1, character: 2 });

        let many = parse_locations(&json!([
            {"uri": "file:///a", "range": r(0, 0, 0, 1)},
            {"uri": "file:///b", "range": r(3, 0, 3, 1)}
        ]));
        assert_eq!(many.len(), 2);
        assert_eq!(many[1].path, Path::new("/b"));

        let links = parse_locations(&json!([{
            "targetUri": "file:///x%20y.rs",
            "targetRange": r(0, 0, 10, 0),
            "targetSelectionRange": r(2, 4, 2, 8)
        }]));
        assert_eq!(links[0].path, Path::new("/x y.rs"));
        assert_eq!(links[0].range.start, LspPosition { line: 2, character: 4 });
        assert!(parse_locations(&Value::Null).is_empty());
    }

    #[test]
    fn completion_shapes() {
        let list = json!({"isIncomplete": false, "items": [
            {"label": "add", "kind": 3, "detail": "int add(int, int)",
             "documentation": {"kind": "markdown", "value": "Adds"},
             "insertTextFormat": 2, "textEdit": {"newText": "add(${1:a}, ${2:b})", "range": r(0, 0, 0, 2)},
             "sortText": "01", "filterText": "add",
             "additionalTextEdits": [{"range": r(0, 0, 0, 0), "newText": "#include <x.h>\n"}]},
            {"label": "$var", "insertText": "$var", "kind": 6},
            {"label": "plain"},
            {"label": "ir", "textEdit": {"newText": "ir()", "insert": r(1, 0, 1, 1), "replace": r(1, 0, 1, 3)}}
        ]});
        let items = parse_completion(&list);
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].insert_text, "add(a, b)");
        assert_eq!(items[0].kind.as_deref(), Some("Function"));
        assert_eq!(items[0].documentation.as_deref(), Some("Adds"));
        assert_eq!(items[0].edit_range.unwrap().end.character, 2);
        assert_eq!(items[0].additional_edits.len(), 1);
        assert_eq!(items[0].sort_text.as_deref(), Some("01"));
        // plain text is never snippet-stripped (PHP variables)
        assert_eq!(items[1].insert_text, "$var");
        assert_eq!(items[1].kind.as_deref(), Some("Variable"));
        assert_eq!(items[2].insert_text, "plain");
        assert!(items[2].edit_range.is_none());
        assert_eq!(items[3].edit_range.unwrap().end.character, 1);

        let arr: Vec<Value> = (0..500).map(|i| json!({"label": format!("i{i}")})).collect();
        assert_eq!(parse_completion(&Value::Array(arr)).len(), MAX_COMPLETION_ITEMS);
        assert!(parse_completion(&Value::Null).is_empty());
    }

    #[test]
    fn signature_help_offsets() {
        let v = json!({"signatures": [{"label": "f(int a, int é)", "parameters": [
            {"label": "int a"}, {"label": [9, 14]}
        ]}], "activeSignature": 0, "activeParameter": 1});
        let sh = parse_signature_help(&v, PositionEncoding::Utf16).unwrap();
        assert_eq!(sh.active_parameter, Some((9, 14)));
        let v = json!({"signatures": [{"label": "f(int a, int b)", "activeParameter": 0,
            "parameters": [{"label": "int a"}, {"label": "int b"}]}]});
        assert_eq!(parse_signature_help(&v, PositionEncoding::Utf16).unwrap().active_parameter, Some((2, 7)));
        assert!(parse_signature_help(&Value::Null, PositionEncoding::Utf16).is_none());
    }

    #[test]
    fn workspace_edits_and_actions() {
        let mut logs = Vec::new();
        let we = parse_workspace_edit(
            &json!({
                "changes": {"file:///a": [{"range": r(0, 0, 0, 1), "newText": "x"}]},
                "documentChanges": [
                    {"textDocument": {"uri": "file:///a", "version": 1}, "edits": [{"range": r(1, 0, 1, 1), "newText": "y"}]},
                    {"textDocument": {"uri": "file:///b", "version": null}, "edits": [{"range": r(2, 0, 2, 1), "newText": "z"}]},
                    {"kind": "create", "uri": "file:///c"}
                ]
            }),
            &mut logs,
        );
        assert_eq!(we.changes.len(), 2);
        assert_eq!(we.changes[0].1.len(), 2);
        assert_eq!(logs.len(), 1);

        let actions = parse_code_actions(
            &json!([
                {"title": "Run", "command": "do.it", "arguments": [1]},
                {"title": "Fix", "kind": "quickfix",
                 "edit": {"changes": {"file:///a": [{"range": r(0, 0, 0, 1), "newText": "x"}]}},
                 "command": {"title": "t", "command": "c"}}
            ]),
            &mut logs,
        );
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].command.as_ref().unwrap()["command"], "do.it");
        assert!(actions[0].edit.is_none());
        assert_eq!(actions[1].kind.as_deref(), Some("quickfix"));
        assert_eq!(actions[1].edit.as_ref().unwrap().changes.len(), 1);
        assert!(actions[1].command.is_some());
    }

    #[test]
    fn diagnostics() {
        let d = parse_diagnostic(&json!({"range": r(0, 1, 0, 2), "severity": 2, "message": "m", "code": 42,
            "source": "clang"}))
        .unwrap();
        assert_eq!(d.severity, Severity::Warning);
        assert_eq!(d.code.as_deref(), Some("42"));
        assert_eq!(d.source.as_deref(), Some("clang"));
        let d = parse_diagnostic(&json!({"range": r(0, 1, 0, 2), "message": "m"})).unwrap();
        assert_eq!(d.severity, Severity::Error);
    }

    #[test]
    fn folding_ranges_and_semantic_tokens() {
        let v = json!([{ "startLine": 4, "endLine": 9 }, { "startLine": 1, "endLine": 1 }, { "startLine": 0, "endLine": 2 }]);
        assert_eq!(parse_folding_ranges(&v), vec![(0, 2), (4, 9)]);
        let legend = json!({ "tokenTypes": ["variable", "function"], "tokenModifiers": ["declaration"] });
        let r = parse_semantic_tokens(&json!({ "data": [1, 4, 3, 1, 1, 0, 6, 2, 0, 0, 2, 1, 5, 1, 0] }), &legend);
        let crate::LspResult::SemanticTokens { tokens, types, modifiers } = r else { panic!() };
        assert_eq!(types, ["variable", "function"]);
        assert_eq!(modifiers, ["declaration"]);
        let pos: Vec<_> = tokens.iter().map(|t| (t.line, t.start, t.length, t.token_type)).collect();
        assert_eq!(pos, [(1, 4, 3, 1), (1, 10, 2, 0), (3, 1, 5, 1)]);
    }
}
