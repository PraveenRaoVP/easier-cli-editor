//! MySQL and MariaDB through the `mysql` crate (pure Rust, rustls).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use mysql::consts::ColumnType;
use mysql::prelude::Queryable;
use mysql::{Column, Conn, Opts, OptsBuilder, SslOpts};

use crate::{
    Canceller, ColumnInfo, Connection, DbKind, Endpoint, IndexInfo, QueryResult, RowSink, SslMode, TableInfo,
    TableKind, Value, explain_sql,
};

pub(crate) struct MySqlConn {
    conn: Conn,
    opts: Opts,
    flag: Arc<AtomicBool>,
    mariadb: Option<bool>,
}

impl MySqlConn {
    pub fn open(ep: &Endpoint, password: Option<String>) -> Result<Self> {
        let mut b = OptsBuilder::new()
            .user(Some(ep.user.clone().unwrap_or_else(|| "root".into())))
            .pass(password)
            .db_name(ep.database.clone())
            .tcp_connect_timeout(Some(Duration::from_secs(10)))
            .prefer_socket(false);
        match ep.host.as_deref() {
            Some(h) if h.starts_with('/') => b = b.socket(Some(h)),
            Some(h) => b = b.ip_or_hostname(Some(h)).tcp_port(ep.port.unwrap_or(3306)),
            None => b = b.ip_or_hostname(Some("localhost")).tcp_port(ep.port.unwrap_or(3306)),
        }
        // The mysql client's default is "preferred"; this crate cannot fall back,
        // so Prefer means plain unless TLS is requested explicitly.
        match ep.sslmode.unwrap_or(SslMode::Disable) {
            SslMode::Disable | SslMode::Prefer => {}
            SslMode::Require => b = b.ssl_opts(SslOpts::default().with_danger_accept_invalid_certs(true)),
            SslMode::VerifyFull => b = b.ssl_opts(SslOpts::default()),
        }
        let opts = Opts::from(b);
        let conn = Conn::new(opts.clone())?;
        Ok(MySqlConn { conn, opts, flag: Arc::new(AtomicBool::new(false)), mariadb: None })
    }

