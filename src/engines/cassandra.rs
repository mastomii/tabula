// Cassandra (and compatible servers such as ScyllaDB) through the async `scylla` driver. The engine owns a
// tokio runtime and blocks on it per call. Keyspaces are schemas; tables and materialized views are tables.

use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, Driver, PageQuery, RelKind, ResultSet, TableInfo, TableRef};
use crate::engines::Engine;
use scylla::client::execution_profile::ExecutionProfile;
use scylla::client::session::Session;
use scylla::client::session_builder::SessionBuilder;
use scylla::errors::IntoRowsResultError;
use scylla::policies::load_balancing::DefaultPolicy;
use scylla::response::{PagingState, PagingStateResponse};
use scylla::statement::Statement;
use scylla::value::{CqlValue, Row};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

/// Rows fetched by one `run`, so a stray `SELECT *` cannot pull a whole table.
const RUN_ROWS: i32 = 1000;
/// Rows per page when metadata or skipped rows are read.
const BULK_PAGE: i32 = 5000;
/// Keyspaces holding server internals.
const SYSTEM_KEYSPACES: [&str; 7] = [
    "system",
    "system_schema",
    "system_auth",
    "system_distributed",
    "system_traces",
    "system_views",
    "system_virtual_schema",
];

struct Cassandra {
    // Declared before `rt` so the session is dropped while the runtime still exists.
    session: Session,
    rt: Runtime,
    version: String,
}

/// One page of rows from the server.
struct Page {
    columns: Vec<String>,
    rows: Vec<Row>,
    next: Option<PagingState>,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| format!("Cannot start the async runtime: {}", e))?;
    let mut builder = SessionBuilder::new()
        .known_node(format!("{}:{}", cfg.host_or_local(), cfg.port_or_default()))
        .connection_timeout(Duration::from_secs(10));
    if !cfg.user.trim().is_empty() {
        builder = builder.user(cfg.user.trim(), &cfg.password);
    }
    if !cfg.database.trim().is_empty() {
        builder = builder.use_keyspace(cfg.database.trim(), false);
    }
    if !cfg.param("datacenter").is_empty() {
        let policy = DefaultPolicy::builder().prefer_datacenter(cfg.param("datacenter").to_string()).build();
        builder = builder.default_execution_profile_handle(
            ExecutionProfile::builder().load_balancing_policy(policy).build().into_handle(),
        );
    }
    let session = rt.block_on(builder.build()).map_err(|e| e.to_string())?;
    let mut engine = Cassandra { session, rt, version: String::new() };
    let rs = engine.query("SELECT release_version FROM system.local")?;
    engine.version = rs.text(0, 0);
    Ok(Box::new(engine))
}

// --- CQL values -------------------------------------------------------------------------

fn json_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

/// Decimal digits of a big-endian two's complement integer of any length.
fn big_int_text(be: &[u8]) -> String {
    let negative = be.first().is_some_and(|b| b & 0x80 != 0);
    let mut magnitude: Vec<u8> = be.to_vec();
    if negative {
        for b in magnitude.iter_mut() {
            *b = !*b;
        }
        for b in magnitude.iter_mut().rev() {
            let (n, carry) = b.overflowing_add(1);
            *b = n;
            if !carry {
                break;
            }
        }
    }
    let mut digits = Vec::new();
    while magnitude.iter().any(|&b| b != 0) {
        let mut rem = 0u32;
        for b in magnitude.iter_mut() {
            let cur = rem * 256 + *b as u32;
            *b = (cur / 10) as u8;
            rem = cur % 10;
        }
        digits.push(b'0' + rem as u8);
    }
    if digits.is_empty() {
        digits.push(b'0');
    }
    if negative {
        digits.push(b'-');
    }
    digits.reverse();
    String::from_utf8_lossy(&digits).into_owned()
}

/// An unscaled integer with a decimal exponent, as text: (12345, 2) is 123.45.
fn decimal_text(unscaled: &[u8], scale: i32) -> String {
    let int = big_int_text(unscaled);
    let (sign, digits) = int.strip_prefix('-').map_or(("", int.as_str()), |d| ("-", d));
    if scale <= 0 {
        let zeros = if digits == "0" { 0 } else { scale.unsigned_abs() as usize };
        return format!("{}{}{}", sign, digits, "0".repeat(zeros));
    }
    let scale = scale as usize;
    let padded = format!("{}{}", "0".repeat((scale + 1).saturating_sub(digits.len())), digits);
    let (whole, frac) = padded.split_at(padded.len() - scale);
    format!("{}{}.{}", sign, whole, frac)
}

