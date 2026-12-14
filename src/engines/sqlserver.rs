// Microsoft SQL Server and Azure SQL over TDS (tiberius). tiberius is async, so the engine owns a
// single-threaded tokio runtime and blocks on it for every call.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

use tiberius::error::Error;
use tiberius::{AuthMethod, Client, ColumnData, ColumnType, Config, EncryptionLevel, Row};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use super::{blob_text, sql_transaction, table_refs, Engine};
use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, Driver, ResultSet, SslPref, TableInfo, TableRef};

type Conn = Client<Compat<TcpStream>>;

pub struct SqlServer {
    rt: Runtime,
    client: Conn,
    version: String,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let mut config = Config::new();
    config.host(cfg.host_or_local());
    config.port(cfg.port_or_default());
    let db = cfg.database.trim();
    config.database(if db.is_empty() { "master" } else { db });
    config.application_name("Tabula");
    let user = if cfg.user.trim().is_empty() { cfg.driver.default_user() } else { cfg.user.trim() };
    config.authentication(auth(user, &cfg.password));
    if cfg.ssl != SslPref::Disable {
        config.trust_cert();
    }
    let level = match cfg.ssl {
        SslPref::Disable => EncryptionLevel::NotSupported,
        SslPref::Prefer => EncryptionLevel::On,
        SslPref::Require => EncryptionLevel::Required,
    };
    let opened = match open(&config, level) {
        Err(_) if cfg.ssl == SslPref::Prefer => open(&config, EncryptionLevel::NotSupported),
        other => other,
    };
    let (rt, client) = opened.map_err(|e| format!("{}. Set SSL to Disable to connect without encryption.", e))??;
    let mut engine = SqlServer { rt, client, version: String::new() };
    let v = engine.run("SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128))")?;
    engine.version = format!("{} {}", Driver::SqlServer.label(), v.text(0, 0)).trim().to_string();
    Ok(Box::new(engine))
}

/// SQL Server login, or Windows (NTLM) login for a `DOMAIN\user` name.
fn auth(user: &str, password: &str) -> AuthMethod {
    #[cfg(windows)]
    if user.contains('\\') {
        return AuthMethod::windows(user, password);
    }
    AuthMethod::sql_server(user, password)
}

/// Connect at `level`, following one Azure gateway redirect. tiberius panics when the server
/// cannot encrypt but encryption was asked for, so the attempt runs under `catch_unwind`; that
/// panic's message is the outer error.
fn open(config: &Config, level: EncryptionLevel) -> Result<Result<(Runtime, Conn), String>, String> {
    let mut config = config.clone();
    config.encryption(level);
    let attempt = catch_unwind(AssertUnwindSafe(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
        let client = rt.block_on(async move {
            let redirected = async move {
                match dial(config.clone()).await {
                    Err(Error::Routing { host, port }) => {
                        config.host(host);
                        config.port(port);
                        dial(config).await
                    }
                    other => other,
                }
            };
            tokio::time::timeout(Duration::from_secs(10), redirected).await
        });
        match client {
            Err(_) => Err("Timed out connecting to the server after 10 s.".to_string()),
            Ok(c) => Ok((rt, c.map_err(error)?)),
        }
    }));
    attempt.map_err(|panic| {
        let msg =
            panic.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| panic.downcast_ref::<String>().cloned());
        msg.unwrap_or_else(|| "The connection failed".into())
    })
}

async fn dial(config: Config) -> tiberius::Result<Conn> {
    let tcp = TcpStream::connect(config.get_addr()).await?;
    tcp.set_nodelay(true)?;
    Client::connect(config, tcp.compat_write()).await
}

fn error(e: Error) -> String {
    match e {
        Error::Server(t) => format!("{} (error {}, line {})", t.message(), t.code(), t.line()),
        // Worded so the worker reconnects on the next job.
        Error::Io { .. } => format!("Connection closed: {}", e),
        other => other.to_string(),
    }
}