    fn is_mariadb(&mut self) -> bool {
        if self.mariadb.is_none() {
            let v = self.server_version().unwrap_or_default();
            self.mariadb = Some(v.to_ascii_lowercase().contains("mariadb"));
        }
        self.mariadb.unwrap_or(false)
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn type_name(c: &Column) -> String {
    let t = format!("{:?}", c.column_type());
    t.trim_start_matches("MYSQL_TYPE_").to_ascii_lowercase()
}

pub(crate) fn convert(v: mysql::Value, col: &Column) -> Value {
    use ColumnType::*;
    match v {
        mysql::Value::NULL => Value::Null,
        mysql::Value::Int(i) => Value::Int(i),
        mysql::Value::UInt(u) => i64::try_from(u).map(Value::Int).unwrap_or_else(|_| Value::Text(u.to_string())),
        mysql::Value::Float(f) => Value::Float(f.into()),
        mysql::Value::Double(f) => Value::Float(f),
        mysql::Value::Date(y, m, d, h, mi, s, us) => {
            let mut t = format!("{y:04}-{m:02}-{d:02}");
            if col.column_type() != MYSQL_TYPE_DATE {
                t.push_str(&format!(" {h:02}:{mi:02}:{s:02}"));
                if us != 0 {
                    t.push_str(&format!(".{us:06}"));
                }
            }
            Value::Text(t)
        }
        mysql::Value::Time(neg, d, h, m, s, us) => {
            let mut t = format!("{}{:02}:{m:02}:{s:02}", if neg { "-" } else { "" }, d * 24 + u32::from(h));
            if us != 0 {
                t.push_str(&format!(".{us:06}"));
            }
            Value::Text(t)
        }
        mysql::Value::Bytes(b) => match col.column_type() {
            MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONGLONG
            | MYSQL_TYPE_YEAR => {
                let s = text(&b);
                s.parse::<i64>().map(Value::Int).unwrap_or(Value::Text(s))
            }
            MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => {
                let s = text(&b);
                s.parse().map(Value::Float).unwrap_or(Value::Text(s))
            }
            MYSQL_TYPE_JSON => serde_json::from_slice(&b).map(Value::Json).unwrap_or_else(|_| Value::Text(text(&b))),
            MYSQL_TYPE_BIT if b.len() <= 8 => Value::Int(b.iter().fold(0i64, |acc, x| (acc << 8) | i64::from(*x))),
            MYSQL_TYPE_TINY_BLOB
            | MYSQL_TYPE_MEDIUM_BLOB
            | MYSQL_TYPE_LONG_BLOB
            | MYSQL_TYPE_BLOB
            | MYSQL_TYPE_VAR_STRING
            | MYSQL_TYPE_STRING
            | MYSQL_TYPE_VARCHAR
            | MYSQL_TYPE_GEOMETRY
            | MYSQL_TYPE_BIT
            | MYSQL_TYPE_VECTOR
                if col.character_set() == 63 =>
            {
                Value::Bytes(b)
            }
            _ => match String::from_utf8(b) {
                Ok(s) => Value::Text(s),
                Err(e) => Value::Bytes(e.into_bytes()),
            },
        },
    }
}

impl Connection for MySqlConn {
    fn kind(&self) -> DbKind {
        DbKind::MySql
    }

    fn canceller(&self) -> Canceller {
        let opts = self.opts.clone();
        let id = self.conn.connection_id();
        Canceller::new(self.flag.clone(), move || {
            let mut c = Conn::new(opts.clone())?;
            c.query_drop(format!("KILL QUERY {id}"))?;
            Ok(())
        })
    }

    fn server_version(&mut self) -> Result<String> {
        let v: Option<String> = self.conn.query_first("SELECT VERSION()")?;
        Ok(v.unwrap_or_default())
    }

    fn schemas(&mut self) -> Result<Vec<String>> {
        Ok(self.conn.query("SELECT schema_name FROM information_schema.schemata ORDER BY schema_name")?)
    }

    fn default_schema(&mut self) -> Result<Option<String>> {
        Ok(self.conn.query_first::<Option<String>, _>("SELECT DATABASE()")?.flatten())
    }

    fn tables(&mut self, schema: &str) -> Result<Vec<TableInfo>> {
        let rows: Vec<(String, String, Option<u64>)> = self.conn.exec(
            "SELECT table_name, table_type, table_rows FROM information_schema.tables \
             WHERE table_schema = ? ORDER BY table_name",
            (schema,),
        )?;
        Ok(rows
            .into_iter()
            .map(|(name, ty, rows)| {
                let view = ty.contains("VIEW");
                TableInfo {
                    name,
                    kind: if view { TableKind::View } else { TableKind::Table },
                    row_estimate: if view { None } else { rows },
                }
            })
            .collect())
    }

    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>> {
        let rows: Vec<(String, String, String, Option<String>, String)> = self.conn.exec(
            "SELECT column_name, column_type, is_nullable, column_default, column_key \
             FROM information_schema.columns WHERE table_schema = ? AND table_name = ? \
             ORDER BY ordinal_position",
            (schema, table),
        )?;
        if rows.is_empty() {
            bail!("Table '{schema}.{table}' doesn't exist");
        }
        Ok(rows
            .into_iter()
            .map(|(name, data_type, nullable, default, key)| ColumnInfo {
                name,
                data_type,
                nullable: nullable == "YES",
                default,
                primary_key: key == "PRI",
            })
            .collect())
    }

    fn indexes(&mut self, schema: &str, table: &str) -> Result<Vec<IndexInfo>> {
        let rows: Vec<(String, i64, Option<String>)> = self.conn.exec(
            "SELECT index_name, non_unique, column_name FROM information_schema.statistics \
             WHERE table_schema = ? AND table_name = ? ORDER BY index_name, seq_in_index",
            (schema, table),
        )?;
        let mut out: Vec<IndexInfo> = Vec::new();
        for (name, non_unique, column) in rows {
            let column = column.unwrap_or_else(|| "<expr>".into());
            match out.last_mut() {
                Some(last) if last.name == name => last.columns.push(column),
                _ => out.push(IndexInfo {
                    primary: name == "PRIMARY",
                    name,
                    columns: vec![column],
                    unique: non_unique == 0,
                    definition: None,
                }),
            }
        }
        Ok(out)
    }

    fn query_stream(&mut self, sql: &str, batch_size: usize, sink: &mut RowSink<'_>) -> Result<QueryResult> {
        let start = Instant::now();
        let mut res = QueryResult::default();
        let mut qr = self.conn.query_iter(sql)?;
        if let Some(mut set) = qr.iter() {
            let cols: Vec<Column> = set.columns().as_ref().to_vec();
            if cols.is_empty() {
                res.affected = Some(set.affected_rows());
            } else {
                res.columns = cols.iter().map(|c| c.name_str().into_owned()).collect();
                res.column_types = cols.iter().map(type_name).collect();
                let mut batch = Vec::new();
                for row in set.by_ref() {
                    let row = row?;
                    batch.push(row.unwrap().into_iter().zip(&cols).map(|(v, c)| convert(v, c)).collect());
                    if batch.len() >= batch_size.max(1) && !sink(&res.columns, std::mem::take(&mut batch)) {
                        res.truncated = true;
                        break;
                    }
                }
                if !res.truncated && !batch.is_empty() && !sink(&res.columns, batch) {
                    res.truncated = true;
                }
            }
        }
        drop(qr);
        res.elapsed = start.elapsed();
        Ok(res)
    }

    fn explain(&mut self, sql: &str, analyze: bool) -> Result<QueryResult> {
        let q = if analyze && self.is_mariadb() {
            let s = sql.trim();
            format!("ANALYZE {}", s.strip_suffix(';').unwrap_or(s))
        } else {
            explain_sql(DbKind::MySql, sql, analyze)
        };
        self.query(&q, 10_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opts_and_unreachable_server() {
        // Port 1 on localhost is never a MySQL server: connect must fail cleanly.
        let ep = crate::parse_url("mysql://root@127.0.0.1:1/x").unwrap();
        assert!(MySqlConn::open(&ep, None).is_err());
    }
}
