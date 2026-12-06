//! Language-server integration: document sync, requests and their results.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ez_core::{Change, DocId, Selection, Transaction, text};
use ez_input::LspRequest;
use ez_lsp::{
    CompletionItem, Diagnostic, LspEvent, LspManager, LspPosition, LspResult, RequestId, RequestKind, SignatureHelp,
    TextEdit, WorkspaceEdit, lsp_to_char,
};

use crate::app::App;
use crate::event::EventTx;
use crate::ui::{InfoPopup, LineInput, Overlay, PickAction, PickItem, Picker, Prompt, PromptAction};

/// Documents larger than this are synced only after typing pauses.
const DEFER_SYNC_CHARS: usize = 1_000_000;

struct Opened {
    path: PathBuf,
    language: String,
    version: u64,
    modified: bool,
    /// The text the server has (shares structure with the document's rope).
    text: ez_core::Rope,
}

/// What to do with a response.
#[derive(Debug, Clone)]
enum Pending {
    Completion { doc: DocId, start: usize, prefix: String },
    Format { doc: DocId, version: u64 },
    Folding { doc: DocId, version: u64 },
    Semantic { doc: DocId, version: u64 },
    Other,
}

/// Semantic-token highlights for one document, positioned for `version`.
struct SemanticCache {
    version: u64,
    spans: Vec<ez_syntax::Span>,
}

pub struct CompCache {
    pub doc: DocId,
    pub start: usize,
    /// The typed prefix the server answered for.
    pub prefix: String,
    pub items: Vec<CompletionItem>,
}

pub struct LspState {
    pub manager: Option<LspManager>,
    pub diagnostics: HashMap<PathBuf, Vec<Diagnostic>>,
    opened: HashMap<DocId, Opened>,
    pending: HashMap<RequestId, Pending>,
    /// Latest progress report per server.
    pub progress: HashMap<String, String>,
    pub running: HashSet<String>,
    pub completion: Option<CompCache>,
    /// Completion request in flight for (doc, word start).
    comp_inflight: Option<(DocId, usize)>,
    pub signature: Option<SignatureHelp>,
    pub code_actions: Vec<ez_lsp::CodeAction>,
    code_action_path: PathBuf,
    /// Servers that could not be started (reported once).
    missing: HashSet<String>,
    last_deferred: Option<Instant>,
    /// LSP folding ranges per document: (version, ranges).
    folds: HashMap<DocId, (u64, Vec<(usize, usize)>)>,
    semantic: HashMap<DocId, SemanticCache>,
    /// Version for which folding ranges / semantic tokens were last requested.
    extras_requested: HashMap<DocId, u64>,
    /// A visible document changed and its folds/tokens are due once typing pauses.
    extras_due: bool,
}

impl LspState {
    pub fn new(root: &Path, events: &EventTx) -> Self {
        let enabled = std::env::var_os("EZ_NO_LSP").is_none();
        let manager =
            enabled.then(|| LspManager::new(root.to_path_buf(), ez_lsp::default_servers(), events.lsp_sink()));
        LspState {
            manager,
            diagnostics: HashMap::new(),
            opened: HashMap::new(),
            pending: HashMap::new(),
            progress: HashMap::new(),
            running: HashSet::new(),
            completion: None,
            comp_inflight: None,
            signature: None,
            code_actions: Vec::new(),
            code_action_path: PathBuf::new(),
            missing: HashSet::new(),
            last_deferred: None,
            folds: HashMap::new(),
            semantic: HashMap::new(),
            extras_requested: HashMap::new(),
            extras_due: false,
        }
    }

    pub fn any_running(&self) -> bool {
        !self.running.is_empty()
    }

    pub fn is_doc_server_running(&self, path: &Path) -> bool {
        self.manager.as_ref().is_some_and(|m| m.is_doc_server_running(path))
    }

    pub fn wants_wakeup(&self) -> bool {
        self.last_deferred.is_some() || self.extras_due
    }

    /// The server's folding ranges for `doc`, if they match its current version.
    pub fn fold_ranges(&self, doc: &ez_core::Document) -> Option<&[(usize, usize)]> {
        self.folds.get(&doc.id).filter(|(v, _)| *v == doc.version()).map(|(_, r)| r.as_slice())
    }

