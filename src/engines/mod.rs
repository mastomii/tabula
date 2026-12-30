// One module per database engine. Each implements `Engine`; `connect` picks the module for a
// config. The worker thread in `driver` owns the engine, so every call here may block.

use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, Driver, PageQuery, RelKind, ResultSet, TableInfo, TableRef};

mod bigquery;
#[cfg(feature = "cassandra")]
mod cassandra;
mod clickhouse;
mod d1;
#[cfg(feature = "duckdb")]
mod duckdb;
mod dynamodb;
mod elasticsearch;
mod influxdb;
mod libsql;
#[cfg(feature = "mongodb")]
mod mongodb;
mod mysql;
mod postgres;
#[cfg(feature = "redis")]
mod redis;
mod sqlite;
#[cfg(feature = "sqlserver")]
mod sqlserver;
pub mod ssh;
pub(crate) mod util;

pub trait Engine: Send {
    /// Only local SQLite engines support an immediate interrupt.
    fn interrupt_handle(&self) -> Option<rusqlite::InterruptHandle> {
        None
    }

    /// Engine name and server version, e.g. "PostgreSQL 16.2".
    fn version(&self) -> String;

    /// Run one statement or command in the engine's own language (`Driver::language`).
    /// Statements that return rows fill `columns`/`rows`; others report `affected`.
    fn run(&mut self, query: &str) -> Result<ResultSet, String>;

    /// Continue a partial result using its server cursor, never a fresh execution.
    fn more(&mut self, _previous: &ResultSet) -> Result<ResultSet, String> {
        Err("This engine cannot continue a query result.".into())
    }

    /// Tables, views and collections, sorted by schema then name.
    fn tables(&mut self) -> Result<Vec<TableRef>, String>;

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String>;

    /// One page of a table and, when cheap to know, the total row count. Only called for
    /// engines whose `Driver::paging` is `Native`; SQL engines are paged with generated SQL.
    fn browse(&mut self, _q: &PageQuery) -> Result<(ResultSet, Option<u64>), String> {
        Err("This engine cannot browse tables".into())
    }

    /// Run grid edits. Engines with transactions override this to apply all or nothing.
    fn apply(&mut self, statements: &[String]) -> Result<u64, String> {
        let mut affected = 0;
        for s in statements {
            affected += self.run(s)?.affected.unwrap_or(0);
        }
        Ok(affected)
    }
}

/// `module::connect(cfg)` when the Cargo feature is on, else a message naming the feature.
macro_rules! optional {
    ($feature:literal, $module:ident, $cfg:expr) => {{
        #[cfg(feature = $feature)]
        let r = $module::connect($cfg);
        #[cfg(not(feature = $feature))]
        let r = Err(not_built($cfg.driver, $feature));
        r
    }};
}

/// Open a connection for `cfg`.
pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    match cfg.driver {
        Driver::Sqlite => sqlite::connect(cfg),
        Driver::LibSql => {
            let p = cfg.path.trim();
            if p.contains("://") {
                libsql::connect(cfg)
            } else {
                sqlite::connect(cfg)
            }
        }
        Driver::Postgres | Driver::Cockroach | Driver::Vertica => postgres::connect(cfg),
        Driver::MySql | Driver::MariaDb => mysql::connect(cfg),
        Driver::SqlServer => optional!("sqlserver", sqlserver, cfg),
        Driver::ClickHouse => clickhouse::connect(cfg),
        Driver::DuckDb => optional!("duckdb", duckdb, cfg),
        Driver::BigQuery => bigquery::connect(cfg),
        Driver::MongoDb => optional!("mongodb", mongodb, cfg),
        Driver::Redis => optional!("redis", redis, cfg),
        Driver::Cassandra => optional!("cassandra", cassandra, cfg),
        Driver::DynamoDb => dynamodb::connect(cfg),
        Driver::Elasticsearch => elasticsearch::connect(cfg),
        Driver::InfluxDb => influxdb::connect(cfg),
        Driver::D1 => d1::connect(cfg),
    }
}

/// Apply statements inside BEGIN … COMMIT, rolling back on the first error.
pub(crate) fn sql_transaction(e: &mut dyn Engine, begin: &str, statements: &[String]) -> Result<u64, String> {
    e.run(begin)?;
    let mut affected = 0;
    for s in statements {
        match e.run(s) {
            Ok(rs) => affected += rs.affected.unwrap_or(0),
            Err(err) => {
                let _ = e.run("ROLLBACK");
                return Err(format!("{}\n\nStatement: {}", err, s));
            }
        }
    }
    e.run("COMMIT")?;
    Ok(affected)
}

