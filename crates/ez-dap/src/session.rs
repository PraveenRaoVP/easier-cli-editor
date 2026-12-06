//! One debug session: transport threads, the lifecycle state machine and message dispatch.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::framing::{FrameParser, encode_frame};
use crate::parse::{self, bool_of, i64_of, str_of};
use crate::{
    Breakpoint, Connection, DapEvent, DapResult, EvalContext, EventSink, FunctionBreakpoint, OUTPUT_LIMIT, OutputLine,
    ProcessInfo, RequestId, RequestKind, RequestType, SessionId, SessionState, SessionStatus, StartOptions, Thread,
    Variable,
};

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// Frames fetched automatically for the stopped thread.
const AUTO_FRAMES: usize = 100;
/// How long to keep retrying a TCP connection to a freshly spawned adapter.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Pending {
    Initialize,
    Launch,
    ConfigurationDone,
    Disconnect {
        user: bool,
    },
    Threads {
        user: bool,
    },
    StackTrace {
        thread_id: i64,
        start_frame: usize,
        user: bool,
    },
    Scopes {
        frame_id: i64,
    },
    Variables {
        variables_reference: i64,
        start: Option<u64>,
    },
    Evaluate {
        expression: String,
        context: EvalContext,
    },
    SetVariable {
        variables_reference: i64,
        name: String,
    },
    Source {
        source_ref: i64,
    },
    SetBreakpoints {
        path: PathBuf,
        sent: Vec<Breakpoint>,
        user: bool,
    },
    SetFunctionBreakpoints {
        sent: Vec<FunctionBreakpoint>,
        user: bool,
    },
    SetExceptionBreakpoints {
        user: bool,
    },
    /// continue / next / stepIn / stepOut / restart: execution resumes on success.
    Resume {
        kind: RequestKind,
        thread_id: Option<i64>,
        stops_at_send: u64,
    },
    /// pause / terminate: the outcome arrives as an event.
    Simple(RequestKind),
    Raw,
}

struct Inner {
    id: SessionId,
    view: SessionState,
    request: RequestType,
    arguments: Value,
    /// Channel to the writer thread; `None` once the session is over (dropping it closes the connection).
    tx: Option<Sender<Value>>,
    seq: i64,
    pending: HashMap<i64, Pending>,
    /// Requests of the configuration phase still awaiting answers before `configurationDone`.
    config_seqs: HashSet<i64>,
    initialize_done: bool,
    initialized_event: bool,
    config_started: bool,
    /// Number of `stopped` events so far, to ignore stale "resumed" responses.
    stop_count: u64,
    /// Latest `setBreakpoints` seq per path; older answers are ignored.
    bp_latest: HashMap<PathBuf, i64>,
    disconnect_sent: bool,
    /// Set when the [`DapSession`] handle was dropped: emit nothing more.
    quiet: bool,
}

type Events = Vec<DapEvent>;

impl Inner {
    fn send_request(&mut self, command: &str, arguments: Value, pending: Pending) -> Option<RequestId> {
        let tx = self.tx.as_ref()?;
        self.seq += 1;
        let seq = self.seq;
        tx.send(json!({ "seq": seq, "type": "request", "command": command, "arguments": arguments })).ok()?;
        self.pending.insert(seq, pending);
        Some(seq)
    }

    fn respond(&mut self, request_seq: i64, command: &str, result: Result<Value, String>) {
        let Some(tx) = &self.tx else { return };
        self.seq += 1;
        let mut msg = json!({
            "seq": self.seq, "type": "response", "request_seq": request_seq, "command": command,
            "success": result.is_ok(),
        });
        match result {
            Ok(body) => msg["body"] = body,
            Err(e) => msg["message"] = Value::String(e),
        }
        let _ = tx.send(msg);
    }

    fn active(&self) -> bool {
        self.tx.is_some() && self.view.status != SessionStatus::Ended
    }

    fn response(&self, ev: &mut Events, id: i64, kind: RequestKind, result: DapResult) {
        ev.push(DapEvent::Response { session: self.id, id, kind, result });
    }

    fn log(&self, ev: &mut Events, message: String) {
        ev.push(DapEvent::Log { session: self.id, message });
    }

    fn send_set_breakpoints(&mut self, path: &Path, bps: &[Breakpoint], user: bool) -> Option<RequestId> {
        let list: Vec<Value> = bps
            .iter()
            .map(|b| {
                let mut o = json!({ "line": b.line + 1 });
                if let Some(c) = b.column {
                    o["column"] = json!(c + 1);
                }
                if let Some(c) = b.condition.as_ref().filter(|c| !c.is_empty()) {
                    o["condition"] = json!(c);
                }
                if let Some(h) = b.hit_condition.as_ref().filter(|h| !h.is_empty()) {
                    o["hitCondition"] = json!(h);
                }
                if let Some(m) = b.log_message.as_ref().filter(|m| !m.is_empty()) {
                    o["logMessage"] = json!(m);
                }
                o
            })
            .collect();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let args = json!({
            "source": { "path": path.to_string_lossy(), "name": name },
            "breakpoints": list,
            "lines": bps.iter().map(|b| b.line + 1).collect::<Vec<_>>(),
            "sourceModified": false,
        });
        let pending = Pending::SetBreakpoints { path: path.to_path_buf(), sent: bps.to_vec(), user };
        let seq = self.send_request("setBreakpoints", args, pending)?;
        self.bp_latest.insert(path.to_path_buf(), seq);
        Some(seq)
    }

    fn send_function_breakpoints(&mut self, user: bool) -> Option<RequestId> {
        let sent = self.view.function_breakpoints.clone();
        let list: Vec<Value> = sent
            .iter()
            .map(|f| {
                let mut o = json!({ "name": f.name });
                if let Some(c) = f.condition.as_ref().filter(|c| !c.is_empty()) {
                    o["condition"] = json!(c);
                }
                if let Some(h) = f.hit_condition.as_ref().filter(|h| !h.is_empty()) {
                    o["hitCondition"] = json!(h);
                }
                o
            })
            .collect();
        self.send_request(
            "setFunctionBreakpoints",
            json!({ "breakpoints": list }),
            Pending::SetFunctionBreakpoints { sent, user },
        )
    }

