//! Debug Adapter Protocol client for the ez editor.
//!
//! The crate mirrors `ez-lsp`: no async runtime, one writer thread and one reader thread per adapter
//! connection, and every message from the adapter is reported through an [`EventSink`] callback as a
//! [`DapEvent`]. The callback runs on a background thread; the UI typically forwards events into its own
//! loop through a channel and then reads [`SessionState`] with [`DapSession::with_state`].
//!
//! # Pieces
//!
//! * [`Adapter`] / [`builtin_adapters`]: the registry of known debug adapters (`lldb-dap`, `gdb -i dap`,
//!   `codelldb`, `debugpy`, `js-debug`, `php-debug`, and `java` which is explained as unavailable). Each knows
//!   which launch-config `type` values it serves, how to find and spawn itself ([`Adapter::resolve`] returns a
//!   [`Connection`] or an explanation including an install hint) and how to massage launch arguments for its
//!   dialect.
//! * [`LaunchConfig`]: launch configurations from `.ez/launch.toml` ([`LAUNCH_TOML`], format below) and
//!   `.vscode/launch.json` ([`VSCODE_LAUNCH_JSON`], JSON with comments and trailing commas) via
//!   [`load_configs`]; [`default_configs`] synthesizes one when the project has none, and
//!   [`write_starter_config`] creates a commented `.ez/launch.toml`.
//! * [`prepare`]: config + [`SubstVars`] + adapters → [`StartOptions`] (variables substituted, adapter
//!   resolved). [`DapSession::start`] then runs the whole session lifecycle.
//!
//! # Session lifecycle
//!
//! [`DapSession::start`] spawns or connects to the adapter and immediately sends `initialize`
//! (`clientID: "ez"`, 1-based lines and columns, `pathFormat: "path"`, `supportsVariableType`,
//! `supportsRunInTerminalRequest`, `supportsStartDebuggingRequest`, `supportsInvalidatedEvent`). When the
//! response arrives, [`DapEvent::Initialized`] is emitted and the `launch`/`attach` request is sent with the
//! user's arguments without waiting for its response (debugpy, for one, answers `launch` only after
//! `configurationDone`). On the adapter's `initialized` event the session sends `setBreakpoints` for every
//! file, `setFunctionBreakpoints` (if supported and any exist) and `setExceptionBreakpoints` (if the adapter
//! declares filters; the enabled set defaults to none), waits for their answers and then sends
//! `configurationDone` (if supported), after which [`DapEvent::Configured`] is emitted. A failing `launch`
//! is reported as [`DapEvent::Error`] and the session disconnects.
//!
//! When the program stops, the session updates the state and automatically fetches `threads` and the stack
//! trace of the stopped thread (first 100 frames), reporting [`DapEvent::ThreadsChanged`] and
//! [`DapEvent::StackChanged`]; the UI usually jumps to the top frame on `StackChanged` for the stopped thread.
//! After `terminated`, the session sends `disconnect` itself; when the adapter closes its output,
//! [`DapEvent::AdapterExited`] is the last event of a session.
//! Dropping the [`DapSession`] disconnects (terminating a launched debuggee), closes the connection and kills
//! the adapter process if it has not exited after two seconds. [`DapEvent::Continued`] may arrive twice for one
//! resume (once synthesized from the successful request, once from the adapter's own `continued` event).
//!
//! # Requests and results
//!
//! Request methods on [`DapSession`] are synchronous and never block on the adapter. Each returns
//! `Option<RequestId>`: the DAP `seq` of the request, or `None` if it was not sent (the session ended, or the
//! adapter lacks the capability, e.g. [`DapSession::restart`] without `supportsRestartRequest`, in which case
//! the UI terminates and starts a new session). The answer arrives later as
//! [`DapEvent::Response`] `{ id, kind, result }`, where `id` is that `RequestId`, `kind` the
//! [`RequestKind`] and `result` a typed [`DapResult`] (or [`DapResult::Error`]). Requests the session makes
//! on its own (lifecycle, auto fetch on stop) never produce `Response` events; they show up as the specific
//! state events instead. Results that change the state (threads, stack traces, breakpoints) update
//! [`SessionState`] *and* emit the state event, whether the UI asked or the session did.
//!
//! # Coordinates
//!
//! **All lines and columns in this API are 0-based**, matching the editor's rope; the protocol uses 1-based
//! values (the client announces `linesStartAt1`/`columnsStartAt1`) and the conversion happens only at the
//! protocol boundary. Paths are absolute file system paths; breakpoint maps are keyed by the path the UI
//! passed in.
//!
//! # Reverse requests
//!
//! `runInTerminal` is reported as [`DapEvent::RunInTerminal`]; the UI opens a terminal and answers with
//! [`DapSession::reply_run_in_terminal`] (process id, or an error). `startDebugging` (js-debug spawns a
//! child session per debuggee this way) is reported as [`DapEvent::StartDebugging`]; the UI either calls
//! [`DapSession::start_child`] (connects a new session to the same adapter with the given configuration) and
//! replies `Ok`, or replies with an error via [`DapSession::reply_start_debugging`].
//!
//! # `.ez/launch.toml`
//!
//! ```toml
//! [[configuration]]
//! name = "Debug ez"                 # shown in the picker (required)
//! type = "lldb-dap"                 # adapter type (required): lldb-dap, gdb, codelldb, debugpy, pwa-node, php …
//! request = "launch"                # "launch" (default) or "attach"
//! program = "${workspaceFolder}/target/debug/ez"
//! args = ["--flag", "${file}"]
//! cwd = "${workspaceFolder}"
//! env = { RUST_LOG = "debug" }
//! stopOnEntry = false
//! preLaunchTask = "cargo build"     # not sent to the adapter; the UI may run the task first
//! # any other key is passed to the adapter unchanged (camelCase, as the adapter documents it):
//! initCommands = ["settings set target.x86-disassembly-flavor intel"]
//! ```
//!
//! Every string value may use `${workspaceFolder}`, `${workspaceFolderBasename}`, `${file}`,
//! `${relativeFile}`, `${fileBasename}`, `${fileBasenameNoExtension}`, `${fileDirname}`, `${fileExtname}`,
//! `${lineNumber}`, `${cwd}`, `${userHome}`, `${pathSeparator}` and `${env:NAME}`; `${input:…}` and
//! `${command:…}` are rejected with an error. VS Code's per-OS sections (`"linux": {…}`) are merged.

