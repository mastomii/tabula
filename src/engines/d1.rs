// Cloudflare D1 over the Cloudflare REST API (`/accounts/{account}/d1/database/{id}/raw`).
// D1 is SQLite underneath, so tables and structure come from the shared SQLite helpers.

use serde_json::{json, Value};

use super::libsql::{sqlite_table_info, sqlite_tables};
use super::{blob_text, util, Engine};
use crate::db::Cell;
use crate::driver::{first_keyword, ConnConfig, Driver, ResultSet, TableInfo, TableRef};

const API: &str = "https://api.cloudflare.com/client/v4";

pub struct D1 {
    agent: ureq::Agent,
    /// `{API}/accounts/{account}/d1/database/{uuid}`
    base: String,
    token: String,
    version: String,
}

/// True for a database UUID such as `c3f1…-…`; anything else is taken as the database name.
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars()
            .enumerate()
            .all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let account = cfg.param("account_id").trim().to_string();
    let database = cfg.database.trim().to_string();
    let token = cfg.param("token").trim().to_string();
    if account.is_empty() {
        return Err("Enter the Cloudflare account ID (Dashboard → Workers & Pages → Account details).".into());
    }
    if database.is_empty() {
        return Err("Enter the D1 database name or ID.".into());
    }
    if token.is_empty() {
        return Err("Enter a Cloudflare API token with the D1 Read or D1 Edit permission.".into());
    }
    let mut db = D1 { agent: util::http(), base: String::new(), token, version: String::new() };
    let accounts = format!("{}/accounts/{}/d1/database", API, account);
    let uuid = if is_uuid(&database) { database.clone() } else { db.find_by_name(&accounts, &database)? };
    db.base = format!("{}/{}", accounts, uuid);
    // D1 refuses sqlite_version() ("not authorized to use function"), so a plain query checks
    // the token and the database.
    db.run("SELECT 1")?;
    db.version = "Cloudflare D1".into();
    Ok(Box::new(db))
}

/// A grid cell for a value of the `/raw` endpoint. BLOBs arrive as arrays of byte values.
fn decode(v: &Value) -> Cell {
    match v {
        Value::Null => Cell::Null,
        Value::Bool(b) => Cell::Int(*b as i64),
        Value::Number(n) => n.as_i64().map(Cell::Int).or_else(|| n.as_f64().map(Cell::Real)).unwrap_or(Cell::Null),
        Value::String(s) => Cell::Text(s.clone()),
        Value::Array(a) => {
            let bytes: Vec<u8> = a.iter().filter_map(|b| b.as_u64()).map(|b| b as u8).collect();
            Cell::Text(blob_text(&bytes))
        }
        Value::Object(_) => Cell::Text(v.to_string()),
    }
}

