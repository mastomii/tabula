// MongoDB through the synchronous `mongodb` driver. Collections are tables whose columns are the
// top-level keys of their documents. The query editor takes mongo-shell style calls such as
// `db.users.find({age: {$gt: 21}}).sort({age: 1}).limit(10)` or a raw JSON database command.

use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, PageQuery, RelKind, ResultSet, SslPref, TableInfo, TableRef};
use crate::engines::Engine;
use mongodb::bson::{doc, oid::ObjectId, spec::ElementType, Bson, DateTime, Decimal128, Document, Regex};
use mongodb::error::{ErrorKind, WriteFailure};
use mongodb::options::ClientOptions;
use mongodb::results::CollectionType;
use mongodb::sync::Client;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Rows returned by a query that sets no limit of its own.
const DEFAULT_LIMIT: usize = 1000;
/// Documents sampled to infer a collection's columns.
const SAMPLE: i64 = 100;
/// Databases that hold server internals rather than user data.
const SYSTEM_DBS: [&str; 3] = ["admin", "local", "config"];

struct Mongo {
    client: Client,
    /// Database used by `db.<collection>…` statements; changed by `use <name>`.
    db: String,
    /// The one database to list, when the connection names it.
    only_db: Option<String>,
    version: String,
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let mut opts = ClientOptions::parse(build_uri(cfg)).run().map_err(err)?;
    opts.connect_timeout.get_or_insert(Duration::from_secs(10));
    opts.server_selection_timeout.get_or_insert(Duration::from_secs(10));
    let default_db = opts.default_database.clone();
    let client = Client::with_options(opts).map_err(err)?;
    let only_db = Some(cfg.database.trim().to_string()).filter(|d| !d.is_empty()).or(default_db);
    let db = only_db.clone().unwrap_or_else(|| "test".into());
    let info = client.database("admin").run_command(doc! { "buildInfo": 1 }).run().map_err(err)?;
    let version = info.get_str("version").unwrap_or("").to_string();
    Ok(Box::new(Mongo { client, db, only_db, version }))
}

/// The server's own message for command errors, else the driver's.
fn err(e: mongodb::error::Error) -> String {
    match *e.kind {
        ErrorKind::Command(ref c) => format!("{} ({}): {}", c.code_name, c.code, c.message),
        ErrorKind::Write(WriteFailure::WriteError(ref w)) => {
            format!("{} ({}): {}", w.code_name.clone().unwrap_or_default(), w.code, w.message)
        }
        _ => e.to_string(),
    }
}

