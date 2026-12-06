//! PostgreSQL through the synchronous `postgres` crate (its tokio runtime
//! stays internal). Values are fetched in binary format and decoded here so
//! numeric, temporal, uuid, network, array, range and composite types all
//! display without extra driver features.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::{FromSql, Kind, ToSql, Type};
use postgres::{Client, NoTls, Row};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::config::default_user;
use crate::sql::leading_words;
use crate::{
    Canceller, ColumnInfo, Connection, DbKind, Endpoint, IndexInfo, QueryResult, RowSink, SslMode, TableInfo,
    TableKind, Value, classify,
};

#[derive(Clone)]
enum Tls {
    None,
    Rustls(MakeRustlsConnect),
}

pub(crate) struct PgConn {
    client: Client,
    tls: Tls,
    flag: Arc<AtomicBool>,
    /// The user opened a transaction with BEGIN (tracked from executed statements).
    in_txn: bool,
}

fn default_socket_dir(port: u16) -> Option<&'static str> {
    ["/run/postgresql", "/var/run/postgresql", "/tmp"]
        .into_iter()
        .find(|d| Path::new(d).join(format!(".s.PGSQL.{port}")).exists())
}

impl PgConn {
    pub fn open(ep: &Endpoint, password: Option<String>) -> Result<Self> {
        let mut cfg = postgres::Config::new();
        let port = ep.port.unwrap_or(5432);
        match &ep.host {
            Some(h) => {
                for part in h.split(',') {
                    match part.rsplit_once(':') {
                        Some((host, p)) if !part.starts_with('/') && p.parse::<u16>().is_ok() => {
                            cfg.host(host);
                            cfg.port(p.parse()?);
                        }
                        _ => {
                            cfg.host(part);
                        }
                    }
                }
            }
            None => {
                cfg.host(default_socket_dir(port).unwrap_or("localhost"));
            }
        }
        if !ep.host.as_deref().is_some_and(|h| h.contains(',')) {
            cfg.port(port);
        }
        let user = ep.user.clone().unwrap_or_else(default_user);
        cfg.user(&user);
        cfg.dbname(ep.database.as_deref().unwrap_or(&user));
        if let Some(p) = &password {
            cfg.password(p);
        }
        cfg.application_name(ep.params.get("application_name").map(String::as_str).unwrap_or("ez"));
        if let Some(o) = ep.params.get("options") {
            cfg.options(o);
        }
        let timeout = ep.params.get("connect_timeout").and_then(|t| t.parse().ok()).unwrap_or(10);
        cfg.connect_timeout(Duration::from_secs(timeout));
        let mode = ep.sslmode.unwrap_or_default();
        let (client, tls) = match mode {
            SslMode::Disable => {
                cfg.ssl_mode(postgres::config::SslMode::Disable);
                (cfg.connect(NoTls)?, Tls::None)
            }
            SslMode::Prefer | SslMode::Require | SslMode::VerifyFull => {
                cfg.ssl_mode(if mode == SslMode::Prefer {
                    postgres::config::SslMode::Prefer
                } else {
                    postgres::config::SslMode::Require
                });
                let tls = MakeRustlsConnect::new(crate::tls::client_config(mode == SslMode::VerifyFull)?);
                (cfg.connect(tls.clone())?, Tls::Rustls(tls))
            }
        };
        Ok(PgConn { client, tls, flag: Arc::new(AtomicBool::new(false)), in_txn: false })
    }

    fn track_txn(&mut self, sql: &str) {
        let w = leading_words(sql, DbKind::Postgres, 2);
        match w.first().map(String::as_str) {
            Some("BEGIN" | "START") => self.in_txn = true,
            Some("COMMIT" | "END" | "ABORT") => self.in_txn = false,
            Some("ROLLBACK") if w.get(1).map(String::as_str) != Some("TO") => self.in_txn = false,
            Some("PREPARE") if w.get(1).map(String::as_str) == Some("TRANSACTION") => self.in_txn = false,
            _ => {}
        }
    }

    fn strings(&mut self, sql: &str, params: &[&(dyn ToSql + Sync)]) -> Result<Vec<String>> {
        Ok(self.client.query(sql, params)?.iter().map(|r| r.get(0)).collect())
    }
}

/// A cell decoded from the binary wire format.
struct Cell(Value);

