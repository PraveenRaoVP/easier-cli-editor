//! End-to-end debugging with real adapters. Each test prints a note and passes when its tool is missing.
//!
//! * C with `lldb-dap` over stdio, `lldb-dap` over TCP (`--connection listen://…`) and `gdb -i dap`.
//! * Python with debugpy (set `EZ_DEBUGPY_PYTHON` to an interpreter that has debugpy if `python3` lacks it).
//! * Node with vscode-js-debug over TCP, including the `startDebugging` child session (set `EZ_JS_DEBUG` to the
//!   extracted `js-debug` directory or `dapDebugServer.js`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use ez_dap::{
    Breakpoint, Connection, DapEvent, DapResult, DapSession, EvalContext, EventSink, LaunchConfig, RequestType,
    SessionStatus, StartOptions, SubstVars, builtin_adapters, parse_launch_toml, prepare,
};

const TIMEOUT: Duration = Duration::from_secs(30);

const C_SOURCE: &str = r#"#include <stdio.h>
int add(int a, int b) { return a + b; }
int main(void) {
    int x = 41;
    int y = add(x, 1);
    printf("result %d\n", y);
    return 0;
}
"#;
/// 0-based line of `int y = add(x, 1);`.
const C_BP_LINE: usize = 4;

const PY_SOURCE: &str = r#"def add(a, b):
    return a + b

x = 41
y = add(x, 1)
print("result", y)
"#;
const PY_BP_LINE: usize = 4;

struct Harness {
    rx: Receiver<DapEvent>,
    log: Vec<String>,
}

impl Harness {
    fn new() -> (Harness, EventSink) {
        let (tx, rx) = channel();
        let tx = std::sync::Mutex::new(tx);
        let sink: EventSink = Arc::new(move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        (Harness { rx, log: Vec::new() }, sink)
    }

    /// Wait for the first event for which `f` returns `Some`.
    fn wait<T>(&mut self, what: &str, mut f: impl FnMut(&DapEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(e) => {
                    self.log.push(format!("{e:?}"));
                    if std::env::var_os("EZ_DAP_TEST_TRACE").is_some() {
                        eprintln!("  event: {}", format!("{e:?}").chars().take(160).collect::<String>());
                    }
                    if let Some(t) = f(&e) {
                        return t;
                    }
                    if let DapEvent::AdapterExited { message, .. } = &e
                        && what != "adapter exit"
                    {
                        panic!("adapter exited ({message}) while waiting for {what}; events:\n{}", self.log.join("\n"));
                    }
                }
                Err(_) => panic!("timed out waiting for {what}; events:\n{}", self.log.join("\n")),
            }
        }
    }

    fn response(&mut self, id: Option<i64>, what: &str) -> DapResult {
        let id = id.unwrap_or_else(|| panic!("{what}: request not sent"));
        self.wait(what, |e| match e {
            DapEvent::Response { id: rid, result, .. } if *rid == id => Some(result.clone()),
            _ => None,
        })
    }

    fn stopped(&mut self, what: &str) -> (Option<i64>, String) {
        self.wait(what, |e| match e {
            DapEvent::Stopped { thread_id, reason, .. } => Some((*thread_id, reason.clone())),
            _ => None,
        })
    }
}

fn compile_c(dir: &Path) -> Option<PathBuf> {
    let src = dir.join("main.c");
    std::fs::write(&src, C_SOURCE).unwrap();
    let exe = dir.join("main");
    let ok = Command::new("cc").args(["-g", "-O0", "-o"]).arg(&exe).arg(&src).status().is_ok_and(|s| s.success());
    ok.then_some(exe)
}

/// The shared scenario: stop at a breakpoint, inspect, step over, continue to exit.
fn debug_scenario(mut opts: StartOptions, source: &Path, bp_line: usize, label: &str) {
    let (mut h, sink) = Harness::new();
    opts.breakpoints.insert(source.to_path_buf(), vec![Breakpoint::new(bp_line)]);
    let session = DapSession::start(opts, sink).expect("spawn adapter");
    h.wait("initialized", |e| matches!(e, DapEvent::Initialized { .. }).then_some(()));
    inspect_to_end(&session, &mut h, source, bp_line, label, true);
}