/// The connection string: the `uri` parameter when set, else one built from the form fields.
fn build_uri(cfg: &ConnConfig) -> String {
    let uri = cfg.param("uri");
    if !uri.is_empty() {
        return uri.to_string();
    }
    let host = cfg.host_or_local();
    let mut s = String::from("mongodb://");
    if !cfg.user.trim().is_empty() {
        s.push_str(&format!("{}:{}@", percent_encode(cfg.user.trim()), percent_encode(&cfg.password)));
    }
    s.push_str(host);
    // A comma means a replica-set seed list that already carries its ports.
    if !host.contains(',') {
        s.push_str(&format!(":{}", cfg.port_or_default()));
    }
    s.push('/');
    s.push_str(&percent_encode(cfg.database.trim()));
    let mut query = Vec::new();
    if !cfg.user.trim().is_empty() {
        let source = Some(cfg.param("auth_source")).filter(|a| !a.is_empty()).unwrap_or("admin");
        query.push(format!("authSource={}", percent_encode(source)));
    }
    if cfg.ssl == SslPref::Require {
        query.push("tls=true".into());
        query.push("tlsAllowInvalidCertificates=true".into());
    }
    if !query.is_empty() {
        s.push('?');
        s.push_str(&query.join("&"));
    }
    s
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

// --- relaxed shell syntax -----------------------------------------------------------------

/// Parser for the argument syntax of mongo-shell calls: JSON plus unquoted keys, single quotes,
/// comments, trailing commas, regex literals and helpers such as ObjectId("…") and ISODate("…").
struct Parser {
    s: Vec<char>,
    i: usize,
}

type Parsed<T> = Result<T, String>;

impl Parser {
    fn new(text: &str) -> Parser {
        Parser { s: text.chars().collect(), i: 0 }
    }

    fn fail<T>(&self, msg: &str) -> Parsed<T> {
        Err(format!("{} at position {}", msg, self.i + 1))
    }

    /// Skip whitespace and comments, then look at the next character.
    fn peek(&mut self) -> Option<char> {
        while let Some(&c) = self.s.get(self.i) {
            if c.is_whitespace() {
                self.i += 1;
            } else if c == '/' && self.s.get(self.i + 1) == Some(&'/') {
                while self.s.get(self.i).is_some_and(|&c| c != '\n') {
                    self.i += 1;
                }
            } else if c == '/' && self.s.get(self.i + 1) == Some(&'*') {
                self.i += 2;
                while self.i < self.s.len() && !(self.s[self.i - 1] == '*' && self.s[self.i] == '/') {
                    self.i += 1;
                }
                self.i += 1;
            } else {
                return Some(c);
            }
        }
        None
    }

    fn eat(&mut self, c: char) -> bool {
        let hit = self.peek() == Some(c);
        if hit {
            self.i += 1;
        }
        hit
    }

    fn expect(&mut self, c: char) -> Parsed<()> {
        if self.eat(c) {
            Ok(())
        } else {
            self.fail(&format!("Expected '{}'", c))
        }
    }

    fn at_end(&mut self) -> bool {
        self.peek().is_none()
    }

    fn ident(&mut self) -> String {
        let start = self.i;
        while self.s.get(self.i).is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '$') {
            self.i += 1;
        }
        self.s[start..self.i].iter().collect()
    }

    fn value(&mut self) -> Parsed<Bson> {
        match self.peek() {
            None => self.fail("Unexpected end of input"),
            Some('{') => Ok(extended(self.object()?)),
            Some('[') => Ok(Bson::Array(self.list(']')?)),
            Some(q @ ('"' | '\'')) => Ok(Bson::String(self.string(q)?)),
            Some('/') => self.regex(),
            Some(c) if c.is_ascii_digit() || c == '-' || c == '+' || c == '.' => self.number(),
            Some(c) if c.is_alphabetic() || c == '_' || c == '$' => {
                let name = self.ident();
                if self.eat('(') {
                    let args = self.list(')')?;
                    return self.helper(&name, &args);
                }
                match name.as_str() {
                    "true" => Ok(Bson::Boolean(true)),
                    "false" => Ok(Bson::Boolean(false)),
                    "null" | "undefined" => Ok(Bson::Null),
                    "NaN" => Ok(Bson::Double(f64::NAN)),
                    "Infinity" => Ok(Bson::Double(f64::INFINITY)),
                    _ => self.fail(&format!("Unexpected word '{}'", name)),
                }
            }
            Some(c) => self.fail(&format!("Unexpected '{}'", c)),
        }
    }

    fn object(&mut self) -> Parsed<Document> {
        self.expect('{')?;
        let mut d = Document::new();
        while !self.eat('}') {
            let key = match self.peek() {
                Some(q @ ('"' | '\'')) => self.string(q)?,
                Some(c) if c.is_alphanumeric() || c == '_' || c == '$' => self.ident(),
                _ => return self.fail("Expected a key"),
            };
            self.expect(':')?;
            let v = self.value()?;
            d.insert(key, v);
            if !self.eat(',') {
                self.expect('}')?;
                break;
            }
        }
        Ok(d)
    }

    /// Comma-separated values up to the closing bracket; the opening one is already consumed.
    fn list(&mut self, close: char) -> Parsed<Vec<Bson>> {
        if close == ']' {
            self.expect('[')?;
        }
        let mut items = Vec::new();
        while !self.eat(close) {
            items.push(self.value()?);
            if !self.eat(',') {
                self.expect(close)?;
                break;
            }
        }
        Ok(items)
    }

    fn string(&mut self, quote: char) -> Parsed<String> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let Some(&c) = self.s.get(self.i) else { return self.fail("Unterminated string") };
            self.i += 1;
            match c {
                c if c == quote => return Ok(out),
                '\\' => {
                    let Some(&e) = self.s.get(self.i) else { return self.fail("Unterminated string") };
                    self.i += 1;
                    match e {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        'u' => {
                            let hex: String = self.s.iter().skip(self.i).take(4).collect();
                            match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                                Some(ch) => out.push(ch),
                                None => return self.fail("Bad \\u escape"),
                            }
                            self.i += 4;
                        }
                        other => out.push(other),
                    }
                }
                c => out.push(c),
            }
        }
    }

    fn number(&mut self) -> Parsed<Bson> {
        let start = self.i;
        while self.s.get(self.i).is_some_and(|c| c.is_ascii_digit() || "+-.eE".contains(*c)) {
            self.i += 1;
        }
        let text: String = self.s[start..self.i].iter().collect();
        if let Ok(n) = text.parse::<i64>() {
            return Ok(i32::try_from(n).map_or(Bson::Int64(n), Bson::Int32));
        }
        match text.parse::<f64>() {
            Ok(f) => Ok(Bson::Double(f)),
            Err(_) => self.fail(&format!("Bad number '{}'", text)),
        }
    }

    fn regex(&mut self) -> Parsed<Bson> {
        self.i += 1;
        let mut pattern = String::new();
        loop {
            let Some(&c) = self.s.get(self.i) else { return self.fail("Unterminated regular expression") };
            self.i += 1;
            match c {
                '/' => break,
                '\\' => {
                    pattern.push(c);
                    if let Some(&n) = self.s.get(self.i) {
                        pattern.push(n);
                        self.i += 1;
                    }
                }
                c => pattern.push(c),
            }
        }
        let flags = self.ident();
        Ok(Bson::RegularExpression(Regex { pattern, options: flags }))
    }

    /// Shell helpers such as ObjectId("…"), ISODate("…") and NumberLong(5).
    fn helper(&self, name: &str, args: &[Bson]) -> Parsed<Bson> {
        let text = || match args.first() {
            Some(Bson::String(s)) => Some(s.clone()),
            Some(Bson::Int32(n)) => Some(n.to_string()),
            Some(Bson::Int64(n)) => Some(n.to_string()),
            Some(Bson::Double(n)) => Some(n.to_string()),
            _ => None,
        };
        let bad = |what: &str| self.fail(&format!("{}() needs {}", name, what));
        match name {
            "ObjectId" => match text() {
                None => Ok(Bson::ObjectId(ObjectId::new())),
                Some(s) => ObjectId::parse_str(&s).map(Bson::ObjectId).or_else(|_| bad("a 24 character hex string")),
            },
            "ISODate" | "Date" | "NewDate" => match args.first() {
                None => Ok(Bson::DateTime(DateTime::now())),
                Some(Bson::Int32(n)) => Ok(Bson::DateTime(DateTime::from_millis(*n as i64))),
                Some(Bson::Int64(n)) => Ok(Bson::DateTime(DateTime::from_millis(*n))),
                Some(Bson::String(s)) => {
                    // Accept a bare date or a time without zone, as the shell does.
                    let full = match s.len() {
                        10 => format!("{}T00:00:00Z", s),
                        _ if s.ends_with('Z') || s[s.len().saturating_sub(6)..].contains(['+', '-']) => s.clone(),
                        _ => format!("{}Z", s),
                    };
                    DateTime::parse_rfc3339_str(&full).map(Bson::DateTime).or_else(|_| bad("an ISO 8601 date"))
                }
                _ => bad("an ISO 8601 date"),
            },
            "NumberLong" => {
                text().and_then(|s| s.parse().ok()).map(Bson::Int64).ok_or(()).or_else(|_| bad("an integer"))
            }
            "NumberInt" => {
                text().and_then(|s| s.parse().ok()).map(Bson::Int32).ok_or(()).or_else(|_| bad("an integer"))
            }
            "NumberDouble" => {
                text().and_then(|s| s.parse().ok()).map(Bson::Double).ok_or(()).or_else(|_| bad("a number"))
            }
            "NumberDecimal" => text()
                .and_then(|s| s.parse::<Decimal128>().ok())
                .map(Bson::Decimal128)
                .ok_or(())
                .or_else(|_| bad("a decimal")),
            _ => self.fail(&format!("Unknown function {}()", name)),
        }
    }
}

