// PostgreSQL and the engines that speak its wire protocol: CockroachDB and Vertica. They share
// the client; catalog queries differ per flavour.

use std::time::Duration;

use super::{ddl_from_columns, sql_transaction, table_refs, Engine};
use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, Driver, ResultSet, SslPref, TableInfo, TableRef};

pub struct Postgres {
    client: postgres::Client,
    driver: Driver,
    version: String,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let mut pg = postgres::Config::new();
    let user = if cfg.user.trim().is_empty() { cfg.driver.default_user() } else { cfg.user.trim() };
    pg.host(cfg.host_or_local()).port(cfg.port_or_default()).user(user).connect_timeout(Duration::from_secs(10));
    // Vertica rejects unknown startup parameters.
    if cfg.driver != Driver::Vertica {
        pg.application_name("Tabula");
    }
    if !cfg.password.is_empty() {
        pg.password(&cfg.password);
    }
    let db = cfg.database.trim();
    if !db.is_empty() {
        pg.dbname(db);
    } else if cfg.driver == Driver::Cockroach {
        pg.dbname("defaultdb");
    }
    pg.ssl_mode(match cfg.ssl {
        SslPref::Disable => postgres::config::SslMode::Disable,
        SslPref::Prefer => postgres::config::SslMode::Prefer,
        SslPref::Require => postgres::config::SslMode::Require,
    });
    let tls = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .build()
        .map_err(|e| e.to_string())?;
    let client = pg.connect(postgres_native_tls::MakeTlsConnector::new(tls)).map_err(|e| {
        let msg = pg_error(e);
        // The PostgreSQL protocol can only send MD5 password hashes, not Vertica's SHA512 ones.
        if cfg.driver == Driver::Vertica && msg.contains("encryption algorithm MD5") {
            format!(
                "{}\n\nTabula signs in to Vertica with the PostgreSQL protocol, which can send only MD5 password \
                 hashes. Ask an administrator to run ALTER USER {} SECURITY_ALGORITHM 'MD5' IDENTIFIED BY \
                 '<password>', or to use another authentication method for this user.",
                msg, user
            )
        } else {
            msg
        }
    })?;
    let mut engine = Postgres { client, driver: cfg.driver, version: String::new() };
    if cfg.driver == Driver::Vertica {
        // Vertica sessions start without autocommit; edits outside apply() would be lost on close.
        engine.run("SET SESSION AUTOCOMMIT TO ON")?;
    }
    engine.version = engine.read_version();
    Ok(Box::new(engine))
}

impl Postgres {
    fn first(&mut self, sql: &str) -> String {
        self.run(sql).map(|rs| rs.text(0, 0)).unwrap_or_default()
    }

    fn read_version(&mut self) -> String {
        let label = self.driver.label();
        let full = self.first("SELECT version()");
        // The number after the engine's own name, e.g. "CockroachDB CCL v24.1.0 (…)".
        let after = |marker: &str| -> Option<String> {
            let i = full.find(marker)? + marker.len();
            full[i..].split_whitespace().next().map(|v| v.trim_start_matches('v').trim_end_matches(',').to_string())
        };
        let v = match self.driver {
            Driver::Postgres => Some(self.first("SHOW server_version")),
            Driver::Cockroach => after("CockroachDB CCL ").or_else(|| after("CockroachDB OSS ")),
            Driver::Vertica => after("Vertica Analytic Database "),
            _ => None,
        };
        let v = v.unwrap_or_default();
        let v = v.split_whitespace().next().unwrap_or("");
        format!("{} {}", label, v).trim().to_string()
    }

