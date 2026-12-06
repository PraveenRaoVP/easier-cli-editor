//! MongoDB through the `mongosh` CLI, so no async driver (or tokio) is
//! linked in. Each call starts `mongosh --nodb`, connects with the URI from
//! the `EZ_MONGO_URI` environment variable (keeping passwords out of the
//! process list), runs a small script and prints one marked EJSON line.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value as Json;

use crate::config::percent_encode;
use crate::dialect::js_string;
use crate::{
    Canceller, ColumnInfo, Connection, DbKind, Endpoint, IndexInfo, QueryResult, RowSink, TableInfo, TableKind, Value,
};

/// Error text when the `mongosh` binary is not on PATH.
pub const MONGOSH_MISSING: &str =
    "mongosh not found: install the MongoDB Shell (https://www.mongodb.com/try/download/shell) and put it on PATH";

const MARKER: &str = "__EZ_JSON__ ";

pub(crate) struct MongoConn {
    uri: String,
    default_db: String,
    child: Arc<Mutex<Option<Child>>>,
    flag: Arc<AtomicBool>,
}

/// The connection URI with the password filled in.
pub(crate) fn build_uri(ep: &Endpoint, password: Option<&str>) -> String {
    let pw = password.or(ep.password.as_deref());
    let userinfo = |user: &str| match pw {
        Some(p) => format!("{}:{}@", percent_encode(user), percent_encode(p)),
        None => format!("{}@", percent_encode(user)),
    };
    if let Some(url) = &ep.url {
        let Some(i) = url.find("://") else { return url.clone() };
        let (scheme, rest) = (&url[..i + 3], &url[i + 3..]);
        let auth_end = rest.find(['/', '?']).unwrap_or(rest.len());
        let hosts = match rest[..auth_end].rfind('@') {
            Some(at) => &rest[at + 1..auth_end],
            None => &rest[..auth_end],
        };
        let user = ep.user.as_deref().map(userinfo).unwrap_or_default();
        return format!("{scheme}{user}{hosts}{}", &rest[auth_end..]);
    }
    let mut s = String::from("mongodb://");
    if let Some(u) = &ep.user {
        s.push_str(&userinfo(u));
    }
    s.push_str(ep.host.as_deref().unwrap_or("localhost"));
    if let Some(p) = ep.port {
        s.push_str(&format!(":{p}"));
    }
    s.push('/');
    if let Some(d) = &ep.database {
        s.push_str(&percent_encode(d));
    }
    s
}

/// Wrap a script body (which assigns `__ezResult`) into a full mongosh script.
pub(crate) fn build_script(body: &str) -> String {
    format!(
        "const __ezOut = (v) => print({marker} + EJSON.stringify(v, null, 0, {{ relaxed: true }}));\n\
         try {{\n  db = connect(process.env.EZ_MONGO_URI);\n  let __ezResult = null;\n{body}\n  \
         __ezOut({{ ok: 1, result: __ezResult === undefined ? null : __ezResult }});\n\
         }} catch (e) {{ __ezOut({{ ok: 0, error: String((e && e.message) || e) }}); }}\n",
        marker = js_string(MARKER)
    )
}

/// Split JS into (statements before the last one, last expression), at top-level `;`.
pub(crate) fn split_last_expr(js: &str) -> (&str, &str) {
    let js = js.trim();
    let js = js.strip_suffix(';').unwrap_or(js).trim_end();
    let b = js.as_bytes();
    let (mut i, mut depth, mut last) = (0usize, 0i32, None);
    while i < b.len() {
        match b[i] {
            q @ (b'"' | b'\'' | b'`') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b';' if depth == 0 => last = Some(i),
            _ => {}
        }
        i += 1;
    }
    match last {
        Some(p) => (&js[..=p], js[p + 1..].trim()),
        None => ("", js),
    }
}

/// Script body for a user query: run it and collect up to `limit + 1` documents from cursors.
pub(crate) fn query_body(js: &str, limit: usize) -> String {
    let (prefix, last) = split_last_expr(js);
    format!(
        "  {prefix}\n  let __ezR = ({last});\n  \
         if (__ezR && typeof __ezR.hasNext === 'function') {{\n    const a = [];\n    \
         while (a.length <= {limit} && __ezR.hasNext()) a.push(__ezR.next());\n    \
         if (typeof __ezR.close === 'function') __ezR.close();\n    \
         __ezR = {{ __ezCursor: a, __ezKeys: a.map(d => (d && typeof d === 'object') ? Object.keys(d) : []) }};\n  }}\n  \
         __ezResult = __ezR;"
    )
}