/// Turn `{"$oid": …}`-style Extended JSON objects into the BSON type they describe.
fn extended(d: Document) -> Bson {
    const KEYS: [&str; 10] = [
        "$oid",
        "$date",
        "$numberLong",
        "$numberInt",
        "$numberDouble",
        "$numberDecimal",
        "$regularExpression",
        "$binary",
        "$timestamp",
        "$uuid",
    ];
    if d.keys().next().is_some_and(|k| KEYS.contains(&k.as_str())) {
        if let Ok(b) = Bson::try_from(Bson::Document(d.clone()).into_relaxed_extjson()) {
            return b;
        }
    }
    Bson::Document(d)
}

/// A parsed editor statement.
#[derive(Debug, PartialEq)]
enum Stmt {
    Use(String),
    /// A raw database command such as `{"ping": 1}`.
    Command(Document),
    /// `db.<method>(…)` when `coll` is empty, else `db.<coll>.<method>(…)…` with chained modifiers.
    Calls {
        coll: String,
        calls: Vec<(String, Vec<Bson>)>,
    },
}

fn parse_stmt(text: &str) -> Parsed<Stmt> {
    let text = text.trim().trim_end_matches(';').trim();
    if let Some(name) = text.strip_prefix("use ") {
        return Ok(Stmt::Use(name.trim().trim_matches(['"', '\'']).to_string()));
    }
    let mut p = Parser::new(text);
    if text.starts_with('{') {
        return match p.value()? {
            Bson::Document(d) if p.at_end() => Ok(Stmt::Command(d)),
            _ => p.fail("Expected a single command document"),
        };
    }
    if !text.starts_with("db.") {
        return Err(
            "Start with db.<collection>.<method>(…), `use <database>` or a JSON command like {\"ping\": 1}".into()
        );
    }
    p.i = 3;
    let mut coll = String::new();
    let mut calls: Vec<(String, Vec<Bson>)> = Vec::new();
    loop {
        let start = p.i;
        while p.s.get(p.i).is_some_and(|c| *c != '(') {
            p.i += 1;
        }
        let path: String = p.s[start..p.i].iter().collect();
        let path = path.trim();
        p.expect('(')?;
        let args = p.list(')')?;
        match (calls.is_empty(), path.rsplit_once('.')) {
            (true, _) if path == "getCollection" => match args.first() {
                Some(Bson::String(s)) => coll = s.clone(),
                _ => return Err("getCollection() needs a collection name".into()),
            },
            // `db.users.find(…)`: everything before the last dot is the collection name.
            (true, Some((c, m))) if coll.is_empty() => {
                coll = c.to_string();
                calls.push((m.to_string(), args));
            }
            _ => calls.push((path.to_string(), args)),
        }
        if p.at_end() {
            break;
        }
        p.expect('.')?;
    }
    if calls.is_empty() {
        return Err("Missing a method call, e.g. db.users.find({})".into());
    }
    Ok(Stmt::Calls { coll, calls })
}

// --- values to cells ----------------------------------------------------------------------

/// Compact JSON for a value, keeping key order and writing BSON types as relaxed Extended JSON.
fn bson_json(b: &Bson, out: &mut String) {
    match b {
        Bson::Document(d) => {
            out.push('{');
            for (i, (k, v)) in d.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&json_string(k));
                out.push(':');
                bson_json(v, out);
            }
            out.push('}');
        }
        Bson::Array(a) => {
            out.push('[');
            for (i, v) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                bson_json(v, out);
            }
            out.push(']');
        }
        Bson::String(s) => out.push_str(&json_string(s)),
        Bson::Int32(n) => out.push_str(&n.to_string()),
        Bson::Int64(n) => out.push_str(&n.to_string()),
        Bson::Boolean(v) => out.push_str(&v.to_string()),
        Bson::Null => out.push_str("null"),
        other => out.push_str(&other.clone().into_relaxed_extjson().to_string()),
    }
}

