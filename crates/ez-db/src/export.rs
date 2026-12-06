//! Exporting result grids as CSV, JSON or SQL INSERT statements.

use crate::{DbKind, QueryResult, Value, qualified_name, quote_ident, sql_literal};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    /// An array of objects keyed by column name.
    Json,
    /// `INSERT INTO … VALUES …;` per row.
    SqlInsert,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Csv => "csv",
            ExportFormat::Json => "json",
            ExportFormat::SqlInsert => "sql",
        }
    }
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) || s.starts_with(' ') || s.ends_with(' ') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// RFC 4180 CSV with a header row; NULL becomes an empty field, bytes `\x…` hex.
pub fn to_csv(r: &QueryResult) -> String {
    let mut out = String::new();
    out.push_str(&r.columns.iter().map(|c| csv_field(c)).collect::<Vec<_>>().join(","));
    out.push_str("\r\n");
    for row in &r.rows {
        let fields: Vec<String> = row.iter().map(|v| v.to_text().map(|t| csv_field(&t)).unwrap_or_default()).collect();
        out.push_str(&fields.join(","));
        out.push_str("\r\n");
    }
    out
}

/// Pretty JSON array of objects (column order preserved; duplicate names get a `_2` suffix).
pub fn to_json(r: &QueryResult) -> String {
    let mut names: Vec<String> = Vec::with_capacity(r.columns.len());
    for c in &r.columns {
        let mut name = c.clone();
        let mut n = 2;
        while names.contains(&name) {
            name = format!("{c}_{n}");
            n += 1;
        }
        names.push(name);
    }
    let rows: Vec<serde_json::Value> = r
        .rows
        .iter()
        .map(|row| serde_json::Value::Object(names.iter().cloned().zip(row.iter().map(Value::to_json)).collect()))
        .collect();
    serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".into())
}

/// One INSERT statement per row for `schema.table` in the given dialect.
pub fn to_sql_inserts(r: &QueryResult, dialect: DbKind, schema: &str, table: &str) -> String {
    let target = qualified_name(dialect, schema, table);
    let cols: Vec<String> = r.columns.iter().map(|c| quote_ident(dialect, c)).collect();
    let mut out = String::new();
    for row in &r.rows {
        let vals: Vec<String> = row.iter().map(|v| sql_literal(dialect, v)).collect();
        out.push_str(&format!("INSERT INTO {target} ({}) VALUES ({});\n", cols.join(", "), vals.join(", ")));
    }
    out
}

/// Export in `format`. `table` names the INSERT target (`schema`, `table`); defaults to `export`.
pub fn export(r: &QueryResult, format: ExportFormat, dialect: DbKind, table: Option<(&str, &str)>) -> String {
    match format {
        ExportFormat::Csv => to_csv(r),
        ExportFormat::Json => to_json(r),
        ExportFormat::SqlInsert => {
            let (schema, table) = table.unwrap_or(("", "export"));
            let dialect = if dialect == DbKind::Mongo { DbKind::Postgres } else { dialect };
            to_sql_inserts(r, dialect, schema, table)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> QueryResult {
        QueryResult {
            columns: vec!["id".into(), "name".into(), "id".into()],
            rows: vec![
                vec![Value::Int(1), Value::Text("a,\"b\"".into()), Value::Null],
                vec![Value::Int(2), Value::Text("line\nbreak".into()), Value::Bytes(vec![0xab])],
            ],
            ..Default::default()
        }
    }

    #[test]
    fn csv() {
        assert_eq!(to_csv(&sample()), "id,name,id\r\n1,\"a,\"\"b\"\"\",\r\n2,\"line\nbreak\",\\xab\r\n");
    }

    #[test]
    fn json() {
        let v: serde_json::Value = serde_json::from_str(&to_json(&sample())).unwrap();
        assert_eq!(v[0]["name"], "a,\"b\"");
        assert_eq!(v[0]["id_2"], serde_json::Value::Null);
        assert_eq!(v[1]["id"], 2);
    }

    #[test]
    fn inserts() {
        let s = to_sql_inserts(&sample(), DbKind::MySql, "shop", "t");
        assert_eq!(
            s.lines().next().unwrap(),
            "INSERT INTO `shop`.`t` (`id`, `name`, `id`) VALUES (1, 'a,\"b\"', NULL);"
        );
        assert!(export(&sample(), ExportFormat::SqlInsert, DbKind::Sqlite, None).starts_with("INSERT INTO \"export\""));
    }
}