/// Find the marked line in mongosh's output and return its `result`.
pub(crate) fn parse_output(stdout: &str, stderr: &str) -> Result<Json> {
    let Some(line) = stdout.lines().rev().find_map(|l| l.strip_prefix(MARKER)) else {
        let msg = stderr.trim();
        let msg = if msg.is_empty() { stdout.trim() } else { msg };
        bail!("mongosh: {}", if msg.is_empty() { "no output" } else { msg });
    };
    let v: Json = serde_json::from_str(line).context("mongosh printed invalid JSON")?;
    if v.get("ok").and_then(Json::as_i64) == Some(1) {
        Ok(v.get("result").cloned().unwrap_or(Json::Null))
    } else {
        bail!("{}", v.get("error").and_then(Json::as_str).unwrap_or("mongosh error"))
    }
}

/// Convert relaxed Extended JSON to a cell value.
fn cell(v: &Json) -> Value {
    match v {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => n.as_i64().map(Value::Int).unwrap_or_else(|| Value::Float(n.as_f64().unwrap_or(f64::NAN))),
        Json::String(s) => Value::Text(s.clone()),
        Json::Object(o) if o.len() == 1 => {
            let (k, inner) = o.iter().next().expect("one entry");
            match (k.as_str(), inner) {
                ("$oid", Json::String(s)) | ("$numberDecimal", Json::String(s)) | ("$symbol", Json::String(s)) => {
                    Value::Text(s.clone())
                }
                ("$date", Json::String(s)) => Value::Text(s.clone()),
                ("$date", Json::Object(d)) => {
                    Value::Text(d.get("$numberLong").and_then(Json::as_str).unwrap_or_default().to_string())
                }
                ("$numberLong", Json::String(s)) => s.parse().map(Value::Int).unwrap_or(Value::Text(s.clone())),
                _ => Value::Json(v.clone()),
            }
        }
        _ => Value::Json(v.clone()),
    }
}

fn type_of(v: &Json) -> &'static str {
    match v {
        Json::Null => "null",
        Json::Bool(_) => "bool",
        Json::Number(n) if n.is_i64() => "int",
        Json::Number(_) => "double",
        Json::String(_) => "string",
        Json::Array(_) => "array",
        Json::Object(o) => match o.keys().next().map(String::as_str) {
            Some("$oid") if o.len() == 1 => "objectId",
            Some("$date") if o.len() == 1 => "date",
            Some("$numberDecimal") if o.len() == 1 => "decimal",
            Some("$numberLong") if o.len() == 1 => "long",
            Some("$binary") => "binData",
            Some("$timestamp") => "timestamp",
            _ => "object",
        },
    }
}

/// Union of top-level keys as columns (`_id` first, then in the order the
/// keys were seen; JSON objects do not keep key order, so without
/// `key_order` the remaining keys are alphabetical). Nested documents and
/// arrays become JSON cells; missing keys are NULL.
pub fn documents_to_result(docs: &[Json], key_order: Option<&[Json]>, limit: usize) -> QueryResult {
    let mut columns: Vec<String> = Vec::new();
    let mut scalar = false;
    for (i, d) in docs.iter().take(limit).enumerate() {
        match d {
            Json::Object(o) => {
                let hinted = key_order.and_then(|k| k.get(i)).and_then(Json::as_array);
                let keys: Vec<&str> = match hinted {
                    Some(h) => h.iter().filter_map(Json::as_str).chain(o.keys().map(String::as_str)).collect(),
                    None => o.keys().map(String::as_str).collect(),
                };
                for k in keys {
                    if !columns.iter().any(|c| c == k) {
                        columns.push(k.to_string());
                    }
                }
            }
            _ => scalar = true,
        }
    }
    if let Some(i) = columns.iter().position(|c| c == "_id") {
        let id = columns.remove(i);
        columns.insert(0, id);
    }
    if scalar {
        columns.insert(0, "value".into());
    }
    let rows = docs
        .iter()
        .take(limit)
        .map(|d| match d {
            Json::Object(o) => columns.iter().map(|c| o.get(c).map(cell).unwrap_or(Value::Null)).collect(),
            other => {
                let mut row = vec![cell(other)];
                row.resize(columns.len(), Value::Null);
                row
            }
        })
        .collect();
    QueryResult {
        column_types: vec![String::new(); columns.len()],
        columns,
        rows,
        truncated: docs.len() > limit,
        ..Default::default()
    }
}

