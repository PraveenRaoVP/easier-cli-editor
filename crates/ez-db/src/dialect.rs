//! Per-dialect SQL text: identifier quoting, literals, preview/count/explain statements.

use crate::{DbKind, Value, value::hex};

/// A column to sort a preview by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderBy {
    pub column: String,
    pub descending: bool,
}

impl OrderBy {
    pub fn asc(column: impl Into<String>) -> Self {
        OrderBy { column: column.into(), descending: false }
    }
    pub fn desc(column: impl Into<String>) -> Self {
        OrderBy { column: column.into(), descending: true }
    }
}

/// Quote an identifier: `"a""b"` for Postgres/SQLite, `` `a``b` `` for MySQL.
/// Mongo names are returned as JSON strings.
pub fn quote_ident(dialect: DbKind, name: &str) -> String {
    match dialect {
        DbKind::MySql => format!("`{}`", name.replace('`', "``")),
        DbKind::Postgres | DbKind::Sqlite => format!("\"{}\"", name.replace('"', "\"\"")),
        DbKind::Mongo => js_string(name),
    }
}

/// `schema.table`, both quoted. An empty schema yields just the table.
pub fn qualified_name(dialect: DbKind, schema: &str, table: &str) -> String {
    if schema.is_empty() {
        quote_ident(dialect, table)
    } else {
        format!("{}.{}", quote_ident(dialect, schema), quote_ident(dialect, table))
    }
}