    /// Semantic-token highlights for `doc`, moved through edits made since the
    /// server computed them (so they stay put while a fresh answer is pending).
    pub fn semantic_spans(&mut self, doc: &ez_core::Document) -> Option<&[ez_syntax::Span]> {
        let stale = self.semantic.get(&doc.id)?.version;
        if stale != doc.version() && doc.changes_since(stale).is_none() {
            self.semantic.remove(&doc.id);
            return None;
        }
        let cache = self.semantic.get_mut(&doc.id)?;
        if cache.version != doc.version() {
            let txs = doc.changes_since(cache.version).unwrap_or_default();
            for tx in txs {
                for sp in &mut cache.spans {
                    sp.start = tx.map_pos(sp.start, ez_core::transaction::Assoc::After);
                    sp.end = tx.map_pos(sp.end, ez_core::transaction::Assoc::Before);
                }
                cache.spans.retain(|sp| sp.start < sp.end);
            }
            cache.version = doc.version();
        }
        Some(&cache.spans)
    }

    pub fn shutdown(&mut self) {
        if let Some(m) = &mut self.manager {
            m.shutdown_all();
        }
    }

    /// Restart every server for a new workspace.
    pub fn reset(&mut self, root: &Path, events: &EventTx) {
        self.shutdown();
        *self = LspState::new(root, events);
    }

    pub fn counts(&self) -> (usize, usize) {
        let mut e = 0;
        let mut w = 0;
        for d in self.diagnostics.values().flatten() {
            match d.severity {
                ez_lsp::Severity::Error => e += 1,
                ez_lsp::Severity::Warning => w += 1,
                _ => {}
            }
        }
        (e, w)
    }
}

/// The install hint for a language without a running server.
fn install_hint(lang: &str) -> String {
    let name = ez_syntax::language_info(lang).map(|l| l.name).unwrap_or(lang);
    let cmds: Vec<String> = ez_lsp::known_servers()
        .into_iter()
        .filter(|s| s.language_ids.iter().any(|l| l == lang))
        .map(|s| s.command)
        .collect();
    if cmds.is_empty() {
        format!("No language server is configured for {name}")
    } else {
        format!("No language server for {name}: install {}", cmds.join(" or "))
    }
}

impl App {
    /// Send didOpen/didChange/didSave/didClose so servers see current text.
    pub fn lsp_sync(&mut self) {
        let Some(mgr) = self.lsp.manager.as_mut() else { return };
        let idle = self.last_input.elapsed() > Duration::from_millis(300);
        let mut deferred = false;
        for (id, doc) in &self.editor.docs {
            let (Some(path), Some(lang)) = (doc.path(), doc.language.as_deref()) else { continue };
            if doc.readonly && !path.exists() {
                continue;
            }
            if !mgr.supports(lang) {
                continue;
            }
            match self.lsp.opened.get_mut(id) {
                None => {
                    mgr.did_open(path, lang, doc.version() as i32, &doc.text());
                    self.lsp.opened.insert(
                        *id,
                        Opened {
                            path: path.to_path_buf(),
                            language: lang.to_string(),
                            version: doc.version(),
                            modified: doc.is_modified(),
                            text: doc.rope().clone(),
                        },
                    );
                }
                Some(o) => {
                    if o.path != path {
                        // Renamed or saved under a new name: reopen.
                        mgr.did_close(&o.path);
                        mgr.did_open(path, lang, doc.version() as i32, &doc.text());
                        o.path = path.to_path_buf();
                        o.version = doc.version();
                        o.text = doc.rope().clone();
                    } else if o.version != doc.version() {
                        if doc.len_chars() > DEFER_SYNC_CHARS && !idle {
                            deferred = true;
                        } else {
                            let edits = sync_edits(doc, o.version);
                            let edits: Vec<(usize, usize, &str)> =
                                edits.iter().map(|(s, e, t)| (*s, *e, t.as_str())).collect();
                            if edits.is_empty() {
                                // No usable change log: send the whole text.
                                mgr.did_change(path, doc.version() as i32, &doc.text());
                            } else {
                                mgr.did_change_edits(path, doc.version() as i32, &o.text, &edits, doc.rope());
                            }
                            o.version = doc.version();
                            o.text = doc.rope().clone();
                        }
                    }
                    if o.modified && !doc.is_modified() && o.version == doc.version() {
                        mgr.did_save(path, &doc.text());
                    }
                    o.modified = doc.is_modified();
                }
            }
        }
        let gone: Vec<DocId> =
            self.lsp.opened.keys().filter(|id| !self.editor.docs.contains_key(id)).copied().collect();
        for id in gone {
            if let Some(o) = self.lsp.opened.remove(&id) {
                mgr.did_close(&o.path);
            }
        }
        self.lsp.last_deferred = deferred.then(Instant::now);
        self.lsp_request_extras(idle);
    }

