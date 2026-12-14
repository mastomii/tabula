// DuckDB files (or an in-memory database) through the bundled duckdb crate.

use duckdb::types::{TimeUnit, Value, ValueRef};

use super::{blob_text, ddl_from_columns, sql_transaction, Engine};
use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, Driver, RelKind, ResultSet, TableInfo, TableRef};

/// First keywords of statements that return rows.
const QUERIES: [&str; 13] = [
    "SELECT",
    "WITH",
    "FROM",
    "VALUES",
    "TABLE",
    "SHOW",
    "DESCRIBE",
    "PRAGMA",
    "SUMMARIZE",
    "EXPLAIN",
    "CALL",
    "PIVOT",
    "UNPIVOT",
];

pub struct DuckDb {
    conn: duckdb::Connection,
    version: String,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let path = cfg.path.trim();
    let conn = if path.is_empty() { duckdb::Connection::open_in_memory() } else { duckdb::Connection::open(path) }
        .map_err(|e| e.to_string())?;
    let mut engine = DuckDb { conn, version: String::new() };
    let v = engine.run("SELECT version()")?.text(0, 0);
    engine.version = format!("DuckDB {}", v.trim_start_matches('v'));
    Ok(Box::new(engine))
}

impl DuckDb {
    /// The catalog (attached database) and schema behind a schema shown in the table list:
    /// "main" in the default database, "other" for `other.main`, or "other.schema".
    fn locate(&mut self, schema: &str) -> Result<(String, String), String> {
        let current = self.run("SELECT current_database()")?.text(0, 0);
        let q = Driver::DuckDb.quote_str(schema);
        let is_catalog = self
            .run(&format!(
                "SELECT count(*) FROM duckdb_databases() WHERE database_name = {q} \
                 AND NOT EXISTS (SELECT 1 FROM duckdb_schemas() WHERE database_name = current_database() \
                   AND schema_name = {q})"
            ))?
            .text(0, 0)
            != "0";
        Ok(match schema.split_once('.') {
            _ if is_catalog => (schema.to_string(), "main".to_string()),
            Some((c, s)) if c != current => (c.to_string(), s.to_string()),
            _ => (current, schema.to_string()),
        })
    }
}