/// Stop at the breakpoint, inspect, step over, continue until the session ends.
fn inspect_to_end(session: &DapSession, h: &mut Harness, source: &Path, bp_line: usize, label: &str, exits: bool) {
    let (thread, reason) = h.stopped("breakpoint stop");
    assert_eq!(reason, "breakpoint", "{label}");
    // The session fetches the stack of the stopped thread by itself.
    let thread = h.wait("stack", |e| match e {
        DapEvent::StackChanged { thread_id, .. } if thread.is_none_or(|t| t == *thread_id) => Some(*thread_id),
        _ => None,
    });
    let (top, bp) = session.with_state(|s| {
        assert_eq!(s.status, SessionStatus::Stopped);
        assert_eq!(s.stopped_thread, Some(thread));
        (s.stacks[&thread][0].clone(), s.breakpoints[source][0].clone())
    });
    assert!(bp.verified, "{label}: breakpoint not verified: {bp:?}");
    assert_eq!(bp.line, bp_line, "{label}");
    assert_eq!(top.line, bp_line, "{label}: top frame {top:?}");
    assert_eq!(top.path.as_deref().map(|p| p.file_name().unwrap()), source.file_name(), "{label}");
    eprintln!("{label}: stopped in {} at line {}", top.name, top.line);

    // Explicit stack trace request.
    let DapResult::StackTrace { frames, .. } = h.response(session.stack_trace(thread, 0, 20), "stackTrace") else {
        panic!("{label}: bad stackTrace result")
    };
    assert_eq!(frames[0].line, bp_line);

    let DapResult::Scopes { scopes, .. } = h.response(session.scopes(top.id), "scopes") else {
        panic!("{label}: bad scopes result")
    };
    eprintln!("{label}: scopes {:?}", scopes.iter().map(|s| &s.name).collect::<Vec<_>>());
    let locals = scopes
        .iter()
        .find(|s| s.name.to_lowercase().contains("local"))
        .unwrap_or_else(|| &scopes[0])
        .variables_reference;
    let DapResult::Variables { variables, .. } = h.response(session.variables(locals, None, None), "variables") else {
        panic!("{label}: bad variables result")
    };
    let x = variables.iter().find(|v| v.name == "x").unwrap_or_else(|| panic!("{label}: no x in {variables:?}"));
    assert_eq!(x.value, "41", "{label}: {x:?}");
    eprintln!("{label}: x = {} ({:?})", x.value, x.type_name);

    let DapResult::Evaluate { result, .. } =
        h.response(session.evaluate("x + 1", Some(top.id), EvalContext::Watch), "evaluate")
    else {
        panic!("{label}: bad evaluate result")
    };
    assert_eq!(result.result, "42", "{label}: {result:?}");

    // Step over: the line advances.
    assert!(matches!(h.response(session.next(thread), "next"), DapResult::Ack));
    let (_, reason) = h.stopped("step stop");
    assert_eq!(reason, "step", "{label}");
    h.wait("stack after step", |e| {
        matches!(e, DapEvent::StackChanged { thread_id, .. } if *thread_id == thread).then_some(())
    });
    let line = session.with_state(|s| s.stacks[&thread][0].line);
    assert_eq!(line, bp_line + 1, "{label}: after step");

    // Continue to the end.
    assert!(matches!(h.response(session.continue_thread(thread), "continue"), DapResult::Ack));
    if exits {
        let code = h.wait("exited", |e| match e {
            DapEvent::Exited { exit_code, .. } => Some(*exit_code),
            _ => None,
        });
        assert_eq!(code, 0, "{label}");
    }
    // Normally `terminated` precedes the end of the connection; a TCP adapter may just close it.
    let closed = h.wait("terminated", |e| match e {
        DapEvent::Terminated { .. } => Some(false),
        DapEvent::AdapterExited { .. } if !exits => Some(true),
        _ => None,
    });
    if !closed {
        h.wait("adapter exit", |e| matches!(e, DapEvent::AdapterExited { .. }).then_some(()));
    }
    let (status, output) =
        session.with_state(|s| (s.status, s.output.iter().map(|o| o.text.clone()).collect::<String>()));
    assert_eq!(status, SessionStatus::Ended);
    eprintln!("{label}: ok; output: {output:?}");
}

fn config(toml: &str) -> LaunchConfig {
    parse_launch_toml(toml, Path::new("launch.toml")).unwrap().remove(0)
}

fn skip(label: &str, why: &str) {
    eprintln!("note: skipping {label}: {why}");
}

#[test]
fn c_with_lldb_dap() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let Some(_) = compile_c(ws) else { return skip("lldb-dap", "cc failed") };
    let cfg = config("[[configuration]]\nname='c'\ntype='lldb-dap'\nprogram='${workspaceFolder}/main'\n");
    let opts = match prepare(&cfg, &SubstVars::new(ws, None), &builtin_adapters()) {
        Ok(o) => o,
        Err(e) => return skip("lldb-dap", &e),
    };
    debug_scenario(opts, &ws.join("main.c"), C_BP_LINE, "lldb-dap");
}