    fn send_exception_breakpoints(&mut self, user: bool) -> Option<RequestId> {
        let filters = self.view.exception_filters.clone();
        self.send_request(
            "setExceptionBreakpoints",
            json!({ "filters": filters }),
            Pending::SetExceptionBreakpoints { user },
        )
    }

    fn start_config(&mut self, ev: &mut Events) {
        self.config_started = true;
        let mut seqs = Vec::new();
        for (path, bps) in self.view.breakpoints.clone() {
            seqs.extend(self.send_set_breakpoints(&path, &bps, false));
        }
        let caps = &self.view.capabilities;
        if caps.supports_function_breakpoints && !self.view.function_breakpoints.is_empty() {
            seqs.extend(self.send_function_breakpoints(false));
        }
        if !self.view.capabilities.exception_filters.is_empty() || !self.view.exception_filters.is_empty() {
            seqs.extend(self.send_exception_breakpoints(false));
        }
        self.config_seqs.extend(seqs);
        if self.config_seqs.is_empty() {
            self.finish_config(ev);
        }
    }

    fn finish_config(&mut self, ev: &mut Events) {
        if self.view.capabilities.supports_configuration_done {
            self.send_request("configurationDone", json!({}), Pending::ConfigurationDone);
        } else {
            self.configured(ev);
        }
    }

    fn configured(&mut self, ev: &mut Events) {
        if self.view.status == SessionStatus::Configuring {
            self.view.status = SessionStatus::Running;
        }
        ev.push(DapEvent::Configured { session: self.id });
    }

    fn mark_running(&mut self, ev: &mut Events, thread_id: Option<i64>) {
        if self.view.status != SessionStatus::Stopped {
            return;
        }
        self.view.status = SessionStatus::Running;
        self.view.stopped_thread = None;
        self.view.stop_reason = None;
        self.view.stop_description = None;
        self.view.stacks.clear();
        self.view.total_frames.clear();
        ev.push(DapEvent::Continued { session: self.id, thread_id, all_threads: true });
    }

    fn request_stack(&mut self, thread_id: i64, start_frame: usize, levels: usize, user: bool) -> Option<RequestId> {
        self.send_request(
            "stackTrace",
            json!({ "threadId": thread_id, "startFrame": start_frame, "levels": levels }),
            Pending::StackTrace { thread_id, start_frame, user },
        )
    }

    fn disconnect(&mut self, terminate_debuggee: bool, user: bool) -> Option<RequestId> {
        let seq = self.send_request(
            "disconnect",
            json!({ "restart": false, "terminateDebuggee": terminate_debuggee }),
            Pending::Disconnect { user },
        )?;
        self.disconnect_sent = true;
        Some(seq)
    }