impl Engine for DuckDb {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn run(&mut self, sql: &str) -> Result<ResultSet, String> {
        let mut stmt = self.conn.prepare(sql).map_err(|e| e.to_string())?;
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        let stmt = rows.as_ref().ok_or("The statement returned no result")?;
        let ncol = stmt.column_count();
        let mut rs = ResultSet { columns: stmt.column_names(), ..Default::default() };
        let tz: Vec<bool> = (0..ncol)
            .map(|i| matches!(stmt.column_type(i), duckdb::arrow::datatypes::DataType::Timestamp(_, Some(_))))
            .collect();
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let mut out = Vec::with_capacity(ncol);
            for (i, &tz) in tz.iter().enumerate() {
                out.push(cell(row.get_ref(i).map_err(|e| e.to_string())?, tz));
            }
            rs.rows.push(out);
        }
        // Statements without a result set answer with one "Count" column (the rows changed, or
        // no row for DDL) or one empty "Success" column; queries may name a column that way too.
        let status = matches!(rs.columns.as_slice(), [c] if c == "Count" || c == "Success");
        if rs.columns.is_empty() || (status && !first_word(sql).is_some_and(|w| QUERIES.contains(&w.as_str()))) {
            let n = match rs.rows.first().and_then(|r| r.first()) {
                Some(Cell::Int(n)) => (*n).max(0) as u64,
                _ => 0,
            };
            return Ok(ResultSet { affected: Some(n), ..Default::default() });
        }
        Ok(rs)
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let rs = self.run(
            "SELECT table_catalog, table_schema, table_name, table_type, table_catalog = current_database() \
             FROM information_schema.tables \
             WHERE table_schema NOT IN ('information_schema', 'pg_catalog') AND table_catalog <> 'system'",
        )?;
        let catalogs: std::collections::BTreeSet<String> = (0..rs.rows.len()).map(|i| rs.text(i, 0)).collect();
        let mut out: Vec<TableRef> = (0..rs.rows.len())
            .map(|i| {
                let (catalog, schema) = (rs.text(i, 0), rs.text(i, 1));
                let schema = match () {
                    _ if catalogs.len() < 2 || rs.text(i, 4) == "true" => schema,
                    // `other.table` resolves to the attached database's default schema.
                    _ if schema == "main" => catalog,
                    _ => format!("{}.{}", catalog, schema),
                };
                let kind = if rs.text(i, 3).contains("VIEW") { RelKind::View } else { RelKind::Table };
                TableRef { schema, name: rs.text(i, 2), kind }
            })
            .collect();
        out.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
        Ok(out)
    }

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let (catalog, schema) = self.locate(schema)?;
        let d = Driver::DuckDb;
        let (c, s, t) = (d.quote_str(&catalog), d.quote_str(&schema), d.quote_str(table));
        let cols = self.run(&format!(
            "SELECT column_name, data_type, is_nullable, column_default FROM information_schema.columns \
             WHERE table_catalog = {c} AND table_schema = {s} AND table_name = {t} ORDER BY ordinal_position"
        ))?;
        let mut info = TableInfo::default();
        for i in 0..cols.rows.len() {
            info.columns.push(ColumnInfo {
                name: cols.text(i, 0),
                ty: cols.text(i, 1),
                nullable: cols.text(i, 2) == "YES",
                default: cols.opt(i, 3),
                ..Default::default()
            });
        }
        let own = format!("database_name = {c} AND schema_name = {s} AND table_name = {t}");
        // Parallel UNNESTs pair each key column with its referenced column (NULL for primary keys).
        if let Ok(keys) = self.run(&format!(
            "SELECT constraint_type, UNNEST(constraint_column_names), referenced_table, \
               UNNEST(referenced_column_names) FROM duckdb_constraints() \
             WHERE {} AND constraint_type IN ('PRIMARY KEY', 'FOREIGN KEY')",
            own
        )) {
            for i in 0..keys.rows.len() {
                let name = keys.text(i, 1);
                let Some(c) = info.columns.iter_mut().find(|c| c.name == name) else { continue };
                if keys.text(i, 0) == "PRIMARY KEY" {
                    c.pk = true;
                } else {
                    c.extra = format!("→ {}({})", keys.text(i, 2), keys.text(i, 3));
                }
            }
        }
        if let Ok(idx) = self.run(&format!(
            "SELECT index_name, COALESCE(sql, '') FROM duckdb_indexes() WHERE {} ORDER BY index_name",
            own
        )) {
            for i in 0..idx.rows.len() {
                info.indexes.push((idx.text(i, 0), idx.text(i, 1)));
            }
        }
        let view = format!("database_name = {c} AND schema_name = {s} AND view_name = {t}");
        info.ddl = self
            .run(&format!(
                "SELECT sql FROM duckdb_tables() WHERE {} UNION ALL SELECT sql FROM duckdb_views() WHERE {}",
                own, view
            ))
            .map(|rs| rs.text(0, 0).trim().trim_end_matches(';').to_string())
            .unwrap_or_default();
        if info.ddl.is_empty() {
            info.ddl = ddl_from_columns(d, &schema, table, &info.columns);
        } else {
            info.ddl.push(';');
        }
        for (_, def) in &info.indexes {
            if !def.is_empty() {
                info.ddl.push_str(&format!("\n\n{};", def.trim_end_matches(';')));
            }
        }
        Ok(info)
    }

    fn apply(&mut self, statements: &[String]) -> Result<u64, String> {
        sql_transaction(self, "BEGIN TRANSACTION", statements)
    }
}

