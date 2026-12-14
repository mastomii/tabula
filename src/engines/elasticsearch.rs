// Elasticsearch through its REST API: the SQL endpoint for queries, `_search` for browsing.

use std::io::Read;

use base64::Engine as _;
use serde_json::{json, Map, Value};

use super::{json_cell, objects_to_rows, util, Engine};
use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, PageQuery, RelKind, ResultSet, TableInfo, TableRef};

/// Rows fetched through SQL cursors before the rest is dropped.
const MAX_SQL_ROWS: usize = 100_000;

pub struct Elasticsearch {
    agent: ureq::Agent,
    base: String,
    auth: Option<String>,
    version: String,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let (user, api_key) = (cfg.user.trim(), cfg.param("api_key"));
    let auth = if !api_key.is_empty() {
        Some(format!("ApiKey {}", api_key))
    } else if !user.is_empty() {
        let pair = format!("{}:{}", user, cfg.password);
        Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(pair)))
    } else {
        None
    };
    let mut es = Elasticsearch {
        agent: util::http(),
        base: format!("{}://{}:{}", util::scheme(cfg), cfg.host_or_local(), cfg.port_or_default()),
        auth,
        version: String::new(),
    };
    let root = es.json("GET", "/", None)?;
    let number = root["version"]["number"].as_str().ok_or("The server did not answer like Elasticsearch")?;
    es.version = format!("Elasticsearch {}", number);
    Ok(Box::new(es))
}

impl Elasticsearch {
    /// Send a request and return the raw response text.
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<String, String> {
        let mut req = self.agent.request(method, &format!("{}{}", self.base, path));
        if let Some(a) = &self.auth {
            req = req.set("Authorization", a);
        }
        let resp = match body {
            Some(b) => req.set("Content-Type", "application/json").send_string(b),
            None => req.call(),
        }
        .map_err(util::http_error)?;
        let mut text = String::new();
        resp.into_reader().read_to_string(&mut text).map_err(|e| e.to_string())?;
        Ok(text)
    }

    fn json(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let text = self.send(method, path, body.map(Value::to_string).as_deref())?;
        serde_json::from_str(&text).map_err(|e| format!("Unexpected response from the server: {}", e))
    }

    /// Run an SQL query, following cursors until the rows are all fetched.
    fn sql(&self, query: &str) -> Result<ResultSet, String> {
        let query = query.trim().trim_end_matches(';');
        let mut page = self.json("POST", "/_sql?format=json", Some(&json!({ "query": query, "fetch_size": 1000 })))?;
        let mut rs = ResultSet::default();
        if let Some(cols) = page["columns"].as_array() {
            rs.columns = cols.iter().map(|c| c["name"].as_str().unwrap_or("").to_string()).collect();
        }
        loop {
            for row in page["rows"].as_array().into_iter().flatten().filter_map(Value::as_array) {
                rs.rows.push(row.iter().map(json_cell).collect());
            }
            let Some(cursor) = page["cursor"].as_str().map(String::from) else { break };
            if rs.rows.len() >= MAX_SQL_ROWS {
                self.json("POST", "/_sql/close", Some(&json!({ "cursor": cursor })))?;
                break;
            }
            page = self.json("POST", "/_sql?format=json", Some(&json!({ "cursor": cursor })))?;
        }
        Ok(rs)
    }

    /// A REST line such as `GET /index/_search {json}`: show hits as rows, anything else as one JSON cell.
    fn rest(&self, method: &str, path: &str, body: &str) -> Result<ResultSet, String> {
        let body = body.trim();
        let text = self.send(method, path, Some(body).filter(|b| !b.is_empty()))?;
        match serde_json::from_str::<Value>(&text) {
            Ok(v) => match v["hits"]["hits"].as_array() {
                Some(hits) => Ok(hits_to_rows(hits)),
                None => Ok(one_cell(Cell::Text(v.to_string()))),
            },
            Err(_) => Ok(one_cell(Cell::Text(text))),
        }
    }

    /// Fields of an index or alias with their types, merged over the indices behind it.
    fn fields(&self, index: &str) -> Result<(Vec<Field>, Value), String> {
        let mapping = self.json("GET", &format!("/{}/_mapping", index), None)?;
        let mut fields: Vec<Field> = Vec::new();
        for m in mapping.as_object().into_iter().flat_map(Map::values) {
            let mut found = Vec::new();
            flatten(&m["mappings"]["properties"], "", false, &mut found);
            for f in found {
                if !fields.iter().any(|x| x.name == f.name) {
                    fields.push(f);
                }
            }
        }
        Ok((fields, mapping))
    }
}