    fn on_response(&mut self, seq: i64, pending: Pending, error: Option<String>, body: &Value, ev: &mut Events) {
        use RequestKind as K;
        let id = self.id;
        match pending {
            Pending::Initialize => {
                if let Some(e) = error {
                    ev.push(DapEvent::Error { session: id, message: format!("initialize failed: {e}") });
                    self.tx = None;
                    return;
                }
                self.view.capabilities = parse::parse_capabilities(body);
                self.view.status = SessionStatus::Configuring;
                self.initialize_done = true;
                ev.push(DapEvent::Initialized { session: id, capabilities: self.view.capabilities.clone() });
                let (command, args) = (self.request.as_str(), self.arguments.clone());
                self.send_request(command, args, Pending::Launch);
                if self.initialized_event && !self.config_started {
                    self.start_config(ev);
                }
            }
            Pending::Launch => {
                if let Some(e) = error {
                    let what = self.request.as_str();
                    ev.push(DapEvent::Error { session: id, message: format!("{what} failed: {e}") });
                    if !self.disconnect_sent {
                        self.disconnect(self.request == RequestType::Launch, false);
                    }
                }
            }
            Pending::ConfigurationDone => {
                if let Some(e) = error {
                    self.log(ev, format!("configurationDone failed: {e}"));
                }
                self.configured(ev);
            }
            Pending::Disconnect { user } => {
                // Like VS Code, close the connection after `disconnect`; adapters such as debugpy wait for it.
                self.tx = None;
                if user {
                    self.response(ev, seq, K::Disconnect, error.map_or(DapResult::Ack, DapResult::Error));
                }
            }
            Pending::Threads { user } => match error {
                Some(e) if user => self.response(ev, seq, K::Threads, DapResult::Error(e)),
                Some(e) => self.log(ev, format!("threads failed: {e}")),
                None => {
                    let threads = parse::parse_threads(body);
                    self.view.threads = threads.clone();
                    ev.push(DapEvent::ThreadsChanged { session: id });
                    if user {
                        self.response(ev, seq, K::Threads, DapResult::Threads(threads));
                    } else if self.view.status == SessionStatus::Stopped
                        && self.view.stopped_thread.is_none()
                        && let Some(first) = self.view.threads.first().map(|t| t.id)
                    {
                        self.view.stopped_thread = Some(first);
                        self.request_stack(first, 0, AUTO_FRAMES, false);
                    }
                }
            },
            Pending::StackTrace { thread_id, start_frame, user } => match error {
                Some(e) if user => self.response(ev, seq, K::StackTrace, DapResult::Error(e)),
                Some(e) => self.log(ev, format!("stackTrace failed: {e}")),
                None => {
                    let frames = parse::parse_stack_frames(body);
                    let total_frames = body.get("totalFrames").and_then(Value::as_u64).map(|n| n as usize);
                    if self.view.status == SessionStatus::Stopped {
                        let stack = self.view.stacks.entry(thread_id).or_default();
                        stack.truncate(start_frame);
                        stack.extend(frames.iter().cloned());
                        match total_frames {
                            Some(t) => self.view.total_frames.insert(thread_id, t),
                            None => self.view.total_frames.remove(&thread_id),
                        };
                        ev.push(DapEvent::StackChanged { session: id, thread_id });
                    }
                    if user {
                        let result = DapResult::StackTrace { thread_id, start_frame, frames, total_frames };
                        self.response(ev, seq, K::StackTrace, result);
                    }
                }
            },
            Pending::Scopes { frame_id } => {
                let result = match error {
                    Some(e) => DapResult::Error(e),
                    None => DapResult::Scopes { frame_id, scopes: parse::parse_scopes(body) },
                };
                self.response(ev, seq, K::Scopes, result);
            }
            Pending::Variables { variables_reference, start } => {
                let result = match error {
                    Some(e) => DapResult::Error(e),
                    None => {
                        DapResult::Variables { variables_reference, start, variables: parse::parse_variables(body) }
                    }
                };
                self.response(ev, seq, K::Variables, result);
            }
            Pending::Evaluate { expression, context } => {
                let result = match error {
                    Some(e) => DapResult::Error(e),
                    None => DapResult::Evaluate { expression, context, result: parse::parse_evaluated(body) },
                };
                self.response(ev, seq, K::Evaluate, result);
            }
            Pending::SetVariable { variables_reference, name } => {
                let result = match error {
                    Some(e) => DapResult::Error(e),
                    None => {
                        let e = parse::parse_evaluated(&json!({
                            "result": body.get("value").cloned().unwrap_or_default(),
                            "type": body.get("type").cloned().unwrap_or_default(),
                            "variablesReference": body.get("variablesReference").cloned().unwrap_or_default(),
                            "namedVariables": body.get("namedVariables").cloned().unwrap_or_default(),
                            "indexedVariables": body.get("indexedVariables").cloned().unwrap_or_default(),
                        }));
                        let variable = Variable {
                            name,
                            value: e.result,
                            type_name: e.type_name,
                            evaluate_name: None,
                            variables_reference: e.variables_reference,
                            named_variables: e.named_variables,
                            indexed_variables: e.indexed_variables,
                        };
                        DapResult::SetVariable { variables_reference, variable }
                    }
                };
                self.response(ev, seq, K::SetVariable, result);
            }
            Pending::Source { source_ref } => {
                let result = match error {
                    Some(e) => DapResult::Error(e),
                    None => DapResult::Source {
                        source_ref,
                        content: str_of(body, "content").unwrap_or_default(),
                        mime_type: str_of(body, "mimeType"),
                    },
                };
                self.response(ev, seq, K::Source, result);
            }
            Pending::SetBreakpoints { path, sent, user } => {
                let mut merged = sent;
                match &error {
                    Some(e) => {
                        for b in &mut merged {
                            b.verified = false;
                            b.message = Some(e.clone());
                        }
                    }
                    None => {
                        let answers = body.get("breakpoints").and_then(Value::as_array).cloned().unwrap_or_default();
                        for (b, a) in merged.iter_mut().zip(&answers) {
                            parse::merge_breakpoint(b, a);
                        }
                    }
                }
                if self.bp_latest.get(&path) == Some(&seq) {
                    if merged.is_empty() {
                        self.view.breakpoints.remove(&path);
                    } else {
                        self.view.breakpoints.insert(path.clone(), merged.clone());
                    }
                    ev.push(DapEvent::BreakpointsChanged { session: id, path: path.clone() });
                }
                if user {
                    let result = match error {
                        Some(e) => DapResult::Error(e),
                        None => DapResult::Breakpoints { path, breakpoints: merged },
                    };
                    self.response(ev, seq, K::SetBreakpoints, result);
                }
            }
            Pending::SetFunctionBreakpoints { sent, user } => {
                if error.is_none() {
                    let answers = body.get("breakpoints").and_then(Value::as_array).cloned().unwrap_or_default();
                    let mut merged = sent;
                    for (f, a) in merged.iter_mut().zip(&answers) {
                        f.verified = bool_of(a, "verified");
                        f.message = str_of(a, "message");
                    }
                    if merged.iter().map(|f| &f.name).eq(self.view.function_breakpoints.iter().map(|f| &f.name)) {
                        self.view.function_breakpoints = merged;
                    }
                }
                if user {
                    self.response(ev, seq, K::SetFunctionBreakpoints, error.map_or(DapResult::Ack, DapResult::Error));
                } else if let Some(e) = error {
                    self.log(ev, format!("setFunctionBreakpoints failed: {e}"));
                }
            }
            Pending::SetExceptionBreakpoints { user } => {
                if user {
                    self.response(ev, seq, K::SetExceptionBreakpoints, error.map_or(DapResult::Ack, DapResult::Error));
                } else if let Some(e) = error {
                    self.log(ev, format!("setExceptionBreakpoints failed: {e}"));
                }
            }
            Pending::Resume { kind, thread_id, stops_at_send } => {
                if error.is_none() && self.stop_count == stops_at_send {
                    self.mark_running(ev, thread_id);
                }
                self.response(ev, seq, kind, error.map_or(DapResult::Ack, DapResult::Error));
            }
            Pending::Simple(kind) => self.response(ev, seq, kind, error.map_or(DapResult::Ack, DapResult::Error)),
            Pending::Raw => {
                let result = match error {
                    Some(e) => DapResult::Error(e),
                    None => DapResult::Raw(body.clone()),
                };
                self.response(ev, seq, K::Raw, result);
            }
        }
    }