    /// Ask for folding ranges and semantic tokens of the visible documents,
    /// once per version, after typing pauses.
    fn lsp_request_extras(&mut self, idle: bool) {
        let visible: HashSet<DocId> =
            self.editor.panes.values().filter_map(|p| p.tabs.get(p.active)).map(|v| v.doc).collect();
        let Some(mgr) = self.lsp.manager.as_mut() else { return };
        let mut due = false;
        for id in visible {
            let (Some(doc), Some(o)) = (self.editor.docs.get(&id), self.lsp.opened.get(&id)) else { continue };
            let version = doc.version();
            if o.version != version || self.lsp.extras_requested.get(&id) == Some(&version) {
                continue;
            }
            if !idle {
                due = true;
                continue;
            }
            // Nothing is sent while the server is starting; try again on a later sync.
            let mut sent = false;
            if let Some(req) = mgr.folding_ranges(&o.path) {
                self.lsp.pending.insert(req, Pending::Folding { doc: id, version });
                sent = true;
            }
            if let Some(req) = mgr.semantic_tokens(&o.path) {
                self.lsp.pending.insert(req, Pending::Semantic { doc: id, version });
                sent = true;
            }
            if sent {
                self.lsp.extras_requested.insert(id, version);
            }
        }
        self.lsp.extras_due = due;
        let docs = &self.editor.docs;
        self.lsp.folds.retain(|id, _| docs.contains_key(id));
        self.lsp.semantic.retain(|id, _| docs.contains_key(id));
        self.lsp.extras_requested.retain(|id, _| docs.contains_key(id));
    }

    /// Current document's path, language and whether a server handles it.
    fn lsp_target(&mut self) -> Option<(PathBuf, String)> {
        let doc = self.editor.doc()?;
        let path = doc.path()?.to_path_buf();
        let lang = doc.language.clone();
        let Some(lang) = lang else {
            self.err("No language server: unknown file type");
            return None;
        };
        let Some(mgr) = &self.lsp.manager else {
            self.err("Language servers are disabled (EZ_NO_LSP is set)");
            return None;
        };
        if !mgr.supports(&lang) {
            self.err(install_hint(&lang));
            return None;
        }
        Some((path, lang))
    }

    pub fn lsp_request(&mut self, req: LspRequest) {
        if req == LspRequest::Rename {
            self.prompt_lsp_rename();
            return;
        }
        let Some((path, _lang)) = self.lsp_target() else { return };
        self.lsp_sync();
        let Some(view) = self.editor.view() else { return };
        let Some(doc) = self.editor.doc() else { return };
        let rope = doc.rope().clone();
        let r = view.sel.primary();
        let pos = r.head.min(rope.len_chars());
        let (doc_id, version) = (doc.id, doc.version());
        let tw = self.config.editor.tab_width as u32;
        let spaces = self.config.editor.expand_tab;
        let inclusive = self.mode != ez_config::InteractionMode::Mouse;
        let Some(mgr) = self.lsp.manager.as_mut() else { return };
        let id = match req {
            LspRequest::Definition => mgr.definition(&path, &rope, pos),
            LspRequest::References => mgr.references(&path, &rope, pos),
            LspRequest::Implementation => mgr.implementation(&path, &rope, pos),
            LspRequest::Hover => mgr.hover(&path, &rope, pos),
            LspRequest::SignatureHelp => mgr.signature_help(&path, &rope, pos),
            LspRequest::CodeAction => {
                let end = if r.is_empty() {
                    r.to()
                } else if inclusive {
                    r.to() + 1
                } else {
                    r.to()
                };
                mgr.code_actions(&path, &rope, r.from(), end.min(rope.len_chars()))
            }
            LspRequest::Format => mgr.formatting(&path, tw, spaces),
            LspRequest::Rename => None,
        };
        match id {
            Some(id) => {
                let p =
                    if req == LspRequest::Format { Pending::Format { doc: doc_id, version } } else { Pending::Other };
                self.lsp.pending.insert(id, p);
            }
            None => {
                let starting = !self.lsp.running.iter().any(|_| true);
                if starting {
                    self.msg("Language server is starting…");
                } else {
                    self.err(format!("The language server does not support {req:?}"));
                }
            }
        }
    }

