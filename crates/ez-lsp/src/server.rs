//! One running language server process: transport threads, initialization and message dispatch.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::expand_args;
use crate::framing::{FrameParser, encode_frame};
use crate::parse;
use crate::uri::{path_to_uri, uri_to_path};
use crate::{EventSink, LspEvent, LspResult, PositionEncoding, RequestId, RequestKind, ServerConfig};

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Phase {
    Starting,
    Running,
    Exited(String),
}

enum Pending {
    Initialize,
    Shutdown,
    User { kind: RequestKind, path: PathBuf },
}

pub(crate) struct State {
    pub phase: Phase,
    /// Messages sent before `initialize` completed; flushed after `initialized`.
    queue: Vec<Value>,
    /// Channel to the writer thread; dropping it closes the server's stdin.
    tx: Option<Sender<Value>>,
    pub encoding: PositionEncoding,
    pub caps: Value,
    /// Dynamic registrations: id -> method.
    registrations: HashMap<String, String>,
    pending: HashMap<RequestId, Pending>,
    /// Raw published diagnostics per file, kept to pass back in code action requests.
    pub diagnostics: HashMap<PathBuf, Vec<Value>>,
    progress_titles: HashMap<String, String>,
    shutting_down: bool,
    shutdown_acked: bool,
}

impl State {
    fn provider(&self, key: &str, method: &str) -> bool {
        let static_cap = self.caps.get(key).is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
        static_cap || self.registrations.values().any(|m| m == method)
    }

    pub fn supports(&self, kind: RequestKind) -> bool {
        let (key, method) = match kind {
            RequestKind::Completion => ("completionProvider", "textDocument/completion"),
            RequestKind::Hover => ("hoverProvider", "textDocument/hover"),
            RequestKind::Definition => ("definitionProvider", "textDocument/definition"),
            RequestKind::References => ("referencesProvider", "textDocument/references"),
            RequestKind::Implementation => ("implementationProvider", "textDocument/implementation"),
            RequestKind::SignatureHelp => ("signatureHelpProvider", "textDocument/signatureHelp"),
            RequestKind::Rename => ("renameProvider", "textDocument/rename"),
            RequestKind::CodeAction => ("codeActionProvider", "textDocument/codeAction"),
            RequestKind::Formatting => ("documentFormattingProvider", "textDocument/formatting"),
            RequestKind::FoldingRange => ("foldingRangeProvider", "textDocument/foldingRange"),
            RequestKind::SemanticTokens => {
                // Only the full-document request is used, and it needs a legend.
                let full = self.caps.pointer("/semanticTokensProvider/full").is_some_and(|f| f != &Value::Bool(false));
                return full && self.caps.pointer("/semanticTokensProvider/legend").is_some();
            }
        };
        self.provider(key, method)
    }

    /// `TextDocumentSyncKind` for changes (0 = none, 1 = full, 2 = incremental).
    pub fn change_sync(&self) -> u64 {
        match self.caps.get("textDocumentSync") {
            Some(Value::Number(n)) => n.as_u64().unwrap_or(1),
            Some(Value::Object(o)) => o.get("change").and_then(Value::as_u64).unwrap_or(0),
            _ => 1,
        }
    }

    /// Whether didSave should include the full text.
    pub fn save_include_text(&self) -> bool {
        self.caps
            .get("textDocumentSync")
            .and_then(|s| s.get("save"))
            .and_then(|s| s.get("includeText"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn write(&self, msg: Value) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(msg);
        }
    }
}

pub(crate) struct Shared {
    pub name: String,
    sink: EventSink,
    root: PathBuf,
    pub state: Mutex<State>,
    child: Mutex<Option<Child>>,
}

impl Shared {
    fn emit(&self, ev: LspEvent) {
        (self.sink)(ev);
    }

    fn log(&self, message: String) {
        self.emit(LspEvent::Log { name: self.name.clone(), message });
    }

    /// Send a message, queueing it while the server is still initializing.
    pub fn send(&self, msg: Value) {
        let mut st = lock(&self.state);
        match st.phase {
            Phase::Starting => st.queue.push(msg),
            Phase::Running => st.write(msg),
            Phase::Exited(_) => {}
        }
    }