    fn on_event(&mut self, event: &str, body: &Value, ev: &mut Events) {
        let id = self.id;
        match event {
            "initialized" => {
                self.initialized_event = true;
                if self.initialize_done && !self.config_started {
                    self.start_config(ev);
                }
            }
            "stopped" => {
                let thread_id = i64_of(body, "threadId");
                let reason = str_of(body, "reason").unwrap_or_else(|| "unknown".into());
                self.view.status = SessionStatus::Stopped;
                self.view.stopped_thread = thread_id.or(self.view.stopped_thread);
                self.view.stop_reason = Some(reason.clone());
                self.view.stop_description = str_of(body, "description").or_else(|| str_of(body, "text"));
                self.view.stacks.clear();
                self.view.total_frames.clear();
                self.stop_count += 1;
                ev.push(DapEvent::Stopped {
                    session: id,
                    thread_id,
                    reason,
                    description: str_of(body, "description"),
                    text: str_of(body, "text"),
                    all_threads_stopped: bool_of(body, "allThreadsStopped"),
                    hit_breakpoint_ids: body
                        .get("hitBreakpointIds")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_i64).collect())
                        .unwrap_or_default(),
                });
                self.send_request("threads", Value::Null, Pending::Threads { user: false });
                if let Some(t) = self.view.stopped_thread {
                    self.request_stack(t, 0, AUTO_FRAMES, false);
                }
            }
            "continued" => {
                let thread_id = i64_of(body, "threadId");
                let all = body.get("allThreadsContinued").and_then(Value::as_bool).unwrap_or(false);
                if all || thread_id.is_none() || thread_id == self.view.stopped_thread {
                    if self.view.status == SessionStatus::Stopped {
                        self.view.status = SessionStatus::Running;
                    }
                    self.view.stopped_thread = None;
                    self.view.stop_reason = None;
                    self.view.stop_description = None;
                    self.view.stacks.clear();
                    self.view.total_frames.clear();
                } else if let Some(t) = thread_id {
                    self.view.stacks.remove(&t);
                }
                ev.push(DapEvent::Continued { session: id, thread_id, all_threads: all });
            }
            "thread" => {
                let Some(tid) = i64_of(body, "threadId") else { return };
                match body.get("reason").and_then(Value::as_str) {
                    Some("exited") => {
                        self.view.threads.retain(|t| t.id != tid);
                        self.view.stacks.remove(&tid);
                    }
                    _ => {
                        if !self.view.threads.iter().any(|t| t.id == tid) {
                            self.view.threads.push(Thread { id: tid, name: format!("Thread {tid}") });
                        }
                    }
                }
                ev.push(DapEvent::ThreadsChanged { session: id });
            }
            "output" => {
                let Some(category) = parse::parse_output_category(body.get("category").and_then(Value::as_str)) else {
                    return;
                };
                let text = str_of(body, "output").unwrap_or_default();
                self.view.output.push(OutputLine { category, text: text.clone() });
                if self.view.output.len() > OUTPUT_LIMIT + OUTPUT_LIMIT / 10 {
                    let extra = self.view.output.len() - OUTPUT_LIMIT;
                    self.view.output.drain(..extra);
                }
                ev.push(DapEvent::Output { session: id, category, text });
            }
            "breakpoint" => self.on_breakpoint_event(body, ev),
            "exited" => {
                let code = i64_of(body, "exitCode").unwrap_or(0);
                self.view.exit_code = Some(code);
                ev.push(DapEvent::Exited { session: id, exit_code: code });
            }
            "terminated" => {
                if self.view.status != SessionStatus::Ended {
                    self.view.status = SessionStatus::Terminated;
                }
                self.view.stopped_thread = None;
                self.view.stacks.clear();
                ev.push(DapEvent::Terminated { session: id, restart: body.get("restart").cloned() });
                if !self.disconnect_sent {
                    self.disconnect(self.request == RequestType::Launch, false);
                }
            }
            "process" => {
                let info = ProcessInfo {
                    name: str_of(body, "name").unwrap_or_default(),
                    pid: i64_of(body, "systemProcessId"),
                };
                self.view.process = Some(info.clone());
                ev.push(DapEvent::Process { session: id, info });
            }
            "capabilities" => {
                if let Some(Value::Object(new)) = body.get("capabilities") {
                    let mut raw = self.view.capabilities.raw.clone();
                    if !raw.is_object() {
                        raw = json!({});
                    }
                    if let Some(obj) = raw.as_object_mut() {
                        obj.extend(new.clone());
                    }
                    self.view.capabilities = parse::parse_capabilities(&raw);
                    ev.push(DapEvent::CapabilitiesChanged { session: id });
                }
            }
            "invalidated" => {
                let areas = body
                    .get("areas")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                ev.push(DapEvent::Invalidated {
                    session: id,
                    areas,
                    thread_id: i64_of(body, "threadId"),
                    frame_id: i64_of(body, "stackFrameId"),
                });
            }
            // module, loadedSource, progress*, memory and adapter-specific events are not needed.
            _ => {}
        }
    }

    fn on_breakpoint_event(&mut self, body: &Value, ev: &mut Events) {
        let Some(bp) = body.get("breakpoint") else { return };
        let reason = body.get("reason").and_then(Value::as_str).unwrap_or("changed");
        let bp_id = i64_of(bp, "id");
        let found = bp_id.and_then(|bid| {
            self.view
                .breakpoints
                .iter()
                .find_map(|(p, list)| list.iter().position(|b| b.id == Some(bid)).map(|i| (p.clone(), i)))
        });
        let path = match (found, reason) {
            (Some((path, i)), "removed") => {
                if let Some(list) = self.view.breakpoints.get_mut(&path) {
                    list.remove(i);
                }
                path
            }
            (Some((path, i)), _) => {
                if let Some(b) = self.view.breakpoints.get_mut(&path).and_then(|l| l.get_mut(i)) {
                    parse::merge_breakpoint(b, bp);
                }
                path
            }
            (None, "new") => {
                let (Some(path), _, _) = parse::source_of(bp.get("source")) else { return };
                let mut b = Breakpoint::new(0);
                parse::merge_breakpoint(&mut b, bp);
                self.view.breakpoints.entry(path.clone()).or_default().push(b);
                path
            }
            _ => return,
        };
        ev.push(DapEvent::BreakpointsChanged { session: self.id, path });
    }

    fn on_reverse_request(&mut self, seq: i64, command: &str, args: &Value, ev: &mut Events) {
        match command {
            "runInTerminal" => ev.push(DapEvent::RunInTerminal {
                session: self.id,
                request_seq: seq,
                request: parse::parse_run_in_terminal(args),
            }),
            "startDebugging" => {
                let request = args.get("request").and_then(Value::as_str).and_then(RequestType::parse);
                ev.push(DapEvent::StartDebugging {
                    session: self.id,
                    request_seq: seq,
                    request: request.unwrap_or(RequestType::Launch),
                    configuration: args.get("configuration").cloned().unwrap_or_else(|| json!({})),
                });
            }
            _ => self.respond(seq, command, Err(format!("ez does not support the reverse request {command:?}"))),
        }
    }
}