    fn pg_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let d = self.driver;
        let (s, t) = (d.quote_str(schema), d.quote_str(table));
        // CockroachDB lists its implicit `rowid` column as hidden.
        let hidden = if d == Driver::Cockroach { " AND c.is_hidden = 'NO'" } else { "" };
        let cols = self.run(&format!(
            "SELECT c.column_name, \
               CASE WHEN c.data_type IN ('USER-DEFINED','ARRAY') THEN c.udt_name \
                    WHEN c.character_maximum_length IS NOT NULL \
                      THEN c.data_type || '(' || CAST(c.character_maximum_length AS VARCHAR) || ')' \
                    WHEN c.data_type = 'numeric' AND c.numeric_precision IS NOT NULL \
                      THEN 'numeric(' || CAST(c.numeric_precision AS VARCHAR) || ',' \
                        || CAST(COALESCE(c.numeric_scale, 0) AS VARCHAR) || ')' \
                    ELSE c.data_type END, \
               c.is_nullable, c.column_default \
             FROM information_schema.columns c \
             WHERE c.table_schema = {} AND c.table_name = {}{} ORDER BY c.ordinal_position",
            s, t, hidden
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
        if info.columns.is_empty() {
            // Materialised views are not in information_schema.columns.
            if let Ok(mv) = self.run(&format!(
                "SELECT a.attname, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull \
                 FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = {} AND c.relname = {} AND a.attnum > 0 AND NOT a.attisdropped \
                 ORDER BY a.attnum",
                s, t
            )) {
                for i in 0..mv.rows.len() {
                    info.columns.push(ColumnInfo {
                        name: mv.text(i, 0),
                        ty: mv.text(i, 1),
                        nullable: mv.text(i, 2) == "t" || mv.text(i, 2) == "true",
                        ..Default::default()
                    });
                }
            }
        }
        let keys = self.run(&format!(
            "SELECT kcu.column_name, tc.constraint_type, ccu.table_name, ccu.column_name \
             FROM information_schema.table_constraints tc \
             JOIN information_schema.key_column_usage kcu \
               ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema \
              AND tc.table_name = kcu.table_name \
             LEFT JOIN information_schema.constraint_column_usage ccu \
               ON ccu.constraint_name = tc.constraint_name AND ccu.constraint_schema = tc.table_schema \
              AND tc.constraint_type = 'FOREIGN KEY' \
             WHERE tc.constraint_type IN ('PRIMARY KEY', 'FOREIGN KEY') \
               AND tc.table_schema = {} AND tc.table_name = {}",
            s, t
        ));
        if let Ok(keys) = keys {
            for i in 0..keys.rows.len() {
                let name = keys.text(i, 0);
                let Some(c) = info.columns.iter_mut().find(|c| c.name == name) else { continue };
                if keys.text(i, 1) == "PRIMARY KEY" {
                    c.pk = true;
                } else {
                    c.extra = format!("→ {}({})", keys.text(i, 2), keys.text(i, 3));
                }
            }
        }
        if let Ok(idx) = self.run(&format!(
            "SELECT indexname, indexdef FROM pg_indexes WHERE schemaname = {} AND tablename = {} ORDER BY indexname",
            s, t
        )) {
            for i in 0..idx.rows.len() {
                info.indexes.push((idx.text(i, 0), idx.text(i, 1)));
            }
        }
        info.ddl = self.pg_ddl(schema, table, &info);
        Ok(info)
    }

    /// Best-effort DDL: the server's own text where it has one, else rebuilt from the catalog.
    fn pg_ddl(&mut self, schema: &str, table: &str, info: &TableInfo) -> String {
        let d = self.driver;
        let (s, t, target) = (d.quote_str(schema), d.quote_str(table), d.qualified(schema, table));
        if d == Driver::Cockroach {
            // SHOW CREATE covers tables, views and materialised views, and already ends with ';'.
            let own = self.run(&format!("SHOW CREATE TABLE {}", target)).map(|rs| rs.text(0, 1)).unwrap_or_default();
            if !own.trim().is_empty() {
                return format!("{};", own.trim().trim_end_matches(';'));
            }
        }
        let view = self
            .run(&format!(
                "SELECT c.relkind, pg_get_viewdef(c.oid, true) FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = {} AND c.relname = {} AND c.relkind IN ('v','m')",
                s, t
            ))
            .unwrap_or_default();
        if !view.text(0, 1).is_empty() {
            let kind = if view.text(0, 0) == "m" { "MATERIALIZED VIEW" } else { "VIEW" };
            return format!("CREATE {} {} AS\n{};", kind, target, view.text(0, 1).trim().trim_end_matches(';'));
        }
        let mut ddl = ddl_from_columns(d, schema, table, &info.columns);
        // Foreign keys, unique and check constraints; their backing indexes are not repeated below.
        let cons = self
            .run(&format!(
                "SELECT con.conname, con.contype, pg_get_constraintdef(con.oid) FROM pg_constraint con \
                 JOIN pg_class c ON c.oid = con.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = {} AND c.relname = {} AND con.contype IN ('p','u','f','c') ORDER BY 1",
                s, t
            ))
            .unwrap_or_default();
        let mut constraint_names = Vec::new();
        for i in 0..cons.rows.len() {
            constraint_names.push(cons.text(i, 0));
            if cons.text(i, 1) != "p" {
                let name = d.quote_ident(&cons.text(i, 0));
                ddl.push_str(&format!("\n\nALTER TABLE {} ADD CONSTRAINT {} {};", target, name, cons.text(i, 2)));
            }
        }
        for (name, def) in &info.indexes {
            if !constraint_names.contains(name) {
                ddl.push_str(&format!("\n\n{};", def));
            }
        }
        ddl
    }

    fn vertica_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let d = self.driver;
        let (s, t) = (d.quote_str(schema), d.quote_str(table));
        let cols = self.run(&format!(
            "SELECT column_name, data_type, is_nullable, column_default, ordinal_position FROM v_catalog.columns \
             WHERE table_schema = {s} AND table_name = {t} \
             UNION ALL SELECT column_name, data_type, true, NULL, ordinal_position FROM v_catalog.view_columns \
             WHERE table_schema = {s} AND table_name = {t} ORDER BY ordinal_position"
        ))?;
        let mut info = TableInfo::default();
        for i in 0..cols.rows.len() {
            info.columns.push(ColumnInfo {
                name: cols.text(i, 0),
                ty: cols.text(i, 1),
                nullable: matches!(cols.text(i, 2).as_str(), "t" | "true"),
                default: cols.opt(i, 3),
                ..Default::default()
            });
        }
        if let Ok(pk) = self.run(&format!(
            "SELECT column_name FROM v_catalog.primary_keys WHERE table_schema = {s} AND table_name = {t}"
        )) {
            for i in 0..pk.rows.len() {
                let name = pk.text(i, 0);
                if let Some(c) = info.columns.iter_mut().find(|c| c.name == name) {
                    c.pk = true;
                }
            }
        }
        if let Ok(fk) = self.run(&format!(
            "SELECT column_name, reference_table_name, reference_column_name FROM v_catalog.foreign_keys \
             WHERE table_schema = {s} AND table_name = {t}"
        )) {
            for i in 0..fk.rows.len() {
                let name = fk.text(i, 0);
                if let Some(c) = info.columns.iter_mut().find(|c| c.name == name) {
                    c.extra = format!("→ {}({})", fk.text(i, 1), fk.text(i, 2));
                }
            }
        }
        let object = d.quote_str(&format!("{}.{}", schema, table));
        info.ddl = self
            .run(&format!("SELECT EXPORT_OBJECTS('', {}, false)", object))
            .map(|rs| rs.text(0, 0).trim().to_string())
            .unwrap_or_default();
        if info.ddl.is_empty() {
            info.ddl = ddl_from_columns(d, schema, table, &info.columns);
        }
        Ok(info)
    }
}

