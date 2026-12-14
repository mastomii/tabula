// Remote libSQL (Turso, sqld) over the Hrana HTTP protocol. Local libSQL files go to `sqlite.rs`.

use base64::Engine as _;
use serde_json::{json, Value};

use super::{blob_text, sql_transaction, util, Engine};
use crate::db::Cell;
use crate::driver::{first_keyword, ColumnInfo, ConnConfig, Driver, ResultSet, TableInfo, TableRef};

pub struct LibSql {
    agent: ureq::Agent,
    base: String,
    token: String,
    /// The open stream while a transaction is running, so BEGIN … COMMIT share one connection.
    baton: Option<String>,
    version: String,
}

/// The HTTP base URL for what the user typed: `libsql://` and `wss://` mean HTTPS, `ws://` means HTTP.
fn base_url(path: &str) -> String {
    let path = path.trim().trim_end_matches('/');
    let rest = path.split_once("://").map(|(_, r)| r).unwrap_or(path);
    let scheme = match path.split_once("://").map(|(s, _)| s) {
        Some("http") | Some("ws") => "http",
        _ => "https",
    };
    format!("{}://{}", scheme, rest)
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let mut db = LibSql {
        agent: util::http(),
        base: base_url(&cfg.path),
        token: cfg.param("token").into(),
        baton: None,
        version: String::new(),
    };
    db.run("SELECT 1")?;
    // sqld reports its version at /version; other servers may not.
    let reported = db.agent.get(&format!("{}/version", db.base)).call().ok().and_then(|r| r.into_string().ok());
    db.version = match reported.map(|v| v.trim().to_string()).filter(|v| !v.is_empty() && v.len() < 40) {
        Some(v) => format!("libSQL {}", v.trim_start_matches("sqld").trim()).trim().to_string(),
        None => "libSQL".into(),
    };
    Ok(Box::new(db))
}

/// A grid cell for a Hrana value: `{"type": "integer", "value": "42"}`.
fn decode(v: &Value) -> Cell {
    match v["type"].as_str() {
        Some("integer") => {
            let s = v["value"].as_str().unwrap_or("");
            s.parse().map(Cell::Int).unwrap_or_else(|_| Cell::Text(s.to_string()))
        }
        Some("float") => v["value"].as_f64().map(Cell::Real).unwrap_or(Cell::Null),
        Some("text") => Cell::Text(v["value"].as_str().unwrap_or("").to_string()),
        Some("blob") => {
            let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
                .decode(v["base64"].as_str().unwrap_or("").trim_end_matches('='))
                .unwrap_or_default();
            Cell::Text(blob_text(&bytes))
        }
        _ => Cell::Null,
    }
}

impl Engine for LibSql {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn run(&mut self, sql: &str) -> Result<ResultSet, String> {
        // A transaction keeps its stream open until COMMIT / ROLLBACK; everything else closes it.
        let kw = first_keyword(sql);
        let in_tx = self.baton.is_some();
        let keep = kw == "BEGIN" || (in_tx && !matches!(kw.as_str(), "COMMIT" | "END" | "ROLLBACK"));
        let mut requests = vec![json!({ "type": "execute", "stmt": { "sql": sql } })];
        if !keep {
            requests.push(json!({ "type": "close" }));
        }
        let mut req = self.agent.post(&format!("{}/v2/pipeline", self.base));
        if !self.token.is_empty() {
            req = req.set("Authorization", &format!("Bearer {}", self.token));
        }
        let sent = req.send_json(json!({ "baton": self.baton.take(), "requests": requests }));
        let resp: Value = sent
            .map_err(|e| match (in_tx, util::http_error(e)) {
                (true, msg) => format!("{} (the open transaction was lost)", msg),
                (false, msg) => msg,
            })?
            .into_json()
            .map_err(|e| format!("Unexpected response from the server: {}", e))?;
        if keep {
            self.baton = resp["baton"].as_str().map(String::from);
        }
        let first = &resp["results"][0];
        if first["type"] == "error" {
            return Err(first["error"]["message"].as_str().unwrap_or("The server reported an error").to_string());
        }
        let result = &first["response"]["result"];
        let mut rs = ResultSet::default();
        rs.columns =
            result["cols"].as_array().into_iter().flatten().map(|c| c["name"].as_str().unwrap_or("").into()).collect();
        for row in result["rows"].as_array().into_iter().flatten().filter_map(Value::as_array) {
            rs.rows.push(row.iter().map(decode).collect());
        }
        if rs.columns.is_empty() {
            rs.affected = Some(result["affected_row_count"].as_u64().unwrap_or(0));
        }
        Ok(rs)
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        sqlite_tables(self)
    }

    fn table_info(&mut self, _schema: &str, table: &str) -> Result<TableInfo, String> {
        sqlite_table_info(self, Driver::LibSql, table)
    }