    fn prompt_lsp_rename(&mut self) {
        if self.lsp_target().is_none() {
            return;
        }
        let word = self
            .editor
            .view()
            .zip(self.editor.doc())
            .and_then(|(v, d)| ez_core::movement::word_at(d.rope(), v.sel.primary().head))
            .map(|(s, e)| self.editor.doc().unwrap().rope().slice(s..e).to_string())
            .unwrap_or_default();
        self.overlay = Overlay::Prompt(Prompt {
            title: format!("Rename '{word}' to"),
            input: LineInput::with(&word),
            action: PromptAction::LspRename,
        });
    }

    pub fn lsp_rename(&mut self, new_name: &str) {
        let Some((path, _)) = self.lsp_target() else { return };
        self.lsp_sync();
        let (Some(view), Some(doc)) = (self.editor.view(), self.editor.doc()) else { return };
        let rope = doc.rope().clone();
        let pos = view.sel.primary().head.min(rope.len_chars());
        if let Some(mgr) = self.lsp.manager.as_mut() {
            match mgr.rename(&path, &rope, pos, new_name) {
                Some(id) => {
                    self.lsp.pending.insert(id, Pending::Other);
                }
                None => self.err("The language server does not support rename"),
            }
        }
    }

    /// Ask for completions at word start `start` unless already cached or in flight.
    /// Results for this word start are reused while the prefix only grows,
    /// unless they were empty or probably truncated by the server.
    pub fn lsp_complete(&mut self, start: usize, prefix: &str) -> bool {
        let Some(doc) = self.editor.doc() else { return false };
        let doc_id = doc.id;
        if self.lsp.completion.as_ref().is_some_and(|c| {
            c.doc == doc_id
                && c.start == start
                && (c.prefix == prefix || (prefix.starts_with(&c.prefix) && !c.items.is_empty() && c.items.len() < 100))
        }) {
            return true;
        }
        if self.lsp.comp_inflight == Some((doc_id, start)) {
            return false;
        }
        let (Some(path), Some(lang)) = (doc.path().map(Path::to_path_buf), doc.language.clone()) else { return false };
        if !self.lsp.manager.as_ref().is_some_and(|m| m.supports(&lang)) {
            return false;
        }
        self.lsp_sync();
        let Some(doc) = self.editor.doc() else { return false };
        let rope = doc.rope().clone();
        let pos = self.editor.view().map(|v| v.sel.primary().head).unwrap_or(0).min(rope.len_chars());
        if let Some(id) = self.lsp.manager.as_mut().and_then(|m| m.completion(&path, &rope, pos)) {
            self.lsp.pending.insert(id, Pending::Completion { doc: doc_id, start, prefix: prefix.to_string() });
            self.lsp.comp_inflight = Some((doc_id, start));
        }
        false
    }

    pub fn on_lsp_event(&mut self, ev: LspEvent) {
        match ev {
            LspEvent::Diagnostics { path, diagnostics } => {
                if diagnostics.is_empty() {
                    self.lsp.diagnostics.remove(&path);
                } else {
                    self.lsp.diagnostics.insert(path, diagnostics);
                }
            }
            LspEvent::Response { id, kind, path, result } => {
                let pending = self.lsp.pending.remove(&id).unwrap_or(Pending::Other);
                self.lsp_response(kind, &path, result, pending);
            }
            LspEvent::ServerStarted { name, encoding } => {
                self.log(&format!("lsp:{name}"), &format!("started (position encoding {encoding:?})"), false);
                self.msg(format!("{name} started"));
                self.lsp.running.insert(name);
            }
            LspEvent::ServerExited { name, message } => {
                self.lsp.running.remove(&name);
                self.lsp.progress.remove(&name);
                self.log(&format!("lsp:{name}"), &message, true);
                if self.lsp.missing.insert(name.clone()) || !message.contains("not found") {
                    self.err(message);
                }
                // Documents must be re-opened when the server restarts.
                let langs: Vec<String> = self
                    .lsp
                    .manager
                    .as_ref()
                    .map(|m| m.status().into_iter().filter(|s| s.0 == name).flat_map(|s| s.1).collect())
                    .unwrap_or_default();
                self.lsp.opened.retain(|_, o| !langs.contains(&o.language));
            }
            LspEvent::Progress { name, message, done } => {
                if done {
                    self.lsp.progress.remove(&name);
                } else {
                    self.lsp.progress.insert(name, message);
                }
            }
            LspEvent::ShowMessage { name, message, error } => {
                self.log(&format!("lsp:{name}"), &message, error);
                if error {
                    self.err(format!("{name}: {message}"));
                } else {
                    self.msg(format!("{name}: {message}"));
                }
            }
            LspEvent::Log { name, message } => self.log(&format!("lsp:{name}"), &message, false),
            LspEvent::ApplyEdit(edit) => {
                let n = self.apply_workspace_edit(&edit);
                self.msg(format!("Applied edits to {n} file(s)"));
            }
        }
    }

