//! `LspManager`: routes documents and requests to server processes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use ropey::Rope;
use serde_json::{Value, json};

use crate::config::find_root;
use crate::parse::{parse_range, position_json, range_json};
use crate::position::char_to_lsp;
use crate::server::{Phase, Server, State};
use crate::uri::path_to_uri;
use crate::{EventSink, LspEvent, LspRange, PositionEncoding, RequestId, RequestKind, ServerConfig};

type ServerKey = (String, PathBuf);

/// How often a server that exited unexpectedly may be restarted by a later `did_open`.
const MAX_RESTARTS: u32 = 3;

struct OpenDoc {
    key: ServerKey,
}

/// Owns all language server processes for a workspace.
pub struct LspManager {
    workspace_root: PathBuf,
    configs: Vec<ServerConfig>,
    sink: EventSink,
    ids: AtomicU64,
    servers: HashMap<ServerKey, Server>,
    /// Configs that failed to spawn this session: name -> message.
    failed: HashMap<String, (Vec<String>, String)>,
    restarts: HashMap<ServerKey, u32>,
    docs: HashMap<PathBuf, OpenDoc>,
}

/// Map an ez language id to an LSP `languageId`.
pub fn lsp_language_id(language_id: &str) -> &str {
    match language_id {
        "jsx" => "javascriptreact",
        "tsx" => "typescriptreact",
        "bash" => "shellscript",
        other => other,
    }
}

impl LspManager {
    pub fn new(workspace_root: PathBuf, servers: Vec<ServerConfig>, sink: EventSink) -> Self {
        Self {
            workspace_root,
            configs: servers,
            sink,
            ids: AtomicU64::new(1),
            servers: HashMap::new(),
            failed: HashMap::new(),
            restarts: HashMap::new(),
            docs: HashMap::new(),
        }
    }

    /// Whether some configured server handles this language id.
    pub fn supports(&self, language_id: &str) -> bool {
        self.configs.iter().any(|c| c.language_ids.iter().any(|l| l == language_id))
    }

    fn abs(&self, path: &Path) -> PathBuf {
        if path.is_absolute() { path.to_path_buf() } else { self.workspace_root.join(path) }
    }

    fn doc_server(&self, path: &Path) -> Option<&Server> {
        let doc = self.docs.get(&self.abs(path))?;
        self.servers.get(&doc.key)
    }

    /// Find or spawn the server for `language_id` and `path`.
    fn ensure_server(&mut self, path: &Path, language_id: &str) -> Option<ServerKey> {
        let config = self
            .configs
            .iter()
            .find(|c| c.language_ids.iter().any(|l| l == language_id) && !self.failed.contains_key(&c.name))?
            .clone();
        let root = find_root(path, &config.root_markers, &self.workspace_root);
        let key = (config.name.clone(), root.clone());
        if let Some(s) = self.servers.get(&key) {
            if !matches!(s.shared.phase(), Phase::Exited(_)) {
                return Some(key);
            }
            let n = self.restarts.entry(key.clone()).or_insert(0);
            if *n >= MAX_RESTARTS {
                return None;
            }
            *n += 1;
            self.servers.remove(&key);
        }
        match Server::spawn(config.clone(), root, &self.ids, self.sink.clone()) {
            Ok(server) => {
                self.servers.insert(key.clone(), server);
                Some(key)
            }
            Err(e) => {
                let message = if e.kind() == std::io::ErrorKind::NotFound {
                    format!("{} not found; install it to enable {language_id} language features", config.command)
                } else {
                    format!("{} failed to start: {e}", config.command)
                };
                self.failed.insert(config.name.clone(), (config.language_ids.clone(), message.clone()));
                (self.sink)(LspEvent::ServerExited { name: config.name.clone(), message });
                None
            }
        }
    }

