// Redis through the synchronous `redis` client. Keys are exposed as virtual tables: "keys" lists every
// key, and one table per value type present ("strings", "hashes", "lists", "sets", "zsets", "streams")
// narrows it with a server-side SCAN TYPE filter. Commands typed in the editor run as-is.

use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, PageQuery, RelKind, ResultSet, SslPref, TableInfo, TableRef};
use crate::engines::{blob_text, Engine};
use redis::{Connection, ConnectionAddr, ConnectionInfo, ProtocolVersion, RedisConnectionInfo, RedisError, Value};
use serde_json::json;
use std::collections::HashSet;
use std::time::Duration;

/// Keys requested per SCAN round.
const SCAN_COUNT: usize = 1000;
/// SCAN rounds a single browse or table listing may take, so huge databases stay responsive.
const MAX_ROUNDS: usize = 300;
/// Bytes of a string value shown in the preview column.
const STRING_PREVIEW: usize = 1000;
/// Elements of a collection shown in the preview column.
const ELEMENT_PREVIEW: usize = 20;

/// Virtual table name, Redis TYPE name.
const TYPES: [(&str, &str); 6] = [
    ("strings", "string"),
    ("hashes", "hash"),
    ("lists", "list"),
    ("sets", "set"),
    ("zsets", "zset"),
    ("streams", "stream"),
];

struct Redis {
    con: Connection,
    db: i64,
    version: String,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let db = match cfg.database.trim() {
        "" => 0,
        s => s.parse::<i64>().map_err(|_| format!("The DB index must be a number, not \"{}\".", s))?,
    };
    // RESP3 gives typed maps and sets; servers older than 6.0 only speak RESP2.
    let mut con = match open(cfg, db, ProtocolVersion::RESP3) {
        Ok(c) => c,
        Err(_) => open(cfg, db, ProtocolVersion::RESP2)?,
    };
    let info: String = redis::cmd("INFO").arg("server").query(&mut con).map_err(describe)?;
    let version = info
        .lines()
        .find_map(|l| l.strip_prefix("redis_version:"))
        .or_else(|| info.lines().find_map(|l| l.strip_prefix("valkey_version:")))
        .unwrap_or("")
        .trim()
        .to_string();
    Ok(Box::new(Redis { con, db, version }))
}

fn open(cfg: &ConnConfig, db: i64, protocol: ProtocolVersion) -> Result<Connection, String> {
    let host = cfg.host_or_local().to_string();
    let port = cfg.port_or_default();
    let addr = if cfg.ssl == SslPref::Require {
        ConnectionAddr::TcpTls { host, port, insecure: true, tls_params: None }
    } else {
        ConnectionAddr::Tcp(host, port)
    };
    let non_empty = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
    let info = ConnectionInfo {
        addr,
        redis: RedisConnectionInfo {
            db,
            // A bare password (no ACL user) authenticates the default user.
            username: non_empty(&cfg.user),
            password: non_empty(&cfg.password),
            protocol,
        },
    };
    let client = redis::Client::open(info).map_err(describe)?;
    let con = client.get_connection_with_timeout(Duration::from_secs(10)).map_err(describe)?;
    con.set_read_timeout(Some(Duration::from_secs(60))).map_err(describe)?;
    Ok(con)
}

/// A readable message for a client or server error.
fn describe(e: RedisError) -> String {
    match (e.code(), e.detail()) {
        (Some(code), Some(detail)) => format!("{}: {}", code, detail),
        (Some(code), None) => code.to_string(),
        _ => e.to_string(),
    }
}