struct Field {
    name: String,
    ty: String,
    /// A multi-field such as `title.keyword`.
    sub: bool,
}

/// Collect typed fields from a mapping's `properties`, objects as dotted paths.
fn flatten(props: &Value, prefix: &str, sub: bool, out: &mut Vec<Field>) {
    for (name, def) in props.as_object().into_iter().flatten() {
        let path = format!("{}{}", prefix, name);
        if let Some(ty) = def["type"].as_str() {
            out.push(Field { name: path.clone(), ty: ty.into(), sub });
        }
        flatten(&def["properties"], &format!("{}.", path), sub, out);
        flatten(&def["fields"], &format!("{}.", path), true, out);
    }
}

fn one_cell(cell: Cell) -> ResultSet {
    ResultSet { columns: vec!["response".into()], rows: vec![vec![cell]], ..Default::default() }
}

/// Search hits as rows: `_id` first, then the top-level `_source` fields.
fn hits_to_rows(hits: &[Value]) -> ResultSet {
    let none = Value::Object(Map::new());
    let mut rs = objects_to_rows(hits.iter().map(|h| if h["_source"].is_object() { &h["_source"] } else { &none }));
    rs.columns.insert(0, "_id".into());
    for (row, hit) in rs.rows.iter_mut().zip(hits) {
        row.insert(0, hit.get("_id").map(json_cell).unwrap_or(Cell::Null));
    }
    rs
}

/// The mapping field to sort a column by: text fields use their keyword sub-field.
fn sort_field(fields: &[Field], column: &str) -> Result<String, String> {
    let Some(f) = fields.iter().find(|f| f.name == column) else { return Ok(column.to_string()) };
    if f.ty != "text" {
        return Ok(column.to_string());
    }
    let prefix = format!("{}.", column);
    fields
        .iter()
        .find(|k| k.ty == "keyword" && k.sub && k.name.starts_with(&prefix))
        .map(|k| k.name.clone())
        .ok_or_else(|| format!("Cannot sort by the text field \"{}\": it has no keyword sub-field", column))
}

/// Split `GET /path {body}` into its parts; None when the text is not a REST line.
fn parse_rest(text: &str) -> Option<(&str, String, &str)> {
    let (method, rest) = text.split_once(char::is_whitespace)?;
    let method =
        ["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH"].into_iter().find(|m| m.eq_ignore_ascii_case(method))?;
    let rest = rest.trim_start();
    let (path, body) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let path = if path.starts_with('/') { path.to_string() } else { format!("/{}", path) };
    Some((method, path, body))
}

impl Engine for Elasticsearch {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn run(&mut self, query: &str) -> Result<ResultSet, String> {
        match parse_rest(query.trim()) {
            Some((method, path, body)) => self.rest(method, &path, body),
            None => self.sql(query),
        }
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let indices = self.json("GET", "/_cat/indices?format=json&h=index&expand_wildcards=open", None)?;
        let aliases = self.json("GET", "/_cat/aliases?format=json&h=alias", None)?;
        let names = |v: &Value, key: &str| -> Vec<String> {
            v.as_array().into_iter().flatten().filter_map(|r| r[key].as_str()).map(String::from).collect()
        };
        let mut tables: Vec<TableRef> = names(&indices, "index")
            .into_iter()
            .map(|name| (name, RelKind::Table))
            .chain(names(&aliases, "alias").into_iter().map(|name| (name, RelKind::View)))
            .filter(|(name, _)| !name.starts_with('.'))
            .map(|(name, kind)| TableRef { schema: String::new(), name, kind })
            .collect();
        tables.sort_by(|a, b| a.name.cmp(&b.name));
        tables.dedup_by(|a, b| a.name == b.name);
        Ok(tables)
    }

    fn table_info(&mut self, _schema: &str, table: &str) -> Result<TableInfo, String> {
        let (fields, mapping) = self.fields(table)?;
        let mut info = TableInfo::default();
        info.columns.push(ColumnInfo { name: "_id".into(), ty: "_id".into(), pk: true, ..Default::default() });
        for f in fields {
            info.columns.push(ColumnInfo {
                name: f.name,
                ty: f.ty,
                nullable: true,
                extra: if f.sub { "multi-field".into() } else { String::new() },
                ..Default::default()
            });
        }
        info.ddl = serde_json::to_string_pretty(&mapping).unwrap_or_default();
        Ok(info)
    }