mod adapters;
mod framing;
mod jsonc;
mod launch;
mod parse;
mod session;

use std::collections::BTreeMap;
use std::path::PathBuf;

pub use adapters::{Adapter, builtin_adapters, command_exists, dap_data_dir, find_adapter};
pub use framing::{FrameParser, encode_frame};
pub use jsonc::strip_jsonc;
pub use launch::{
    ConfigSource, LAUNCH_TOML, LaunchConfig, SubstVars, VSCODE_LAUNCH_JSON, default_configs, load_configs,
    parse_launch_json, parse_launch_toml, prepare, substitute, substitute_value, write_starter_config,
};
pub use session::DapSession;

/// Identifies a session in events (unique per process).
pub type SessionId = u64;

/// The DAP `seq` of a request sent through the public API; echoed in [`DapEvent::Response`].
pub type RequestId = i64;

/// Callback receiving events from adapter threads.
pub type EventSink = std::sync::Arc<dyn Fn(DapEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestType {
    Launch,
    Attach,
}

impl RequestType {
    pub fn as_str(self) -> &'static str {
        match self {
            RequestType::Launch => "launch",
            RequestType::Attach => "attach",
        }
    }

    pub fn parse(s: &str) -> Option<RequestType> {
        match s {
            "launch" => Some(RequestType::Launch),
            "attach" => Some(RequestType::Attach),
            _ => None,
        }
    }
}

/// How to reach a debug adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    /// Spawn `command` and speak DAP over its stdin/stdout (stderr becomes [`DapEvent::Log`]).
    Stdio { command: String, args: Vec<String> },
    /// Spawn `command`, then connect over TCP to `host`. Every `${port}` in `args` is replaced by a free local
    /// port first (e.g. `node dapDebugServer.js ${port}`). Connecting is retried for up to 10 seconds.
    SpawnTcp { command: String, args: Vec<String>, host: String },
    /// Connect to an adapter that is already listening.
    Tcp { host: String, port: u16 },
}

