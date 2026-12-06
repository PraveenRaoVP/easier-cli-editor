//! Language Server Protocol client for the ez editor.
//!
//! [`LspManager`] spawns one server process per (server config, project root), speaks JSON-RPC over stdio on
//! background threads, and reports everything through an [`EventSink`] callback as [`LspEvent`]s.
//! Positions on the API are rope char indices; conversion to the negotiated LSP encoding happens here.

mod config;
mod framing;
mod manager;
mod parse;
mod position;
mod server;
mod uri;

use std::path::PathBuf;

pub use config::{DATA_DIR_ARG, command_exists, data_dir, default_servers, known_servers};
pub use framing::{FrameParser, encode_frame};
pub use manager::{LspManager, lsp_language_id};
pub use parse::strip_snippet;
pub use position::{char_to_lsp, lsp_to_char};
pub use uri::{path_to_uri, uri_to_path};

pub type RequestId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionEncoding {
    Utf8,
    Utf16,
    Utf32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LspPosition {
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LspRange {
    pub start: LspPosition,
    pub end: LspPosition,
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Display name, e.g. "clangd".
    pub name: String,
    /// ez language ids handled by this server.
    pub language_ids: Vec<String>,
    pub command: String,
    /// Arguments; [`DATA_DIR_ARG`] is replaced by a per-project data directory at spawn time.
    pub args: Vec<String>,
    /// Files whose presence marks a project root (searched upwards from the file).
    pub root_markers: Vec<String>,
    pub initialization_options: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Information,
    Hint,
}

#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub range: LspRange,
    pub severity: Severity,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TextEdit {
    pub range: LspRange,
    pub new_text: String,
}

#[derive(Debug, Clone)]
pub struct CompletionItem {
    pub label: String,
    /// Human readable kind: "Method", "Class", ...
    pub kind: Option<String>,
    pub detail: Option<String>,
    pub documentation: Option<String>,
    /// Text to insert, with snippet syntax stripped.
    pub insert_text: String,
    pub edit_range: Option<LspRange>,
    pub additional_edits: Vec<TextEdit>,
    pub sort_text: Option<String>,
    pub filter_text: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Location {
    pub path: PathBuf,
    pub range: LspRange,
}

#[derive(Debug, Clone)]
pub struct SignatureHelp {
    pub label: String,
    pub documentation: Option<String>,
    /// Char offsets of the active parameter within `label`.
    pub active_parameter: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceEdit {
    pub changes: Vec<(PathBuf, Vec<TextEdit>)>,
}

#[derive(Debug, Clone)]
pub struct CodeAction {
    pub title: String,
    pub kind: Option<String>,
    pub edit: Option<WorkspaceEdit>,
    /// An LSP `Command` object; pass it to [`LspManager::execute_command`].
    pub command: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub enum LspResult {
    Completion(Vec<CompletionItem>),
    Hover(Option<String>),
    Locations(Vec<Location>),
    SignatureHelp(Option<SignatureHelp>),
    Rename(Option<WorkspaceEdit>),
    CodeActions(Vec<CodeAction>),
    Formatting(Vec<TextEdit>),
    /// `(start_line, end_line)` pairs, 0-based, as the server sent them.
    FoldingRanges(Vec<(u32, u32)>),
    /// Decoded tokens (absolute positions, in the negotiated encoding) and the legend.
    SemanticTokens {
        tokens: Vec<SemanticToken>,
        types: Vec<String>,
        modifiers: Vec<String>,
    },
    Error(String),
}

/// One semantic token. `start` and `length` are in the negotiated position encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticToken {
    pub line: u32,
    pub start: u32,
    pub length: u32,
    /// Index into the legend's token types.
    pub token_type: u32,
    /// Bit set over the legend's token modifiers.
    pub modifiers: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Completion,
    Hover,
    Definition,
    References,
    Implementation,
    SignatureHelp,
    Rename,
    CodeAction,
    Formatting,
    FoldingRange,
    SemanticTokens,
}

#[derive(Debug, Clone)]
pub enum LspEvent {
    Diagnostics { path: PathBuf, diagnostics: Vec<Diagnostic> },
    Response { id: RequestId, kind: RequestKind, path: PathBuf, result: LspResult },
    ServerStarted { name: String, encoding: PositionEncoding },
    ServerExited { name: String, message: String },
    Progress { name: String, message: String, done: bool },
    ShowMessage { name: String, message: String, error: bool },
    Log { name: String, message: String },
    ApplyEdit(WorkspaceEdit),
}

/// Callback receiving events from server threads.
pub type EventSink = std::sync::Arc<dyn Fn(LspEvent) + Send + Sync>;