impl SqlServer {
    fn table_info_of(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let d = Driver::SqlServer;
        let target = d.qualified(schema, table);
        let oid = format!("OBJECT_ID({})", d.quote_str(&target));
        let cols = self.run(&format!(
            "SELECT c.name, TYPE_NAME(c.user_type_id), c.max_length, c.precision, c.scale, c.is_nullable, \
               OBJECT_DEFINITION(c.default_object_id), \
               CONVERT(varchar(40), ic.seed_value) + ',' + CONVERT(varchar(40), ic.increment_value), \
               cc.definition \
             FROM sys.columns c \
             LEFT JOIN sys.identity_columns ic ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
             LEFT JOIN sys.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
             WHERE c.object_id = {} ORDER BY c.column_id",
            oid
        ))?;
        let mut info = TableInfo::default();
        // (IDENTITY seed,increment; computed expression) per column, for the DDL.
        let mut special: Vec<(Option<String>, Option<String>)> = Vec::new();
        for i in 0..cols.rows.len() {
            let num = |c: usize| cols.text(i, c).parse::<i64>().unwrap_or(0);
            let (identity, computed) = (cols.opt(i, 7), cols.opt(i, 8));
            let extra = if identity.is_some() {
                "identity"
            } else if computed.is_some() {
                "computed"
            } else {
                ""
            };
            info.columns.push(ColumnInfo {
                name: cols.text(i, 0),
                ty: type_text(&cols.text(i, 1), num(2), num(3), num(4)),
                nullable: cols.text(i, 5) == "true",
                default: cols.opt(i, 6),
                pk: false,
                extra: extra.into(),
            });
            special.push((identity, computed));
        }

        let idx = self.run(&format!(
            "SELECT i.name, i.type_desc, i.is_unique, i.is_primary_key, c.name, ic.is_descending_key, \
               ic.is_included_column \
             FROM sys.indexes i \
             JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
             JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
             WHERE i.object_id = {} AND i.name IS NOT NULL \
             ORDER BY i.name, ic.is_included_column, ic.key_ordinal, ic.index_column_id",
            oid
        ))?;
        let mut constraints = Vec::new();
        let mut index_ddl = Vec::new();
        for (name, rows) in groups(&idx) {
            let (mut keys, mut include) = (Vec::new(), Vec::new());
            for &r in &rows {
                let col = idx.text(r, 4);
                if idx.text(r, 6) == "true" {
                    include.push(d.quote_ident(&col));
                } else {
                    let desc = if idx.text(r, 5) == "true" { " DESC" } else { "" };
                    keys.push(format!("{}{}", d.quote_ident(&col), desc));
                }
            }
            let (kind, unique, pk) =
                (idx.text(rows[0], 1), idx.text(rows[0], 2) == "true", idx.text(rows[0], 3) == "true");
            let def = if pk {
                for r in &rows {
                    let col = idx.text(*r, 4);
                    info.columns.iter_mut().filter(|c| c.name == col).for_each(|c| c.pk = true);
                }
                let def = format!("PRIMARY KEY {} ({})", kind, keys.join(", "));
                constraints.push(format!("  CONSTRAINT {} {}", d.quote_ident(&name), def));
                def
            } else {
                let mut def = format!(
                    "CREATE {}{} INDEX {} ON {} ({})",
                    if unique { "UNIQUE " } else { "" },
                    kind,
                    d.quote_ident(&name),
                    target,
                    keys.join(", ")
                );
                if !include.is_empty() {
                    def.push_str(&format!(" INCLUDE ({})", include.join(", ")));
                }
                index_ddl.push(format!("{};", def));
                def
            };
            info.indexes.push((name, def));
        }

        let fks = self.run(&format!(
            "SELECT f.name, pc.name, OBJECT_SCHEMA_NAME(f.referenced_object_id), \
               OBJECT_NAME(f.referenced_object_id), rc.name \
             FROM sys.foreign_keys f \
             JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = f.object_id \
             JOIN sys.columns pc ON pc.object_id = fkc.parent_object_id AND pc.column_id = fkc.parent_column_id \
             JOIN sys.columns rc ON rc.object_id = fkc.referenced_object_id \
               AND rc.column_id = fkc.referenced_column_id \
             WHERE f.parent_object_id = {} ORDER BY f.name, fkc.constraint_column_id",
            oid
        ))?;
        for (name, rows) in groups(&fks) {
            let (mut from, mut to) = (Vec::new(), Vec::new());
            for &r in &rows {
                let (col, ref_col) = (fks.text(r, 1), fks.text(r, 4));
                if let Some(c) = info.columns.iter_mut().find(|c| c.name == col) {
                    c.extra = format!("→ {}({})", fks.text(r, 3), ref_col);
                }
                from.push(d.quote_ident(&col));
                to.push(d.quote_ident(&ref_col));
            }
            constraints.push(format!(
                "  CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})",
                d.quote_ident(&name),
                from.join(", "),
                d.qualified(&fks.text(rows[0], 2), &fks.text(rows[0], 3)),
                to.join(", ")
            ));
        }

        // Views, procedures and functions keep their source text; tables are rebuilt.
        let source = self.run(&format!("SELECT OBJECT_DEFINITION({})", oid))?;
        info.ddl = match source.opt(0, 0) {
            Some(text) => text.trim().to_string(),
            None => {
                let mut lines: Vec<String> = info
                    .columns
                    .iter()
                    .zip(&special)
                    .map(|(c, (identity, computed))| match computed {
                        Some(expr) => format!("  {} AS {}", d.quote_ident(&c.name), expr),
                        None => {
                            let mut l = format!("  {} {}", d.quote_ident(&c.name), c.ty);
                            if let Some(id) = identity {
                                l.push_str(&format!(" IDENTITY({})", id));
                            }
                            l.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
                            if let Some(def) = &c.default {
                                l.push_str(&format!(" DEFAULT {}", def));
                            }
                            l
                        }
                    })
                    .collect();
                lines.extend(constraints);
                let mut ddl = format!("CREATE TABLE {} (\n{}\n);", target, lines.join(",\n"));
                for s in index_ddl {
                    ddl.push_str(&format!("\n{}", s));
                }
                ddl
            }
        };
        Ok(info)
    }
}

