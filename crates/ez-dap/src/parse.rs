//! Protocol JSON → typed structs. Lines and columns are converted from 1-based to 0-based here.

use std::path::PathBuf;

use serde_json::Value;

use crate::{
    Breakpoint, Capabilities, Evaluated, ExceptionFilter, OutputCategory, RunInTerminalRequest, Scope, StackFrame,
    Thread, Variable,
};

pub(crate) fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

pub(crate) fn i64_of(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(Value::as_i64)
}

fn u64_of(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

pub(crate) fn bool_of(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// 1-based protocol line/column → 0-based.
pub(crate) fn zero_based(v: &Value, key: &str) -> Option<usize> {
    u64_of(v, key).map(|n| n.saturating_sub(1) as usize)
}

/// `(path, name, sourceReference)` of a `Source` object.
pub(crate) fn source_of(v: Option<&Value>) -> (Option<PathBuf>, Option<String>, Option<i64>) {
    let Some(s) = v else { return (None, None, None) };
    let path = s.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()).map(PathBuf::from);
    let name = str_of(s, "name");
    let source_ref = i64_of(s, "sourceReference").filter(|r| *r > 0);
    (path, name, source_ref)
}

pub(crate) fn parse_capabilities(raw: &Value) -> Capabilities {
    let exception_filters = raw
        .get("exceptionBreakpointFilters")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|f| {
                    Some(ExceptionFilter {
                        filter: str_of(f, "filter")?,
                        label: str_of(f, "label").unwrap_or_default(),
                        description: str_of(f, "description"),
                        default: bool_of(f, "default"),
                        supports_condition: bool_of(f, "supportsCondition"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Capabilities {
        supports_configuration_done: bool_of(raw, "supportsConfigurationDoneRequest"),
        supports_function_breakpoints: bool_of(raw, "supportsFunctionBreakpoints"),
        supports_conditional_breakpoints: bool_of(raw, "supportsConditionalBreakpoints"),
        supports_hit_conditional_breakpoints: bool_of(raw, "supportsHitConditionalBreakpoints"),
        supports_log_points: bool_of(raw, "supportsLogPoints"),
        supports_set_variable: bool_of(raw, "supportsSetVariable"),
        supports_restart_request: bool_of(raw, "supportsRestartRequest"),
        supports_terminate_request: bool_of(raw, "supportsTerminateRequest"),
        supports_evaluate_for_hovers: bool_of(raw, "supportsEvaluateForHovers"),
        supports_step_back: bool_of(raw, "supportsStepBack"),
        supports_completions: bool_of(raw, "supportsCompletionsRequest"),
        supports_loaded_sources: bool_of(raw, "supportsLoadedSourcesRequest"),
        exception_filters,
        raw: raw.clone(),
    }
}

pub(crate) fn parse_threads(body: &Value) -> Vec<Thread> {
    array(body, "threads")
        .iter()
        .filter_map(|t| {
            let id = i64_of(t, "id")?;
            Some(Thread { id, name: str_of(t, "name").unwrap_or_else(|| format!("Thread {id}")) })
        })
        .collect()
}

pub(crate) fn parse_stack_frame(f: &Value) -> Option<StackFrame> {
    let (path, source_name, source_ref) = source_of(f.get("source"));
    Some(StackFrame {
        id: i64_of(f, "id")?,
        name: str_of(f, "name").unwrap_or_default(),
        path,
        source_name,
        source_ref,
        line: zero_based(f, "line").unwrap_or(0),
        column: zero_based(f, "column").unwrap_or(0),
        presentation_hint: str_of(f, "presentationHint"),
    })
}

pub(crate) fn parse_stack_frames(body: &Value) -> Vec<StackFrame> {
    array(body, "stackFrames").iter().filter_map(parse_stack_frame).collect()
}

pub(crate) fn parse_scopes(body: &Value) -> Vec<Scope> {
    array(body, "scopes")
        .iter()
        .filter_map(|s| {
            Some(Scope {
                name: str_of(s, "name")?,
                variables_reference: i64_of(s, "variablesReference").unwrap_or(0),
                named_variables: u64_of(s, "namedVariables"),
                indexed_variables: u64_of(s, "indexedVariables"),
                expensive: bool_of(s, "expensive"),
                presentation_hint: str_of(s, "presentationHint"),
            })
        })
        .collect()
}

pub(crate) fn parse_variable(v: &Value) -> Option<Variable> {
    Some(Variable {
        name: str_of(v, "name")?,
        value: str_of(v, "value").unwrap_or_default(),
        type_name: str_of(v, "type").filter(|t| !t.is_empty()),
        evaluate_name: str_of(v, "evaluateName"),
        variables_reference: i64_of(v, "variablesReference").unwrap_or(0),
        named_variables: u64_of(v, "namedVariables"),
        indexed_variables: u64_of(v, "indexedVariables"),
    })
}

pub(crate) fn parse_variables(body: &Value) -> Vec<Variable> {
    array(body, "variables").iter().filter_map(parse_variable).collect()
}

pub(crate) fn parse_evaluated(body: &Value) -> Evaluated {
    Evaluated {
        result: str_of(body, "result").unwrap_or_default(),
        type_name: str_of(body, "type").filter(|t| !t.is_empty()),
        variables_reference: i64_of(body, "variablesReference").unwrap_or(0),
        named_variables: u64_of(body, "namedVariables"),
        indexed_variables: u64_of(body, "indexedVariables"),
    }
}

/// Merge an adapter `Breakpoint` object into a requested breakpoint.
pub(crate) fn merge_breakpoint(bp: &mut Breakpoint, v: &Value) {
    bp.verified = bool_of(v, "verified");
    bp.message = str_of(v, "message");
    if let Some(id) = i64_of(v, "id") {
        bp.id = Some(id);
    }
    if let Some(line) = zero_based(v, "line") {
        bp.line = line;
    }
    if bp.column.is_some()
        && let Some(col) = zero_based(v, "column")
    {
        bp.column = Some(col);
    }
}

pub(crate) fn parse_output_category(s: Option<&str>) -> Option<OutputCategory> {
    match s {
        None | Some("console") => Some(OutputCategory::Console),
        Some("stdout") => Some(OutputCategory::Stdout),
        Some("stderr") => Some(OutputCategory::Stderr),
        Some("important") => Some(OutputCategory::Important),
        Some("telemetry") => None,
        Some(_) => Some(OutputCategory::Console),
    }
}

pub(crate) fn parse_run_in_terminal(args: &Value) -> RunInTerminalRequest {
    let env = args
        .get("env")
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string))).collect())
        .unwrap_or_default();
    RunInTerminalRequest {
        kind: str_of(args, "kind").unwrap_or_else(|| "integrated".to_string()),
        title: str_of(args, "title"),
        cwd: PathBuf::from(str_of(args, "cwd").unwrap_or_default()),
        args: array(args, "args").iter().filter_map(|a| a.as_str().map(str::to_string)).collect(),
        env,
    }
}

/// Error text of a failed response: the formatted `body.error` if present, else `message`.
pub(crate) fn error_message(msg: &Value) -> String {
    if let Some(err) = msg.pointer("/body/error")
        && let Some(format) = err.get("format").and_then(Value::as_str)
    {
        let mut text = format.to_string();
        if let Some(vars) = err.get("variables").and_then(Value::as_object) {
            for (k, v) in vars {
                text = text.replace(&format!("{{{k}}}"), v.as_str().unwrap_or_default());
            }
        }
        return text;
    }
    let command = msg.get("command").and_then(Value::as_str).unwrap_or("request");
    str_of(msg, "message").unwrap_or_else(|| format!("{command} failed"))
}

fn array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frames_are_zero_based() {
        let body = json!({ "stackFrames": [
            { "id": 7, "name": "main", "line": 12, "column": 5, "source": { "path": "/x/main.c", "name": "main.c" } },
            { "id": 8, "name": "<gen>", "line": 0, "column": 0, "source": { "name": "gen", "sourceReference": 3 } },
        ]});
        let frames = parse_stack_frames(&body);
        assert_eq!(frames[0].line, 11);
        assert_eq!(frames[0].column, 4);
        assert_eq!(frames[0].path.as_deref(), Some(std::path::Path::new("/x/main.c")));
        assert_eq!(frames[1].line, 0);
        assert_eq!(frames[1].path, None);
        assert_eq!(frames[1].source_ref, Some(3));
    }

    #[test]
    fn breakpoint_merge_moves_line() {
        let mut bp = Breakpoint::new(4);
        merge_breakpoint(&mut bp, &json!({ "id": 2, "verified": true, "line": 7 }));
        assert_eq!((bp.line, bp.verified, bp.id), (6, true, Some(2)));
    }

    #[test]
    fn error_format_variables() {
        let msg =
            json!({ "message": "x", "body": { "error": { "format": "no {what}", "variables": { "what": "file" } } } });
        assert_eq!(error_message(&msg), "no file");
        assert_eq!(error_message(&json!({ "command": "next" })), "next failed");
    }
}