    /// Start the server (lazily) and open the document.
    pub fn did_open(&mut self, path: &Path, language_id: &str, version: i32, text: &str) {
        let path = self.abs(path);
        if self.docs.contains_key(&path) {
            self.did_close(&path);
        }
        let Some(key) = self.ensure_server(&path, language_id) else { return };
        let Some(server) = self.servers.get(&key) else { return };
        server.shared.notify(
            "textDocument/didOpen",
            json!({ "textDocument": {
                "uri": path_to_uri(&path),
                "languageId": lsp_language_id(language_id),
                "version": version,
                "text": text
            }}),
        );
        self.docs.insert(path, OpenDoc { key });
    }

    /// Full-document sync.
    pub fn did_change(&mut self, path: &Path, version: i32, text: &str) {
        let Some(server) = self.doc_server(path) else { return };
        if lock_state(server).change_sync() == 0 {
            return;
        }
        server.shared.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": path_to_uri(&self.abs(path)), "version": version },
                "contentChanges": [{ "text": text }]
            }),
        );
    }

    /// Incremental sync. `base` is the text the server currently has; `edits` are
    /// `(start, end, text)` in char offsets, applied in order, each relative to the
    /// text produced by the edits before it. Servers that only take full documents
    /// (or are still starting, before the position encoding is known) get `full`.
    pub fn did_change_edits(
        &mut self,
        path: &Path,
        version: i32,
        base: &Rope,
        edits: &[(usize, usize, &str)],
        full: &Rope,
    ) {
        let Some(server) = self.doc_server(path) else { return };
        let (sync, encoding, running) = {
            let st = lock_state(server);
            (st.change_sync(), st.encoding, matches!(st.phase, Phase::Running))
        };
        let changes = match sync {
            0 => return,
            2 if running => incremental_changes(base, edits, encoding),
            _ => None,
        };
        let changes = changes.unwrap_or_else(|| json!([{ "text": full.to_string() }]));
        server.shared.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": path_to_uri(&self.abs(path)), "version": version },
                "contentChanges": changes
            }),
        );
    }

    pub fn did_save(&mut self, path: &Path, text: &str) {
        let Some(server) = self.doc_server(path) else { return };
        let mut params = json!({ "textDocument": { "uri": path_to_uri(&self.abs(path)) } });
        if lock_state(server).save_include_text() {
            params["text"] = Value::String(text.to_string());
        }
        server.shared.notify("textDocument/didSave", params);
    }

    pub fn did_close(&mut self, path: &Path) {
        let path = self.abs(path);
        let Some(doc) = self.docs.remove(&path) else { return };
        if let Some(server) = self.servers.get(&doc.key) {
            server.shared.notify("textDocument/didClose", json!({ "textDocument": { "uri": path_to_uri(&path) } }));
            crate::server::lock(&server.shared.state).diagnostics.remove(&path);
        }
    }

    fn request(
        &mut self,
        path: &Path,
        kind: RequestKind,
        method: &str,
        build: impl FnOnce(&State, Value) -> Value,
    ) -> Option<RequestId> {
        let abs = self.abs(path);
        let server = self.doc_server(&abs)?;
        let text_document = json!({ "uri": path_to_uri(&abs) });
        server.shared.request(&self.ids, kind, method, abs, |st| build(st, text_document))
    }

    fn position_request(
        &mut self,
        path: &Path,
        rope: &Rope,
        pos: usize,
        kind: RequestKind,
        method: &str,
        extra: Value,
    ) -> Option<RequestId> {
        self.request(path, kind, method, |st, td| {
            let mut params = json!({
                "textDocument": td,
                "position": position_json(char_to_lsp(rope, pos, st.encoding))
            });
            if let (Value::Object(p), Value::Object(e)) = (&mut params, extra) {
                p.extend(e);
            }
            params
        })
    }

    pub fn completion(&mut self, path: &Path, rope: &Rope, pos: usize) -> Option<RequestId> {
        let extra = json!({ "context": { "triggerKind": 1 } });
        self.position_request(path, rope, pos, RequestKind::Completion, "textDocument/completion", extra)
    }

    pub fn hover(&mut self, path: &Path, rope: &Rope, pos: usize) -> Option<RequestId> {
        self.position_request(path, rope, pos, RequestKind::Hover, "textDocument/hover", json!({}))
    }

    pub fn definition(&mut self, path: &Path, rope: &Rope, pos: usize) -> Option<RequestId> {
        self.position_request(path, rope, pos, RequestKind::Definition, "textDocument/definition", json!({}))
    }

    pub fn references(&mut self, path: &Path, rope: &Rope, pos: usize) -> Option<RequestId> {
        let extra = json!({ "context": { "includeDeclaration": true } });
        self.position_request(path, rope, pos, RequestKind::References, "textDocument/references", extra)
    }

    pub fn implementation(&mut self, path: &Path, rope: &Rope, pos: usize) -> Option<RequestId> {
        self.position_request(path, rope, pos, RequestKind::Implementation, "textDocument/implementation", json!({}))
    }

    pub fn signature_help(&mut self, path: &Path, rope: &Rope, pos: usize) -> Option<RequestId> {
        let extra = json!({ "context": { "triggerKind": 1, "isRetrigger": false } });
        self.position_request(path, rope, pos, RequestKind::SignatureHelp, "textDocument/signatureHelp", extra)
    }

    pub fn rename(&mut self, path: &Path, rope: &Rope, pos: usize, new_name: &str) -> Option<RequestId> {
        let extra = json!({ "newName": new_name });
        self.position_request(path, rope, pos, RequestKind::Rename, "textDocument/rename", extra)
    }

    /// Code actions for a char range, including stored diagnostics that overlap it.
    pub fn code_actions(&mut self, path: &Path, rope: &Rope, start: usize, end: usize) -> Option<RequestId> {
        let abs = self.abs(path);
        let (start, end) = (start.min(end), start.max(end));
        self.request(path, RequestKind::CodeAction, "textDocument/codeAction", |st, td| {
            let range =
                LspRange { start: char_to_lsp(rope, start, st.encoding), end: char_to_lsp(rope, end, st.encoding) };
            let diagnostics: Vec<Value> = st
                .diagnostics
                .get(&abs)
                .map(|ds| {
                    ds.iter()
                        .filter(|d| d.get("range").and_then(parse_range).is_some_and(|r| overlaps(r, range)))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "textDocument": td,
                "range": range_json(range),
                "context": { "diagnostics": diagnostics, "triggerKind": 1 }
            })
        })
    }

    pub fn formatting(&mut self, path: &Path, tab_size: u32, insert_spaces: bool) -> Option<RequestId> {
        self.request(path, RequestKind::Formatting, "textDocument/formatting", |_, td| {
            json!({
                "textDocument": td,
                "options": {
                    "tabSize": tab_size,
                    "insertSpaces": insert_spaces,
                    "trimTrailingWhitespace": true,
                    "insertFinalNewline": true
                }
            })
        })
    }

    pub fn folding_ranges(&mut self, path: &Path) -> Option<RequestId> {
        self.request(
            path,
            RequestKind::FoldingRange,
            "textDocument/foldingRange",
            |_, td| json!({ "textDocument": td }),
        )
    }

    pub fn semantic_tokens(&mut self, path: &Path) -> Option<RequestId> {
        self.request(
            path,
            RequestKind::SemanticTokens,
            "textDocument/semanticTokens/full",
            |_, td| json!({ "textDocument": td }),
        )
    }

    /// Execute a code action's `command` (a LSP `Command` object) via `workspace/executeCommand`.
    pub fn execute_command(&mut self, path: &Path, command: &Value) {
        let Some(server) = self.doc_server(path) else { return };
        let Some(name) = command.get("command").and_then(Value::as_str) else { return };
        let mut params = json!({ "command": name });
        if let Some(args) = command.get("arguments").filter(|a| !a.is_null()) {
            params["arguments"] = args.clone();
        }
        // Fire and forget: the id is never registered as pending, so the response is ignored.
        let id = self.ids.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        server
            .shared
            .send(json!({ "jsonrpc": "2.0", "id": id, "method": "workspace/executeCommand", "params": params }));
    }

    /// Encoding negotiated with the server owning `path` (default UTF-16).
    pub fn encoding_for(&self, path: &Path) -> PositionEncoding {
        self.doc_server(path).map_or(PositionEncoding::Utf16, |s| lock_state(s).encoding)
    }

    /// Whether a running server currently manages `path`.
    pub fn is_doc_server_running(&self, path: &Path) -> bool {
        self.doc_server(path).is_some_and(|s| matches!(s.shared.phase(), Phase::Running))
    }

    /// `(server name, language ids, state)` with state `"starting"`, `"running"` or `"exited: <msg>"`.
    pub fn status(&self) -> Vec<(String, Vec<String>, String)> {
        let mut out: Vec<_> = self
            .servers
            .values()
            .map(|s| {
                let state = match s.shared.phase() {
                    Phase::Starting => "starting".to_string(),
                    Phase::Running => "running".to_string(),
                    Phase::Exited(m) => format!("exited: {m}"),
                };
                (s.config.name.clone(), s.config.language_ids.clone(), state)
            })
            .collect();
        for (name, (langs, msg)) in &self.failed {
            out.push((name.clone(), langs.clone(), format!("exited: {msg}")));
        }
        out.sort();
        out
    }

    /// Send shutdown + exit to every server, wait up to ~1s in total, then kill what is left.
    pub fn shutdown_all(&mut self) {
        if self.servers.is_empty() {
            return;
        }
        let start = Instant::now();
        let servers: Vec<Server> = self.servers.drain().map(|(_, s)| s).collect();
        self.docs.clear();
        let waiting: Vec<&Server> = servers.iter().filter(|s| s.shared.begin_shutdown(&self.ids)).collect();
        let ack_deadline = start + Duration::from_millis(600);
        while Instant::now() < ack_deadline && !waiting.iter().all(|s| s.shared.shutdown_acked()) {
            std::thread::sleep(Duration::from_millis(5));
        }
        for s in &servers {
            s.shared.send_exit();
        }
        let exit_deadline = start + Duration::from_millis(1000);
        while Instant::now() < exit_deadline && !servers.iter().all(|s| s.shared.try_reap()) {
            std::thread::sleep(Duration::from_millis(5));
        }
        for s in &servers {
            s.shared.force_kill();
        }
    }
}