fn json_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

fn json_text(b: &Bson) -> String {
    let mut s = String::new();
    bson_json(b, &mut s);
    s
}

/// A grid cell for a top-level field value.
fn cell(b: &Bson) -> Cell {
    match b {
        Bson::Null | Bson::Undefined => Cell::Null,
        Bson::Int32(n) => Cell::Int(*n as i64),
        Bson::Int64(n) => Cell::Int(*n),
        Bson::Double(f) => Cell::Real(*f),
        Bson::String(s) => Cell::Text(s.clone()),
        Bson::Boolean(v) => Cell::Text(v.to_string()),
        Bson::ObjectId(o) => Cell::Text(o.to_hex()),
        Bson::DateTime(d) => Cell::Text(d.try_to_rfc3339_string().unwrap_or_else(|_| d.timestamp_millis().to_string())),
        Bson::Decimal128(d) => Cell::Text(d.to_string()),
        other => Cell::Text(json_text(other)),
    }
}

/// Top-level keys of the documents in first-seen order, with `_id` first.
fn column_names(docs: &[Document]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for d in docs {
        for k in d.keys() {
            if seen.insert(k.as_str()) {
                names.push(k.clone());
            }
        }
    }
    if let Some(i) = names.iter().position(|n| n == "_id") {
        let id = names.remove(i);
        names.insert(0, id);
    }
    names
}

fn docs_to_rows(docs: &[Document]) -> ResultSet {
    let columns = column_names(docs);
    let index: HashMap<&str, usize> = columns.iter().enumerate().map(|(i, c)| (c.as_str(), i)).collect();
    let rows = docs
        .iter()
        .map(|d| {
            let mut row = vec![Cell::Null; columns.len()];
            for (k, v) in d {
                row[index[k.as_str()]] = cell(v);
            }
            row
        })
        .collect();
    ResultSet { columns, rows, ..ResultSet::default() }
}

fn type_name(b: &Bson) -> &'static str {
    match b.element_type() {
        ElementType::Double => "double",
        ElementType::String => "string",
        ElementType::EmbeddedDocument => "object",
        ElementType::Array => "array",
        ElementType::Binary => "binData",
        ElementType::ObjectId => "objectId",
        ElementType::Boolean => "bool",
        ElementType::DateTime => "date",
        ElementType::Null => "null",
        ElementType::RegularExpression => "regex",
        ElementType::Int32 => "int",
        ElementType::Int64 => "long",
        ElementType::Timestamp => "timestamp",
        ElementType::Decimal128 => "decimal",
        _ => "other",
    }
}

// --- engine -------------------------------------------------------------------------------

fn doc_arg(args: &[Bson], i: usize, method: &str) -> Result<Document, String> {
    match args.get(i) {
        None => Ok(Document::new()),
        Some(Bson::Document(d)) => Ok(d.clone()),
        Some(_) => Err(format!("Argument {} of {}() must be a document", i + 1, method)),
    }
}

fn int_arg(args: &[Bson], method: &str) -> Result<i64, String> {
    match args.first() {
        Some(Bson::Int32(n)) => Ok(*n as i64),
        Some(Bson::Int64(n)) => Ok(*n),
        Some(Bson::Double(f)) if f.fract() == 0.0 => Ok(*f as i64),
        _ => Err(format!("{}() needs a whole number", method)),
    }
}

fn affected(n: u64) -> ResultSet {
    ResultSet { affected: Some(n), ..ResultSet::default() }
}

impl Mongo {
    fn collection(&self, db: &str, name: &str) -> mongodb::sync::Collection<Document> {
        self.client.database(db).collection::<Document>(name)
    }

    fn exec(&mut self, stmt: Stmt) -> Result<ResultSet, String> {
        match stmt {
            Stmt::Use(name) => {
                self.db = name.clone();
                Ok(docs_to_rows(&[doc! { "database": name }]))
            }
            Stmt::Command(cmd) => {
                let db = self.client.database(&self.db);
                let reply = db.run_command(cmd).run().map_err(err)?;
                Ok(docs_to_rows(&[reply]))
            }
            Stmt::Calls { coll, calls } if coll.is_empty() => match calls[0].0.as_str() {
                "getCollectionNames" => {
                    let mut names = self.client.database(&self.db).list_collection_names().run().map_err(err)?;
                    names.sort();
                    Ok(ResultSet {
                        columns: vec!["name".into()],
                        rows: names.into_iter().map(|n| vec![Cell::Text(n)]).collect(),
                        ..ResultSet::default()
                    })
                }
                other => Err(format!("Unsupported call db.{}()", other)),
            },
            Stmt::Calls { coll, calls } => self.exec_collection(&coll, &calls),
        }
    }

