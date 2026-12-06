//! Database explorer: a sidebar tree of connections → schemas → tables →
//! columns, SQL run from any buffer (the statement under the cursor, the
//! selection or the whole script), a results grid in the panel, paging
//! through table previews, confirmation of destructive statements and
//! export to CSV / JSON / SQL inserts.
//!
//! Connections come from `.ez/databases.toml`, `~/.config/ez/databases.toml`
//! and `$DATABASE_URL`. Every database call runs on a worker thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ez_core::{Change, Key, KeyCode, Transaction};
use ez_db::{Canceller, ConnectionConfig, DbKind, ExportFormat, QueryResult, TableKind};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::app::{App, Focus, Hit, SidebarView};
use crate::panel::PanelTab;
use crate::render::{fill, put_str};
use crate::ui::{
    Confirm, ConfirmAction, InfoPopup, LineInput, Overlay, PickAction, PickItem, Picker, Prompt, PromptAction,
};

/// Rows fetched per query or preview page.
const PAGE: usize = 500;

/// A new connection with its server version, schemas and default schema.
type Connected = (Box<dyn ez_db::Connection>, String, Vec<String>, Option<String>);

type Shared = Arc<Mutex<Box<dyn ez_db::Connection>>>;

struct Live {
    conn: Shared,
    canceller: Canceller,
    kind: DbKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NodeKind {
    Conn(String),
    Schema { conn: String, schema: String },
    Table { conn: String, schema: String, table: String, kind: TableKind },
    Column(String),
    Message(String),
}

struct Node {
    kind: NodeKind,
    depth: u16,
    expanded: bool,
}

/// Where the rows in the grid came from.
#[derive(Clone)]
enum Source {
    Sql(String),
    Preview { schema: String, table: String, offset: usize },
}

pub struct ResultView {
    conn: String,
    kind: DbKind,
    source: Source,
    result: QueryResult,
    widths: Vec<u16>,
    row: usize,
    col: usize,
    scroll: usize,
    col_scroll: usize,
}

/// A SQL run waiting for a connection, a password or a confirmation.
#[derive(Clone)]
pub struct SqlJob {
    conn: String,
    statements: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbConfirm {
    Run,
}

#[derive(Default)]
pub struct DbState {
    conns: Vec<ConnectionConfig>,
    warnings: Vec<String>,
    loaded: bool,
    live: HashMap<String, Live>,
    nodes: Vec<Node>,
    pub sel: usize,
    scroll: usize,
    pub height: usize,
    /// Connection that SQL buffers run against.
    pub active: Option<String>,
    pub result: Option<ResultView>,
    running: Option<(String, String)>,
    connecting: Option<String>,
    /// Run after the user picks a connection or types a password.
    pending: Option<SqlJob>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbHit {
    Row(usize),
    Cell(usize, usize),
    Grid,
}

const CONFIG_EXAMPLE: &str = r#"# Database connections for this workspace (see :help database).
# Passwords: put them in an environment variable (password_env) or a command
# (password_cmd); otherwise ez asks when it connects.

# [[connection]]
# name = "app dev"
# url = "postgres://app@localhost:5432/app_dev"
# password_env = "APP_DB_PASSWORD"

# [[connection]]
# name = "local"
# path = "data/dev.db"        # SQLite, relative to the workspace
# read_only = true

# [[connection]]
# name = "shop"
# kind = "mysql"              # sqlite | postgres | mysql | mariadb | mongodb
# host = "localhost"
# user = "root"
# database = "shop"
"#;

pub fn is_sql_doc(doc: &ez_core::Document) -> bool {
    doc.language.as_deref() == Some("sql")
        || doc.path().and_then(|p| p.extension()).is_some_and(|e| e.eq_ignore_ascii_case("sql"))
}

fn kind_icon(k: &TableKind) -> &'static str {
    match k {
        TableKind::Table => "▦",
        TableKind::View => "◫",
        TableKind::MaterializedView => "◩",
        TableKind::Collection => "▤",
    }
}

fn lock(c: &Shared) -> std::sync::MutexGuard<'_, Box<dyn ez_db::Connection>> {
    c.lock().unwrap_or_else(|e| e.into_inner())
}

impl ResultView {
    fn new(conn: String, kind: DbKind, source: Source, result: QueryResult) -> ResultView {
        let mut widths: Vec<u16> = result.columns.iter().map(|c| c.chars().count() as u16).collect();
        for row in result.rows.iter().take(300) {
            for (i, v) in row.iter().enumerate() {
                if let Some(w) = widths.get_mut(i) {
                    *w = (*w).max(v.display_max(40).chars().count() as u16);
                }
            }
        }
        for w in &mut widths {
            *w = (*w).clamp(3, 40);
        }
        ResultView { conn, kind, source, result, widths, row: 0, col: 0, scroll: 0, col_scroll: 0 }
    }

    fn title(&self) -> String {
        match &self.source {
            Source::Sql(s) => {
                let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
                if one.chars().count() > 60 { format!("{}…", one.chars().take(59).collect::<String>()) } else { one }
            }
            Source::Preview { schema, table, offset } => {
                let page = offset / PAGE + 1;
                format!("{} (page {page})", ez_db::qualified_name(self.kind, schema, table))
            }
        }
    }
}

impl App {
    fn db_load_config(&mut self) {
        let (mut conns, warnings) = ez_db::load_connections(Some(&self.root));
        if let Some(env) = ez_db::from_env()
            && !conns.iter().any(|c| c.name == env.name)
        {
            conns.push(env);
        }
        // Drop live connections whose configuration disappeared.
        self.db.live.retain(|name, _| conns.iter().any(|c| &c.name == name));
        self.db.conns = conns;
        self.db.warnings = warnings;
        self.db.loaded = true;
        self.db.nodes = self
            .db
            .conns
            .iter()
            .map(|c| Node { kind: NodeKind::Conn(c.name.clone()), depth: 0, expanded: false })
            .collect();
        self.db.sel = self.db.sel.min(self.db.nodes.len().saturating_sub(1));
    }