/// Turn a script result into a grid.
pub(crate) fn result_to_grid(v: &Json, limit: usize) -> QueryResult {
    match v {
        Json::Object(o) if o.contains_key("__ezCursor") => match o.get("__ezCursor") {
            Some(Json::Array(docs)) => {
                documents_to_result(docs, o.get("__ezKeys").and_then(Json::as_array).map(Vec::as_slice), limit)
            }
            _ => QueryResult::default(),
        },
        Json::Array(items) => documents_to_result(items, None, limit),
        Json::Object(o) => {
            let mut r = documents_to_result(std::slice::from_ref(v), None, limit);
            let count = |k: &str| o.get(k).and_then(Json::as_u64);
            r.affected = count("modifiedCount")
                .or_else(|| count("deletedCount"))
                .or_else(|| count("insertedCount"))
                .or_else(|| count("upsertedCount"))
                .or_else(|| o.contains_key("insertedId").then_some(1));
            r
        }
        Json::Null => QueryResult::default(),
        scalar => QueryResult {
            columns: vec!["result".into()],
            column_types: vec![String::new()],
            rows: vec![vec![cell(scalar)]],
            ..Default::default()
        },
    }
}

impl MongoConn {
    pub fn open(ep: &Endpoint, password: Option<String>) -> Result<Self> {
        let conn = MongoConn {
            uri: build_uri(ep, password.as_deref()),
            default_db: ep.database.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| "test".into()),
            child: Arc::new(Mutex::new(None)),
            flag: Arc::new(AtomicBool::new(false)),
        };
        conn.run("  __ezResult = db.getName();")?;
        Ok(conn)
    }

    fn run(&self, body: &str) -> Result<Json> {
        let mut child = Command::new("mongosh")
            .args(["--nodb", "--quiet", "--norc", "--eval"])
            .arg(build_script(body))
            .env("EZ_MONGO_URI", &self.uri)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { anyhow!(MONGOSH_MISSING) } else { e.into() })?;
        let mut stdout = child.stdout.take().ok_or_else(|| anyhow!("mongosh: no stdout"))?;
        let mut stderr = child.stderr.take().ok_or_else(|| anyhow!("mongosh: no stderr"))?;
        *self.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
        let err_reader = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });
        let mut out = String::new();
        let read = stdout.read_to_string(&mut out);
        let err = err_reader.join().unwrap_or_default();
        let child = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut c) = child {
            let _ = c.wait();
        }
        read?;
        parse_output(&out, &err)
    }

    fn db(&self, schema: &str) -> String {
        format!("db.getSiblingDB({})", js_string(schema))
    }
}

impl Connection for MongoConn {
    fn kind(&self) -> DbKind {
        DbKind::Mongo
    }