    fn exec_collection(&self, name: &str, calls: &[(String, Vec<Bson>)]) -> Result<ResultSet, String> {
        let c = self.collection(&self.db, name);
        let (method, args) = (calls[0].0.as_str(), &calls[0].1);
        let (mut limit, mut skip, mut sort) = (None, 0u64, None);
        for (m, a) in &calls[1..] {
            match m.as_str() {
                "limit" => limit = Some(int_arg(a, m)?.max(0) as usize),
                "skip" => skip = int_arg(a, m)?.max(0) as u64,
                "sort" => sort = Some(doc_arg(a, 0, m)?),
                // Cursor helpers that only change how the shell prints results.
                "toArray" | "pretty" => {}
                other => return Err(format!("Unsupported cursor method .{}()", other)),
            }
        }
        if !calls[1..].is_empty() && !matches!(method, "find" | "aggregate") {
            return Err(format!("{}() cannot be chained", method));
        }
        let cap = limit.unwrap_or(DEFAULT_LIMIT);
        let docs = match method {
            "find" | "findOne" => {
                let mut find = c.find(doc_arg(args, 0, method)?).skip(skip);
                if let Some(p) = args.get(1) {
                    find = find.projection(doc_arg(std::slice::from_ref(p), 0, method)?);
                }
                if let Some(s) = sort {
                    find = find.sort(s);
                }
                let cap = if method == "findOne" { 1 } else { cap };
                find.limit(cap as i64).run().map_err(err)?.take(cap).collect::<Result<Vec<_>, _>>().map_err(err)?
            }
            "aggregate" => {
                let Some(Bson::Array(stages)) = args.first() else {
                    return Err("aggregate() needs an array of stages".into());
                };
                let pipeline = stages
                    .iter()
                    .map(|s| doc_arg(std::slice::from_ref(s), 0, "aggregate"))
                    .collect::<Result<Vec<_>, _>>()?;
                let stages =
                    if limit.is_some() { [pipeline, vec![doc! { "$limit": cap as i64 }]].concat() } else { pipeline };
                c.aggregate(stages).run().map_err(err)?.take(cap).collect::<Result<Vec<_>, _>>().map_err(err)?
            }
            "countDocuments" => {
                let n = c.count_documents(doc_arg(args, 0, method)?).run().map_err(err)?;
                vec![doc! { "count": n as i64 }]
            }
            "estimatedDocumentCount" => {
                vec![doc! { "count": c.estimated_document_count().run().map_err(err)? as i64 }]
            }
            "insertOne" => {
                c.insert_one(doc_arg(args, 0, method)?).run().map_err(err)?;
                return Ok(affected(1));
            }
            "insertMany" => {
                let Some(Bson::Array(items)) = args.first() else {
                    return Err("insertMany() needs an array of documents".into());
                };
                let docs =
                    items.iter().map(|d| doc_arg(std::slice::from_ref(d), 0, method)).collect::<Result<Vec<_>, _>>()?;
                let done = c.insert_many(docs).run().map_err(err)?;
                return Ok(affected(done.inserted_ids.len() as u64));
            }
            "updateOne" | "updateMany" => {
                let filter = doc_arg(args, 0, method)?;
                let update = match args.get(1) {
                    Some(Bson::Array(stages)) => mongodb::options::UpdateModifications::Pipeline(
                        stages.iter().map(|s| doc_arg(std::slice::from_ref(s), 0, method)).collect::<Result<_, _>>()?,
                    ),
                    Some(Bson::Document(d)) => mongodb::options::UpdateModifications::Document(d.clone()),
                    _ => return Err(format!("{}() needs an update document as its second argument", method)),
                };
                let upsert = doc_arg(args, 2, method)?.get_bool("upsert").unwrap_or(false);
                let done = if method == "updateOne" {
                    c.update_one(filter, update).upsert(upsert).run()
                } else {
                    c.update_many(filter, update).upsert(upsert).run()
                }
                .map_err(err)?;
                return Ok(affected(done.modified_count + u64::from(done.upserted_id.is_some())));
            }
            "deleteOne" | "deleteMany" => {
                let filter = doc_arg(args, 0, method)?;
                let done = if method == "deleteOne" { c.delete_one(filter).run() } else { c.delete_many(filter).run() };
                return Ok(affected(done.map_err(err)?.deleted_count));
            }
            other => return Err(format!("Unsupported method {}() on a collection", other)),
        };
        Ok(docs_to_rows(&docs))
    }
}

impl Engine for Mongo {
    fn version(&self) -> String {
        format!("MongoDB {}", self.version)
    }

    fn run(&mut self, query: &str) -> Result<ResultSet, String> {
        let started = Instant::now();
        let stmt = parse_stmt(query)?;
        let mut rs = self.exec(stmt)?;
        rs.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(rs)
    }

