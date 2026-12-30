// Amazon DynamoDB over its JSON 1.0 HTTP API, plus the AWS Signature Version 4 client for
// AWS JSON-protocol services. Statements are PartiQL; browsing walks Scan pages.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{json_cell, util, Engine};
use crate::db::Cell;
use crate::driver::{first_keyword, ColumnInfo, ConnConfig, Continuation, PageQuery, RelKind, ResultSet, TableInfo, TableRef};

/// Most items `run` collects before it stops following NextToken.
const MAX_ROWS: usize = 10_000;
/// Most Scan requests one browse may spend skipping to its offset.
const MAX_SKIP_REQUESTS: usize = 500;

// --- AWS client -----------------------------------------------------------------------------

pub(super) struct Credentials {
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
}

/// The Authorization header value for an AWS Signature Version 4 request. `headers` are the
/// headers to sign (they must include `host` and `x-amz-date`), `query` is already canonical
/// (sorted and encoded) and `amz_date` is `YYYYMMDDTHHMMSSZ`.
#[allow(clippy::too_many_arguments)]
pub(super) fn sign_v4(
    creds: &Credentials,
    region: &str,
    service: &str,
    method: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    amz_date: &str,
) -> String {
    let mut headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.split_whitespace().collect::<Vec<_>>().join(" ")))
        .collect();
    headers.sort();
    let canonical_headers: String = headers.iter().map(|(k, v)| format!("{}:{}\n", k, v)).collect();
    let signed = headers.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    let request =
        format!("{}\n{}\n{}\n{}\n{}\n{}", method, path, query, canonical_headers, signed, hex(&Sha256::digest(body)));
    let date = amz_date.get(..8).unwrap_or(amz_date);
    let scope = format!("{}/{}/{}/aws4_request", date, region, service);
    let to_sign = format!("AWS4-HMAC-SHA256\n{}\n{}\n{}", amz_date, scope, hex(&Sha256::digest(request.as_bytes())));
    let mut key = hmac(format!("AWS4{}", creds.secret_key).as_bytes(), date.as_bytes());
    for part in [region, service, "aws4_request"] {
        key = hmac(&key, part.as_bytes());
    }
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        creds.access_key,
        scope,
        signed,
        hex(&hmac(&key, to_sign.as_bytes()))
    )
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Calendar date and time of day (UTC) for seconds since the Unix epoch:
/// (year, month, day, hour, minute, second).
pub(super) fn utc(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let (days, tod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month as u32, day as u32, (tod / 3600) as u32, (tod % 3600 / 60) as u32, (tod % 60) as u32)
}

fn amz_date(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = utc(secs);
    format!("{:04}{:02}{:02}T{:02}{:02}{:02}Z", y, mo, d, h, mi, s)
}

/// A signed client for an AWS JSON-protocol service (`X-Amz-Target: <prefix>.<Operation>`).
pub(super) struct Aws {
    agent: ureq::Agent,
    pub(super) url: String,
    host: String,
    path: String,
    pub(super) region: String,
    service: &'static str,
    target: &'static str,
    content_type: &'static str,
    creds: Credentials,
}

impl Aws {
    /// Region, endpoint and credentials from the connection form, falling back to the standard
    /// AWS environment variables when the keys are empty.
    pub(super) fn new(
        cfg: &ConnConfig,
        service: &'static str,
        target: &'static str,
        content_type: &'static str,
    ) -> Result<Aws, String> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let region = match cfg.param("region") {
            "" => env("AWS_REGION").or_else(|| env("AWS_DEFAULT_REGION")).unwrap_or_else(|| "us-east-1".into()),
            r => r.to_string(),
        };
        let creds = match (cfg.param("access_key"), cfg.param("secret_key")) {
            ("", _) | (_, "") => Credentials {
                access_key: env("AWS_ACCESS_KEY_ID").ok_or(
                    "No AWS credentials: enter an access key and secret key, \
                     or set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY.",
                )?,
                secret_key: env("AWS_SECRET_ACCESS_KEY").ok_or("AWS_SECRET_ACCESS_KEY is not set.")?,
                session_token: env("AWS_SESSION_TOKEN"),
            },
            (ak, sk) => Credentials {
                access_key: ak.to_string(),
                secret_key: sk.to_string(),
                session_token: Some(cfg.param("session_token").to_string()).filter(|t| !t.is_empty()),
            },
        };
        let url = match cfg.param("endpoint") {
            "" => format!("https://{}.{}.amazonaws.com/", service, region),
            e if e.contains("://") => e.to_string(),
            e => format!("https://{}", e),
        };
        let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(&url);
        let (host, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        Ok(Aws {
            agent: util::http(),
            host: host.to_string(),
            path: path.to_string(),
            url,
            region,
            service,
            target,
            content_type,
            creds,
        })
    }