/// The first keyword of a statement, upper-cased, skipping leading comments and parentheses.
fn first_word(sql: &str) -> Option<String> {
    let mut s = sql.trim_start();
    loop {
        if let Some(rest) = s.strip_prefix("--") {
            s = rest.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else {
            break;
        }
    }
    let w: String = s.trim_start_matches('(').chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    (!w.is_empty()).then(|| w.to_ascii_uppercase())
}

/// A grid cell: integers that fit i64 and floats stay numbers, everything else is text.
fn cell(v: ValueRef, tz: bool) -> Cell {
    match v {
        ValueRef::Null => Cell::Null,
        ValueRef::TinyInt(n) => Cell::Int(n.into()),
        ValueRef::SmallInt(n) => Cell::Int(n.into()),
        ValueRef::Int(n) => Cell::Int(n.into()),
        ValueRef::BigInt(n) => Cell::Int(n),
        ValueRef::UTinyInt(n) => Cell::Int(n.into()),
        ValueRef::USmallInt(n) => Cell::Int(n.into()),
        ValueRef::UInt(n) => Cell::Int(n.into()),
        ValueRef::UBigInt(n) => i64::try_from(n).map_or_else(|_| Cell::Text(n.to_string()), Cell::Int),
        ValueRef::HugeInt(n) => i64::try_from(n).map_or_else(|_| Cell::Text(n.to_string()), Cell::Int),
        ValueRef::UHugeInt(n) => i64::try_from(n).map_or_else(|_| Cell::Text(n.to_string()), Cell::Int),
        ValueRef::Float(f) => Cell::Real(f.into()),
        ValueRef::Double(f) => Cell::Real(f),
        ValueRef::Text(t) => Cell::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) | ValueRef::Geometry(b) => Cell::Text(blob_text(b)),
        ValueRef::Timestamp(unit, t) => Cell::Text(timestamp(unit, t) + if tz { "+00" } else { "" }),
        ValueRef::Enum(..) => Cell::Text(v.as_str().unwrap_or_default().to_string()),
        other => Cell::Text(text(&other.to_owned())),
    }
}

/// DuckDB-style text for any value, used for nested lists, structs and maps.
fn text(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Boolean(b) => b.to_string(),
        Value::TinyInt(n) => n.to_string(),
        Value::SmallInt(n) => n.to_string(),
        Value::Int(n) => n.to_string(),
        Value::BigInt(n) => n.to_string(),
        Value::HugeInt(n) => n.to_string(),
        Value::UHugeInt(n) => n.to_string(),
        Value::UTinyInt(n) => n.to_string(),
        Value::USmallInt(n) => n.to_string(),
        Value::UInt(n) => n.to_string(),
        Value::UBigInt(n) => n.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Double(f) => f.to_string(),
        Value::Decimal(d) => d.to_string(),
        Value::Timestamp(unit, t) => timestamp(*unit, *t),
        Value::Text(s) | Value::Enum(s) => s.clone(),
        Value::Blob(b) | Value::Geometry(b) => blob_text(b),
        Value::Date32(d) => date(*d as i64),
        Value::Time64(unit, t) => clock(micros(*unit, *t)),
        Value::Interval { months, days, nanos } => interval(*months, *days, *nanos),
        Value::List(items) | Value::Array(items) => {
            format!("[{}]", items.iter().map(text).collect::<Vec<_>>().join(", "))
        }
        Value::Struct(fields) => {
            let parts: Vec<String> = fields.iter().map(|(k, v)| format!("'{}': {}", k, nested(v))).collect();
            format!("{{{}}}", parts.join(", "))
        }
        Value::Map(entries) => {
            let parts: Vec<String> = entries.iter().map(|(k, v)| format!("{}={}", text(k), text(v))).collect();
            format!("{{{}}}", parts.join(", "))
        }
        Value::Union(inner) => text(inner),
        // The enum is non-exhaustive: types added in later releases still show something.
        other => format!("{:?}", other),
    }
}

/// Struct fields quote their strings, as DuckDB prints them.
fn nested(v: &Value) -> String {
    match v {
        Value::Text(s) | Value::Enum(s) => format!("'{}'", s),
        other => text(other),
    }
}

