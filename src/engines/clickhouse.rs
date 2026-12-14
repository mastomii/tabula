// ClickHouse through its HTTP interface (port 8123), reading results as JSONCompact.

use std::io::Read;

use serde_json::Value;

use super::{json_cell, table_refs, util, Engine};
use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, Driver, ResultSet, TableInfo, TableRef};

pub struct ClickHouse {
    agent: ureq::Agent,
    url: String,
    user: String,
    password: String,
    database: String,
    version: String,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let user = cfg.user.trim();
    let mut ch = ClickHouse {
        agent: util::http(),
        url: format!("{}://{}:{}/", util::scheme(cfg), cfg.host_or_local(), cfg.port_or_default()),
        user: if user.is_empty() { "default".into() } else { user.into() },
        password: cfg.password.clone(),
        database: cfg.database.trim().to_string(),
        version: String::new(),
    };
    let rs = ch.run("SELECT version()")?;
    ch.version = format!("ClickHouse {}", rs.text(0, 0));
    Ok(Box::new(ch))
}

impl ClickHouse {
    /// POST a statement. Returns the body and the `written_rows` of the X-ClickHouse-Summary header.
    fn post(&self, sql: &str) -> Result<(String, Option<u64>), String> {
        let mut req = self
            .agent
            .post(&self.url)
            .set("X-ClickHouse-User", &self.user)
            .query("default_format", "JSONCompact")
            // Keep 64-bit integers and decimals exact: they arrive as strings.
            .query("output_format_json_quote_64bit_integers", "1")
            .query("output_format_json_quote_decimals", "1");
        if !self.password.is_empty() {
            req = req.set("X-ClickHouse-Key", &self.password);
        }
        if !self.database.is_empty() {
            req = req.query("database", &self.database);
        }
        let resp = req.send_string(sql).map_err(util::http_error)?;
        let written = resp
            .header("X-ClickHouse-Summary")
            .and_then(|h| serde_json::from_str::<Value>(h).ok())
            .and_then(|v| v.get("written_rows")?.as_str()?.parse().ok());
        let mut body = String::new();
        resp.into_reader().read_to_string(&mut body).map_err(|e| e.to_string())?;
        Ok((body, written))
    }
}

/// A grid cell for a value of the given ClickHouse type (JSONCompact quotes 64-bit integers).
fn cell(ty: &str, v: &Value) -> Cell {
    let base = ty.trim_start_matches("LowCardinality(").trim_start_matches("Nullable(");
    match v {
        Value::String(s) if base.starts_with("Int") || base.starts_with("UInt") => {
            s.parse().map(Cell::Int).unwrap_or_else(|_| Cell::Text(s.clone()))
        }
        _ => json_cell(v),
    }
}

/// A result set from a JSONCompact body. Output in any other format becomes one text column.
fn parse(body: &str) -> ResultSet {
    let json: Option<Value> = serde_json::from_str(body).ok();
    let (Some(meta), Some(data)) =
        (json.as_ref().and_then(|j| j.get("meta")?.as_array()), json.as_ref().and_then(|j| j.get("data")?.as_array()))
    else {
        return ResultSet {
            columns: vec!["result".into()],
            rows: body.lines().map(|l| vec![Cell::Text(l.to_string())]).collect(),
            ..Default::default()
        };
    };
    let types: Vec<&str> = meta.iter().map(|m| m.get("type").and_then(Value::as_str).unwrap_or("")).collect();
    ResultSet {
        columns: meta.iter().map(|m| m.get("name").and_then(Value::as_str).unwrap_or("").to_string()).collect(),
        rows: data
            .iter()
            .filter_map(Value::as_array)
            .map(|row| row.iter().zip(&types).map(|(v, t)| cell(t, v)).collect())
            .collect(),
        ..Default::default()
    }
}