impl Engine for Postgres {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn run(&mut self, sql: &str) -> Result<ResultSet, String> {
        use postgres::SimpleQueryMessage;
        // The simple protocol sends every value as text. Describing the statement first gives the
        // column types, so numbers come back as numbers. Several statements in one string cannot
        // be described (and a failed describe would abort an open transaction), so skip those.
        // Vertica cannot describe either: the client looks types up in pg_catalog, which it lacks.
        let several = sql.trim().trim_end_matches(';').contains(';');
        let numeric: Vec<Option<bool>> = if several || self.driver == Driver::Vertica {
            Vec::new()
        } else {
            self.client
                .prepare(sql)
                .map(|st| st.columns().iter().map(|c| number_kind(c.type_())).collect())
                .unwrap_or_default()
        };
        let msgs = self.client.simple_query(sql).map_err(pg_error)?;
        let mut rs = ResultSet::default();
        for m in msgs {
            match m {
                SimpleQueryMessage::RowDescription(cols) => {
                    rs.columns = cols.iter().map(|c| c.name().to_string()).collect();
                }
                SimpleQueryMessage::Row(row) => {
                    if rs.columns.is_empty() {
                        rs.columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                    }
                    let kinds = if numeric.len() == row.len() { numeric.as_slice() } else { &[] };
                    rs.rows
                        .push((0..row.len()).map(|i| text_cell(row.get(i), kinds.get(i).copied().flatten())).collect());
                }
                SimpleQueryMessage::CommandComplete(n) => {
                    if rs.columns.is_empty() {
                        rs.affected = Some(n);
                    }
                }
                _ => {}
            }
        }
        // Vertica answers INSERT / UPDATE / DELETE with a one-row "OUTPUT" column holding the count.
        let query = ["SELECT", "WITH", "("].iter().any(|w| sql.trim_start().to_ascii_uppercase().starts_with(w));
        if self.driver == Driver::Vertica && rs.columns == ["OUTPUT"] && rs.rows.len() == 1 && !query {
            if let Ok(n) = rs.text(0, 0).parse() {
                return Ok(ResultSet { affected: Some(n), ..Default::default() });
            }
        }
        Ok(rs)
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        if self.driver == Driver::Vertica {
            let rs = self.run(
                "SELECT table_schema, table_name, 'TABLE' FROM v_catalog.tables \
                 UNION ALL SELECT table_schema, table_name, 'VIEW' FROM v_catalog.views \
                 WHERE NOT is_system_view ORDER BY 1, 2",
            )?;
            return Ok(table_refs(&rs));
        }
        let mut refs = table_refs(&self.run(
            "SELECT table_schema, table_name, table_type FROM information_schema.tables \
             WHERE table_schema NOT IN ('pg_catalog', 'information_schema', 'crdb_internal', 'pg_extension') \
             AND table_schema NOT LIKE 'pg_toast%' AND table_schema NOT LIKE 'pg_temp%' ORDER BY 1, 2",
        )?);
        // PostgreSQL leaves materialised views out of information_schema (CockroachDB lists them).
        if self.driver == Driver::Postgres {
            if let Ok(mv) = self.run("SELECT schemaname, matviewname, 'VIEW' FROM pg_matviews") {
                refs.extend(table_refs(&mv));
                refs.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
            }
        }
        Ok(refs)
    }

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        if self.driver == Driver::Vertica {
            self.vertica_info(schema, table)
        } else {
            self.pg_info(schema, table)
        }
    }

    fn apply(&mut self, statements: &[String]) -> Result<u64, String> {
        if self.driver != Driver::Vertica {
            return sql_transaction(self, "BEGIN", statements);
        }
        // With autocommit on, Vertica commits every statement even after BEGIN.
        self.run("SET SESSION AUTOCOMMIT TO OFF")?;
        let result = sql_transaction(self, "BEGIN", statements);
        self.run("SET SESSION AUTOCOMMIT TO ON")?;
        result
    }
}

