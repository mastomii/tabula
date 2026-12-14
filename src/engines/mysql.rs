// MySQL and MariaDB through the mysql crate.

use std::time::Duration;

use mysql::consts::ColumnType;
use mysql::prelude::Queryable;

use super::{blob_text, sql_transaction, table_refs, Engine};
use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, Driver, ResultSet, SslPref, TableInfo, TableRef};

pub struct MySql {
    conn: mysql::Conn,
    driver: Driver,
    version: String,
    /// The database chosen in the connection (may be empty: then every database is listed).
    database: String,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let mut opts = mysql::OptsBuilder::new()
        .ip_or_hostname(Some(cfg.host_or_local().to_string()))
        .tcp_port(cfg.port_or_default())
        .user(Some(cfg.user.trim().to_string()))
        .pass(if cfg.password.is_empty() { None } else { Some(cfg.password.clone()) })
        .tcp_connect_timeout(Some(Duration::from_secs(10)))
        .prefer_socket(false);
    if !cfg.database.trim().is_empty() {
        opts = opts.db_name(Some(cfg.database.trim().to_string()));
    }
    if cfg.ssl != SslPref::Disable {
        opts = opts.ssl_opts(Some(
            mysql::SslOpts::default().with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true),
        ));
    }
    let mut conn = match mysql::Conn::new(opts.clone()) {
        Ok(c) => c,
        // "Prefer" falls back to a plain connection when the server has no TLS.
        Err(e) if cfg.ssl == SslPref::Prefer => {
            mysql::Conn::new(opts.ssl_opts(None::<mysql::SslOpts>)).map_err(|e2| format!("{} (TLS: {})", e2, e))?
        }
        Err(e) => return Err(e.to_string()),
    };
    let raw: String = conn.query_first("SELECT VERSION()").ok().flatten().unwrap_or_default();
    let flavour = if raw.to_lowercase().contains("mariadb") { "MariaDB" } else { "MySQL" };
    Ok(Box::new(MySql {
        conn,
        driver: cfg.driver,
        version: format!("{} {}", flavour, raw.split('-').next().unwrap_or("")),
        database: cfg.database.trim().to_string(),
    }))
}