    fn lsp_response(&mut self, kind: RequestKind, path: &Path, result: LspResult, pending: Pending) {
        match result {
            LspResult::Error(e) => {
                self.log("lsp", &format!("{kind:?} failed: {e}"), true);
                if kind == RequestKind::Completion {
                    self.lsp.comp_inflight = None;
                } else {
                    self.err(format!("{kind:?}: {e}"));
                }
            }
            LspResult::Completion(items) => {
                if let Pending::Completion { doc, start, prefix } = pending {
                    if self.lsp.comp_inflight == Some((doc, start)) {
                        self.lsp.comp_inflight = None;
                    }
                    self.lsp.completion = Some(CompCache { doc, start, prefix, items });
                    // Refresh the popup if the cursor is still in that word.
                    if self.completion_context().is_some_and(|(d, s, _)| d == doc && s == start) {
                        self.update_completion(true, false);
                    }
                }
            }
            LspResult::FoldingRanges(ranges) => {
                if let Pending::Folding { doc, version } = pending {
                    let ranges = ranges.into_iter().map(|(a, b)| (a as usize, b as usize)).collect();
                    self.lsp.folds.insert(doc, (version, ranges));
                }
            }
            LspResult::SemanticTokens { tokens, types, modifiers } => {
                if let Pending::Semantic { doc: id, version } = pending {
                    let enc =
                        self.lsp.manager.as_ref().map_or(ez_lsp::PositionEncoding::Utf16, |m| m.encoding_for(path));
                    let Some(doc) = self.editor.docs.get(&id).filter(|d| d.version() == version) else { return };
                    let spans = semantic_spans(doc.rope(), &tokens, &types, &modifiers, enc);
                    self.lsp.semantic.insert(id, SemanticCache { version, spans });
                }
            }
            LspResult::Hover(text) => match text {
                Some(t) if !t.trim().is_empty() => self.overlay = Overlay::Info(InfoPopup::new("Hover", &t, true)),
                _ => self.msg("No hover information"),
            },
            LspResult::Locations(locs) => {
                let what = match kind {
                    RequestKind::References => "references",
                    RequestKind::Implementation => "implementations",
                    _ => "definition",
                };
                match locs.len() {
                    0 => self.msg(format!("No {what} found")),
                    1 if kind != RequestKind::References => {
                        let l = &locs[0];
                        self.goto_lsp_location(&l.path, l.range.start);
                    }
                    _ => self.location_picker(&format!("{} {what}", locs.len()), &locs),
                }
            }
            LspResult::SignatureHelp(sig) => {
                self.lsp.signature = if self.engine().is_inserting() { sig } else { None };
            }
            LspResult::Rename(edit) => match edit {
                Some(e) if !e.changes.is_empty() => {
                    let n = self.apply_workspace_edit(&e);
                    self.msg(format!("Renamed in {n} file(s) (:wa to save)"));
                }
                _ => self.err("Nothing to rename here"),
            },
            LspResult::CodeActions(actions) => {
                if actions.is_empty() {
                    self.msg("No code actions available");
                    return;
                }
                let items = actions
                    .iter()
                    .enumerate()
                    .map(|(i, a)| PickItem {
                        label: a.title.clone(),
                        detail: a.kind.clone().unwrap_or_default(),
                        action: PickAction::CodeAction(i),
                    })
                    .collect();
                self.lsp.code_actions = actions;
                self.lsp.code_action_path = path.to_path_buf();
                self.overlay = Overlay::Picker(Picker::new("Code actions", items, false));
            }
            LspResult::Formatting(edits) => {
                let Pending::Format { doc, version } = pending else { return };
                let current = self.editor.docs.get(&doc).map(|d| d.version());
                if current != Some(version) {
                    self.err("Document changed while formatting; run :format again");
                } else if edits.is_empty() {
                    self.msg("Already formatted");
                } else {
                    self.apply_text_edits(doc, &edits);
                    self.msg(format!("Formatted ({} edits)", edits.len()));
                }
            }
        }
    }