    fn apply(&mut self, statements: &[String]) -> Result<u64, String> {
        sql_transaction(self, "BEGIN", statements)
    }
}

/// Tables and views of a SQLite-flavoured server, through `sqlite_master`.
pub(super) fn sqlite_tables(e: &mut dyn Engine) -> Result<Vec<TableRef>, String> {
    let rs = e.run(
        "SELECT 'main', name, type FROM sqlite_master WHERE type IN ('table','view') \
         AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' AND name NOT LIKE '\\_cf\\_%' ESCAPE '\\' \
         AND name NOT LIKE 'libsql\\_%' ESCAPE '\\' ORDER BY name",
    )?;
    Ok(super::table_refs(&rs))
}

/// Columns, foreign keys, indexes and DDL of a table, through PRAGMAs and `sqlite_master`.
pub(super) fn sqlite_table_info(e: &mut dyn Engine, driver: Driver, table: &str) -> Result<TableInfo, String> {
    let qt = driver.quote_str(table);
    let cols = e.run(&format!("PRAGMA table_info({})", qt))?;
    let mut info = TableInfo::default();
    for i in 0..cols.rows.len() {
        info.columns.push(ColumnInfo {
            name: cols.text(i, 1),
            ty: cols.text(i, 2),
            // An INTEGER PRIMARY KEY is the rowid and can never be NULL, whatever the pragma says.
            nullable: cols.text(i, 3) == "0" && cols.text(i, 5) == "0",
            default: cols.opt(i, 4),
            pk: cols.text(i, 5) != "0",
            extra: String::new(),
        });
    }
    // Foreign keys only decorate the columns, so a server that refuses the pragma is not an error.
    if let Ok(fks) = e.run(&format!("PRAGMA foreign_key_list({})", qt)) {
        for i in 0..fks.rows.len() {
            let from = fks.text(i, 3);
            if let Some(c) = info.columns.iter_mut().find(|c| c.name == from) {
                c.extra = format!("→ {}({})", fks.text(i, 2), fks.text(i, 4));
            }
        }
    }
    let idx = e.run(&format!(
        "SELECT name, COALESCE(sql, '(automatic)') FROM sqlite_master \
         WHERE type = 'index' AND tbl_name = {} ORDER BY name",
        qt
    ))?;
    for i in 0..idx.rows.len() {
        info.indexes.push((idx.text(i, 0), idx.text(i, 1)));
    }
    info.ddl = e.run(&format!("SELECT sql FROM sqlite_master WHERE name = {}", qt))?.text(0, 0);
    for (_, def) in &info.indexes {
        if def.starts_with("CREATE") {
            info.ddl.push_str(";\n\n");
            info.ddl.push_str(def);
        }
    }
    if !info.ddl.is_empty() {
        info.ddl.push(';');
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_urls() {
        assert_eq!(base_url("libsql://db-org.turso.io"), "https://db-org.turso.io");
        assert_eq!(base_url(" https://x.turso.io/ "), "https://x.turso.io");
        assert_eq!(base_url("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
        assert_eq!(base_url("ws://localhost:8080/"), "http://localhost:8080");
        assert_eq!(base_url("wss://x.turso.io"), "https://x.turso.io");
    }

    #[test]
    fn decodes_hrana_values() {
        assert!(matches!(decode(&json!({"type": "integer", "value": "-42"})), Cell::Int(-42)));
        assert!(matches!(decode(&json!({"type": "float", "value": 1.5})), Cell::Real(f) if f == 1.5));
        assert!(matches!(decode(&json!({"type": "text", "value": "hi"})), Cell::Text(s) if s == "hi"));
        assert!(matches!(decode(&json!({"type": "blob", "base64": "aGk="})), Cell::Text(s) if s == "hi"));
        assert!(matches!(decode(&json!({"type": "blob", "base64": "AP8"})), Cell::Text(s) if s == "0x00FF"));
        assert!(matches!(decode(&json!({"type": "null"})), Cell::Null));
    }

    fn live(token: &str) -> Result<Box<dyn Engine>, String> {
        let port = std::env::var("LIBSQL_PORT").unwrap_or_else(|_| "18080".into());
        let mut cfg = ConnConfig::new(1, Driver::LibSql);
        cfg.path = format!("http://127.0.0.1:{}", port);
        if !token.is_empty() {
            cfg.params.insert("token".into(), token.into());
        }
        connect(&cfg)
    }

    #[test]
    #[ignore = "needs the tabula-test-libsql container (sqld, no auth)"]
    fn live_roundtrip() {
        let mut e = live("").unwrap();
        assert!(e.version().starts_with("libSQL"), "{}", e.version());
        println!("version: {}", e.version());
        e.run("DROP TABLE IF EXISTS tabula_child").unwrap();
        e.run("DROP TABLE IF EXISTS tabula_t").unwrap();
        e.run("DROP VIEW IF EXISTS tabula_v").unwrap();
        e.run("CREATE TABLE tabula_t (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT 'x', score REAL, data BLOB)")
            .unwrap();
        e.run("CREATE TABLE tabula_child (id INTEGER PRIMARY KEY, t_id INTEGER REFERENCES tabula_t(id))").unwrap();
        e.run("CREATE INDEX tabula_idx ON tabula_t(name)").unwrap();
        e.run("CREATE VIEW tabula_v AS SELECT id FROM tabula_t").unwrap();
        let ins = e
            .run("INSERT INTO tabula_t (id, name, score, data) VALUES (1,'a',1.5,x'00ff'), (2,'b',NULL,NULL), (3,'c',3,x'6869')")
            .unwrap();
        assert_eq!(ins.affected, Some(3));

        let t = e.tables().unwrap();
        let names: Vec<_> = t.iter().map(|r| (r.name.as_str(), r.kind)).collect();
        assert!(names.contains(&("tabula_t", crate::driver::RelKind::Table)), "{:?}", names);
        assert!(names.contains(&("tabula_v", crate::driver::RelKind::View)));
        assert!(t.iter().all(|r| !r.name.starts_with("sqlite_")));

        let info = e.table_info("main", "tabula_t").unwrap();
        assert_eq!(info.columns.len(), 4);
        assert!(info.columns[0].pk && !info.columns[0].nullable);
        assert_eq!(info.columns[1].default.as_deref(), Some("'x'"));
        assert!(info.indexes.iter().any(|(n, _)| n == "tabula_idx"));
        assert!(info.ddl.starts_with("CREATE TABLE tabula_t"), "{}", info.ddl);
        let child = e.table_info("main", "tabula_child").unwrap();
        assert_eq!(child.columns[1].extra, "→ tabula_t(id)");

        let rs = e.run("SELECT id, name, score, data FROM tabula_t ORDER BY id").unwrap();
        assert_eq!(rs.columns, ["id", "name", "score", "data"]);
        assert!(matches!(rs.rows[0][0], Cell::Int(1)));
        assert!(matches!(rs.rows[0][2], Cell::Real(f) if f == 1.5));
        assert!(matches!(&rs.rows[0][3], Cell::Text(s) if s == "0x00FF"));
        assert!(matches!(rs.rows[1][2], Cell::Null));
        assert!(matches!(&rs.rows[2][3], Cell::Text(s) if s == "hi"));
        let big = e.run("SELECT 9223372036854775807").unwrap();
        assert!(matches!(big.rows[0][0], Cell::Int(i64::MAX)));

        let q = crate::driver::PageQuery {
            schema: "main".into(),
            table: "tabula_t".into(),
            order: Some(("id".into(), false)),
            limit: 2,
            offset: 1,
            ..Default::default()
        };
        let (select, count) = Driver::LibSql.page_sql(&q);
        let page = e.run(&select).unwrap();
        assert_eq!((page.text(0, 0), page.text(1, 0)), ("2".to_string(), "1".to_string()));
        assert_eq!(e.run(&count).unwrap().text(0, 0), "3");
        assert!(e.run("SELEC 1").unwrap_err().to_lowercase().contains("syntax error"));

        // apply: all or nothing, in one stream.
        let ok = e
            .apply(&["UPDATE tabula_t SET name = 'z' WHERE id = 1".into(), "DELETE FROM tabula_t WHERE id = 2".into()])
            .unwrap();
        assert_eq!(ok, 2);
        let bad = e.apply(&[
            "UPDATE tabula_t SET name = 'q' WHERE id = 1".into(),
            "INSERT INTO tabula_t (id) VALUES (1)".into(),
        ]);
        assert!(bad.unwrap_err().contains("UNIQUE"));
        let after = e.run("SELECT name FROM tabula_t WHERE id = 1").unwrap();
        assert_eq!(after.text(0, 0), "z", "the failed batch must roll back");
        assert_eq!(e.run("SELECT COUNT(*) FROM tabula_t").unwrap().text(0, 0), "2");

        for s in ["DROP VIEW tabula_v", "DROP TABLE tabula_child", "DROP TABLE tabula_t"] {
            e.run(s).unwrap();
        }
    }

    #[test]
    #[ignore = "needs a sqld container started with auth (see report); LIBSQL_AUTH_PORT, LIBSQL_TOKEN"]
    fn live_auth() {
        let port = std::env::var("LIBSQL_AUTH_PORT").unwrap_or_else(|_| "18081".into());
        let mut cfg = ConnConfig::new(1, Driver::LibSql);
        cfg.path = format!("http://127.0.0.1:{}", port);
        let err = connect(&cfg).err().expect("no token must fail");
        assert!(err.contains("401") || err.to_lowercase().contains("auth"), "{}", err);
        cfg.params.insert("token".into(), std::env::var("LIBSQL_TOKEN").unwrap_or_default());
        assert!(connect(&cfg).is_ok());
    }
}