/// Turn rows of (schema, name, type) into table refs; "VIEW" anywhere in the type makes a view.
pub(crate) fn table_refs(rs: &ResultSet) -> Vec<TableRef> {
    (0..rs.rows.len())
        .map(|i| TableRef {
            schema: rs.text(i, 0),
            name: rs.text(i, 1),
            kind: if rs.text(i, 2).to_uppercase().contains("VIEW") { RelKind::View } else { RelKind::Table },
        })
        .collect()
}

/// A CREATE TABLE statement from column metadata, for engines that cannot print their own.
pub(crate) fn ddl_from_columns(driver: Driver, schema: &str, table: &str, cols: &[ColumnInfo]) -> String {
    let mut lines: Vec<String> = cols
        .iter()
        .map(|c| {
            let mut l = format!("  {} {}", driver.quote_ident(&c.name), c.ty);
            if !c.nullable {
                l.push_str(" NOT NULL");
            }
            if let Some(d) = &c.default {
                l.push_str(&format!(" DEFAULT {}", d));
            }
            l
        })
        .collect();
    let pk: Vec<String> = cols.iter().filter(|c| c.pk).map(|c| driver.quote_ident(&c.name)).collect();
    if !pk.is_empty() {
        lines.push(format!("  PRIMARY KEY ({})", pk.join(", ")));
    }
    format!("CREATE TABLE {} (\n{}\n);", driver.qualified(schema, table), lines.join(",\n"))
}

/// Text for a binary value: UTF-8 when printable, else a short hex preview.
pub(crate) fn blob_text(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) if !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t' && c != '\r') => s.to_string(),
        _ => {
            let hex: String = b.iter().take(32).map(|x| format!("{:02X}", x)).collect();
            format!("0x{}{}", hex, if b.len() > 32 { "…" } else { "" })
        }
    }
}

/// A grid cell for a JSON value: numbers stay numbers, nested values are compact JSON.
pub(crate) fn json_cell(v: &serde_json::Value) -> Cell {
    use serde_json::Value;
    match v {
        Value::Null => Cell::Null,
        Value::Bool(b) => Cell::Text(b.to_string()),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => Cell::Int(i),
            (None, Some(f)) if n.as_u64().is_none() => Cell::Real(f),
            _ => Cell::Text(n.to_string()),
        },
        Value::String(s) => Cell::Text(s.clone()),
        other => Cell::Text(other.to_string()),
    }
}

/// Rows of JSON objects as a result set: the columns are the keys in first-seen order.
pub(crate) fn objects_to_rows<'a>(objects: impl IntoIterator<Item = &'a serde_json::Value>) -> ResultSet {
    let objects: Vec<&serde_json::Map<String, serde_json::Value>> =
        objects.into_iter().filter_map(|o| o.as_object()).collect();
    let mut rs = ResultSet::default();
    let mut index = std::collections::HashMap::new();
    for o in &objects {
        for k in o.keys() {
            if !index.contains_key(k) {
                index.insert(k.clone(), rs.columns.len());
                rs.columns.push(k.clone());
            }
        }
    }
    for o in objects {
        let mut row = vec![Cell::Null; rs.columns.len()];
        for (k, v) in o {
            row[index[k]] = json_cell(v);
        }
        rs.rows.push(row);
    }
    rs
}

/// Match the optional adapters in connect without opening a connection.
pub(crate) fn unavailable(driver: Driver) -> Option<&'static str> {
    match driver {
        Driver::SqlServer if !cfg!(feature = "sqlserver") => Some("sqlserver"),
        Driver::DuckDb if !cfg!(feature = "duckdb") => Some("duckdb"),
        Driver::MongoDb if !cfg!(feature = "mongodb") => Some("mongodb"),
        Driver::Redis if !cfg!(feature = "redis") => Some("redis"),
        Driver::Cassandra if !cfg!(feature = "cassandra") => Some("cassandra"),
        _ => None,
    }
}

/// The message for an engine left out of this build by Cargo features.
pub(crate) fn not_built(driver: Driver, feature: &str) -> String {
    format!(
        "{} support is not included in this build. Rebuild with `cargo build --release --features {}`.",
        driver.label(),
        feature
    )
}