/// The message of a Cloudflare error envelope: `{"errors": [{"code": 7500, "message": "…"}]}`.
fn api_error(resp: &Value) -> String {
    resp["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["message"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// One result set from the `result` array of a `/raw` call: the last statement that returned
/// columns, or (when none did) the total of rows changed.
fn result_set(resp: &Value) -> ResultSet {
    let results = resp["result"].as_array().cloned().unwrap_or_default();
    let mut rs = ResultSet::default();
    let with_rows = results.iter().rev().find(|r| r["results"]["columns"].as_array().is_some_and(|c| !c.is_empty()));
    match with_rows {
        Some(r) => {
            let res = &r["results"];
            rs.columns =
                res["columns"].as_array().into_iter().flatten().map(|c| c.as_str().unwrap_or("").into()).collect();
            for row in res["rows"].as_array().into_iter().flatten().filter_map(Value::as_array) {
                rs.rows.push(row.iter().map(decode).collect());
            }
        }
        None => rs.affected = Some(results.iter().map(|r| r["meta"]["changes"].as_u64().unwrap_or(0)).sum()),
    }
    rs
}

impl D1 {
    fn find_by_name(&self, accounts: &str, name: &str) -> Result<String, String> {
        let resp: Value = self
            .agent
            .get(accounts)
            .query("name", name)
            .query("per_page", "100")
            .set("Authorization", &format!("Bearer {}", self.token))
            .call()
            .map_err(util::http_error)?
            .into_json()
            .map_err(|e| format!("Unexpected response from Cloudflare: {}", e))?;
        resp["result"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|d| d["name"].as_str() == Some(name))
            .and_then(|d| d["uuid"].as_str())
            .map(String::from)
            .ok_or_else(|| format!("No D1 database named \"{}\" in this account", name))
    }

    /// Send SQL (one statement or several separated by `;`) to the `/raw` endpoint.
    fn query(&self, sql: &str) -> Result<Value, String> {
        let resp: Value = self
            .agent
            .post(&format!("{}/raw", self.base))
            .set("Authorization", &format!("Bearer {}", self.token))
            .send_json(json!({ "sql": sql }))
            .map_err(util::http_error)?
            .into_json()
            .map_err(|e| format!("Unexpected response from Cloudflare: {}", e))?;
        if resp["success"] == false {
            let msg = api_error(&resp);
            return Err(if msg.is_empty() { "Cloudflare reported an error".into() } else { msg });
        }
        Ok(resp)
    }
}

impl Engine for D1 {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn run(&mut self, sql: &str) -> Result<ResultSet, String> {
        // Every request is its own connection, so BEGIN … COMMIT cannot span two of them.
        if matches!(first_keyword(sql).as_str(), "BEGIN" | "COMMIT" | "END" | "ROLLBACK" | "SAVEPOINT" | "RELEASE") {
            return Err("D1 does not run BEGIN / COMMIT over its HTTP API. Statements sent together \
                        in one run are applied as a single batch instead."
                .into());
        }
        Ok(result_set(&self.query(sql)?))
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        sqlite_tables(self)
    }

    fn table_info(&mut self, _schema: &str, table: &str) -> Result<TableInfo, String> {
        sqlite_table_info(self, Driver::D1, table)
    }

    /// Grid edits go in one request: D1 runs the statements of a request as one batch, rolled
    /// back as a whole when one of them fails.
    fn apply(&mut self, statements: &[String]) -> Result<u64, String> {
        if statements.is_empty() {
            return Ok(0);
        }
        let sql = statements.iter().map(|s| s.trim().trim_end_matches(';')).collect::<Vec<_>>().join(";\n");
        let resp = self.query(&sql)?;
        Ok(resp["result"].as_array().into_iter().flatten().map(|r| r["meta"]["changes"].as_u64().unwrap_or(0)).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::PageQuery;

    #[test]
    fn recognises_uuids() {
        assert!(is_uuid("c3f1a2b4-0d1e-4f5a-9b8c-7d6e5f4a3b2c"));
        assert!(!is_uuid("prod-db"));
        assert!(!is_uuid("c3f1a2b4-0d1e-4f5a-9b8c-7d6e5f4a3b2x"));
    }

    #[test]
    fn decodes_raw_results() {
        let resp = json!({
            "success": true,
            "result": [
                { "results": { "columns": [], "rows": [] }, "meta": { "changes": 2 } },
                { "results": { "columns": ["id", "name", "score", "data", "gone"],
                               "rows": [[1, "Ada", 9.5, [104, 105], null]] }, "meta": { "changes": 0 } }
            ]
        });
        let rs = result_set(&resp);
        assert_eq!(rs.columns, ["id", "name", "score", "data", "gone"]);
        assert!(matches!(rs.rows[0][0], Cell::Int(1)));
        assert!(matches!(&rs.rows[0][1], Cell::Text(s) if s == "Ada"));
        assert!(matches!(rs.rows[0][2], Cell::Real(f) if f == 9.5));
        assert!(matches!(&rs.rows[0][3], Cell::Text(s) if s == "hi"));
        assert!(matches!(rs.rows[0][4], Cell::Null));
        let writes = json!({ "result": [{ "results": {}, "meta": { "changes": 2 } }, { "meta": { "changes": 3 } }] });
        assert_eq!(result_set(&writes).affected, Some(5));
    }

    #[test]
    fn reads_api_errors() {
        let resp =
            json!({ "success": false, "errors": [{ "code": 7500, "message": "no such table: x: SQLITE_ERROR" }] });
        assert_eq!(api_error(&resp), "no such table: x: SQLITE_ERROR");
    }

    /// A config for the database named by `D1_ACCOUNT_ID`, `D1_DATABASE` (name or ID) and `D1_TOKEN`.
    fn live() -> ConnConfig {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {}", k));
        let mut cfg = ConnConfig::new(1, Driver::D1);
        cfg.params.insert("account_id".into(), var("D1_ACCOUNT_ID"));
        cfg.params.insert("token".into(), var("D1_TOKEN"));
        cfg.database = var("D1_DATABASE");
        cfg
    }

    #[test]
    #[ignore = "needs a Cloudflare D1 database: D1_ACCOUNT_ID, D1_DATABASE, D1_TOKEN"]
    fn live_roundtrip() {
        let mut db = connect(&live()).expect("connect");
        assert!(db.version().starts_with("Cloudflare D1"), "{}", db.version());
        let t = "tabula_test_d1";
        db.run(&format!("DROP TABLE IF EXISTS {}", t)).unwrap();
        db.run(&format!(
            "CREATE TABLE {} (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL, data BLOB, \
             parent INTEGER REFERENCES {}(id))",
            t, t
        ))
        .unwrap();
        db.run(&format!("CREATE INDEX {}_name ON {}(name)", t, t)).unwrap();
        let ins = db.run(&format!(
            "INSERT INTO {} (id, name, score, data) VALUES (1, 'Ada', 9.5, x'6869'), (2, 'Bob', NULL, NULL)",
            t
        ));
        assert_eq!(ins.unwrap().affected, Some(2));

        let tables = db.tables().unwrap();
        assert!(tables.iter().any(|r| r.name == t), "{:?}", tables.iter().map(|r| &r.name).collect::<Vec<_>>());
        assert!(!tables.iter().any(|r| r.name.starts_with("_cf_")));

        let info = db.table_info("main", t).unwrap();
        assert_eq!(info.columns.len(), 5);
        assert!(info.columns[0].pk);
        assert!(!info.columns[1].nullable);
        assert!(info.indexes.iter().any(|(n, _)| n == &format!("{}_name", t)));
        assert_eq!(info.columns[4].extra, format!("→ {}(id)", t));
        assert!(info.ddl.contains("CREATE TABLE"), "{}", info.ddl);

        let q = PageQuery {
            schema: "main".into(),
            table: t.into(),
            order: Some(("id".into(), false)),
            limit: 1,
            offset: 1,
            ..Default::default()
        };
        let (select, count) = Driver::D1.page_sql(&q);
        let page = db.run(&select).unwrap();
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.text(0, 1), "Bob");
        assert_eq!(db.run(&count).unwrap().text(0, 0), "2");
        let blob = db.run(&format!("SELECT data FROM {} WHERE id = 1", t)).unwrap();
        assert_eq!(blob.text(0, 0), "hi");

        assert!(db.run("BEGIN").is_err());
        assert!(db.run("SELECT * FROM no_such_table_here").unwrap_err().contains("no_such_table_here"));

        // A failing statement rolls back the whole batch.
        let bad = [
            format!("UPDATE {} SET name = 'Changed' WHERE id = 1", t),
            format!("INSERT INTO {} (id, name) VALUES (1, 'dup')", t),
        ];
        assert!(db.apply(&bad).unwrap_err().contains("UNIQUE"));
        let after = db.run(&format!("SELECT name FROM {} WHERE id = 1", t)).unwrap();
        assert_eq!(after.text(0, 0), "Ada", "a failed batch must not leave half its changes");

        let ok = [format!("UPDATE {} SET score = 1 WHERE id = 2", t), format!("DELETE FROM {} WHERE id = 1", t)];
        assert_eq!(db.apply(&ok).unwrap(), 2);
        db.run(&format!("DROP TABLE {}", t)).unwrap();
    }

    #[test]
    #[ignore = "needs D1_ACCOUNT_ID and D1_DATABASE"]
    fn live_bad_token() {
        let mut cfg = live();
        cfg.params.insert("token".into(), "not-a-real-token".into());
        assert!(connect(&cfg).is_err());
    }
}
