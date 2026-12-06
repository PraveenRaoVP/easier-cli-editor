//! PostgreSQL integration test. Runs only when `EZ_DB_PG_URL` is set, e.g.
//! `EZ_DB_PG_URL=postgres://postgres@localhost/postgres cargo test -p ez-db --test postgres`.
//! Everything happens in a throwaway schema that is dropped afterwards.

use ez_db::{ConnectionConfig, OrderBy, TableKind, Value, connect};

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("EZ_DB_PG_URL").ok()?;
    Some(ConnectionConfig::from_url("pg", &url).unwrap())
}

#[test]
fn postgres_end_to_end() {
    let Some(cfg) = config() else {
        eprintln!("EZ_DB_PG_URL not set; skipping the PostgreSQL integration test");
        return;
    };
    let schema = format!("ez_db_test_{}", std::process::id());
    let mut conn = connect(&cfg, None).unwrap();
    assert!(conn.server_version().unwrap().starts_with("PostgreSQL"));
    let setup = format!(
        r#"
CREATE SCHEMA {schema};
SET search_path = {schema};
CREATE TYPE mood AS ENUM ('ok', 'meh');
CREATE TABLE "Users" (
    id serial PRIMARY KEY,
    name text NOT NULL,
    price numeric(10, 3) DEFAULT 1.5,
    born date,
    seen timestamptz,
    stamp timestamp,
    uid uuid,
    tags text[],
    meta jsonb,
    dur interval,
    ip inet,
    span int4range,
    feel mood,
    raw bytea,
    flag boolean
);
CREATE UNIQUE INDEX users_name ON "Users" (name);
CREATE VIEW v AS SELECT id FROM "Users";
CREATE FUNCTION add1(i int) RETURNS int AS $$ BEGIN RETURN i + 1; END; $$ LANGUAGE plpgsql;
INSERT INTO "Users" (name, price, born, seen, stamp, uid, tags, meta, dur, ip, span, feel, raw, flag)
VALUES ('ann', 12345.678, '1999-12-31', '2024-02-29 12:34:56.5+00', '2024-02-29 01:02:03',
        'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', ARRAY['x', NULL], '{{"k": [1, 2]}}', '1 day 02:00:00',
        '192.168.0.1/24', '[1,5)', 'meh', '\x00ff', true);
INSERT INTO "Users" (name) SELECT 'user' || g FROM generate_series(1, 30) g;
"#
    );
    let results = conn.run_script(&setup, 100, true);
    for r in &results {
        assert!(r.result.is_ok(), "{}: {:?}", r.statement.text, r.result);
    }
    assert_eq!(results.len(), 9);

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(conn.schemas().unwrap().contains(&schema));
        assert_eq!(conn.default_schema().unwrap().as_deref(), Some(schema.as_str()));
        let tables = conn.tables(&schema).unwrap();
        assert_eq!(
            tables.iter().map(|t| (t.name.as_str(), t.kind)).collect::<Vec<_>>(),
            vec![("Users", TableKind::Table), ("v", TableKind::View)]
        );
        let cols = conn.columns(&schema, "Users").unwrap();
        assert_eq!(cols[0].name, "id");
        assert!(cols[0].primary_key && !cols[0].nullable);
        assert!(cols[0].default.as_deref().unwrap().starts_with("nextval("));
        assert_eq!(cols[2].data_type, "numeric(10,3)");
        assert_eq!(cols[2].default.as_deref(), Some("1.5"));
        let idx = conn.indexes(&schema, "Users").unwrap();
        let un = idx.iter().find(|i| i.name == "users_name").unwrap();
        assert!(un.unique && !un.primary);
        assert_eq!(un.columns, vec!["name"]);
        assert!(idx.iter().any(|i| i.primary && i.columns == vec!["id"]));

        // binary decoding of many types
        let r = conn.query("SELECT * FROM \"Users\" WHERE name = 'ann'", 10).unwrap();
        let get = |c: &str| r.rows[0][r.columns.iter().position(|x| x == c).unwrap()].clone();
        assert_eq!(get("price"), Value::Text("12345.678".into()));
        assert_eq!(get("born"), Value::Text("1999-12-31".into()));
        assert_eq!(get("seen"), Value::Text("2024-02-29 12:34:56.5+00".into()));
        assert_eq!(get("stamp"), Value::Text("2024-02-29 01:02:03".into()));
        assert_eq!(get("uid"), Value::Text("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11".into()));
        assert_eq!(get("tags"), Value::Json(serde_json::json!(["x", null])));
        assert_eq!(get("meta"), Value::Json(serde_json::json!({"k": [1, 2]})));
        assert_eq!(get("dur"), Value::Text("1 day 02:00:00".into()));
        assert_eq!(get("ip"), Value::Text("192.168.0.1/24".into()));
        assert_eq!(get("span"), Value::Text("[1,5)".into()));
        assert_eq!(get("feel"), Value::Text("meh".into()));
        assert_eq!(get("raw"), Value::Bytes(vec![0, 255]));
        assert_eq!(get("flag"), Value::Bool(true));
        assert_eq!(r.column_types[2], "numeric");
        let rec = conn.query("SELECT row(1, 'a'::text) AS r, add1(41) AS f, 2.5::float8 AS d", 1).unwrap();
        assert_eq!(rec.rows[0], vec![Value::Json(serde_json::json!([1, "a"])), Value::Int(42), Value::Float(2.5)]);

        // limits use a portal; truncation is reported
        let r = conn.query("SELECT id FROM \"Users\" ORDER BY id", 10).unwrap();
        assert_eq!((r.rows.len(), r.truncated), (10, true));
        let p = conn.preview(&schema, "Users", 5, 28, &[OrderBy::asc("id")]).unwrap();
        assert_eq!(p.rows.len(), 3);
        assert_eq!(conn.count(&schema, "Users").unwrap(), 31);

        // explicit transactions are respected (no implicit COMMIT from the portal path)
        conn.query("BEGIN", 0).unwrap();
        let d = conn.query("DELETE FROM \"Users\" WHERE name LIKE 'user%' RETURNING id", 100).unwrap();
        assert_eq!(d.rows.len(), 30);
        assert_eq!(d.affected, Some(30));
        assert_eq!(conn.count(&schema, "Users").unwrap(), 1);
        conn.query("ROLLBACK", 0).unwrap();
        assert_eq!(conn.count(&schema, "Users").unwrap(), 31);
        let u = conn.query("UPDATE \"Users\" SET flag = false WHERE id > 1", 0).unwrap();
        assert_eq!(u.affected, Some(30));

        let plan = conn.explain("SELECT * FROM \"Users\" WHERE id = 1", false).unwrap();
        assert_eq!(plan.columns, vec!["QUERY PLAN"]);

        // errors carry SQLSTATE
        let err = conn.query("SELECT * FROM nope", 1).unwrap_err();
        assert!(ez_db::error_text(&err).contains("42P01"), "{}", ez_db::error_text(&err));

        // cancel a running statement from another thread
        let stop = conn.canceller();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            stop.cancel().unwrap();
        });
        let started = std::time::Instant::now();
        let err = conn.query("SELECT pg_sleep(30)", 1).unwrap_err();
        t.join().unwrap();
        assert!(ez_db::error_text(&err).contains("57014"), "{}", ez_db::error_text(&err));
        assert!(started.elapsed().as_secs() < 10);
        conn.query("SELECT 1", 1).unwrap();
    }));
    conn.query(&format!("DROP SCHEMA {schema} CASCADE"), 0).unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e);
    }
}

#[test]
fn wrong_password_is_an_auth_error_or_trust() {
    let Some(cfg) = config() else { return };
    // With trust authentication any password works; otherwise it must be recognised as an auth error.
    match connect(&cfg, Some("definitely-wrong-password")) {
        Ok(_) => {}
        Err(e) => assert!(ez_db::is_auth_error(&e), "{e:#}"),
    }
}