impl<'a> FromSql<'a> for Cell {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Cell(decode(ty, raw)))
    }
    fn from_sql_null(_: &Type) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Cell(Value::Null))
    }
    fn accepts(_: &Type) -> bool {
        true
    }
}

fn row_values(row: &Row) -> Result<Vec<Value>> {
    (0..row.len()).map(|i| Ok(row.try_get::<_, Cell>(i)?.0)).collect()
}

impl Connection for PgConn {
    fn kind(&self) -> DbKind {
        DbKind::Postgres
    }

    fn canceller(&self) -> Canceller {
        let token = self.client.cancel_token();
        let tls = self.tls.clone();
        Canceller::new(self.flag.clone(), move || {
            match &tls {
                Tls::None => token.cancel_query(NoTls)?,
                Tls::Rustls(t) => token.cancel_query(t.clone())?,
            }
            Ok(())
        })
    }

    fn server_version(&mut self) -> Result<String> {
        let v: String = self.client.query_one("SHOW server_version", &[])?.get(0);
        Ok(format!("PostgreSQL {v}"))
    }

    fn schemas(&mut self) -> Result<Vec<String>> {
        self.strings(
            "SELECT nspname::text FROM pg_catalog.pg_namespace \
             WHERE nspname NOT LIKE 'pg\\_toast%' AND nspname NOT LIKE 'pg\\_temp\\_%' \
             ORDER BY nspname IN ('pg_catalog', 'information_schema'), nspname",
            &[],
        )
    }

    fn default_schema(&mut self) -> Result<Option<String>> {
        Ok(self.client.query_one("SELECT current_schema()::text", &[])?.get(0))
    }

    fn tables(&mut self, schema: &str) -> Result<Vec<TableInfo>> {
        let rows = self.client.query(
            "SELECT c.relname::text, c.relkind::text, c.reltuples::float8 \
             FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'm', 'f') ORDER BY c.relname",
            &[&schema],
        )?;
        Ok(rows
            .iter()
            .map(|r| {
                let kind: String = r.get(1);
                let est: f64 = r.get(2);
                TableInfo {
                    name: r.get(0),
                    kind: match kind.as_str() {
                        "v" => TableKind::View,
                        "m" => TableKind::MaterializedView,
                        _ => TableKind::Table,
                    },
                    row_estimate: (est >= 0.0 && kind != "v").then_some(est as u64),
                }
            })
            .collect())
    }

    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>> {
        let rows = self.client.query(
            "SELECT a.attname::text, pg_catalog.format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
                    pg_catalog.pg_get_expr(d.adbin, d.adrelid), \
                    EXISTS (SELECT 1 FROM pg_catalog.pg_index i \
                            WHERE i.indrelid = c.oid AND i.indisprimary AND a.attnum = ANY(i.indkey)) \
             FROM pg_catalog.pg_attribute a \
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped \
             ORDER BY a.attnum",
            &[&schema, &table],
        )?;
        if rows.is_empty() {
            return Err(anyhow!("relation \"{schema}.{table}\" does not exist"));
        }
        Ok(rows
            .iter()
            .map(|r| ColumnInfo {
                name: r.get(0),
                data_type: r.get(1),
                nullable: r.get(2),
                default: r.get(3),
                primary_key: r.get(4),
            })
            .collect())
    }

    fn indexes(&mut self, schema: &str, table: &str) -> Result<Vec<IndexInfo>> {
        let rows = self.client.query(
            "SELECT ic.relname::text, i.indisunique, i.indisprimary, pg_catalog.pg_get_indexdef(i.indexrelid), \
                    ARRAY(SELECT pg_catalog.pg_get_indexdef(i.indexrelid, k, true) \
                          FROM generate_series(1, i.indnatts) k ORDER BY k) \
             FROM pg_catalog.pg_index i \
             JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid \
             JOIN pg_catalog.pg_class c ON c.oid = i.indrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relname = $2 ORDER BY ic.relname",
            &[&schema, &table],
        )?;
        Ok(rows
            .iter()
            .map(|r| IndexInfo {
                name: r.get(0),
                unique: r.get(1),
                primary: r.get(2),
                definition: Some(r.get(3)),
                columns: r.get(4),
            })
            .collect())
    }