    pub fn run_code_action(&mut self, idx: usize) {
        let Some(action) = self.lsp.code_actions.get(idx).cloned() else { return };
        if let Some(edit) = &action.edit {
            self.apply_workspace_edit(edit);
        }
        if let Some(cmd) = &action.command {
            let path = self.lsp.code_action_path.clone();
            if let Some(m) = self.lsp.manager.as_mut() {
                m.execute_command(&path, cmd);
            }
        }
        self.msg(format!("Applied: {}", action.title));
    }

    fn location_picker(&mut self, title: &str, locs: &[ez_lsp::Location]) {
        let mut files: HashMap<PathBuf, Vec<String>> = HashMap::new();
        let items = locs
            .iter()
            .map(|l| {
                let lines =
                    files.entry(l.path.clone()).or_insert_with(|| match self.editor.find_doc_by_path(&l.path) {
                        Some(id) => self.editor.docs[&id].text().lines().map(String::from).collect(),
                        None => {
                            std::fs::read_to_string(&l.path).unwrap_or_default().lines().map(String::from).collect()
                        }
                    });
                let text = lines.get(l.range.start.line as usize).map(|s| s.trim().to_string()).unwrap_or_default();
                PickItem {
                    label: format!("{}:{}", ez_workspace::display_path(&l.path, &self.root), l.range.start.line + 1),
                    detail: text,
                    action: PickAction::Location(l.path.clone(), l.range.start),
                }
            })
            .collect();
        self.overlay = Overlay::Picker(Picker::new(title, items, true));
    }

    /// Open `path` and put the cursor at an LSP position.
    pub fn goto_lsp_location(&mut self, path: &Path, pos: LspPosition) {
        self.push_jump_here();
        self.open_path(path);
        let enc = self.lsp.manager.as_ref().map(|m| m.encoding_for(path)).unwrap_or(ez_lsp::PositionEncoding::Utf16);
        let Some(doc) = self.editor.doc() else { return };
        if doc.path() != Some(path) {
            return;
        }
        let p = lsp_to_char(doc.rope(), pos, enc);
        if let Some(v) = self.editor.view_mut() {
            v.sel = Selection::point(p);
        }
        self.reveal_cursor_centered();
    }

    /// Convert LSP edits for one document into a transaction and apply it.
    pub fn apply_text_edits(&mut self, doc_id: DocId, edits: &[TextEdit]) {
        let Some(doc) = self.editor.docs.get(&doc_id) else { return };
        let enc = match (doc.path(), &self.lsp.manager) {
            (Some(p), Some(m)) => m.encoding_for(p),
            _ => ez_lsp::PositionEncoding::Utf16,
        };
        let rope = doc.rope();
        let mut changes: Vec<Change> = edits
            .iter()
            .map(|e| {
                let s = lsp_to_char(rope, e.range.start, enc);
                let en = lsp_to_char(rope, e.range.end, enc).max(s);
                Change::replace(s, en, e.new_text.replace("\r\n", "\n"))
            })
            .collect();
        changes.sort_by_key(|c| (c.start, c.end));
        // Drop overlapping edits rather than corrupting the text.
        let mut clean: Vec<Change> = Vec::with_capacity(changes.len());
        for c in changes {
            if clean.last().is_none_or(|l| l.end <= c.start) {
                clean.push(c);
            }
        }
        self.apply_transaction(doc_id, Transaction::from_changes(clean));
    }