    /// The headers of a signed request for `op` with this JSON body, at `secs` since the epoch.
    fn headers(&self, op: &str, payload: &str, secs: i64) -> Vec<(String, String)> {
        let mut headers = vec![
            ("content-type".to_string(), self.content_type.to_string()),
            ("host".to_string(), self.host.clone()),
            ("x-amz-date".to_string(), amz_date(secs)),
            ("x-amz-target".to_string(), format!("{}.{}", self.target, op)),
        ];
        if let Some(t) = &self.creds.session_token {
            headers.push(("x-amz-security-token".to_string(), t.clone()));
        }
        let pairs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let auth = sign_v4(
            &self.creds,
            &self.region,
            self.service,
            "POST",
            &self.path,
            "",
            &pairs,
            payload.as_bytes(),
            &headers[2].1,
        );
        headers.push(("authorization".to_string(), auth));
        headers
    }

    /// Call one API operation and return its JSON response.
    pub(super) fn call(&self, op: &str, body: &Value) -> Result<Value, String> {
        let payload = body.to_string();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let mut req = self.agent.post(&self.url);
        for (k, v) in self.headers(op, &payload, now) {
            req = req.set(&k, &v);
        }
        match req.send_string(&payload) {
            Ok(resp) => resp.into_json().map_err(|e| format!("Bad response from {}: {}", self.service, e)),
            Err(ureq::Error::Status(code, resp)) => Err(aws_error(code, &resp.into_string().unwrap_or_default())),
            Err(e) => Err(util::http_error(e)),
        }
    }
}

/// "ResourceNotFoundException: Requested resource not found" from an AWS JSON error body.
fn aws_error(code: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let kind = v["__type"].as_str().map(|t| t.rsplit('#').next().unwrap_or(t));
    let message = v["message"].as_str().or_else(|| v["Message"].as_str());
    match (kind, message) {
        (Some(k), Some(m)) => format!("{}: {}", k, m),
        (Some(m), None) | (None, Some(m)) => m.to_string(),
        (None, None) => format!("HTTP {}: {}", code, body.trim().chars().take(600).collect::<String>()),
    }
}

// --- DynamoDB engine ------------------------------------------------------------------------

pub struct DynamoDb {
    aws: Aws,
    /// Scan positions seen while browsing, (table, offset, ExclusiveStartKey), so the next page
    /// resumes instead of walking the table from the start.
    marks: Vec<(String, usize, Value)>,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let aws = Aws::new(cfg, "dynamodb", "DynamoDB_20120810", "application/x-amz-json-1.0")?;
    aws.call("ListTables", &json!({ "Limit": 1 }))?;
    Ok(Box::new(DynamoDb { aws, marks: Vec::new() }))
}

impl DynamoDb {
    fn describe(&self, table: &str) -> Result<Value, String> {
        Ok(self.aws.call("DescribeTable", &json!({ "TableName": table }))?["Table"].take())
    }

    fn scan(&self, table: &str, limit: usize, start: Option<&Value>) -> Result<Value, String> {
        let mut body = json!({ "TableName": table, "Limit": limit.max(1) });
        if let Some(k) = start {
            body["ExclusiveStartKey"] = k.clone();
        }
        self.aws.call("Scan", &body)
    }