struct Shared {
    id: SessionId,
    sink: EventSink,
    opts: StartOptions,
    /// The TCP port actually used (for [`DapSession::start_child`]).
    port: Mutex<Option<u16>>,
    state: Mutex<Inner>,
    child: Mutex<Option<Child>>,
}

impl Shared {
    /// Run `f` under the state lock, then emit the collected events (outside the lock).
    fn with_inner<R>(&self, f: impl FnOnce(&mut Inner, &mut Events) -> R) -> R {
        let mut ev = Vec::new();
        let (r, quiet) = {
            let mut inner = lock(&self.state);
            let r = f(&mut inner, &mut ev);
            (r, inner.quiet)
        };
        if !quiet {
            for e in ev {
                (self.sink)(e);
            }
        }
        r
    }

    fn log(&self, message: String) {
        self.with_inner(|inner, ev| inner.log(ev, message));
    }

    fn handle_message(&self, msg: Value) {
        let body = msg.get("body").cloned().unwrap_or(Value::Null);
        match msg.get("type").and_then(Value::as_str) {
            Some("response") => {
                let Some(seq) = i64_of(&msg, "request_seq") else { return };
                let error = (!bool_of(&msg, "success")).then(|| parse::error_message(&msg));
                self.with_inner(|inner, ev| {
                    let Some(pending) = inner.pending.remove(&seq) else { return };
                    inner.on_response(seq, pending, error, &body, ev);
                    if inner.config_seqs.remove(&seq) && inner.config_seqs.is_empty() {
                        inner.finish_config(ev);
                    }
                });
            }
            Some("event") => {
                let event = msg.get("event").and_then(Value::as_str).unwrap_or_default();
                self.with_inner(|inner, ev| inner.on_event(event, &body, ev));
            }
            Some("request") => {
                let seq = i64_of(&msg, "seq").unwrap_or(0);
                let command = msg.get("command").and_then(Value::as_str).unwrap_or_default();
                let args = msg.get("arguments").cloned().unwrap_or(Value::Null);
                self.with_inner(|inner, ev| inner.on_reverse_request(seq, command, &args, ev));
            }
            _ => self.log(format!("unexpected message from adapter: {msg}")),
        }
    }

