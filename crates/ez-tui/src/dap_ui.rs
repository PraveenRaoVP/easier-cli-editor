//! Debugger front-end over ez-dap: breakpoints (plain, conditional, hit
//! count, logpoints) in the gutter, launch/attach configurations from
//! `.ez/launch.toml` / `.vscode/launch.json` (or sensible defaults), stepping,
//! the current line, and two panel tabs: DEBUG (call stack, variables tree,
//! watch expressions, breakpoints) and CONSOLE (program output and a REPL).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ez_core::{Key, KeyCode};
use ez_dap::{
    Breakpoint, DapEvent, DapResult, DapSession, EvalContext, Evaluated, LaunchConfig, OutputCategory, RequestId,
    RequestType, Scope, SessionId, SessionStatus, StackFrame, SubstVars, Variable,
};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};

use crate::app::{App, Focus, Hit};
use crate::panel::PanelTab;
use crate::render::{fill, put_str};
use crate::ui::{LineInput, Overlay, PickAction, PickItem, Picker, Prompt, PromptAction};

const CONSOLE_CAP: usize = 5000;

/// A breakpoint as stored in the session file:
/// (file, 0-based line, condition, hit condition, log message).
pub type SavedBreakpoint = (PathBuf, usize, Option<String>, Option<String>, Option<String>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleKind {
    Out,
    Err,
    Info,
    Input,
    Result,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugHit {
    Section(usize, usize),
    Console,
}

/// What an evaluate request was for.
enum EvalFor {
    Watch(String),
    Repl,
}

#[derive(Default)]
pub struct DebugState {
    /// Source breakpoints (0-based lines), kept when no session runs.
    pub breakpoints: BTreeMap<PathBuf, Vec<Breakpoint>>,
    sessions: Vec<DapSession>,
    /// Session shown in the panels (the newest child for js-debug).
    current: Option<SessionId>,
    pub config_name: String,
    /// Location of the selected frame.
    pub stopped: Option<(PathBuf, usize)>,
    thread: Option<i64>,
    frame: usize,
    scopes: Vec<Scope>,
    vars: HashMap<i64, Vec<Variable>>,
    requested: HashSet<i64>,
    /// Expanded variable rows, by name path (kept across steps).
    expanded: HashSet<String>,
    pub watches: Vec<String>,
    watch_values: HashMap<String, Result<Evaluated, String>>,
    evals: HashMap<(SessionId, RequestId), EvalFor>,
    console: Vec<(ConsoleKind, String)>,
    console_scroll: usize,
    pub unread: bool,
    repl: LineInput,
    history: Vec<String>,
    history_pos: Option<usize>,
    /// Focused section of the DEBUG tab: stack, variables, watch, breakpoints.
    section: usize,
    sel: [usize; 4],
    scroll: [usize; 4],
    rows: usize,
    /// Configuration waiting for its preLaunchTask.
    pending: Option<(String, LaunchConfig)>,
}

struct VarRow {
    depth: u16,
    path: String,
    name: String,
    value: String,
    type_name: Option<String>,
    reference: i64,
    /// Container whose `set_variable` changes this row (0 for scopes).
    parent: i64,
}

fn is_running(s: SessionStatus) -> bool {
    !matches!(s, SessionStatus::Terminated | SessionStatus::Ended)
}

impl DebugState {
    fn session(&self) -> Option<&DapSession> {
        let id = self.current?;
        self.sessions.iter().find(|s| s.id() == id).or(self.sessions.first())
    }

    pub fn active(&self) -> bool {
        self.sessions.iter().any(|s| !s.is_ended())
    }

    pub fn is_stopped(&self) -> bool {
        self.session().is_some_and(|s| s.status() == SessionStatus::Stopped)
    }

    fn frames(&self) -> Vec<StackFrame> {
        let (Some(s), Some(t)) = (self.session(), self.thread) else { return Vec::new() };
        s.with_state(|st| st.stacks.get(&t).cloned().unwrap_or_default())
    }

    fn frame_id(&self) -> Option<i64> {
        self.frames().get(self.frame).map(|f| f.id)
    }

    fn push_console(&mut self, kind: ConsoleKind, text: &str) {
        let text = text.strip_suffix('\n').unwrap_or(text);
        for line in text.split('\n') {
            if self.console.len() >= CONSOLE_CAP {
                self.console.remove(0);
            }
            self.console.push((kind, line.replace('\t', "    ")));
            if self.console_scroll > 0 {
                self.console_scroll += 1;
            }
        }
    }

    /// Breakpoints of `path` with the adapter's verification when a session runs.
    pub fn breakpoints_for(&self, path: &Path) -> Vec<Breakpoint> {
        if let Some(s) = self.session().filter(|s| !s.is_ended()) {
            let live = s.with_state(|st| st.breakpoints.get(path).cloned());
            if let Some(b) = live {
                return b;
            }
        }
        self.breakpoints.get(path).cloned().unwrap_or_default()
    }

    fn var_rows(&self) -> Vec<VarRow> {
        fn walk(st: &DebugState, out: &mut Vec<VarRow>, reference: i64, depth: u16, prefix: &str) {
            let Some(children) = st.vars.get(&reference) else { return };
            for v in children {
                let path = format!("{prefix}/{}", v.name);
                out.push(VarRow {
                    depth,
                    path: path.clone(),
                    name: v.name.clone(),
                    value: v.value.clone(),
                    type_name: v.type_name.clone(),
                    reference: v.variables_reference,
                    parent: reference,
                });
                if v.variables_reference > 0 && st.expanded.contains(&path) && out.len() < 5000 {
                    walk(st, out, v.variables_reference, depth + 1, &path);
                }
            }
        }
        let mut out = Vec::new();
        for s in &self.scopes {
            let path = s.name.clone();
            out.push(VarRow {
                depth: 0,
                path: path.clone(),
                name: s.name.clone(),
                value: String::new(),
                type_name: None,
                reference: s.variables_reference,
                parent: 0,
            });
            if self.expanded.contains(&path) {
                walk(self, &mut out, s.variables_reference, 1, &path);
            }
        }
        out
    }

    fn all_breakpoints(&self) -> Vec<(PathBuf, Breakpoint)> {
        let paths: Vec<PathBuf> = self.breakpoints.keys().cloned().collect();
        paths.into_iter().flat_map(|p| self.breakpoints_for(&p).into_iter().map(move |b| (p.clone(), b))).collect()
    }
}

impl App {
    fn dap_sink(&self) -> ez_dap::EventSink {
        let tx = std::sync::Mutex::new(self.events.clone());
        Arc::new(move |ev: DapEvent| {
            if let Ok(tx) = tx.lock() {
                tx.apply(move |app| app.dap_event(ev));
            }
        })
    }

    fn debug_configs(&mut self) -> Vec<LaunchConfig> {
        let (configs, warnings) = ez_dap::load_configs(&self.root);
        if let Some(w) = warnings.first() {
            self.err(w.clone());
        }
        if !configs.is_empty() {
            return configs;
        }
        let (lang, file) = match self.editor.doc() {
            Some(d) => (d.language.clone().unwrap_or_default(), d.path().map(Path::to_path_buf)),
            None => (String::new(), None),
        };
        let mut out = ez_dap::default_configs(&lang, file.as_deref(), &self.root, &ez_dap::builtin_adapters());
        if out.is_empty() {
            // Guess from the workspace when the current buffer says nothing.
            for (lang, marker) in [("rust", "Cargo.toml"), ("python", "pyproject.toml"), ("javascript", "package.json")]
            {
                if self.root.join(marker).exists() {
                    out = ez_dap::default_configs(lang, None, &self.root, &ez_dap::builtin_adapters());
                    break;
                }
            }
        }
        out
    }

    /// `:debug [name|stop|restart|pause|attach]`, F5.
    pub fn debug_command(&mut self, args: &str) {
        match args {
            "stop" => return self.debug_stop(),
            "restart" => return self.debug_restart(),
            "pause" => return self.debug_step(Step::Pause),
            "continue" => return self.debug_step(Step::Continue),
            _ => {}
        }
        if args.is_empty() && self.debug.active() {
            return self.debug_step(Step::Continue);
        }
        let configs = self.debug_configs();
        if configs.is_empty() {
            return self.err("No debug configuration: :debuginit writes .ez/launch.toml");
        }
        let attach_only = args == "attach";
        let candidates: Vec<&LaunchConfig> = configs
            .iter()
            .filter(|c| !attach_only || c.request == RequestType::Attach)
            .filter(|c| args.is_empty() || attach_only || c.name == args)
            .collect();
        match candidates.len() {
            0 => self.err(format!("No debug configuration named {args}")),
            1 => {
                let c = candidates[0].clone();
                self.debug_start(c);
            }
            _ => {
                let items = candidates
                    .iter()
                    .map(|c| {
                        let req = if c.request == RequestType::Attach { "attach" } else { "launch" };
                        let note = c.note.clone().map(|n| format!(" · {n}")).unwrap_or_default();
                        PickItem::new(
                            &c.name,
                            &format!("{} {req}{note}", c.adapter_type),
                            PickAction::RunCommand(format!("debug {}", c.name)),
                        )
                    })
                    .collect();
                self.overlay = Overlay::Picker(Picker::new("Debug configuration", items, false));
            }
        }
    }

    fn debug_start(&mut self, config: LaunchConfig) {
        if self.debug.active() {
            self.debug_stop();
        }
        if let Some(task) = config.pre_launch_task.clone() {
            self.debug.pending = Some((task.clone(), config));
            self.run_task(&task);
            return;
        }
        let file = self.editor.doc().and_then(|d| d.path().map(Path::to_path_buf));
        let line = self
            .editor
            .view()
            .zip(self.editor.doc())
            .map(|(v, d)| d.rope().char_to_line(v.sel.primary().head.min(d.len_chars())));
        let vars = SubstVars { workspace_folder: self.root.clone(), file, line };
        let mut config = config;
        // The environment profile applies to launched programs.
        let profile = self.profile_env();
        if config.request == RequestType::Launch && !profile.is_empty() {
            let env = config.body.entry("env").or_insert_with(|| serde_json::Value::Object(Default::default()));
            if let Some(map) = env.as_object_mut() {
                for (k, v) in profile {
                    map.entry(k).or_insert(serde_json::Value::String(v));
                }
            }
        }
        let mut opts = match ez_dap::prepare(&config, &vars, &ez_dap::builtin_adapters()) {
            Ok(o) => o,
            Err(e) => return self.err(e),
        };
        opts.breakpoints = self.debug.breakpoints.clone();
        if opts.cwd.is_none() {
            opts.cwd = Some(self.root.clone());
        }
        match DapSession::start(opts, self.dap_sink()) {
            Ok(s) => {
                self.debug.current = Some(s.id());
                self.debug.sessions = vec![s];
                self.debug.config_name = config.name.clone();
                self.debug.console.clear();
                self.debug.console_scroll = 0;
                self.debug_clear_frame();
                self.debug.push_console(ConsoleKind::Info, &format!("Starting {} …", config.name));
                if let Some(n) = &config.note {
                    self.debug.push_console(ConsoleKind::Info, n);
                }
                self.show_panel(PanelTab::Console, false);
                self.msg(format!("Debugging {}", config.name));
            }
            Err(e) => self.err(format!("Could not start the debug adapter: {e}")),
        }
    }

    /// A task finished: start the debug session waiting for it.
    pub fn debug_task_finished(&mut self, name: &str, code: Option<i32>) {
        let Some((task, _)) = &self.debug.pending else { return };
        if task != name {
            return;
        }
        let (_, config) = self.debug.pending.take().unwrap_or_else(|| unreachable!());
        if code == Some(0) {
            let config = LaunchConfig { pre_launch_task: None, ..config };
            self.debug_start(config);
        } else {
            self.err(format!("Not debugging: preLaunchTask '{name}' failed"));
        }
    }

    pub fn debug_stop(&mut self) {
        if !self.debug.active() {
            return self.msg("No debug session");
        }
        for s in self.debug.sessions.iter().rev() {
            s.terminate();
        }
        self.msg("Stopping the debug session");
    }

    fn debug_restart(&mut self) {
        let Some(s) = self.debug.sessions.first() else { return self.msg("No debug session") };
        if s.supports_restart() && s.restart().is_some() {
            self.debug_clear_frame();
            return self.msg("Restarting");
        }
        let name = self.debug.config_name.clone();
        self.debug_stop();
        let configs = self.debug_configs();
        if let Some(c) = configs.into_iter().find(|c| c.name == name) {
            // Give the old adapter a moment; DapSession::drop also cleans up.
            self.debug.sessions.clear();
            self.debug_start(c);
        }
    }

    fn debug_clear_frame(&mut self) {
        let d = &mut self.debug;
        d.stopped = None;
        d.thread = None;
        d.frame = 0;
        d.scopes.clear();
        d.vars.clear();
        d.requested.clear();
        d.watch_values.clear();
    }

    pub fn debug_step(&mut self, step: Step) {
        let Some(s) = self.debug.session() else { return self.msg("No debug session (F5 starts one)") };
        let thread = self
            .debug
            .thread
            .or_else(|| s.with_state(|st| st.stopped_thread))
            .or_else(|| s.with_state(|st| st.threads.first().map(|t| t.id)));
        let Some(t) = thread else { return };
        if step != Step::Pause && s.status() != SessionStatus::Stopped {
            return self.msg("The program is running (F6 pauses)");
        }
        let _ = match step {
            Step::Continue => s.continue_thread(t),
            Step::Over => s.next(t),
            Step::In => s.step_in(t),
            Step::Out => s.step_out(t),
            Step::Pause => s.pause(t),
        };
    }

    /// F9 / `:break [condition]`: toggle a breakpoint on the cursor line, or set its condition.
    pub fn debug_toggle_breakpoint(&mut self, condition: Option<String>, log: Option<String>) {
        let Some(doc) = self.editor.doc() else { return };
        let Some(path) = doc.path().filter(|p| p.is_absolute()).map(Path::to_path_buf) else {
            return self.err("E32: No file name");
        };
        let Some(line) = self.cursor_line() else { return };
        self.debug_toggle_at(&path, line, condition, log);
    }

    pub fn debug_toggle_at(&mut self, path: &Path, line: usize, condition: Option<String>, log: Option<String>) {
        let list = self.debug.breakpoints.entry(path.to_path_buf()).or_default();
        let existing = list.iter().position(|b| b.line == line);
        let set = condition.is_some() || log.is_some();
        let mut removed = false;
        match (existing, set) {
            (Some(i), false) => {
                list.remove(i);
                removed = true;
            }
            (Some(i), true) => {
                list[i].condition = condition.clone();
                list[i].log_message = log.clone();
            }
            (None, _) => {
                let mut b = Breakpoint::new(line);
                b.condition = condition.clone();
                b.log_message = log.clone();
                list.push(b);
                list.sort_by_key(|b| b.line);
            }
        }
        let empty = list.is_empty();
        if removed {
            self.msg(format!("Breakpoint removed (line {})", line + 1));
        }
        if set || existing.is_none() {
            let what = match (&condition, &log) {
                (_, Some(m)) => format!("Logpoint: {m}"),
                (Some(c), _) => format!("Breakpoint if {c}"),
                _ => "Breakpoint".into(),
            };
            self.msg(format!("{what} (line {})", line + 1));
        }
        if empty {
            self.debug.breakpoints.remove(path);
        }
        self.debug_sync_breakpoints(path);
    }

    fn debug_sync_breakpoints(&mut self, path: &Path) {
        let list = self.debug.breakpoints.get(path).cloned().unwrap_or_default();
        for s in self.debug.sessions.iter().filter(|s| !s.is_ended()) {
            s.set_breakpoints(path, list.clone());
        }
    }

    pub fn debug_clear_breakpoints(&mut self) {
        let paths: Vec<PathBuf> = self.debug.breakpoints.keys().cloned().collect();
        self.debug.breakpoints.clear();
        for p in paths {
            self.debug_sync_breakpoints(&p);
        }
        self.msg("All breakpoints removed");
    }

    /// `:debuginit`: write a starter `.ez/launch.toml` and open it.
    pub fn debug_init(&mut self) {
        let path = self.root.join(ez_dap::LAUNCH_TOML);
        if path.exists() {
            return self.open_path(&path);
        }
        match ez_dap::write_starter_config(&self.root) {
            Ok(p) => {
                self.tree.refresh();
                self.open_path(&p);
                self.msg("Wrote a starter launch configuration");
            }
            Err(e) => self.err(format!("E212: Can't write {}: {e}", path.display())),
        }
    }

    pub fn debug_add_watch(&mut self, expr: &str) {
        let expr = expr.trim();
        if expr.is_empty() {
            return;
        }
        if !self.debug.watches.iter().any(|w| w == expr) {
            self.debug.watches.push(expr.to_string());
        }
        self.debug_eval_watches();
        if !(self.panel.visible && self.panel.tab == PanelTab::Debug) {
            self.show_panel(PanelTab::Debug, false);
        }
    }

    fn debug_eval_watches(&mut self) {
        let Some(s) = self.debug.session() else { return };
        if s.status() != SessionStatus::Stopped {
            return;
        }
        let frame = self.debug.frame_id();
        let sid = s.id();
        let mut sent = Vec::new();
        for w in &self.debug.watches {
            if let Some(id) = s.evaluate(w, frame, EvalContext::Watch) {
                sent.push(((sid, id), EvalFor::Watch(w.clone())));
            }
        }
        self.debug.evals.extend(sent);
    }

    /// `:eval <expr>` and the console input.
    pub fn debug_eval(&mut self, expr: &str) {
        let expr = expr.trim();
        if expr.is_empty() {
            return;
        }
        self.debug.push_console(ConsoleKind::Input, &format!("› {expr}"));
        let Some(s) = self.debug.session().filter(|s| !s.is_ended()) else {
            self.debug.push_console(ConsoleKind::Err, "No debug session");
            return;
        };
        let frame = self.debug.frame_id();
        let sid = s.id();
        if let Some(id) = s.evaluate(expr, frame, EvalContext::Repl) {
            self.debug.evals.insert((sid, id), EvalFor::Repl);
        }
    }

    fn debug_select_frame(&mut self, idx: usize) {
        let frames = self.debug.frames();
        let Some(f) = frames.get(idx).cloned() else { return };
        self.debug.frame = idx;
        self.debug.scopes.clear();
        self.debug.vars.clear();
        self.debug.requested.clear();
        if let Some(s) = self.debug.session() {
            s.scopes(f.id);
        }
        match &f.path {
            Some(p) if p.exists() => {
                self.debug.stopped = Some((p.clone(), f.line));
                let p = p.clone();
                let focus = self.focus;
                self.goto_line_col(&p, f.line, f.column);
                if focus == Focus::Panel {
                    self.focus = Focus::Panel;
                }
            }
            _ => {
                self.debug.stopped = None;
                if let (Some(r), Some(s)) = (f.source_ref, self.debug.session()) {
                    s.source(r, f.path.as_deref());
                }
            }
        }
        self.debug_eval_watches();
    }

    /// Request the children of expanded rows that are not loaded yet.
    fn debug_fetch_expanded(&mut self) {
        let Some(s) = self.debug.session() else { return };
        let rows = self.debug.var_rows();
        let mut want = Vec::new();
        for r in rows {
            if r.reference > 0
                && self.debug.expanded.contains(&r.path)
                && !self.debug.vars.contains_key(&r.reference)
                && !self.debug.requested.contains(&r.reference)
            {
                want.push(r.reference);
            }
        }
        for &reference in &want {
            s.variables(reference, None, None);
        }
        self.debug.requested.extend(want);
    }

    pub fn dap_event(&mut self, ev: DapEvent) {
        let sid = ev.session();
        let is_current = self.debug.current == Some(sid);
        match ev {
            DapEvent::Stopped { thread_id, reason, description, text, .. } => {
                if !is_current {
                    self.debug.current = Some(sid);
                }
                self.debug.thread = thread_id.or(self.debug.thread);
                self.debug.frame = 0;
                let why = description.or(text).unwrap_or(reason);
                self.msg(format!("Paused: {why}"));
                // Show the frame unless the user is reading the console.
                if !(self.panel.visible && self.panel.tab == PanelTab::Console) {
                    self.show_panel(PanelTab::Debug, false);
                }
            }
            DapEvent::StackChanged { thread_id, .. } if is_current => {
                if self.debug.thread.is_none() || self.debug.thread == Some(thread_id) {
                    self.debug.thread = Some(thread_id);
                    let idx = self.debug.frame;
                    self.debug_select_frame(idx);
                }
            }
            DapEvent::Continued { .. } if is_current => {
                self.debug_clear_frame();
            }
            DapEvent::Output { category, text, .. } => {
                let kind = match category {
                    OutputCategory::Stderr => ConsoleKind::Err,
                    OutputCategory::Stdout => ConsoleKind::Out,
                    _ => ConsoleKind::Info,
                };
                self.debug.push_console(kind, &text);
                if !(self.panel.visible && self.panel.tab == PanelTab::Console) {
                    self.debug.unread = true;
                }
            }
            DapEvent::Response { id, result, .. } => self.dap_response(sid, id, result),
            DapEvent::RunInTerminal { request_seq, request, .. } => {
                let mut cmd = String::new();
                for (k, v) in &request.env {
                    match v {
                        Some(v) => cmd.push_str(&format!("{k}={} ", crate::term_ui::sh_quote(v))),
                        None => cmd.push_str(&format!("-u {k} ")),
                    }
                }
                let argv: Vec<String> = request.args.iter().map(|a| crate::term_ui::sh_quote(a)).collect();
                let line = if cmd.is_empty() { argv.join(" ") } else { format!("env {cmd}{}", argv.join(" ")) };
                let title = request.title.clone().unwrap_or_else(|| "debuggee".into());
                let ok = self.new_terminal_in(None, Some(line), Some(title), request.cwd.clone()).is_some();
                if let Some(s) = self.debug.sessions.iter().find(|s| s.id() == sid) {
                    s.reply_run_in_terminal(
                        request_seq,
                        if ok { Ok(None) } else { Err("could not open a terminal".into()) },
                    );
                }
                if ok {
                    self.show_panel(PanelTab::Terminal, false);
                }
            }
            DapEvent::StartDebugging { request_seq, request, configuration, .. } => {
                let sink = self.dap_sink();
                let Some(parent) = self.debug.sessions.iter().find(|s| s.id() == sid) else { return };
                match parent.start_child(request, configuration, sink) {
                    Ok(child) => {
                        parent.reply_start_debugging(request_seq, Ok(()));
                        self.debug.current = Some(child.id());
                        self.debug.sessions.push(child);
                    }
                    Err(e) => parent.reply_start_debugging(request_seq, Err(e.to_string())),
                }
            }
            DapEvent::Exited { exit_code, .. } => {
                self.debug.push_console(ConsoleKind::Info, &format!("Process exited with code {exit_code}"));
            }
            DapEvent::Error { message, .. } => {
                self.debug.push_console(ConsoleKind::Err, &message);
                self.err(message);
            }
            DapEvent::Log { message, .. } => self.log("dap", &message, false),
            DapEvent::AdapterExited { message, .. } => {
                self.debug.sessions.retain(|s| s.id() != sid);
                if self.debug.current == Some(sid) {
                    self.debug.current = self.debug.sessions.last().map(|s| s.id());
                }
                if self.debug.sessions.iter().all(|s| s.is_ended()) {
                    self.debug.sessions.clear();
                    self.debug.current = None;
                    self.debug_clear_frame();
                    self.debug.push_console(ConsoleKind::Info, "Debug session ended");
                    self.msg("Debug session ended");
                }
                if !message.is_empty() {
                    self.log("dap", &message, false);
                }
            }
            _ => {}
        }
    }

    fn dap_response(&mut self, sid: SessionId, id: RequestId, result: DapResult) {
        let eval = self.debug.evals.remove(&(sid, id));
        match result {
            DapResult::Scopes { scopes, .. } => {
                if self.debug.expanded.is_empty()
                    && let Some(first) = scopes.iter().find(|s| !s.expensive)
                {
                    self.debug.expanded.insert(first.name.clone());
                }
                self.debug.scopes = scopes;
                self.debug_fetch_expanded();
            }
            DapResult::Variables { variables_reference, variables, .. } => {
                self.debug.vars.insert(variables_reference, variables);
                self.debug_fetch_expanded();
            }
            DapResult::Evaluate { expression, result, .. } => match eval {
                Some(EvalFor::Watch(w)) => {
                    self.debug.watch_values.insert(w, Ok(result));
                }
                _ => {
                    let _ = expression;
                    let ty = result.type_name.map(|t| format!("  ({t})")).unwrap_or_default();
                    self.debug.push_console(ConsoleKind::Result, &format!("{}{ty}", result.result));
                }
            },
            DapResult::SetVariable { .. } => {
                // Values may depend on each other: reload the frame's variables.
                let idx = self.debug.frame;
                self.debug_select_frame(idx);
            }
            DapResult::Source { content, .. } => {
                let name = self
                    .debug
                    .frames()
                    .get(self.debug.frame)
                    .and_then(|f| f.source_name.clone())
                    .unwrap_or_else(|| "source".into());
                let line = self.debug.frames().get(self.debug.frame).map(|f| f.line).unwrap_or(0);
                self.open_scratch(&format!("[Source] {name}"), &content, None);
                if let Some(v) = self.editor.view_mut() {
                    let _ = line;
                    v.sel = ez_core::Selection::point(0);
                }
            }
            DapResult::Error(msg) => match eval {
                Some(EvalFor::Watch(w)) => {
                    self.debug.watch_values.insert(w, Err(msg));
                }
                Some(EvalFor::Repl) => self.debug.push_console(ConsoleKind::Err, &msg),
                None => self.err(msg),
            },
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Keys
    // ------------------------------------------------------------------

    /// Function keys that work everywhere outside overlays. True if handled.
    pub fn debug_global_key(&mut self, key: Key) -> bool {
        let KeyCode::F(n) = key.code else { return false };
        let (shift, ctrl) = (key.mods.shift, key.mods.ctrl);
        match (n, shift, ctrl) {
            (5, false, false) => self.debug_command(""),
            (5, true, false) => self.debug_stop(),
            (5, true, true) => self.debug_restart(),
            (6, false, false) => self.debug_step(Step::Pause),
            (9, false, false) => self.debug_toggle_breakpoint(None, None),
            (10, false, false) => self.debug_step(Step::Over),
            (11, false, false) => self.debug_step(Step::In),
            (11, true, false) => self.debug_step(Step::Out),
            _ => return false,
        }
        true
    }

    pub fn debug_panel_key(&mut self, key: Key) {
        let rows = self.debug.rows.max(1);
        let sec = self.debug.section;
        let len = self.debug_section_len(sec);
        let sel = &mut self.debug.sel[sec];
        match key.code {
            KeyCode::Char('h') | KeyCode::Left => self.debug.section = sec.saturating_sub(1),
            KeyCode::Char('l') | KeyCode::Right => self.debug.section = (sec + 1).min(3),
            KeyCode::Char('1') | KeyCode::Char('2') | KeyCode::Char('3') | KeyCode::Char('4') => {
                if let KeyCode::Char(c) = key.code {
                    self.debug.section = (c as u8 - b'1') as usize;
                }
            }
            KeyCode::Char('j') | KeyCode::Down => *sel = (*sel + 1).min(len.saturating_sub(1)),
            KeyCode::Char('k') | KeyCode::Up => *sel = sel.saturating_sub(1),
            KeyCode::Char('g') | KeyCode::Home => *sel = 0,
            KeyCode::Char('G') | KeyCode::End => *sel = len.saturating_sub(1),
            KeyCode::PageDown => *sel = (*sel + rows).min(len.saturating_sub(1)),
            KeyCode::PageUp => *sel = sel.saturating_sub(rows),
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Char('o') => self.debug_activate(sec, self.debug.sel[sec]),
            KeyCode::Char('a') if sec == 2 => {
                self.overlay = Overlay::Prompt(Prompt {
                    title: "Watch expression".into(),
                    input: LineInput::default(),
                    action: PromptAction::DebugWatch,
                })
            }
            KeyCode::Char('e') | KeyCode::Char('s') if sec == 1 => self.debug_edit_variable(),
            KeyCode::Char('e') if sec == 3 => self.debug_edit_condition(),
            KeyCode::Char('d') | KeyCode::Delete => match sec {
                2 => {
                    let i = self.debug.sel[2];
                    if i < self.debug.watches.len() {
                        self.debug.watches.remove(i);
                    }
                }
                3 => {
                    if let Some((p, b)) = self.debug.all_breakpoints().get(self.debug.sel[3]).cloned() {
                        self.debug_toggle_at(&p, b.line, None, None);
                    }
                }
                _ => {}
            },
            KeyCode::Char('y') if sec == 1 => {
                if let Some(r) = self.debug.var_rows().get(self.debug.sel[1]) {
                    let v = r.value.clone();
                    self.registers.yank(Some('+'), ez_core::register::RegisterValue::new(v, false));
                    self.msg("Copied the value");
                }
            }
            KeyCode::Char('?') => self.debug_help(),
            _ => {}
        }
    }

    fn debug_help(&mut self) {
        let text = "Debugging\n\n\
            F5          start (pick a configuration) / continue\n\
            Shift-F5    stop · Ctrl-Shift-F5 restart\n\
            F6          pause\n\
            F9          toggle a breakpoint (or click the gutter's left edge)\n\
            F10 F11     step over / into · Shift-F11 step out\n\n\
            :break <condition>   conditional breakpoint\n\
            :break hits <n>      stop on the n-th hit\n\
            :logpoint <message>  log instead of stopping ({expr} is interpolated)\n\
            :breakclear          remove all breakpoints\n\
            :watch <expr>        add a watch · :eval <expr> evaluate\n\
            :debug attach        attach configurations · :debuginit starter file\n\n\
            DEBUG tab\n\n\
            h l / 1-4   call stack · variables · watch · breakpoints\n\
            Enter       select the frame / expand / jump to the breakpoint\n\
            e           set a variable's value / edit a breakpoint condition\n\
            a d         add / delete a watch (d also removes breakpoints)\n\
            y           copy a value";
        self.overlay = Overlay::Info(crate::ui::InfoPopup::new("Debugging", text, false));
    }

    fn debug_section_len(&self, sec: usize) -> usize {
        match sec {
            0 => self.debug.frames().len(),
            1 => self.debug.var_rows().len(),
            2 => self.debug.watches.len(),
            _ => self.debug.all_breakpoints().len(),
        }
    }

    fn debug_activate(&mut self, sec: usize, i: usize) {
        match sec {
            0 => self.debug_select_frame(i),
            1 => {
                let rows = self.debug.var_rows();
                let Some(r) = rows.get(i) else { return };
                if r.reference > 0 {
                    if !self.debug.expanded.remove(&r.path) {
                        self.debug.expanded.insert(r.path.clone());
                    }
                    self.debug_fetch_expanded();
                }
            }
            2 => {
                if let Some(w) = self.debug.watches.get(i).cloned() {
                    self.overlay = Overlay::Prompt(Prompt {
                        title: "Watch expression".into(),
                        input: LineInput::with(&w),
                        action: PromptAction::DebugEditWatch(i),
                    });
                }
            }
            _ => {
                if let Some((p, b)) = self.debug.all_breakpoints().get(i).cloned() {
                    self.goto_line_col(&p, b.line, 0);
                }
            }
        }
    }

    fn debug_edit_variable(&mut self) {
        let rows = self.debug.var_rows();
        let Some(r) = rows.get(self.debug.sel[1]) else { return };
        if r.parent == 0 {
            return;
        }
        if !self.debug.session().is_some_and(|s| s.with_state(|st| st.capabilities.supports_set_variable)) {
            return self.err("This debugger cannot change variables");
        }
        self.overlay = Overlay::Prompt(Prompt {
            title: format!("Set {}", r.name),
            input: LineInput::with(&r.value),
            action: PromptAction::DebugSetVariable(r.parent, r.name.clone()),
        });
    }

    pub fn debug_set_variable(&mut self, reference: i64, name: &str, value: &str) {
        if let Some(s) = self.debug.session() {
            s.set_variable(reference, name, value);
        }
    }

    fn debug_edit_condition(&mut self) {
        let Some((p, b)) = self.debug.all_breakpoints().get(self.debug.sel[3]).cloned() else { return };
        self.overlay = Overlay::Prompt(Prompt {
            title: format!("Condition for line {} (empty: always stop)", b.line + 1),
            input: LineInput::with(b.condition.as_deref().unwrap_or("")),
            action: PromptAction::DebugCondition(p, b.line),
        });
    }

    pub fn debug_set_condition(&mut self, path: PathBuf, line: usize, cond: &str) {
        if let Some(b) = self.debug.breakpoints.get_mut(&path).and_then(|l| l.iter_mut().find(|b| b.line == line)) {
            b.condition = Some(cond.trim().to_string()).filter(|c| !c.is_empty());
        }
        self.debug_sync_breakpoints(&path);
    }

    /// `:break [condition | hits <n>]`
    pub fn break_command(&mut self, args: &str) {
        if args.is_empty() {
            return self.debug_toggle_breakpoint(None, None);
        }
        if let Some(n) = args.strip_prefix("hits ") {
            let Some(doc) = self.editor.doc() else { return };
            let Some(path) = doc.path().map(Path::to_path_buf) else { return };
            let Some(line) = self.cursor_line() else { return };
            let list = self.debug.breakpoints.entry(path.clone()).or_default();
            match list.iter_mut().find(|b| b.line == line) {
                Some(b) => b.hit_condition = Some(n.trim().to_string()),
                None => {
                    let mut b = Breakpoint::new(line);
                    b.hit_condition = Some(n.trim().to_string());
                    list.push(b);
                    list.sort_by_key(|b| b.line);
                }
            }
            self.msg(format!("Breakpoint on hit {} (line {})", n.trim(), line + 1));
            return self.debug_sync_breakpoints(&path);
        }
        let cond = args.strip_prefix("if ").unwrap_or(args);
        self.debug_toggle_breakpoint(Some(cond.to_string()), None);
    }

    pub fn console_key(&mut self, key: Key) {
        let d = &mut self.debug;
        match key.code {
            KeyCode::Esc => self.focus = Focus::Editor,
            KeyCode::Enter => {
                let expr = std::mem::take(&mut d.repl).text;
                if !expr.trim().is_empty() {
                    d.history.retain(|h| h != &expr);
                    d.history.push(expr.clone());
                }
                d.history_pos = None;
                d.console_scroll = 0;
                self.debug_eval(&expr);
            }
            KeyCode::Up => {
                if d.history.is_empty() {
                    return;
                }
                let i = d.history_pos.map(|i| i.saturating_sub(1)).unwrap_or(d.history.len() - 1);
                d.history_pos = Some(i);
                d.repl = LineInput::with(&d.history[i]);
            }
            KeyCode::Down => match d.history_pos {
                Some(i) if i + 1 < d.history.len() => {
                    d.history_pos = Some(i + 1);
                    d.repl = LineInput::with(&d.history[i + 1]);
                }
                _ => {
                    d.history_pos = None;
                    d.repl = LineInput::default();
                }
            },
            KeyCode::PageUp => {
                let max = d.console.len().saturating_sub(d.rows);
                d.console_scroll = (d.console_scroll + d.rows.max(1)).min(max);
            }
            KeyCode::PageDown => d.console_scroll = d.console_scroll.saturating_sub(d.rows.max(1)),
            KeyCode::Char('l') if key.mods.ctrl => {
                d.console.clear();
                d.console_scroll = 0;
            }
            _ => {
                d.repl.handle(key);
            }
        }
    }

    pub fn console_paste(&mut self, s: &str) {
        self.debug.repl.insert_str(s.lines().next().unwrap_or(""));
    }

    pub fn debug_click(&mut self, hit: DebugHit, double: bool) {
        self.blur();
        self.focus = Focus::Panel;
        match hit {
            DebugHit::Section(sec, i) => {
                let again = self.debug.section == sec && self.debug.sel[sec] == i;
                self.debug.section = sec;
                self.debug.sel[sec] = i;
                if again || double {
                    self.debug_activate(sec, i);
                }
            }
            DebugHit::Console => {}
        }
    }

    pub fn debug_scroll(&mut self, down: bool) {
        match self.panel.tab {
            PanelTab::Console => {
                let d = &mut self.debug;
                let max = d.console.len().saturating_sub(d.rows);
                d.console_scroll =
                    if down { d.console_scroll.saturating_sub(3) } else { (d.console_scroll + 3).min(max) };
            }
            _ => {
                let sec = self.debug.section;
                let len = self.debug_section_len(sec);
                let s = &mut self.debug.sel[sec];
                *s = if down { (*s + 3).min(len.saturating_sub(1)) } else { s.saturating_sub(3) };
            }
        }
    }

    /// Status-line text while a session runs.
    pub fn debug_status(&self) -> Option<String> {
        let s = self.debug.session().filter(|s| is_running(s.status()))?;
        let state = match s.status() {
            SessionStatus::Stopped => "paused",
            SessionStatus::Running => "running",
            _ => "starting",
        };
        Some(format!("⏵ {} {state}", self.debug.config_name))
    }

    pub fn debug_session_breakpoints(&self) -> Vec<SavedBreakpoint> {
        self.debug
            .breakpoints
            .iter()
            .flat_map(|(p, l)| {
                l.iter()
                    .map(|b| (p.clone(), b.line, b.condition.clone(), b.hit_condition.clone(), b.log_message.clone()))
            })
            .collect()
    }

    pub fn debug_restore_breakpoints(&mut self, list: Vec<SavedBreakpoint>) {
        for (p, line, condition, hit, log) in list {
            if !p.exists() {
                continue;
            }
            let mut b = Breakpoint::new(line);
            b.condition = condition;
            b.hit_condition = hit;
            b.log_message = log;
            self.debug.breakpoints.entry(p).or_default().push(b);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Continue,
    Over,
    In,
    Out,
    Pause,
}

// ----------------------------------------------------------------------
// Drawing
// ----------------------------------------------------------------------

pub fn draw_debug(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let base = Style::default().bg(t.panel_bg).fg(t.fg);
    let focused = app.focus == Focus::Panel;
    if r.height < 2 {
        return;
    }
    let w1 = r.width * 3 / 10;
    let w2 = r.width * 4 / 10;
    let cols = [
        Rect { width: w1, ..r },
        Rect { x: r.x + w1, width: w2, ..r },
        Rect { x: r.x + w1 + w2, width: r.width - w1 - w2, height: r.height / 2, ..r },
        Rect { x: r.x + w1 + w2, y: r.y + r.height / 2, width: r.width - w1 - w2, height: r.height - r.height / 2 },
    ];
    app.debug.rows = cols[1].height.saturating_sub(1) as usize;
    let session = app.debug.active();
    // Rows per section: (text, secondary, style hint)
    let frames = app.debug.frames();
    let stack_rows: Vec<(String, String, bool)> = frames
        .iter()
        .enumerate()
        .map(|(i, fr)| {
            let loc = match (&fr.path, &fr.source_name) {
                (Some(p), _) => {
                    format!("{}:{}", p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(), fr.line + 1)
                }
                (None, Some(n)) => format!("{n}:{}", fr.line + 1),
                _ => String::new(),
            };
            (fr.name.clone(), loc, i == app.debug.frame)
        })
        .collect();
    let var_rows = app.debug.var_rows();
    let vars: Vec<(String, String, bool)> = var_rows
        .iter()
        .map(|v| {
            let arrow =
                if v.reference > 0 { if app.debug.expanded.contains(&v.path) { "▾ " } else { "▸ " } } else { "  " };
            let indent = "  ".repeat(v.depth as usize);
            let value = if v.depth == 0 {
                String::new()
            } else {
                match &v.type_name {
                    Some(ty) if v.value.is_empty() => ty.clone(),
                    _ => v.value.clone(),
                }
            };
            (format!("{indent}{arrow}{}", v.name), value, v.depth == 0)
        })
        .collect();
    let watches: Vec<(String, String, bool)> = app
        .debug
        .watches
        .iter()
        .map(|w| {
            let v = match app.debug.watch_values.get(w) {
                Some(Ok(e)) => e.result.clone(),
                Some(Err(e)) => format!("⚠ {e}"),
                None => {
                    if app.debug.is_stopped() {
                        "…".into()
                    } else {
                        "not available".into()
                    }
                }
            };
            (w.clone(), v, false)
        })
        .collect();
    let bps: Vec<(String, String, bool)> = app
        .debug
        .all_breakpoints()
        .iter()
        .map(|(p, b)| {
            let name = format!(
                "{} {}:{}",
                if b.log_message.is_some() {
                    "◆"
                } else if b.condition.is_some() || b.hit_condition.is_some() {
                    "◉"
                } else {
                    "●"
                },
                p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(),
                b.line + 1
            );
            let detail = b
                .log_message
                .clone()
                .map(|m| format!("log {m}"))
                .or_else(|| b.condition.clone().map(|c| format!("if {c}")))
                .or_else(|| b.hit_condition.clone().map(|h| format!("hit {h}")))
                .unwrap_or_default();
            (name, detail, session && !b.verified)
        })
        .collect();
    let titles = ["CALL STACK", "VARIABLES", "WATCH", "BREAKPOINTS"];
    let empties = [
        if session { "Running …" } else { "F5 starts debugging" },
        if session { "Paused frames show variables" } else { "" },
        "a adds an expression",
        "F9 toggles a breakpoint",
    ];
    let sections = [stack_rows, vars, watches, bps];
    for (sec, area) in cols.iter().enumerate() {
        let active = app.debug.section == sec;
        let head_style = if active && focused {
            base.fg(t.accent).add_modifier(Modifier::BOLD)
        } else {
            base.fg(t.dim).add_modifier(Modifier::BOLD)
        };
        put_str(f.buffer_mut(), area.x + 1, area.y, titles[sec], area.width.saturating_sub(2), head_style);
        app.hits.push(Rect { height: 1, ..*area }, Hit::Debug(DebugHit::Section(sec, app.debug.sel[sec])));
        // Column separator.
        if area.x > r.x {
            for y in area.y..area.y + area.height {
                put_str(f.buffer_mut(), area.x, y, "│", 1, base.fg(t.border));
            }
        }
        let body = Rect {
            x: area.x + 1,
            y: area.y + 1,
            width: area.width.saturating_sub(2),
            height: area.height.saturating_sub(1),
        };
        let rows = &sections[sec];
        if rows.is_empty() {
            put_str(f.buffer_mut(), body.x + 1, body.y, empties[sec], body.width.saturating_sub(1), base.fg(t.dim));
            continue;
        }
        let h = body.height as usize;
        let sel = app.debug.sel[sec].min(rows.len() - 1);
        app.debug.sel[sec] = sel;
        let scroll = &mut app.debug.scroll[sec];
        if sel < *scroll {
            *scroll = sel;
        } else if h > 0 && sel >= *scroll + h {
            *scroll = sel + 1 - h;
        }
        let scroll = *scroll;
        for (row, (i, (a, b, flag))) in rows.iter().enumerate().skip(scroll).take(h).enumerate() {
            let y = body.y + row as u16;
            let is_sel = i == sel && active;
            let bg = if is_sel && focused {
                t.popup_sel
            } else if is_sel {
                t.cursorline
            } else {
                t.panel_bg
            };
            let line = Rect { y, height: 1, ..body };
            fill(f.buffer_mut(), line, Style::default().bg(bg));
            let mut st = base.bg(bg);
            if sec == 0 && *flag {
                st = st.fg(t.warning).add_modifier(Modifier::BOLD);
            }
            if sec == 1 && *flag {
                st = st.fg(t.accent);
            }
            if sec == 3 {
                st = st.fg(if *flag { t.dim } else { t.error });
            }
            let x = put_str(f.buffer_mut(), body.x, y, a, body.width, st);
            if !b.is_empty() {
                let sep = if sec == 1 || sec == 2 { " = " } else { "  " };
                let room = (body.x + body.width).saturating_sub(x);
                let dst = if b.starts_with('⚠') { base.bg(bg).fg(t.error) } else { base.bg(bg).fg(t.dim) };
                put_str(f.buffer_mut(), x, y, &format!("{sep}{b}"), room, dst);
            }
            app.hits.push(line, Hit::Debug(DebugHit::Section(sec, i)));
        }
    }
}

pub fn draw_console(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let base = Style::default().bg(t.panel_bg).fg(t.fg);
    app.hits.push(r, Hit::Debug(DebugHit::Console));
    if r.height == 0 {
        return;
    }
    let h = r.height.saturating_sub(1) as usize;
    app.debug.rows = h;
    let n = app.debug.console.len();
    let scroll = app.debug.console_scroll.min(n.saturating_sub(h));
    let end = n - scroll;
    let start = end.saturating_sub(h);
    if n == 0 {
        let msg = if app.debug.active() {
            "Program output appears here."
        } else {
            "F5 starts debugging; output and the REPL live here."
        };
        put_str(f.buffer_mut(), r.x + 2, r.y, msg, r.width.saturating_sub(2), base.fg(t.dim));
    }
    for (row, (kind, text)) in app.debug.console[start..end].iter().enumerate() {
        let st = match kind {
            ConsoleKind::Err => base.fg(t.error),
            ConsoleKind::Info => base.fg(t.dim),
            ConsoleKind::Input => base.fg(t.accent),
            ConsoleKind::Result => base.fg(t.info),
            ConsoleKind::Out => base,
        };
        put_str(f.buffer_mut(), r.x + 1, r.y + row as u16, text, r.width.saturating_sub(1), st);
    }
    let y = r.y + r.height - 1;
    fill(f.buffer_mut(), Rect { y, height: 1, ..r }, base.bg(t.cursorline));
    let prompt = if app.debug.is_stopped() { "› " } else { "  " };
    let x = put_str(f.buffer_mut(), r.x + 1, y, prompt, 2, base.bg(t.cursorline).fg(t.accent));
    put_str(f.buffer_mut(), x, y, &app.debug.repl.text, r.width.saturating_sub(x - r.x), base.bg(t.cursorline));
    if app.focus == Focus::Panel {
        let cx = x + app.debug.repl.text.chars().take(app.debug.repl.cursor).count() as u16;
        f.set_cursor_position(Position { x: cx.min(r.x + r.width - 1), y });
    }
}