    fn canceller(&self) -> Canceller {
        let child = self.child.clone();
        Canceller::new(self.flag.clone(), move || {
            if let Some(c) = child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                c.kill()?;
            }
            Ok(())
        })
    }

    fn server_version(&mut self) -> Result<String> {
        let v = self.run("  __ezResult = db.version();")?;
        Ok(format!("MongoDB {}", v.as_str().unwrap_or("?")))
    }

    fn schemas(&mut self) -> Result<Vec<String>> {
        let v = self
            .run("  __ezResult = db.adminCommand({ listDatabases: 1, nameOnly: true }).databases.map(d => d.name);")?;
        Ok(v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default())
    }

    fn default_schema(&mut self) -> Result<Option<String>> {
        Ok(Some(self.default_db.clone()))
    }

    fn tables(&mut self, schema: &str) -> Result<Vec<TableInfo>> {
        let body = format!(
            "  const d = {};\n  __ezResult = d.getCollectionInfos({{}}, {{ nameOnly: false }}).map(c => ({{ name: c.name, \
             type: c.type, count: c.type === 'collection' ? d.getCollection(c.name).estimatedDocumentCount() : null }}));",
            self.db(schema)
        );
        let v = self.run(&body)?;
        let mut out: Vec<TableInfo> = v
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|c| TableInfo {
                        name: c.get("name").and_then(Json::as_str).unwrap_or_default().to_string(),
                        kind: if c.get("type").and_then(Json::as_str) == Some("view") {
                            TableKind::View
                        } else {
                            TableKind::Collection
                        },
                        row_estimate: c.get("count").and_then(|n| match cell(n) {
                            Value::Int(i) => u64::try_from(i).ok(),
                            _ => None,
                        }),
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>> {
        let body = format!(
            "  __ezResult = {}.getCollection({}).aggregate([{{ $sample: {{ size: 100 }} }}]).toArray();",
            self.db(schema),
            js_string(table)
        );
        let v = self.run(&body)?;
        Ok(infer_columns(v.as_array().map(Vec::as_slice).unwrap_or_default()))
    }

    fn indexes(&mut self, schema: &str, table: &str) -> Result<Vec<IndexInfo>> {
        let body = format!("  __ezResult = {}.getCollection({}).getIndexes();", self.db(schema), js_string(table));
        let v = self.run(&body)?;
        Ok(parse_indexes(&v))
    }

    fn query_stream(&mut self, sql: &str, batch_size: usize, sink: &mut RowSink<'_>) -> Result<QueryResult> {
        let start = Instant::now();
        let limit = batch_size.saturating_sub(1).max(1);
        let v = self.run(&query_body(sql, limit))?;
        let mut grid = result_to_grid(&v, usize::MAX);
        let rows = std::mem::take(&mut grid.rows);
        if !rows.is_empty() && !sink(&grid.columns, rows) {
            grid.truncated = true;
        }
        grid.elapsed = start.elapsed();
        Ok(grid)
    }

    fn query(&mut self, sql: &str, limit: usize) -> Result<QueryResult> {
        let start = Instant::now();
        let v = self.run(&query_body(sql, limit))?;
        let mut r = result_to_grid(&v, limit);
        r.elapsed = start.elapsed();
        Ok(r)
    }
}

pub(crate) fn infer_columns(docs: &[Json]) -> Vec<ColumnInfo> {
    let mut cols: Vec<(String, Vec<&'static str>, usize)> = Vec::new();
    for d in docs {
        if let Json::Object(o) = d {
            for (k, v) in o {
                let t = type_of(v);
                match cols.iter_mut().find(|c| &c.0 == k) {
                    Some(c) => {
                        if !c.1.contains(&t) {
                            c.1.push(t);
                        }
                        c.2 += 1;
                    }
                    None => cols.push((k.clone(), vec![t], 1)),
                }
            }
        }
    }
    if let Some(i) = cols.iter().position(|c| c.0 == "_id") {
        let id = cols.remove(i);
        cols.insert(0, id);
    }
    cols.into_iter()
        .map(|(name, types, seen)| ColumnInfo {
            primary_key: name == "_id",
            nullable: seen < docs.len() || types.contains(&"null"),
            data_type: types.into_iter().filter(|t| *t != "null").collect::<Vec<_>>().join("|"),
            default: None,
            name,
        })
        .collect()
}

pub(crate) fn parse_indexes(v: &Json) -> Vec<IndexInfo> {
    let Some(list) = v.as_array() else { return Vec::new() };
    list.iter()
        .map(|ix| {
            let name = ix.get("name").and_then(Json::as_str).unwrap_or_default().to_string();
            let columns = ix
                .get("key")
                .and_then(Json::as_object)
                .map(|k| {
                    k.iter()
                        .map(|(f, dir)| match dir {
                            Json::String(s) => format!("{f} ({s})"),
                            d if d.as_f64().is_some_and(|x| x < 0.0) => format!("{f} desc"),
                            _ => f.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let primary = name == "_id_";
            IndexInfo {
                unique: primary || ix.get("unique").and_then(Json::as_bool).unwrap_or(false),
                primary,
                definition: Some(ix.to_string()),
                columns,
                name,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn uri_building() {
        let ep = crate::parse_url("mongodb://app@h1:27017,h2/appdb?replicaSet=rs0").unwrap();
        assert_eq!(build_uri(&ep, Some("p@ss")), "mongodb://app:p%40ss@h1:27017,h2/appdb?replicaSet=rs0");
        assert_eq!(build_uri(&ep, None), "mongodb://app@h1:27017,h2/appdb?replicaSet=rs0");
        let ep = crate::parse_url("mongodb+srv://u:old@cluster.x.net/").unwrap();
        assert_eq!(build_uri(&ep, Some("new")), "mongodb+srv://u:new@cluster.x.net/");
        let ep =
            Endpoint { host: Some("db".into()), port: Some(27018), database: Some("x".into()), ..Default::default() };
        assert_eq!(build_uri(&ep, None), "mongodb://db:27018/x");
    }

    #[test]
    fn script_building() {
        assert_eq!(split_last_expr("db.a.find();"), ("", "db.a.find()"));
        assert_eq!(split_last_expr("const x = 'a;b'; db.a.find({s: x})"), ("const x = 'a;b';", "db.a.find({s: x})"));
        assert_eq!(split_last_expr("db.a.find({$where: function() { return 1; }})").0, "");
        let body = query_body("db.users.find({age: {$gt: 3}})", 50);
        assert!(body.contains("let __ezR = (db.users.find({age: {$gt: 3}}));"));
        assert!(body.contains("a.length <= 50"));
        let s = build_script(&body);
        assert!(s.contains("connect(process.env.EZ_MONGO_URI)"));
        assert!(s.contains("EJSON.stringify"));
        assert!(s.contains(&body));
    }

    #[test]
    fn output_parsing() {
        let out = "some banner\n__EZ_JSON__ {\"ok\":1,\"result\":[1,2]}\n";
        assert_eq!(parse_output(out, "").unwrap(), json!([1, 2]));
        let err = parse_output("__EZ_JSON__ {\"ok\":0,\"error\":\"bad auth\"}", "").unwrap_err();
        assert_eq!(err.to_string(), "bad auth");
        let err = parse_output("", "MongoServerSelectionError: connect ECONNREFUSED").unwrap_err();
        assert!(err.to_string().contains("ECONNREFUSED"));
    }

    #[test]
    fn documents_become_a_grid() {
        let docs = vec![
            json!({"name": "ann", "_id": {"$oid": "65a1"}, "age": 31, "tags": ["a"]}),
            json!({"_id": {"$oid": "65a2"}, "name": "bob", "addr": {"city": "x"}, "born": {"$date": "2000-01-01T00:00:00Z"}}),
            json!({"_id": {"$oid": "65a3"}, "big": {"$numberLong": "9007199254740993"}, "score": 1.5}),
        ];
        let keys = json!([["name", "_id", "age", "tags"], ["_id", "name", "addr", "born"]]);
        let r = documents_to_result(&docs, keys.as_array().map(Vec::as_slice), 2);
        assert_eq!(r.columns, vec!["_id", "name", "age", "tags", "addr", "born"]);
        let unordered = documents_to_result(&docs, None, 2);
        assert_eq!(unordered.columns, vec!["_id", "age", "name", "tags", "addr", "born"]);
        assert!(r.truncated);
        assert_eq!(r.rows.len(), 2);
        assert_eq!(r.rows[0][0], Value::Text("65a1".into()));
        assert_eq!(r.rows[0][2], Value::Int(31));
        assert_eq!(r.rows[0][3], Value::Json(json!(["a"])));
        assert_eq!(r.rows[1][2], Value::Null);
        assert_eq!(r.rows[1][4], Value::Json(json!({"city": "x"})));
        assert_eq!(r.rows[1][5], Value::Text("2000-01-01T00:00:00Z".into()));
        let all = documents_to_result(&docs, None, 10);
        assert_eq!(all.rows[2][all.columns.iter().position(|c| c == "big").unwrap()], Value::Int(9007199254740993));

        let r = result_to_grid(&json!({"__ezCursor": docs}), 10);
        assert_eq!(r.rows.len(), 3);
        let r = result_to_grid(&json!({"acknowledged": true, "deletedCount": 4}), 10);
        assert_eq!(r.affected, Some(4));
        let r = result_to_grid(&json!(42), 10);
        assert_eq!((r.columns[0].as_str(), &r.rows[0][0]), ("result", &Value::Int(42)));
        let r = result_to_grid(&json!(["x", "y"]), 10);
        assert_eq!(r.columns, vec!["value"]);
    }

    #[test]
    fn column_inference_and_indexes() {
        let docs = vec![json!({"_id": {"$oid": "1"}, "a": 1, "b": "x"}), json!({"_id": {"$oid": "2"}, "a": 2.5})];
        let cols = infer_columns(&docs);
        assert_eq!(cols[0].name, "_id");
        assert!(cols[0].primary_key && !cols[0].nullable);
        assert_eq!(cols[0].data_type, "objectId");
        assert_eq!(cols[1].data_type, "int|double");
        assert!(cols[2].nullable);
        let ix = parse_indexes(&json!([
            {"v": 2, "key": {"_id": 1}, "name": "_id_"},
            {"v": 2, "key": {"email": 1, "ts": -1}, "name": "email_1_ts_-1", "unique": true},
            {"v": 2, "key": {"body": "text"}, "name": "body_text"}
        ]));
        assert!(ix[0].primary && ix[0].unique);
        assert_eq!(ix[1].columns, vec!["email", "ts desc"]);
        assert!(ix[1].unique);
        assert_eq!(ix[2].columns, vec!["body (text)"]);
    }

    #[test]
    fn missing_mongosh_is_reported() {
        if Command::new("mongosh").arg("--version").output().is_ok() {
            return; // installed: nothing to check here
        }
        let ep = crate::parse_url("mongodb://localhost/x").unwrap();
        let err = MongoConn::open(&ep, None).err().expect("must fail without mongosh");
        assert_eq!(err.to_string(), MONGOSH_MISSING);
    }
}