/// Everything [`DapSession::start`] needs. Usually built by [`prepare`].
#[derive(Debug, Clone)]
pub struct StartOptions {
    /// Sent as `adapterID` in `initialize`, e.g. "lldb-dap".
    pub adapter_id: String,
    pub connection: Connection,
    /// Working directory of a spawned adapter process (default: the current directory).
    pub cwd: Option<PathBuf>,
    /// Extra environment for a spawned adapter process.
    pub env: Vec<(String, String)>,
    pub request: RequestType,
    /// The `launch`/`attach` arguments, already substituted.
    pub arguments: serde_json::Value,
    /// Initial source breakpoints per absolute path (0-based lines).
    pub breakpoints: BTreeMap<PathBuf, Vec<Breakpoint>>,
    pub function_breakpoints: Vec<FunctionBreakpoint>,
    /// Enabled exception filter ids (see [`Capabilities::exception_filters`]). Default: none.
    pub exception_filters: Vec<String>,
}

impl StartOptions {
    pub fn new(adapter_id: &str, connection: Connection, request: RequestType, arguments: serde_json::Value) -> Self {
        Self {
            adapter_id: adapter_id.to_string(),
            connection,
            cwd: None,
            env: Vec::new(),
            request,
            arguments,
            breakpoints: BTreeMap::new(),
            function_breakpoints: Vec::new(),
            exception_filters: Vec::new(),
        }
    }
}

/// A source breakpoint. As input only `line`, `column`, `condition`, `hit_condition` and `log_message` matter;
/// the session fills in `verified`, `message`, `id` and may move `line` to where the adapter placed it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Breakpoint {
    /// 0-based line.
    pub line: usize,
    /// 0-based column, if the breakpoint targets a column.
    pub column: Option<usize>,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
    /// Logpoint message (`{expr}` interpolation is done by the adapter); the program does not stop.
    pub log_message: Option<String>,
    pub verified: bool,
    /// Why the breakpoint is not verified, or other adapter information.
    pub message: Option<String>,
    /// Adapter-assigned id, used to apply `breakpoint` events.
    pub id: Option<i64>,
}