impl Engine for SqlServer {
    fn version(&self) -> String {
        self.version.clone()
    }

    /// Runs one batch. Of several result sets the first is shown; without any, the affected count
    /// comes from @@ROWCOUNT because tiberius drops the DONE counts from query streams.
    fn run(&mut self, sql: &str) -> Result<ResultSet, String> {
        let client = &mut self.client;
        let (columns, results) = self
            .rt
            .block_on(async {
                let mut stream = client.simple_query(sql).await?;
                let columns: Option<Vec<String>> =
                    stream.columns().await?.map(|cols| cols.iter().map(|c| c.name().to_string()).collect());
                Ok::<_, Error>((columns, stream.into_results().await?))
            })
            .map_err(error)?;
        let mut rs = ResultSet::default();
        match columns {
            Some(columns) => {
                rs.columns = columns;
                rs.rows = results.into_iter().next().unwrap_or_default().iter().map(row_cells).collect();
            }
            None => {
                let client = &mut self.client;
                let count = self
                    .rt
                    .block_on(async { client.simple_query("SELECT @@ROWCOUNT").await?.into_row().await })
                    .map_err(error)?;
                rs.affected =
                    Some(count.and_then(|r| r.try_get::<i32, _>(0).ok().flatten()).map_or(0, |n| n.max(0) as u64));
            }
        }
        Ok(rs)
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let rs = self.run(
            "SELECT s.name, o.name, o.type_desc FROM sys.objects o \
             JOIN sys.schemas s ON s.schema_id = o.schema_id \
             WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0 AND s.name NOT IN ('sys', 'INFORMATION_SCHEMA') \
             ORDER BY s.name, o.name",
        )?;
        Ok(table_refs(&rs))
    }

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        self.table_info_of(schema, table)
    }

    fn apply(&mut self, statements: &[String]) -> Result<u64, String> {
        sql_transaction(self, "BEGIN TRANSACTION", statements)
    }
}

/// Consecutive rows sharing the text in column 0, as (key, row indexes).
fn groups(rs: &ResultSet) -> Vec<(String, Vec<usize>)> {
    let mut out: Vec<(String, Vec<usize>)> = Vec::new();
    for i in 0..rs.rows.len() {
        let key = rs.text(i, 0);
        match out.last_mut() {
            Some((k, rows)) if *k == key => rows.push(i),
            _ => out.push((key, vec![i])),
        }
    }
    out
}