impl Engine for MySql {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn run(&mut self, sql: &str) -> Result<ResultSet, String> {
        let mut result = self.conn.query_iter(sql).map_err(|e| e.to_string())?;
        let mut rs = ResultSet::default();
        let mut affected = 0u64;
        while let Some(set) = result.iter() {
            let names: Vec<String> = set.columns().as_ref().iter().map(|c| c.name_str().to_string()).collect();
            let kinds: Vec<Option<bool>> =
                set.columns().as_ref().iter().map(|c| number_kind(c.column_type())).collect();
            affected += set.affected_rows();
            let keep = rs.columns.is_empty() && !names.is_empty();
            for row in set {
                let row = row.map_err(|e| e.to_string())?;
                // Only the first result set with columns is shown; the rest are drained.
                if !keep {
                    continue;
                }
                rs.rows.push(
                    (0..row.len())
                        .map(|i| match row.as_ref(i) {
                            None | Some(mysql::Value::NULL) => Cell::Null,
                            Some(mysql::Value::Bytes(b)) => bytes_cell(b, kinds.get(i).copied().flatten()),
                            Some(mysql::Value::Int(n)) => Cell::Int(*n),
                            Some(mysql::Value::UInt(n)) => {
                                i64::try_from(*n).map_or(Cell::Text(n.to_string()), Cell::Int)
                            }
                            Some(mysql::Value::Float(f)) => Cell::Real(*f as f64),
                            Some(mysql::Value::Double(f)) => Cell::Real(*f),
                            Some(other) => Cell::Text(other.as_sql(true).trim_matches('\'').to_string()),
                        })
                        .collect(),
                );
            }
            if keep {
                rs.columns = names;
            }
        }
        if rs.columns.is_empty() {
            rs.affected = Some(affected);
        }
        Ok(rs)
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let scope = if self.database.is_empty() {
            "TABLE_SCHEMA NOT IN ('mysql','information_schema','performance_schema','sys')".to_string()
        } else {
            format!("TABLE_SCHEMA = {}", self.driver.quote_str(&self.database))
        };
        let sql = format!(
            "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE {} ORDER BY 1, 2",
            scope
        );
        Ok(table_refs(&self.run(&sql)?))
    }

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let d = self.driver;
        let (s, t) = (d.quote_str(schema), d.quote_str(table));
        let cols = self.run(&format!(
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY, EXTRA \
             FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {} \
             ORDER BY ORDINAL_POSITION",
            s, t
        ))?;
        // MariaDB reports "no default" as the text NULL (a NULL string default would be 'NULL').
        let mariadb = self.version.starts_with("MariaDB");
        let mut info = TableInfo::default();
        for i in 0..cols.rows.len() {
            info.columns.push(ColumnInfo {
                name: cols.text(i, 0),
                ty: cols.text(i, 1),
                nullable: cols.text(i, 2) == "YES",
                default: cols.opt(i, 3).filter(|v| !(mariadb && v == "NULL")),
                pk: cols.text(i, 4) == "PRI",
                extra: cols.text(i, 5),
            });
        }
        if let Ok(fk) = self.run(&format!(
            "SELECT COLUMN_NAME, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME FROM information_schema.KEY_COLUMN_USAGE \
             WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {} AND REFERENCED_TABLE_NAME IS NOT NULL",
            s, t
        )) {
            for i in 0..fk.rows.len() {
                let name = fk.text(i, 0);
                if let Some(c) = info.columns.iter_mut().find(|c| c.name == name) {
                    let link = format!("→ {}({})", fk.text(i, 1), fk.text(i, 2));
                    c.extra = if c.extra.is_empty() { link } else { format!("{} {}", c.extra, link) };
                }
            }
        }
        if let Ok(idx) = self.run(&format!(
            "SELECT INDEX_NAME, CONCAT(IF(NON_UNIQUE = 0, 'UNIQUE ', ''), INDEX_TYPE, ' (', \
               GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX SEPARATOR ', '), ')') \
             FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {} \
             GROUP BY INDEX_NAME, NON_UNIQUE, INDEX_TYPE ORDER BY INDEX_NAME",
            s, t
        )) {
            for i in 0..idx.rows.len() {
                info.indexes.push((idx.text(i, 0), idx.text(i, 1)));
            }
        }
        if let Ok(ddl) = self.run(&format!("SHOW CREATE TABLE {}", d.qualified(schema, table))) {
            info.ddl = ddl.text(0, 1);
            if !info.ddl.is_empty() {
                info.ddl.push(';');
            }
        }
        Ok(info)
    }

    fn apply(&mut self, statements: &[String]) -> Result<u64, String> {
        sql_transaction(self, "START TRANSACTION", statements)
    }
}

/// Some(true) for integer columns, Some(false) for floating point, None for everything else.
fn number_kind(ty: ColumnType) -> Option<bool> {
    match ty {
        ColumnType::MYSQL_TYPE_TINY
        | ColumnType::MYSQL_TYPE_SHORT
        | ColumnType::MYSQL_TYPE_INT24
        | ColumnType::MYSQL_TYPE_LONG
        | ColumnType::MYSQL_TYPE_LONGLONG
        | ColumnType::MYSQL_TYPE_YEAR => Some(true),
        ColumnType::MYSQL_TYPE_FLOAT | ColumnType::MYSQL_TYPE_DOUBLE => Some(false),
        _ => None,
    }
}