    fn db_config(&self, name: &str) -> Option<ConnectionConfig> {
        self.db.conns.iter().find(|c| c.name == name).cloned()
    }

    /// `:db [name]`: show the database sidebar (and connect to `name`).
    pub fn open_db(&mut self, name: &str) {
        if !self.db.loaded {
            self.db_load_config();
        }
        self.sidebar = SidebarView::Database;
        self.explorer.visible = true;
        self.blur();
        self.focus = Focus::Database;
        if let Some(w) = self.db.warnings.first() {
            self.err(w.clone());
        }
        if !name.is_empty() {
            match self.db.nodes.iter().position(|n| n.kind == NodeKind::Conn(name.to_string())) {
                Some(i) => {
                    self.db.sel = i;
                    if !self.db.nodes[i].expanded {
                        self.db_toggle(i);
                    }
                }
                None => self.err(format!("Unknown connection: {name}")),
            }
        }
    }

    /// Connect in the background, asking for a password when the server wants one.
    fn db_connect(&mut self, name: &str, password: Option<String>) {
        let Some(cfg) = self.db_config(name) else { return self.err(format!("Unknown connection: {name}")) };
        if self.db.connecting.is_some() {
            return;
        }
        self.db.connecting = Some(name.to_string());
        self.msg(format!("Connecting to {} …", cfg.describe()));
        let asked = password.is_some();
        self.events.spawn(
            move || {
                let mut conn = ez_db::connect(&cfg, password.as_deref())?;
                let version = conn.server_version().unwrap_or_default();
                let schemas: Vec<String> = conn.schemas()?;
                let default: Option<String> = conn.default_schema().ok().flatten();
                Ok::<Connected, anyhow::Error>((conn, version, schemas, default))
            },
            {
                let name = name.to_string();
                move |app: &mut App, result: anyhow::Result<Connected>| {
                    app.db.connecting = None;
                    match result {
                        Ok((conn, version, schemas, default)) => {
                            let live = Live {
                                canceller: conn.canceller(),
                                kind: conn.kind(),
                                conn: Arc::new(Mutex::new(conn)),
                            };
                            app.db.live.insert(name.clone(), live);
                            app.msg(format!("Connected to {name} ({version})"));
                            if app.db.active.is_none() {
                                app.db.active = Some(name.clone());
                            }
                            if let Some(i) = app.db_find(&NodeKind::Conn(name.clone())) {
                                app.db_set_children(i, schema_nodes(&name, &schemas));
                                // One schema (or a known default): open it straight away.
                                let open = if schemas.len() == 1 { schemas.first().cloned() } else { default };
                                if let Some(s) = open
                                    && let Some(j) = app.db_find(&NodeKind::Schema { conn: name.clone(), schema: s })
                                {
                                    app.db_toggle(j);
                                }
                            }
                            if let Some(job) = app.db.pending.take().filter(|j| j.conn == name) {
                                app.db_execute(job);
                            }
                        }
                        Err(e) if ez_db::is_auth_error(&e) && !asked => {
                            app.overlay = Overlay::Prompt(Prompt {
                                title: format!("Password for {name}"),
                                input: LineInput::default(),
                                action: PromptAction::DbPassword(name),
                            });
                        }
                        Err(e) => {
                            app.db.pending = None;
                            app.err(format!("{name}: {}", ez_db::error_text(&e)));
                        }
                    }
                }
            },
        );
    }

    pub fn db_password(&mut self, name: String, password: String) {
        self.db_connect(&name, Some(password));
    }

    fn db_find(&self, kind: &NodeKind) -> Option<usize> {
        self.db.nodes.iter().position(|n| &n.kind == kind)
    }

    /// Replace the children of node `i` (expanding it).
    fn db_set_children(&mut self, i: usize, children: Vec<NodeKind>) {
        self.db_collapse(i);
        let depth = self.db.nodes[i].depth + 1;
        self.db.nodes[i].expanded = true;
        let children = if children.is_empty() { vec![NodeKind::Message("(empty)".into())] } else { children };
        let new: Vec<Node> = children.into_iter().map(|kind| Node { kind, depth, expanded: false }).collect();
        self.db.nodes.splice(i + 1..i + 1, new);
    }

    fn db_collapse(&mut self, i: usize) {
        let depth = self.db.nodes[i].depth;
        let end =
            (i + 1..self.db.nodes.len()).find(|&j| self.db.nodes[j].depth <= depth).unwrap_or(self.db.nodes.len());
        self.db.nodes.drain(i + 1..end);
        self.db.nodes[i].expanded = false;
        if self.db.sel > i && self.db.sel < end {
            self.db.sel = i;
        } else if self.db.sel >= end {
            self.db.sel -= end - i - 1;
        }
    }

    /// Run `work` with the live connection on a worker thread.
    fn db_with<T: Send + 'static>(
        &mut self,
        conn: &str,
        label: Option<&str>,
        work: impl FnOnce(&mut dyn ez_db::Connection) -> T + Send + 'static,
        done: impl FnOnce(&mut App, T) + Send + 'static,
    ) {
        let Some(live) = self.db.live.get(conn) else { return };
        let shared = live.conn.clone();
        // Queries and previews show as running (and can be cancelled); tree
        // loads queue quietly behind them on the connection's lock.
        let tracked = label.is_some();
        if let Some(l) = label {
            self.db.running = Some((conn.to_string(), l.to_string()));
        }
        self.events.spawn(
            move || {
                let mut c = lock(&shared);
                work(c.as_mut())
            },
            move |app, result| {
                if tracked {
                    app.db.running = None;
                }
                done(app, result)
            },
        );
    }