/// Text of a non-collection value.
fn scalar_text(v: &CqlValue) -> String {
    match v {
        CqlValue::Ascii(s) | CqlValue::Text(s) => s.clone(),
        CqlValue::Boolean(b) => b.to_string(),
        CqlValue::Int(n) => n.to_string(),
        CqlValue::BigInt(n) => n.to_string(),
        CqlValue::SmallInt(n) => n.to_string(),
        CqlValue::TinyInt(n) => n.to_string(),
        CqlValue::Counter(c) => c.0.to_string(),
        CqlValue::Float(f) => f.to_string(),
        CqlValue::Double(f) => f.to_string(),
        CqlValue::Blob(b) => crate::engines::blob_text(b),
        CqlValue::Varint(n) => big_int_text(n.as_signed_bytes_be_slice()),
        CqlValue::Decimal(d) => {
            let (bytes, scale) = d.as_signed_be_bytes_slice_and_exponent();
            decimal_text(bytes, scale)
        }
        CqlValue::Uuid(u) => u.to_string(),
        CqlValue::Timeuuid(u) => u.to_string(),
        CqlValue::Empty => String::new(),
        // Dates, times, timestamps, inet addresses and durations print as CQL literals; drop the quotes.
        other => other.to_string().trim_matches('\'').to_string(),
    }
}

/// Compact JSON for a value; maps and user-defined types keep the server's field order.
fn cql_json(v: Option<&CqlValue>, out: &mut String) {
    let list = |items: &mut dyn Iterator<Item = Option<&CqlValue>>, out: &mut String| {
        out.push('[');
        for (i, x) in items.enumerate() {
            if i > 0 {
                out.push(',');
            }
            cql_json(x, out);
        }
        out.push(']');
    };
    match v {
        None => out.push_str("null"),
        Some(CqlValue::List(items) | CqlValue::Set(items) | CqlValue::Vector(items)) => {
            list(&mut items.iter().map(Some), out)
        }
        Some(CqlValue::Tuple(items)) => list(&mut items.iter().map(|x| x.as_ref()), out),
        Some(CqlValue::Map(pairs)) => {
            out.push('{');
            for (i, (k, x)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let key = match k {
                    CqlValue::List(_) | CqlValue::Set(_) | CqlValue::Map(_) | CqlValue::Tuple(_) => {
                        let mut s = String::new();
                        cql_json(Some(k), &mut s);
                        s
                    }
                    scalar => scalar_text(scalar),
                };
                out.push_str(&format!("{}:", json_string(&key)));
                cql_json(Some(x), out);
            }
            out.push('}');
        }
        Some(CqlValue::UserDefinedType { fields, .. }) => {
            out.push('{');
            for (i, (name, x)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&format!("{}:", json_string(name)));
                cql_json(x.as_ref(), out);
            }
            out.push('}');
        }
        Some(n @ (CqlValue::Int(_) | CqlValue::BigInt(_) | CqlValue::SmallInt(_) | CqlValue::TinyInt(_))) => {
            out.push_str(&scalar_text(n))
        }
        Some(CqlValue::Counter(c)) => out.push_str(&c.0.to_string()),
        Some(b @ CqlValue::Boolean(_)) => out.push_str(&scalar_text(b)),
        Some(f @ (CqlValue::Float(_) | CqlValue::Double(_))) => {
            let t = scalar_text(f);
            out.push_str(&if t.parse::<f64>().is_ok_and(f64::is_finite) { t } else { json_string(&t) })
        }
        Some(other) => out.push_str(&json_string(&scalar_text(other))),
    }
}

