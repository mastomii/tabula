// InfluxDB through the v1 HTTP API (`/query`), which InfluxDB 2.x also offers for compatibility.

use std::collections::BTreeSet;

use serde_json::Value;

use super::{json_cell, util, Engine};
use crate::db::Cell;
use crate::driver::{first_keyword, ColumnInfo, ConnConfig, PageQuery, RelKind, ResultSet, TableInfo, TableRef};

pub struct InfluxDb {
    agent: ureq::Agent,
    base: String,
    user: String,
    password: String,
    token: String,
    /// The database from the connection form; empty lists every database.
    database: String,
    version: String,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let mut db = InfluxDb {
        agent: util::http(),
        base: format!("{}://{}:{}", util::scheme(cfg), cfg.host_or_local(), cfg.port_or_default()),
        user: cfg.user.trim().into(),
        password: cfg.password.clone(),
        token: cfg.param("token").into(),
        database: cfg.database.trim().into(),
        version: String::new(),
    };
    let ping = db.agent.get(&format!("{}/ping", db.base)).call().map_err(util::http_error)?;
    let number = ping.header("X-Influxdb-Version").ok_or("The server did not answer like InfluxDB")?;
    db.version = format!("InfluxDB {}", number.trim_start_matches('v'));
    // /ping needs no credentials, so check them with a real query.
    match db.database.clone().as_str() {
        "" => db.query("SHOW DATABASES", None)?,
        d => db.query("SHOW MEASUREMENTS LIMIT 1", Some(d))?,
    };
    Ok(Box::new(db))
}

impl InfluxDb {
    /// Run InfluxQL and return one entry per statement; an error in any of them fails the call.
    fn query(&self, q: &str, db: Option<&str>) -> Result<Vec<Value>, String> {
        let read = matches!(first_keyword(q).as_str(), "SELECT" | "SHOW") && !q.to_uppercase().contains(" INTO ");
        let url = format!("{}/query", self.base);
        let mut req = if read { self.agent.get(&url) } else { self.agent.post(&url) }.query("q", q);
        if let Some(db) = db.or(Some(self.database.as_str()).filter(|d| !d.is_empty())) {
            req = req.query("db", db);
        }
        if !self.token.is_empty() {
            req = req.set("Authorization", &format!("Token {}", self.token));
        } else if !self.user.is_empty() {
            req = req.query("u", &self.user).query("p", &self.password);
        }
        let body: Value = if read { req.call() } else { req.send_string("") }
            .map_err(util::http_error)?
            .into_json()
            .map_err(|e| format!("Unexpected response from the server: {}", e))?;
        if let Some(e) = body["error"].as_str() {
            return Err(e.to_string());
        }
        let results = body["results"].as_array().cloned().unwrap_or_default();
        match results.iter().find_map(|r| r["error"].as_str()) {
            Some(e) => Err(e.to_string()),
            None => Ok(results),
        }
    }

    /// Names (the first column) from a SHOW statement.
    fn names(&self, q: &str, db: Option<&str>) -> Result<Vec<String>, String> {
        let rs = series_rows(&self.query(q, db)?);
        Ok((0..rs.rows.len()).map(|i| rs.text(i, 0)).collect())
    }
}

/// The rows of a statement's series. Several series, or tagged ones, get leading `name` / tag columns.
fn series_rows(results: &[Value]) -> ResultSet {
    let series: Vec<&Value> = results.iter().flat_map(|r| r["series"].as_array().into_iter().flatten()).collect();
    let mut rs = ResultSet::default();
    let Some(first) = series.first() else { return rs };
    let tag_keys: BTreeSet<&str> = series
        .iter()
        .flat_map(|s| s["tags"].as_object().into_iter().flat_map(|t| t.keys().map(String::as_str)))
        .collect();
    let named = series.len() > 1;
    if named {
        rs.columns.push("name".into());
    }
    rs.columns.extend(tag_keys.iter().map(|k| k.to_string()));
    rs.columns.extend(first["columns"].as_array().into_iter().flatten().map(|c| c.as_str().unwrap_or("").to_string()));
    for s in &series {
        let mut lead = Vec::new();
        if named {
            lead.push(s.get("name").map(json_cell).unwrap_or(Cell::Null));
        }
        lead.extend(tag_keys.iter().map(|k| s["tags"].get(*k).map(json_cell).unwrap_or(Cell::Null)));
        for row in s["values"].as_array().into_iter().flatten().filter_map(Value::as_array) {
            rs.rows.push(lead.iter().cloned().chain(row.iter().map(json_cell)).collect());
        }
    }
    rs
}