    /// The connection closed (or could not be made): end the session.
    fn on_eof(&self, reason: Option<String>) {
        let mut stopped_by_us = false;
        let status = {
            let mut child = lock(&self.child);
            let mut status = None;
            if let Some(c) = child.as_mut() {
                let deadline = Instant::now() + Duration::from_millis(300);
                while Instant::now() < deadline {
                    if let Ok(Some(s)) = c.try_wait() {
                        status = Some(s);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                if status.is_none() {
                    // A TCP adapter server outlives its connections; this session owns it, so stop it.
                    let _ = c.kill();
                    let _ = c.wait();
                    stopped_by_us = true;
                }
            }
            status
        };
        let message = reason.unwrap_or_else(|| match status {
            _ if stopped_by_us => "debug adapter stopped".to_string(),
            Some(s) if s.success() => "debug adapter exited".to_string(),
            Some(s) => format!("debug adapter exited ({s})"),
            None => "debug adapter closed the connection".to_string(),
        });
        self.with_inner(|inner, ev| {
            if inner.view.status == SessionStatus::Ended {
                return;
            }
            inner.view.status = SessionStatus::Ended;
            inner.view.end_message = Some(message.clone());
            inner.view.stopped_thread = None;
            inner.tx = None;
            for (seq, p) in std::mem::take(&mut inner.pending) {
                let kind = match p {
                    Pending::Disconnect { user: true } => RequestKind::Disconnect,
                    Pending::Threads { user: true } => RequestKind::Threads,
                    Pending::StackTrace { user: true, .. } => RequestKind::StackTrace,
                    Pending::Scopes { .. } => RequestKind::Scopes,
                    Pending::Variables { .. } => RequestKind::Variables,
                    Pending::Evaluate { .. } => RequestKind::Evaluate,
                    Pending::SetVariable { .. } => RequestKind::SetVariable,
                    Pending::Source { .. } => RequestKind::Source,
                    Pending::SetBreakpoints { user: true, .. } => RequestKind::SetBreakpoints,
                    Pending::SetFunctionBreakpoints { user: true, .. } => RequestKind::SetFunctionBreakpoints,
                    Pending::SetExceptionBreakpoints { user: true } => RequestKind::SetExceptionBreakpoints,
                    Pending::Resume { kind, .. } | Pending::Simple(kind) => kind,
                    Pending::Raw => RequestKind::Raw,
                    _ => continue,
                };
                // Disconnect "fails" by succeeding: the adapter went away as asked.
                let result = if kind == RequestKind::Disconnect {
                    DapResult::Ack
                } else {
                    DapResult::Error("debug adapter exited".into())
                };
                inner.response(ev, seq, kind, result);
            }
            ev.push(DapEvent::AdapterExited { session: inner.id, message: message.clone() });
        });
    }

    fn kill(&self) {
        if let Some(c) = lock(&self.child).as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// A running debug session. Dropping it disconnects (terminating a launched debuggee) and stops the adapter.
pub struct DapSession {
    shared: Arc<Shared>,
}

fn initialize_args(adapter_id: &str) -> Value {
    json!({
        "clientID": "ez",
        "clientName": "ez",
        "adapterID": adapter_id,
        "locale": "en-US",
        "linesStartAt1": true,
        "columnsStartAt1": true,
        "pathFormat": "path",
        "supportsVariableType": true,
        "supportsVariablePaging": true,
        "supportsRunInTerminalRequest": true,
        "supportsMemoryReferences": false,
        "supportsProgressReporting": false,
        "supportsInvalidatedEvent": true,
        "supportsMemoryEvent": false,
        "supportsArgsCanBeInterpretedByShell": false,
        "supportsStartDebuggingRequest": true,
    })
}

fn free_port(host: &str) -> std::io::Result<u16> {
    Ok(TcpListener::bind((host, 0))?.local_addr()?.port())
}

fn spawn_thread(name: String, f: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new().name(name).spawn(f).map(|_| ())
}

fn read_loop(shared: &Shared, mut r: impl Read) {
    let mut parser = FrameParser::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                parser.push(&buf[..n]);
                loop {
                    match parser.next_frame() {
                        Ok(Some(body)) => match serde_json::from_slice::<Value>(&body) {
                            Ok(msg) => shared.handle_message(msg),
                            Err(e) => shared.log(format!("invalid JSON from adapter: {e}")),
                        },
                        Ok(None) => break,
                        Err(e) => shared.log(e),
                    }
                }
            }
        }
    }
}

fn log_lines(shared: Arc<Shared>, r: impl Read + Send + 'static, name: String) -> std::io::Result<()> {
    spawn_thread(name, move || {
        for line in BufReader::new(r).lines() {
            match line {
                Ok(l) if !l.trim().is_empty() => shared.log(l),
                Ok(_) => {}
                Err(_) => break,
            }
        }
    })
}

fn write_loop(rx: Receiver<Value>, mut w: impl Write) {
    for msg in rx {
        if w.write_all(&encode_frame(&msg)).and_then(|_| w.flush()).is_err() {
            break;
        }
    }
}

impl DapSession {
    /// Spawn or connect to the adapter and start the lifecycle (see the crate docs). Errors only for failures
    /// that happen synchronously (the adapter command cannot be spawned); a TCP connection that cannot be made is
    /// reported as [`DapEvent::Error`] followed by [`DapEvent::AdapterExited`].
    pub fn start(opts: StartOptions, sink: EventSink) -> std::io::Result<DapSession> {
        let id = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel::<Value>();
        let view = SessionState {
            status: SessionStatus::Initializing,
            capabilities: Default::default(),
            threads: Vec::new(),
            stopped_thread: None,
            stop_reason: None,
            stop_description: None,
            stacks: Default::default(),
            total_frames: Default::default(),
            breakpoints: opts
                .breakpoints
                .iter()
                .filter(|(_, b)| !b.is_empty())
                .map(|(p, b)| (p.clone(), b.iter().map(|b| reset_bp(b.clone())).collect()))
                .collect(),
            function_breakpoints: opts.function_breakpoints.clone(),
            exception_filters: opts.exception_filters.clone(),
            output: Vec::new(),
            process: None,
            exit_code: None,
            end_message: None,
        };
        let inner = Inner {
            id,
            view,
            request: opts.request,
            arguments: opts.arguments.clone(),
            tx: Some(tx),
            seq: 0,
            pending: HashMap::new(),
            config_seqs: HashSet::new(),
            initialize_done: false,
            initialized_event: false,
            config_started: false,
            stop_count: 0,
            bp_latest: HashMap::new(),
            disconnect_sent: false,
            quiet: false,
        };

        let command = |program: &str, args: &[String]| {
            let mut c = Command::new(program);
            c.args(args).envs(opts.env.iter().map(|(k, v)| (k, v)));
            if let Some(cwd) = &opts.cwd {
                c.current_dir(cwd);
            }
            c
        };
        let tname = |s: &str| format!("ez-dap-{id}-{s}");

        enum Io {
            Pipes(std::process::ChildStdin, std::process::ChildStdout),
            Tcp(String, u16),
        }
        let mut child = None;
        let mut logs: Vec<(Box<dyn Read + Send>, &str)> = Vec::new();
        let (io, port) = match &opts.connection {
            Connection::Stdio { command: program, args } => {
                let mut c = command(program, args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()?;
                let stdin = c.stdin.take().expect("piped stdin");
                let stdout = c.stdout.take().expect("piped stdout");
                logs.push((Box::new(c.stderr.take().expect("piped stderr")), "stderr"));
                child = Some(c);
                (Io::Pipes(stdin, stdout), None)
            }
            Connection::SpawnTcp { command: program, args, host } => {
                let port = free_port(host)?;
                let args: Vec<String> = args.iter().map(|a| a.replace("${port}", &port.to_string())).collect();
                let mut c = command(program, &args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()?;
                logs.push((Box::new(c.stdout.take().expect("piped stdout")), "stdout"));
                logs.push((Box::new(c.stderr.take().expect("piped stderr")), "stderr"));
                child = Some(c);
                (Io::Tcp(host.clone(), port), Some(port))
            }
            Connection::Tcp { host, port } => (Io::Tcp(host.clone(), *port), Some(*port)),
        };

        let shared = Arc::new(Shared {
            id,
            sink,
            opts: opts.clone(),
            port: Mutex::new(port),
            state: Mutex::new(inner),
            child: Mutex::new(child),
        });
        for (r, what) in logs {
            log_lines(shared.clone(), r, tname(what))?;
        }
        match io {
            Io::Pipes(stdin, stdout) => {
                spawn_thread(tname("writer"), move || write_loop(rx, stdin))?;
                let s = shared.clone();
                spawn_thread(tname("reader"), move || {
                    read_loop(&s, stdout);
                    s.on_eof(None);
                })?;
            }
            Io::Tcp(host, port) => {
                // The writer connects (retrying while the adapter starts), starts the reader, then writes.
                let s = shared.clone();
                let reader_name = tname("reader");
                spawn_thread(tname("writer"), move || {
                    let deadline = Instant::now() + CONNECT_TIMEOUT;
                    let stream = loop {
                        match TcpStream::connect((host.as_str(), port)) {
                            Ok(st) => break st,
                            Err(e) => {
                                let exited =
                                    lock(&s.child).as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))));
                                if exited || Instant::now() >= deadline {
                                    let message =
                                        format!("could not connect to the debug adapter at {host}:{port}: {e}");
                                    s.with_inner(|inner, ev| {
                                        ev.push(DapEvent::Error { session: inner.id, message: message.clone() })
                                    });
                                    s.on_eof(Some(message));
                                    return;
                                }
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        }
                    };
                    let _ = stream.set_nodelay(true);
                    let reader = match stream.try_clone() {
                        Ok(r) => r,
                        Err(e) => {
                            s.on_eof(Some(format!("debug adapter connection failed: {e}")));
                            return;
                        }
                    };
                    let s2 = s.clone();
                    let started = spawn_thread(reader_name, move || {
                        read_loop(&s2, reader);
                        s2.on_eof(None);
                    });
                    if started.is_err() {
                        s.on_eof(Some("could not start the reader thread".into()));
                        return;
                    }
                    let mut w = &stream;
                    write_loop(rx, &mut w);
                    let _ = stream.shutdown(Shutdown::Both);
                })?;
            }
        }
        shared.with_inner(|inner, _| {
            inner.send_request("initialize", initialize_args(&opts.adapter_id), Pending::Initialize);
        });
        Ok(DapSession { shared })
    }

