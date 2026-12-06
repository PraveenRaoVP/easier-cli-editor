//! SQLite through rusqlite (bundled libsqlite3).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use rusqlite::types::ValueRef;
use rusqlite::{OpenFlags, params};

use crate::{
    Canceller, ColumnInfo, Connection, DbKind, Endpoint, IndexInfo, QueryResult, RowSink, TableInfo, TableKind, Value,
};

pub(crate) struct SqliteConn {
    conn: rusqlite::Connection,
    flag: Arc<AtomicBool>,
}

impl SqliteConn {
    pub fn open(ep: &Endpoint) -> Result<Self> {
        let path = ep.path.as_ref().ok_or_else(|| anyhow!("SQLite connection needs a path"))?;
        let read_only = ep.params.get("mode").is_some_and(|m| m == "ro");
        let conn = if path.as_os_str() == ":memory:" {
            rusqlite::Connection::open_in_memory()?
        } else {
            let create = ep.params.get("mode").is_some_and(|m| m == "rwc");
            if !create && !path.exists() {
                bail!("E484: Can't open file {} (add ?mode=rwc to the URL to create it)", path.display());
            }
            let mut flags = OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            flags |= if read_only {
                OpenFlags::SQLITE_OPEN_READ_ONLY
            } else if create {
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
            } else {
                OpenFlags::SQLITE_OPEN_READ_WRITE
            };
            rusqlite::Connection::open_with_flags(path, flags)?
        };
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(SqliteConn { conn, flag: Arc::new(AtomicBool::new(false)) })
    }
}

fn value(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Int(i),
        ValueRef::Real(f) => Value::Float(f),
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Bytes(b.to_vec()),
    }
}

impl Connection for SqliteConn {
    fn kind(&self) -> DbKind {
        DbKind::Sqlite
    }

    fn canceller(&self) -> Canceller {
        let handle = self.conn.get_interrupt_handle();
        Canceller::new(self.flag.clone(), move || {
            handle.interrupt();
            Ok(())
        })
    }

    fn server_version(&mut self) -> Result<String> {
        Ok(format!("SQLite {}", rusqlite::version()))
    }

    fn schemas(&mut self) -> Result<Vec<String>> {
        let mut st = self.conn.prepare("SELECT name FROM pragma_database_list ORDER BY seq")?;
        let names = st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(names)
    }

    fn default_schema(&mut self) -> Result<Option<String>> {
        Ok(Some("main".into()))
    }

    fn tables(&mut self, schema: &str) -> Result<Vec<TableInfo>> {
        let master = if schema == "temp" { "sqlite_temp_master" } else { "sqlite_master" };
        let sql = format!(
            "SELECT name, type FROM {}.{master} WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY name",
            crate::quote_ident(DbKind::Sqlite, schema)
        );
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map([], |r| {
            let kind: String = r.get(1)?;
            Ok(TableInfo {
                name: r.get(0)?,
                kind: if kind == "view" { TableKind::View } else { TableKind::Table },
                row_estimate: None,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>> {
        let mut st = self
            .conn
            .prepare("SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1, ?2) ORDER BY cid")?;
        let rows = st.query_map(params![table, schema], |r| {
            Ok(ColumnInfo {
                name: r.get(0)?,
                data_type: r.get(1)?,
                nullable: r.get::<_, i64>(2)? == 0,
                default: r.get(3)?,
                primary_key: r.get::<_, i64>(4)? > 0,
            })
        })?;
        let cols = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        if cols.is_empty() {
            bail!("no such table: {schema}.{table}");
        }
        Ok(cols)
    }

    fn indexes(&mut self, schema: &str, table: &str) -> Result<Vec<IndexInfo>> {
        let mut st =
            self.conn.prepare("SELECT name, \"unique\", origin FROM pragma_index_list(?1, ?2) ORDER BY name")?;
        let list = st
            .query_map(params![table, schema], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, String>(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let master = if schema == "temp" { "sqlite_temp_master" } else { "sqlite_master" };
        let def_sql =
            format!("SELECT sql FROM {}.{master} WHERE name = ?1", crate::quote_ident(DbKind::Sqlite, schema));
        let mut out = Vec::new();
        for (name, unique, origin) in list {
            let mut ci = self.conn.prepare("SELECT name FROM pragma_index_info(?1, ?2) ORDER BY seqno")?;
            let columns = ci
                .query_map(params![name, schema], |r| r.get::<_, Option<String>>(0))?
                .map(|c| c.map(|c| c.unwrap_or_else(|| "<expr>".into())))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let definition: Option<String> = self.conn.query_row(&def_sql, [&name], |r| r.get(0)).ok().flatten();
            out.push(IndexInfo { name, columns, unique, primary: origin == "pk", definition });
        }
        Ok(out)
    }

    fn query_stream(&mut self, sql: &str, batch_size: usize, sink: &mut RowSink<'_>) -> Result<QueryResult> {
        let start = Instant::now();
        let mut st = self.conn.prepare(sql)?;
        let ncol = st.column_count();
        let mut res = QueryResult::default();
        if ncol == 0 {
            st.raw_execute()?;
            res.affected = Some(self.conn.changes());
            res.elapsed = start.elapsed();
            return Ok(res);
        }
        res.columns = st.column_names().map(String::from).collect();
        res.column_types = st.columns().map(|c| c.decl_type().unwrap_or("").to_string()).collect();
        let columns = res.columns.clone();
        let mut rows = st.raw_query();
        let mut batch = Vec::with_capacity(batch_size.min(1024));
        while let Some(row) = rows.next()? {
            batch.push((0..ncol).map(|i| row.get_ref(i).map(value)).collect::<rusqlite::Result<Vec<_>>>()?);
            if batch.len() >= batch_size.max(1) && !sink(&columns, std::mem::take(&mut batch)) {
                res.truncated = true;
                break;
            }
        }
        if !batch.is_empty() && !sink(&columns, batch) {
            res.truncated = true;
        }
        res.elapsed = start.elapsed();
        Ok(res)
    }
}