    /// Send immediately, bypassing the initialization queue (responses to server requests).
    fn send_now(&self, msg: Value) {
        lock(&self.state).write(msg);
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// Send a request if the server is running and supports `kind`. `build` creates the params from the state.
    pub fn request(
        &self,
        ids: &AtomicU64,
        kind: RequestKind,
        method: &str,
        path: PathBuf,
        build: impl FnOnce(&State) -> Value,
    ) -> Option<RequestId> {
        let mut st = lock(&self.state);
        if st.phase != Phase::Running || !st.supports(kind) || st.tx.is_none() {
            return None;
        }
        let id = ids.fetch_add(1, Ordering::Relaxed);
        let params = build(&st);
        st.pending.insert(id, Pending::User { kind, path });
        st.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        Some(id)
    }

    pub fn phase(&self) -> Phase {
        lock(&self.state).phase.clone()
    }

    fn respond(&self, id: Value, result: Value) {
        self.send_now(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn handle_message(&self, msg: Value) {
        let method = msg.get("method").and_then(Value::as_str);
        let id = msg.get("id").filter(|v| !v.is_null()).cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        match (method, id) {
            (Some(m), Some(id)) => self.handle_server_request(m, id, params),
            (Some(m), None) => self.handle_notification(m, params),
            (None, Some(id)) => self.handle_response(id, &msg),
            (None, None) => {}
        }
    }

    fn handle_server_request(&self, method: &str, id: Value, params: Value) {
        match method {
            "workspace/configuration" => {
                let n = params.get("items").and_then(Value::as_array).map_or(0, Vec::len);
                self.respond(id, Value::Array(vec![Value::Null; n]));
            }
            "client/registerCapability" => {
                if let Some(regs) = params.get("registrations").and_then(Value::as_array) {
                    let mut st = lock(&self.state);
                    for r in regs {
                        if let (Some(rid), Some(m)) =
                            (r.get("id").and_then(Value::as_str), r.get("method").and_then(Value::as_str))
                        {
                            st.registrations.insert(rid.to_string(), m.to_string());
                        }
                    }
                }
                self.respond(id, Value::Null);
            }
            "client/unregisterCapability" => {
                // The spec misspells the field as "unregisterations".
                let list = params.get("unregisterations").or_else(|| params.get("unregistrations"));
                if let Some(regs) = list.and_then(Value::as_array) {
                    let mut st = lock(&self.state);
                    for r in regs {
                        if let Some(rid) = r.get("id").and_then(Value::as_str) {
                            st.registrations.remove(rid);
                        }
                    }
                }
                self.respond(id, Value::Null);
            }
            "window/workDoneProgress/create" => self.respond(id, Value::Null),
            "workspace/workspaceFolders" => {
                self.respond(id, json!([{ "uri": path_to_uri(&self.root), "name": folder_name(&self.root) }]));
            }
            "workspace/applyEdit" => {
                let mut logs = Vec::new();
                let edit = parse::parse_workspace_edit(params.get("edit").unwrap_or(&Value::Null), &mut logs);
                self.respond(id, json!({ "applied": true }));
                for l in logs {
                    self.log(l);
                }
                self.emit(LspEvent::ApplyEdit(edit));
            }
            "window/showMessageRequest" => {
                self.respond(id, Value::Null);
                self.show_message(&params);
            }
            _ => {
                self.send_now(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("method not found: {method}") }
                }));
            }
        }
    }

    fn show_message(&self, params: &Value) {
        let message = params.get("message").and_then(Value::as_str).unwrap_or_default().to_string();
        let error = params.get("type").and_then(Value::as_u64) == Some(1);
        self.emit(LspEvent::ShowMessage { name: self.name.clone(), message, error });
    }

    fn handle_notification(&self, method: &str, params: Value) {
        match method {
            "textDocument/publishDiagnostics" => {
                let Some(path) = params.get("uri").and_then(Value::as_str).and_then(uri_to_path) else { return };
                let raw = params.get("diagnostics").and_then(Value::as_array).cloned().unwrap_or_default();
                let diagnostics = raw.iter().filter_map(parse::parse_diagnostic).collect();
                lock(&self.state).diagnostics.insert(path.clone(), raw);
                self.emit(LspEvent::Diagnostics { path, diagnostics });
            }
            "$/progress" => self.progress(&params),
            "window/showMessage" => self.show_message(&params),
            "window/logMessage" => {
                let message = params.get("message").and_then(Value::as_str).unwrap_or_default().to_string();
                self.log(message);
            }
            _ => {}
        }
    }