    fn mark(&mut self, table: &str, offset: usize, key: &Value) {
        if !self.marks.iter().any(|(t, o, _)| t == table && *o == offset) {
            self.marks.push((table.to_string(), offset, key.clone()));
        }
        if self.marks.len() > 64 {
            self.marks.remove(0);
        }
    }

    fn query_pages(
        &self,
        query: &str,
        mut token: Option<String>,
        columns: &[String],
    ) -> Result<ResultSet, String> {
        let mut items = Vec::new();
        for _ in 0..MAX_SKIP_REQUESTS {
            let mut body = json!({ "Statement": query });
            if let Some(t) = &token {
                body["NextToken"] = json!(t);
            }
            let mut resp = self.aws.call("ExecuteStatement", &body)?;
            if let Value::Array(a) = resp["Items"].take() {
                items.extend(a);
            }
            token = resp["NextToken"].as_str().map(str::to_string);
            if token.is_none() || items.len() >= MAX_ROWS {
                break;
            }
        }
        if items.is_empty() && first_keyword(query) != "SELECT" {
            return Ok(ResultSet { affected: Some(1), ..Default::default() });
        }
        let mut result = items_to_rows(&items, columns);
        result.more = token.map(Continuation::DynamoDb);
        Ok(result)
    }
}

impl Engine for DynamoDb {
    fn version(&self) -> String {
        format!("DynamoDB ({})", self.aws.region)
    }

    /// One PartiQL statement. Writes report one affected item: PartiQL DML targets a single item.
    fn run(&mut self, query: &str) -> Result<ResultSet, String> {
        self.marks.clear();
        self.query_pages(query, None, &[])
    }

    fn more(&mut self, previous: &ResultSet) -> Result<ResultSet, String> {
        let Some(Continuation::DynamoDb(token)) = &previous.more else {
            return Err("Missing DynamoDB continuation token.".into());
        };
        if first_keyword(&previous.sql) != "SELECT" {
            return Err("Only SELECT results can be continued.".into());
        }
        self.query_pages(&previous.sql, Some(token.clone()), &previous.columns)
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let mut names = Vec::new();
        let mut start: Option<String> = None;
        loop {
            let mut body = json!({ "Limit": 100 });
            if let Some(s) = &start {
                body["ExclusiveStartTableName"] = json!(s);
            }
            let resp = self.aws.call("ListTables", &body)?;
            names.extend(
                resp["TableNames"].as_array().into_iter().flatten().filter_map(|n| n.as_str()).map(String::from),
            );
            start = resp["LastEvaluatedTableName"].as_str().map(String::from);
            if start.is_none() {
                break;
            }
        }
        names.sort();
        Ok(names.into_iter().map(|name| TableRef { schema: String::new(), name, kind: RelKind::Table }).collect())
    }

    fn table_info(&mut self, _schema: &str, table: &str) -> Result<TableInfo, String> {
        let desc = self.describe(table)?;
        let sample = self.scan(table, 100, None)?;
        Ok(describe_info(&desc, sample["Items"].as_array().map(Vec::as_slice).unwrap_or(&[])))
    }