    fn query_stream(&mut self, sql: &str, batch_size: usize, sink: &mut RowSink<'_>) -> Result<QueryResult> {
        let start = Instant::now();
        let stmt = self.client.prepare(sql)?;
        let mut res = QueryResult::default();
        if stmt.columns().is_empty() {
            let n = self.client.execute(&stmt, &[])?;
            self.track_txn(sql);
            res.affected = Some(n);
            res.elapsed = start.elapsed();
            return Ok(res);
        }
        res.columns = stmt.columns().iter().map(|c| c.name().to_string()).collect();
        res.column_types = stmt.columns().iter().map(|c| c.type_().name().to_string()).collect();
        let columns = res.columns.clone();
        let batch_size = batch_size.clamp(1, i32::MAX as usize);
        let class = classify(sql, DbKind::Postgres);
        let cursorable = class.is_read_only() && matches!(class.verb.as_str(), "SELECT" | "WITH" | "VALUES" | "TABLE");
        if cursorable && !self.in_txn {
            // A portal fetched in batches: stopping early does not transfer the remaining rows.
            let mut tx = self.client.transaction()?;
            let portal = tx.bind(&stmt, &[])?;
            loop {
                let rows = tx.query_portal(&portal, batch_size as i32)?;
                let n = rows.len();
                let batch = rows.iter().map(row_values).collect::<Result<Vec<_>>>()?;
                if n > 0 && !sink(&columns, batch) {
                    res.truncated = true;
                    break;
                }
                if n < batch_size {
                    break;
                }
            }
            drop(portal);
            tx.commit()?;
        } else {
            let mut it = self.client.query_raw(&stmt, std::iter::empty::<&(dyn ToSql + Sync)>())?;
            let mut batch = Vec::new();
            while let Some(row) = it.next()? {
                batch.push(row_values(&row)?);
                if batch.len() >= batch_size && !sink(&columns, std::mem::take(&mut batch)) {
                    res.truncated = true;
                    break;
                }
            }
            if !res.truncated {
                if !batch.is_empty() && !sink(&columns, batch) {
                    res.truncated = true;
                }
                if matches!(class.verb.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE") {
                    res.affected = it.rows_affected();
                }
            }
            drop(it);
            self.track_txn(sql);
        }
        res.elapsed = start.elapsed();
        Ok(res)
    }
}

// ---- binary decoding -------------------------------------------------------