/// A grid cell: integer types become Int, float types Real, everything else text.
fn cell(v: Option<&CqlValue>) -> Cell {
    match v {
        None | Some(CqlValue::Empty) => Cell::Null,
        Some(CqlValue::Int(n)) => Cell::Int(*n as i64),
        Some(CqlValue::BigInt(n)) => Cell::Int(*n),
        Some(CqlValue::SmallInt(n)) => Cell::Int(*n as i64),
        Some(CqlValue::TinyInt(n)) => Cell::Int(*n as i64),
        Some(CqlValue::Counter(c)) => Cell::Int(c.0),
        // Going through text gives 1.1 rather than 1.100000023841858 for a float.
        Some(f @ (CqlValue::Float(_) | CqlValue::Double(_))) => {
            scalar_text(f).parse().map_or_else(|_| Cell::Text(scalar_text(f)), Cell::Real)
        }
        Some(c @ (CqlValue::List(_) | CqlValue::Set(_) | CqlValue::Vector(_) | CqlValue::Map(_))) => {
            let mut s = String::new();
            cql_json(Some(c), &mut s);
            Cell::Text(s)
        }
        Some(c @ (CqlValue::Tuple(_) | CqlValue::UserDefinedType { .. })) => {
            let mut s = String::new();
            cql_json(Some(c), &mut s);
            Cell::Text(s)
        }
        Some(other) => Cell::Text(scalar_text(other)),
    }
}

fn page_rows(page: &Page) -> ResultSet {
    ResultSet {
        columns: page.columns.clone(),
        rows: page.rows.iter().map(|r| r.columns.iter().map(|v| cell(v.as_ref())).collect()).collect(),
        ..ResultSet::default()
    }
}

// --- engine -----------------------------------------------------------------------------

/// An identifier as CQL needs it: bare when lower-case alphanumeric, else double-quoted.
fn ident(name: &str) -> String {
    let plain = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

fn quote(s: &str) -> String {
    Driver::Cassandra.quote_str(s)
}

impl Cassandra {
    /// Fetch one page of `cql`; statements without rows give an empty page.
    fn page(&self, cql: &str, size: i32, state: PagingState) -> Result<Page, String> {
        let mut stmt = Statement::new(cql);
        stmt.set_page_size(size);
        self.rt.block_on(async {
            let (result, more) = self.session.query_single_page(stmt, (), state).await.map_err(|e| e.to_string())?;
            let next = match more {
                PagingStateResponse::HasMorePages { state } => Some(state),
                PagingStateResponse::NoMorePages => None,
            };
            match result.into_rows_result() {
                Ok(rows) => Ok(Page {
                    columns: rows.column_specs().iter().map(|c| c.name().to_string()).collect(),
                    rows: rows
                        .rows::<Row>()
                        .map_err(|e| e.to_string())?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| e.to_string())?,
                    next,
                }),
                Err(IntoRowsResultError::ResultNotRows(_)) => Ok(Page { columns: Vec::new(), rows: Vec::new(), next }),
                Err(e) => Err(e.to_string()),
            }
        })
    }

    /// All rows of a (small) metadata query.
    fn query(&self, cql: &str) -> Result<ResultSet, String> {
        Ok(page_rows(&self.page(cql, BULK_PAGE, PagingState::start())?))
    }
}

impl Engine for Cassandra {
    fn version(&self) -> String {
        format!("Cassandra {}", self.version)
    }