impl Engine for ClickHouse {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn run(&mut self, sql: &str) -> Result<ResultSet, String> {
        let (body, written) = self.post(sql)?;
        if body.trim().is_empty() {
            return Ok(ResultSet { affected: Some(written.unwrap_or(0)), ..Default::default() });
        }
        Ok(parse(&body))
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let rs = self.run(
            "SELECT database, name, engine FROM system.tables \
             WHERE is_temporary = 0 AND database NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema') \
             ORDER BY database, name",
        )?;
        Ok(table_refs(&rs))
    }

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let d = Driver::ClickHouse;
        let (db, tbl) = (d.quote_str(schema), d.quote_str(table));
        let cols = self.run(&format!(
            "SELECT name, type, default_kind, default_expression, is_in_primary_key, is_in_sorting_key, \
             is_in_partition_key, comment FROM system.columns WHERE database = {} AND table = {} ORDER BY position",
            db, tbl
        ))?;
        let mut info = TableInfo::default();
        for i in 0..cols.rows.len() {
            let ty = cols.text(i, 1);
            let flag = |col: usize, label: &'static str| (cols.text(i, col) == "1").then_some(label);
            let extra: Vec<String> = [
                Some(cols.text(i, 2)).filter(|k| !k.is_empty()),
                flag(5, "sorting key").map(String::from),
                flag(6, "partition key").map(String::from),
                Some(cols.text(i, 7)).filter(|c| !c.is_empty()),
            ]
            .into_iter()
            .flatten()
            .collect();
            info.columns.push(ColumnInfo {
                nullable: ty.starts_with("Nullable(") || ty.starts_with("LowCardinality(Nullable("),
                ty,
                name: cols.text(i, 0),
                default: cols.opt(i, 3).filter(|e| !e.is_empty()),
                pk: cols.text(i, 4) == "1",
                extra: extra.join(", "),
            });
        }
        let idx = self.run(&format!(
            "SELECT name, type, expr, granularity FROM system.data_skipping_indices \
             WHERE database = {} AND table = {} ORDER BY name",
            db, tbl
        ))?;
        for i in 0..idx.rows.len() {
            info.indexes.push((
                idx.text(i, 0),
                format!("{} ({}) GRANULARITY {}", idx.text(i, 1), idx.text(i, 2), idx.text(i, 3)),
            ));
        }
        info.ddl = self.run(&format!("SHOW CREATE TABLE {}", d.qualified(schema, table)))?.text(0, 0);
        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{PageQuery, SslPref};