fn be_i16(b: &[u8], at: usize) -> Option<i16> {
    Some(i16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn be_i32(b: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn be_i64(b: &[u8], at: usize) -> Option<i64> {
    Some(i64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// (year, month, day) from days since 1970-01-01 (H. Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

const PG_EPOCH_DAYS: i64 = 10_957; // 2000-01-01 - 1970-01-01

fn fmt_date(days_since_2000: i64) -> String {
    let (y, m, d) = civil_from_days(days_since_2000 + PG_EPOCH_DAYS);
    if y <= 0 { format!("{:04}-{m:02}-{d:02} BC", 1 - y) } else { format!("{y:04}-{m:02}-{d:02}") }
}

fn fmt_time(micros: i64) -> String {
    let (s, us) = (micros.div_euclid(1_000_000), micros.rem_euclid(1_000_000));
    let mut out = format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60);
    if us != 0 {
        let frac = format!("{us:06}");
        out.push('.');
        out.push_str(frac.trim_end_matches('0'));
    }
    out
}

fn fmt_timestamp(micros: i64) -> String {
    match micros {
        i64::MAX => "infinity".into(),
        i64::MIN => "-infinity".into(),
        _ => {
            let day = micros.div_euclid(86_400_000_000);
            let date = fmt_date(day);
            let time = fmt_time(micros.rem_euclid(86_400_000_000));
            match date.strip_suffix(" BC") {
                Some(d) => format!("{d} {time} BC"),
                None => format!("{date} {time}"),
            }
        }
    }
}

fn fmt_offset(east_secs: i32) -> String {
    let sign = if east_secs < 0 { '-' } else { '+' };
    let a = east_secs.unsigned_abs();
    let mut s = format!("{sign}{:02}", a / 3600);
    if !a.is_multiple_of(3600) {
        s.push_str(&format!(":{:02}", (a / 60) % 60));
    }
    s
}

fn fmt_numeric(b: &[u8]) -> Option<String> {
    let ndigits = be_i16(b, 0)? as usize;
    let weight = be_i16(b, 2)? as i32;
    let sign = be_i16(b, 4)? as u16;
    let dscale = be_i16(b, 6)? as usize;
    match sign {
        0xC000 => return Some("NaN".into()),
        0xD000 => return Some("Infinity".into()),
        0xF000 => return Some("-Infinity".into()),
        _ => {}
    }
    let digits: Vec<i16> = (0..ndigits).map(|i| be_i16(b, 8 + 2 * i)).collect::<Option<_>>()?;
    let digit = |i: i32| if i >= 0 && (i as usize) < digits.len() { digits[i as usize] } else { 0 };
    let mut s = String::new();
    if sign == 0x4000 {
        s.push('-');
    }
    if weight < 0 {
        s.push('0');
    } else {
        for i in 0..=weight {
            if i == 0 {
                s.push_str(&digit(i).to_string());
            } else {
                s.push_str(&format!("{:04}", digit(i)));
            }
        }
    }
    if dscale > 0 {
        let mut frac = String::new();
        let mut i = weight + 1;
        while frac.len() < dscale {
            frac.push_str(&format!("{:04}", digit(i)));
            i += 1;
        }
        frac.truncate(dscale);
        s.push('.');
        s.push_str(&frac);
    }
    Some(s)
}

fn fmt_interval(b: &[u8]) -> Option<String> {
    let micros = be_i64(b, 0)?;
    let days = be_i32(b, 8)?;
    let months = be_i32(b, 12)?;
    let mut parts = Vec::new();
    let plural = |n: i64, unit: &str, units: &str| format!("{n} {}", if n.abs() == 1 { unit } else { units });
    let (years, mons) = (months / 12, months % 12);
    if years != 0 {
        parts.push(plural(years.into(), "year", "years"));
    }
    if mons != 0 {
        parts.push(plural(mons.into(), "mon", "mons"));
    }
    if days != 0 {
        parts.push(plural(days.into(), "day", "days"));
    }
    if micros != 0 || parts.is_empty() {
        let t = fmt_time(micros.abs());
        parts.push(if micros < 0 { format!("-{t}") } else { t });
    }
    Some(parts.join(" "))
}

fn fmt_inet(b: &[u8]) -> Option<String> {
    let (family, bits, is_cidr, nb) = (*b.first()?, *b.get(1)?, *b.get(2)?, *b.get(3)? as usize);
    let addr = b.get(4..4 + nb)?;
    let (s, max) = if family == 2 && nb == 4 {
        (std::net::Ipv4Addr::new(addr[0], addr[1], addr[2], addr[3]).to_string(), 32)
    } else if nb == 16 {
        let a: [u8; 16] = addr.try_into().ok()?;
        (std::net::Ipv6Addr::from(a).to_string(), 128)
    } else {
        return None;
    };
    Some(if is_cidr != 0 || bits != max { format!("{s}/{bits}") } else { s })
}

fn fmt_uuid(b: &[u8]) -> Option<String> {
    if b.len() != 16 {
        return None;
    }
    let h = crate::value::hex(b);
    Some(format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]))
}

fn fallback(raw: &[u8]) -> Value {
    match std::str::from_utf8(raw) {
        Ok(s) if !s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) => Value::Text(s.to_string()),
        _ => Value::Bytes(raw.to_vec()),
    }
}

/// Length-prefixed elements as used by arrays, ranges and records.
fn element(b: &[u8], at: &mut usize, ty: &Type) -> Option<Value> {
    let len = be_i32(b, *at)?;
    *at += 4;
    if len < 0 {
        return Some(Value::Null);
    }
    let raw = b.get(*at..*at + len as usize)?;
    *at += len as usize;
    Some(decode(ty, raw))
}

fn decode_array(b: &[u8], elem: &Type) -> Option<Value> {
    let ndim = be_i32(b, 0)? as usize;
    if ndim == 0 {
        return Some(Value::Json(serde_json::Value::Array(Vec::new())));
    }
    let dims: Vec<usize> =
        (0..ndim).map(|i| be_i32(b, 12 + 8 * i).map(|n| n.max(0) as usize)).collect::<Option<_>>()?;
    let mut at = 12 + 8 * ndim;
    fn build(dims: &[usize], b: &[u8], at: &mut usize, elem: &Type) -> Option<serde_json::Value> {
        let mut out = Vec::with_capacity(dims[0]);
        for _ in 0..dims[0] {
            out.push(if dims.len() == 1 { element(b, at, elem)?.to_json() } else { build(&dims[1..], b, at, elem)? });
        }
        Some(serde_json::Value::Array(out))
    }
    build(&dims, b, &mut at, elem).map(Value::Json)
}

fn decode_range(b: &[u8], elem: &Type) -> Option<String> {
    let flags = *b.first()?;
    if flags & 0x01 != 0 {
        return Some("empty".into());
    }
    let mut at = 1;
    let text = |v: Value| v.to_text().unwrap_or_default();
    let lower = if flags & 0x08 == 0 { text(element(b, &mut at, elem)?) } else { String::new() };
    let upper = if flags & 0x10 == 0 { text(element(b, &mut at, elem)?) } else { String::new() };
    let lb = if flags & 0x02 != 0 { '[' } else { '(' };
    let ub = if flags & 0x04 != 0 { ']' } else { ')' };
    Some(format!("{lb}{lower},{upper}{ub}"))
}

fn decode_record(b: &[u8], names: Option<Vec<String>>) -> Option<Value> {
    let n = be_i32(b, 0)? as usize;
    let mut at = 4;
    let mut vals = Vec::with_capacity(n);
    for _ in 0..n {
        let oid = u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?);
        at += 4;
        let ty = Type::from_oid(oid).unwrap_or(Type::UNKNOWN);
        vals.push(element(b, &mut at, &ty)?.to_json());
    }
    Some(Value::Json(match names {
        Some(names) if names.len() == vals.len() => serde_json::Value::Object(names.into_iter().zip(vals).collect()),
        _ => serde_json::Value::Array(vals),
    }))
}