    /// A page of a Scan. DynamoDB cannot skip items, so the offset is reached by scanning from
    /// the nearest remembered position. The order of a Scan is fixed; `q.order` is ignored.
    fn browse(&mut self, q: &PageQuery) -> Result<(ResultSet, Option<u64>), String> {
        let desc = self.describe(&q.table)?;
        let keys = key_names(&desc);
        let (mut pos, mut start) = self
            .marks
            .iter()
            .filter(|(t, o, _)| *t == q.table && *o <= q.offset)
            .max_by_key(|(_, o, _)| *o)
            .map(|(_, o, k)| (*o, Some(k.clone())))
            .unwrap_or((0, None));
        let mut done = false;
        let mut requests = 0;
        while pos < q.offset && !done {
            requests += 1;
            if requests > MAX_SKIP_REQUESTS {
                return Err("That page is too far into the table to reach by scanning; use a PartiQL query.".into());
            }
            let mut resp = self.scan(&q.table, (q.offset - pos).min(1000), start.as_ref())?;
            pos += resp["Items"].as_array().map_or(0, Vec::len);
            start = Some(resp["LastEvaluatedKey"].take()).filter(|k| !k.is_null());
            done = start.is_none();
        }
        if let Some(k) = &start {
            self.mark(&q.table, pos, k);
        }
        let mut items = Vec::new();
        while !done && items.len() < q.limit {
            let mut resp = self.scan(&q.table, q.limit - items.len(), start.as_ref())?;
            if let Value::Array(a) = resp["Items"].take() {
                items.extend(a);
            }
            start = Some(resp["LastEvaluatedKey"].take()).filter(|k| !k.is_null());
            done = start.is_none();
        }
        let end = pos + items.len();
        if let Some(k) = &start {
            self.mark(&q.table, end, k);
        }
        // ItemCount is refreshed only every few hours; the scan itself is exact once it ends.
        let total = if done { end as u64 } else { desc["ItemCount"].as_u64().unwrap_or(0).max(end as u64 + 1) };
        Ok((items_to_rows(&items, &keys), Some(total)))
    }
}

/// The partition key, then the sort key, of a table description.
fn key_names(desc: &Value) -> Vec<String> {
    let mut keys: Vec<(&str, &str)> = desc["KeySchema"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| Some((k["AttributeName"].as_str()?, k["KeyType"].as_str().unwrap_or(""))))
        .collect();
    keys.sort_by_key(|(_, t)| *t != "HASH");
    keys.into_iter().map(|(n, _)| n.to_string()).collect()
}

/// Columns (keys, index keys, then attributes seen in `sample`), indexes and DDL of a table.
fn describe_info(desc: &Value, sample: &[Value]) -> TableInfo {
    let defs: HashMap<&str, &str> = desc["AttributeDefinitions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| Some((d["AttributeName"].as_str()?, d["AttributeType"].as_str()?)))
        .collect();
    let mut info = TableInfo::default();
    let keys = key_names(desc);
    for (i, k) in keys.iter().enumerate() {
        info.columns.push(ColumnInfo {
            name: k.clone(),
            ty: type_name(defs.get(k.as_str()).copied().unwrap_or("")).into(),
            nullable: false,
            pk: true,
            extra: if i == 0 { "partition key" } else { "sort key" }.into(),
            ..Default::default()
        });
    }
    let mut extra: Vec<(&str, &str)> =
        defs.iter().filter(|(n, _)| !keys.iter().any(|k| k == *n)).map(|(n, t)| (*n, *t)).collect();
    extra.sort();
    for (name, ty) in extra {
        info.columns.push(ColumnInfo {
            name: name.into(),
            ty: type_name(ty).into(),
            nullable: true,
            extra: "index key".into(),
            ..Default::default()
        });
    }
    for item in sample.iter().filter_map(Value::as_object) {
        for (name, v) in item {
            if !info.columns.iter().any(|c| c.name == *name) {
                let tag = v.as_object().and_then(|o| o.keys().next()).map_or("", String::as_str);
                info.columns.push(ColumnInfo {
                    name: name.clone(),
                    ty: type_name(tag).into(),
                    nullable: true,
                    ..Default::default()
                });
            }
        }
    }
    for (kind, list) in [("global", "GlobalSecondaryIndexes"), ("local", "LocalSecondaryIndexes")] {
        for idx in desc[list].as_array().into_iter().flatten() {
            info.indexes.push((
                idx["IndexName"].as_str().unwrap_or("").to_string(),
                format!(
                    "{} ({}) projection {}",
                    kind,
                    key_names(idx).join(", "),
                    idx["Projection"]["ProjectionType"].as_str().unwrap_or("ALL")
                ),
            ));
        }
    }
    info.ddl = serde_json::to_string_pretty(desc).unwrap_or_default();
    info
}

fn type_name(tag: &str) -> &'static str {
    match tag {
        "S" => "String",
        "N" => "Number",
        "B" => "Binary",
        "BOOL" => "Boolean",
        "NULL" => "Null",
        "M" => "Map",
        "L" => "List",
        "SS" => "String set",
        "NS" => "Number set",
        "BS" => "Binary set",
        _ => "",
    }
}