    #[test]
    fn parses_jsoncompact_types() {
        let body = r#"{"meta":[{"name":"a","type":"UInt8"},{"name":"b","type":"Nullable(Int64)"},
            {"name":"c","type":"UInt64"},{"name":"d","type":"Float64"},{"name":"e","type":"Decimal(10,2)"},
            {"name":"f","type":"Array(Int32)"},{"name":"g","type":"Nullable(String)"}],
            "data":[[1,"-5","18446744073709551615",1.5,"12.30",[1,2],null]],"rows":1}"#;
        let rs = parse(body);
        assert_eq!(rs.columns, ["a", "b", "c", "d", "e", "f", "g"]);
        let row = &rs.rows[0];
        assert!(matches!(row[0], Cell::Int(1)));
        assert!(matches!(row[1], Cell::Int(-5)));
        assert!(matches!(&row[2], Cell::Text(s) if s == "18446744073709551615"));
        assert!(matches!(row[3], Cell::Real(f) if f == 1.5));
        assert!(matches!(&row[4], Cell::Text(s) if s == "12.30"));
        assert!(matches!(&row[5], Cell::Text(s) if s == "[1,2]"));
        assert!(matches!(row[6], Cell::Null));
    }

    #[test]
    fn other_formats_become_text_lines() {
        let rs = parse("1\t2\n3\t4\n");
        assert_eq!(rs.columns, ["result"]);
        assert_eq!(rs.rows.len(), 2);
    }

    fn live() -> Box<dyn Engine> {
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        let mut cfg = ConnConfig::new(1, Driver::ClickHouse);
        cfg.port = env("CH_PORT", "18123").parse().unwrap_or(18123);
        cfg.user = env("CH_USER", "tabula");
        cfg.password = env("CH_PASSWORD", "tabulapw");
        cfg.ssl = SslPref::Disable;
        connect(&cfg).expect("connect to the ClickHouse test container (docker: tabula-test-clickhouse)")
    }

    #[test]
    #[ignore = "needs the tabula-test-clickhouse container"]
    fn live_roundtrip() {
        let mut e = live();
        assert!(e.version().starts_with("ClickHouse "), "{}", e.version());
        e.run("DROP DATABASE IF EXISTS tabula_t").unwrap();
        assert_eq!(e.run("CREATE DATABASE tabula_t").unwrap().affected, Some(0));
        e.run(
            "CREATE TABLE tabula_t.items (id UInt64, name Nullable(String), price Decimal(10,2), score Float64, \
             tags Array(String), at DateTime, INDEX ix_name name TYPE bloom_filter GRANULARITY 1) \
             ENGINE = MergeTree ORDER BY id",
        )
        .unwrap();
        e.run("CREATE VIEW tabula_t.v AS SELECT id FROM tabula_t.items").unwrap();
        let ins = e
            .run(
                "INSERT INTO tabula_t.items VALUES (1,'a',1.50,2.5,['x','y'],'2024-01-02 03:04:05'), \
                 (2,NULL,2.25,3.5,[],'2024-01-03 03:04:05'), (3,'c',3,4,['z'],'2024-01-04 03:04:05')",
            )
            .unwrap();
        assert_eq!(ins.affected, Some(3));

        let t = e.tables().unwrap();
        let names: Vec<_> = t.iter().filter(|r| r.schema == "tabula_t").map(|r| (r.name.as_str(), r.kind)).collect();
        assert_eq!(names, [("items", crate::driver::RelKind::Table), ("v", crate::driver::RelKind::View)]);
        assert!(t.iter().all(|r| r.schema != "system"));

        let info = e.table_info("tabula_t", "items").unwrap();
        assert_eq!(info.columns.len(), 6);
        assert!(info.columns[0].pk && info.columns[0].ty == "UInt64");
        assert!(info.columns[1].nullable && !info.columns[0].nullable);
        assert_eq!(info.indexes.len(), 1);
        assert!(info.ddl.starts_with("CREATE TABLE tabula_t.items"), "{}", info.ddl);

        let rs = e.run("SELECT id, name, price, score, tags FROM tabula_t.items ORDER BY id").unwrap();
        assert_eq!(rs.columns, ["id", "name", "price", "score", "tags"]);
        assert!(matches!(rs.rows[0][0], Cell::Int(1)));
        assert!(matches!(&rs.rows[0][2], Cell::Text(s) if s == "1.5"));
        assert!(matches!(rs.rows[0][3], Cell::Real(f) if f == 2.5));
        assert!(matches!(rs.rows[1][1], Cell::Null));
        assert!(matches!(&rs.rows[0][4], Cell::Text(s) if s == r#"["x","y"]"#));
        let empty = e.run("SELECT id FROM tabula_t.items WHERE id > 99").unwrap();
        assert!(empty.has_rows() && empty.rows.is_empty());

        let q = PageQuery {
            schema: "tabula_t".into(),
            table: "items".into(),
            order: Some(("id".into(), false)),
            limit: 2,
            offset: 1,
            ..Default::default()
        };
        let (select, count) = Driver::ClickHouse.page_sql(&q);
        let page = e.run(&select).unwrap();
        assert_eq!(page.rows.len(), 2);
        assert!(matches!(page.rows[0][0], Cell::Int(2)));
        assert_eq!(e.run(&count).unwrap().text(0, 0), "3");

        let err = e.run("SELECT * FROM tabula_t.nope").unwrap_err();
        assert!(err.contains("UNKNOWN_TABLE") || err.contains("doesn't exist"), "{}", err);
        e.run("DROP DATABASE tabula_t").unwrap();
    }

    #[test]
    #[ignore = "needs the tabula-test-clickhouse container"]
    fn live_wrong_password_is_readable() {
        let mut cfg = ConnConfig::new(1, Driver::ClickHouse);
        cfg.port = 18123;
        cfg.user = "tabula".into();
        cfg.password = "wrong".into();
        cfg.ssl = SslPref::Disable;
        let err = connect(&cfg).err().expect("must fail");
        assert!(err.contains("Authentication failed") || err.contains("401") || err.contains("516"), "{}", err);
    }
}
