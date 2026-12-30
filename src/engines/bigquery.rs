// Google BigQuery over the REST v2 API. Authentication uses a service-account key: a signed
// RS256 JWT is exchanged for an access token. An emulator endpoint needs no key.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer};
use rsa::RsaPrivateKey;
use serde_json::{json, Value};
use sha2::Sha256;

use super::dynamodb::utc;
use super::{ddl_from_columns, json_cell, util, Engine};
use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, Continuation, Driver, RelKind, ResultSet, TableInfo, TableRef};

const API: &str = "https://bigquery.googleapis.com/bigquery/v2";
const SCOPE: &str = "https://www.googleapis.com/auth/bigquery";
/// Most rows `run` reads from a query's results.
const MAX_ROWS: usize = 50_000;
/// How long `run` waits for a query job to finish.
const QUERY_TIMEOUT: Duration = Duration::from_secs(600);

/// A service account from its JSON key file.
struct ServiceAccount {
    email: String,
    key_id: String,
    token_uri: String,
    key: SigningKey<Sha256>,
}

impl ServiceAccount {
    fn from_json(text: &str) -> Result<ServiceAccount, String> {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("The key file is not JSON: {}", e))?;
        let field = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let (email, pem) = (field("client_email"), field("private_key"));
        if email.is_empty() || pem.is_empty() {
            return Err("The key file is not a service-account key (client_email / private_key missing).".into());
        }
        let key = RsaPrivateKey::from_pkcs8_pem(&pem).map_err(|e| format!("Cannot read the private key: {}", e))?;
        let token_uri = match field("token_uri") {
            u if u.is_empty() => "https://oauth2.googleapis.com/token".to_string(),
            u => u,
        };
        Ok(ServiceAccount { email, key_id: field("private_key_id"), token_uri, key: SigningKey::new(key) })
    }

    /// A signed JWT asking for a BigQuery token, issued at `now` (seconds since the epoch).
    fn jwt(&self, now: u64) -> String {
        let header = json!({ "alg": "RS256", "typ": "JWT", "kid": self.key_id });
        let claims = json!({ "iss": self.email, "scope": SCOPE, "aud": self.token_uri, "iat": now, "exp": now + 3600 });
        let input =
            format!("{}.{}", URL_SAFE_NO_PAD.encode(header.to_string()), URL_SAFE_NO_PAD.encode(claims.to_string()));
        let signature = self.key.sign(input.as_bytes()).to_bytes();
        format!("{}.{}", input, URL_SAFE_NO_PAD.encode(signature))
    }
}

pub struct BigQuery {
    agent: ureq::Agent,
    base: String,
    project: String,
    dataset: String,
    location: String,
    account: Option<ServiceAccount>,
    /// The current access token and when it expires.
    token: Option<(String, Instant)>,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let project = cfg.param("project").to_string();
    if project.is_empty() {
        return Err("Enter the Google Cloud project ID.".into());
    }
    let endpoint = cfg.param("endpoint").trim_end_matches('/');
    let key_file = match cfg.param("key_file") {
        // The emulator needs no credentials; Google itself falls back to the usual variable.
        "" if endpoint.is_empty() => std::env::var("GOOGLE_APPLICATION_CREDENTIALS").unwrap_or_default(),
        k => k.to_string(),
    };
    let account = if key_file.is_empty() {
        if endpoint.is_empty() {
            return Err("Choose a service-account key file (or set GOOGLE_APPLICATION_CREDENTIALS).".into());
        }
        None
    } else {
        let text = std::fs::read_to_string(&key_file).map_err(|e| format!("Cannot read {}: {}", key_file, e))?;
        Some(ServiceAccount::from_json(&text)?)
    };
    let mut bq = BigQuery {
        agent: util::http(),
        base: if endpoint.is_empty() { API.to_string() } else { format!("{}/bigquery/v2", endpoint) },
        project,
        dataset: cfg.database.trim().to_string(),
        location: cfg.param("location").to_string(),
        account,
        token: None,
    };
    bq.get(&format!("/projects/{}/datasets?maxResults=1", enc(&bq.project)))?;
    Ok(Box::new(bq))
}