    fn db_toggle(&mut self, i: usize) {
        let Some(node) = self.db.nodes.get(i) else { return };
        if node.expanded {
            return self.db_collapse(i);
        }
        match node.kind.clone() {
            NodeKind::Conn(name) => {
                if self.db.live.contains_key(&name) {
                    self.db_set_children(i, vec![NodeKind::Message("loading…".into())]);
                    let n = name.clone();
                    self.db_with(
                        &name,
                        None,
                        |c| c.schemas(),
                        move |app, r| {
                            if let Some(i) = app.db_find(&NodeKind::Conn(n.clone())) {
                                match r {
                                    Ok(s) => app.db_set_children(i, schema_nodes(&n, &s)),
                                    Err(e) => app.err(ez_db::error_text(&e)),
                                }
                            }
                        },
                    );
                } else {
                    self.db_connect(&name, None);
                }
            }
            NodeKind::Schema { conn, schema } => {
                self.db_set_children(i, vec![NodeKind::Message("loading…".into())]);
                let key = NodeKind::Schema { conn: conn.clone(), schema: schema.clone() };
                let s = schema.clone();
                let c2 = conn.clone();
                self.db_with(
                    &conn,
                    None,
                    move |c| c.tables(&s),
                    move |app, r| {
                        let Some(i) = app.db_find(&key) else { return };
                        match r {
                            Ok(tables) => {
                                let kids = tables
                                    .into_iter()
                                    .map(|t| NodeKind::Table {
                                        conn: c2.clone(),
                                        schema: schema.clone(),
                                        table: t.name,
                                        kind: t.kind,
                                    })
                                    .collect();
                                app.db_set_children(i, kids);
                            }
                            Err(e) => {
                                app.db_set_children(i, vec![NodeKind::Message(ez_db::error_text(&e))]);
                            }
                        }
                    },
                );
            }
            NodeKind::Table { conn, schema, table, .. } => {
                self.db_set_children(i, vec![NodeKind::Message("loading…".into())]);
                let key = self.db.nodes[i].kind.clone();
                let (s, t) = (schema.clone(), table.clone());
                self.db_with(
                    &conn,
                    None,
                    move |c| c.columns(&s, &t),
                    move |app, r| {
                        let Some(i) = app.db_find(&key) else { return };
                        let kids = match r {
                            Ok(cols) => cols
                                .into_iter()
                                .map(|c| {
                                    let mut s = format!("{}  {}", c.name, c.data_type);
                                    if c.primary_key {
                                        s.push_str("  PK");
                                    }
                                    if !c.nullable {
                                        s.push_str("  NOT NULL");
                                    }
                                    NodeKind::Column(s)
                                })
                                .collect(),
                            Err(e) => vec![NodeKind::Message(ez_db::error_text(&e))],
                        };
                        app.db_set_children(i, kids);
                    },
                );
            }
            NodeKind::Column(_) | NodeKind::Message(_) => {}
        }
    }

    fn db_preview(&mut self, conn: String, schema: String, table: String, offset: usize) {
        let kind = self.db.live.get(&conn).map(|l| l.kind);
        let Some(kind) = kind else { return };
        let (s, t) = (schema.clone(), table.clone());
        let c2 = conn.clone();
        self.db_with(
            &c2,
            Some(&format!("preview {table}")),
            move |c| {
                // One extra row tells whether there is another page.
                c.preview(&s, &t, PAGE + 1, offset, &[]).map(|mut r| {
                    if r.rows.len() > PAGE {
                        r.rows.truncate(PAGE);
                        r.truncated = true;
                    }
                    r
                })
            },
            move |app, r| match r {
                Ok(res) => {
                    app.msg(format!("{table}: {}", res.summary()));
                    app.db_show_result(ResultView::new(conn, kind, Source::Preview { schema, table, offset }, res));
                }
                Err(e) => app.err(ez_db::error_text(&e)),
            },
        );
    }

    fn db_show_result(&mut self, view: ResultView) {
        self.db.result = Some(view);
        let focus = self.focus == Focus::Panel;
        self.show_panel(PanelTab::Results, focus);
    }

    // ------------------------------------------------------------------
    // SQL from buffers
    // ------------------------------------------------------------------