    /// Runs CQL and returns at most the first `RUN_ROWS` rows. `USE <keyspace>` switches the session keyspace.
    fn run(&mut self, query: &str) -> Result<ResultSet, String> {
        let started = Instant::now();
        let text = query.trim().trim_end_matches(';').trim();
        let mut rs = if text.len() > 4 && text[..4].eq_ignore_ascii_case("use ") {
            let name = text[4..].trim();
            let (name, exact) = match name.strip_prefix('"').and_then(|n| n.strip_suffix('"')) {
                Some(inner) => (inner, true),
                None => (name, false),
            };
            self.rt.block_on(self.session.use_keyspace(name, exact)).map_err(|e| e.to_string())?;
            ResultSet { affected: Some(0), ..ResultSet::default() }
        } else {
            let page = self.page(text, RUN_ROWS, PagingState::start())?;
            if page.columns.is_empty() {
                // CQL does not report how many rows a write touched.
                ResultSet { affected: Some(0), ..ResultSet::default() }
            } else {
                page_rows(&page)
            }
        };
        rs.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(rs)
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let mut tables = Vec::new();
        for (cql, kind) in [
            ("SELECT keyspace_name, table_name FROM system_schema.tables", RelKind::Table),
            ("SELECT keyspace_name, view_name FROM system_schema.views", RelKind::View),
        ] {
            let rs = self.query(cql)?;
            for i in 0..rs.rows.len() {
                let schema = rs.text(i, 0);
                if !SYSTEM_KEYSPACES.contains(&schema.as_str()) {
                    tables.push(TableRef { schema, name: rs.text(i, 1), kind });
                }
            }
        }
        tables.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
        Ok(tables)
    }

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let (ks, tbl) = (quote(schema), quote(table));
        let rs = self.query(&format!(
            "SELECT column_name, kind, type, position, clustering_order FROM system_schema.columns \
             WHERE keyspace_name = {} AND table_name = {}",
            ks, tbl
        ))?;
        if rs.rows.is_empty() {
            return Err(format!("{}.{} does not exist", schema, table));
        }
        struct Col {
            info: ColumnInfo,
            kind: String,
            position: i64,
            desc: bool,
        }
        let mut cols: Vec<Col> = (0..rs.rows.len())
            .map(|i| {
                let (kind, desc) = (rs.text(i, 1), rs.text(i, 4) == "desc");
                let extra = match kind.as_str() {
                    "partition_key" => "partition key",
                    "clustering" if desc => "clustering key DESC",
                    "clustering" => "clustering key",
                    "static" => "static",
                    _ => "",
                };
                let pk = kind == "partition_key" || kind == "clustering";
                let position = match rs.cell(i, 3) {
                    Some(Cell::Int(p)) => *p,
                    _ => -1,
                };
                let info = ColumnInfo {
                    name: rs.text(i, 0),
                    ty: rs.text(i, 2),
                    nullable: !pk,
                    pk,
                    extra: extra.into(),
                    ..ColumnInfo::default()
                };
                Col { info, kind, position, desc }
            })
            .collect();
        // Key columns first in key order, then the rest by name, as in the table definition.
        let rank = |k: &str| ["partition_key", "clustering", "static", "regular"].iter().position(|r| *r == k);
        cols.sort_by(|a, b| (rank(&a.kind), a.position, &a.info.name).cmp(&(rank(&b.kind), b.position, &b.info.name)));

        let names = |kind: &str| -> Vec<String> {
            cols.iter().filter(|c| c.kind == kind).map(|c| ident(&c.info.name)).collect()
        };
        let (partition, clustering) = (names("partition_key"), names("clustering"));
        let mut key = if partition.len() == 1 { partition[0].clone() } else { format!("({})", partition.join(", ")) };
        for c in &clustering {
            key.push_str(&format!(", {}", c));
        }
        let order: Vec<String> = cols
            .iter()
            .filter(|c| c.kind == "clustering")
            .map(|c| format!("{} {}", ident(&c.info.name), if c.desc { "DESC" } else { "ASC" }))
            .collect();
        let clustering_order = if cols.iter().any(|c| c.desc) {
            format!("\nWITH CLUSTERING ORDER BY ({})", order.join(", "))
        } else {
            String::new()
        };

        let view = self.query(&format!(
            "SELECT base_table_name, where_clause FROM system_schema.views WHERE keyspace_name = {} AND view_name = {}",
            ks, tbl
        ))?;
        let full = format!("{}.{}", ident(schema), ident(table));
        let ddl = if view.rows.is_empty() {
            let mut lines: Vec<String> = cols
                .iter()
                .map(|c| {
                    format!(
                        "  {} {}{}",
                        ident(&c.info.name),
                        c.info.ty,
                        if c.kind == "static" { " STATIC" } else { "" }
                    )
                })
                .collect();
            lines.push(format!("  PRIMARY KEY ({})", key));
            format!("CREATE TABLE {} (\n{}\n){};", full, lines.join(",\n"), clustering_order.replace('\n', " "))
        } else {
            let select: Vec<String> = cols.iter().map(|c| ident(&c.info.name)).collect();
            format!(
                "CREATE MATERIALIZED VIEW {} AS\nSELECT {}\nFROM {}.{}\nWHERE {}\nPRIMARY KEY ({}){};",
                full,
                select.join(", "),
                ident(schema),
                ident(&view.text(0, 0)),
                view.text(0, 1),
                key,
                clustering_order.replace('\n', " ")
            )
        };