impl Breakpoint {
    pub fn new(line: usize) -> Self {
        Self { line, ..Self::default() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FunctionBreakpoint {
    pub name: String,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
    pub verified: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    pub id: i64,
    pub name: String,
    /// Source file, when the frame has one on disk.
    pub path: Option<PathBuf>,
    /// The source's display name (useful when there is only a `source_ref`).
    pub source_name: Option<String>,
    /// Set when the source must be fetched with [`DapSession::source`] (no path, or generated code).
    pub source_ref: Option<i64>,
    /// 0-based line (0 when the adapter has no line information).
    pub line: usize,
    /// 0-based column.
    pub column: usize,
    /// "normal", "label" or "subtle" (frames the UI may dim).
    pub presentation_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub name: String,
    /// Pass to [`DapSession::variables`].
    pub variables_reference: i64,
    pub named_variables: Option<u64>,
    pub indexed_variables: Option<u64>,
    /// Fetching the variables is expensive; the UI should not expand it automatically.
    pub expensive: bool,
    /// "arguments", "locals", "registers", …
    pub presentation_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub type_name: Option<String>,
    /// Expression that evaluates to this variable (for "add to watch").
    pub evaluate_name: Option<String>,
    /// Non-zero if the variable has children; pass to [`DapSession::variables`].
    pub variables_reference: i64,
    pub named_variables: Option<u64>,
    /// Number of indexed children; page through them with `start`/`count`.
    pub indexed_variables: Option<u64>,
}

/// The result of `evaluate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluated {
    pub result: String,
    pub type_name: Option<String>,
    pub variables_reference: i64,
    pub named_variables: Option<u64>,
    pub indexed_variables: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalContext {
    Watch,
    Repl,
    Hover,
    Clipboard,
}

impl EvalContext {
    pub fn as_str(self) -> &'static str {
        match self {
            EvalContext::Watch => "watch",
            EvalContext::Repl => "repl",
            EvalContext::Hover => "hover",
            EvalContext::Clipboard => "clipboard",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputCategory {
    /// Adapter / debugger messages (the DAP default).
    Console,
    /// Debuggee stdout.
    Stdout,
    /// Debuggee stderr.
    Stderr,
    /// Messages the adapter wants the user to notice.
    Important,
}

/// One `output` event. `text` is a chunk as sent by the adapter and need not end in a newline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputLine {
    pub category: OutputCategory,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionFilter {
    pub filter: String,
    pub label: String,
    pub description: Option<String>,
    /// Enabled by default in VS Code (ez enables nothing unless asked).
    pub default: bool,
    pub supports_condition: bool,
}

/// The adapter capabilities ez cares about, plus the raw JSON.
#[derive(Debug, Clone, Default)]
pub struct Capabilities {
    pub supports_configuration_done: bool,
    pub supports_function_breakpoints: bool,
    pub supports_conditional_breakpoints: bool,
    pub supports_hit_conditional_breakpoints: bool,
    pub supports_log_points: bool,
    pub supports_set_variable: bool,
    pub supports_restart_request: bool,
    pub supports_terminate_request: bool,
    pub supports_evaluate_for_hovers: bool,
    pub supports_step_back: bool,
    pub supports_completions: bool,
    pub supports_loaded_sources: bool,
    pub exception_filters: Vec<ExceptionFilter>,
    pub raw: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    /// Waiting for the `initialize` response.
    Initializing,
    /// `launch`/`attach` sent; breakpoints and `configurationDone` are being exchanged.
    Configuring,
    Running,
    Stopped,
    /// The debuggee is gone (`terminated` event); the adapter may still be shutting down.
    Terminated,
    /// The adapter connection is closed; see [`SessionState::end_message`].
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub name: String,
    pub pid: Option<i64>,
}

/// Maximum number of [`OutputLine`]s kept in [`SessionState::output`].
pub const OUTPUT_LIMIT: usize = 5000;

/// Everything the UI needs to render a debug session.
#[derive(Debug, Clone)]
pub struct SessionState {
    pub status: SessionStatus,
    pub capabilities: Capabilities,
    pub threads: Vec<Thread>,
    /// The thread of the last `stopped` event (or the first thread if the adapter did not say).
    pub stopped_thread: Option<i64>,
    /// "breakpoint", "step", "exception", "pause", "entry", …
    pub stop_reason: Option<String>,
    pub stop_description: Option<String>,
    /// Stack frames per thread, fetched while stopped; cleared whenever execution resumes.
    pub stacks: BTreeMap<i64, Vec<StackFrame>>,
    /// Total frames per thread if the adapter reported it.
    pub total_frames: BTreeMap<i64, usize>,
    /// Source breakpoints per path, with verification results.
    pub breakpoints: BTreeMap<PathBuf, Vec<Breakpoint>>,
    pub function_breakpoints: Vec<FunctionBreakpoint>,
    /// Enabled exception filter ids.
    pub exception_filters: Vec<String>,
    /// Last [`OUTPUT_LIMIT`] output chunks (telemetry is dropped).
    pub output: Vec<OutputLine>,
    pub process: Option<ProcessInfo>,
    pub exit_code: Option<i64>,
    /// Why the session ended, once `status` is [`SessionStatus::Ended`].
    pub end_message: Option<String>,
}

/// A `runInTerminal` reverse request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunInTerminalRequest {
    /// "integrated" or "external".
    pub kind: String,
    pub title: Option<String>,
    pub cwd: PathBuf,
    /// Program and arguments.
    pub args: Vec<String>,
    /// Environment changes; `None` means "unset".
    pub env: Vec<(String, Option<String>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Continue,
    Next,
    StepIn,
    StepOut,
    Pause,
    Restart,
    Terminate,
    Disconnect,
    Threads,
    StackTrace,
    Scopes,
    Variables,
    Evaluate,
    SetVariable,
    Source,
    SetBreakpoints,
    SetFunctionBreakpoints,
    SetExceptionBreakpoints,
    /// [`DapSession::request_raw`].
    Raw,
}

#[derive(Debug, Clone)]
pub enum DapResult {
    /// Success without interesting data (continue, step, pause, restart, terminate, disconnect, exception
    /// and function breakpoints).
    Ack,
    Threads(Vec<Thread>),
    StackTrace {
        thread_id: i64,
        start_frame: usize,
        frames: Vec<StackFrame>,
        total_frames: Option<usize>,
    },
    Scopes {
        frame_id: i64,
        scopes: Vec<Scope>,
    },
    /// One page of children of `variables_reference`.
    Variables {
        variables_reference: i64,
        start: Option<u64>,
        variables: Vec<Variable>,
    },
    Evaluate {
        expression: String,
        context: EvalContext,
        result: Evaluated,
    },
    /// The new value of the variable `name` in container `variables_reference`.
    SetVariable {
        variables_reference: i64,
        variable: Variable,
    },
    Source {
        source_ref: i64,
        content: String,
        mime_type: Option<String>,
    },
    /// The breakpoints of `path` after the adapter placed them.
    Breakpoints {
        path: PathBuf,
        breakpoints: Vec<Breakpoint>,
    },
    /// Body of a [`DapSession::request_raw`] response.
    Raw(serde_json::Value),
    Error(String),
}

#[derive(Debug, Clone)]
pub enum DapEvent {
    /// `initialize` succeeded; `launch`/`attach` has been sent.
    Initialized {
        session: SessionId,
        capabilities: Capabilities,
    },
    /// Breakpoints were sent and `configurationDone` acknowledged: the program is running.
    Configured {
        session: SessionId,
    },
    /// A session-level failure (initialize or launch failed, could not connect, …).
    Error {
        session: SessionId,
        message: String,
    },
    CapabilitiesChanged {
        session: SessionId,
    },
    Stopped {
        session: SessionId,
        thread_id: Option<i64>,
        reason: String,
        description: Option<String>,
        text: Option<String>,
        all_threads_stopped: bool,
        hit_breakpoint_ids: Vec<i64>,
    },
    /// Execution resumed (`continued` event, or a successful continue/step/restart request).
    Continued {
        session: SessionId,
        thread_id: Option<i64>,
        all_threads: bool,
    },
    /// [`SessionState::threads`] changed.
    ThreadsChanged {
        session: SessionId,
    },
    /// [`SessionState::stacks`] for `thread_id` changed.
    StackChanged {
        session: SessionId,
        thread_id: i64,
    },
    /// [`SessionState::breakpoints`] for `path` changed (verification, adjusted lines).
    BreakpointsChanged {
        session: SessionId,
        path: PathBuf,
    },
    Output {
        session: SessionId,
        category: OutputCategory,
        text: String,
    },
    Process {
        session: SessionId,
        info: ProcessInfo,
    },
    Exited {
        session: SessionId,
        exit_code: i64,
    },
    /// The debuggee terminated; `restart` carries the adapter's restart data if it asked to be restarted.
    Terminated {
        session: SessionId,
        restart: Option<serde_json::Value>,
    },
    /// Some state should be fetched again ("all", "stacks", "threads", "variables").
    Invalidated {
        session: SessionId,
        areas: Vec<String>,
        thread_id: Option<i64>,
        frame_id: Option<i64>,
    },
    /// Reverse request: answer with [`DapSession::reply_run_in_terminal`].
    RunInTerminal {
        session: SessionId,
        request_seq: i64,
        request: RunInTerminalRequest,
    },
    /// Reverse request: call [`DapSession::start_child`] and/or [`DapSession::reply_start_debugging`].
    StartDebugging {
        session: SessionId,
        request_seq: i64,
        request: RequestType,
        configuration: serde_json::Value,
    },
    /// Answer to a request made through the public API.
    Response {
        session: SessionId,
        id: RequestId,
        kind: RequestKind,
        result: DapResult,
    },
    /// Adapter stderr and protocol diagnostics.
    Log {
        session: SessionId,
        message: String,
    },
    /// The adapter connection closed; the session is over.
    AdapterExited {
        session: SessionId,
        message: String,
    },
}

impl DapEvent {
    pub fn session(&self) -> SessionId {
        match self {
            DapEvent::Initialized { session, .. }
            | DapEvent::Configured { session }
            | DapEvent::Error { session, .. }
            | DapEvent::CapabilitiesChanged { session }
            | DapEvent::Stopped { session, .. }
            | DapEvent::Continued { session, .. }
            | DapEvent::ThreadsChanged { session }
            | DapEvent::StackChanged { session, .. }
            | DapEvent::BreakpointsChanged { session, .. }
            | DapEvent::Output { session, .. }
            | DapEvent::Process { session, .. }
            | DapEvent::Exited { session, .. }
            | DapEvent::Terminated { session, .. }
            | DapEvent::Invalidated { session, .. }
            | DapEvent::RunInTerminal { session, .. }
            | DapEvent::StartDebugging { session, .. }
            | DapEvent::Response { session, .. }
            | DapEvent::Log { session, .. }
            | DapEvent::AdapterExited { session, .. } => *session,
        }
    }
}