/// A grid cell for a value sent as text: numbers are parsed (unsigned values past i64 stay text).
fn bytes_cell(b: &[u8], integer: Option<bool>) -> Cell {
    let s = std::str::from_utf8(b).unwrap_or_default();
    match integer {
        Some(true) => s.parse().map_or_else(|_| Cell::Text(blob_text(b)), Cell::Int),
        Some(false) => s.parse().map_or_else(|_| Cell::Text(blob_text(b)), Cell::Real),
        None => Cell::Text(blob_text(b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{PageQuery, RelKind};

    #[test]
    fn bytes_cells() {
        assert_eq!(bytes_cell(b"42", Some(true)), Cell::Int(42));
        assert_eq!(bytes_cell(b"18446744073709551615", Some(true)), Cell::Text("18446744073709551615".into()));
        assert_eq!(bytes_cell(b"1.5", Some(false)), Cell::Real(1.5));
        assert_eq!(bytes_cell(b"12.30", None), Cell::Text("12.30".into()));
    }

    /// A connection to a local test server; `TABULA_<prefix>_PORT` etc. override the defaults.
    fn live(driver: Driver, prefix: &str, port: u16) -> ConnConfig {
        let var = |k: &str, d: &str| std::env::var(format!("TABULA_{}_{}", prefix, k)).unwrap_or_else(|_| d.into());
        let mut cfg = ConnConfig::new(1, driver);
        cfg.host = var("HOST", "127.0.0.1");
        cfg.port = var("PORT", &port.to_string()).parse().expect("port");
        cfg.user = var("USER", "root");
        cfg.password = var("PASSWORD", "tabula");
        cfg.database = var("DATABASE", "tabula_t");
        cfg
    }

    /// The checklist for MySQL and MariaDB servers; `flavour` is the expected version prefix.
    fn checklist(mut cfg: ConnConfig, flavour: &str) {
        let database = std::mem::take(&mut cfg.database);
        // Without TLS first: on a fresh server MySQL 8's caching_sha2_password then needs a full
        // authentication (RSA key exchange) instead of its cache.
        let plain = ConnConfig { ssl: SslPref::Disable, ..cfg.clone() };
        let mut db = connect(&plain).unwrap_or_else(|e| panic!("connect without TLS: {e}"));
        assert_eq!(db.run("SELECT 1").unwrap().rows, [[Cell::Int(1)]]);
        let mut db = connect(&cfg).unwrap_or_else(|e| panic!("connect: {e}"));
        for s in [format!("DROP DATABASE IF EXISTS {}", database), format!("CREATE DATABASE {}", database)] {
            db.run(&s).unwrap_or_else(|e| panic!("{s}: {e}"));
        }
        cfg.database = database.clone();
        let mut db = connect(&cfg).unwrap_or_else(|e| panic!("connect: {e}"));
        let version = db.version();
        assert!(version.starts_with(flavour) && version.len() > flavour.len() + 1, "{version}");
        assert!(!version.contains("-"), "{version}");
        println!("{version}");
        for s in [
            "CREATE TABLE users (id INT PRIMARY KEY, name VARCHAR(40) NOT NULL, score DOUBLE DEFAULT 0, note TEXT)",
            "CREATE TABLE orders (id INT PRIMARY KEY AUTO_INCREMENT, user_id INT, total DECIMAL(10,2), \
             big BIGINT UNSIGNED, CONSTRAINT fk_user FOREIGN KEY (user_id) REFERENCES users(id), \
             INDEX orders_user (user_id))",
            "CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 10",
            "INSERT INTO users VALUES (1, 'ann', 1.5, NULL), (2, 'bob', 2, NULL), (3, 'cy', 3, NULL)",
            "INSERT INTO orders VALUES (10, 1, 12.50, 18446744073709551615), (11, 2, 3.25, 5)",
        ] {
            db.run(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        }

        let rs = db.run("SELECT id, total, big, CAST(1.5 AS DOUBLE) AS d, NULL AS n FROM orders ORDER BY id").unwrap();
        assert_eq!(rs.columns, ["id", "total", "big", "d", "n"]);
        let text = |s: &str| Cell::Text(s.into());
        assert_eq!(
            rs.rows,
            [
                [Cell::Int(10), text("12.50"), text("18446744073709551615"), Cell::Real(1.5), Cell::Null],
                [Cell::Int(11), text("3.25"), Cell::Int(5), Cell::Real(1.5), Cell::Null]
            ]
        );
        assert_eq!(db.run("UPDATE users SET score = score + 1 WHERE id < 3").unwrap().affected, Some(2));
        assert!(db.run("SELECT * FROM nope").unwrap_err().contains("nope"));

        let tables: Vec<(String, String, RelKind)> =
            db.tables().unwrap().into_iter().map(|t| (t.schema, t.name, t.kind)).collect();
        let want = [("big_orders", RelKind::View), ("orders", RelKind::Table), ("users", RelKind::Table)];
        assert_eq!(tables, want.map(|(n, k)| (database.clone(), n.to_string(), k)));

        let info = db.table_info(&database, "orders").unwrap();
        let cols: Vec<(&str, bool, bool)> = info.columns.iter().map(|c| (c.name.as_str(), c.nullable, c.pk)).collect();
        assert_eq!(cols, [("id", false, true), ("user_id", true, false), ("total", true, false), ("big", true, false)]);
        assert_eq!(info.columns[0].extra, "auto_increment");
        assert_eq!(info.columns[1].extra, "→ users(id)");
        assert_eq!(info.columns[2].ty, "decimal(10,2)");
        assert_eq!(info.columns[1].default, None);
        let idx: Vec<&str> = info.indexes.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(idx, ["orders_user", "PRIMARY"]);
        assert!(info.ddl.starts_with("CREATE TABLE `orders`") && info.ddl.contains("FOREIGN KEY"), "{}", info.ddl);
        let users = db.table_info(&database, "users").unwrap();
        assert_eq!(users.columns[2].default.as_deref(), Some("0"));
        assert_eq!(users.columns[3].default, None);
        let view = db.table_info(&database, "big_orders").unwrap();
        assert_eq!(view.columns.len(), 4);
        assert!(view.ddl.contains("VIEW `big_orders`"), "{}", view.ddl);

        let q = PageQuery {
            schema: database.clone(),
            table: "users".into(),
            filter: Some("score > 0".into()),
            order: Some(("name".into(), false)),
            limit: 2,
            offset: 1,
        };
        let (select, count) = cfg.driver.page_sql(&q);
        let page = db.run(&select).unwrap();
        assert_eq!(page.columns, ["id", "name", "score", "note"]);
        assert_eq!(
            page.rows,
            [
                [Cell::Int(2), text("bob"), Cell::Real(3.0), Cell::Null],
                [Cell::Int(1), text("ann"), Cell::Real(2.5), Cell::Null]
            ]
        );
        assert_eq!(db.run(&count).unwrap().rows, [[Cell::Int(3)]]);

        let ok = ["UPDATE users SET name = 'al' WHERE id = 1", "DELETE FROM users WHERE id = 3"];
        assert_eq!(db.apply(&ok.map(String::from)), Ok(2));
        let bad = ["UPDATE users SET name = 'zed' WHERE id = 2", "INSERT INTO users VALUES (1, 'dup', 0, NULL)"];
        assert!(db.apply(&bad.map(String::from)).is_err());
        assert_eq!(db.run("SELECT name FROM users WHERE id = 2").unwrap().text(0, 0), "bob");
        assert_eq!(db.run("SELECT COUNT(*) FROM users").unwrap().rows, [[Cell::Int(2)]]);
        db.run(&format!("DROP DATABASE {}", database)).unwrap();
    }

    #[test]
    #[ignore = "needs MySQL: docker run -d --name tabula-test-mysql -e MYSQL_ROOT_PASSWORD=tabula -p 53306:3306 mysql:8.4"]
    fn live_mysql() {
        checklist(live(Driver::MySql, "MYSQL", 53306), "MySQL ");
    }

    #[test]
    #[ignore = "needs MariaDB: docker run -d --name tabula-test-mariadb -e MARIADB_ROOT_PASSWORD=tabula -p 53307:3306 mariadb:11"]
    fn live_mariadb() {
        checklist(live(Driver::MariaDb, "MARIADB", 53307), "MariaDB ");
    }
}