    fn progress(&self, params: &Value) {
        let token = match params.get("token") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => return,
        };
        let Some(value) = params.get("value") else { return };
        let kind = value.get("kind").and_then(Value::as_str).unwrap_or_default();
        let title = {
            let mut st = lock(&self.state);
            match kind {
                "begin" => {
                    let t = value.get("title").and_then(Value::as_str).unwrap_or_default().to_string();
                    st.progress_titles.insert(token.clone(), t.clone());
                    t
                }
                "end" => st.progress_titles.remove(&token).unwrap_or_default(),
                "report" => st.progress_titles.get(&token).cloned().unwrap_or_default(),
                _ => return,
            }
        };
        let mut message = title;
        if let Some(m) = value.get("message").and_then(Value::as_str).filter(|m| !m.is_empty()) {
            if message.is_empty() {
                message = m.to_string();
            } else {
                message = format!("{message}: {m}");
            }
        }
        if let Some(p) = value.get("percentage").and_then(Value::as_u64) {
            message = format!("{message} ({p}%)");
        }
        self.emit(LspEvent::Progress { name: self.name.clone(), message, done: kind == "end" });
    }

    fn handle_response(&self, id: Value, msg: &Value) {
        let Some(id) = id.as_u64() else { return };
        let Some(pending) = lock(&self.state).pending.remove(&id) else { return };
        let error = msg
            .get("error")
            .map(|e| e.get("message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| e.to_string()));
        let result = msg.get("result").cloned().unwrap_or(Value::Null);
        match pending {
            Pending::Initialize => self.on_initialized(error, &result),
            Pending::Shutdown => lock(&self.state).shutdown_acked = true,
            Pending::User { kind, path } => {
                let mut logs = Vec::new();
                let result = match error {
                    Some(e) => LspResult::Error(e),
                    None => {
                        let (enc, legend) = {
                            let st = lock(&self.state);
                            let legend = (kind == RequestKind::SemanticTokens)
                                .then(|| st.caps.pointer("/semanticTokensProvider/legend").cloned())
                                .flatten();
                            (st.encoding, legend)
                        };
                        match legend {
                            Some(legend) => parse::parse_semantic_tokens(&result, &legend),
                            None => parse_result(kind, &result, enc, &mut logs),
                        }
                    }
                };
                for l in logs {
                    self.log(l);
                }
                self.emit(LspEvent::Response { id, kind, path, result });
            }
        }
    }

    fn on_initialized(&self, error: Option<String>, result: &Value) {
        if let Some(e) = error {
            let message = format!("initialize failed: {e}");
            {
                let mut st = lock(&self.state);
                st.phase = Phase::Exited(message.clone());
                st.queue.clear();
                st.tx = None;
            }
            self.kill();
            self.emit(LspEvent::ServerExited { name: self.name.clone(), message });
            return;
        }
        let caps = result.get("capabilities").cloned().unwrap_or(Value::Null);
        let encoding = match caps.get("positionEncoding").and_then(Value::as_str) {
            Some("utf-8") => PositionEncoding::Utf8,
            Some("utf-32") => PositionEncoding::Utf32,
            _ => PositionEncoding::Utf16,
        };
        {
            let mut st = lock(&self.state);
            st.caps = caps;
            st.encoding = encoding;
            st.write(json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }));
            for msg in std::mem::take(&mut st.queue) {
                st.write(msg);
            }
            st.phase = Phase::Running;
        }
        self.emit(LspEvent::ServerStarted { name: self.name.clone(), encoding });
    }