impl BigQuery {
    /// A valid access token, fetching a new one shortly before the current one expires.
    fn bearer(&mut self) -> Result<Option<String>, String> {
        let Some(account) = &self.account else { return Ok(None) };
        if let Some((token, expires)) = &self.token {
            if Instant::now() + Duration::from_secs(60) < *expires {
                return Ok(Some(token.clone()));
            }
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let jwt = account.jwt(now);
        let resp: Value = self
            .agent
            .post(&account.token_uri)
            .send_form(&[("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"), ("assertion", &jwt)])
            .map_err(|e| format!("Google sign-in failed: {}", util::http_error(e)))?
            .into_json()
            .map_err(|e| e.to_string())?;
        let token = resp["access_token"].as_str().ok_or("Google sign-in returned no access token.")?.to_string();
        let ttl = Duration::from_secs(resp["expires_in"].as_u64().unwrap_or(3600));
        self.token = Some((token.clone(), Instant::now() + ttl));
        Ok(Some(token))
    }

    fn request(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let mut req = self.agent.request(method, &format!("{}{}", self.base, path));
        if let Some(token) = self.bearer()? {
            req = req.set("Authorization", &format!("Bearer {}", token));
        }
        let resp = match body {
            Some(b) => req.send_json(b),
            None => req.call(),
        };
        resp.map_err(util::http_error)?.into_json().map_err(|e| format!("Bad response from BigQuery: {}", e))
    }

    fn get(&mut self, path: &str) -> Result<Value, String> {
        self.request("GET", path, None)
    }

    /// Every item of a paginated list (pageToken).
    fn list(&mut self, path: &str, key: &str) -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let page_path = match &token {
                Some(t) => format!("{}&pageToken={}", path, enc(t)),
                None => path.to_string(),
            };
            let mut page = self.get(&page_path)?;
            if let Value::Array(a) = page[key].take() {
                out.extend(a);
            }
            token = page["nextPageToken"].as_str().map(String::from);
            if token.is_none() {
                return Ok(out);
            }
        }
    }

    fn collect_pages(&mut self, job: Value, fields: Vec<Value>, mut page: Value) -> Result<ResultSet, String> {
        let mut rs = ResultSet {
            columns: fields.iter().map(|f| f["name"].as_str().unwrap_or("").to_string()).collect(),
            ..Default::default()
        };
        loop {
            for row in page["rows"].as_array().into_iter().flatten() {
                let values = row["f"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                rs.rows.push(
                    fields
                        .iter()
                        .enumerate()
                        .map(|(i, f)| bq_cell(f, &values.get(i).unwrap_or(&Value::Null)["v"]))
                        .collect(),
                );
            }
            match page["pageToken"].as_str() {
                Some(t) if rs.rows.len() < MAX_ROWS => page = self.get(&self.results_path(&job, Some(t)))?,
                token => {
                    rs.more = token.map(|t| Continuation::BigQuery { job, fields, token: t.to_owned() });
                    return Ok(rs);
                }
            }
        }
    }

    fn results_path(&self, job: &Value, page_token: Option<&str>) -> String {
        let mut path = format!(
            "/projects/{}/queries/{}?timeoutMs=10000&maxResults=10000",
            enc(job["projectId"].as_str().unwrap_or(&self.project)),
            enc(job["jobId"].as_str().unwrap_or(""))
        );
        if let Some(loc) = job["location"].as_str() {
            path.push_str(&format!("&location={}", enc(loc)));
        }
        if let Some(t) = page_token {
            path.push_str(&format!("&pageToken={}", enc(t)));
        }
        path
    }
}

impl Engine for BigQuery {
    fn version(&self) -> String {
        "BigQuery".into()
    }

