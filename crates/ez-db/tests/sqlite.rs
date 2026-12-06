//! End-to-end tests against a temporary SQLite file.

use ez_db::{
    ColumnInfo, ConnectionConfig, DbKind, ExportFormat, OrderBy, StatementClass, TableKind, Value, classify, connect,
    export,
};

const SCHEMA: &str = r#"
CREATE TABLE users (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    email TEXT UNIQUE,
    score REAL DEFAULT 0,
    avatar BLOB
);
CREATE INDEX users_name ON users(name, score);
CREATE VIEW top AS SELECT name FROM users WHERE score > 5;
-- a trigger with semicolons inside its body
CREATE TRIGGER users_log AFTER INSERT ON users BEGIN
    UPDATE users SET score = score + 0 WHERE id = NEW.id;
END;
"#;

fn setup() -> (tempfile::TempDir, ConnectionConfig) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.db");
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let cfg = ConnectionConfig::from_url("t", &url).unwrap();
    let mut conn = connect(&cfg, None).unwrap();
    let results = conn.run_script(SCHEMA, 100, true);
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(results.iter().all(|r| r.result.is_ok()), "{results:?}");
    let mut script = String::new();
    for i in 1..=25 {
        script.push_str(&format!(
            "INSERT INTO users (name, email, score, avatar) VALUES ('user{i:02}', 'u{i}@x.org', {}, X'00ff');\n",
            i as f64 / 2.0
        ));
    }
    let res = conn.run_script(&script, 10, true);
    assert_eq!(res.len(), 25);
    assert_eq!(res[0].result.as_ref().unwrap().affected, Some(1));
    (dir, cfg)
}

#[test]
fn introspection() {
    let (_dir, cfg) = setup();
    let mut conn = connect(&cfg, None).unwrap();
    assert_eq!(conn.kind(), DbKind::Sqlite);
    assert!(conn.server_version().unwrap().starts_with("SQLite 3."));
    assert_eq!(conn.schemas().unwrap(), vec!["main"]);
    assert_eq!(conn.default_schema().unwrap().as_deref(), Some("main"));

    let tables = conn.tables("main").unwrap();
    let names: Vec<_> = tables.iter().map(|t| (t.name.as_str(), t.kind)).collect();
    assert_eq!(names, vec![("top", TableKind::View), ("users", TableKind::Table)]);

    let cols = conn.columns("main", "users").unwrap();
    assert_eq!(cols.len(), 5);
    assert_eq!(
        cols[0],
        ColumnInfo { name: "id".into(), data_type: "INTEGER".into(), nullable: true, default: None, primary_key: true }
    );
    assert!(!cols[1].nullable);
    assert_eq!(cols[3].default.as_deref(), Some("0"));
    assert!(conn.columns("main", "nope").is_err());

    let idx = conn.indexes("main", "users").unwrap();
    let by_name = |n: &str| idx.iter().find(|i| i.name == n).unwrap();
    assert_eq!(by_name("users_name").columns, vec!["name", "score"]);
    assert!(!by_name("users_name").unique);
    assert!(by_name("users_name").definition.as_deref().unwrap().contains("CREATE INDEX"));
    let auto = idx.iter().find(|i| i.name.starts_with("sqlite_autoindex")).unwrap();
    assert!(auto.unique);
    assert_eq!(auto.columns, vec!["email"]);

    // attached databases show up as schemas
    conn.query("ATTACH DATABASE ':memory:' AS scratch", 0).unwrap();
    assert_eq!(conn.schemas().unwrap(), vec!["main", "scratch"]);
}

#[test]
fn queries_limits_and_values() {
    let (_dir, cfg) = setup();
    let mut conn = connect(&cfg, None).unwrap();
    let r = conn.query("SELECT id, name, score, avatar, NULL AS n FROM users ORDER BY id", 10).unwrap();
    assert_eq!(r.columns, vec!["id", "name", "score", "avatar", "n"]);
    assert_eq!(r.column_types[0], "INTEGER");
    assert_eq!(r.rows.len(), 10);
    assert!(r.truncated);
    assert_eq!(
        r.rows[0],
        vec![Value::Int(1), Value::Text("user01".into()), Value::Float(0.5), Value::Bytes(vec![0, 255]), Value::Null]
    );
    assert_eq!(r.rows[0][3].display(), "0x00ff");

    let all = conn.query("SELECT * FROM users", 1000).unwrap();
    assert_eq!(all.rows.len(), 25);
    assert!(!all.truncated);

    let upd = conn.query("UPDATE users SET score = score + 1 WHERE id <= 3", 10).unwrap();
    assert_eq!(upd.affected, Some(3));
    assert!(upd.columns.is_empty());

    // streaming stops when the sink says so
    let mut seen = 0;
    let mut sink = |_: &[String], batch: Vec<Vec<Value>>| {
        seen += batch.len();
        seen < 8
    };
    let res = conn.query_stream("SELECT * FROM users", 4, &mut sink).unwrap();
    assert_eq!(seen, 8);
    assert!(res.truncated);

    assert_eq!(conn.count("main", "users").unwrap(), 25);
    let plan = conn.explain("SELECT * FROM users WHERE name = 'x'", false).unwrap();
    assert!(plan.rows.iter().any(|r| r.iter().any(|v| v.display().contains("users_name"))), "{plan:?}");
    let err = conn.query("SELEC 1", 10).unwrap_err();
    assert!(ez_db::error_text(&err).contains("syntax error"));
}