    /// Called by the reader thread when stdout closes.
    fn on_eof(&self) {
        let status = {
            let mut child = lock(&self.child);
            let mut status = None;
            if let Some(c) = child.as_mut() {
                // Give the process a moment to finish exiting so we can report its status.
                let deadline = Instant::now() + Duration::from_millis(200);
                while Instant::now() < deadline {
                    if let Ok(Some(s)) = c.try_wait() {
                        status = Some(s);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            status
        };
        let message = match status {
            Some(s) => format!("server exited ({s})"),
            None => "server closed its output".to_string(),
        };
        let (quiet, already, pending) = {
            let mut st = lock(&self.state);
            let already = matches!(st.phase, Phase::Exited(_));
            if !already {
                st.phase = Phase::Exited(message.clone());
            }
            st.tx = None;
            st.queue.clear();
            (st.shutting_down, already, std::mem::take(&mut st.pending))
        };
        if quiet || already {
            return;
        }
        for (id, p) in pending {
            if let Pending::User { kind, path } = p {
                let result = LspResult::Error(format!("{} exited", self.name));
                self.emit(LspEvent::Response { id, kind, path, result });
            }
        }
        self.emit(LspEvent::ServerExited { name: self.name.clone(), message });
    }

    fn kill(&self) {
        if let Some(c) = lock(&self.child).as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Phase 1 of shutdown: send the `shutdown` request. Returns false if nothing needs waiting for.
    pub fn begin_shutdown(&self, ids: &AtomicU64) -> bool {
        let mut st = lock(&self.state);
        st.shutting_down = true;
        if st.phase != Phase::Running {
            return false;
        }
        let id = ids.fetch_add(1, Ordering::Relaxed);
        st.pending.insert(id, Pending::Shutdown);
        st.write(json!({ "jsonrpc": "2.0", "id": id, "method": "shutdown", "params": null }));
        true
    }

    pub fn shutdown_acked(&self) -> bool {
        let st = lock(&self.state);
        st.shutdown_acked || matches!(st.phase, Phase::Exited(_))
    }

    /// Phase 2: send `exit` (if running) and close stdin.
    pub fn send_exit(&self) {
        let mut st = lock(&self.state);
        st.shutting_down = true;
        if st.phase == Phase::Running {
            st.write(json!({ "jsonrpc": "2.0", "method": "exit", "params": null }));
        }
        st.tx = None;
        st.queue.clear();
    }

    /// Phase 3: true once the process has exited.
    pub fn try_reap(&self) -> bool {
        match lock(&self.child).as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(Some(_))),
            None => true,
        }
    }

    pub fn force_kill(&self) {
        self.kill();
        let mut st = lock(&self.state);
        if !matches!(st.phase, Phase::Exited(_)) {
            st.phase = Phase::Exited("shut down".to_string());
        }
    }
}

pub(crate) fn folder_name(root: &Path) -> String {
    root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.to_string_lossy().into_owned())
}

fn parse_result(kind: RequestKind, v: &Value, enc: PositionEncoding, logs: &mut Vec<String>) -> LspResult {
    match kind {
        RequestKind::Completion => LspResult::Completion(parse::parse_completion(v)),
        RequestKind::Hover => LspResult::Hover(parse::parse_hover(v)),
        RequestKind::Definition | RequestKind::References | RequestKind::Implementation => {
            LspResult::Locations(parse::parse_locations(v))
        }
        RequestKind::SignatureHelp => LspResult::SignatureHelp(parse::parse_signature_help(v, enc)),
        RequestKind::Rename => LspResult::Rename(v.is_object().then(|| parse::parse_workspace_edit(v, logs))),
        RequestKind::CodeAction => LspResult::CodeActions(parse::parse_code_actions(v, logs)),
        RequestKind::Formatting => LspResult::Formatting(parse::parse_text_edit_list(v)),
        RequestKind::FoldingRange => LspResult::FoldingRanges(parse::parse_folding_ranges(v)),
        RequestKind::SemanticTokens => LspResult::Error("server sent no semantic token legend".into()),
    }
}

fn client_capabilities() -> Value {
    json!({
        "general": { "positionEncodings": ["utf-32", "utf-16"] },
        "textDocument": {
            "synchronization": { "didSave": true, "willSave": false, "willSaveWaitUntil": false, "dynamicRegistration": false },
            "completion": {
                "completionItem": {
                    "snippetSupport": false,
                    "documentationFormat": ["markdown", "plaintext"],
                    "insertReplaceSupport": false,
                    "labelDetailsSupport": true,
                    "deprecatedSupport": true
                },
                "completionItemKind": { "valueSet": (1..=25).collect::<Vec<u32>>() },
                "contextSupport": true
            },
            "hover": { "contentFormat": ["markdown", "plaintext"] },
            "signatureHelp": {
                "signatureInformation": {
                    "documentationFormat": ["markdown", "plaintext"],
                    "parameterInformation": { "labelOffsetSupport": true },
                    "activeParameterSupport": true
                }
            },
            "definition": { "linkSupport": true },
            "references": {},
            "implementation": { "linkSupport": true },
            "rename": { "prepareSupport": false },
            "codeAction": {
                "codeActionLiteralSupport": {
                    "codeActionKind": {
                        "valueSet": [
                            "", "quickfix", "refactor", "refactor.extract", "refactor.inline",
                            "refactor.rewrite", "source", "source.organizeImports", "source.fixAll"
                        ]
                    }
                },
                "isPreferredSupport": true
            },
            "formatting": {},
            "foldingRange": { "lineFoldingOnly": true },
            "semanticTokens": {
                "requests": { "full": true, "range": false },
                "tokenTypes": [
                    "namespace", "type", "class", "enum", "interface", "struct", "typeParameter", "parameter",
                    "variable", "property", "enumMember", "event", "function", "method", "macro", "keyword",
                    "modifier", "comment", "string", "number", "regexp", "operator", "decorator"
                ],
                "tokenModifiers": [
                    "declaration", "definition", "readonly", "static", "deprecated", "abstract", "async",
                    "modification", "documentation", "defaultLibrary"
                ],
                "formats": ["relative"],
                "overlappingTokenSupport": false,
                "multilineTokenSupport": false
            },
            "publishDiagnostics": { "relatedInformation": false, "versionSupport": false }
        },
        "window": { "workDoneProgress": true, "showMessage": {} },
        "workspace": {
            "applyEdit": true,
            "workspaceEdit": { "documentChanges": true },
            "workspaceFolders": true,
            "configuration": true,
            "executeCommand": {}
        }
    })
}

pub(crate) struct Server {
    pub config: ServerConfig,
    pub shared: Arc<Shared>,
}

impl Server {
    /// Spawn the server process, its I/O threads, and send `initialize`.
    pub fn spawn(config: ServerConfig, root: PathBuf, ids: &AtomicU64, sink: EventSink) -> std::io::Result<Server> {
        let args = expand_args(&config, &root);
        let mut child = Command::new(&config.command)
            .args(&args)
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (tx, rx) = mpsc::channel::<Value>();

        let shared = Arc::new(Shared {
            name: config.name.clone(),
            sink,
            root: root.clone(),
            state: Mutex::new(State {
                phase: Phase::Starting,
                queue: Vec::new(),
                tx: Some(tx),
                encoding: PositionEncoding::Utf16,
                caps: Value::Null,
                registrations: HashMap::new(),
                pending: HashMap::new(),
                diagnostics: HashMap::new(),
                progress_titles: HashMap::new(),
                shutting_down: false,
                shutdown_acked: false,
            }),
            child: Mutex::new(Some(child)),
        });

        let tname = |s: &str| format!("ez-lsp-{}-{s}", config.name);

        // Writer: owns stdin so that no other thread ever blocks on a full pipe.
        std::thread::Builder::new().name(tname("writer")).spawn(move || {
            let mut stdin = stdin;
            for msg in rx {
                if stdin.write_all(&encode_frame(&msg)).and_then(|_| stdin.flush()).is_err() {
                    break;
                }
            }
        })?;

        // Stderr -> Log events.
        let s = shared.clone();
        std::thread::Builder::new().name(tname("stderr")).spawn(move || {
            for line in BufReader::new(stderr).lines() {
                match line {
                    Ok(l) if !l.trim().is_empty() => s.log(l),
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        })?;

        // Reader: frames from stdout.
        let s = shared.clone();
        std::thread::Builder::new().name(tname("reader")).spawn(move || {
            let mut stdout = stdout;
            let mut parser = FrameParser::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        parser.push(&buf[..n]);
                        loop {
                            match parser.next_frame() {
                                Ok(Some(body)) => match serde_json::from_slice::<Value>(&body) {
                                    Ok(msg) => s.handle_message(msg),
                                    Err(e) => s.log(format!("invalid JSON from server: {e}")),
                                },
                                Ok(None) => break,
                                Err(e) => s.log(e),
                            }
                        }
                    }
                }
            }
            s.on_eof();
        })?;

        // initialize goes out directly; everything else waits in the queue.
        let id = ids.fetch_add(1, Ordering::Relaxed);
        let root_uri = path_to_uri(&root);
        let mut params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "ez", "version": env!("CARGO_PKG_VERSION") },
            "rootUri": root_uri,
            "rootPath": root.to_string_lossy(),
            "workspaceFolders": [{ "uri": root_uri, "name": folder_name(&root) }],
            "capabilities": client_capabilities(),
            "trace": "off"
        });
        if let Some(opts) = &config.initialization_options {
            params["initializationOptions"] = opts.clone();
        }
        {
            let mut st = lock(&shared.state);
            st.pending.insert(id, Pending::Initialize);
            st.write(json!({ "jsonrpc": "2.0", "id": id, "method": "initialize", "params": params }));
        }
        Ok(Server { config, shared })
    }
}