    /// `:sql [all|explain|cancel]`; Alt-Enter in a `.sql` buffer.
    pub fn sql_command(&mut self, args: &str) {
        match args {
            "cancel" => return self.db_cancel(),
            "" | "all" | "explain" => {}
            _ => return self.err(format!("E475: Invalid argument: {args}")),
        }
        if !self.db.loaded {
            self.db_load_config();
        }
        let Some(conn) = self.db.active.clone().filter(|c| self.db_config(c).is_some()) else {
            return self.db_pick_connection(Some(args.to_string()));
        };
        let Some(cfg) = self.db_config(&conn) else { return };
        let kind = self.db.live.get(&conn).map(|l| l.kind).or_else(|| cfg.db_kind().ok()).unwrap_or(DbKind::Sqlite);
        let Some(doc) = self.editor.doc() else { return self.err("E32: No file name") };
        let Some(view) = self.editor.view() else { return };
        let rope = doc.rope();
        let text = doc.text();
        let sel = view.sel.primary();
        let (a, b) = (sel.anchor.min(sel.head), sel.anchor.max(sel.head));
        let visual = self.engine_in_visual() && b > a;
        let script = if args == "all" {
            text.clone()
        } else if visual {
            rope.slice(a..(b + 1).min(rope.len_chars())).to_string()
        } else {
            let head = sel.head.min(rope.len_chars());
            let byte = rope.char_to_byte(head);
            // On a blank line (or past the end), run the statement above.
            let line = rope.char_to_line(head);
            let blank = rope.line(line).to_string().trim().is_empty() || text[byte..].trim().is_empty();
            let probe = if blank { text[..byte].trim_end().len().saturating_sub(1) } else { byte };
            match ez_db::statement_at(&text, probe, kind) {
                Some(s) => s.text,
                None => return self.err("No SQL statement under the cursor"),
            }
        };
        let mut statements: Vec<String> = if kind == DbKind::Mongo {
            vec![script.trim().to_string()]
        } else {
            ez_db::split_statements(&script, kind).into_iter().map(|s| s.text).collect()
        };
        statements.retain(|s| !s.trim().is_empty());
        if statements.is_empty() {
            return self.err("No SQL statement under the cursor");
        }
        if args == "explain" {
            if statements.len() > 1 {
                return self.err("Explain works on one statement");
            }
            statements[0] = ez_db::explain_sql(kind, &statements[0], false);
        }
        let job = SqlJob { conn, statements };
        // Safety checks before anything is sent.
        let classes: Vec<ez_db::Classification> = job.statements.iter().map(|s| ez_db::classify(s, kind)).collect();
        if cfg.read_only
            && let Some(c) = classes.iter().find(|c| !c.is_read_only())
        {
            return self.err(format!("{} is read-only: {} refused", job.conn, c.verb));
        }
        let warnings: Vec<String> = classes.iter().filter_map(|c| c.warning()).collect();
        if !warnings.is_empty() {
            self.db.pending = Some(job.clone());
            self.overlay = Overlay::Confirm(Confirm {
                title: format!("Run on {}?", job.conn),
                message: warnings.join(" "),
                buttons: vec![
                    ("Run".into(), ConfirmAction::Db(DbConfirm::Run)),
                    ("Cancel".into(), ConfirmAction::Cancel),
                ],
                selected: 1,
            });
            return;
        }
        self.db_execute(job);
    }

    fn engine_in_visual(&self) -> bool {
        matches!(self.engine().mode_name(), "VISUAL" | "V-LINE" | "V-BLOCK")
    }

    pub fn db_confirm(&mut self, c: DbConfirm) {
        match c {
            DbConfirm::Run => {
                if let Some(job) = self.db.pending.take() {
                    self.db_execute(job);
                }
            }
        }
    }

    fn db_pick_connection(&mut self, then: Option<String>) {
        if self.db.conns.is_empty() {
            return self.err("No database connections: add one with :dbedit (or set DATABASE_URL)");
        }
        let items = self
            .db
            .conns
            .iter()
            .map(|c| {
                let cmd = match &then {
                    Some(a) => format!("dbuse {} {}", c.name, if a.is_empty() { "run" } else { a }),
                    None => format!("dbuse {}", c.name),
                };
                let live = if self.db.live.contains_key(&c.name) { " · connected" } else { "" };
                PickItem::new(&c.name, &format!("{}{live}", c.describe()), PickAction::RunCommand(cmd))
            })
            .collect();
        self.overlay = Overlay::Picker(Picker::new("Database connection", items, false));
    }

    /// `:dbuse [name [run|all|explain]]`
    pub fn db_use(&mut self, args: &str) {
        if !self.db.loaded {
            self.db_load_config();
        }
        if args.is_empty() {
            return self.db_pick_connection(None);
        }
        // Names may contain spaces; a trailing run/all/explain re-runs `:sql`.
        let (name, then) = match args.rsplit_once(' ') {
            Some((n, t @ ("run" | "all" | "explain"))) => (n, Some(t)),
            _ => (args, None),
        };
        if self.db_config(name).is_none() {
            return self.err(format!("Unknown connection: {name}"));
        }
        self.db.active = Some(name.to_string());
        self.msg(format!("SQL buffers run on {name}"));
        if let Some(t) = then {
            self.sql_command(if t == "run" { "" } else { t });
        }
    }

    fn db_execute(&mut self, job: SqlJob) {
        if !self.db.live.contains_key(&job.conn) {
            let name = job.conn.clone();
            self.db.pending = Some(job);
            return self.db_connect(&name, None);
        }
        if let Some((c, l)) = &self.db.running {
            return self.err(format!("{c} is busy with {l} (:sql cancel)"));
        }
        let kind = self.db.live[&job.conn].kind;
        let conn = job.conn.clone();
        let label = job.statements[0].split_whitespace().next().unwrap_or("query").to_uppercase();
        self.msg(format!("Running on {conn} …"));
        let statements = job.statements.clone();
        let c2 = conn.clone();
        self.db_with(
            &c2,
            Some(&label),
            move |c| {
                statements
                    .iter()
                    .map(|s| (s.clone(), c.query(s, PAGE).map_err(|e| ez_db::error_text(&e))))
                    .take_while_inclusive(|(_, r)| r.is_ok())
                    .collect::<Vec<_>>()
            },
            move |app, results| app.db_results(&conn, kind, results),
        );
    }

    fn db_results(&mut self, conn: &str, kind: DbKind, results: Vec<(String, Result<QueryResult, String>)>) {
        let n = results.len();
        let mut last_rows: Option<(String, QueryResult)> = None;
        let mut last_msg = String::new();
        for (sql, r) in results {
            let head: String = sql.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
            match r {
                Ok(res) => {
                    self.log("sql", &format!("{head} → {}", res.summary()), false);
                    last_msg = res.summary();
                    if !res.columns.is_empty() {
                        last_rows = Some((sql, res));
                    }
                }
                Err(e) => {
                    self.log("sql", &format!("{head} → {e}"), true);
                    self.err(format!("{conn}: {e}"));
                    if let Some((sql, res)) = last_rows {
                        self.db_show_result(ResultView::new(conn.to_string(), kind, Source::Sql(sql), res));
                    }
                    return;
                }
            }
        }
        let prefix = if n > 1 { format!("{n} statements · ") } else { String::new() };
        self.msg(format!("{conn}: {prefix}{last_msg}"));
        // Statements are idempotent to re-read; refresh the tree after schema changes.
        if let Some((sql, res)) = last_rows {
            self.db_show_result(ResultView::new(conn.to_string(), kind, Source::Sql(sql), res));
        }
    }