/// Items as rows: `first` columns lead, the other attributes follow in name order.
fn items_to_rows(items: &[Value], first: &[String]) -> ResultSet {
    let mut columns: Vec<String> = first.to_vec();
    let mut index: HashMap<String, usize> = columns.iter().enumerate().map(|(i, c)| (c.clone(), i)).collect();
    let mut rest: Vec<&String> =
        items.iter().filter_map(Value::as_object).flat_map(|o| o.keys()).filter(|k| !index.contains_key(*k)).collect();
    rest.sort();
    rest.dedup();
    for name in rest {
        index.insert(name.clone(), columns.len());
        columns.push(name.clone());
    }
    let rows = items
        .iter()
        .filter_map(Value::as_object)
        .map(|item| {
            let mut row = vec![Cell::Null; columns.len()];
            for (k, v) in item {
                if let Some(&i) = index.get(k) {
                    row[i] = attr_cell(v);
                }
            }
            row
        })
        .collect();
    ResultSet { columns, rows, ..Default::default() }
}

/// A grid cell for an AttributeValue such as `{"N": "42"}`.
fn attr_cell(v: &Value) -> Cell {
    match v.as_object().and_then(|o| o.iter().next()) {
        Some((tag, Value::String(s))) if tag == "N" => {
            if let Ok(i) = s.parse() {
                Cell::Int(i)
            } else {
                s.parse::<f64>().ok().filter(|f| f.is_finite()).map_or_else(|| Cell::Text(s.clone()), Cell::Real)
            }
        }
        // S as is; B is already base64 text on the wire.
        Some((tag, Value::String(s))) if tag == "S" || tag == "B" => Cell::Text(s.clone()),
        _ => json_cell(&plain(v)),
    }
}