/// Split a command line into arguments. Double quotes allow \n \t \r \xHH \" \\ escapes, single quotes only \'.
fn tokenize(line: &str) -> Result<Vec<Vec<u8>>, String> {
    let mut args = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut arg: Vec<u8> = Vec::new();
        let push = |arg: &mut Vec<u8>, c: char| arg.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        match c {
            '"' | '\'' => {
                chars.next();
                loop {
                    match chars.next() {
                        None => return Err(format!("Unbalanced quotes: missing closing {}", c)),
                        Some(q) if q == c => break,
                        Some('\\') => match (c, chars.next()) {
                            (_, None) => return Err("Unbalanced quotes: dangling backslash".into()),
                            ('\'', Some('\'')) => arg.push(b'\''),
                            ('\'', Some(o)) => {
                                arg.push(b'\\');
                                push(&mut arg, o);
                            }
                            ('"', Some('n')) => arg.push(b'\n'),
                            ('"', Some('t')) => arg.push(b'\t'),
                            ('"', Some('r')) => arg.push(b'\r'),
                            ('"', Some('x')) => {
                                let hex: String = chars.clone().take(2).collect();
                                match u8::from_str_radix(&hex, 16) {
                                    Ok(b) if hex.len() == 2 => {
                                        arg.push(b);
                                        chars.next();
                                        chars.next();
                                    }
                                    _ => arg.push(b'x'),
                                }
                            }
                            (_, Some(o)) => push(&mut arg, o),
                        },
                        Some(o) => push(&mut arg, o),
                    }
                }
                if chars.peek().is_some_and(|n| !n.is_whitespace()) {
                    return Err("Closing quote must be followed by a space".into());
                }
            }
            _ => {
                while let Some(&n) = chars.peek() {
                    if n.is_whitespace() {
                        break;
                    }
                    push(&mut arg, n);
                    chars.next();
                }
            }
        }
        args.push(arg);
    }
    Ok(args)
}