    /// Apply edits to several files (opening them as hidden buffers).
    pub fn apply_workspace_edit(&mut self, edit: &WorkspaceEdit) -> usize {
        let mut n = 0;
        for (path, edits) in &edit.changes {
            let id = match self.load_doc(path) {
                Ok(id) => id,
                Err(e) => {
                    self.err(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            self.apply_text_edits(id, edits);
            n += 1;
        }
        n
    }

    /// Whether an active LSP server handles diagnostics for `doc`.
    pub fn has_lsp_diagnostics(&self, doc: &ez_core::Document) -> bool {
        doc.path().is_some_and(|p| self.lsp.is_doc_server_running(p) || self.lsp.diagnostics.contains_key(p))
    }

    /// Tree-sitter syntax errors for `doc_id` when no LSP server handles it.
    pub fn doc_syntax_diagnostics(&self, doc_id: DocId) -> Vec<(usize, usize, Diagnostic)> {
        let Some(doc) = self.editor.docs.get(&doc_id) else { return Vec::new() };
        if doc.language.is_none() || self.has_lsp_diagnostics(doc) {
            return Vec::new();
        }
        if doc
            .path()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "jsonc" | "json5"))
        {
            return Vec::new();
        }
        let rope = doc.rope();
        self.syntax
            .errors(doc_id.0, doc.len_chars())
            .into_iter()
            .map(|err| {
                let sl = rope.char_to_line(err.start);
                let sc = err.start - rope.line_to_char(sl);
                let el = rope.char_to_line(err.end);
                let ec = err.end - rope.line_to_char(el);
                let diag = Diagnostic {
                    range: ez_lsp::LspRange {
                        start: LspPosition { line: sl as u32, character: sc as u32 },
                        end: LspPosition { line: el as u32, character: ec as u32 },
                    },
                    severity: ez_lsp::Severity::Error,
                    message: err.message,
                    source: Some("syntax".into()),
                    code: None,
                };
                (err.start, err.end, diag)
            })
            .collect()
    }

    /// Total `(errors, warnings)` across LSP and tree-sitter syntax checks.
    pub fn diag_counts(&self) -> (usize, usize) {
        let (mut e, w) = self.lsp.counts();
        for doc in self.editor.docs.values() {
            if !self.has_lsp_diagnostics(doc) {
                e += self.doc_syntax_diagnostics(doc.id).len();
            }
        }
        (e, w)
    }

    /// Diagnostics of a document as char ranges, most severe last (so they paint on top).
    pub fn doc_diagnostics(&self, doc_id: DocId) -> Vec<(usize, usize, Diagnostic)> {
        let Some(doc) = self.editor.docs.get(&doc_id) else { return Vec::new() };
        let Some(path) = doc.path() else { return self.doc_syntax_diagnostics(doc_id) };
        let Some(diags) = self.lsp.diagnostics.get(path) else {
            return if self.lsp.is_doc_server_running(path) { Vec::new() } else { self.doc_syntax_diagnostics(doc_id) };
        };
        let enc = self.lsp.manager.as_ref().map(|m| m.encoding_for(path)).unwrap_or(ez_lsp::PositionEncoding::Utf16);
        let rope = doc.rope();
        let mut v: Vec<(usize, usize, Diagnostic)> = diags
            .iter()
            .map(|d| {
                let s = lsp_to_char(rope, d.range.start, enc);
                let e = lsp_to_char(rope, d.range.end, enc).max(s);
                (s, e, d.clone())
            })
            .collect();
        v.sort_by_key(|(s, _, d)| (std::cmp::Reverse(crate::panel::severity_rank(d.severity)), *s));
        v
    }

    /// `]d` / `[d`.
    pub fn jump_diagnostic(&mut self, forward: bool) {
        let Some(doc_id) = self.editor.view().map(|v| v.doc) else { return };
        let head = self.editor.view().map(|v| v.sel.primary().head).unwrap_or(0);
        let mut starts: Vec<(usize, String)> =
            self.doc_diagnostics(doc_id).into_iter().map(|(s, _, d)| (s, d.message)).collect();
        if starts.is_empty() {
            self.msg("No diagnostics in this file");
            return;
        }
        starts.sort_by_key(|(s, _)| *s);
        let target = if forward {
            starts.iter().find(|(s, _)| *s > head).or(starts.first())
        } else {
            starts.iter().rev().find(|(s, _)| *s < head).or(starts.last())
        };
        if let Some((pos, msg)) = target.cloned() {
            if let Some(v) = self.editor.view_mut() {
                v.sel = Selection::point(pos);
            }
            self.ensure_visible();
            self.msg(msg.lines().next().unwrap_or("").to_string());
        }
    }

    pub fn lsp_status_report(&mut self) {
        let mut out = String::new();
        match &self.lsp.manager {
            None => out.push_str("Language servers are disabled (EZ_NO_LSP).\n"),
            Some(m) => {
                let st = m.status();
                if st.is_empty() {
                    out.push_str("No language server has been started yet. Servers start when you open a file.\n");
                }
                for (name, langs, state) in st {
                    out.push_str(&format!("{name:<28} {state:<12} {}\n", langs.join(", ")));
                }
            }
        }
        out.push_str("\nSupported servers (✓ installed, install others to enable them):\n");
        let installed: HashSet<String> = ez_lsp::default_servers().into_iter().map(|s| s.name).collect();
        let mut seen = HashSet::new();
        for s in ez_lsp::known_servers() {
            if !seen.insert(s.name.clone()) {
                continue;
            }
            let mark = if installed.contains(&s.name) { "✓" } else { "·" };
            out.push_str(&format!("{mark} {:<28} {}\n", s.command, s.language_ids.join(", ")));
        }
        self.overlay = Overlay::Info(InfoPopup::new("Language servers", &out, false));
    }

    /// Word-completion context at the primary cursor: (doc, word start, prefix).
    pub fn completion_context(&self) -> Option<(DocId, usize, String)> {
        let view = self.editor.view()?;
        let doc = self.editor.docs.get(&view.doc)?;
        let rope = doc.rope();
        let head = view.sel.primary().head.min(rope.len_chars());
        let mut s = head;
        while s > 0 && text::is_word_char(rope.char(s - 1)) {
            s -= 1;
        }
        Some((doc.id, s, rope.slice(s..head).to_string()))
    }
}

/// The document's changes since `version` as sequential `(start, end, text)` edits
/// (each relative to the text after the previous one). Empty if the log no longer
/// reaches back that far, in which case the caller sends the full text.
fn sync_edits(doc: &ez_core::Document, version: u64) -> Vec<(usize, usize, String)> {
    let Some(txs) = doc.changes_since(version) else { return Vec::new() };
    let mut out = Vec::new();
    for tx in txs {
        // A transaction's changes refer to the text before it; applying them from
        // the last to the first keeps the earlier offsets valid.
        for c in tx.changes().iter().rev() {
            out.push((c.start, c.end, c.text.clone()));
        }
    }
    out
}

/// Highlight name for a semantic token, or `None` to keep tree-sitter's colour.
/// Only identifiers are taken from the server: tree-sitter already does well
/// on keywords, literals and comments.
fn semantic_highlight(token_type: &str, mods: &[&str]) -> Option<&'static str> {
    let has = |m: &str| mods.contains(&m);
    Some(match token_type {
        "namespace" => "namespace",
        "type" | "class" | "enum" | "interface" | "struct" | "typeParameter" | "concept" | "typeAlias" => {
            if has("defaultLibrary") { "type.builtin" } else { "type" }
        }
        "parameter" => "variable.parameter",
        "variable" if has("readonly") && (has("static") || has("globalScope") || has("fileScope")) => "constant",
        "variable" if has("defaultLibrary") => "variable.builtin",
        "variable" => "variable",
        "property" => "property",
        "enumMember" => "constant",
        "function" if has("defaultLibrary") => "function.builtin",
        "function" => "function",
        "method" => "function.method",
        "macro" => "function.macro",
        "decorator" => "attribute",
        _ => return None,
    })
}