    fn run(&mut self, query: &str) -> Result<ResultSet, String> {
        let mut body = json!({ "query": query, "useLegacySql": false, "timeoutMs": 10000, "maxResults": 10000 });
        if !self.dataset.is_empty() {
            body["defaultDataset"] = json!({ "projectId": self.project, "datasetId": self.dataset });
        }
        if !self.location.is_empty() {
            body["location"] = json!(self.location);
        }
        let path = format!("/projects/{}/queries", enc(&self.project));
        let mut page = self.request("POST", &path, Some(&body))?;
        let job = page["jobReference"].take();
        let started = Instant::now();
        while page["jobComplete"] == false {
            if started.elapsed() > QUERY_TIMEOUT {
                return Err("The query did not finish within 10 minutes.".into());
            }
            page = self.get(&self.results_path(&job, None))?;
        }
        if let Some(n) = page["numDmlAffectedRows"].as_str().and_then(|n| n.parse().ok()) {
            return Ok(ResultSet { affected: Some(n), ..Default::default() });
        }
        let fields = page["schema"]["fields"].as_array().cloned().unwrap_or_default();
        if fields.is_empty() {
            return Ok(ResultSet { affected: Some(0), ..Default::default() });
        }
        self.collect_pages(job, fields, page)
    }

    fn more(&mut self, previous: &ResultSet) -> Result<ResultSet, String> {
        let Some(Continuation::BigQuery { job, fields, token }) = &previous.more else {
            return Err("Missing BigQuery page token.".into());
        };
        let page = self.get(&self.results_path(job, Some(token)))?;
        self.collect_pages(job.clone(), fields.clone(), page)
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let project = enc(&self.project);
        let datasets: Vec<String> = if self.dataset.is_empty() {
            let list = self.list(&format!("/projects/{}/datasets?maxResults=1000", project), "datasets")?;
            list.iter().filter_map(|d| d["datasetReference"]["datasetId"].as_str().map(String::from)).collect()
        } else {
            vec![self.dataset.clone()]
        };
        let mut out = Vec::new();
        for ds in datasets {
            let path = format!("/projects/{}/datasets/{}/tables?maxResults=1000", project, enc(&ds));
            for t in self.list(&path, "tables")? {
                out.push(TableRef {
                    schema: ds.clone(),
                    name: t["tableReference"]["tableId"].as_str().unwrap_or("").to_string(),
                    kind: if t["type"].as_str().unwrap_or("").contains("VIEW") {
                        RelKind::View
                    } else {
                        RelKind::Table
                    },
                });
            }
        }
        out.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
        Ok(out)
    }

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let path = format!("/projects/{}/datasets/{}/tables/{}", enc(&self.project), enc(schema), enc(table));
        let meta = self.get(&path)?;
        let mut info = table_meta_info(schema, table, &meta);
        // INFORMATION_SCHEMA has the exact DDL; emulators lack it, so the reconstruction stays.
        let d = Driver::BigQuery;
        let sql = format!(
            "SELECT ddl FROM {}.INFORMATION_SCHEMA.TABLES WHERE table_name = {}",
            d.quote_ident(&format!("{}.{}", self.project, schema)),
            d.quote_str(table)
        );
        if let Ok(rs) = self.run(&sql) {
            if let Some(ddl) = rs.opt(0, 0) {
                info.ddl = ddl;
            }
        }
        Ok(info)
    }
}