    fn db_cancel(&mut self) {
        let Some((conn, label)) = self.db.running.clone() else { return self.msg("Nothing is running") };
        if let Some(live) = self.db.live.get(&conn) {
            match live.canceller.cancel() {
                Ok(()) => self.msg(format!("Cancelling {label} on {conn} …")),
                Err(e) => self.err(format!("Could not cancel: {}", ez_db::error_text(&e))),
            }
        }
    }

    /// `:dbedit`: open the workspace connection file (with an example when new).
    pub fn db_edit_config(&mut self) {
        let path = ez_db::workspace_db_path(&self.root);
        let new = !path.exists();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        self.open_path(&path);
        if new
            && let Some(doc) = self.editor.doc()
            && doc.path() == Some(path.as_path())
            && doc.len_chars() == 0
        {
            let id = doc.id;
            self.apply_transaction(id, Transaction::single(Change::insert(0, CONFIG_EXAMPLE)));
        }
        self.db.loaded = false;
    }

    /// `:dbexport [file]` (format from the extension: .csv, .json or .sql).
    pub fn db_export(&mut self, arg: &str) {
        let Some(view) = &self.db.result else { return self.err("No query result to export") };
        if arg.is_empty() {
            let name = match &view.source {
                Source::Preview { table, .. } => format!("{table}.csv"),
                Source::Sql(_) => "result.csv".into(),
            };
            self.overlay = Overlay::Prompt(Prompt {
                title: "Export to (.csv, .json or .sql)".into(),
                input: LineInput::with(&name),
                action: PromptAction::DbExport,
            });
            return;
        }
        let path = if Path::new(arg).is_absolute() { PathBuf::from(arg) } else { self.root.join(arg) };
        let format = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
            "json" => ExportFormat::Json,
            "sql" => ExportFormat::SqlInsert,
            "csv" | "" => ExportFormat::Csv,
            e => return self.err(format!("E475: Unknown export format: .{e} (csv, json or sql)")),
        };
        let table = match &view.source {
            Source::Preview { schema, table, .. } => Some((schema.as_str(), table.as_str())),
            Source::Sql(_) => None,
        };
        let text = ez_db::export(&view.result, format, view.kind, table);
        let rows = view.result.rows.len();
        let truncated = view.result.truncated;
        match std::fs::write(&path, text) {
            Ok(()) => {
                let more = if truncated { " (only the fetched rows)" } else { "" };
                self.msg(format!("Exported {rows} rows to {}{more}", ez_workspace::display_path(&path, &self.root)));
                self.tree.refresh();
            }
            Err(e) => self.err(format!("E212: Can't open file for writing: {e}")),
        }
    }

    // ------------------------------------------------------------------
    // Keys
    // ------------------------------------------------------------------

    pub fn db_sidebar_key(&mut self, key: Key) {
        let n = self.db.nodes.len();
        let h = self.db.height.max(1);
        match key.code {
            KeyCode::Esc => self.focus = Focus::Editor,
            KeyCode::Char('j') | KeyCode::Down => self.db.sel = (self.db.sel + 1).min(n.saturating_sub(1)),
            KeyCode::Char('k') | KeyCode::Up => self.db.sel = self.db.sel.saturating_sub(1),
            KeyCode::Char('g') | KeyCode::Home => self.db.sel = 0,
            KeyCode::Char('G') | KeyCode::End => self.db.sel = n.saturating_sub(1),
            KeyCode::PageDown => self.db.sel = (self.db.sel + h).min(n.saturating_sub(1)),
            KeyCode::PageUp => self.db.sel = self.db.sel.saturating_sub(h),
            KeyCode::Enter | KeyCode::Char('o') => self.db_activate(self.db.sel),
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Char(' ') => {
                if self.db.nodes.get(self.db.sel).is_some_and(|n| !n.expanded) {
                    self.db_toggle(self.db.sel);
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                let i = self.db.sel;
                if self.db.nodes.get(i).is_some_and(|n| n.expanded) {
                    self.db_collapse(i);
                } else if let Some(d) = self.db.nodes.get(i).map(|n| n.depth).filter(|d| *d > 0) {
                    self.db.sel = (0..i).rev().find(|&j| self.db.nodes[j].depth < d).unwrap_or(0);
                }
            }
            KeyCode::Char('p') => {
                if let Some(NodeKind::Table { conn, schema, table, .. }) =
                    self.db.nodes.get(self.db.sel).map(|n| n.kind.clone())
                {
                    self.db_preview(conn, schema, table, 0);
                }
            }
            KeyCode::Char('c') => self.db_count(),
            KeyCode::Char('s') => self.db_console(),
            KeyCode::Char('u') => {
                if let Some(c) = self.db_node_conn(self.db.sel) {
                    self.db_use(&c);
                }
            }
            KeyCode::Char('d') => {
                if let Some(c) = self.db_node_conn(self.db.sel) {
                    self.db.live.remove(&c);
                    if let Some(i) = self.db_find(&NodeKind::Conn(c.clone())) {
                        self.db_collapse(i);
                        self.db.sel = i;
                    }
                    self.msg(format!("Disconnected from {c}"));
                }
            }
            KeyCode::Char('r') => {
                self.db_load_config();
                self.msg(format!("{} connection(s)", self.db.conns.len()));
            }
            KeyCode::Char('a') | KeyCode::Char('e') => self.db_edit_config(),
            KeyCode::Char(':') => self.open_cmdline(':', ""),
            KeyCode::Char('?') => self.db_help(),
            _ => {}
        }
    }

    fn db_help(&mut self) {
        let text = "Database sidebar\n\n\
            Enter     expand / preview a table\n\
            l h       expand / collapse\n\
            p         preview the table (500 rows a page)\n\
            c         count the rows of the table\n\
            s         SQL console for the connection (.ez/sql/<name>.sql)\n\
            u         run SQL buffers on this connection\n\
            d         disconnect\n\
            r         reload the connection list\n\
            a         edit .ez/databases.toml\n\n\
            SQL buffers\n\n\
            Alt-Enter        run the statement under the cursor (or the selection)\n\
            :sql all         run the whole buffer\n\
            :sql explain     show the plan\n\
            :sql cancel      cancel the running statement\n\
            :dbuse           choose the connection\n\n\
            Results (panel)\n\n\
            arrows hjkl  move · Enter  row details · y  copy cell · Y  copy row\n\
            n p  next / previous page of a preview · e  export (:dbexport)";
        self.overlay = Overlay::Info(InfoPopup::new("Database", text, false));
    }

    fn db_node_conn(&self, i: usize) -> Option<String> {
        let mut j = i;
        loop {
            match &self.db.nodes.get(j)?.kind {
                NodeKind::Conn(c) => return Some(c.clone()),
                NodeKind::Schema { conn, .. } | NodeKind::Table { conn, .. } => return Some(conn.clone()),
                _ if j == 0 => return None,
                _ => j -= 1,
            }
        }
    }

    fn db_activate(&mut self, i: usize) {
        let Some(node) = self.db.nodes.get(i) else { return };
        match node.kind.clone() {
            NodeKind::Table { conn, schema, table, .. } => self.db_preview(conn, schema, table, 0),
            _ => self.db_toggle(i),
        }
    }

    fn db_count(&mut self) {
        let Some(NodeKind::Table { conn, schema, table, .. }) = self.db.nodes.get(self.db.sel).map(|n| n.kind.clone())
        else {
            return;
        };
        self.db_with(
            &conn,
            None,
            move |c| c.count(&schema, &table).map(|n| (table, n)),
            |app, r| match r {
                Ok((t, n)) => app.msg(format!("{t}: {n} rows")),
                Err(e) => app.err(ez_db::error_text(&e)),
            },
        );
    }

    /// Open `.ez/sql/<connection>.sql` and make it the active connection.
    fn db_console(&mut self) {
        let Some(conn) = self.db_node_conn(self.db.sel) else { return };
        let file: String =
            conn.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let path = self.root.join(".ez").join("sql").join(format!("{file}.sql"));
        let _ = std::fs::create_dir_all(path.parent().unwrap_or(&self.root));
        self.db.active = Some(conn.clone());
        self.open_path(&path);
        self.msg(format!("SQL console for {conn}: Alt-Enter runs the statement under the cursor"));
    }

    pub fn results_key(&mut self, key: Key) {
        let rows = self.panel.rows.saturating_sub(2).max(1);
        let Some(v) = &mut self.db.result else {
            if key.code == KeyCode::Esc {
                self.focus = Focus::Editor;
            }
            return;
        };
        let nrows = v.result.rows.len();
        let ncols = v.result.columns.len();
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => v.row = (v.row + 1).min(nrows.saturating_sub(1)),
            KeyCode::Char('k') | KeyCode::Up => v.row = v.row.saturating_sub(1),
            KeyCode::Char('l') | KeyCode::Right => v.col = (v.col + 1).min(ncols.saturating_sub(1)),
            KeyCode::Char('h') | KeyCode::Left => v.col = v.col.saturating_sub(1),
            KeyCode::Char('0') | KeyCode::Home => v.col = 0,
            KeyCode::Char('$') | KeyCode::End => v.col = ncols.saturating_sub(1),
            KeyCode::Char('g') => v.row = 0,
            KeyCode::Char('G') => v.row = nrows.saturating_sub(1),
            KeyCode::PageDown => v.row = (v.row + rows).min(nrows.saturating_sub(1)),
            KeyCode::PageUp => v.row = v.row.saturating_sub(rows),
            KeyCode::Char('y') => {
                if let Some(val) = v.result.rows.get(v.row).and_then(|r| r.get(v.col)) {
                    let s = val.to_text().unwrap_or_default();
                    self.registers.yank(Some('+'), ez_core::register::RegisterValue::new(s, false));
                    self.msg("Copied the cell");
                }
            }
            KeyCode::Char('Y') => {
                if let Some(r) = v.result.rows.get(v.row) {
                    let s: Vec<String> = r.iter().map(|x| x.to_text().unwrap_or_default()).collect();
                    self.registers.yank(Some('+'), ez_core::register::RegisterValue::new(s.join("\t"), false));
                    self.msg("Copied the row (tab separated)");
                }
            }
            KeyCode::Enter => {
                if let Some(r) = v.result.rows.get(v.row) {
                    let w = v.result.columns.iter().map(|c| c.chars().count()).max().unwrap_or(0);
                    let text: Vec<String> = v
                        .result
                        .columns
                        .iter()
                        .zip(r)
                        .map(|(c, x)| format!("{c:>w$}  {}", x.to_text().unwrap_or_else(|| "NULL".into())))
                        .collect();
                    let title = format!("Row {}", v.row + 1);
                    self.overlay = Overlay::Info(InfoPopup::new(&title, &text.join("\n"), false));
                }
            }
            KeyCode::Char('n') | KeyCode::Char('p') => {
                if let Source::Preview { schema, table, offset } = v.source.clone() {
                    let next = key.code == KeyCode::Char('n');
                    if next && !v.result.truncated {
                        return self.msg("Last page");
                    }
                    if !next && offset == 0 {
                        return self.msg("First page");
                    }
                    let offset = if next { offset + PAGE } else { offset.saturating_sub(PAGE) };
                    let conn = v.conn.clone();
                    self.db_preview(conn, schema, table, offset);
                }
            }
            KeyCode::Char('e') => self.db_export(""),
            KeyCode::Char('c') if key.mods.ctrl => self.db_cancel(),
            _ => {}
        }
    }

    pub fn db_click(&mut self, hit: DbHit, double: bool) {
        match hit {
            DbHit::Row(i) => {
                self.blur();
                self.focus = Focus::Database;
                if self.db.sel == i || double {
                    self.db_activate(i);
                }
                self.db.sel = i;
            }
            DbHit::Cell(r, c) => {
                self.blur();
                self.focus = Focus::Panel;
                if let Some(v) = &mut self.db.result {
                    v.row = r;
                    v.col = c;
                }
            }
            DbHit::Grid => {
                self.blur();
                self.focus = Focus::Panel;
            }
        }
    }

    pub fn db_scroll(&mut self, down: bool, sidebar: bool) {
        if sidebar {
            let max = self.db.nodes.len().saturating_sub(self.db.height);
            self.db.scroll = if down { (self.db.scroll + 3).min(max) } else { self.db.scroll.saturating_sub(3) };
            self.db.sel = self.db.sel.clamp(self.db.scroll, self.db.scroll + self.db.height.saturating_sub(1));
        } else if let Some(v) = &mut self.db.result {
            let n = v.result.rows.len().saturating_sub(1);
            v.row = if down { (v.row + 3).min(n) } else { v.row.saturating_sub(3) };
        }
    }

    pub fn db_status(&self) -> Option<String> {
        let doc = self.editor.doc()?;
        if !is_sql_doc(doc) {
            return None;
        }
        let name = self.db.active.as_ref()?;
        let state = if self.db.running.as_ref().is_some_and(|(c, _)| c == name) {
            " ⟳"
        } else if self.db.live.contains_key(name) {
            ""
        } else {
            " (not connected)"
        };
        Some(format!("⛁ {name}{state}"))
    }
}