/// Convert decoded tokens to char-offset spans sorted by start.
fn semantic_spans(
    rope: &ez_core::Rope,
    tokens: &[ez_lsp::SemanticToken],
    types: &[String],
    modifiers: &[String],
    enc: ez_lsp::PositionEncoding,
) -> Vec<ez_syntax::Span> {
    let index = |name: &str| ez_syntax::HIGHLIGHT_NAMES.iter().position(|n| *n == name);
    let lines = rope.len_lines() as u32;
    let mut out = Vec::new();
    for t in tokens {
        if t.line >= lines {
            continue;
        }
        let Some(ty) = types.get(t.token_type as usize) else { continue };
        let mods: Vec<&str> = modifiers
            .iter()
            .enumerate()
            .filter(|(i, _)| *i < 32 && t.modifiers & (1 << i) != 0)
            .map(|(_, m)| m.as_str())
            .collect();
        let Some(h) = semantic_highlight(ty, &mods).and_then(index) else { continue };
        let start = lsp_to_char(rope, LspPosition { line: t.line, character: t.start }, enc);
        let end = lsp_to_char(rope, LspPosition { line: t.line, character: t.start + t.length }, enc);
        if start < end {
            out.push(ez_syntax::Span { start, end, highlight: h });
        }
    }
    out.sort_by_key(|s| s.start);
    out
}