/// Columns, partitioning/clustering and a reconstructed DDL from a tables.get response.
fn table_meta_info(schema: &str, table: &str, meta: &Value) -> TableInfo {
    let pk: Vec<&str> = meta["tableConstraints"]["primaryKey"]["columns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut info = TableInfo::default();
    for f in meta["schema"]["fields"].as_array().into_iter().flatten() {
        let name = f["name"].as_str().unwrap_or("").to_string();
        info.columns.push(ColumnInfo {
            pk: pk.contains(&name.as_str()),
            ty: bq_type(f),
            nullable: matches!(f["mode"].as_str(), None | Some("NULLABLE")),
            default: f["defaultValueExpression"].as_str().map(String::from),
            extra: f["description"].as_str().unwrap_or("").to_string(),
            name,
        });
    }
    let part = &meta["timePartitioning"];
    if !part.is_null() {
        let on = part["field"].as_str().unwrap_or("_PARTITIONTIME");
        info.indexes.push(("partitioning".into(), format!("{}({})", part["type"].as_str().unwrap_or("DAY"), on)));
    } else if let Some(on) = meta["rangePartitioning"]["field"].as_str() {
        info.indexes.push(("partitioning".into(), format!("RANGE({})", on)));
    }
    if let Some(cols) = meta["clustering"]["fields"].as_array() {
        let names: Vec<&str> = cols.iter().filter_map(Value::as_str).collect();
        info.indexes.push(("clustering".into(), names.join(", ")));
    }
    let d = Driver::BigQuery;
    info.ddl = match meta["view"]["query"].as_str().or(meta["materializedView"]["query"].as_str()) {
        Some(q) => format!("CREATE VIEW {} AS\n{};", d.qualified(schema, table), q),
        None => ddl_from_columns(d, schema, table, &info.columns),
    };
    info
}

/// The GoogleSQL type of a schema field, e.g. `ARRAY<STRUCT<a INT64, b STRING>>`.
fn bq_type(f: &Value) -> String {
    let base = match f["type"].as_str().unwrap_or("") {
        "RECORD" | "STRUCT" => {
            let inner: Vec<String> = f["fields"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| format!("{} {}", s["name"].as_str().unwrap_or(""), bq_type(s)))
                .collect();
            format!("STRUCT<{}>", inner.join(", "))
        }
        "INTEGER" => "INT64".into(),
        "FLOAT" => "FLOAT64".into(),
        "BOOLEAN" => "BOOL".into(),
        t => t.to_string(),
    };
    if f["mode"] == "REPEATED" {
        format!("ARRAY<{}>", base)
    } else {
        base
    }
}

/// A grid cell for one value of a query row, typed by its schema field.
fn bq_cell(field: &Value, v: &Value) -> Cell {
    let ty = field["type"].as_str().unwrap_or("");
    if field["mode"] == "REPEATED" || ty == "RECORD" || ty == "STRUCT" {
        return if v.is_null() { Cell::Null } else { Cell::Text(bq_json(field, v).to_string()) };
    }
    let Some(s) = v.as_str() else { return json_cell(v) };
    match ty {
        "INTEGER" | "INT64" => s.parse().map_or_else(|_| Cell::Text(s.into()), Cell::Int),
        "FLOAT" | "FLOAT64" => s.parse().map_or_else(|_| Cell::Text(s.into()), Cell::Real),
        "TIMESTAMP" => Cell::Text(timestamp_text(s).unwrap_or_else(|| s.into())),
        _ => Cell::Text(s.into()),
    }
}

/// A nested value (array or struct) as ordinary JSON.
fn bq_json(field: &Value, v: &Value) -> Value {
    if field["mode"] == "REPEATED" {
        return Value::Array(v.as_array().into_iter().flatten().map(|e| element_json(field, &e["v"])).collect());
    }
    element_json(field, v)
}

fn element_json(field: &Value, v: &Value) -> Value {
    let s = v.as_str().unwrap_or("");
    match field["type"].as_str().unwrap_or("") {
        _ if v.is_null() => Value::Null,
        "RECORD" | "STRUCT" => {
            let values = v["f"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            let subs = field["fields"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            Value::Object(
                subs.iter()
                    .zip(values)
                    .map(|(sub, val)| (sub["name"].as_str().unwrap_or("").to_string(), bq_json(sub, &val["v"])))
                    .collect(),
            )
        }
        "INTEGER" | "INT64" | "FLOAT" | "FLOAT64" => s.parse().map_or_else(|_| v.clone(), Value::Number),
        "BOOLEAN" | "BOOL" => Value::Bool(s == "true"),
        "TIMESTAMP" => timestamp_text(s).map_or_else(|| v.clone(), Value::String),
        _ => v.clone(),
    }
}

/// ISO 8601 UTC for a TIMESTAMP value, which the API sends as epoch seconds in decimal or
/// scientific notation ("1408452095.22", "1.40845209522E9").
fn timestamp_text(s: &str) -> Option<String> {
    let (mantissa, exp) = match s.split_once(['E', 'e']) {
        Some((m, e)) => (m, e.parse::<i32>().ok()?),
        None => (s, 0),
    };
    let (negative, mantissa) = match mantissa.strip_prefix('-') {
        Some(m) => (true, m),
        None => (false, mantissa),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{}{}", int, frac);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Microseconds since the epoch: move the decimal point exp + 6 places right.
    let point = int.len() as i32 + exp + 6;
    let micros: i64 = if point <= 0 {
        0
    } else if point as usize >= digits.len() {
        format!("{}{}", digits, "0".repeat(point as usize - digits.len())).parse().ok()?
    } else {
        digits[..point as usize].parse().ok()?
    };
    let micros = if negative { -micros } else { micros };
    let (y, mo, d, h, mi, sec) = utc(micros.div_euclid(1_000_000));
    let frac = match micros.rem_euclid(1_000_000) {
        0 => String::new(),
        f => format!(".{:06}", f).trim_end_matches('0').to_string(),
    };
    Some(format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}Z", y, mo, d, h, mi, sec, frac))
}

/// Percent-encode a URL path segment or query value.
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{:02X}", b),
        })
        .collect()
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{channel, Receiver};

    use rsa::pkcs1v15::{Signature, VerifyingKey};
    use rsa::pkcs8::{EncodePrivateKey, LineEnding};
    use rsa::signature::Verifier;

    use super::*;
    use crate::driver::PageQuery;

    /// A local HTTP server that answers each request with the next canned (status, JSON body)
    /// and reports every request it received as (request line and headers, body).
    pub(in crate::engines) fn serve(replies: Vec<(u16, String)>) -> (String, Receiver<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                let len = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                let mut buf = vec![0; len];
                reader.read_exact(&mut buf).unwrap();
                let _ = tx.send((head, String::from_utf8_lossy(&buf).into_owned()));
                write!(
                    stream,
                    "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    body.len(),
                    body
                )
                .unwrap();
            }
        });
        (url, rx)
    }

    fn test_key() -> RsaPrivateKey {
        RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap()
    }

    fn key_json(key: &RsaPrivateKey, token_uri: &str) -> String {
        json!({
            "type": "service_account",
            "client_email": "svc@test.iam.gserviceaccount.com",
            "private_key_id": "kid1",
            "private_key": key.to_pkcs8_pem(LineEnding::LF).unwrap().as_str(),
            "token_uri": token_uri,
        })
        .to_string()
    }

    #[test]
    fn jwt_is_signed_rs256() {
        let key = test_key();
        let account = ServiceAccount::from_json(&key_json(&key, "https://oauth2.googleapis.com/token")).unwrap();
        let jwt = account.jwt(1_700_000_000);
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let decode = |p: &str| -> Value { serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p).unwrap()).unwrap() };
        assert_eq!(decode(parts[0]), json!({"alg": "RS256", "typ": "JWT", "kid": "kid1"}));
        assert_eq!(
            decode(parts[1]),
            json!({"iss": "svc@test.iam.gserviceaccount.com", "scope": SCOPE,
                   "aud": "https://oauth2.googleapis.com/token", "iat": 1_700_000_000u64, "exp": 1_700_003_600u64})
        );
        let signature = Signature::try_from(URL_SAFE_NO_PAD.decode(parts[2]).unwrap().as_slice()).unwrap();
        let verifier = VerifyingKey::<Sha256>::new(key.to_public_key());
        verifier.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature).unwrap();
        assert!(verifier.verify(b"tampered", &signature).is_err());
        assert!(ServiceAccount::from_json(r#"{"client_email":"x"}"#).is_err());
    }

    #[test]
    fn load_more_uses_the_existing_bigquery_job() {
        let first = json!({
            "jobReference":{"projectId":"p","jobId":"j1","location":"EU"},
            "schema":{"fields":[{"name":"n","type":"INTEGER"}]}, "pageToken":"tok/2",
            "rows":vec![Value::Null; MAX_ROWS]
        });
        let (url, requests) = serve(vec![
            (200, "{}".into()),
            (200, first.to_string()),
            (200, r#"{"rows":[{"f":[{"v":"42"}]}]}"#.into()),
        ]);
        let mut cfg = ConnConfig::new(1, Driver::BigQuery);
        cfg.params.insert("project".into(), "p".into());
        cfg.params.insert("endpoint".into(), url);
        let mut db = connect(&cfg).unwrap();
        let rs = db.run("SELECT n FROM t").unwrap();
        assert_eq!(rs.rows.len(), MAX_ROWS);
        let next = db.more(&rs).unwrap();
        assert_eq!(next.rows, [vec![Cell::Int(42)]]);
        assert!(next.more.is_none());
        let request = requests.try_iter().last().unwrap().0;
        assert!(request.starts_with("GET /bigquery/v2/projects/p/queries/j1?"));
        assert!(request.contains("&location=EU&pageToken=tok%2F2 "));
    }

    /// The token exchange and the paging of a query, against recorded responses.
    #[test]
    fn token_exchange_and_paging() {
        let key = test_key();
        let replies = vec![
            (200, r#"{"access_token":"ya29.tok","expires_in":3599,"token_type":"Bearer"}"#.to_string()),
            (200, r#"{"datasets":[]}"#.to_string()),
            (
                200,
                r#"{"jobReference":{"projectId":"p","jobId":"j1","location":"EU"},"jobComplete":false}"#.to_string(),
            ),
            (
                200,
                r#"{"jobComplete":true,"pageToken":"tok/2","schema":{"fields":[{"name":"n","type":"INTEGER","mode":"NULLABLE"}]},
                    "rows":[{"f":[{"v":"1"}]}]}"#
                    .to_string(),
            ),
            (200, r#"{"jobComplete":true,"rows":[{"f":[{"v":"2"}]}]}"#.to_string()),
            (200, r#"{"jobReference":{"jobId":"j2"},"jobComplete":true,"numDmlAffectedRows":"3"}"#.to_string()),
        ];
        let (url, requests) = serve(replies);
        let dir = std::env::temp_dir().join(format!("tabula-bq-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key_path = dir.join("key.json");
        std::fs::write(&key_path, key_json(&key, &format!("{}/token", url))).unwrap();
        let mut cfg = ConnConfig::new(1, Driver::BigQuery);
        cfg.database = "ds".into();
        for (k, v) in [("project", "p"), ("endpoint", url.as_str()), ("key_file", key_path.to_str().unwrap())] {
            cfg.params.insert(k.into(), v.into());
        }
        let mut db = connect(&cfg).unwrap();
        let rs = db.run("SELECT n FROM t").unwrap();
        assert_eq!(rs.rows, [vec![Cell::Int(1)], vec![Cell::Int(2)]]);
        assert_eq!(db.run("DELETE FROM t WHERE true").unwrap().affected, Some(3));
        std::fs::remove_dir_all(&dir).ok();

        let reqs: Vec<(String, String)> = requests.try_iter().collect();
        assert!(reqs[0].0.starts_with("POST /token "));
        assert!(reqs[0].1.starts_with("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=ey"));
        assert!(reqs[1].0.starts_with("GET /bigquery/v2/projects/p/datasets?maxResults=1 "));
        // One token serves every request.
        assert!(reqs[1..].iter().all(|(h, _)| h.contains("Authorization: Bearer ya29.tok")));
        let query: Value = serde_json::from_str(&reqs[2].1).unwrap();
        assert_eq!(query["defaultDataset"], json!({"projectId": "p", "datasetId": "ds"}));
        assert_eq!(query["useLegacySql"], false);
        assert!(reqs[3]
            .0
            .starts_with("GET /bigquery/v2/projects/p/queries/j1?timeoutMs=10000&maxResults=10000&location=EU "));
        assert!(reqs[4].0.contains("&pageToken=tok%2F2 "));
    }

    #[test]
    fn values_by_type() {
        let fields: Value = serde_json::from_str(
            r#"[{"name":"i","type":"INTEGER"},{"name":"f","type":"FLOAT"},{"name":"ts","type":"TIMESTAMP"},
                {"name":"arr","type":"INTEGER","mode":"REPEATED"},
                {"name":"st","type":"RECORD","fields":[{"name":"x","type":"INTEGER"},{"name":"y","type":"STRING"},
                                                      {"name":"z","type":"BOOLEAN"}]},
                {"name":"s","type":"STRING"},{"name":"n","type":"NUMERIC"}]"#,
        )
        .unwrap();
        let row: Value = serde_json::from_str(
            r#"[{"v":"7"},{"v":"1.5"},{"v":"1.40845209522E9"},{"v":[{"v":"1"},{"v":"2"}]},
                {"v":{"f":[{"v":"1"},{"v":"s"},{"v":"true"}]}},{"v":null},{"v":"1.25"}]"#,
        )
        .unwrap();
        let cells: Vec<Cell> =
            fields.as_array().unwrap().iter().zip(row.as_array().unwrap()).map(|(f, v)| bq_cell(f, &v["v"])).collect();
        assert_eq!(
            cells,
            [
                Cell::Int(7),
                Cell::Real(1.5),
                Cell::Text("2014-08-19T12:41:35.22Z".into()),
                Cell::Text("[1,2]".into()),
                Cell::Text(r#"{"x":1,"y":"s","z":true}"#.into()),
                Cell::Null,
                Cell::Text("1.25".into()),
            ]
        );
        assert_eq!(timestamp_text("1797239062.456210").unwrap(), "2026-12-14T09:04:22.45621Z");
        assert_eq!(timestamp_text("0").unwrap(), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp_text("-1.5").unwrap(), "1969-12-31T23:59:58.5Z");
        assert_eq!(timestamp_text("x"), None);
    }

    #[test]
    fn metadata() {
        let meta: Value = serde_json::from_str(
            r#"{"type":"TABLE","schema":{"fields":[
                    {"name":"id","type":"INTEGER","mode":"REQUIRED"},
                    {"name":"tags","type":"STRING","mode":"REPEATED","description":"labels"},
                    {"name":"addr","type":"RECORD","fields":[{"name":"city","type":"STRING"}]}]},
                "tableConstraints":{"primaryKey":{"columns":["id"]}},
                "timePartitioning":{"type":"DAY"},"clustering":{"fields":["id"]}}"#,
        )
        .unwrap();
        let info = table_meta_info("ds", "t", &meta);
        let cols: Vec<(&str, &str, bool, bool)> =
            info.columns.iter().map(|c| (c.name.as_str(), c.ty.as_str(), c.nullable, c.pk)).collect();
        assert_eq!(
            cols,
            [
                ("id", "INT64", false, true),
                ("tags", "ARRAY<STRING>", false, false),
                ("addr", "STRUCT<city STRING>", true, false)
            ]
        );
        assert_eq!(
            info.indexes,
            [("partitioning".to_string(), "DAY(_PARTITIONTIME)".to_string()), ("clustering".into(), "id".into())]
        );
        assert!(info.ddl.starts_with("CREATE TABLE `ds`.`t` (\n  `id` INT64 NOT NULL,"));
        let view = json!({"type": "VIEW", "view": {"query": "SELECT 1"}, "schema": {"fields": []}});
        assert_eq!(table_meta_info("ds", "v", &view).ddl, "CREATE VIEW `ds`.`v` AS\nSELECT 1;");
    }

    // Live tests: docker run -d --name tabula-test-bigquery -p 9050:9050 \
    //   ghcr.io/goccy/bigquery-emulator --project=test --dataset=ds1
    #[test]
    #[ignore]
    fn live_bigquery_emulator() {
        let mut cfg = ConnConfig::new(1, Driver::BigQuery);
        let endpoint = std::env::var("TABULA_BIGQUERY_ENDPOINT").unwrap_or_else(|_| "http://localhost:9050".into());
        cfg.params.insert("project".into(), "test".into());
        cfg.params.insert("endpoint".into(), endpoint);
        cfg.database = "ds1".into();
        let mut db = connect(&cfg).expect("connect to the BigQuery emulator");
        assert_eq!(db.version(), "BigQuery");

        let _ = db.run("DROP TABLE tabula_t");
        db.run("CREATE TABLE tabula_t (id INT64, name STRING, score FLOAT64, tags ARRAY<STRING>, ts TIMESTAMP)")
            .unwrap();
        db.run(
            "INSERT INTO tabula_t (id, name, score, tags, ts) VALUES \
             (1, 'a', 1.5, ['x', 'y'], TIMESTAMP '2024-01-02 03:04:05.25 UTC'), (2, 'b', NULL, [], NULL), \
             (3, 'c', 3.0, [], NULL), (4, 'd', 4.0, [], NULL), (5, 'e', 5.0, [], NULL)",
        )
        .unwrap();

        let tables = db.tables().unwrap();
        assert!(tables.iter().any(|t| t.schema == "ds1" && t.name == "tabula_t" && t.kind == RelKind::Table));
        let info = db.table_info("ds1", "tabula_t").unwrap();
        let cols: Vec<(&str, &str)> = info.columns.iter().map(|c| (c.name.as_str(), c.ty.as_str())).collect();
        assert_eq!(
            cols,
            [("id", "INT64"), ("name", "STRING"), ("score", "FLOAT64"), ("tags", "ARRAY<STRING>"), ("ts", "TIMESTAMP")]
        );
        assert!(info.ddl.starts_with("CREATE TABLE `ds1`.`tabula_t`"), "{}", info.ddl);

        let rs = db.run("SELECT * FROM tabula_t WHERE id = 1").unwrap();
        assert_eq!(rs.columns, ["id", "name", "score", "tags", "ts"]);
        assert_eq!(
            rs.rows[0],
            [
                Cell::Int(1),
                Cell::Text("a".into()),
                Cell::Real(1.5),
                Cell::Text(r#"["x","y"]"#.into()),
                Cell::Text("2024-01-02T03:04:05.25Z".into())
            ]
        );

        // The SQL the data view generates for a page and its count.
        let q = PageQuery {
            schema: "ds1".into(),
            table: "tabula_t".into(),
            order: Some(("id".into(), true)),
            limit: 2,
            offset: 2,
            ..Default::default()
        };
        let (select, count) = Driver::BigQuery.page_sql(&q);
        let page = db.run(&select).unwrap();
        assert_eq!(page.rows.iter().map(|r| r[0].clone()).collect::<Vec<_>>(), [Cell::Int(3), Cell::Int(4)]);
        assert_eq!(db.run(&count).unwrap().rows, [vec![Cell::Int(5)]]);

        // Grid edits go through apply() one statement at a time.
        let edits = [
            "UPDATE `ds1`.`tabula_t` SET name = 'z' WHERE id = 2".to_string(),
            "DELETE FROM `ds1`.`tabula_t` WHERE id = 5".to_string(),
        ];
        assert!(db.apply(&edits).is_ok());
        let rs = db.run("SELECT name FROM tabula_t WHERE id = 2").unwrap();
        assert_eq!(rs.rows, [vec![Cell::Text("z".into())]]);
        assert_eq!(db.run(&count).unwrap().rows, [vec![Cell::Int(4)]]);

        let err = db.run("SELECT nope FROM tabula_t").unwrap_err();
        assert!(err.contains("Unrecognized name: nope"), "{}", err);
        db.run("DROP TABLE tabula_t").unwrap();
    }
}