#[test]
fn c_with_lldb_dap_over_tcp() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let Some(exe) = compile_c(ws) else { return skip("lldb-dap tcp", "cc failed") };
    if !ez_dap::command_exists("lldb-dap") {
        return skip("lldb-dap tcp", "lldb-dap not on PATH");
    }
    let conn = Connection::SpawnTcp {
        command: "lldb-dap".into(),
        args: vec!["--connection".into(), "listen://127.0.0.1:${port}".into()],
        host: "127.0.0.1".into(),
    };
    let args = serde_json::json!({ "name": "c", "type": "lldb-dap", "request": "launch", "program": exe });
    let opts = StartOptions::new("lldb-dap", conn, RequestType::Launch, args);
    debug_scenario(opts, &ws.join("main.c"), C_BP_LINE, "lldb-dap/tcp");
}

#[test]
fn c_with_gdb() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let Some(_) = compile_c(ws) else { return skip("gdb", "cc failed") };
    let cfg = config(
        "[[configuration]]\nname='c'\ntype='gdb'\nprogram='${workspaceFolder}/main'\ncwd='${workspaceFolder}'\n",
    );
    let opts = match prepare(&cfg, &SubstVars::new(ws, None), &builtin_adapters()) {
        Ok(o) => o,
        Err(e) => return skip("gdb", &e),
    };
    debug_scenario(opts, &ws.join("main.c"), C_BP_LINE, "gdb");
}

#[test]
fn python_with_debugpy() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let src = ws.join("prog.py");
    std::fs::write(&src, PY_SOURCE).unwrap();
    let cfg = config("[[configuration]]\nname='py'\ntype='debugpy'\nprogram='${file}'\ncwd='${workspaceFolder}'\n");
    let opts = match prepare(&cfg, &SubstVars::new(ws, Some(&src)), &builtin_adapters()) {
        Ok(o) => o,
        Err(e) => return skip("debugpy", &e),
    };
    debug_scenario(opts, &src, PY_BP_LINE, "debugpy");
}

/// A launch that fails (missing program) is reported as an error and the session ends.
#[test]
fn launch_failure_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let cfg = config("[[configuration]]\nname='c'\ntype='lldb-dap'\nprogram='${workspaceFolder}/missing'\n");
    let opts = match prepare(&cfg, &SubstVars::new(ws, None), &builtin_adapters()) {
        Ok(o) => o,
        Err(e) => return skip("launch failure", &e),
    };
    let (mut h, sink) = Harness::new();
    let session = DapSession::start(opts, sink).unwrap();
    let msg = h.wait("error", |e| match e {
        DapEvent::Error { message, .. } => Some(message.clone()),
        _ => None,
    });
    assert!(msg.starts_with("launch failed"), "{msg}");
    h.wait("adapter exit", |e| matches!(e, DapEvent::AdapterExited { .. }).then_some(()));
    assert!(session.is_ended());
    assert!(session.threads().is_none());
}

const JS_SOURCE: &str = r#"function add(a, b) {
  return a + b;
}
let x = 41;
let y = add(x, 1);
console.log("result", y);
"#;
const JS_BP_LINE: usize = 4;

/// js-debug over TCP: the top-level session asks for a child session with `startDebugging`.
#[test]
fn node_with_js_debug() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let src = ws.join("prog.js");
    std::fs::write(&src, JS_SOURCE).unwrap();
    let cfg = config("[[configuration]]\nname='js'\ntype='node'\nprogram='${file}'\ncwd='${workspaceFolder}'\n");
    let mut opts = match prepare(&cfg, &SubstVars::new(ws, Some(&src)), &builtin_adapters()) {
        Ok(o) => o,
        Err(e) => return skip("js-debug", &e),
    };
    opts.breakpoints.insert(src.clone(), vec![Breakpoint::new(JS_BP_LINE)]);
    let (mut parent_h, sink) = Harness::new();
    let parent = DapSession::start(opts, sink).expect("spawn js-debug");
    let (seq, request, configuration) = parent_h.wait("startDebugging", |e| match e {
        DapEvent::StartDebugging { request_seq, request, configuration, .. } => {
            Some((*request_seq, *request, configuration.clone()))
        }
        _ => None,
    });
    let (mut h, child_sink) = Harness::new();
    let child = parent.start_child(request, configuration, child_sink).expect("child session");
    parent.reply_start_debugging(seq, Ok(()));
    inspect_to_end(&child, &mut h, &src, JS_BP_LINE, "js-debug", false);
    drop(child);
    parent.terminate();
    parent_h.wait("adapter exit", |e| matches!(e, DapEvent::AdapterExited { .. }).then_some(()));
}