pub(crate) fn js_string(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

fn mongo_collection(schema: &str, table: &str) -> String {
    if schema.is_empty() {
        format!("db.getCollection({})", js_string(table))
    } else {
        format!("db.getSiblingDB({}).getCollection({})", js_string(schema), js_string(table))
    }
}

/// The statement that shows one page of a table.
pub fn preview_sql(
    dialect: DbKind,
    schema: &str,
    table: &str,
    limit: usize,
    offset: usize,
    order_by: &[OrderBy],
) -> String {
    if dialect == DbKind::Mongo {
        let mut s = format!("{}.find({{}})", mongo_collection(schema, table));
        if !order_by.is_empty() {
            let keys: Vec<String> = order_by
                .iter()
                .map(|o| format!("{}: {}", js_string(&o.column), if o.descending { -1 } else { 1 }))
                .collect();
            s.push_str(&format!(".sort({{{}}})", keys.join(", ")));
        }
        if offset > 0 {
            s.push_str(&format!(".skip({offset})"));
        }
        s.push_str(&format!(".limit({limit})"));
        return s;
    }
    let mut s = format!("SELECT * FROM {}", qualified_name(dialect, schema, table));
    if !order_by.is_empty() {
        let keys: Vec<String> = order_by
            .iter()
            .map(|o| format!("{}{}", quote_ident(dialect, &o.column), if o.descending { " DESC" } else { "" }))
            .collect();
        s.push_str(&format!(" ORDER BY {}", keys.join(", ")));
    }
    s.push_str(&format!(" LIMIT {limit}"));
    if offset > 0 {
        s.push_str(&format!(" OFFSET {offset}"));
    }
    s
}

/// The statement that counts a table's rows.
pub fn count_sql(dialect: DbKind, schema: &str, table: &str) -> String {
    match dialect {
        DbKind::Mongo => format!("{}.countDocuments({{}})", mongo_collection(schema, table)),
        _ => format!("SELECT COUNT(*) FROM {}", qualified_name(dialect, schema, table)),
    }
}

/// Wrap a statement in the dialect's EXPLAIN. `analyze` executes the
/// statement (Postgres `EXPLAIN ANALYZE`, MySQL `EXPLAIN ANALYZE`, Mongo
/// `executionStats`); SQLite only has `EXPLAIN QUERY PLAN`. For MariaDB use
/// [`crate::Connection::explain`], which knows the server flavour.
pub fn explain_sql(dialect: DbKind, sql: &str, analyze: bool) -> String {
    let sql = sql.trim();
    let sql = sql.strip_suffix(';').unwrap_or(sql).trim_end();
    match dialect {
        DbKind::Postgres if analyze => format!("EXPLAIN (ANALYZE, BUFFERS) {sql}"),
        DbKind::Postgres => format!("EXPLAIN {sql}"),
        DbKind::MySql if analyze => format!("EXPLAIN ANALYZE {sql}"),
        DbKind::MySql => format!("EXPLAIN {sql}"),
        DbKind::Sqlite => format!("EXPLAIN QUERY PLAN {sql}"),
        DbKind::Mongo => {
            format!("{sql}.explain({})", if analyze { "\"executionStats\"" } else { "\"queryPlanner\"" })
        }
    }
}

/// A SQL literal for `v` (used by the INSERT export).
pub fn sql_literal(dialect: DbKind, v: &Value) -> String {
    let string = |s: &str| {
        let s = s.replace('\'', "''");
        if dialect == DbKind::MySql { format!("'{}'", s.replace('\\', "\\\\")) } else { format!("'{s}'") }
    };
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => match dialect {
            DbKind::Postgres => if *b { "TRUE" } else { "FALSE" }.into(),
            _ => if *b { "1" } else { "0" }.into(),
        },
        Value::Int(i) => i.to_string(),
        Value::Float(f) if f.is_finite() => f.to_string(),
        Value::Float(f) => string(&f.to_string()),
        Value::Text(s) => string(s),
        Value::Json(j) => string(&j.to_string()),
        Value::Bytes(b) => match dialect {
            DbKind::Postgres => format!("'\\x{}'::bytea", hex(b)),
            _ => format!("X'{}'", hex(b)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote_ident(DbKind::Postgres, "user"), "\"user\"");
        assert_eq!(quote_ident(DbKind::Postgres, "we\"ird"), "\"we\"\"ird\"");
        assert_eq!(quote_ident(DbKind::Sqlite, "a b"), "\"a b\"");
        assert_eq!(quote_ident(DbKind::MySql, "or`der"), "`or``der`");
        assert_eq!(quote_ident(DbKind::Mongo, "a\"b"), "\"a\\\"b\"");
        assert_eq!(qualified_name(DbKind::MySql, "shop", "t"), "`shop`.`t`");
        assert_eq!(qualified_name(DbKind::Sqlite, "", "t"), "\"t\"");
    }

    #[test]
    fn previews() {
        assert_eq!(
            preview_sql(DbKind::Postgres, "public", "Users", 100, 200, &[OrderBy::desc("id"), OrderBy::asc("x")]),
            "SELECT * FROM \"public\".\"Users\" ORDER BY \"id\" DESC, \"x\" LIMIT 100 OFFSET 200"
        );
        assert_eq!(preview_sql(DbKind::MySql, "shop", "order", 50, 0, &[]), "SELECT * FROM `shop`.`order` LIMIT 50");
        assert_eq!(
            preview_sql(DbKind::Sqlite, "main", "t", 10, 5, &[]),
            "SELECT * FROM \"main\".\"t\" LIMIT 10 OFFSET 5"
        );
        assert_eq!(
            preview_sql(DbKind::Mongo, "app", "users", 20, 40, &[OrderBy::desc("age")]),
            "db.getSiblingDB(\"app\").getCollection(\"users\").find({}).sort({\"age\": -1}).skip(40).limit(20)"
        );
        assert_eq!(count_sql(DbKind::Postgres, "s", "t"), "SELECT COUNT(*) FROM \"s\".\"t\"");
    }

    #[test]
    fn explains() {
        assert_eq!(explain_sql(DbKind::Postgres, "select 1;", false), "EXPLAIN select 1");
        assert_eq!(explain_sql(DbKind::Postgres, "select 1", true), "EXPLAIN (ANALYZE, BUFFERS) select 1");
        assert_eq!(explain_sql(DbKind::Sqlite, "select 1", true), "EXPLAIN QUERY PLAN select 1");
        assert_eq!(explain_sql(DbKind::MySql, "select 1", false), "EXPLAIN select 1");
        assert_eq!(explain_sql(DbKind::Mongo, "db.a.find({})", false), "db.a.find({}).explain(\"queryPlanner\")");
    }

    #[test]
    fn literals() {
        assert_eq!(sql_literal(DbKind::Postgres, &Value::Text("it's".into())), "'it''s'");
        assert_eq!(sql_literal(DbKind::MySql, &Value::Text("a\\b'".into())), "'a\\\\b'''");
        assert_eq!(sql_literal(DbKind::Postgres, &Value::Bool(true)), "TRUE");
        assert_eq!(sql_literal(DbKind::Sqlite, &Value::Bool(true)), "1");
        assert_eq!(sql_literal(DbKind::Postgres, &Value::Bytes(vec![1, 255])), "'\\x01ff'::bytea");
        assert_eq!(sql_literal(DbKind::Sqlite, &Value::Bytes(vec![1, 255])), "X'01ff'");
        assert_eq!(sql_literal(DbKind::MySql, &Value::Null), "NULL");
    }
}