fn micros(unit: TimeUnit, t: i64) -> i64 {
    match unit {
        TimeUnit::Second => t.saturating_mul(1_000_000),
        TimeUnit::Millisecond => t.saturating_mul(1_000),
        TimeUnit::Microsecond => t,
        TimeUnit::Nanosecond => t / 1_000,
    }
}

/// "YYYY-MM-DD HH:MM:SS[.ffffff]" for a time since the Unix epoch.
fn timestamp(unit: TimeUnit, t: i64) -> String {
    let us = micros(unit, t);
    format!("{} {}", date(us.div_euclid(86_400_000_000)), clock(us.rem_euclid(86_400_000_000)))
}

/// A proleptic Gregorian date from days since 1970-01-01 (Howard Hinnant's civil_from_days).
fn date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{:04}-{:02}-{:02}", year, month, day)
}

/// "HH:MM:SS[.ffffff]" for microseconds since midnight.
fn clock(us: i64) -> String {
    let s = us / 1_000_000;
    let mut out = format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
    if us % 1_000_000 != 0 {
        out.push_str(format!(".{:06}", us % 1_000_000).trim_end_matches('0'));
    }
    out
}

/// "1 year 2 months 3 days 04:05:06", leaving out zero parts.
fn interval(months: i32, days: i32, nanos: i64) -> String {
    let unit = |n: i64, name: &str| format!("{} {}{}", n, name, if n.abs() == 1 { "" } else { "s" });
    let mut parts = Vec::new();
    let (y, m) = (months / 12, months % 12);
    if y != 0 {
        parts.push(unit(y.into(), "year"));
    }
    if m != 0 {
        parts.push(unit(m.into(), "month"));
    }
    if days != 0 {
        parts.push(unit(days.into(), "day"));
    }
    let us = nanos / 1_000;
    if us != 0 || parts.is_empty() {
        parts.push(format!("{}{}", if us < 0 { "-" } else { "" }, clock(us.abs())));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::PageQuery;

    fn open(path: &str) -> Box<dyn Engine> {
        let mut cfg = ConnConfig::new(1, Driver::DuckDb);
        cfg.path = path.into();
        connect(&cfg).expect("connect")
    }

    fn setup(db: &mut dyn Engine) {
        for s in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name VARCHAR NOT NULL, score DOUBLE DEFAULT 0)",
            "CREATE TABLE orders (id BIGINT PRIMARY KEY, user_id INTEGER REFERENCES users(id), total DECIMAL(10,2))",
            "CREATE INDEX orders_user ON orders(user_id)",
            "CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 10",
            "INSERT INTO users VALUES (1, 'ann', 1.5), (2, 'bob', 2), (3, 'cy', 3)",
            "INSERT INTO orders VALUES (10, 1, 12.50), (11, 2, 3.25)",
        ] {
            db.run(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        }
    }

    #[test]
    fn first_words() {
        assert_eq!(first_word("  -- note\n/* x */ insert into t values (1)").as_deref(), Some("INSERT"));
        assert_eq!(first_word("(SELECT 1)").as_deref(), Some("SELECT"));
        assert_eq!(first_word("-- only a comment"), None);
    }

    #[test]
    fn time_text() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(19_782), "2024-02-29");
        assert_eq!(date(-1), "1969-12-31");
        assert_eq!(timestamp(TimeUnit::Microsecond, 1_709_210_096_789_000), "2024-02-29 12:34:56.789");
        assert_eq!(timestamp(TimeUnit::Second, -1), "1969-12-31 23:59:59");
        assert_eq!(clock(3_723_000_001), "01:02:03.000001");
        assert_eq!(interval(14, 3, 14_706_000_000_000), "1 year 2 months 3 days 04:05:06");
        assert_eq!(interval(0, 1, 0), "1 day");
        assert_eq!(interval(0, 0, 0), "00:00:00");
    }

    #[test]
    fn values() {
        let mut db = open("");
        assert!(db.version().starts_with("DuckDB ") && !db.version().contains('v'), "{}", db.version());
        let rs = db
            .run(
                "SELECT 1::TINYINT a, 9223372036854775807::UBIGINT b, 18446744073709551615::UBIGINT c, \
             170141183460469231731687303715884105727::HUGEINT d, 1.5::FLOAT e, 2.25::DOUBLE f, \
             12.30::DECIMAL(10,2) g, DATE '2024-02-29' h, TIMESTAMP '2024-02-29 12:34:56.789' i, \
             TIMESTAMPTZ '2024-02-29 12:00:00+00' j, INTERVAL '1 year 2 months 3 days 04:05:06' k, \
             '6ba7b810-9dad-11d1-80b4-00c04fd430c8'::UUID l, '\\x00\\xFF'::BLOB m, [1, 2, 3] n, \
             {'a': 1, 'b': 'x'} o, MAP {'k': 1} p, true q, NULL r, TIME '01:02:03' s, 'héllo' t",
            )
            .unwrap();
        let want = [
            Cell::Int(1),
            Cell::Int(i64::MAX),
            Cell::Text("18446744073709551615".into()),
            Cell::Text("170141183460469231731687303715884105727".into()),
            Cell::Real(1.5),
            Cell::Real(2.25),
            Cell::Text("12.30".into()),
            Cell::Text("2024-02-29".into()),
            Cell::Text("2024-02-29 12:34:56.789".into()),
            Cell::Text("2024-02-29 12:00:00+00".into()),
            Cell::Text("1 year 2 months 3 days 04:05:06".into()),
            Cell::Text("6ba7b810-9dad-11d1-80b4-00c04fd430c8".into()),
            Cell::Text("0x00FF".into()),
            Cell::Text("[1, 2, 3]".into()),
            Cell::Text("{'a': 1, 'b': 'x'}".into()),
            Cell::Text("{k=1}".into()),
            Cell::Text("true".into()),
            Cell::Null,
            Cell::Text("01:02:03".into()),
            Cell::Text("héllo".into()),
        ];
        assert_eq!(rs.columns.len(), want.len());
        for (i, w) in want.iter().enumerate() {
            assert_eq!(&rs.rows[0][i], w, "column {}", rs.columns[i]);
        }
    }

    #[test]
    fn in_memory_catalog_paging_and_apply() {
        let mut db = open("");
        setup(db.as_mut());
        assert_eq!(db.run("UPDATE users SET score = score + 1 WHERE id < 3").unwrap().affected, Some(2));
        assert_eq!(db.run("CREATE TABLE empty (x INT)").unwrap().affected, Some(0));
        assert_eq!(db.run("CREATE TABLE copy AS SELECT * FROM users").unwrap().affected, Some(3));
        assert_eq!(db.run("DROP TABLE copy").unwrap().affected, Some(0));
        assert_eq!(db.run("SELECT 5 AS Count").unwrap().rows, [[Cell::Int(5)]]);
        let rs = db.run("INSERT INTO empty VALUES (1) RETURNING x").unwrap();
        assert_eq!((rs.columns.clone(), rs.rows.len()), (vec!["x".to_string()], 1));

        let t: Vec<String> =
            db.tables().unwrap().iter().map(|t| format!("{}.{}:{:?}", t.schema, t.name, t.kind)).collect();
        assert_eq!(t, ["main.big_orders:View", "main.empty:Table", "main.orders:Table", "main.users:Table"]);

        let info = db.table_info("main", "orders").unwrap();
        let cols: Vec<(&str, &str, bool, bool)> =
            info.columns.iter().map(|c| (c.name.as_str(), c.ty.as_str(), c.nullable, c.pk)).collect();
        assert_eq!(
            cols,
            [
                ("id", "BIGINT", false, true),
                ("user_id", "INTEGER", true, false),
                ("total", "DECIMAL(10,2)", true, false)
            ]
        );
        assert_eq!(info.columns[1].extra, "→ users(id)");
        assert_eq!(info.indexes.len(), 1);
        assert_eq!(info.indexes[0].0, "orders_user");
        assert!(info.ddl.starts_with("CREATE TABLE orders("), "{}", info.ddl);
        assert!(info.ddl.contains("CREATE INDEX orders_user"), "{}", info.ddl);
        let users = db.table_info("main", "users").unwrap();
        assert_eq!(users.columns[2].default.as_deref(), Some("0"));
        let view = db.table_info("main", "big_orders").unwrap();
        assert_eq!(view.columns.len(), 3);
        assert!(view.ddl.starts_with("CREATE VIEW big_orders"), "{}", view.ddl);

        let q = PageQuery {
            schema: "main".into(),
            table: "users".into(),
            filter: Some("score > 0".into()),
            order: Some(("name".into(), false)),
            limit: 2,
            offset: 1,
        };
        let (select, count) = Driver::DuckDb.page_sql(&q);
        let page = db.run(&select).unwrap();
        assert_eq!(page.columns, ["id", "name", "score"]);
        let names: Vec<String> = (0..page.rows.len()).map(|i| page.text(i, 1)).collect();
        assert_eq!(names, ["bob", "ann"]);
        assert_eq!(db.run(&count).unwrap().rows[0][0], Cell::Int(3));

        let ok =
            db.apply(&["UPDATE users SET name = 'al' WHERE id = 1".into(), "DELETE FROM users WHERE id = 3".into()]);
        assert_eq!(ok, Ok(2));
        let bad = db.apply(&[
            "UPDATE users SET name = 'zed' WHERE id = 2".into(),
            "INSERT INTO users VALUES (1, 'dup', 0)".into(),
        ]);
        assert!(bad.is_err());
        assert_eq!(db.run("SELECT name FROM users WHERE id = 2").unwrap().text(0, 0), "bob");
        assert_eq!(db.run("SELECT count(*) FROM users").unwrap().rows[0][0], Cell::Int(2));
        assert!(db.run("SELECT * FROM nope").unwrap_err().contains("nope"));
    }

    #[test]
    fn file_and_attached_databases() {
        let dir = std::env::temp_dir().join(format!("tabula-duckdb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (main, other) = (dir.join("main.duckdb"), dir.join("other.duckdb"));
        let _ = (std::fs::remove_file(&main), std::fs::remove_file(&other));
        let path = main.to_string_lossy().to_string();
        {
            let mut db = open(&path);
            setup(db.as_mut());
        }
        let mut db = open(&path);
        assert_eq!(db.run("SELECT count(*) FROM users").unwrap().rows[0][0], Cell::Int(3));
        let attach = format!("ATTACH {} AS other", Driver::DuckDb.quote_str(&other.to_string_lossy()));
        for s in [
            attach.as_str(),
            "CREATE TABLE other.items (sku VARCHAR PRIMARY KEY, qty INTEGER)",
            "CREATE SCHEMA other.sales",
            "CREATE TABLE other.sales.deals (id INTEGER)",
            "INSERT INTO other.items VALUES ('a', 1), ('b', 2)",
        ] {
            db.run(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        }
        let t: Vec<String> = db.tables().unwrap().iter().map(|t| format!("{}.{}", t.schema, t.name)).collect();
        assert_eq!(t, ["main.big_orders", "main.orders", "main.users", "other.items", "other.sales.deals"]);
        let info = db.table_info("other", "items").unwrap();
        assert_eq!(info.pk_columns(), ["sku"]);
        assert!(info.ddl.starts_with("CREATE TABLE items("), "{}", info.ddl);
        assert_eq!(db.table_info("other.sales", "deals").unwrap().columns.len(), 1);
        let q = PageQuery { schema: "other".into(), table: "items".into(), limit: 1, offset: 1, ..Default::default() };
        let (select, count) = Driver::DuckDb.page_sql(&q);
        assert_eq!(db.run(&select).unwrap().text(0, 0), "b");
        assert_eq!(db.run(&count).unwrap().rows[0][0], Cell::Int(2));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
