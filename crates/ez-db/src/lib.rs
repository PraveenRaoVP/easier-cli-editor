//! ez-db: the backend of ez's database explorer.
//!
//! Blocking APIs only: the UI calls them from background threads. Drivers:
//! SQLite (`rusqlite`, bundled), PostgreSQL (`postgres`, rustls), MySQL and
//! MariaDB (`mysql`, rustls) and MongoDB (through the `mongosh` CLI).
//!
//! ```no_run
//! # fn main() -> anyhow::Result<()> {
//! let cfg = ez_db::ConnectionConfig::from_url("dev", "sqlite::memory:")?;
//! let mut conn = ez_db::connect(&cfg, None)?;
//! let stop = conn.canceller(); // hand this to the UI thread
//! let result = conn.query("select 1 as one", 500)?;
//! # let _ = (stop, result); Ok(()) }
//! ```

mod config;
mod dialect;
mod export;
mod mongo;
mod mysql;
mod pg;
mod sql;
mod sqlite;
mod tls;
mod value;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;

pub use config::{
    ConnectionConfig, DbKind, Endpoint, Origin, PasswordSource, SslMode, from_env, load_connections, parse_connections,
    parse_url, render_connections, save_connections, strip_url_password, user_db_path, workspace_db_path,
};
pub use dialect::{OrderBy, count_sql, explain_sql, preview_sql, qualified_name, quote_ident, sql_literal};
pub use export::{ExportFormat, export, to_csv, to_json, to_sql_inserts};
pub use mongo::{MONGOSH_MISSING, documents_to_result};
pub use sql::{Classification, Statement, StatementClass, classify, split_statements, statement_at};
pub use value::{DISPLAY_MAX_CHARS, QueryResult, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    Table,
    View,
    MaterializedView,
    Collection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableInfo {
    pub name: String,
    pub kind: TableKind,
    /// Planner statistics, not an exact count (None when unknown).
    pub row_estimate: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    /// Full definition when the database provides one (Postgres `pg_get_indexdef`, SQLite `sql`).
    pub definition: Option<String>,
}

/// Stops the running query of a connection from another thread.
/// Obtain it with [`Connection::canceller`] *before* starting the query.
#[derive(Clone)]
pub struct Canceller {
    flag: Arc<AtomicBool>,
    action: Arc<dyn Fn() -> Result<()> + Send + Sync>,
}

impl Canceller {
    pub(crate) fn new(flag: Arc<AtomicBool>, action: impl Fn() -> Result<()> + Send + Sync + 'static) -> Self {
        Canceller { flag, action: Arc::new(action) }
    }

    /// Ask the server to stop the current statement (Postgres cancel request,
    /// MySQL `KILL QUERY`, SQLite interrupt, killing mongosh) and stop a running script.
    pub fn cancel(&self) -> Result<()> {
        self.flag.store(true, Ordering::SeqCst);
        (self.action)()
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

impl std::fmt::Debug for Canceller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Canceller").field("cancelled", &self.is_cancelled()).finish()
    }
}

/// Receives rows in batches from [`Connection::query_stream`]. Arguments are
/// the column names and the next batch; return `false` to stop fetching.
pub type RowSink<'a> = dyn FnMut(&[String], Vec<Vec<Value>>) -> bool + 'a;

/// One statement's outcome in a script run.
#[derive(Debug, Clone)]
pub struct ScriptResult {
    pub statement: Statement,
    pub result: Result<QueryResult, String>,
}

/// An open database connection. All methods block.
pub trait Connection: Send {
    fn kind(&self) -> DbKind;

    /// Handle for stopping a running query from another thread.
    fn canceller(&self) -> Canceller;

    /// Server version string, e.g. "PostgreSQL 16.2" or "3.47.0".
    fn server_version(&mut self) -> Result<String>;

    /// Postgres schemas, MySQL databases, SQLite `main` + attached databases, Mongo databases.
    fn schemas(&mut self) -> Result<Vec<String>>;

    /// The schema the session starts in (`current_schema()`, `DATABASE()`, `main`, the URL's database).
    fn default_schema(&mut self) -> Result<Option<String>>;

    fn tables(&mut self, schema: &str) -> Result<Vec<TableInfo>>;

    /// For Mongo the columns are inferred from a sample of 100 documents.
    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>>;

    fn indexes(&mut self, schema: &str, table: &str) -> Result<Vec<IndexInfo>>;

    /// Run one statement, delivering rows in batches of about `batch_size` to `sink`.
    /// The returned result carries columns, `affected`, `elapsed` and `truncated`
    /// (true when the sink stopped early) but no rows.
    fn query_stream(&mut self, sql: &str, batch_size: usize, sink: &mut RowSink<'_>) -> Result<QueryResult>;

    /// Run one statement and keep at most `limit` rows (`truncated` is set when there were more).
    fn query(&mut self, sql: &str, limit: usize) -> Result<QueryResult> {
        let mut rows = Vec::new();
        let mut truncated = false;
        let mut sink = |_: &[String], batch: Vec<Vec<Value>>| {
            for r in batch {
                if rows.len() >= limit {
                    truncated = true;
                    return false;
                }
                rows.push(r);
            }
            true
        };
        let mut res = self.query_stream(sql, limit.saturating_add(1).clamp(1, 1000), &mut sink)?;
        res.rows = rows;
        res.truncated = truncated;
        Ok(res)
    }

    /// Split `script` into statements and run them in order, keeping at most
    /// `limit` rows each. Stops after the first error when `stop_on_error`,
    /// and always after a cancel.
    fn run_script(&mut self, script: &str, limit: usize, stop_on_error: bool) -> Vec<ScriptResult> {
        let cancel = self.canceller();
        cancel.flag.store(false, Ordering::SeqCst);
        let mut out = Vec::new();
        for statement in split_statements(script, self.kind()) {
            if cancel.is_cancelled() {
                break;
            }
            let result = self.query(&statement.text, limit).map_err(|e| error_text(&e));
            let failed = result.is_err();
            out.push(ScriptResult { statement, result });
            if failed && stop_on_error {
                break;
            }
        }
        out
    }

    /// One page of a table, with correctly quoted identifiers.
    fn preview(
        &mut self,
        schema: &str,
        table: &str,
        limit: usize,
        offset: usize,
        order_by: &[OrderBy],
    ) -> Result<QueryResult> {
        let sql = preview_sql(self.kind(), schema, table, limit, offset, order_by);
        let mut r = self.query(&sql, limit)?;
        r.truncated = false; // the page size is the LIMIT; use count() for totals
        Ok(r)
    }

    /// Exact row count of a table.
    fn count(&mut self, schema: &str, table: &str) -> Result<u64> {
        let r = self.query(&count_sql(self.kind(), schema, table), 1)?;
        match r.rows.first().and_then(|row| row.first()) {
            Some(Value::Int(n)) => Ok(*n as u64),
            Some(v) => {
                v.to_text().and_then(|t| t.parse().ok()).ok_or_else(|| anyhow::anyhow!("unexpected count {v:?}"))
            }
            None => Ok(0),
        }
    }

    /// The query plan. `analyze` executes the statement (see [`explain_sql`]).
    fn explain(&mut self, sql: &str, analyze: bool) -> Result<QueryResult> {
        let q = explain_sql(self.kind(), sql, analyze);
        self.query(&q, 10_000)
    }
}

/// Open a connection. `password` overrides every configured source; when it
/// is `None`, [`ConnectionConfig::resolve_password`] is consulted. If the
/// server rejects the login, [`is_auth_error`] is true and the UI can prompt.
pub fn connect(config: &ConnectionConfig, password: Option<&str>) -> Result<Box<dyn Connection>> {
    let ep = config.endpoint()?;
    let password = match password {
        Some(p) => Some(p.to_string()),
        None => config.resolve_password()?,
    };
    Ok(match config.db_kind()? {
        DbKind::Sqlite => Box::new(sqlite::SqliteConn::open(&ep)?),
        DbKind::Postgres => Box::new(pg::PgConn::open(&ep, password)?),
        DbKind::MySql => Box::new(mysql::MySqlConn::open(&ep, password)?),
        DbKind::Mongo => Box::new(mongo::MongoConn::open(&ep, password)?),
    })
}

/// True when an error from [`connect`] means a (different) password is needed.
pub fn is_auth_error(err: &anyhow::Error) -> bool {
    if let Some(e) = err.downcast_ref::<postgres::Error>() {
        if let Some(db) = e.as_db_error() {
            return db.code().code() == "28P01";
        }
        return e.to_string().contains("password missing");
    }
    if let Some(::mysql::Error::MySqlError(e)) = err.downcast_ref::<::mysql::Error>() {
        return e.code == 1045;
    }
    let s = format!("{err:#}");
    s.contains("Authentication failed") || s.contains("password authentication failed")
}

/// One-line error text with the driver's detail (Postgres SQLSTATE, position, hint).
pub fn error_text(err: &anyhow::Error) -> String {
    if let Some(e) = err.downcast_ref::<postgres::Error>()
        && let Some(db) = e.as_db_error()
    {
        let mut s = format!("{}: {} ({})", db.severity(), db.message(), db.code().code());
        if let Some(d) = db.detail() {
            s.push_str(&format!(" — {d}"));
        }
        if let Some(h) = db.hint() {
            s.push_str(&format!(" Hint: {h}"));
        }
        return s;
    }
    format!("{err:#}")
}