impl Engine for InfluxDb {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn run(&mut self, q: &str) -> Result<ResultSet, String> {
        let results = self.query(q.trim().trim_end_matches(';'), None)?;
        let mut rs = series_rows(&results);
        if !rs.has_rows() && first_keyword(q) != "SELECT" && first_keyword(q) != "SHOW" {
            rs.affected = Some(0);
        }
        Ok(rs)
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let databases = match self.database.as_str() {
            "" => self.names("SHOW DATABASES", None)?.into_iter().filter(|d| d != "_internal").collect(),
            d => vec![d.to_string()],
        };
        let mut tables = Vec::new();
        for db in databases {
            for name in self.names("SHOW MEASUREMENTS", Some(&db))? {
                tables.push(TableRef { schema: db.clone(), name, kind: RelKind::Table });
            }
        }
        tables.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
        Ok(tables)
    }

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let m = crate::driver::Driver::InfluxDb.quote_ident(table);
        let tags = self.names(&format!("SHOW TAG KEYS FROM {}", m), Some(schema))?;
        let fields = series_rows(&self.query(&format!("SHOW FIELD KEYS FROM {}", m), Some(schema))?);
        let mut info = TableInfo::default();
        info.columns.push(ColumnInfo {
            name: "time".into(),
            ty: "timestamp".into(),
            extra: "time".into(),
            ..Default::default()
        });
        for t in &tags {
            info.columns.push(ColumnInfo {
                name: t.clone(),
                ty: "string".into(),
                nullable: true,
                extra: "tag".into(),
                ..Default::default()
            });
            info.indexes.push((t.clone(), "tag (indexed)".into()));
        }
        for i in 0..fields.rows.len() {
            // A field written with several types shows up once per type: keep the first.
            if !info.columns.iter().any(|c| c.name == fields.text(i, 0)) {
                info.columns.push(ColumnInfo {
                    name: fields.text(i, 0),
                    ty: fields.text(i, 1),
                    nullable: true,
                    extra: "field".into(),
                    ..Default::default()
                });
            }
        }
        let list = |extra: &str| {
            let items: Vec<String> =
                info.columns.iter().filter(|c| c.extra == extra).map(|c| format!("{} ({})", c.name, c.ty)).collect();
            items.join(", ")
        };
        info.ddl = format!(
            "-- InfluxDB has no DDL: a measurement exists once points are written to it.\n\
             -- database: {}\n-- measurement: {}\n-- tags: {}\n-- fields: {}",
            schema,
            table,
            tags.join(", "),
            list("field")
        );
        Ok(info)
    }

    fn browse(&mut self, q: &PageQuery) -> Result<(ResultSet, Option<u64>), String> {
        let m = crate::driver::Driver::InfluxDb.quote_ident(&q.table);
        // InfluxQL can only order by time.
        let order = match &q.order {
            Some((c, asc)) if c == "time" => format!(" ORDER BY time {}", if *asc { "ASC" } else { "DESC" }),
            _ => String::new(),
        };
        let page = self
            .query(&format!("SELECT * FROM {}{} LIMIT {} OFFSET {}", m, order, q.limit, q.offset), Some(&q.schema))?;
        // COUNT(*) counts every field separately; with several fields the point count is not known exactly.
        let count = series_rows(&self.query(&format!("SELECT COUNT(*) FROM {}", m), Some(&q.schema))?);
        let total = match count.rows.first() {
            Some(row) if row.len() == 2 => row[1].display().parse().ok(),
            _ => None,
        };
        Ok((series_rows(&page), total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{Driver, SslPref};
    use serde_json::json;

    #[test]
    fn renders_tagged_series() {
        let results = vec![json!({"statement_id": 0, "series": [
            {"name": "cpu", "tags": {"host": "a"}, "columns": ["time", "mean"], "values": [["2024-01-01T00:00:00Z", 1.5]]},
            {"name": "cpu", "tags": {"host": "b"}, "columns": ["time", "mean"], "values": [["2024-01-01T00:00:00Z", 2]]}
        ]})];
        let rs = series_rows(&results);
        assert_eq!(rs.columns, ["name", "host", "time", "mean"]);
        assert_eq!(rs.rows.len(), 2);
        assert_eq!(rs.text(1, 1), "b");
        assert!(matches!(rs.rows[0][3], Cell::Real(f) if f == 1.5));
        assert!(matches!(rs.rows[1][3], Cell::Int(2)));
    }

    #[test]
    fn single_plain_series_has_no_extra_columns() {
        let results = vec![json!({"series": [{"name": "databases", "columns": ["name"], "values": [["a"], ["b"]]}]})];
        let rs = series_rows(&results);
        assert_eq!(rs.columns, ["name"]);
        assert_eq!(rs.rows.len(), 2);
        assert!(series_rows(&[json!({"statement_id": 0})]).columns.is_empty());
    }

    fn live() -> Result<Box<dyn Engine>, String> {
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        let mut cfg = ConnConfig::new(1, Driver::InfluxDb);
        cfg.port = env("INFLUX_PORT", "18086").parse().unwrap_or(18086);
        cfg.ssl = SslPref::Disable;
        connect(&cfg)
    }

    #[test]
    #[ignore = "needs the tabula-test-influx container (influxdb:1.8-alpine, no auth)"]
    fn live_roundtrip() {
        let mut e = live().unwrap();
        assert!(e.version().starts_with("InfluxDB 1."), "{}", e.version());
        e.run("DROP DATABASE tabula_t").unwrap();
        assert_eq!(e.run("CREATE DATABASE tabula_t").unwrap().affected, Some(0));
        let lines = "cpu,host=a,region=eu usage=0.5,cores=4i 1700000000000000000\n\
                     cpu,host=b,region=us usage=0.7,cores=8i 1700000060000000000\n\
                     cpu,host=a,region=eu usage=0.9,cores=4i 1700000120000000000\n\
                     mem free=10i 1700000000000000000";
        util::http()
            .post(&format!(
                "http://127.0.0.1:{}/write?db=tabula_t",
                std::env::var("INFLUX_PORT").unwrap_or("18086".into())
            ))
            .send_string(lines)
            .unwrap();

        let t = e.tables().unwrap();
        let mine: Vec<_> = t.iter().filter(|r| r.schema == "tabula_t").map(|r| r.name.as_str()).collect();
        assert_eq!(mine, ["cpu", "mem"]);
        assert!(t.iter().all(|r| r.schema != "_internal"));

        let info = e.table_info("tabula_t", "cpu").unwrap();
        let cols: Vec<_> = info.columns.iter().map(|c| (c.name.as_str(), c.ty.as_str())).collect();
        assert_eq!(
            cols,
            [("time", "timestamp"), ("host", "string"), ("region", "string"), ("cores", "integer"), ("usage", "float")]
        );
        assert_eq!(info.indexes.len(), 2);

        let q = PageQuery { schema: "tabula_t".into(), table: "cpu".into(), limit: 2, offset: 1, ..Default::default() };
        let (rs, total) = e.browse(&q).unwrap();
        assert_eq!(rs.columns[0], "time");
        assert_eq!(rs.rows.len(), 2);
        assert_eq!(rs.text(0, 0), "2023-11-14T22:14:20Z");
        // Two fields: the exact point count is unknown.
        assert_eq!(total, None);
        let (rs, _) = e.browse(&PageQuery { order: Some(("time".into(), false)), limit: 1, offset: 0, ..q }).unwrap();
        assert_eq!(rs.text(0, 0), "2023-11-14T22:15:20Z");
        let (_, total) = e
            .browse(&PageQuery { schema: "tabula_t".into(), table: "mem".into(), limit: 10, ..Default::default() })
            .unwrap();
        assert_eq!(total, Some(1));

        let rs = e.run("SELECT MEAN(usage) FROM tabula_t..cpu GROUP BY host").unwrap();
        assert_eq!(rs.columns, ["name", "host", "time", "mean"]);
        assert_eq!(rs.rows.len(), 2);
        assert!(e.run("SELEC nope").unwrap_err().contains("error parsing query"));
        e.run("DROP DATABASE tabula_t").unwrap();
    }

    /// Needs a second container started with INFLUXDB_HTTP_AUTH_ENABLED=true and an admin user.
    #[test]
    #[ignore = "needs tabula-test-influx-auth on INFLUX_AUTH_PORT (default 18087), admin/tabulapw"]
    fn live_auth() {
        let port: u16 = std::env::var("INFLUX_AUTH_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(18087);
        let mut cfg = ConnConfig::new(1, Driver::InfluxDb);
        cfg.port = port;
        cfg.ssl = SslPref::Disable;
        let err = connect(&cfg).err().expect("anonymous must fail");
        assert!(err.contains("401"), "{}", err);
        cfg.user = "admin".into();
        cfg.password = "tabulapw".into();
        let e = connect(&cfg).expect("admin must connect");
        assert!(e.version().starts_with("InfluxDB 1."));
        cfg.password = "wrong".into();
        assert!(connect(&cfg).is_err());
    }

    /// InfluxDB 2.x through the v1 compatibility API, with a token and a DBRP mapping for bucket `tb`.
    #[test]
    #[ignore = "needs tabula-test-influx2 on INFLUX2_PORT (default 18088), token tabula-token, bucket tb with points in cpu"]
    fn live_v2_token() {
        let mut cfg = ConnConfig::new(1, Driver::InfluxDb);
        cfg.port = std::env::var("INFLUX2_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(18088);
        cfg.ssl = SslPref::Disable;
        cfg.database = "tb".into();
        cfg.params.insert("token".into(), "wrong".into());
        assert!(connect(&cfg).is_err());
        cfg.params.insert("token".into(), "tabula-token".into());
        let mut e = connect(&cfg).unwrap();
        assert!(e.version().starts_with("InfluxDB 2."), "{}", e.version());
        let t = e.tables().unwrap();
        assert_eq!((t[0].schema.as_str(), t[0].name.as_str()), ("tb", "cpu"));
        let q = PageQuery { schema: "tb".into(), table: "cpu".into(), limit: 10, ..Default::default() };
        let (rs, total) = e.browse(&q).unwrap();
        assert_eq!(rs.rows.len(), 2);
        assert_eq!(total, None);
    }
}