    /// Collections and views of the named database, or of every non-system database.
    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let dbs = match &self.only_db {
            Some(db) => vec![db.clone()],
            None => self.client.list_database_names().run().map_err(err)?,
        };
        let mut tables = Vec::new();
        for db in dbs.into_iter().filter(|d| self.only_db.is_some() || !SYSTEM_DBS.contains(&d.as_str())) {
            for spec in self.client.database(&db).list_collections().run().map_err(err)? {
                let spec = spec.map_err(err)?;
                if !spec.name.starts_with("system.") {
                    let kind =
                        if spec.collection_type == CollectionType::View { RelKind::View } else { RelKind::Table };
                    tables.push(TableRef { schema: db.clone(), name: spec.name, kind });
                }
            }
        }
        tables.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
        Ok(tables)
    }

    fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let coll = self.collection(schema, table);
        let docs = coll.find(doc! {}).limit(SAMPLE).run().map_err(err)?.collect::<Result<Vec<_>, _>>().map_err(err)?;
        let columns = column_names(&docs)
            .into_iter()
            .map(|name| {
                let mut types: Vec<&str> = Vec::new();
                let mut present = 0;
                for v in docs.iter().filter_map(|d| d.get(&name)) {
                    present += 1;
                    let t = type_name(v);
                    if !types.contains(&t) {
                        types.push(t);
                    }
                }
                ColumnInfo {
                    pk: name == "_id",
                    nullable: name != "_id" && (present < docs.len() || types.contains(&"null")),
                    ty: types.join(" | "),
                    name,
                    ..ColumnInfo::default()
                }
            })
            .collect();
        let spec = self
            .client
            .database(schema)
            .list_collections()
            .filter(doc! { "name": table })
            .run()
            .map_err(err)?
            .next()
            .transpose()
            .map_err(err)?;
        let mut indexes = Vec::new();
        // Views have no indexes of their own.
        if spec.as_ref().is_none_or(|s| s.collection_type != CollectionType::View) {
            for model in coll.list_indexes().run().map_err(err)? {
                let model = model.map_err(err)?;
                let opts = model.options.unwrap_or_default();
                let unique = if opts.unique == Some(true) { " UNIQUE" } else { "" };
                let keys = json_text(&Bson::Document(model.keys));
                indexes.push((opts.name.unwrap_or_default(), format!("{}{}", keys, unique)));
            }
        }
        let options = match spec {
            Some(spec) => mongodb::bson::to_bson(&spec.options).map_err(|e| e.to_string())?,
            None => Bson::Document(Document::new()),
        };
        let name = json_string(table);
        let ddl = match options {
            Bson::Document(d) if d.is_empty() => format!("db.createCollection({})", name),
            other => format!("db.createCollection({}, {})", name, json_text(&other)),
        };
        Ok(TableInfo { columns, indexes, ddl, ..Default::default() })
    }

    fn browse(&mut self, q: &PageQuery) -> Result<(ResultSet, Option<u64>), String> {
        let coll = self.collection(&q.schema, &q.table);
        let mut find = coll.find(doc! {}).skip(q.offset as u64).limit(q.limit as i64);
        if let Some((col, asc)) = &q.order {
            find = find.sort(doc! { col.as_str(): if *asc { 1 } else { -1 } });
        }
        let docs = find.run().map_err(err)?.collect::<Result<Vec<_>, _>>().map_err(err)?;
        // Views have no cheap count.
        let total = coll.estimated_document_count().run().ok();
        Ok((docs_to_rows(&docs), total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::Driver;

    fn parse(s: &str) -> Bson {
        Parser::new(s).value().unwrap()
    }

    #[test]
    fn parses_relaxed_documents() {
        let b = parse(
            r#"{name: 'Ann', "age": 31, tags: ["a", 'b',], nested: {x: 1.5, y: null}, ok: true, /* c */ big: 5000000000,}"#,
        );
        assert_eq!(
            b,
            Bson::Document(doc! {
                "name": "Ann", "age": 31, "tags": ["a", "b"], "nested": { "x": 1.5, "y": Bson::Null }, "ok": true,
                "big": 5_000_000_000i64
            })
        );
        assert_eq!(parse(r"'it\'s A'"), Bson::String("it's A".into()));
        assert_eq!(parse("{a: {$gt: -5}}"), Bson::Document(doc! { "a": { "$gt": -5 } }));
    }

    #[test]
    fn parses_helpers_and_extended_json() {
        let oid = "507f1f77bcf86cd799439011";
        let want = Bson::ObjectId(ObjectId::parse_str(oid).unwrap());
        assert_eq!(parse(&format!(r#"ObjectId("{}")"#, oid)), want);
        assert_eq!(parse(&format!(r#"{{"$oid": "{}"}}"#, oid)), want);
        assert_eq!(parse(r#"NumberLong("7")"#), Bson::Int64(7));
        assert_eq!(parse(r#"{"$numberLong": "9"}"#), Bson::Int64(9));
        let Bson::DateTime(d) = parse(r#"ISODate("2024-03-01")"#) else { panic!() };
        assert_eq!(d.try_to_rfc3339_string().unwrap(), "2024-03-01T00:00:00Z");
        let Bson::DateTime(d) = parse(r#"{"$date": "2024-03-01T10:00:00Z"}"#) else { panic!() };
        assert_eq!(d.timestamp_millis(), 1709287200000);
        assert!(matches!(parse("/^a.c/i"), Bson::RegularExpression(r) if r.pattern == "^a.c" && r.options == "i"));
        // Operators that merely start with `$` stay plain documents.
        assert_eq!(parse(r#"{"$regex": "x"}"#), Bson::Document(doc! { "$regex": "x" }));
        assert!(Parser::new("{a: nope}").value().unwrap_err().contains("Unexpected word 'nope'"));
        assert!(Parser::new("{a: 1").value().is_err());
        assert!(Parser::new(r#"ObjectId("zz")"#).value().is_err());
    }

    #[test]
    fn parses_statements() {
        assert_eq!(parse_stmt("use shop;").unwrap(), Stmt::Use("shop".into()));
        assert_eq!(parse_stmt(r#"{"ping": 1}"#).unwrap(), Stmt::Command(doc! { "ping": 1 }));
        let Stmt::Calls { coll, calls } =
            parse_stmt("db.users.find({age: {$gt: 21}}).sort({age: -1}).limit(10);").unwrap()
        else {
            panic!()
        };
        assert_eq!(coll, "users");
        assert_eq!(calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["find", "sort", "limit"]);
        assert_eq!(calls[2].1, vec![Bson::Int32(10)]);
        let Stmt::Calls { coll, calls } = parse_stmt("db.system.views.countDocuments()").unwrap() else { panic!() };
        assert_eq!((coll.as_str(), calls[0].0.as_str()), ("system.views", "countDocuments"));
        let Stmt::Calls { coll, calls } = parse_stmt(r#"db.getCollection("my-coll").find()"#).unwrap() else {
            panic!()
        };
        assert_eq!((coll.as_str(), calls[0].0.as_str()), ("my-coll", "find"));
        let Stmt::Calls { coll, calls } = parse_stmt("db.getCollectionNames()").unwrap() else { panic!() };
        assert_eq!((coll.as_str(), calls[0].0.as_str()), ("", "getCollectionNames"));
        assert!(parse_stmt("select 1").is_err());
        assert!(parse_stmt("db.users").is_err());
        assert!(parse_stmt("db.users.find({)").is_err());
    }

    #[test]
    fn flattens_documents() {
        let oid = ObjectId::parse_str("507f1f77bcf86cd799439011").unwrap();
        let docs = vec![
            doc! { "name": "Ann", "_id": oid, "age": 31, "score": 1.5, "tags": ["a"], "meta": { "z": 1, "a": { "k": true } } },
            doc! { "name": "Bob", "_id": 2, "born": DateTime::from_millis(0), "ok": true },
        ];
        let rs = docs_to_rows(&docs);
        assert_eq!(rs.columns, ["_id", "name", "age", "score", "tags", "meta", "born", "ok"]);
        assert_eq!(rs.text(0, 0), "507f1f77bcf86cd799439011");
        assert!(matches!(rs.rows[0][2], Cell::Int(31)));
        assert!(matches!(rs.rows[0][3], Cell::Real(f) if f == 1.5));
        assert_eq!(rs.text(0, 4), r#"["a"]"#);
        // Nested key order is preserved, not sorted.
        assert_eq!(rs.text(0, 5), r#"{"z":1,"a":{"k":true}}"#);
        assert!(matches!(rs.rows[0][6], Cell::Null));
        assert_eq!(rs.text(1, 6), "1970-01-01T00:00:00Z");
        assert!(matches!(rs.rows[1][0], Cell::Int(2)));
        assert_eq!(rs.text(1, 7), "true");
        assert_eq!(json_text(&Bson::Document(doc! { "id": oid })), r#"{"id":{"$oid":"507f1f77bcf86cd799439011"}}"#);
    }

    #[test]
    fn builds_uris() {
        let mut cfg = ConnConfig::new(0, Driver::MongoDb);
        cfg.host = "db.local".into();
        cfg.port = 27017;
        assert_eq!(build_uri(&cfg), "mongodb://db.local:27017/");
        cfg.user = "root".into();
        cfg.password = "p@ss/w:rd".into();
        cfg.database = "shop".into();
        cfg.ssl = SslPref::Require;
        assert_eq!(
        build_uri(&cfg),
        "mongodb://root:p%40ss%2Fw%3Ard@db.local:27017/shop?authSource=admin&tls=true&tlsAllowInvalidCertificates=true"
    );
        cfg.params.insert("auth_source".into(), "users".into());
        cfg.params.insert("uri".into(), "mongodb+srv://x/".into());
        assert_eq!(build_uri(&cfg), "mongodb+srv://x/");
    }

    // --- live tests: docker run -d -p 27117:27017 mongo:7, and one with
    // -p 27118:27017 -e MONGO_INITDB_ROOT_USERNAME=root -e MONGO_INITDB_ROOT_PASSWORD=secret ---

    fn live_cfg(port_var: &str, default_port: &str) -> ConnConfig {
        let mut cfg = ConnConfig::new(0, Driver::MongoDb);
        cfg.host = std::env::var("MONGO_HOST").unwrap_or_else(|_| "127.0.0.1".into());
        cfg.port = std::env::var(port_var).unwrap_or_else(|_| default_port.into()).parse().unwrap();
        cfg.user = String::new();
        cfg
    }

    fn exercise(e: &mut dyn Engine) {
        e.run("use tabula_test").unwrap();
        e.run("db.people.deleteMany({})").unwrap();
        e.run("db.getCollection('orders').deleteMany({})").unwrap();
        let rs = e
        .run(r#"db.people.insertMany([{name: 'Ann', age: 31, tags: ['a','b'], address: {city: 'Oslo'}}, {name: 'Bob', age: 25}, {name: 'Cy', age: 40.5, born: ISODate('2000-01-02')}])"#)
        .unwrap();
        assert_eq!(rs.affected, Some(3));
        assert_eq!(e.run("db.people.insertOne({name: 'Di', age: 19})").unwrap().affected, Some(1));
        e.run("db.orders.insertOne({_id: 7, total: NumberLong(5)})").unwrap();
        e.run(r#"{"create": "adults", "viewOn": "people", "pipeline": [{"$match": {"age": {"$gte": 30}}}]}"#).unwrap();

        let rs = e.run("db.people.find({age: {$gt: 20}}).sort({age: -1}).limit(2)").unwrap();
        assert_eq!(rs.rows.len(), 2);
        assert_eq!(rs.columns[0], "_id");
        let name = rs.col("name").unwrap();
        assert_eq!(rs.text(0, name), "Cy");
        assert_eq!(rs.text(1, name), "Ann");
        let addr = rs.col("address").unwrap();
        assert_eq!(rs.text(1, addr), r#"{"city":"Oslo"}"#);
        assert_eq!(e.run("db.people.find({name: /^b/i}, {name: 1, _id: 0})").unwrap().rows.len(), 1);
        assert_eq!(e.run("db.people.findOne({name: 'Ann'})").unwrap().rows.len(), 1);
        let rs = e.run("db.people.aggregate([{$group: {_id: null, n: {$sum: 1}, avg: {$avg: '$age'}}}])").unwrap();
        assert!(matches!(rs.rows[0][rs.col("n").unwrap()], Cell::Int(4)));
        assert!(matches!(rs.rows[0][rs.col("avg").unwrap()], Cell::Real(_)));
        assert!(matches!(e.run("db.people.countDocuments({})").unwrap().rows[0][0], Cell::Int(4)));
        let up = e.run("db.people.updateOne({name: 'Bob'}, {$set: {age: 26}})").unwrap();
        assert_eq!(up.affected, Some(1));
        assert_eq!(e.run("db.people.updateMany({age: {$lt: 100}}, {$inc: {age: 1}})").unwrap().affected, Some(4));
        assert_eq!(
            e.run("db.people.updateOne({name: 'Zed'}, {$set: {age: 1}}, {upsert: true})").unwrap().affected,
            Some(1)
        );
        assert_eq!(e.run("db.people.deleteOne({name: 'Zed'})").unwrap().affected, Some(1));
        assert_eq!(e.run("db.people.deleteMany({age: {$lt: 21}})").unwrap().affected, Some(1));
        let names = e.run("db.getCollectionNames()").unwrap();
        assert!(names.rows.iter().any(|r| matches!(&r[0], Cell::Text(n) if n == "people")));
        let ping = e.run(r#"{"ping": 1}"#).unwrap();
        assert!(matches!(ping.rows[0][ping.col("ok").unwrap()], Cell::Real(f) if f == 1.0));
        let err = e.run("db.people.find({$bogus: 1})").unwrap_err();
        assert!(err.to_lowercase().contains("bogus") || err.contains("unknown"), "{}", err);

        let tables = e.tables().unwrap();
        let ours: Vec<(&str, RelKind)> =
            tables.iter().filter(|t| t.schema == "tabula_test").map(|t| (t.name.as_str(), t.kind)).collect();
        assert_eq!(ours, [("adults", RelKind::View), ("orders", RelKind::Table), ("people", RelKind::Table)]);
        assert!(tables.iter().all(|t| !SYSTEM_DBS.contains(&t.schema.as_str()) && !t.name.starts_with("system.")));

        let info = e.table_info("tabula_test", "people").unwrap();
        assert_eq!(info.columns[0].name, "_id");
        assert!(info.columns[0].pk && !info.columns[0].nullable);
        let age = info.columns.iter().find(|c| c.name == "age").unwrap();
        assert!(age.ty.contains("int") && age.ty.contains("double"), "{}", age.ty);
        let tags = info.columns.iter().find(|c| c.name == "tags").unwrap();
        assert_eq!((tags.ty.as_str(), tags.nullable), ("array", true));
        assert_eq!(info.indexes[0], ("_id_".into(), r#"{"_id":1}"#.into()));
        assert_eq!(info.ddl, r#"db.createCollection("people")"#);
        let view = e.table_info("tabula_test", "adults").unwrap();
        assert!(view.ddl.contains("viewOn"), "{}", view.ddl);

        let q = |limit, offset| PageQuery {
            schema: "tabula_test".into(),
            table: "people".into(),
            limit,
            offset,
            order: Some(("name".into(), true)),
            ..PageQuery::default()
        };
        let (rs, total) = e.browse(&q(2, 0)).unwrap();
        let name = rs.col("name").unwrap();
        assert_eq!((rs.rows.len(), total), (2, Some(3)));
        assert_eq!((rs.text(0, name), rs.text(1, name)), ("Ann".into(), "Bob".into()));
        let (rs, _) = e.browse(&q(2, 2)).unwrap();
        assert_eq!((rs.rows.len(), rs.text(0, rs.col("name").unwrap())), (1, "Cy".to_string()));
    }

    #[test]
    #[ignore]
    fn live_no_auth() {
        let mut e = connect(&live_cfg("MONGO_PORT", "27117")).unwrap();
        assert!(e.version().starts_with("MongoDB 7."), "{}", e.version());
        exercise(e.as_mut());
        // Naming a database restricts the table list to it.
        let mut cfg = live_cfg("MONGO_PORT", "27117");
        cfg.database = "tabula_test".into();
        let mut e = connect(&cfg).unwrap();
        let tables = e.tables().unwrap();
        assert!(!tables.is_empty() && tables.iter().all(|t| t.schema == "tabula_test"));
        assert_eq!(e.run("db.people.countDocuments({})").unwrap().rows.len(), 1);
        assert!(e.run("db.stats()").unwrap_err().contains("Unsupported"));
    }

    #[test]
    #[ignore]
    fn live_auth() {
        let mut cfg = live_cfg("MONGO_AUTH_PORT", "27118");
        cfg.user = "root".into();
        cfg.password = "secret".into();
        let mut e = connect(&cfg).unwrap();
        exercise(e.as_mut());
        cfg.password = "wrong".into();
        let msg = connect(&cfg).err().unwrap();
        assert!(msg.to_lowercase().contains("auth"), "{}", msg);
        cfg.user = String::new();
        let mut anon = connect(&cfg).unwrap();
        assert!(anon.run("db.people.find()").is_err());
    }
}