/// Some(true) for integer columns, Some(false) for floating point, None for everything else.
fn number_kind(ty: &postgres::types::Type) -> Option<bool> {
    use postgres::types::Type;
    match *ty {
        Type::INT2 | Type::INT4 | Type::INT8 | Type::OID => Some(true),
        Type::FLOAT4 | Type::FLOAT8 => Some(false),
        _ => None,
    }
}

/// A grid cell from the text the server sent, parsed when the column is numeric.
fn text_cell(value: Option<&str>, integer: Option<bool>) -> Cell {
    let Some(s) = value else { return Cell::Null };
    match integer {
        Some(true) => s.parse().map_or_else(|_| Cell::Text(s.into()), Cell::Int),
        Some(false) => s.parse().map_or_else(|_| Cell::Text(s.into()), Cell::Real),
        None => Cell::Text(s.into()),
    }
}

fn pg_error(e: postgres::Error) -> String {
    if let Some(db) = e.as_db_error() {
        let mut s = format!("{}: {}", db.severity(), db.message());
        if let Some(d) = db.detail() {
            s.push_str(&format!("\n{}", d));
        }
        if let Some(h) = db.hint() {
            s.push_str(&format!("\nHint: {}", h));
        }
        s
    } else {
        // Walk the source chain: the top-level message is often just "error connecting to server".
        let mut msg = e.to_string();
        let mut src = std::error::Error::source(&e);
        while let Some(inner) = src {
            let text = inner.to_string();
            if !msg.contains(&text) {
                msg.push_str(": ");
                msg.push_str(&text);
            }
            src = inner.source();
        }
        msg
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{PageQuery, RelKind};

    #[test]
    fn text_cells() {
        assert_eq!(text_cell(None, Some(true)), Cell::Null);
        assert_eq!(text_cell(Some("42"), Some(true)), Cell::Int(42));
        assert_eq!(text_cell(Some("1.5"), Some(false)), Cell::Real(1.5));
        assert_eq!(text_cell(Some("12.30"), None), Cell::Text("12.30".into()));
        assert_eq!(text_cell(Some("x"), Some(true)), Cell::Text("x".into()));
    }

    /// A connection to a local test server; `TABULA_<prefix>_PORT` etc. override the defaults.
    fn live(driver: Driver, prefix: &str, port: u16, user: &str, password: &str, database: &str) -> ConnConfig {
        let var = |k: &str, d: &str| std::env::var(format!("TABULA_{}_{}", prefix, k)).unwrap_or_else(|_| d.into());
        let mut cfg = ConnConfig::new(1, driver);
        cfg.host = var("HOST", "127.0.0.1");
        cfg.port = var("PORT", &port.to_string()).parse().expect("port");
        cfg.user = var("USER", user);
        cfg.password = var("PASSWORD", password);
        cfg.database = var("DATABASE", database);
        cfg.ssl = SslPref::Disable;
        cfg
    }

    const SETUP: [&str; 9] = [
        "DROP SCHEMA IF EXISTS tabula_t CASCADE",
        "CREATE SCHEMA tabula_t",
        "CREATE TABLE tabula_t.users (id INT PRIMARY KEY, name VARCHAR(40) NOT NULL, score FLOAT8 DEFAULT 0)",
        "CREATE TABLE tabula_t.orders (id INT PRIMARY KEY, user_id INT REFERENCES tabula_t.users(id), \
         total NUMERIC(10,2))",
        "CREATE INDEX orders_user ON tabula_t.orders(user_id)",
        "CREATE VIEW tabula_t.big_orders AS SELECT * FROM tabula_t.orders WHERE total > 10",
        "INSERT INTO tabula_t.users VALUES (1, 'ann', 1.5), (2, 'bob', 2), (3, 'cy', 3)",
        "INSERT INTO tabula_t.orders VALUES (10, 1, 12.50), (11, 2, 3.25)",
        "CREATE MATERIALIZED VIEW tabula_t.order_totals AS \
         SELECT user_id, sum(total) AS total FROM tabula_t.orders GROUP BY user_id",
    ];

    /// The checklist every PostgreSQL-protocol server must pass.
    fn checklist(cfg: ConnConfig) {
        let mut db = connect(&cfg).unwrap_or_else(|e| panic!("connect: {e}"));
        let version = db.version();
        let label = cfg.driver.label();
        assert!(version.len() > label.len() + 1 && version.starts_with(label), "{version}");
        println!("{version}");
        for s in SETUP {
            db.run(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        }

        let rs =
            db.run("SELECT 1::INT8 AS a, 2.5::FLOAT8 AS b, 'x' AS c, NULL AS d, 12.30::NUMERIC(10,2) AS e").unwrap();
        assert_eq!(rs.columns, ["a", "b", "c", "d", "e"]);
        let want = [Cell::Int(1), Cell::Real(2.5), Cell::Text("x".into()), Cell::Null, Cell::Text("12.30".into())];
        assert_eq!(rs.rows, [want]);
        assert_eq!(db.run("UPDATE tabula_t.users SET score = score + 1 WHERE id < 3").unwrap().affected, Some(2));
        assert!(db.run("SELECT * FROM tabula_t.nope").unwrap_err().contains("nope"));

        let tables: Vec<(String, RelKind)> =
            db.tables().unwrap().into_iter().filter(|t| t.schema == "tabula_t").map(|t| (t.name, t.kind)).collect();
        let want = [
            ("big_orders", RelKind::View),
            ("order_totals", RelKind::View),
            ("orders", RelKind::Table),
            ("users", RelKind::Table),
        ];
        assert_eq!(tables, want.map(|(n, k)| (n.to_string(), k)));

        let info = db.table_info("tabula_t", "orders").unwrap();
        let cols: Vec<(&str, bool, bool)> = info.columns.iter().map(|c| (c.name.as_str(), c.nullable, c.pk)).collect();
        assert_eq!(cols, [("id", false, true), ("user_id", true, false), ("total", true, false)]);
        assert_eq!(info.columns[1].extra, "→ users(id)");
        assert_eq!(info.columns[2].ty, "numeric(10,2)");
        assert!(info.indexes.iter().any(|(n, d)| n == "orders_user" && d.contains("user_id")), "{:?}", info.indexes);
        assert!(info.ddl.starts_with("CREATE TABLE"), "{}", info.ddl);
        assert!(info.ddl.contains("FOREIGN KEY") && info.ddl.contains("orders_user"), "{}", info.ddl);
        assert!(info.ddl.ends_with(';') && !info.ddl.ends_with(";;"), "{}", info.ddl);
        let users = db.table_info("tabula_t", "users").unwrap();
        assert_eq!(users.columns[1].ty, "character varying(40)");
        assert!(users.columns[2].default.as_deref().is_some_and(|d| d.contains('0')), "{:?}", users.columns[2]);
        let view = db.table_info("tabula_t", "big_orders").unwrap();
        assert_eq!(view.columns.len(), 3);
        assert!(view.ddl.starts_with("CREATE VIEW"), "{}", view.ddl);
        let mv = db.table_info("tabula_t", "order_totals").unwrap();
        let names: Vec<&str> = mv.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["user_id", "total"]);
        assert!(mv.ddl.starts_with("CREATE MATERIALIZED VIEW"), "{}", mv.ddl);

        let q = PageQuery {
            schema: "tabula_t".into(),
            table: "users".into(),
            filter: Some("score > 0".into()),
            order: Some(("name".into(), false)),
            limit: 2,
            offset: 1,
        };
        let (select, count) = cfg.driver.page_sql(&q);
        let page = db.run(&select).unwrap();
        assert_eq!(page.columns, ["id", "name", "score"]);
        assert_eq!(
            page.rows,
            [
                [Cell::Int(2), Cell::Text("bob".into()), Cell::Real(3.0)],
                [Cell::Int(1), Cell::Text("ann".into()), Cell::Real(2.5)]
            ]
        );
        assert_eq!(db.run(&count).unwrap().rows, [[Cell::Int(3)]]);

        let ok = ["UPDATE tabula_t.users SET name = 'al' WHERE id = 1", "DELETE FROM tabula_t.users WHERE id = 3"];
        assert_eq!(db.apply(&ok.map(String::from)), Ok(2));
        let bad =
            ["UPDATE tabula_t.users SET name = 'zed' WHERE id = 2", "INSERT INTO tabula_t.users VALUES (1, 'dup', 0)"];
        assert!(db.apply(&bad.map(String::from)).is_err());
        assert_eq!(db.run("SELECT name FROM tabula_t.users WHERE id = 2").unwrap().text(0, 0), "bob");
        assert_eq!(db.run("SELECT count(*) FROM tabula_t.users").unwrap().rows, [[Cell::Int(2)]]);
        db.run("DROP SCHEMA tabula_t CASCADE").unwrap();
    }

    #[test]
    #[ignore = "needs PostgreSQL: docker run -d --name tabula-test-postgres -e POSTGRES_PASSWORD=tabula -p 55432:5432 postgres:17-alpine"]
    fn live_postgres() {
        checklist(live(Driver::Postgres, "PG", 55432, "postgres", "tabula", ""));
    }

    #[test]
    #[ignore = "needs CockroachDB: docker run -d --name tabula-test-cockroach -p 56257:26257 cockroachdb/cockroach start-single-node --insecure"]
    fn live_cockroach() {
        checklist(live(Driver::Cockroach, "CRDB", 56257, "root", "", ""));
    }

    #[test]
    #[ignore = "needs Vertica: docker run -d --name tabula-test-vertica -p 55433:5433 jbfavre/vertica"]
    fn live_vertica() {
        let cfg = live(Driver::Vertica, "VERTICA", 55433, "dbadmin", "", "docker");
        let mut db = connect(&cfg).unwrap_or_else(|e| panic!("connect: {e}"));
        let version = db.version();
        assert!(version.starts_with("Vertica ") && version.len() > 9, "{version}");
        println!("{version}");
        for s in [
            "DROP SCHEMA IF EXISTS tabula_t CASCADE",
            "CREATE SCHEMA tabula_t",
            "CREATE TABLE tabula_t.users (id INT PRIMARY KEY, name VARCHAR(40) NOT NULL, score FLOAT DEFAULT 0)",
            "CREATE TABLE tabula_t.orders (id INT PRIMARY KEY, user_id INT REFERENCES tabula_t.users(id), \
             total NUMERIC(10,2))",
            "CREATE VIEW tabula_t.big_orders AS SELECT * FROM tabula_t.orders WHERE total > 10",
            "INSERT INTO tabula_t.users SELECT 1, 'ann', 1.5 UNION ALL SELECT 2, 'bob', 2 UNION ALL SELECT 3, 'cy', 3",
            "INSERT INTO tabula_t.orders SELECT 10, 1, 12.50 UNION ALL SELECT 11, 2, 3.25",
        ] {
            db.run(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        }
        // Values stay text on Vertica (see `run`).
        let rs = db.run("SELECT 1 AS a, 2.5::FLOAT AS b, 'x' AS c, NULL AS d").unwrap();
        let text = |s: &str| Cell::Text(s.into());
        assert_eq!(rs.rows, [[text("1"), text("2.5"), text("x"), Cell::Null]]);
        assert_eq!(db.run("UPDATE tabula_t.users SET score = score + 1 WHERE id < 3").unwrap().affected, Some(2));

        let tables: Vec<(String, RelKind)> =
            db.tables().unwrap().into_iter().filter(|t| t.schema == "tabula_t").map(|t| (t.name, t.kind)).collect();
        let want = [("big_orders", RelKind::View), ("orders", RelKind::Table), ("users", RelKind::Table)];
        assert_eq!(tables, want.map(|(n, k)| (n.to_string(), k)));
        let info = db.table_info("tabula_t", "orders").unwrap();
        let cols: Vec<(&str, &str, bool)> =
            info.columns.iter().map(|c| (c.name.as_str(), c.ty.as_str(), c.pk)).collect();
        assert_eq!(cols, [("id", "int", true), ("user_id", "int", false), ("total", "numeric(10,2)", false)]);
        assert_eq!(info.columns[1].extra, "→ users(id)");
        assert!(info.ddl.contains("CREATE TABLE tabula_t.orders"), "{}", info.ddl);
        let view = db.table_info("tabula_t", "big_orders").unwrap();
        assert_eq!(view.columns.len(), 3);
        assert!(view.ddl.contains("VIEW tabula_t.big_orders AS"), "{}", view.ddl);

        let q = PageQuery {
            schema: "tabula_t".into(),
            table: "users".into(),
            filter: Some("score > 0".into()),
            order: Some(("name".into(), false)),
            limit: 2,
            offset: 1,
        };
        let (select, count) = cfg.driver.page_sql(&q);
        let names: Vec<String> = db.run(&select).unwrap().rows.iter().map(|r| r[1].display()).collect();
        assert_eq!(names, ["bob", "ann"]);
        assert_eq!(db.run(&count).unwrap().text(0, 0), "3");

        let ok = ["UPDATE tabula_t.users SET name = 'al' WHERE id = 1", "DELETE FROM tabula_t.users WHERE id = 3"];
        assert_eq!(db.apply(&ok.map(String::from)), Ok(2));
        let bad = ["UPDATE tabula_t.users SET name = 'zed' WHERE id = 2", "INSERT INTO tabula_t.nope VALUES (1)"];
        assert!(db.apply(&bad.map(String::from)).is_err());
        assert_eq!(db.run("SELECT name FROM tabula_t.users WHERE id = 2").unwrap().text(0, 0), "bob");
        // Changes outside apply() are committed: a second session sees them.
        db.run("UPDATE tabula_t.users SET score = 9 WHERE id = 2").unwrap();
        let mut other = connect(&cfg).unwrap();
        assert_eq!(other.run("SELECT score FROM tabula_t.users WHERE id = 2").unwrap().text(0, 0), "9");
        assert_eq!(other.run("SELECT name FROM tabula_t.users WHERE id = 1").unwrap().text(0, 0), "al");
        db.run("DROP SCHEMA tabula_t CASCADE").unwrap();
    }
}