/// A column type as written in DDL, from sys.columns metadata.
fn type_text(name: &str, max_length: i64, precision: i64, scale: i64) -> String {
    let len = |n: i64| if max_length == -1 { "max".to_string() } else { n.to_string() };
    match name {
        "varchar" | "char" | "varbinary" | "binary" => format!("{}({})", name, len(max_length)),
        "nvarchar" | "nchar" => format!("{}({})", name, len(max_length / 2)),
        "decimal" | "numeric" => format!("{}({},{})", name, precision, scale),
        "datetime2" | "time" | "datetimeoffset" => format!("{}({})", name, scale),
        _ => name.to_string(),
    }
}

fn row_cells(row: &Row) -> Vec<Cell> {
    row.cells().map(|(col, v)| cell(col.column_type(), v)).collect()
}

fn cell(ty: ColumnType, v: &ColumnData) -> Cell {
    let text = |s: String| Cell::Text(s);
    let value = match v {
        ColumnData::U8(n) => n.map(|n| Cell::Int(n.into())),
        ColumnData::I16(n) => n.map(|n| Cell::Int(n.into())),
        ColumnData::I32(n) => n.map(|n| Cell::Int(n.into())),
        ColumnData::I64(n) => n.map(Cell::Int),
        // money and smallmoney arrive as floats; show them as the exact decimals they are.
        ColumnData::F64(n) if matches!(ty, ColumnType::Money | ColumnType::Money4) => {
            n.map(|n| text(format!("{:.4}", n)))
        }
        // Through the decimal text, so 0.1f32 stays 0.1 rather than 0.10000000149.
        ColumnData::F32(n) => n.map(|n| Cell::Real(n.to_string().parse().unwrap_or(n.into()))),
        ColumnData::F64(n) => n.map(Cell::Real),
        ColumnData::Bit(b) => b.map(|b| text(b.to_string())),
        ColumnData::String(s) => s.as_ref().map(|s| text(s.to_string())),
        ColumnData::Guid(g) => g.map(|g| text(g.to_string().to_uppercase())),
        ColumnData::Binary(b) => b.as_ref().map(|b| text(blob_text(b))),
        ColumnData::Numeric(n) => n.map(|n| text(decimal(n.value(), n.scale()))),
        ColumnData::Xml(x) => x.as_ref().map(|x| text(x.to_string())),
        ColumnData::DateTime(t) => t.map(|t| {
            // 1/300 s ticks, shown to the millisecond like SQL Server does.
            let ms = (t.seconds_fragments() as u64 * 1000 + 150) / 300;
            text(stamp(t.days() as i64 + DAYS_TO_1900, ms * 1_000_000, 3))
        }),
        ColumnData::SmallDateTime(t) => {
            t.map(|t| text(stamp(t.days() as i64 + DAYS_TO_1900, t.seconds_fragments() as u64 * 60_000_000_000, 0)))
        }
        ColumnData::Time(t) => t.map(|t| text(clock(nanos(t.increments(), t.scale()), t.scale()))),
        ColumnData::Date(d) => d.map(|d| text(date(d.days() as i64))),
        ColumnData::DateTime2(t) => t.map(|t| {
            let time = t.time();
            text(stamp(t.date().days() as i64, nanos(time.increments(), time.scale()), time.scale()))
        }),
        ColumnData::DateTimeOffset(t) => t.map(|t| {
            // Stored as UTC; shown in its own offset, as SQL Server prints it.
            let (dt, offset) = (t.datetime2(), t.offset() as i64);
            let time = dt.time();
            let local = nanos(time.increments(), time.scale()) as i64 + offset * 60_000_000_000;
            let (days, ns) = (dt.date().days() as i64 + local.div_euclid(DAY_NS), local.rem_euclid(DAY_NS) as u64);
            let sign = if offset < 0 { '-' } else { '+' };
            let off = format!("{}{:02}:{:02}", sign, offset.abs() / 60, offset.abs() % 60);
            text(format!("{} {}", stamp(days, ns, time.scale()), off))
        }),
    };
    value.unwrap_or(Cell::Null)
}

const DAY_NS: i64 = 86_400_000_000_000;
/// Days from 0001-01-01 to 1900-01-01, the epoch of datetime and smalldatetime.
const DAYS_TO_1900: i64 = 693_595;

/// Nanoseconds for `increments` of 10^-scale seconds.
fn nanos(increments: u64, scale: u8) -> u64 {
    increments * 10u64.pow(9u32.saturating_sub(scale as u32))
}