/// Text of a scalar reply, or compact JSON for nested ones.
fn value_text(v: &Value) -> String {
    match value_json(v) {
        serde_json::Value::String(s) => s,
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn value_json(v: &Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        Value::Nil => J::Null,
        Value::Int(i) => json!(i),
        Value::BulkString(b) => J::String(blob_text(b)),
        Value::SimpleString(s) => J::String(s.clone()),
        Value::Okay => J::String("OK".into()),
        Value::Double(f) => serde_json::Number::from_f64(*f).map_or_else(|| J::String(f.to_string()), J::Number),
        Value::Boolean(b) => J::Bool(*b),
        Value::VerbatimString { text, .. } => J::String(text.clone()),
        Value::BigNumber(n) => J::String(n.to_string()),
        Value::Array(items) | Value::Set(items) | Value::Push { data: items, .. } => {
            J::Array(items.iter().map(value_json).collect())
        }
        Value::Map(pairs) => J::Object(pairs.iter().map(|(k, v)| (value_text(k), value_json(v))).collect()),
        Value::Attribute { data, .. } => value_json(data),
        Value::ServerError(e) => J::String(format!("{}: {}", e.code(), e.details().unwrap_or(""))),
    }
}

fn value_cell(v: &Value) -> Cell {
    match v {
        Value::Nil => Cell::Null,
        Value::Int(i) => Cell::Int(*i),
        Value::Double(f) => Cell::Real(*f),
        Value::Array(_) | Value::Set(_) | Value::Map(_) | Value::Push { .. } => Cell::Text(value_text(v)),
        other => Cell::Text(value_text(other)),
    }
}

/// A command reply as a result set: scalars give one row, lists (index, value), maps (field, value).
fn reply_rows(v: &Value) -> ResultSet {
    let mut rs = ResultSet::default();
    match v {
        Value::Array(items) | Value::Set(items) | Value::Push { data: items, .. } => {
            rs.columns = vec!["index".into(), "value".into()];
            rs.rows = items.iter().enumerate().map(|(i, x)| vec![Cell::Int(i as i64), value_cell(x)]).collect();
        }
        Value::Map(pairs) => {
            rs.columns = vec!["field".into(), "value".into()];
            rs.rows = pairs.iter().map(|(k, x)| vec![Cell::Text(value_text(k)), value_cell(x)]).collect();
        }
        Value::Attribute { data, .. } => return reply_rows(data),
        Value::Okay | Value::SimpleString(_) => {
            rs.columns = vec!["result".into()];
            rs.rows = vec![vec![Cell::Text(value_text(v))]];
        }
        other => {
            rs.columns = vec!["value".into()];
            rs.rows = vec![vec![value_cell(other)]];
        }
    }
    rs
}

/// Field/value pairs from a map, an array of pairs, or a flat RESP2 array.
fn pairs(v: &Value) -> Vec<(&Value, &Value)> {
    match v {
        Value::Map(p) => p.iter().map(|(k, v)| (k, v)).collect(),
        Value::Array(items) if items.iter().all(|i| matches!(i, Value::Array(a) if a.len() == 2)) => items
            .iter()
            .filter_map(|i| match i {
                Value::Array(a) => Some((&a[0], &a[1])),
                _ => None,
            })
            .collect(),
        Value::Array(items) => items.chunks_exact(2).map(|c| (&c[0], &c[1])).collect(),
        _ => Vec::new(),
    }
}

fn cmd_with(name: &str, key: &[u8], extra: &[&str]) -> redis::Cmd {
    let mut c = redis::cmd(name);
    c.arg(key);
    for a in extra {
        c.arg(*a);
    }
    c
}

impl Redis {
    fn schema(&self) -> String {
        format!("db{}", self.db)
    }

    /// Walk SCAN until `want` keys matching `ty` were found, the keyspace ended or the round cap hit.
    fn scan(&mut self, ty: Option<&str>, want: usize) -> Result<Vec<Vec<u8>>, String> {
        let mut keys: Vec<Vec<u8>> = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = 0u64;
        for _ in 0..MAX_ROUNDS {
            let mut c = redis::cmd("SCAN");
            c.arg(cursor).arg("COUNT").arg(SCAN_COUNT);
            if let Some(t) = ty {
                c.arg("TYPE").arg(t);
            }
            let (next, batch): (u64, Vec<Vec<u8>>) = c.query(&mut self.con).map_err(describe)?;
            // SCAN may return a key more than once.
            keys.extend(batch.into_iter().filter(|k| seen.insert(k.clone())));
            cursor = next;
            if cursor == 0 || keys.len() >= want {
                break;
            }
        }
        Ok(keys)
    }

    /// Size and a short preview of one key's value, as pipeline commands for its type.
    fn preview_cmds(key: &[u8], ty: &str) -> [redis::Cmd; 2] {
        let n = ELEMENT_PREVIEW.to_string();
        let last = (ELEMENT_PREVIEW - 1).to_string();
        match ty {
            "string" => {
                [cmd_with("STRLEN", key, &[]), cmd_with("GETRANGE", key, &["0", &(STRING_PREVIEW - 1).to_string()])]
            }
            "hash" => [cmd_with("HLEN", key, &[]), cmd_with("HSCAN", key, &["0", "COUNT", &n])],
            "list" => [cmd_with("LLEN", key, &[]), cmd_with("LRANGE", key, &["0", &last])],
            "set" => [cmd_with("SCARD", key, &[]), cmd_with("SSCAN", key, &["0", "COUNT", &n])],
            "zset" => [cmd_with("ZCARD", key, &[]), cmd_with("ZRANGE", key, &["0", &last, "WITHSCORES"])],
            "stream" => [cmd_with("XLEN", key, &[]), cmd_with("XRANGE", key, &["-", "+", "COUNT", "5"])],
            // Modules' types have no generic size or preview.
            _ => [cmd_with("TYPE", key, &[]), cmd_with("TYPE", key, &[])],
        }
    }

    /// The preview cell text for a reply to the second `preview_cmds` command; `size` is the first's.
    fn preview_text(ty: &str, v: &Value, size: &Cell) -> String {
        let size = match size {
            Cell::Int(n) => *n as usize,
            _ => 0,
        };
        let (text, shown) = match ty {
            "string" => {
                let bytes = match v {
                    Value::BulkString(b) => b.as_slice(),
                    _ => &[],
                };
                (blob_text(bytes), bytes.len())
            }
            "hash" | "set" => {
                // HSCAN/SSCAN reply with [cursor, [items…]].
                let items = match v {
                    Value::Array(a) if a.len() == 2 => &a[1],
                    other => other,
                };
                let json = if ty == "hash" {
                    let pairs = pairs(items).into_iter().take(ELEMENT_PREVIEW);
                    serde_json::Value::Object(pairs.map(|(k, v)| (value_text(k), value_json(v))).collect())
                } else {
                    let all = value_json(items);
                    serde_json::Value::Array(
                        all.as_array().into_iter().flatten().take(ELEMENT_PREVIEW).cloned().collect(),
                    )
                };
                (json.to_string(), json.as_object().map_or_else(|| json.as_array().map_or(0, |a| a.len()), |o| o.len()))
            }
            "zset" => {
                let members: serde_json::Map<_, _> =
                    pairs(v).into_iter().map(|(m, s)| (value_text(m), value_json(s))).collect();
                let n = members.len();
                (serde_json::Value::Object(members).to_string(), n)
            }
            _ => {
                let json = value_json(v);
                let n = json.as_array().map_or(0, |a| a.len());
                (json.to_string(), n)
            }
        };
        if size > shown {
            format!("{}…", text)
        } else {
            text
        }
    }

    fn page(&mut self, keys: &[Vec<u8>]) -> Result<ResultSet, String> {
        let mut rs = ResultSet {
            columns: ["key", "type", "ttl", "size", "value"].map(String::from).to_vec(),
            ..ResultSet::default()
        };
        if keys.is_empty() {
            return Ok(rs);
        }
        let mut meta = redis::pipe();
        for k in keys {
            meta.add_command(cmd_with("TYPE", k, &[])).add_command(cmd_with("TTL", k, &[]));
        }
        let meta: Vec<Value> = meta.query(&mut self.con).map_err(describe)?;
        let live: Vec<(&Vec<u8>, String, &Value)> = keys
            .iter()
            .zip(meta.chunks(2))
            .map(|(k, m)| (k, value_text(&m[0]), &m[1]))
            .filter(|(_, ty, _)| ty != "none")
            .collect();
        let mut detail = redis::pipe();
        for (k, ty, _) in &live {
            for c in Self::preview_cmds(k, ty) {
                detail.add_command(c);
            }
        }
        let detail: Vec<Value> = detail.query(&mut self.con).map_err(describe)?;
        for ((k, ty, ttl), d) in live.iter().zip(detail.chunks(2)) {
            let size = if matches!(ty.as_str(), "string" | "hash" | "list" | "set" | "zset" | "stream") {
                value_cell(&d[0])
            } else {
                Cell::Null
            };
            let preview = Self::preview_text(ty, &d[1], &size);
            // -1 means "no expiry".
            let ttl = match ttl {
                Value::Int(t) if *t >= 0 => Cell::Int(*t),
                _ => Cell::Null,
            };
            rs.rows.push(vec![Cell::Text(blob_text(k)), Cell::Text(ty.clone()), ttl, size, Cell::Text(preview)]);
        }
        Ok(rs)
    }
}

impl Engine for Redis {
    fn version(&self) -> String {
        format!("Redis {}", self.version)
    }

    fn run(&mut self, query: &str) -> Result<ResultSet, String> {
        let mut args = tokenize(query)?.into_iter();
        let name = args.next().ok_or("Type a Redis command, e.g. PING")?;
        let mut c = redis::cmd(&String::from_utf8_lossy(&name));
        for a in args {
            c.arg(a.as_slice());
        }
        let started = std::time::Instant::now();
        let reply: Value = c.query(&mut self.con).map_err(describe)?;
        let mut rs = reply_rows(&reply);
        rs.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(rs)
    }

    /// One "keys" table and one table per value type found in a sample of the keyspace.
    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let schema = self.schema();
        let mut found = HashSet::new();
        let mut cursor = 0u64;
        for _ in 0..MAX_ROUNDS.min(20) {
            let (next, keys): (u64, Vec<Vec<u8>>) =
                redis::cmd("SCAN").arg(cursor).arg("COUNT").arg(SCAN_COUNT).query(&mut self.con).map_err(describe)?;
            if !keys.is_empty() {
                let mut p = redis::pipe();
                for k in &keys {
                    p.add_command(cmd_with("TYPE", k, &[]));
                }
                let types: Vec<String> = p.query(&mut self.con).map_err(describe)?;
                found.extend(types);
            }
            cursor = next;
            if cursor == 0 || TYPES.iter().all(|(_, t)| found.contains(*t)) {
                break;
            }
        }
        let mut tables = vec![TableRef { schema: schema.clone(), name: "keys".into(), kind: RelKind::Table }];
        for (name, ty) in TYPES {
            if found.contains(ty) {
                tables.push(TableRef { schema: schema.clone(), name: name.into(), kind: RelKind::Table });
            }
        }
        tables.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(tables)
    }

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let col = |name: &str, ty: &str, nullable: bool, pk: bool, extra: &str| ColumnInfo {
            name: name.into(),
            ty: ty.into(),
            nullable,
            default: None,
            pk,
            extra: extra.into(),
        };
        let columns = vec![
            col("key", "string", false, true, ""),
            col("type", "string", false, false, "string, hash, list, set, zset or stream"),
            col("ttl", "integer", true, false, "seconds to expiry; NULL without expiry"),
            col("size", "integer", true, false, "bytes, fields, elements or members"),
            col("value", "string", true, false, "preview of the value"),
        ];
        let what = match TYPES.iter().find(|(n, _)| *n == table) {
            Some((_, ty)) => format!("keys of type {}", ty),
            None => "all keys".to_string(),
        };
        Ok(TableInfo {
            columns,
            indexes: Vec::new(),
            ddl: format!(
                "-- Virtual table: {} in {} of {}.\n-- Use the command editor to modify keys.",
                what,
                schema,
                self.version()
            ),
        })
    }

    fn browse(&mut self, q: &PageQuery) -> Result<(ResultSet, Option<u64>), String> {
        let ty = TYPES.iter().find(|(n, _)| *n == q.table).map(|(_, t)| *t);
        let mut keys = self.scan(ty, q.offset + q.limit)?;
        let mut keys: Vec<Vec<u8>> = keys.drain(..).skip(q.offset).take(q.limit).collect();
        // SCAN has no order of its own; sorting by key is the one order that can be honoured.
        if let Some((col, asc)) = &q.order {
            if col == "key" {
                keys.sort();
                if !asc {
                    keys.reverse();
                }
            }
        }
        let total =
            if ty.is_none() { Some(redis::cmd("DBSIZE").query::<u64>(&mut self.con).map_err(describe)?) } else { None };
        Ok((self.page(&keys)?, total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::Driver;

    fn strs(v: Vec<Vec<u8>>) -> Vec<String> {
        v.into_iter().map(|b| String::from_utf8_lossy(&b).into_owned()).collect()
    }

    #[test]
    fn tokenizes_quotes_and_escapes() {
        assert_eq!(strs(tokenize(r#"SET "a b" 'x y'"#).unwrap()), ["SET", "a b", "x y"]);
        assert_eq!(strs(tokenize("  HGETALL   user:1 ").unwrap()), ["HGETALL", "user:1"]);
        assert_eq!(strs(tokenize(r#"SET k "line\nbreak \"q\" \x41""#).unwrap()), ["SET", "k", "line\nbreak \"q\" A"]);
        assert_eq!(strs(tokenize(r"SET k 'it\'s \n'").unwrap()), ["SET", "k", "it's \\n"]);
        assert_eq!(strs(tokenize(r#"SET k """#).unwrap()), ["SET", "k", ""]);
        assert!(tokenize(r#"SET "oops"#).is_err());
        assert!(tokenize(r#"SET "a"b"#).is_err());
    }

    #[test]
    fn renders_replies() {
        let rs = reply_rows(&Value::Nil);
        assert_eq!((rs.columns.as_slice(), rs.rows.len()), (&["value".to_string()][..], 1));
        assert!(matches!(rs.rows[0][0], Cell::Null));
        let rs = reply_rows(&Value::Okay);
        assert_eq!(rs.text(0, 0), "OK");
        let rs = reply_rows(&Value::Array(vec![Value::BulkString(b"a".to_vec()), Value::Int(2)]));
        assert_eq!(rs.columns, ["index", "value"]);
        assert!(matches!(rs.rows[1][1], Cell::Int(2)));
        let rs = reply_rows(&Value::Map(vec![(Value::BulkString(b"f".to_vec()), Value::BulkString(b"v".to_vec()))]));
        assert_eq!((rs.columns[0].as_str(), rs.text(0, 0), rs.text(0, 1)), ("field", "f".into(), "v".into()));
    }

    #[test]
    fn pairs_accept_every_shape() {
        let b = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let flat = Value::Array(vec![b("a"), Value::Int(1), b("b"), Value::Int(2)]);
        let nested =
            Value::Array(vec![Value::Array(vec![b("a"), Value::Int(1)]), Value::Array(vec![b("b"), Value::Int(2)])]);
        assert_eq!(pairs(&flat).len(), 2);
        assert_eq!(pairs(&nested).len(), 2);
    }

    // --- live tests: docker run -d -p 16379:6379 redis:7-alpine (REDIS_HOST/PORT/PASSWORD override) ---

    fn live_cfg(db: &str) -> ConnConfig {
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        let mut cfg = ConnConfig::new(0, Driver::Redis);
        cfg.host = env("REDIS_HOST", "127.0.0.1");
        cfg.port = env("REDIS_PORT", "16379").parse().unwrap();
        cfg.user = String::new();
        cfg.password = env("REDIS_PASSWORD", "");
        cfg.database = db.to_string();
        cfg
    }

    #[test]
    #[ignore]
    fn live_roundtrip() {
        let mut e = connect(&live_cfg("5")).unwrap();
        assert!(e.version().starts_with("Redis 7"), "{}", e.version());
        e.run("FLUSHDB").unwrap();
        assert_eq!(e.run("SET \"a b\" 'x y'").unwrap().text(0, 0), "OK");
        e.run("HSET user:1 name Ann age 30").unwrap();
        e.run("RPUSH queue a b c").unwrap();
        e.run("SADD tags x y").unwrap();
        e.run("ZADD board 1.5 ann 2 bob").unwrap();
        e.run("XADD events * kind login").unwrap();
        for i in 0..25 {
            e.run(&format!("SET bulk:{} {}", i, i)).unwrap();
        }
        e.run("EXPIRE user:1 1000").unwrap();

        let rs = e.run("HGETALL user:1").unwrap();
        assert_eq!(rs.columns, ["field", "value"]);
        assert_eq!(rs.rows.len(), 2);
        assert_eq!(e.run("GET missing").unwrap().rows[0][0].display(), "NULL");
        assert!(matches!(e.run("INCR bulk:3").unwrap().rows[0][0], Cell::Int(4)));
        assert_eq!(e.run("LRANGE queue 0 -1").unwrap().rows.len(), 3);
        let err = e.run("LPUSH \"a b\" x").unwrap_err();
        assert!(err.contains("WRONGTYPE"), "{}", err);
        assert!(e.run("NOSUCHCOMMAND").is_err());

        let tables = e.tables().unwrap();
        let names: Vec<&str> = tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["hashes", "keys", "lists", "sets", "streams", "strings", "zsets"]);
        assert!(tables.iter().all(|t| t.schema == "db5"));
        let info = e.table_info("db5", "keys").unwrap();
        assert_eq!(info.columns.len(), 5);

        let q = |table: &str, limit, offset| PageQuery {
            schema: "db5".into(),
            table: table.into(),
            limit,
            offset,
            ..PageQuery::default()
        };
        let (rs, total) = e.browse(&q("keys", 10, 0)).unwrap();
        assert_eq!((rs.rows.len(), total), (10, Some(31)));
        let (rs2, _) = e.browse(&q("keys", 10, 25)).unwrap();
        assert_eq!(rs2.rows.len(), 6);
        let mut all: Vec<String> = Vec::new();
        for off in [0, 10, 20, 30] {
            let page = e.browse(&q("keys", 10, off)).unwrap().0;
            all.extend((0..page.rows.len()).map(|i| page.text(i, 0)));
        }
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 31);

        let (hashes, total) = e.browse(&q("hashes", 10, 0)).unwrap();
        assert_eq!((hashes.rows.len(), total), (1, None));
        assert_eq!(hashes.text(0, 0), "user:1");
        assert_eq!(hashes.text(0, 1), "hash");
        assert!(matches!(hashes.rows[0][2], Cell::Int(t) if t > 0 && t <= 1000));
        assert!(matches!(hashes.rows[0][3], Cell::Int(2)));
        let v: serde_json::Value = serde_json::from_str(&hashes.text(0, 4)).unwrap();
        assert_eq!(v, json!({"name": "Ann", "age": "30"}));
        let (strings, _) = e.browse(&q("strings", 100, 0)).unwrap();
        assert_eq!(strings.rows.len(), 26);
        let (lists, _) = e.browse(&q("lists", 10, 0)).unwrap();
        assert_eq!(lists.text(0, 4), r#"["a","b","c"]"#);
        let (zsets, _) = e.browse(&q("zsets", 10, 0)).unwrap();
        assert_eq!(zsets.text(0, 4), r#"{"ann":1.5,"bob":2.0}"#);
        let (streams, _) = e.browse(&q("streams", 10, 0)).unwrap();
        assert!(streams.text(0, 4).contains("login"), "{}", streams.text(0, 4));
        let (sets, _) = e.browse(&q("sets", 10, 0)).unwrap();
        assert_eq!(sets.text(0, 3), "2");
        let mut desc = q("strings", 3, 0);
        desc.order = Some(("key".into(), false));
        let (rs, _) = e.browse(&desc).unwrap();
        assert!(rs.text(0, 0) >= rs.text(1, 0) && rs.text(1, 0) >= rs.text(2, 0));

        e.run("FLUSHDB").unwrap();
        let (rs, total) = e.browse(&q("keys", 10, 0)).unwrap();
        assert_eq!((rs.rows.len(), total), (0, Some(0)));
    }

    #[test]
    #[ignore]
    fn live_password() {
        // Needs `redis-server --requirepass secret` on REDIS_AUTH_PORT (default 16380).
        let port = std::env::var("REDIS_AUTH_PORT").unwrap_or_else(|_| "16380".into());
        let mut cfg = live_cfg("0");
        cfg.port = port.parse().unwrap();
        cfg.password = "secret".into();
        let mut e = connect(&cfg).unwrap();
        assert_eq!(e.run("PING").unwrap().text(0, 0), "PONG");
        cfg.password = "wrong".into();
        let err = connect(&cfg).err().unwrap();
        assert!(err.to_lowercase().contains("authentication"), "{}", err);
        cfg.password = String::new();
        assert!(connect(&cfg).is_err());
    }
}