/// `contentChanges` for `edits` applied to `base`, or `None` if an edit is out of range.
fn incremental_changes(base: &Rope, edits: &[(usize, usize, &str)], enc: PositionEncoding) -> Option<Value> {
    let mut rope = base.clone();
    let mut out = Vec::with_capacity(edits.len());
    for &(start, end, text) in edits {
        if start > end || end > rope.len_chars() {
            return None;
        }
        let range = LspRange { start: char_to_lsp(&rope, start, enc), end: char_to_lsp(&rope, end, enc) };
        out.push(json!({ "range": range_json(range), "text": text }));
        rope.remove(start..end);
        rope.insert(start, text);
    }
    Some(Value::Array(out))
}

fn lock_state(server: &Server) -> std::sync::MutexGuard<'_, State> {
    crate::server::lock(&server.shared.state)
}

fn overlaps(a: LspRange, b: LspRange) -> bool {
    a.start <= b.end && b.start <= a.end
}

impl Drop for LspManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_changes_are_sequential() {
        let base = Rope::from_str("ab\ncd\n");
        // Delete "cd", then insert "é" at the start of line 0 (positions refer to the updated text).
        let v = incremental_changes(&base, &[(3, 5, ""), (0, 0, "é")], PositionEncoding::Utf16).unwrap();
        assert_eq!(v[0]["range"]["start"], json!({ "line": 1, "character": 0 }));
        assert_eq!(v[0]["range"]["end"], json!({ "line": 1, "character": 2 }));
        assert_eq!(v[1]["range"]["end"], json!({ "line": 0, "character": 0 }));
        assert_eq!(v[1]["text"], "é");
        assert!(incremental_changes(&base, &[(0, 99, "")], PositionEncoding::Utf16).is_none());
    }
}