        let idx = self.query(&format!(
            "SELECT index_name, kind, options FROM system_schema.indexes WHERE keyspace_name = {} AND table_name = {}",
            ks, tbl
        ))?;
        let indexes = (0..idx.rows.len())
            .map(|i| {
                let options: serde_json::Value = serde_json::from_str(&idx.text(i, 2)).unwrap_or_default();
                let target = options["target"].as_str().unwrap_or("");
                let custom = options["class_name"].as_str().map(|c| format!(" USING {}", quote(c))).unwrap_or_default();
                (idx.text(i, 0), format!("{} ({}){}", idx.text(i, 1), target, custom))
            })
            .collect();
        Ok(TableInfo { columns: cols.into_iter().map(|c| c.info).collect(), indexes, ddl, ..Default::default() })
    }

    /// `SELECT * FROM <table>`. CQL has no OFFSET, so skipped rows are paged through and dropped;
    /// the table's own clustering order applies and `order` is ignored.
    fn browse(&mut self, q: &PageQuery) -> Result<(ResultSet, Option<u64>), String> {
        let cql = format!("SELECT * FROM {}.{}", ident(&q.schema), ident(&q.table));
        let mut state = PagingState::start();
        let mut skip = q.offset as i64;
        while skip > 0 {
            let page = self.page(&cql, skip.min(BULK_PAGE as i64) as i32, state)?;
            skip -= page.rows.len() as i64;
            match page.next {
                Some(next) => state = next,
                None => return Ok((ResultSet { columns: page.columns, ..ResultSet::default() }, None)),
            }
        }
        let page = self.page(&cql, q.limit.clamp(1, i32::MAX as usize) as i32, state)?;
        Ok((page_rows(&page), None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_big_numbers() {
        assert_eq!(big_int_text(&[]), "0");
        assert_eq!(big_int_text(&[0x00]), "0");
        assert_eq!(big_int_text(&[0x7f]), "127");
        assert_eq!(big_int_text(&[0xff]), "-1");
        assert_eq!(big_int_text(&[0x80]), "-128");
        assert_eq!(big_int_text(&[0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]), "18446744073709551616");
        assert_eq!(decimal_text(&[0x30, 0x39], 2), "123.45");
        assert_eq!(decimal_text(&[0x05], 3), "0.005");
        assert_eq!(decimal_text(&[0xfb], 1), "-0.5");
        assert_eq!(decimal_text(&[0x05], -2), "500");
        assert_eq!(decimal_text(&[0x00], -2), "0");
    }

    #[test]
    fn maps_values_to_cells() {
        assert!(matches!(cell(Some(&CqlValue::TinyInt(-3))), Cell::Int(-3)));
        assert!(matches!(cell(Some(&CqlValue::Float(1.1))), Cell::Real(f) if f == 1.1));
        assert!(matches!(cell(None), Cell::Null));
        let list = CqlValue::List(vec![CqlValue::Int(1), CqlValue::Text("a\"b".into())]);
        assert_eq!(cell(Some(&list)).display(), r#"[1,"a\"b"]"#);
        let map = CqlValue::Map(vec![
            (CqlValue::Text("z".into()), CqlValue::Boolean(true)),
            (CqlValue::Text("a".into()), CqlValue::Int(2)),
        ]);
        assert_eq!(cell(Some(&map)).display(), r#"{"z":true,"a":2}"#);
        let udt = CqlValue::UserDefinedType {
            keyspace: "k".into(),
            name: "t".into(),
            fields: vec![("street".into(), Some(CqlValue::Text("x".into()))), ("zip".into(), None)],
        };
        assert_eq!(cell(Some(&udt)).display(), r#"{"street":"x","zip":null}"#);
    }

    #[test]
    fn quotes_identifiers() {
        assert_eq!(ident("events"), "events");
        assert_eq!(ident("Mixed"), "\"Mixed\"");
        assert_eq!(ident("a b"), "\"a b\"");
        assert_eq!(ident("1x"), "\"1x\"");
    }

    // --- live tests: docker run -d --name tabula-test-cassandra -p 9042:9042
    //     -e CASSANDRA_BROADCAST_RPC_ADDRESS=127.0.0.1 cassandra:5, with materialized_views_enabled: true in
    //     cassandra.yaml (CASSANDRA_HOST/PORT override) ---

    fn live_cfg() -> ConnConfig {
        let mut cfg = ConnConfig::new(0, Driver::Cassandra);
        cfg.host = std::env::var("CASSANDRA_HOST").unwrap_or_else(|_| "127.0.0.1".into());
        cfg.port = std::env::var("CASSANDRA_PORT").unwrap_or_else(|_| "9042".into()).parse().unwrap();
        cfg.user = std::env::var("CASSANDRA_USER").unwrap_or_default();
        cfg.password = std::env::var("CASSANDRA_PASSWORD").unwrap_or_default();
        cfg.params.insert("datacenter".into(), "datacenter1".into());
        cfg
    }

    /// Needs a server started with `authenticator: PasswordAuthenticator` (default role cassandra/cassandra).
    #[test]
    #[ignore]
    fn live_password_auth() {
        let mut cfg = live_cfg();
        cfg.user = "cassandra".into();
        cfg.password = "cassandra".into();
        let mut e = connect(&cfg).unwrap();
        assert!(e.version().starts_with("Cassandra 5."), "{}", e.version());
        assert!(e.tables().is_ok());
        cfg.password = "wrong".into();
        let err = connect(&cfg).err().unwrap();
        assert!(err.to_lowercase().contains("auth") || err.contains("Bad credentials"), "{}", err);
        cfg.user = String::new();
        assert!(connect(&cfg).is_err());
    }

    #[test]
    #[ignore]
    fn live_roundtrip() {
        let mut e = connect(&live_cfg()).unwrap();
        assert!(e.version().starts_with("Cassandra 5."), "{}", e.version());
        e.run("DROP KEYSPACE IF EXISTS tabula_test").unwrap();
        let rs = e
            .run("CREATE KEYSPACE tabula_test WITH replication = {'class': 'SimpleStrategy', 'replication_factor': 1}")
            .unwrap();
        assert_eq!(rs.affected, Some(0));
        e.run("USE tabula_test").unwrap();
        e.run(
            "CREATE TABLE events (tenant text, day date, ts timestamp, id uuid, n int, big bigint, price decimal, \
             ratio double, small float, flag boolean, tags set<text>, attrs map<text, int>, steps list<int>, \
             note text static, PRIMARY KEY ((tenant, day), ts, id)) WITH CLUSTERING ORDER BY (ts DESC, id ASC)",
        )
        .unwrap();
        e.run("CREATE TABLE items (id int PRIMARY KEY, name text, qty int)").unwrap();
        e.run("CREATE INDEX items_name ON items (name)").unwrap();
        e.run("CREATE MATERIALIZED VIEW items_by_qty AS SELECT id, name, qty FROM items WHERE qty IS NOT NULL AND id IS NOT NULL PRIMARY KEY (qty, id)")
            .unwrap();
        e.run(
            "INSERT INTO events (tenant, day, ts, id, n, big, price, ratio, small, flag, tags, attrs, steps) VALUES \
             ('acme', '2024-03-01', '2024-03-01 10:00:00+0000', 123e4567-e89b-12d3-a456-426614174000, 7, 9000000000, \
             123.45, 2.5, 1.1, true, {'x', 'y'}, {'b': 2, 'a': 1}, [3, 1, 2])",
        )
        .unwrap();
        for i in 0..25 {
            e.run(&format!("INSERT INTO items (id, name, qty) VALUES ({}, 'item{}', {})", i, i, i % 5)).unwrap();
        }

        let rs = e.run("SELECT * FROM events").unwrap();
        assert_eq!(rs.rows.len(), 1);
        let get = |c: &str| rs.cell(0, rs.col(c).unwrap()).unwrap().display();
        assert_eq!(get("tenant"), "acme");
        assert_eq!(get("day"), "2024-03-01");
        assert!(get("ts").starts_with("2024-03-01 10:00:00"), "{}", get("ts"));
        assert_eq!(get("id"), "123e4567-e89b-12d3-a456-426614174000");
        assert!(matches!(rs.rows[0][rs.col("n").unwrap()], Cell::Int(7)));
        assert!(matches!(rs.rows[0][rs.col("big").unwrap()], Cell::Int(9_000_000_000)));
        assert!(matches!(rs.rows[0][rs.col("ratio").unwrap()], Cell::Real(f) if f == 2.5));
        assert!(matches!(rs.rows[0][rs.col("small").unwrap()], Cell::Real(f) if f == 1.1));
        assert_eq!(get("price"), "123.45");
        assert_eq!(get("flag"), "true");
        assert_eq!(get("tags"), r#"["x","y"]"#);
        assert_eq!(get("attrs"), r#"{"a":1,"b":2}"#);
        assert_eq!(get("steps"), "[3,1,2]");
        assert_eq!(get("note"), "NULL");

        let rs = e.run("SELECT count(*) AS n FROM items").unwrap();
        assert!(matches!(rs.rows[0][0], Cell::Int(25)));
        let err = e.run("SELEC nope").unwrap_err();
        assert!(err.to_lowercase().contains("syntax"), "{}", err);
        assert!(e.run("SELECT * FROM missing_table").unwrap_err().contains("missing_table"));
        assert_eq!(e.run("UPDATE items SET qty = 99 WHERE id = 1").unwrap().affected, Some(0));
        assert_eq!(e.run("SELECT qty FROM items WHERE id = 1").unwrap().text(0, 0), "99");
        e.run("DELETE FROM items WHERE id = 1").unwrap();
        assert_eq!(e.run("SELECT * FROM items WHERE id = 1").unwrap().rows.len(), 0);

        let tables = e.tables().unwrap();
        let ours: Vec<(&str, RelKind)> =
            tables.iter().filter(|t| t.schema == "tabula_test").map(|t| (t.name.as_str(), t.kind)).collect();
        assert_eq!(ours, [("events", RelKind::Table), ("items", RelKind::Table), ("items_by_qty", RelKind::View)]);
        assert!(tables.iter().all(|t| !SYSTEM_KEYSPACES.contains(&t.schema.as_str())));

        let info = e.table_info("tabula_test", "events").unwrap();
        let names: Vec<&str> = info.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(&names[..4], ["tenant", "day", "ts", "id"]);
        assert_eq!(info.pk_columns(), ["tenant", "day", "ts", "id"]);
        assert_eq!(info.columns[2].extra, "clustering key DESC");
        let note = info.columns.iter().find(|c| c.name == "note").unwrap();
        assert_eq!((note.extra.as_str(), note.ty.as_str()), ("static", "text"));
        assert!(info.ddl.contains("PRIMARY KEY ((tenant, day), ts, id)"), "{}", info.ddl);
        assert!(info.ddl.contains("note text STATIC"), "{}", info.ddl);
        assert!(info.ddl.contains("WITH CLUSTERING ORDER BY (ts DESC, id ASC)"), "{}", info.ddl);
        // The reconstructed DDL must be valid CQL.
        e.run("DROP TABLE events").unwrap();
        e.run(&info.ddl).unwrap();
        let items = e.table_info("tabula_test", "items").unwrap();
        assert_eq!(items.indexes, [("items_name".to_string(), "COMPOSITES (name)".to_string())]);
        assert!(items.ddl.contains("PRIMARY KEY (id)"), "{}", items.ddl);
        let view = e.table_info("tabula_test", "items_by_qty").unwrap();
        assert!(view.ddl.starts_with("CREATE MATERIALIZED VIEW tabula_test.items_by_qty AS"), "{}", view.ddl);
        assert!(view.ddl.contains("PRIMARY KEY (qty, id)"), "{}", view.ddl);
        assert!(e.table_info("tabula_test", "nope").is_err());

        // Paging: pages of 10 with offsets cover the 24 remaining rows exactly once.
        let q = |limit, offset| PageQuery {
            schema: "tabula_test".into(),
            table: "items".into(),
            limit,
            offset,
            ..PageQuery::default()
        };
        let mut seen = Vec::new();
        for offset in [0, 10, 20, 30] {
            let (rs, total) = e.browse(&q(10, offset)).unwrap();
            assert_eq!(total, None);
            assert_eq!(rs.columns, ["id", "name", "qty"]);
            seen.extend((0..rs.rows.len()).map(|i| rs.text(i, 0)));
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 24);
        assert_eq!(e.browse(&q(10, 20)).unwrap().0.rows.len(), 4);
        assert_eq!(e.browse(&q(10, 6000)).unwrap().0.rows.len(), 0);
        e.run("DROP KEYSPACE tabula_test").unwrap();
    }
}