    fn browse(&mut self, q: &PageQuery) -> Result<(ResultSet, Option<u64>), String> {
        let mut body = json!({ "from": q.offset, "size": q.limit, "track_total_hits": true });
        if let Some((column, asc)) = q.order.as_ref().filter(|(c, _)| c != "_id") {
            let (fields, _) = self.fields(&q.table)?;
            let field = sort_field(&fields, column)?;
            body["sort"] =
                json!([{ field: { "order": if *asc { "asc" } else { "desc" }, "unmapped_type": "keyword" } }]);
        }
        let res = self.json("POST", &format!("/{}/_search", q.table), Some(&body))?;
        let hits = res["hits"]["hits"].as_array().map(Vec::as_slice).unwrap_or_default();
        Ok((hits_to_rows(hits), res["hits"]["total"]["value"].as_u64()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{Driver, SslPref};

    #[test]
    fn parses_rest_lines() {
        let (m, p, b) = parse_rest("get my-index/_search {\"size\": 1}").unwrap();
        assert_eq!((m, p.as_str(), b), ("GET", "/my-index/_search", "{\"size\": 1}"));
        let (m, p, b) = parse_rest("POST /i/_doc\n{\"a\":1}").unwrap();
        assert_eq!((m, p.as_str(), b), ("POST", "/i/_doc", "{\"a\":1}"));
        let (m, p, b) = parse_rest("GET /_cat/indices").unwrap();
        assert_eq!((m, p.as_str(), b), ("GET", "/_cat/indices", ""));
        assert!(parse_rest("SELECT * FROM x").is_none());
        assert!(parse_rest("DESCRIBE x").is_none());
    }

    #[test]
    fn flattens_mappings_and_picks_sort_fields() {
        let mapping = json!({
            "title": {"type": "text", "fields": {"keyword": {"type": "keyword"}}},
            "notes": {"type": "text"},
            "n": {"type": "long"},
            "user": {"properties": {"name": {"type": "keyword"}, "age": {"type": "integer"}}}
        });
        let mut out = Vec::new();
        flatten(&mapping, "", false, &mut out);
        // Mapping order is kept or sorted depending on serde_json's `preserve_order`.
        let mut names: Vec<_> = out.iter().map(|f| f.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["n", "notes", "title", "title.keyword", "user.age", "user.name"]);
        let by = |n: &str| out.iter().find(|f| f.name == n).unwrap();
        assert!(by("title.keyword").sub && !by("title").sub);
        assert_eq!(sort_field(&out, "title").unwrap(), "title.keyword");
        assert_eq!(sort_field(&out, "n").unwrap(), "n");
        assert_eq!(sort_field(&out, "user.age").unwrap(), "user.age");
        assert!(sort_field(&out, "notes").is_err());
    }

    #[test]
    fn hits_become_rows_with_id_first() {
        let hits = vec![
            json!({"_id": "a", "_source": {"n": 1, "o": {"x": 1}}}),
            json!({"_id": "b", "_source": {"n": 2, "s": "t"}}),
            json!({"_id": "c"}),
        ];
        let rs = hits_to_rows(&hits);
        assert_eq!(rs.columns, ["_id", "n", "o", "s"]);
        assert_eq!(rs.rows.len(), 3);
        assert!(matches!(&rs.rows[0][2], Cell::Text(s) if s == r#"{"x":1}"#));
        assert!(matches!(rs.rows[1][3], Cell::Text(_)));
        assert!(matches!(&rs.rows[2][0], Cell::Text(s) if s == "c") && rs.rows[2][1].is_null());
    }

    fn live(user: &str, password: &str) -> Result<Box<dyn Engine>, String> {
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        let mut cfg = ConnConfig::new(1, Driver::Elasticsearch);
        cfg.port = env("ES_PORT", "19200").parse().unwrap_or(19200);
        cfg.user = user.into();
        cfg.password = password.into();
        cfg.ssl = SslPref::Disable;
        connect(&cfg)
    }

    #[test]
    #[ignore = "needs the tabula-test-es container (password tabulapw)"]
    fn live_roundtrip() {
        let mut e = live("elastic", &std::env::var("ES_PASSWORD").unwrap_or_else(|_| "tabulapw".into())).unwrap();
        assert!(e.version().starts_with("Elasticsearch 8"), "{}", e.version());
        let _ = e.run("DELETE /tabula_books");
        e.run(
            r#"PUT /tabula_books {"mappings":{"properties":{"title":{"type":"text","fields":{"keyword":{"type":"keyword"}}},
            "year":{"type":"integer"},"price":{"type":"double"},"meta":{"properties":{"lang":{"type":"keyword"}}}}}}"#,
        )
        .unwrap();
        for (i, (t, y)) in [("Dune", 1965), ("Emma", 1815), ("Ulysses", 1922), ("Beloved", 1987)].iter().enumerate() {
            e.run(&format!(
                r#"PUT /tabula_books/_doc/{}?refresh=true {{"title":"{}","year":{},"price":{}.5,"meta":{{"lang":"en"}}}}"#,
                i + 1,
                t,
                y,
                i
            ))
            .unwrap();
        }
        e.run("POST /_aliases {\"actions\":[{\"add\":{\"index\":\"tabula_books\",\"alias\":\"tabula_alias\"}}]}")
            .unwrap();

        let t = e.tables().unwrap();
        assert!(t.iter().any(|r| r.name == "tabula_books" && r.kind == RelKind::Table));
        assert!(t.iter().any(|r| r.name == "tabula_alias" && r.kind == RelKind::View));
        assert!(t.iter().all(|r| !r.name.starts_with('.')));

        let info = e.table_info("", "tabula_books").unwrap();
        let col = |n: &str| info.columns.iter().find(|c| c.name == n).map(|c| c.ty.clone());
        assert_eq!(col("year").as_deref(), Some("integer"));
        assert_eq!(col("title.keyword").as_deref(), Some("keyword"));
        assert_eq!(col("meta.lang").as_deref(), Some("keyword"));
        assert!(info.ddl.contains("\"properties\""));

        let q = PageQuery {
            schema: String::new(),
            table: "tabula_books".into(),
            limit: 2,
            offset: 1,
            ..Default::default()
        };
        let (rs, total) = e.browse(&PageQuery { order: Some(("title".into(), true)), ..q.clone() }).unwrap();
        assert_eq!(total, Some(4));
        assert_eq!(rs.rows.len(), 2);
        let title = rs.col("title").unwrap();
        assert_eq!((rs.text(0, title), rs.text(1, title)), ("Dune".to_string(), "Emma".to_string()));
        assert!(matches!(&rs.rows[0][rs.col("meta").unwrap()], Cell::Text(s) if s == r#"{"lang":"en"}"#));
        let (rs, _) =
            e.browse(&PageQuery { order: Some(("year".into(), false)), limit: 1, offset: 0, ..q.clone() }).unwrap();
        assert!(matches!(rs.rows[0][rs.col("year").unwrap()], Cell::Int(1987)));
        assert!(e.browse(&PageQuery { table: "tabula_alias".into(), ..q }).unwrap().1 == Some(4));

        let sql = e.run("SELECT title, year FROM tabula_books ORDER BY year DESC LIMIT 2;").unwrap();
        assert_eq!(sql.columns, ["title", "year"]);
        assert!(matches!(sql.rows[0][1], Cell::Int(1987)));
        assert!(e.run("SELECT nope FROM tabula_books").unwrap_err().contains("Unknown column"));
        let cursor = e.run("SELECT year FROM tabula_books").unwrap();
        assert_eq!(cursor.rows.len(), 4);

        let hits = e.run(r#"GET /tabula_books/_search {"query":{"match":{"title":"dune"}}}"#).unwrap();
        assert_eq!(hits.rows.len(), 1);
        assert_eq!(hits.text(0, 0), "1");
        let created = e.run(r#"POST /tabula_books/_doc?refresh=true {"title":"New"}"#).unwrap();
        assert_eq!(created.columns, ["response"]);
        assert!(created.text(0, 0).contains("\"created\""));
        let _ = e.run("DELETE /tabula_books");
    }

    #[test]
    #[ignore = "needs the tabula-test-es container"]
    fn live_auth_failure_is_readable() {
        let err = live("elastic", "wrong").err().expect("must fail");
        assert!(err.contains("401") && err.to_lowercase().contains("unable to authenticate"), "{}", err);
    }
}