/// "YYYY-MM-DD" for days since 0001-01-01 (proleptic Gregorian; Hinnant's days-to-civil).
fn date(days: i64) -> String {
    let z = days + 306; // days since 0000-03-01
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

/// "HH:MM:SS" with `digits` fractional digits.
fn clock(nanos: u64, digits: u8) -> String {
    let secs = nanos / 1_000_000_000;
    let mut s = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
    if digits > 0 {
        let frac = format!("{:09}", nanos % 1_000_000_000);
        s.push('.');
        s.push_str(&frac[..(digits as usize).min(9)]);
    }
    s
}

fn stamp(days: i64, nanos: u64, digits: u8) -> String {
    format!("{} {}", date(days), clock(nanos, digits))
}

/// The exact decimal text of `value` × 10^-scale.
fn decimal(value: i128, scale: u8) -> String {
    let digits = value.unsigned_abs().to_string();
    let sign = if value < 0 { "-" } else { "" };
    let scale = scale as usize;
    if scale == 0 {
        return format!("{}{}", sign, digits);
    }
    let padded = format!("{:0>width$}", digits, width = scale + 1);
    let (int, frac) = padded.split_at(padded.len() - scale);
    format!("{}{}.{}", sign, int, frac)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::PageQuery;

    #[test]
    fn decimals_keep_sign_and_scale() {
        assert_eq!(decimal(12345, 2), "123.45");
        assert_eq!(decimal(-5, 1), "-0.5");
        assert_eq!(decimal(7, 3), "0.007");
        assert_eq!(decimal(-42, 0), "-42");
    }

    #[test]
    fn dates_from_day_counts() {
        assert_eq!(date(0), "0001-01-01");
        assert_eq!(date(DAYS_TO_1900), "1900-01-01");
        assert_eq!(date(719_162), "1970-01-01");
        assert_eq!(date(738_944), "2024-02-29");
        assert_eq!(clock(nanos(452_961_234_567, 7), 7), "12:34:56.1234567");
        assert_eq!(clock(0, 0), "00:00:00");
    }

    #[test]
    fn column_types_as_ddl() {
        assert_eq!(type_text("nvarchar", 100, 0, 0), "nvarchar(50)");
        assert_eq!(type_text("varchar", -1, 0, 0), "varchar(max)");
        assert_eq!(type_text("nvarchar", -1, 0, 0), "nvarchar(max)");
        assert_eq!(type_text("decimal", 9, 10, 2), "decimal(10,2)");
        assert_eq!(type_text("datetime2", 8, 27, 7), "datetime2(7)");
        assert_eq!(type_text("int", 4, 10, 0), "int");
    }

    fn env(key: &str, default: &str) -> String {
        std::env::var(key).unwrap_or_else(|_| default.to_string())
    }

    fn live(database: &str) -> Box<dyn Engine> {
        let mut cfg = ConnConfig::new(1, Driver::SqlServer);
        cfg.host = env("MSSQL_HOST", "127.0.0.1");
        cfg.port = env("MSSQL_PORT", "14330").parse().unwrap();
        cfg.user = env("MSSQL_USER", "sa");
        cfg.password = env("MSSQL_PASSWORD", "Tabula_Test_2026!");
        cfg.database = database.into();
        connect(&cfg).unwrap()
    }

    /// Needs `docker run -d --name tabula-test-sqlserver -e ACCEPT_EULA=Y
    /// -e MSSQL_SA_PASSWORD=Tabula_Test_2026! -p 14330:1433 mcr.microsoft.com/mssql/server:2022-latest`.
    #[test]
    #[ignore]
    fn live_sqlserver() {
        let mut master = live("");
        assert!(master.version().starts_with("SQL Server 16."), "{}", master.version());
        master.run("IF DB_ID('tabula_test') IS NULL CREATE DATABASE tabula_test").unwrap();
        drop(master);

        let mut e = live("tabula_test");
        for s in [
            "DROP VIEW IF EXISTS app.big_items",
            "DROP TABLE IF EXISTS app.items",
            "DROP TABLE IF EXISTS app.kinds",
            "IF SCHEMA_ID('app') IS NULL EXEC('CREATE SCHEMA app')",
            "CREATE TABLE app.kinds (id int PRIMARY KEY, label nvarchar(20) NOT NULL)",
            "CREATE TABLE app.items (id int IDENTITY(1,1) CONSTRAINT pk_items PRIMARY KEY, \
               name nvarchar(50) NOT NULL DEFAULT N'x', price decimal(10,2), cost money, ratio real, \
               made datetime2(3), stamp datetimeoffset(0), day date, old datetime, flag bit, \
               uid uniqueidentifier, bin varbinary(8), kind int REFERENCES app.kinds(id), \
               total AS price * 2)",
            "CREATE INDEX ix_items_name ON app.items (name DESC) INCLUDE (price)",
            "CREATE VIEW app.big_items AS SELECT id, name FROM app.items WHERE price > 10",
            "INSERT INTO app.kinds VALUES (1, N'one')",
        ] {
            e.run(s).unwrap_or_else(|err| panic!("{}: {}", s, err));
        }
        let ins = e
            .run(
                "INSERT INTO app.items (name, price, cost, ratio, made, stamp, day, old, flag, uid, bin, kind) VALUES \
                 (N'café', 12.50, 3.1234, 0.1, '2024-02-29 13:14:15.678', '2024-01-01 23:30:00 +02:00', \
                  '1999-12-31', '2000-01-02 03:04:05.997', 1, '6F9619FF-8B86-D011-B42D-00C04FC964FF', 0x00FF, 1), \
                 (N'b', -0.5, NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, NULL, NULL), \
                 (N'c', 99, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
            )
            .unwrap();
        assert_eq!(ins.affected, Some(3));

        let rs = e.run("SELECT * FROM app.items ORDER BY id").unwrap();
        assert_eq!(rs.columns[..3], ["id", "name", "price"]);
        let row = &rs.rows[0];
        let col = |n: &str| row[rs.col(n).unwrap()].clone();
        assert!(matches!(col("id"), Cell::Int(1)));
        assert_eq!(col("name").display(), "café");
        assert_eq!(col("price").display(), "12.50");
        assert_eq!(col("cost").display(), "3.1234");
        assert!(matches!(col("ratio"), Cell::Real(r) if r == 0.1));
        assert_eq!(col("made").display(), "2024-02-29 13:14:15.678");
        assert_eq!(col("stamp").display(), "2024-01-01 23:30:00 +02:00");
        assert_eq!(col("day").display(), "1999-12-31");
        assert_eq!(col("old").display(), "2000-01-02 03:04:05.997");
        assert_eq!(col("flag").display(), "true");
        assert_eq!(col("uid").display(), "6F9619FF-8B86-D011-B42D-00C04FC964FF");
        assert_eq!(col("bin").display(), "0x00FF");
        assert_eq!(col("total").display(), "25.00");
        assert_eq!(rs.rows[1][2].display(), "-0.50");
        assert!(matches!(rs.rows[1][3], Cell::Null));

        // Several result sets: the first is shown.
        let multi = e.run("SELECT 1 AS a; SELECT 2 AS b, 3 AS c").unwrap();
        assert_eq!(multi.columns, ["a"]);
        assert!(matches!(multi.rows[0][0], Cell::Int(1)));
        let empty = e.run("SELECT name FROM app.items WHERE 1 = 0").unwrap();
        assert_eq!(empty.columns, ["name"]);
        assert!(empty.rows.is_empty());
        assert_eq!(e.run("UPDATE app.items SET ratio = 2 WHERE id > 1").unwrap().affected, Some(2));
        assert!(e.run("SELECT * FROM app.nope").unwrap_err().contains("Invalid object name"));

        let tables = e.tables().unwrap();
        let names: Vec<String> = tables.iter().map(|t| format!("{}.{}:{:?}", t.schema, t.name, t.kind)).collect();
        assert_eq!(names, ["app.big_items:View", "app.items:Table", "app.kinds:Table"]);

        let info = e.table_info("app", "items").unwrap();
        assert_eq!(info.pk_columns(), ["id"]);
        let c = |n: &str| info.columns.iter().find(|c| c.name == n).unwrap().clone();
        assert_eq!(c("id").extra, "identity");
        assert_eq!(c("name").ty, "nvarchar(50)");
        assert!(!c("name").nullable);
        assert_eq!(c("name").default.as_deref(), Some("(N'x')"));
        assert_eq!(c("price").ty, "decimal(10,2)");
        assert_eq!(c("kind").extra, "→ kinds(id)");
        assert_eq!(c("total").extra, "computed");
        let index = |n: &str| info.indexes.iter().find(|(name, _)| name == n).unwrap().1.clone();
        assert_eq!(index("pk_items"), "PRIMARY KEY CLUSTERED ([id])");
        assert_eq!(
            index("ix_items_name"),
            "CREATE NONCLUSTERED INDEX [ix_items_name] ON [app].[items] ([name] DESC) INCLUDE ([price])"
        );
        assert!(info.ddl.contains("[id] int IDENTITY(1,1) NOT NULL"), "{}", info.ddl);
        assert!(info.ddl.contains("[total] AS ([price]*(2))"), "{}", info.ddl);
        assert!(info.ddl.contains("FOREIGN KEY ([kind]) REFERENCES [app].[kinds] ([id])"), "{}", info.ddl);
        // The rebuilt DDL is valid T-SQL.
        e.run(&info.ddl.replace("[app].[items]", "[app].[items_copy]").replace("CONSTRAINT [", "CONSTRAINT [c_"))
            .unwrap();
        e.run("DROP TABLE app.items_copy").unwrap();
        let view = e.table_info("app", "big_items").unwrap();
        assert!(view.ddl.starts_with("CREATE VIEW app.big_items"), "{}", view.ddl);
        assert_eq!(view.columns.len(), 2);

        // The data view's generated paging SQL.
        let mut q =
            PageQuery { schema: "app".into(), table: "items".into(), limit: 2, offset: 1, ..Default::default() };
        let (select, count) = Driver::SqlServer.page_sql(&q);
        let page = e.run(&select).unwrap();
        assert_eq!(page.rows.len(), 2);
        assert!(matches!(e.run(&count).unwrap().rows[0][0], Cell::Int(3)));
        q.order = Some(("id".into(), false));
        q.filter = Some(format!("{} LIKE N'%c%'", Driver::SqlServer.as_text("[name]")));
        q.offset = 0;
        let (select, count) = Driver::SqlServer.page_sql(&q);
        let page = e.run(&select).unwrap();
        assert_eq!(page.rows.iter().map(|r| r[0].display()).collect::<Vec<_>>(), ["3", "1"]);
        assert!(matches!(e.run(&count).unwrap().rows[0][0], Cell::Int(2)));

        // apply: all or nothing.
        let ok = e
            .apply(&[
                "UPDATE [app].[items] SET [name] = N'B' WHERE [id] = 2".into(),
                "DELETE FROM [app].[items] WHERE [id] = 3".into(),
            ])
            .unwrap();
        assert_eq!(ok, 2);
        let bad = e.apply(&[
            "UPDATE [app].[items] SET [name] = N'zzz' WHERE [id] = 1".into(),
            "INSERT INTO [app].[items] ([id]) VALUES (1)".into(),
        ]);
        assert!(bad.is_err());
        let names = e.run("SELECT name FROM app.items ORDER BY id").unwrap();
        assert_eq!(names.rows.iter().map(|r| r[0].display()).collect::<Vec<_>>(), ["café", "B"]);
        assert!(e.run("SELECT @@TRANCOUNT").unwrap().rows[0][0].display() == "0");
    }

    #[test]
    #[ignore]
    fn live_sqlserver_bad_login_and_ssl_modes() {
        let mut cfg = ConnConfig::new(1, Driver::SqlServer);
        cfg.port = env("MSSQL_PORT", "14330").parse().unwrap();
        cfg.password = "wrong".into();
        let err = connect(&cfg).err().unwrap();
        assert!(err.contains("Login failed"), "{}", err);
        cfg.password = env("MSSQL_PASSWORD", "Tabula_Test_2026!");
        for ssl in SslPref::ALL {
            cfg.ssl = ssl;
            let mut e = connect(&cfg).unwrap();
            let rs = e.run("SELECT encrypt_option FROM sys.dm_exec_connections WHERE session_id = @@SPID").unwrap();
            assert_eq!(rs.text(0, 0), if ssl == SslPref::Disable { "FALSE" } else { "TRUE" }, "{:?}", ssl);
        }
        cfg.port = 1;
        assert!(connect(&cfg).is_err());
    }
}