fn schema_nodes(conn: &str, schemas: &[String]) -> Vec<NodeKind> {
    schemas.iter().map(|s| NodeKind::Schema { conn: conn.to_string(), schema: s.clone() }).collect()
}

// Small helper: like take_while, but keeps the first failing item.
trait TakeWhileInclusive: Iterator + Sized {
    fn take_while_inclusive<P: FnMut(&Self::Item) -> bool>(self, p: P) -> TakeWhileIncl<Self, P> {
        TakeWhileIncl { it: self, p, done: false }
    }
}
impl<I: Iterator> TakeWhileInclusive for I {}
struct TakeWhileIncl<I, P> {
    it: I,
    p: P,
    done: bool,
}
impl<I: Iterator, P: FnMut(&I::Item) -> bool> Iterator for TakeWhileIncl<I, P> {
    type Item = I::Item;
    fn next(&mut self) -> Option<I::Item> {
        if self.done {
            return None;
        }
        let x = self.it.next()?;
        if !(self.p)(&x) {
            self.done = true;
        }
        Some(x)
    }
}

// ----------------------------------------------------------------------
// Drawing
// ----------------------------------------------------------------------

pub fn draw_db_sidebar(f: &mut Frame, app: &mut App, r: Rect) {
    if !app.db.loaded {
        app.db_load_config();
    }
    let t = app.theme.clone();
    let base = Style::default().bg(t.panel_bg).fg(t.fg);
    let focused = app.focus == Focus::Database;
    if app.db.nodes.is_empty() {
        let lines = [
            "No database connections.",
            "",
            "Press a to add one to",
            ".ez/databases.toml, or set",
            "DATABASE_URL. ? for help.",
        ];
        for (i, l) in lines.iter().enumerate() {
            put_str(f.buffer_mut(), r.x + 1, r.y + 1 + i as u16, l, r.width.saturating_sub(2), base.fg(t.dim));
        }
        app.hits.push(r, Hit::DbArea);
        return;
    }
    let h = r.height as usize;
    app.db.height = h;
    let sel = app.db.sel.min(app.db.nodes.len() - 1);
    app.db.sel = sel;
    if sel < app.db.scroll {
        app.db.scroll = sel;
    } else if sel >= app.db.scroll + h {
        app.db.scroll = sel + 1 - h;
    }
    app.hits.push(r, Hit::DbArea);
    let active = app.db.active.clone();
    for (row, (i, node)) in app.db.nodes.iter().enumerate().skip(app.db.scroll).take(h).enumerate() {
        let y = r.y + row as u16;
        let is_sel = i == sel;
        let bg = if is_sel && focused {
            t.popup_sel
        } else if is_sel {
            t.cursorline
        } else {
            t.panel_bg
        };
        let line = Rect { x: r.x, y, width: r.width, height: 1 };
        fill(f.buffer_mut(), line, Style::default().bg(bg));
        let indent = 1 + node.depth * 2;
        let arrow = if node.expanded { "▾ " } else { "▸ " };
        let (text, style, extra) = match &node.kind {
            NodeKind::Conn(name) => {
                let live = app.db.live.get(name);
                let cfg = app.db.conns.iter().find(|c| &c.name == name);
                let kind = cfg.and_then(|c| c.db_kind().ok()).map(|k| k.label()).unwrap_or("?");
                let mut extra = format!(" {kind}");
                if live.is_some() {
                    extra.push_str(" ●");
                }
                if app.db.connecting.as_deref() == Some(name) {
                    extra.push_str(" …");
                }
                if cfg.is_some_and(|c| c.read_only) {
                    extra.push_str(" ro");
                }
                if active.as_deref() == Some(name) {
                    extra.push_str(" ⛁");
                }
                (format!("{arrow}{name}"), base.bg(bg).add_modifier(Modifier::BOLD), extra)
            }
            NodeKind::Schema { schema, .. } => (format!("{arrow}{schema}"), base.bg(bg).fg(t.accent), String::new()),
            NodeKind::Table { table, kind, .. } => {
                (format!("{arrow}{} {table}", kind_icon(kind)), base.bg(bg), String::new())
            }
            NodeKind::Column(s) => (format!("  {s}"), base.bg(bg).fg(t.dim), String::new()),
            NodeKind::Message(s) => (format!("  {s}"), base.bg(bg).fg(t.dim), String::new()),
        };
        let x = put_str(f.buffer_mut(), r.x + indent, y, &text, r.width.saturating_sub(indent), style);
        put_str(f.buffer_mut(), x, y, &extra, (r.x + r.width).saturating_sub(x), base.bg(bg).fg(t.dim));
        app.hits.push(line, Hit::Db(DbHit::Row(i)));
    }
}