/// An AttributeValue as ordinary JSON: `{"M": {"a": {"N": "1"}}}` becomes `{"a": 1}`.
fn plain(v: &Value) -> Value {
    let Some((tag, inner)) = v.as_object().and_then(|o| o.iter().next()) else {
        return v.clone();
    };
    let number = |n: &Value| n.as_str().and_then(|s| s.parse().ok()).map_or_else(|| n.clone(), Value::Number);
    match tag.as_str() {
        "N" => number(inner),
        "NULL" => Value::Null,
        "M" => Value::Object(inner.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), plain(v))).collect()),
        "L" => Value::Array(inner.as_array().into_iter().flatten().map(plain).collect()),
        "NS" => Value::Array(inner.as_array().into_iter().flatten().map(number).collect()),
        _ => inner.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::Driver;

    #[test]
    fn load_more_uses_dynamo_token_and_keeps_sparse_columns_in_order() {
        let first = json!({"Items":vec![json!({"z":{"N":"1"}}); MAX_ROWS],"NextToken":"tok/2"});
        let (url, requests) = crate::engines::bigquery::tests::serve(vec![
            (200, "{}".into()),
            (200, first.to_string()),
            (200, r#"{"Items":[{"a":{"N":"2"}}]}"#.into()),
        ]);
        let mut cfg = ConnConfig::new(1, Driver::DynamoDb);
        cfg.params.insert("region".into(), "eu-west-1".into());
        cfg.params.insert("access_key".into(), "AK".into());
        cfg.params.insert("secret_key".into(), "SK".into());
        cfg.params.insert("endpoint".into(), url);
        let mut db = connect(&cfg).unwrap();
        let sql = "SELECT * FROM t";
        let mut rs = db.run(sql).unwrap();
        rs.sql = sql.into();
        assert_eq!(rs.rows.len(), MAX_ROWS);
        let next = db.more(&rs).unwrap();
        assert_eq!(next.columns, ["z", "a"]);
        assert_eq!(next.rows, [vec![Cell::Null, Cell::Int(2)]]);
        assert!(next.more.is_none());
        let body: Value = serde_json::from_str(&requests.try_iter().last().unwrap().1).unwrap();
        assert_eq!(body, json!({"Statement":sql, "NextToken":"tok/2"}));
    }

    fn example_creds() -> Credentials {
        Credentials {
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
        }
    }

    /// "get-vanilla" from the AWS Signature Version 4 test suite.
    #[test]
    fn sigv4_get_vanilla() {
        let auth = sign_v4(
            &example_creds(),
            "us-east-1",
            "service",
            "GET",
            "/",
            "",
            &[("Host", "example.amazonaws.com"), ("X-Amz-Date", "20150830T123600Z")],
            b"",
            "20150830T123600Z",
        );
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
             SignedHeaders=host;x-amz-date, \
             Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }

    /// The IAM ListUsers example from the Signature Version 4 documentation.
    #[test]
    fn sigv4_documented_iam_example() {
        let auth = sign_v4(
            &example_creds(),
            "us-east-1",
            "iam",
            "GET",
            "/",
            "Action=ListUsers&Version=2010-05-08",
            &[
                ("Content-Type", "application/x-www-form-urlencoded; charset=utf-8"),
                ("Host", "iam.amazonaws.com"),
                ("X-Amz-Date", "20150830T123600Z"),
            ],
            b"",
            "20150830T123600Z",
        );
        assert!(auth.ends_with(
            "SignedHeaders=content-type;host;x-amz-date, \
             Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7"
        ));
    }

    #[test]
    fn utc_calendar() {
        assert_eq!(utc(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc(1_440_938_160), (2015, 8, 30, 12, 36, 0));
        assert_eq!(utc(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(utc(-1), (1969, 12, 31, 23, 59, 59));
        assert_eq!(amz_date(1_440_938_160), "20150830T123600Z");
    }

    #[test]
    fn signed_request_headers() {
        let mut cfg = ConnConfig::new(1, Driver::DynamoDb);
        cfg.params.insert("region".into(), "eu-west-1".into());
        cfg.params.insert("access_key".into(), "AK".into());
        cfg.params.insert("secret_key".into(), "SK".into());
        cfg.params.insert("session_token".into(), "TOKEN".into());
        let aws = Aws::new(&cfg, "dynamodb", "DynamoDB_20120810", "application/x-amz-json-1.0").unwrap();
        assert_eq!(
            (aws.url.as_str(), aws.host.as_str()),
            ("https://dynamodb.eu-west-1.amazonaws.com/", "dynamodb.eu-west-1.amazonaws.com")
        );
        let h = aws.headers("ListTables", "{}", 1_440_938_160);
        let get = |k: &str| h.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()).unwrap();
        assert_eq!(get("x-amz-target"), "DynamoDB_20120810.ListTables");
        assert_eq!(get("x-amz-security-token"), "TOKEN");
        assert!(get("authorization").starts_with(
            "AWS4-HMAC-SHA256 Credential=AK/20150830/eu-west-1/dynamodb/aws4_request, \
             SignedHeaders=content-type;host;x-amz-date;x-amz-security-token;x-amz-target, Signature="
        ));
        cfg.params.insert("endpoint".into(), "http://localhost:8000".into());
        let local = Aws::new(&cfg, "dynamodb", "DynamoDB_20120810", "application/x-amz-json-1.0").unwrap();
        assert_eq!((local.host.as_str(), local.path.as_str()), ("localhost:8000", "/"));
    }

    #[test]
    fn errors_name_the_exception() {
        let body = r#"{"__type":"com.amazonaws.dynamodb.v20120810#ResourceNotFoundException","message":"Requested resource not found"}"#;
        assert_eq!(aws_error(400, body), "ResourceNotFoundException: Requested resource not found");
        assert_eq!(aws_error(500, "oops"), "HTTP 500: oops");
    }

    #[test]
    fn attribute_values() {
        let item: Value = serde_json::from_str(
            r#"{"pk":{"S":"a"},"n":{"N":"42"},"f":{"N":"1.5"},"big":{"N":"123456789012345678901234567890"},
                "b":{"BOOL":true},"z":{"NULL":true},"m":{"M":{"x":{"N":"1"},"l":{"L":[{"S":"s"},{"NULL":true}]}}},
                "ss":{"SS":["a","b"]},"ns":{"NS":["1","2.5"]},"bin":{"B":"AAEC"}}"#,
        )
        .unwrap();
        let rs = items_to_rows(&[item], &["pk".to_string()]);
        assert_eq!(rs.columns, ["pk", "b", "big", "bin", "f", "m", "n", "ns", "ss", "z"]);
        let cell = |c: &str| rs.rows[0][rs.col(c).unwrap()].clone();
        assert_eq!(cell("pk"), Cell::Text("a".into()));
        assert_eq!(cell("n"), Cell::Int(42));
        assert_eq!(cell("f"), Cell::Real(1.5));
        assert!(matches!(cell("big"), Cell::Real(_)));
        assert_eq!(cell("b"), Cell::Text("true".into()));
        assert_eq!(cell("z"), Cell::Null);
        // Key order depends on serde_json's `preserve_order`, which another engine's crate turns on.
        let Cell::Text(m) = cell("m") else { panic!("map should be text") };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&m).unwrap(), json!({"l": ["s", null], "x": 1}));
        assert_eq!(cell("ss"), Cell::Text(r#"["a","b"]"#.into()));
        assert_eq!(cell("ns"), Cell::Text("[1,2.5]".into()));
        assert_eq!(cell("bin"), Cell::Text("AAEC".into()));
    }

    #[test]
    fn table_description() {
        let desc: Value = serde_json::from_str(
            r#"{"TableName":"t","ItemCount":3,
                "KeySchema":[{"AttributeName":"sk","KeyType":"RANGE"},{"AttributeName":"pk","KeyType":"HASH"}],
                "AttributeDefinitions":[{"AttributeName":"pk","AttributeType":"S"},{"AttributeName":"sk","AttributeType":"N"},
                                        {"AttributeName":"g","AttributeType":"S"}],
                "GlobalSecondaryIndexes":[{"IndexName":"by_g","KeySchema":[{"AttributeName":"g","KeyType":"HASH"}],
                                           "Projection":{"ProjectionType":"KEYS_ONLY"}}]}"#,
        )
        .unwrap();
        let sample = [json!({"pk": {"S": "a"}, "sk": {"N": "1"}, "note": {"S": "x"}})];
        let info = describe_info(&desc, &sample);
        let cols: Vec<(&str, &str, bool)> =
            info.columns.iter().map(|c| (c.name.as_str(), c.ty.as_str(), c.pk)).collect();
        assert_eq!(
            cols,
            [("pk", "String", true), ("sk", "Number", true), ("g", "String", false), ("note", "String", false)]
        );
        assert_eq!(info.indexes, [("by_g".to_string(), "global (g) projection KEYS_ONLY".to_string())]);
        assert!(info.ddl.contains("\"TableName\": \"t\""));
    }

    // Live tests: docker run -d --name tabula-test-dynamodb -p 8000:8000 amazon/dynamodb-local
    fn live_cfg() -> ConnConfig {
        let mut cfg = ConnConfig::new(1, Driver::DynamoDb);
        let endpoint = std::env::var("TABULA_DYNAMODB_ENDPOINT").unwrap_or_else(|_| "http://localhost:8000".into());
        for (k, v) in
            [("region", "us-east-1"), ("access_key", "tabula"), ("secret_key", "tabula"), ("endpoint", &endpoint)]
        {
            cfg.params.insert(k.into(), v.into());
        }
        cfg
    }

    #[test]
    #[ignore]
    fn live_dynamodb() {
        let cfg = live_cfg();
        let mut db = connect(&cfg).expect("connect to DynamoDB Local");
        assert_eq!(db.version(), "DynamoDB (us-east-1)");
        let aws = Aws::new(&cfg, "dynamodb", "DynamoDB_20120810", "application/x-amz-json-1.0").unwrap();
        let _ = aws.call("DeleteTable", &json!({"TableName": "tabula_items"}));
        aws.call(
            "CreateTable",
            &json!({
                "TableName": "tabula_items",
                "KeySchema": [{"AttributeName": "pk", "KeyType": "HASH"}, {"AttributeName": "sk", "KeyType": "RANGE"}],
                "AttributeDefinitions": [{"AttributeName": "pk", "AttributeType": "S"},
                                         {"AttributeName": "sk", "AttributeType": "N"}],
                "BillingMode": "PAY_PER_REQUEST"
            }),
        )
        .unwrap();
        for i in 0..25 {
            aws.call(
                "PutItem",
                &json!({"TableName": "tabula_items", "Item": {
                    "pk": {"S": "p"}, "sk": {"N": i.to_string()}, "name": {"S": format!("item {}", i)},
                    "tags": {"SS": ["a", "b"]}, "meta": {"M": {"ok": {"BOOL": true}}}
                }}),
            )
            .unwrap();
        }

        assert!(db.tables().unwrap().iter().any(|t| t.name == "tabula_items" && t.schema.is_empty()));
        let info = db.table_info("", "tabula_items").unwrap();
        assert_eq!(info.pk_columns(), ["pk", "sk"]);
        assert!(info.columns.iter().any(|c| c.name == "tags" && c.ty == "String set"));
        assert!(info.ddl.contains("tabula_items"));

        let page = |db: &mut Box<dyn Engine>, offset, limit| {
            let q = PageQuery { table: "tabula_items".into(), offset, limit, ..Default::default() };
            db.browse(&q).unwrap()
        };
        let (first, total) = page(&mut db, 0, 10);
        assert_eq!(total, Some(25));
        assert_eq!(&first.columns[..2], ["pk", "sk"]);
        assert_eq!(first.rows.len(), 10);
        let (second, _) = page(&mut db, 10, 10);
        assert_eq!(second.rows[0][1], Cell::Int(10));
        let (last, total) = page(&mut db, 20, 10);
        assert_eq!((last.rows.len(), total), (5, Some(25)));
        let (jump, _) = page(&mut db, 13, 4);
        assert_eq!((jump.rows.len(), jump.rows[0][1].clone()), (4, Cell::Int(13)));

        let rs = db.run("SELECT * FROM tabula_items WHERE pk = 'p' AND sk = 3").unwrap();
        assert_eq!(rs.rows.len(), 1);
        assert_eq!(rs.rows[0][rs.col("name").unwrap()], Cell::Text("item 3".into()));
        assert_eq!(rs.rows[0][rs.col("meta").unwrap()], Cell::Text(r#"{"ok":true}"#.into()));
        assert_eq!(
            db.run("INSERT INTO tabula_items VALUE {'pk': 'q', 'sk': 1, 'name': 'new'}").unwrap().affected,
            Some(1)
        );
        db.run("UPDATE tabula_items SET name = 'changed' WHERE pk = 'q' AND sk = 1").unwrap();
        let rs = db.run("SELECT name FROM tabula_items WHERE pk = 'q'").unwrap();
        assert_eq!(rs.rows, [vec![Cell::Text("changed".into())]]);
        assert_eq!(db.run("SELECT * FROM tabula_items").unwrap().rows.len(), 26);
        let err = db.run("SELECT * FROM missing_table").unwrap_err();
        assert!(err.contains("ResourceNotFound"), "{}", err);
        aws.call("DeleteTable", &json!({"TableName": "tabula_items"})).unwrap();
    }
}