#[test]
fn preview_paging() {
    let (_dir, cfg) = setup();
    let mut conn = connect(&cfg, None).unwrap();
    let p1 = conn.preview("main", "users", 10, 0, &[OrderBy::desc("id")]).unwrap();
    assert_eq!(p1.rows.len(), 10);
    assert_eq!(p1.rows[0][0], Value::Int(25));
    let p3 = conn.preview("main", "users", 10, 20, &[OrderBy::desc("id")]).unwrap();
    assert_eq!(p3.rows.len(), 5);
    assert_eq!(p3.rows[4][0], Value::Int(1));
    let v = conn.preview("main", "top", 100, 0, &[OrderBy::asc("name")]).unwrap();
    assert_eq!(v.rows.len(), 15); // scores 5.5 ..= 12.5
}

#[test]
fn scripts_and_errors() {
    let (_dir, cfg) = setup();
    let mut conn = connect(&cfg, None).unwrap();
    let script = "SELECT 1; SELECT 'a;b' AS s; SELECT * FROM missing; SELECT 4;";
    let res = conn.run_script(script, 10, false);
    assert_eq!(res.len(), 4);
    assert_eq!(res[1].result.as_ref().unwrap().rows[0][0], Value::Text("a;b".into()));
    assert!(res[2].result.as_ref().unwrap_err().contains("no such table"));
    assert_eq!(res[3].statement.text, "SELECT 4");
    let stopped = conn.run_script(script, 10, true);
    assert_eq!(stopped.len(), 3);
    assert_eq!(classify(&res[0].statement.text, DbKind::Sqlite).class, StatementClass::Read);
}

#[test]
fn export_results() {
    let (_dir, cfg) = setup();
    let mut conn = connect(&cfg, None).unwrap();
    let r = conn.query("SELECT id, name, avatar FROM users ORDER BY id LIMIT 2", 10).unwrap();
    let csv = export(&r, ExportFormat::Csv, DbKind::Sqlite, None);
    assert_eq!(csv, "id,name,avatar\r\n1,user01,\\x00ff\r\n2,user02,\\x00ff\r\n");
    let json: serde_json::Value = serde_json::from_str(&export(&r, ExportFormat::Json, DbKind::Sqlite, None)).unwrap();
    assert_eq!(json[1]["name"], "user02");
    let sql = export(&r, ExportFormat::SqlInsert, DbKind::Sqlite, Some(("main", "copy")));
    // the INSERTs replay into a table of the same shape
    conn.run_script("CREATE TABLE copy (id INTEGER, name TEXT, avatar BLOB);", 0, true);
    let res = conn.run_script(&sql, 0, true);
    assert!(res.iter().all(|r| r.result.is_ok()), "{res:?}");
    let back = conn.query("SELECT * FROM copy ORDER BY id", 10).unwrap();
    assert_eq!(back.rows, r.rows);
}

#[test]
fn cancel_interrupts_a_long_query() {
    let cfg = ConnectionConfig::from_url("mem", "sqlite::memory:").unwrap();
    let mut conn = connect(&cfg, None).unwrap();
    let stop = conn.canceller();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        stop.cancel().unwrap();
    });
    let sql = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";
    let err = conn.query(sql, 10).unwrap_err();
    assert!(format!("{err:#}").contains("interrupt"), "{err:#}");
    t.join().unwrap();
}

#[test]
fn missing_file_is_an_error() {
    let cfg = ConnectionConfig::from_url("x", "sqlite:///definitely/not/here.db").unwrap();
    let err = connect(&cfg, None).err().unwrap();
    assert!(err.to_string().starts_with("E484"), "{err}");
}