pub fn draw_results(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let base = Style::default().bg(t.panel_bg).fg(t.fg);
    let focused = app.focus == Focus::Panel;
    app.hits.push(r, Hit::Db(DbHit::Grid));
    let Some(v) = &mut app.db.result else {
        let msg = if app.db.running.is_some() {
            "Running …"
        } else {
            "Query results appear here: Alt-Enter in a .sql buffer, or p on a table in the database sidebar (:db)."
        };
        put_str(f.buffer_mut(), r.x + 2, r.y, msg, r.width.saturating_sub(2), base.fg(t.dim));
        return;
    };
    // Info line.
    let mut info = format!(" {} · {} · {}", v.conn, v.title(), v.result.summary());
    if let Some((_, l)) = &app.db.running {
        info.push_str(&format!(" · running {l} …"));
    }
    let hint = "  Enter row · y copy · e export · n/p page";
    put_str(f.buffer_mut(), r.x, r.y, &info, r.width, base.fg(t.dim));
    let hx = r.x + r.width.saturating_sub(hint.chars().count() as u16 + 1);
    if hx > r.x + info.chars().count() as u16 + 1 {
        put_str(f.buffer_mut(), hx, r.y, hint, r.width.saturating_sub(hx - r.x), base.fg(t.dim));
    }
    if v.result.columns.is_empty() {
        return;
    }
    let body_h = r.height.saturating_sub(2) as usize;
    let nrows = v.result.rows.len();
    v.row = v.row.min(nrows.saturating_sub(1));
    v.col = v.col.min(v.result.columns.len() - 1);
    if v.row < v.scroll {
        v.scroll = v.row;
    } else if body_h > 0 && v.row >= v.scroll + body_h {
        v.scroll = v.row + 1 - body_h;
    }
    // Horizontal: keep the selected column visible.
    let first = match &v.source {
        Source::Preview { offset, .. } => *offset,
        Source::Sql(_) => 0,
    };
    let gutter = ((first + nrows).max(1).to_string().len() as u16 + 1).max(3);
    let avail = r.width.saturating_sub(gutter + 1);
    if v.col < v.col_scroll {
        v.col_scroll = v.col;
    }
    loop {
        let used: u16 = v.widths[v.col_scroll..=v.col].iter().map(|w| w + 3).sum();
        if used <= avail || v.col_scroll >= v.col {
            break;
        }
        v.col_scroll += 1;
    }
    let header_y = r.y + 1;
    let head_style = base.bg(t.status_bg).add_modifier(Modifier::BOLD);
    fill(f.buffer_mut(), Rect { y: header_y, height: 1, ..r }, head_style);
    let mut x = r.x + gutter + 1;
    let right = r.x + r.width;
    let mut cols = Vec::new();
    for c in v.col_scroll..v.result.columns.len() {
        if x >= right {
            break;
        }
        let w = v.widths[c].min(right - x);
        put_str(f.buffer_mut(), x, header_y, &v.result.columns[c], w, head_style);
        cols.push((c, x, w));
        x += v.widths[c] + 3;
    }
    for (row_i, row) in v.result.rows.iter().enumerate().skip(v.scroll).take(body_h) {
        let y = header_y + 1 + (row_i - v.scroll) as u16;
        let zebra = if row_i % 2 == 1 { t.cursorline } else { t.panel_bg };
        fill(f.buffer_mut(), Rect { y, height: 1, ..r }, Style::default().bg(zebra));
        let num = format!("{:>w$}", first + row_i + 1, w = gutter as usize - 1);
        put_str(f.buffer_mut(), r.x, y, &num, gutter, base.bg(zebra).fg(t.dim));
        for &(c, cx, w) in &cols {
            let val = row.get(c);
            let text = val.map(|x| x.display_max(w as usize)).unwrap_or_default();
            let selected = row_i == v.row && c == v.col;
            let mut style = base.bg(zebra);
            if val.is_some_and(|x| x.is_null()) {
                style = style.fg(t.dim);
            }
            if selected {
                style = style.bg(if focused { t.popup_sel } else { t.selection }).add_modifier(Modifier::BOLD);
                fill(
                    f.buffer_mut(),
                    Rect { x: cx.saturating_sub(1), y, width: (w + 2).min(right - cx + 1), height: 1 },
                    style,
                );
            }
            let numeric = val.is_some_and(|x| x.is_numeric());
            let tx = if numeric { cx + w.saturating_sub(text.chars().count() as u16) } else { cx };
            put_str(f.buffer_mut(), tx, y, &text, w, style);
            app.hits.push(Rect { x: cx.saturating_sub(1), y, width: w + 3, height: 1 }, Hit::Db(DbHit::Cell(row_i, c)));
        }
    }
}