pub(crate) fn decode(ty: &Type, raw: &[u8]) -> Value {
    match ty.kind() {
        Kind::Array(elem) => return decode_array(raw, elem).unwrap_or_else(|| fallback(raw)),
        Kind::Domain(base) => return decode(base, raw),
        Kind::Range(elem) => return decode_range(raw, elem).map(Value::Text).unwrap_or_else(|| fallback(raw)),
        Kind::Composite(fields) => {
            let names = fields.iter().map(|f| f.name().to_string()).collect();
            return decode_record(raw, Some(names)).unwrap_or_else(|| fallback(raw));
        }
        Kind::Enum(_) => return fallback(raw),
        _ => {}
    }
    let v = match ty.oid() {
        16 => raw.first().map(|b| Value::Bool(*b != 0)),
        20 => be_i64(raw, 0).map(Value::Int),
        21 => be_i16(raw, 0).map(|v| Value::Int(v.into())),
        23 => be_i32(raw, 0).map(|v| Value::Int(v.into())),
        // oid, regproc, xid, cid, regclass, regtype and friends: unsigned 32-bit
        24 | 26 | 28 | 29 | 2202 | 2203 | 2204 | 2205 | 2206 | 3734 | 3769 | 4089 | 4096 => {
            raw.try_into().ok().map(|b: [u8; 4]| Value::Int(u32::from_be_bytes(b).into()))
        }
        700 => raw.try_into().ok().map(|b: [u8; 4]| Value::Float(f32::from_be_bytes(b).into())),
        701 => raw.try_into().ok().map(|b: [u8; 8]| Value::Float(f64::from_be_bytes(b))),
        1700 => fmt_numeric(raw).map(Value::Text),
        17 => Some(Value::Bytes(raw.to_vec())),
        114 => serde_json::from_slice(raw).ok().map(Value::Json),
        3802 => raw.split_first().and_then(|(_, j)| serde_json::from_slice(j).ok()).map(Value::Json),
        4072 => raw.split_first().map(|(_, t)| Value::Text(String::from_utf8_lossy(t).into_owned())),
        2950 => fmt_uuid(raw).map(Value::Text),
        1082 => be_i32(raw, 0).map(|d| {
            Value::Text(match d {
                i32::MAX => "infinity".into(),
                i32::MIN => "-infinity".into(),
                d => fmt_date(d.into()),
            })
        }),
        1083 => be_i64(raw, 0).map(|t| Value::Text(fmt_time(t))),
        1266 => {
            be_i64(raw, 0).zip(be_i32(raw, 8)).map(|(t, z)| Value::Text(format!("{}{}", fmt_time(t), fmt_offset(-z))))
        }
        1114 => be_i64(raw, 0).map(|t| Value::Text(fmt_timestamp(t))),
        1184 => be_i64(raw, 0).map(|t| {
            let s = fmt_timestamp(t);
            Value::Text(if s.ends_with("infinity") { s } else { format!("{s}+00") })
        }),
        1186 => fmt_interval(raw).map(Value::Text),
        790 => be_i64(raw, 0).map(|c| {
            let sign = if c < 0 { "-" } else { "" };
            Value::Text(format!("{sign}{}.{:02}", c.unsigned_abs() / 100, c.unsigned_abs() % 100))
        }),
        869 | 650 => fmt_inet(raw).map(Value::Text),
        829 | 774 => Some(Value::Text(raw.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"))),
        1560 | 1562 => be_i32(raw, 0).map(|n| {
            let bits: String = (0..n.max(0) as usize)
                .map(|i| if raw.get(4 + i / 8).is_some_and(|b| b & (0x80 >> (i % 8)) != 0) { '1' } else { '0' })
                .collect();
            Value::Text(bits)
        }),
        3220 => be_i64(raw, 0).map(|l| Value::Text(format!("{:X}/{:X}", (l as u64) >> 32, l as u32))),
        2249 => decode_record(raw, None),
        _ => None,
    };
    v.unwrap_or_else(|| fallback(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_times() {
        assert_eq!(fmt_date(0), "2000-01-01");
        assert_eq!(fmt_date(-1), "1999-12-31");
        assert_eq!(fmt_date(9190), "2025-02-28");
        assert_eq!(fmt_timestamp(86_400_000_000 + 3_723_500_000), "2000-01-02 01:02:03.5");
        assert_eq!(fmt_timestamp(-1), "1999-12-31 23:59:59.999999");
        assert_eq!(fmt_offset(-5 * 3600 - 1800), "-05:30");
        assert_eq!(fmt_offset(3600), "+01");
    }

    #[test]
    fn numerics() {
        // 12345.678 → digits [1, 2345, 6780], weight 1, dscale 3
        let mut b = Vec::new();
        for v in [3i16, 1, 0, 3, 1, 2345, 6780] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        assert_eq!(fmt_numeric(&b).unwrap(), "12345.678");
        // -0.0012 → digits [12], weight -1, dscale 4
        let mut b = Vec::new();
        for v in [1i16, -1, 0x4000, 4, 12] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        assert_eq!(fmt_numeric(&b).unwrap(), "-0.0012");
        let zero: Vec<u8> = [0i16, 0, 0, 2].iter().flat_map(|v| v.to_be_bytes()).collect();
        assert_eq!(fmt_numeric(&zero).unwrap(), "0.00");
    }

    #[test]
    fn misc_types() {
        assert_eq!(decode(&Type::INT4, &7i32.to_be_bytes()), Value::Int(7));
        assert_eq!(decode(&Type::BOOL, &[1]), Value::Bool(true));
        assert_eq!(decode(&Type::TEXT, b"hi"), Value::Text("hi".into()));
        assert_eq!(decode(&Type::JSONB, b"\x01{\"a\":1}"), Value::Json(serde_json::json!({"a": 1})));
        assert_eq!(decode(&Type::UUID, &[0x12; 16]), Value::Text("12121212-1212-1212-1212-121212121212".into()));
        assert_eq!(decode(&Type::INET, &[2, 32, 0, 4, 10, 0, 0, 1]), Value::Text("10.0.0.1".into()));
        assert_eq!(decode(&Type::CIDR, &[2, 8, 1, 4, 10, 0, 0, 0]), Value::Text("10.0.0.0/8".into()));
        let mut iv = Vec::new();
        iv.extend_from_slice(&3_600_000_000i64.to_be_bytes());
        iv.extend_from_slice(&2i32.to_be_bytes());
        iv.extend_from_slice(&14i32.to_be_bytes());
        assert_eq!(decode(&Type::INTERVAL, &iv), Value::Text("1 year 2 mons 2 days 01:00:00".into()));
        // int4[] {1,NULL}
        let mut arr = Vec::new();
        for v in [1i32, 1, 23, 2, 1] {
            arr.extend_from_slice(&v.to_be_bytes());
        }
        arr.extend_from_slice(&4i32.to_be_bytes());
        arr.extend_from_slice(&1i32.to_be_bytes());
        arr.extend_from_slice(&(-1i32).to_be_bytes());
        assert_eq!(decode(&Type::INT4_ARRAY, &arr), Value::Json(serde_json::json!([1, null])));
    }
}