    pub fn id(&self) -> SessionId {
        self.shared.id
    }

    /// Read the state without cloning it.
    pub fn with_state<R>(&self, f: impl FnOnce(&SessionState) -> R) -> R {
        f(&lock(&self.shared.state).view)
    }

    /// A snapshot of the state (clones the output log; prefer [`DapSession::with_state`] in render loops).
    pub fn state(&self) -> SessionState {
        self.with_state(Clone::clone)
    }

    pub fn status(&self) -> SessionStatus {
        self.with_state(|s| s.status)
    }

    pub fn is_ended(&self) -> bool {
        self.status() == SessionStatus::Ended
    }

    /// The options the session was started with.
    pub fn options(&self) -> &StartOptions {
        &self.shared.opts
    }

    fn resume(&self, command: &str, kind: RequestKind, thread_id: i64) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            let pending = Pending::Resume { kind, thread_id: Some(thread_id), stops_at_send: inner.stop_count };
            inner.send_request(command, json!({ "threadId": thread_id }), pending)
        })
    }

    /// `continue` (all threads, unless the adapter runs threads independently).
    pub fn continue_thread(&self, thread_id: i64) -> Option<RequestId> {
        self.resume("continue", RequestKind::Continue, thread_id)
    }

    /// `next`: step over.
    pub fn next(&self, thread_id: i64) -> Option<RequestId> {
        self.resume("next", RequestKind::Next, thread_id)
    }

    pub fn step_in(&self, thread_id: i64) -> Option<RequestId> {
        self.resume("stepIn", RequestKind::StepIn, thread_id)
    }

    pub fn step_out(&self, thread_id: i64) -> Option<RequestId> {
        self.resume("stepOut", RequestKind::StepOut, thread_id)
    }

    /// `pause`; the program reports `stopped` with reason "pause".
    pub fn pause(&self, thread_id: i64) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            inner.send_request("pause", json!({ "threadId": thread_id }), Pending::Simple(RequestKind::Pause))
        })
    }

    /// Whether [`DapSession::restart`] can be used (else terminate and start a new session).
    pub fn supports_restart(&self) -> bool {
        self.with_state(|s| s.capabilities.supports_restart_request)
    }

    /// `restart` with the original launch arguments, if the adapter supports it; `None` otherwise.
    pub fn restart(&self) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            if !inner.view.capabilities.supports_restart_request {
                return None;
            }
            let pending =
                Pending::Resume { kind: RequestKind::Restart, thread_id: None, stops_at_send: inner.stop_count };
            let args = json!({ "arguments": inner.arguments });
            inner.send_request("restart", args, pending)
        })
    }

    /// End the debuggee: `terminate` when supported for a launched program (graceful; the session disconnects
    /// after `terminated`), otherwise `disconnect` with `terminateDebuggee` for launch and without it for attach.
    pub fn terminate(&self) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            if !inner.active() {
                return None;
            }
            let launched = inner.request == RequestType::Launch;
            if launched
                && inner.view.capabilities.supports_terminate_request
                && inner.view.status != SessionStatus::Terminated
            {
                inner.send_request("terminate", json!({}), Pending::Simple(RequestKind::Terminate))
            } else {
                inner.disconnect(launched, true)
            }
        })
    }

    /// `disconnect`; the adapter then exits ([`DapEvent::AdapterExited`]).
    pub fn disconnect(&self, terminate_debuggee: bool) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| inner.disconnect(terminate_debuggee, true))
    }

    /// Kill the adapter process immediately (the session then ends).
    pub fn kill(&self) {
        self.shared.kill();
    }

    /// Refresh [`SessionState::threads`].
    pub fn threads(&self) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| inner.send_request("threads", Value::Null, Pending::Threads { user: true }))
    }

    /// Fetch `levels` frames of `thread_id` starting at `start_frame` (0 = top). While stopped, the result also
    /// replaces/extends [`SessionState::stacks`] (paging: pass the current length as `start_frame`).
    pub fn stack_trace(&self, thread_id: i64, start_frame: usize, levels: usize) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| inner.request_stack(thread_id, start_frame, levels, true))
    }

    pub fn scopes(&self, frame_id: i64) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            inner.send_request("scopes", json!({ "frameId": frame_id }), Pending::Scopes { frame_id })
        })
    }

    /// Children of `variables_reference`; `start`/`count` page through indexed children (all when `None`).
    pub fn variables(&self, variables_reference: i64, start: Option<u64>, count: Option<u64>) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            let mut args = json!({ "variablesReference": variables_reference });
            if let Some(s) = start {
                args["start"] = json!(s);
            }
            if let Some(c) = count {
                args["count"] = json!(c);
            }
            inner.send_request("variables", args, Pending::Variables { variables_reference, start })
        })
    }

    /// Evaluate `expression` in `frame_id` (global scope when `None`).
    pub fn evaluate(&self, expression: &str, frame_id: Option<i64>, context: EvalContext) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            let mut args = json!({ "expression": expression, "context": context.as_str() });
            if let Some(f) = frame_id {
                args["frameId"] = json!(f);
            }
            let pending = Pending::Evaluate { expression: expression.to_string(), context };
            inner.send_request("evaluate", args, pending)
        })
    }

    /// Assign `value` to the variable `name` in container `variables_reference`; `None` if unsupported.
    pub fn set_variable(&self, variables_reference: i64, name: &str, value: &str) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            if !inner.view.capabilities.supports_set_variable {
                return None;
            }
            let args = json!({ "variablesReference": variables_reference, "name": name, "value": value });
            let pending = Pending::SetVariable { variables_reference, name: name.to_string() };
            inner.send_request("setVariable", args, pending)
        })
    }

    /// Fetch the content of a source that has no file on disk ([`crate::StackFrame::source_ref`]).
    pub fn source(&self, source_ref: i64, path: Option<&Path>) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            let mut source = json!({ "sourceReference": source_ref });
            if let Some(p) = path {
                source["path"] = json!(p.to_string_lossy());
            }
            let args = json!({ "source": source, "sourceReference": source_ref });
            inner.send_request("source", args, Pending::Source { source_ref })
        })
    }

    /// Replace the breakpoints of `path` (absolute; 0-based lines). The state is updated immediately (unverified)
    /// and [`DapEvent::BreakpointsChanged`] follows once the adapter answers. Before configuration (or after the
    /// session ended) the breakpoints are only stored and `None` is returned; they are sent during configuration.
    pub fn set_breakpoints(&self, path: &Path, breakpoints: Vec<Breakpoint>) -> Option<RequestId> {
        self.shared.with_inner(|inner, ev| {
            let bps: Vec<Breakpoint> = breakpoints.into_iter().map(reset_bp).collect();
            if bps.is_empty() {
                inner.view.breakpoints.remove(path);
            } else {
                inner.view.breakpoints.insert(path.to_path_buf(), bps.clone());
            }
            ev.push(DapEvent::BreakpointsChanged { session: inner.id, path: path.to_path_buf() });
            if !inner.config_started {
                return None;
            }
            inner.send_set_breakpoints(path, &bps, true)
        })
    }

    /// Replace the function breakpoints. Sent only if the adapter supports them (else stored, `None`).
    pub fn set_function_breakpoints(&self, breakpoints: Vec<FunctionBreakpoint>) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            inner.view.function_breakpoints =
                breakpoints.into_iter().map(|f| FunctionBreakpoint { verified: false, message: None, ..f }).collect();
            if !inner.config_started || !inner.view.capabilities.supports_function_breakpoints {
                return None;
            }
            inner.send_function_breakpoints(true)
        })
    }

    /// Enable exactly these exception filters (ids from [`crate::Capabilities::exception_filters`]).
    pub fn set_exception_breakpoints(&self, filters: Vec<String>) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| {
            inner.view.exception_filters = filters;
            if !inner.config_started {
                return None;
            }
            inner.send_exception_breakpoints(true)
        })
    }

    /// Send any request; the answer arrives as [`DapResult::Raw`] with the response body.
    pub fn request_raw(&self, command: &str, arguments: Value) -> Option<RequestId> {
        self.shared.with_inner(|inner, _| inner.send_request(command, arguments, Pending::Raw))
    }

    /// Answer a [`DapEvent::RunInTerminal`] request with the spawned process id (or an error).
    pub fn reply_run_in_terminal(&self, request_seq: i64, result: Result<Option<u32>, String>) {
        self.shared.with_inner(|inner, _| {
            let body = result.map(|pid| match pid {
                Some(pid) => json!({ "processId": pid }),
                None => json!({}),
            });
            inner.respond(request_seq, "runInTerminal", body);
        });
    }

    /// Answer a [`DapEvent::StartDebugging`] request.
    pub fn reply_start_debugging(&self, request_seq: i64, result: Result<(), String>) {
        self.shared.with_inner(|inner, _| inner.respond(request_seq, "startDebugging", result.map(|_| json!({}))));
    }

    /// Start a child session for a [`DapEvent::StartDebugging`] request: connects to the same adapter (same TCP
    /// port, or a new process of the same stdio command) with `configuration` and this session's breakpoints.
    pub fn start_child(
        &self,
        request: RequestType,
        configuration: Value,
        sink: EventSink,
    ) -> std::io::Result<DapSession> {
        let mut opts = self.shared.opts.clone();
        if let Connection::SpawnTcp { host, .. } = &opts.connection {
            let port = lock(&self.shared.port).ok_or_else(|| std::io::Error::other("adapter port unknown"))?;
            opts.connection = Connection::Tcp { host: host.clone(), port };
        }
        opts.request = request;
        opts.arguments = configuration;
        self.with_state(|s| {
            opts.breakpoints = s.breakpoints.clone();
            opts.function_breakpoints = s.function_breakpoints.clone();
            opts.exception_filters = s.exception_filters.clone();
        });
        DapSession::start(opts, sink)
    }
}

/// Clear adapter-provided fields of a breakpoint that is about to be (re)sent.
fn reset_bp(b: Breakpoint) -> Breakpoint {
    Breakpoint { verified: false, message: None, id: None, ..b }
}

impl Drop for DapSession {
    fn drop(&mut self) {
        let has_child = lock(&self.shared.child).is_some();
        self.shared.with_inner(|inner, _| {
            if inner.active() && !inner.disconnect_sent {
                let launched = inner.request == RequestType::Launch;
                inner.disconnect(launched, false);
            }
            inner.quiet = true;
            inner.tx = None;
        });
        if has_child {
            let shared = self.shared.clone();
            let _ = spawn_thread(format!("ez-dap-{}-reaper", shared.id), move || {
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    let done = lock(&shared.child).as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(Some(_))));
                    if done {
                        return;
                    }
                    if Instant::now() >= deadline {
                        shared.kill();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
        }
    }
}
