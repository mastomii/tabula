// Connection settings, the engine catalogue, results, and the worker. Each open connection
// owns one worker thread that holds its engine (see `engines`), so a slow server never
// freezes the window. The UI sends `Job`s and polls for `Reply`s.

use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::db::Cell;
use crate::engines::Engine;

// --- configuration ----------------------------------------------------------------------

/// Every database engine Tabula can open. Serialized by name into the settings file, so the
/// original three keep their names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Driver {
    Postgres,
    MySql,
    MariaDb,
    Sqlite,
    SqlServer,
    Cockroach,
    Vertica,
    ClickHouse,
    DuckDb,
    BigQuery,
    MongoDb,
    Redis,
    Cassandra,
    DynamoDb,
    Elasticsearch,
    InfluxDb,
    LibSql,
    D1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Relational,
    Analytics,
    NoSql,
    Embedded,
}

impl Category {
    pub const ALL: [Category; 4] = [Category::Relational, Category::Analytics, Category::NoSql, Category::Embedded];
    pub fn label(self) -> &'static str {
        match self {
            Category::Relational => "Relational",
            Category::Analytics => "Analytics & warehouses",
            Category::NoSql => "NoSQL, cache & search",
            Category::Embedded => "Embedded & edge",
        }
    }
}

/// How identifiers are quoted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quote {
    Double,
    Backtick,
    Bracket,
}

/// How a table page is fetched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paging {
    /// `LIMIT n OFFSET m`
    LimitOffset,
    /// `OFFSET m ROWS FETCH NEXT n ROWS ONLY` (SQL Server)
    OffsetFetch,
    /// The engine has no SQL paging; it implements `Engine::browse`.
    Native,
}

/// A field of the connection form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKey {
    /// Host and port on one row.
    Host,
    User,
    Password,
    Database,
    /// A file path (or, for libSQL, a URL).
    Path,
    Ssl,
    /// Stored in `ConnConfig::params` under this key.
    Param(&'static str),
}

#[derive(Clone, Copy, Debug)]
pub struct Field {
    pub key: FieldKey,
    pub label: &'static str,
    pub hint: &'static str,
    pub secret: bool,
    pub required: bool,
    /// Offer a "Browse…" button.
    pub file: bool,
}

const fn f(key: FieldKey, label: &'static str, hint: &'static str) -> Field {
    Field { key, label, hint, secret: false, required: false, file: false }
}
const fn req(key: FieldKey, label: &'static str, hint: &'static str) -> Field {
    Field { key, label, hint, secret: false, required: true, file: false }
}
const fn secret(key: FieldKey, label: &'static str, hint: &'static str) -> Field {
    Field { key, label, hint, secret: true, required: false, file: false }
}
const fn file(key: FieldKey, label: &'static str, hint: &'static str, required: bool) -> Field {
    Field { key, label, hint, secret: false, required, file: true }
}

const HOST: Field = req(FieldKey::Host, "Host", "127.0.0.1");
const USER: Field = f(FieldKey::User, "User", "");
const PASSWORD: Field = secret(FieldKey::Password, "Password", "");
const SSL: Field = f(FieldKey::Ssl, "SSL", "");

impl Driver {
    pub const ALL: [Driver; 18] = [
        Driver::Postgres,
        Driver::MySql,
        Driver::MariaDb,
        Driver::SqlServer,
        Driver::Cockroach,
        Driver::Vertica,
        Driver::ClickHouse,
        Driver::BigQuery,
        Driver::DuckDb,
        Driver::MongoDb,
        Driver::Redis,
        Driver::Cassandra,
        Driver::DynamoDb,
        Driver::Elasticsearch,
        Driver::InfluxDb,
        Driver::Sqlite,
        Driver::LibSql,
        Driver::D1,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Driver::Postgres => "PostgreSQL",
            Driver::MySql => "MySQL",
            Driver::MariaDb => "MariaDB",
            Driver::Sqlite => "SQLite",
            Driver::SqlServer => "SQL Server",
            Driver::Cockroach => "CockroachDB",
            Driver::Vertica => "Vertica",
            Driver::ClickHouse => "ClickHouse",
            Driver::DuckDb => "DuckDB",
            Driver::BigQuery => "BigQuery",
            Driver::MongoDb => "MongoDB",
            Driver::Redis => "Redis",
            Driver::Cassandra => "Cassandra",
            Driver::DynamoDb => "DynamoDB",
            Driver::Elasticsearch => "Elasticsearch",
            Driver::InfluxDb => "InfluxDB",
            Driver::LibSql => "libSQL",
            Driver::D1 => "Cloudflare D1",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            other => other.label(),
        }
    }

    /// Two-letter monogram for engines without a logo.
    pub fn monogram(self) -> &'static str {
        match self {
            Driver::Postgres => "Pg",
            Driver::MySql => "My",
            Driver::MariaDb => "Ma",
            Driver::Sqlite => "Sl",
            Driver::SqlServer => "Ss",
            Driver::Cockroach => "Cr",
            Driver::Vertica => "Ve",
            Driver::ClickHouse => "Ch",
            Driver::DuckDb => "Du",
            Driver::BigQuery => "Bq",
            Driver::MongoDb => "Mg",
            Driver::Redis => "Re",
            Driver::Cassandra => "Ca",
            Driver::DynamoDb => "Dy",
            Driver::Elasticsearch => "Es",
            Driver::InfluxDb => "In",
            Driver::LibSql => "Ls",
            Driver::D1 => "D1",
        }
    }

    /// Brand colour (0xRRGGBB), used for monogram tiles.
    pub fn color(self) -> u32 {
        match self {
            Driver::Postgres => 0x336791,
            Driver::MySql => 0x00758F,
            Driver::MariaDb => 0xC0765A,
            Driver::Sqlite => 0x0F80CC,
            Driver::SqlServer => 0xCC2927,
            Driver::Cockroach => 0x6933FF,
            Driver::Vertica => 0x1C3F94,
            Driver::ClickHouse => 0xE8C21A,
            Driver::DuckDb => 0xE8B800,
            Driver::BigQuery => 0x4386FA,
            Driver::MongoDb => 0x13AA52,
            Driver::Redis => 0xD82C20,
            Driver::Cassandra => 0x1287B1,
            Driver::DynamoDb => 0x4053D6,
            Driver::Elasticsearch => 0x00BFB3,
            Driver::InfluxDb => 0x9394FF,
            Driver::LibSql => 0x4FF8D2,
            Driver::D1 => 0xF38020,
        }
    }

    pub fn category(self) -> Category {
        match self {
            Driver::Postgres
            | Driver::MySql
            | Driver::MariaDb
            | Driver::SqlServer
            | Driver::Cockroach
            | Driver::Vertica => Category::Relational,
            Driver::ClickHouse | Driver::BigQuery | Driver::DuckDb => Category::Analytics,
            Driver::MongoDb
            | Driver::Redis
            | Driver::Cassandra
            | Driver::DynamoDb
            | Driver::Elasticsearch
            | Driver::InfluxDb => Category::NoSql,
            Driver::Sqlite | Driver::LibSql | Driver::D1 => Category::Embedded,
        }
    }

    /// Language of the query editor. SQL unless named.
    pub fn language(self) -> &'static str {
        match self {
            Driver::MongoDb => "MongoDB shell",
            Driver::Redis => "Redis commands",
            Driver::Cassandra => "CQL",
            Driver::DynamoDb => "PartiQL",
            Driver::InfluxDb => "InfluxQL",
            _ => "SQL",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Driver::Postgres => 5432,
            Driver::MySql | Driver::MariaDb => 3306,
            Driver::SqlServer => 1433,
            Driver::Cockroach => 26257,
            Driver::Vertica => 5433,
            Driver::ClickHouse => 8123,
            Driver::MongoDb => 27017,
            Driver::Redis => 6379,
            Driver::Cassandra => 9042,
            Driver::Elasticsearch => 9200,
            Driver::InfluxDb => 8086,
            _ => 0,
        }
    }

    pub fn default_user(self) -> &'static str {
        match self {
            Driver::Postgres => "postgres",
            Driver::MySql | Driver::MariaDb | Driver::Cockroach => "root",
            Driver::SqlServer => "sa",
            Driver::ClickHouse => "default",
            Driver::Vertica => "dbadmin",
            Driver::Elasticsearch => "elastic",
            _ => "",
        }
    }

    /// True when the engine is reached through host and port.
    pub fn networked(self) -> bool {
        self.fields().iter().any(|f| f.key == FieldKey::Host)
    }

    /// True when the connection can go through an SSH tunnel: one TCP endpoint on a host the
    /// SSH server can reach. Cloud APIs and Cassandra (which connects to every node it
    /// discovers) are left out.
    pub fn tunnels(self) -> bool {
        self.networked() && !matches!(self, Driver::Cassandra)
    }

    /// True when the engine speaks HTTP (its SSL choice is HTTP or HTTPS).
    pub fn http(self) -> bool {
        matches!(self, Driver::ClickHouse | Driver::Elasticsearch | Driver::InfluxDb)
    }

    /// The connection form, in order. Tag and safe mode are common to all.
    pub fn fields(self) -> Vec<Field> {
        use FieldKey::*;
        let db = |hint| f(Database, "Database", hint);
        match self {
            Driver::Postgres => vec![HOST, USER, PASSWORD, db("postgres"), SSL],
            Driver::Cockroach => vec![HOST, USER, PASSWORD, db("defaultdb"), SSL],
            Driver::Vertica => vec![HOST, USER, PASSWORD, db("optional"), SSL],
            Driver::MySql | Driver::MariaDb => vec![HOST, USER, PASSWORD, db("optional — empty lists all"), SSL],
            Driver::SqlServer => vec![HOST, USER, PASSWORD, db("master"), SSL],
            Driver::ClickHouse => vec![HOST, USER, PASSWORD, db("default"), SSL],
            Driver::MongoDb => vec![
                f(Param("uri"), "URI", "mongodb+srv://… (optional, replaces the fields below)"),
                HOST,
                USER,
                PASSWORD,
                db("optional"),
                f(Param("auth_source"), "Auth DB", "admin"),
                SSL,
            ],
            Driver::Redis => vec![HOST, USER, PASSWORD, f(Database, "DB index", "0"), SSL],
            Driver::Cassandra => vec![
                HOST,
                USER,
                PASSWORD,
                f(Database, "Keyspace", "optional"),
                f(Param("datacenter"), "Datacenter", "datacenter1"),
            ],
            Driver::Elasticsearch => {
                vec![
                    HOST,
                    USER,
                    PASSWORD,
                    secret(Param("api_key"), "API key", "optional, replaces user and password"),
                    SSL,
                ]
            }
            Driver::InfluxDb => vec![
                HOST,
                USER,
                PASSWORD,
                db("telegraf"),
                secret(Param("token"), "Token", "InfluxDB 2.x token (optional)"),
                SSL,
            ],
            Driver::Sqlite => vec![file(Path, "File", "C:\\data\\app.sqlite", true)],
            Driver::DuckDb => vec![file(Path, "File", "C:\\data\\warehouse.duckdb (empty: in memory)", false)],
            Driver::LibSql => vec![
                file(Path, "URL or file", "libsql://db-org.turso.io or C:\\data\\app.db", true),
                secret(Param("token"), "Auth token", "for remote databases"),
            ],
            Driver::D1 => vec![
                req(Param("account_id"), "Account ID", "32-character ID from the Cloudflare dashboard"),
                req(Database, "Database", "name or ID"),
                secret(Param("token"), "API token", "with the D1 Read or D1 Edit permission"),
            ],
            Driver::BigQuery => vec![
                req(Param("project"), "Project", "my-gcp-project"),
                file(Param("key_file"), "Key file", "service account JSON (empty for the emulator)", false),
                f(Database, "Dataset", "optional"),
                f(Param("location"), "Location", "US"),
                f(Param("endpoint"), "Endpoint", "optional, e.g. http://localhost:9050 for an emulator"),
            ],
            Driver::DynamoDb => vec![
                req(Param("region"), "Region", "us-east-1"),
                f(Param("access_key"), "Access key", "AKIA…"),
                secret(Param("secret_key"), "Secret key", ""),
                secret(Param("session_token"), "Session token", "optional"),
                f(Param("endpoint"), "Endpoint", "optional, e.g. http://localhost:8000 for DynamoDB Local"),
            ],
        }
    }

    pub fn quote(self) -> Quote {
        match self {
            Driver::MySql | Driver::MariaDb | Driver::ClickHouse | Driver::BigQuery => Quote::Backtick,
            Driver::SqlServer => Quote::Bracket,
            _ => Quote::Double,
        }
    }

    pub fn paging(self) -> Paging {
        match self {
            Driver::SqlServer => Paging::OffsetFetch,
            Driver::MongoDb
            | Driver::Redis
            | Driver::Cassandra
            | Driver::DynamoDb
            | Driver::Elasticsearch
            | Driver::InfluxDb => Paging::Native,
            _ => Paging::LimitOffset,
        }
    }

    /// The filter bar builds a SQL WHERE clause, so it is offered for SQL-paged engines.
    pub fn filterable(self) -> bool {
        self.paging() != Paging::Native
    }

    /// Grid edits become UPDATE / INSERT / DELETE statements keyed by the primary key.
    pub fn editable(self) -> bool {
        self.paging() != Paging::Native && !matches!(self, Driver::ClickHouse)
    }

    pub fn quote_ident(self, name: &str) -> String {
        match self.quote() {
            Quote::Backtick => format!("`{}`", name.replace('`', "``")),
            Quote::Bracket => format!("[{}]", name.replace(']', "]]")),
            Quote::Double => format!("\"{}\"", name.replace('"', "\"\"")),
        }
    }

    /// A string literal. MySQL-family and ClickHouse treat backslash as an escape.
    pub fn quote_str(self, value: &str) -> String {
        match self {
            Driver::MySql | Driver::MariaDb | Driver::ClickHouse => {
                format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
            }
            Driver::BigQuery => format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'")),
            Driver::SqlServer => format!("N'{}'", value.replace('\'', "''")),
            _ => format!("'{}'", value.replace('\'', "''")),
        }
    }

    pub fn literal(self, cell: &Cell) -> String {
        match cell {
            Cell::Null => "NULL".into(),
            Cell::Int(v) => v.to_string(),
            Cell::Real(v) => v.to_string(),
            Cell::Text(s) => self.quote_str(s),
            Cell::Blob(_) => cell.display_exact(),
        }
    }

    /// `schema.table`, or just `table` where the schema is implicit.
    pub fn qualified(self, schema: &str, table: &str) -> String {
        let implicit =
            schema.is_empty() || (matches!(self, Driver::Sqlite | Driver::LibSql | Driver::D1) && schema == "main");
        if implicit {
            self.quote_ident(table)
        } else if self == Driver::DuckDb && schema.contains('.') {
            // An attached database's schema, listed as "db.schema".
            let (db, schema) = schema.split_once('.').unwrap_or_default();
            format!("{}.{}.{}", self.quote_ident(db), self.quote_ident(schema), self.quote_ident(table))
        } else {
            format!("{}.{}", self.quote_ident(schema), self.quote_ident(table))
        }
    }

    /// An expression that turns any column into text, for "contains" filters.
    pub fn as_text(self, expr: &str) -> String {
        match self {
            Driver::MySql | Driver::MariaDb => format!("CAST({} AS CHAR)", expr),
            Driver::SqlServer => format!("CAST({} AS NVARCHAR(MAX))", expr),
            Driver::ClickHouse => format!("toString({})", expr),
            Driver::BigQuery => format!("CAST({} AS STRING)", expr),
            Driver::Vertica => format!("CAST({} AS VARCHAR)", expr),
            _ => format!("CAST({} AS TEXT)", expr),
        }
    }

    /// The SELECT for one page of a table, and the matching COUNT(*).
    #[cfg(test)]
    pub fn page_sql(self, q: &PageQuery) -> (String, String) {
        self.page_sql_with_keys(q, &[])
    }

    /// Secondary SQL sorts and primary-key tie breakers follow the leading column.
    pub fn page_sql_with_keys(self, q: &PageQuery, keys: &[(String, bool)]) -> (String, String) {
        let from = self.qualified(&q.schema, &q.table);
        let filter = q.filter.as_ref().map(|w| format!(" WHERE {}", w)).unwrap_or_default();
        let columns = q
            .order
            .iter()
            .chain(keys)
            .map(|(c, asc)| format!("{} {}", self.quote_ident(c), if *asc { "ASC" } else { "DESC" }))
            .collect::<Vec<_>>();
        let order = (!columns.is_empty()).then(|| format!(" ORDER BY {}", columns.join(", ")));
        let select = match self.paging() {
            Paging::OffsetFetch => format!(
                "SELECT * FROM {}{}{} OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
                from,
                filter,
                // Both engines need an ORDER BY before OFFSET; this one keeps the stored order.
                order.unwrap_or_else(|| {
                    if self == Driver::SqlServer {
                        " ORDER BY (SELECT NULL)".into()
                    } else {
                        String::new()
                    }
                }),
                q.offset,
                q.limit
            ),
            _ => format!(
                "SELECT * FROM {}{}{} LIMIT {} OFFSET {}",
                from,
                filter,
                order.unwrap_or_default(),
                q.limit,
                q.offset
            ),
        };
        (select, format!("SELECT COUNT(*) FROM {}{}", from, filter))
    }

    /// Split editor text into statements: one command per line for Redis, else SQL rules.
    pub fn statements(self, text: &str) -> Vec<(usize, usize, String)> {
        if self != Driver::Redis {
            return split_statements(text);
        }
        let mut out = Vec::new();
        let mut at = 0;
        for line in text.split_inclusive('\n') {
            let chars = line.chars().count();
            let cmd = line.trim();
            if !cmd.is_empty() && !cmd.starts_with('#') && !cmd.starts_with("//") {
                out.push((at, at + chars, cmd.to_string()));
            }
            at += chars;
        }
        out
    }

    /// True when a statement only reads. Anything else asks first in safe mode.
    pub fn reads_only(self, stmt: &str) -> bool {
        let lower = stmt.trim().to_ascii_lowercase();
        match self {
            Driver::Redis => {
                let cmd = lower.split_whitespace().next().unwrap_or("");
                matches!(
                    cmd,
                    "get"
                        | "mget"
                        | "strlen"
                        | "getrange"
                        | "exists"
                        | "type"
                        | "ttl"
                        | "pttl"
                        | "keys"
                        | "scan"
                        | "dbsize"
                        | "info"
                        | "ping"
                        | "hget"
                        | "hmget"
                        | "hgetall"
                        | "hkeys"
                        | "hvals"
                        | "hlen"
                        | "hexists"
                        | "hscan"
                        | "lrange"
                        | "llen"
                        | "lindex"
                        | "smembers"
                        | "scard"
                        | "sismember"
                        | "sscan"
                        | "zrange"
                        | "zrevrange"
                        | "zrangebyscore"
                        | "zcard"
                        | "zscore"
                        | "zscan"
                        | "xrange"
                        | "xrevrange"
                        | "xlen"
                        | "xinfo"
                        | "memory"
                        | "object"
                        | "time"
                        | "echo"
                )
            }
            Driver::MongoDb => {
                let reads = [".find(", ".findone(", ".count", ".distinct(", ".getcollectionnames(", ".stats("];
                let raw_read = lower.starts_with('{')
                    && ["\"ping\"", "\"buildinfo\"", "\"serverstatus\"", "\"listcollections\"", "\"dbstats\""]
                        .iter()
                        .any(|k| lower.contains(k));
                raw_read
                    || reads.iter().any(|r| lower.contains(r))
                    || (lower.contains(".aggregate(") && !lower.contains("$out") && !lower.contains("$merge"))
            }
            Driver::Elasticsearch if lower.starts_with("get ") => true,
            _ => is_read_only(stmt),
        }
    }

    /// The query a "New query" on a table starts with, in the engine's language.
    pub fn sample_query(self, schema: &str, table: &str) -> String {
        let t = self.qualified(schema, table);
        match self {
            Driver::MongoDb => format!("db.{}.find({{}}).limit(100)", table),
            Driver::Redis => "SCAN 0 COUNT 100".into(),
            Driver::DynamoDb => format!("SELECT * FROM {}", self.quote_ident(table)),
            Driver::SqlServer => format!("SELECT TOP 100 *\nFROM {};", t),
            _ => format!("SELECT *\nFROM {}\nLIMIT 100;", t),
        }
    }

    /// Placeholder text for an empty query editor.
    pub fn editor_hint(self) -> &'static str {
        match self {
            Driver::MongoDb => "// MongoDB shell. Ctrl+Enter runs the statement under the cursor.\ndb.users.find({ active: true }).limit(20)",
            Driver::Redis => "# One Redis command per line. Ctrl+Enter runs the line under the cursor.\nHGETALL user:1",
            Driver::Cassandra => "-- CQL. Ctrl+Enter runs the statement under the cursor.\nSELECT * FROM keyspace.table LIMIT 100;",
            Driver::DynamoDb => "-- PartiQL. Ctrl+Enter runs the statement under the cursor.\nSELECT * FROM \"Orders\" WHERE pk = 'A1';",
            Driver::InfluxDb => "-- InfluxQL. Ctrl+Enter runs the statement under the cursor.\nSELECT * FROM cpu WHERE time > now() - 1h;",
            Driver::Elasticsearch => "-- Elasticsearch SQL, or a REST call such as GET /index/_search.\nSELECT * FROM logs LIMIT 100;",
            _ => "-- Write SQL here. Ctrl+Enter runs the statement under the cursor.\nSELECT * FROM table_name LIMIT 100;",
        }
    }

    /// An INSERT for a row with only default values.
    pub fn insert_defaults(self, target: &str) -> String {
        match self {
            Driver::MySql | Driver::MariaDb => format!("INSERT INTO {} () VALUES ()", target),
            _ => format!("INSERT INTO {} DEFAULT VALUES", target),
        }
    }
}

/// One page of a table, as the data view asks for it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageQuery {
    pub schema: String,
    pub table: String,
    /// SQL WHERE clause from the filter bar (SQL-paged engines only).
    pub filter: Option<String>,
    /// (column, ascending)
    pub order: Option<(String, bool)>,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConnConfig {
    pub id: u64,
    pub name: String,
    pub driver: Driver,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub database: String,
    /// SQLite file path.
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub ssl: SslPref,
    #[serde(default)]
    pub tag: String,
    #[serde(default = "yes")]
    pub safe_mode: bool,
    /// Engine-specific settings (see `Driver::fields`), e.g. a cloud region or an API token.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    /// Reach the database through an SSH server (a local port forward).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) history: Option<crate::history::History>,
}

fn yes() -> bool {
    true
}

/// `user@host:port` (port optional) from a URL's `ssh` parameter.
fn parse_ssh_hop(hop: &str) -> Result<SshConfig, String> {
    let hop = percent_decode(hop.trim());
    let (user, rest) = hop.rsplit_once('@').ok_or("ssh= needs user@host, e.g. ssh=deploy@bastion:22")?;
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') || h.starts_with('[') => {
            (h.trim_matches(['[', ']']).to_string(), p.parse().map_err(|_| format!("ssh=: bad port {}", p))?)
        }
        _ => (rest.trim_matches(['[', ']']).to_string(), 0),
    };
    if user.is_empty() || host.is_empty() {
        return Err("ssh= needs user@host, e.g. ssh=deploy@bastion:22".into());
    }
    Ok(SshConfig { host, port, user: user.to_string(), auth: SshAuth::Agent, ..Default::default() })
}

/// An SSH hop in front of the database: Tabula forwards a local port through this server to
/// the database host and port, so the database itself never needs to be exposed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshConfig {
    pub host: String,
    /// 0 means 22.
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    /// Private key file, for `SshAuth::Key`. `~` is the home folder.
    pub key_path: String,
    /// The password, or the key's passphrase. Kept in the OS credential store, not the file.
    pub password: String,
}

impl SshConfig {
    #[cfg_attr(not(feature = "ssh"), allow(dead_code))]
    pub fn port_or_default(&self) -> u16 {
        if self.port == 0 {
            22
        } else {
            self.port
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SshAuth {
    #[default]
    Password,
    /// A private key file (OpenSSH, PEM or PuTTY format), optionally with a passphrase.
    Key,
    /// Keys held by ssh-agent, the Windows OpenSSH agent or Pageant.
    Agent,
}

impl SshAuth {
    pub const ALL: [SshAuth; 3] = [SshAuth::Password, SshAuth::Key, SshAuth::Agent];

    pub fn label(self) -> &'static str {
        match self {
            SshAuth::Password => "Password",
            SshAuth::Key => "Key file",
            SshAuth::Agent => "Agent",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SslPref {
    Disable,
    #[default]
    Prefer,
    Require,
}

impl SslPref {
    pub const ALL: [SslPref; 3] = [SslPref::Disable, SslPref::Prefer, SslPref::Require];
    pub fn label(self) -> &'static str {
        match self {
            SslPref::Disable => "Disable",
            SslPref::Prefer => "Prefer",
            SslPref::Require => "Require",
        }
    }
}

impl ConnConfig {
    /// A new config for `driver` with its usual defaults.
    pub fn new(id: u64, driver: Driver) -> ConnConfig {
        ConnConfig {
            id,
            name: String::new(),
            driver,
            host: if driver.networked() { "127.0.0.1".into() } else { String::new() },
            port: driver.default_port(),
            user: driver.default_user().into(),
            password: String::new(),
            database: String::new(),
            path: String::new(),
            ssl: SslPref::Prefer,
            tag: "local".into(),
            safe_mode: true,
            params: BTreeMap::new(),
            ssh: None,
            history: None,
        }
    }

    /// An engine setting, trimmed; empty when unset.
    pub fn param(&self, key: &str) -> &str {
        self.params.get(key).map(|s| s.trim()).unwrap_or("")
    }

    pub fn host_or_local(&self) -> &str {
        let h = self.host.trim();
        if h.is_empty() {
            "127.0.0.1"
        } else {
            h
        }
    }

    pub fn port_or_default(&self) -> u16 {
        if self.port == 0 {
            self.driver.default_port()
        } else {
            self.port
        }
    }

    /// Short "where" text for lists: host:port / database, a file name, or a cloud locator.
    pub fn endpoint(&self) -> String {
        let with_db = |base: String| {
            if self.database.trim().is_empty() {
                base
            } else {
                format!("{} / {}", base, self.database.trim())
            }
        };
        match self.driver {
            Driver::Sqlite | Driver::DuckDb | Driver::LibSql => {
                let p = self.path.trim();
                if p.is_empty() {
                    return "in memory".into();
                }
                if p.contains("://") {
                    return p.split("://").nth(1).unwrap_or(p).trim_end_matches('/').to_string();
                }
                std::path::Path::new(p).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| p.into())
            }
            Driver::BigQuery => with_db(self.param("project").to_string()),
            Driver::D1 => format!("D1 / {}", self.database.trim()),
            Driver::DynamoDb => {
                let ep = self.param("endpoint");
                with_db(if ep.is_empty() { self.param("region").to_string() } else { ep.to_string() })
            }
            Driver::MongoDb if !self.param("uri").is_empty() => {
                let u = self.param("uri");
                let host = u.split("://").nth(1).unwrap_or(u);
                let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
                host.split(['/', '?']).next().unwrap_or(host).to_string()
            }
            _ => with_db(format!("{}:{}", self.host_or_local(), self.port_or_default())),
        }
    }
}

// --- connection URLs ----------------------------------------------------------------------

impl ConnConfig {
    /// Fill this config from a connection string, keeping its id, tag and safe-mode choice.
    ///
    /// Accepted forms:
    /// * URLs for every networked engine: `postgres://`, `mysql://`, `mariadb://`,
    ///   `sqlserver://`, `cockroachdb://`,
    ///   `vertica://`, `clickhouse://`, `mongodb://`, `mongodb+srv://`, `redis://`,
    ///   `rediss://`, `cassandra://`, `elasticsearch://`, `influxdb://`,
    ///   `bigquery://project/dataset`, `libsql://`; optionally behind `jdbc:`. User, password
    ///   and database are percent-decoded, `[v6]` hosts are accepted, and query keys such as
    ///   `sslmode`, `ssl`, `user`, `password`, `authSource`, `authToken`
    ///   override or add to the URL parts.
    /// * JDBC form `jdbc:sqlserver://host:1433;databaseName=x;user=u`.
    /// * Files: `sqlite://`, `file:`, `duckdb:` or a bare path to a SQLite or DuckDB file.
    /// * libpq keyword strings: `host=db port=5432 dbname=app user=me password='a b'`.
    pub fn apply_url(&mut self, input: &str) -> Result<(), String> {
        let text = input.trim();
        if text.is_empty() {
            return Err("Paste a connection URL".into());
        }
        let text = text.strip_prefix("jdbc:").unwrap_or(text);
        let lower = text.to_ascii_lowercase();
        let parsed = if let Some((scheme, rest)) = text.split_once("://") {
            let scheme = scheme.to_ascii_lowercase();
            parse_url(scheme_driver(&scheme)?, rest, &scheme)?
        } else if let Some(path) = ["sqlite:", "file:", "duckdb:", "libsql:"].iter().find_map(|p| lower.strip_prefix(p))
        {
            let path = percent_decode(&text[text.len() - path.len()..]);
            let driver = if lower.starts_with("duckdb:") { Driver::DuckDb } else { Driver::Sqlite };
            UrlParts::file(driver, path)
        } else if text.contains('=') && !text.contains('/') && !text.contains(';') {
            parse_keywords(text)?
        } else if let Some(d) = file_driver(&lower) {
            UrlParts::file(d, text.to_string())
        } else {
            return Err("Not a connection URL: expected a scheme such as postgres://, mysql://, mongodb://, \
                        redis:// or a database file path"
                .into());
        };
        let UrlParts { driver, host, port, user, password, database, path, ssl, params } = parsed;
        let (id, tag, safe_mode, name, old_ssh) =
            (self.id, std::mem::take(&mut self.tag), self.safe_mode, std::mem::take(&mut self.name), self.ssh.take());
        *self = ConnConfig::new(id, driver);
        self.tag = tag;
        self.safe_mode = safe_mode;
        self.name = name;
        self.params = params;
        // `?ssh=user@bastion:22` routes through SSH; otherwise keep the SSH settings already in the form.
        self.ssh = match self.params.remove("ssh") {
            Some(hop) => Some(parse_ssh_hop(&hop)?),
            None => old_ssh,
        };
        if !driver.tunnels() {
            self.ssh = None;
        }
        if let Some(s) = ssl {
            self.ssl = s;
        }
        if driver.networked() {
            if !host.is_empty() {
                self.host = host;
            }
            self.port = port.unwrap_or_else(|| driver.default_port());
            if !user.is_empty() {
                self.user = user;
            }
            self.password = password;
            self.database = database;
        } else {
            match driver {
                Driver::Sqlite | Driver::DuckDb | Driver::LibSql => {
                    if path.is_empty() && driver != Driver::DuckDb {
                        return Err("The URL has no file path".into());
                    }
                    self.path = path;
                }
                _ => {
                    self.user = user;
                    self.password = password;
                    self.database = database;
                    if !host.is_empty() {
                        let key = match driver {
                            Driver::BigQuery => "project",
                            _ => "endpoint",
                        };
                        self.params.insert(key.into(), host);
                    }
                }
            }
        }
        if self.name.trim().is_empty() {
            let place = match driver {
                Driver::Sqlite | Driver::DuckDb | Driver::LibSql => String::new(),
                _ if !self.host.is_empty() && driver.networked() => self.host.clone(),
                _ => self.endpoint(),
            };
            self.name = match (self.database.is_empty(), place.is_empty()) {
                (_, true) => self.endpoint(),
                (true, false) => place,
                (false, false) => format!("{} @ {}", self.database, place),
            };
        }
        Ok(())
    }
}

/// The engine a URL scheme names.
fn scheme_driver(scheme: &str) -> Result<Driver, String> {
    Ok(match scheme {
        "postgres" | "postgresql" | "pg" | "pgsql" => Driver::Postgres,
        "cockroach" | "cockroachdb" | "crdb" => Driver::Cockroach,
        "vertica" => Driver::Vertica,
        "mysql" | "mysqlx" | "mysql2" => Driver::MySql,
        "mariadb" => Driver::MariaDb,
        "sqlserver" | "mssql" | "tds" => Driver::SqlServer,
        "clickhouse" | "ch" => Driver::ClickHouse,
        "mongodb" | "mongodb+srv" | "mongo" => Driver::MongoDb,
        "redis" | "rediss" => Driver::Redis,
        "cassandra" | "cql" | "scylla" => Driver::Cassandra,
        "elasticsearch" | "elastic" | "es" => Driver::Elasticsearch,
        "influxdb" | "influx" => Driver::InfluxDb,
        "bigquery" | "bq" => Driver::BigQuery,
        "dynamodb" => Driver::DynamoDb,
        "libsql" => Driver::LibSql,
        "sqlite" | "sqlite3" | "file" => Driver::Sqlite,
        "duckdb" => Driver::DuckDb,
        other => return Err(format!("Unsupported database type \"{}\"", other)),
    })
}

/// SQLite or DuckDB, from a file name.
fn file_driver(lower: &str) -> Option<Driver> {
    if [".duckdb", ".ddb"].iter().any(|e| lower.ends_with(e)) {
        Some(Driver::DuckDb)
    } else if [".sqlite", ".sqlite3", ".db", ".db3", ".s3db"].iter().any(|e| lower.ends_with(e)) {
        Some(Driver::Sqlite)
    } else {
        None
    }
}

#[derive(Debug)]
struct UrlParts {
    driver: Driver,
    host: String,
    port: Option<u16>,
    user: String,
    password: String,
    database: String,
    path: String,
    ssl: Option<SslPref>,
    params: BTreeMap<String, String>,
}

impl UrlParts {
    fn new(driver: Driver) -> Self {
        UrlParts {
            driver,
            host: String::new(),
            port: None,
            user: String::new(),
            password: String::new(),
            database: String::new(),
            path: String::new(),
            ssl: None,
            params: BTreeMap::new(),
        }
    }

    fn file(driver: Driver, path: String) -> Self {
        UrlParts { path, ..UrlParts::new(driver) }
    }

    /// Apply one `key=value` option (from a query string, a JDBC property or a libpq string).
    fn option(&mut self, key: &str, value: String) -> Result<(), String> {
        let param = |p: &mut UrlParts, k: &str, v: String| {
            p.params.insert(k.to_string(), v);
        };
        match key.to_ascii_lowercase().as_str() {
            "host" | "hostaddr" | "server" => self.host = value,
            "port" => self.port = Some(parse_port(&value)?),
            "user" | "username" | "uid" | "user id" => self.user = value,
            "password" | "pass" | "pwd" => self.password = value,
            "dbname" | "database" | "db" | "databasename" | "initial catalog" | "keyspace" => self.database = value,
            "sslmode" | "ssl-mode" | "ssl_mode" => {
                self.ssl = match value.to_ascii_lowercase().as_str() {
                    "disable" | "disabled" | "false" => Some(SslPref::Disable),
                    "allow" | "prefer" | "preferred" => Some(SslPref::Prefer),
                    "require" | "required" | "verify-ca" | "verify-full" | "verify_ca" | "verify_identity" => {
                        Some(SslPref::Require)
                    }
                    other => return Err(format!("Unknown SSL mode \"{}\"", other)),
                }
            }
            "ssl" | "tls" | "usessl" | "encrypt" | "secure" => {
                self.ssl = Some(match value.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" | "on" | "required" | "require" | "strict" | "mandatory" => SslPref::Require,
                    _ => SslPref::Disable,
                })
            }
            "authsource" => param(self, "auth_source", value),
            "region" | "location" | "datacenter" => param(self, &key.to_ascii_lowercase(), value),
            "authtoken" | "auth_token" | "token" => param(self, "token", value),
            "api_key" | "apikey" => param(self, "api_key", value),
            "ssh" | "ssh_tunnel" => param(self, "ssh", value),
            // Other driver options (application_name, charset, timeouts…) do not map to the form.
            _ => {}
        }
        Ok(())
    }
}

fn parse_url(driver: Driver, rest: &str, scheme: &str) -> Result<UrlParts, String> {
    if matches!(driver, Driver::Sqlite | Driver::DuckDb) {
        // sqlite:///C:/data/app.db, sqlite://C:/data/app.db, sqlite:///home/me/app.db
        let raw = percent_decode(rest.split(['?', '#']).next().unwrap_or(""));
        let windows_drive = |s: &str| s.len() > 2 && s.as_bytes()[2] == b':' && s.starts_with('/');
        let path = if windows_drive(&raw) { raw[1..].to_string() } else { raw };
        return Ok(UrlParts::file(driver, path));
    }
    let mut p = UrlParts::new(driver);
    if scheme == "rediss" {
        p.ssl = Some(SslPref::Require);
    }
    if driver == Driver::MongoDb
        && (scheme == "mongodb+srv" || rest.split(['/', '?']).next().unwrap_or("").contains(','))
    {
        // SRV records and replica-set lists are resolved by the driver: keep the whole URI.
        p.params.insert("uri".into(), format!("{}://{}", scheme, rest));
    }
    // JDBC SQL Server puts properties after ';' instead of a query string.
    let (rest, props) = match rest.split_once(';') {
        Some((r, props)) if driver == Driver::SqlServer => (r.to_string(), Some(props.to_string())),
        _ => (rest.to_string(), None),
    };
    let (main, query) = match rest.split_once('?') {
        Some((m, q)) => (m, Some(q)),
        None => (rest.as_str(), None),
    };
    let main = main.split('#').next().unwrap_or("");
    let (authority, db) = match main.split_once('/') {
        Some((a, d)) => (a, d),
        None => (main, ""),
    };
    // The password may itself contain '@': the host part starts after the last one.
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    if let Some(u) = userinfo {
        match u.split_once(':') {
            Some((user, pass)) => {
                p.user = percent_decode(user);
                p.password = percent_decode(pass);
            }
            None => p.user = percent_decode(u),
        }
    }
    // Several hosts (failover lists) are not supported by the form: keep the first.
    let hostport = hostport.split(',').next().unwrap_or("");
    if let Some(v6) = hostport.strip_prefix('[') {
        let (h, after) = v6.split_once(']').ok_or("Unclosed [ in the host")?;
        p.host = h.to_string();
        if let Some(port) = after.strip_prefix(':') {
            p.port = Some(parse_port(port)?);
        }
    } else if let Some((h, port)) = hostport.rsplit_once(':') {
        p.host = percent_decode(h);
        if !port.is_empty() {
            p.port = Some(parse_port(port)?);
        }
    } else {
        p.host = percent_decode(hostport);
    }
    let db = percent_decode(db.trim_end_matches('/'));
    match driver {
        // libsql://db-org.turso.io?authToken=… is reached over HTTPS.
        Driver::LibSql => {
            let base = if p.port.is_some() { hostport.to_string() } else { p.host.clone() };
            let tls = !(p.host == "localhost" || p.host == "127.0.0.1") || scheme == "https";
            p.path = format!("{}://{}", if tls { "https" } else { "http" }, base);
        }
        _ => p.database = db,
    }
    for pair in query.unwrap_or("").split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        p.option(&percent_decode(k), percent_decode(v))?;
    }
    for pair in props.as_deref().unwrap_or("").split(';').filter(|s| !s.trim().is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        p.option(k.trim(), v.trim().to_string())?;
    }
    Ok(p)
}

/// libpq keyword/value form: `host=db port=5432 dbname=app user=me password='it''s'`.
fn parse_keywords(text: &str) -> Result<UrlParts, String> {
    let mut p = UrlParts::new(Driver::Postgres);
    let mut chars = text.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }
        let key: String = std::iter::from_fn(|| chars.next_if(|c| *c != '=' && !c.is_whitespace())).collect();
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.next() != Some('=') {
            return Err(format!("Expected key=value after \"{}\"", key));
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut value = String::new();
        if chars.peek() == Some(&'\'') {
            chars.next();
            loop {
                match chars.next() {
                    Some('\\') => value.extend(chars.next()),
                    Some('\'') if chars.peek() == Some(&'\'') => {
                        chars.next();
                        value.push('\'');
                    }
                    Some('\'') => break,
                    Some(c) => value.push(c),
                    None => return Err("Unclosed quote in the connection string".into()),
                }
            }
        } else {
            value.extend(std::iter::from_fn(|| chars.next_if(|c| !c.is_whitespace())));
        }
        p.option(&key, value)?;
    }
    Ok(p)
}

fn parse_port(s: &str) -> Result<u16, String> {
    s.trim().parse::<u16>().map_err(|_| format!("\"{}\" is not a port number", s))
}

/// Decode `%XX` escapes. `+` is kept as is, as in URL paths and userinfo.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// --- results ------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum Continuation {
    BigQuery { job: serde_json::Value, fields: Vec<serde_json::Value>, token: String },
    DynamoDb(String),
}

#[derive(Clone, Debug, Default)]
pub struct ResultSet {
    pub more: Option<Continuation>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    /// Rows changed by a statement that returns no rows.
    pub affected: Option<u64>,
    pub elapsed_ms: f64,
    pub sql: String,
}

impl ResultSet {
    pub fn row_label(&self) -> String {
        let n = self.rows.len();
        let unit = if n == 1 { "row" } else { "rows" };
        let suffix = if self.more.is_some() { " (partial)" } else { "" };
        format!("{n} {unit}{suffix}")
    }

    pub fn has_rows(&self) -> bool {
        !self.columns.is_empty() || self.more.is_some()
    }

    pub fn cell(&self, row: usize, col: usize) -> Option<&Cell> {
        self.rows.get(row).and_then(|r| r.get(col))
    }

    pub fn col(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.eq_ignore_ascii_case(name))
    }

    pub(crate) fn text(&self, row: usize, col: usize) -> String {
        match self.cell(row, col) {
            Some(Cell::Null) | None => String::new(),
            Some(c) => c.display(),
        }
    }

    pub(crate) fn opt(&self, row: usize, col: usize) -> Option<String> {
        match self.cell(row, col) {
            Some(Cell::Null) | None => None,
            Some(c) => Some(c.display()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelKind {
    Table,
    View,
}

#[derive(Clone, Debug)]
pub struct TableRef {
    pub schema: String,
    pub name: String,
    pub kind: RelKind,
}

#[derive(Clone, Debug, Default)]
pub struct ColumnInfo {
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub pk: bool,
    pub extra: String,
}

#[derive(Clone, Debug, Default)]
pub struct TableInfo {
    pub columns: Vec<ColumnInfo>,
    /// Explicit single-column foreign keys in the same schema, keyed by source column.
    pub references: BTreeMap<String, (String, String)>,
    /// (name, definition)
    pub indexes: Vec<(String, String)>,
    pub index_error: Option<String>,
    pub ddl: String,
}

impl TableInfo {
    /// Some engines can still provide columns and DDL when their index catalog is inaccessible.
    pub(crate) fn read_indexes(&mut self, result: Result<ResultSet, String>) {
        self.indexes.clear();
        self.index_error = None;
        match result {
            Ok(rows) => self.indexes.extend((0..rows.rows.len()).map(|i| (rows.text(i, 0), rows.text(i, 1)))),
            Err(e) => self.index_error = Some(e),
        }
    }

    pub fn pk_columns(&self) -> Vec<String> {
        self.columns.iter().filter(|c| c.pk).map(|c| c.name.clone()).collect()
    }
}

// --- backend ------------------------------------------------------------------------------

/// An open connection: the engine for its driver plus timing around every call.
pub struct Backend {
    pub driver: Driver,
    engine: Box<dyn Engine>,
    pub version: String,
    /// Declared after `engine` so the engine's connection closes before the tunnel does.
    _tunnel: Option<crate::engines::ssh::Tunnel>,
}

impl Backend {
    pub fn connect(cfg: &ConnConfig) -> Result<Backend, String> {
        let (tunnel, routed) = crate::engines::ssh::route(cfg)?;
        let engine = crate::engines::connect(routed.as_ref().unwrap_or(cfg))?;
        let version = engine.version();
        Ok(Backend { driver: cfg.driver, engine, version, _tunnel: tunnel })
    }

    pub fn run(&mut self, query: &str) -> Result<ResultSet, String> {
        let started = Instant::now();
        let mut rs = self.engine.run(query)?;
        rs.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        rs.sql = query.to_string();
        Ok(rs)
    }

    pub fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        self.engine.tables()
    }

    pub fn table_info(&mut self, schema: &str, table: &str) -> Result<TableInfo, String> {
        self.engine.table_info(schema, table)
    }

    /// One page of a table and its total row count when known.
    pub fn page(
        &mut self,
        mut q: PageQuery,
        keys: &[(String, bool)],
        count_rows: bool,
    ) -> Result<(ResultSet, Option<u64>), String> {
        if self.driver.paging() == Paging::Native {
            let started = Instant::now();
            let (mut rs, total) = self.engine.browse(&q)?;
            rs.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            return Ok((rs, total));
        }
        let limit = q.limit;
        if !count_rows {
            q.limit += 1;
        }
        let (select, count) = self.driver.page_sql_with_keys(&q, keys);
        let mut rows = self.run(&select)?;
        if !count_rows {
            // A full last page and a page with a successor differ by one probe row.
            let total = (rows.rows.len() <= limit && (q.offset == 0 || !rows.rows.is_empty()))
                .then_some((q.offset + rows.rows.len()) as u64);
            rows.rows.truncate(limit);
            return Ok((rows, total));
        }
        let total = self.run(&count).ok().and_then(|c| c.cell(0, 0).and_then(|v| v.display().parse().ok()));
        Ok((rows, total))
    }

    pub fn apply(&mut self, statements: &[String]) -> Result<u64, String> {
        self.engine.apply(statements)
    }
}

// --- statements ---------------------------------------------------------------------------

/// Split a script into statements on `;`, ignoring semicolons inside quotes and comments.
/// Returns (start char index, end char index, trimmed text) for each non-empty statement.
pub fn split_statements(text: &str) -> Vec<(usize, usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let push = |out: &mut Vec<(usize, usize, String)>, s: usize, e: usize| {
        let body: String = chars[s..e].iter().collect();
        if has_code(&body) {
            out.push((s, e, body.trim().to_string()));
        }
    };
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\'' | '"' | '`' => {
                i += 1;
                while i < chars.len() {
                    if chars[i] == c {
                        if i + 1 < chars.len() && chars[i + 1] == c {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    if chars[i] == '\\' && c == '\'' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            '-' if chars.get(i + 1) == Some(&'-') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '#' => {
                // MySQL line comment; harmless elsewhere because `#` is rare outside strings.
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i += 1;
            }
            '$' => {
                // PostgreSQL dollar quoting: $tag$ ... $tag$
                let mut j = i + 1;
                while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                if j < chars.len() && chars[j] == '$' && (j == i + 1 || !chars[i + 1].is_ascii_digit()) {
                    let tag: String = chars[i..=j].iter().collect();
                    let tag_chars: Vec<char> = tag.chars().collect();
                    let mut k = j + 1;
                    let mut closed = false;
                    while k + tag_chars.len() <= chars.len() {
                        if chars[k..k + tag_chars.len()] == tag_chars[..] {
                            closed = true;
                            break;
                        }
                        k += 1;
                    }
                    i = if closed { k + tag_chars.len() - 1 } else { chars.len() };
                }
            }
            ';' => {
                push(&mut out, start, i);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < chars.len() {
        push(&mut out, start, chars.len());
    }
    out
}

/// True when the text holds something other than whitespace and comments.
fn has_code(s: &str) -> bool {
    let mut rest = s.trim();
    loop {
        if rest.is_empty() {
            return false;
        }
        if let Some(r) = rest.strip_prefix("--").or_else(|| rest.strip_prefix('#')) {
            rest = r.split_once('\n').map(|(_, b)| b).unwrap_or("").trim();
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.split_once("*/").map(|(_, b)| b).unwrap_or("").trim();
        } else {
            return true;
        }
    }
}

/// First keyword of a statement, upper-cased, after leading comments.
pub fn first_keyword(sql: &str) -> String {
    let mut rest = sql.trim();
    loop {
        if let Some(r) = rest.strip_prefix("--").or_else(|| rest.strip_prefix('#')) {
            rest = r.split_once('\n').map(|(_, b)| b).unwrap_or("").trim();
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.split_once("*/").map(|(_, b)| b).unwrap_or("").trim();
        } else if let Some(r) = rest.strip_prefix('(') {
            rest = r.trim();
        } else {
            break;
        }
    }
    rest.split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or("").to_uppercase()
}

/// Statements that only read. Anything else needs confirmation in safe mode.
pub fn is_read_only(sql: &str) -> bool {
    let kw = first_keyword(sql);
    match kw.as_str() {
        "SELECT" | "SHOW" | "EXPLAIN" | "DESCRIBE" | "DESC" | "VALUES" | "TABLE" | "PRAGMA" => true,
        "WITH" => {
            let up = sql.to_uppercase();
            !["INSERT ", "UPDATE ", "DELETE ", "MERGE "].iter().any(|w| up.contains(w))
        }
        _ => false,
    }
}

// --- worker -------------------------------------------------------------------------------

/// A fresh control for each script. Never share an interrupt with the next job on the connection.
#[derive(Clone, Default)]
pub struct ScriptControl(Arc<Mutex<ScriptState>>);

#[derive(Default)]
enum ScriptState {
    #[default]
    Queued,
    Running(Option<rusqlite::InterruptHandle>),
    CancelRequested,
    Finished,
}

impl ScriptControl {
    /// Current status and, while cancellation is possible, what it can stop.
    pub fn status(&self) -> (&'static str, Option<&'static str>) {
        match &*self.0.lock().unwrap() {
            ScriptState::Queued => ("Queued", Some("Remove this query from the queue")),
            ScriptState::Running(Some(_)) => ("Running…", Some("Interrupt SQLite and skip remaining statements")),
            ScriptState::Running(None) => ("Running…", Some("Stop after the current statement finishes")),
            ScriptState::CancelRequested => ("Cancel requested…", None),
            ScriptState::Finished => ("Finishing…", None),
        }
    }

    /// True if the request was still queued and can be detached from its tab immediately.
    pub fn cancel(&self) -> bool {
        let mut state = self.0.lock().unwrap();
        let queued = matches!(*state, ScriptState::Queued);
        match &*state {
            ScriptState::Running(Some(handle)) => handle.interrupt(),
            ScriptState::Finished | ScriptState::CancelRequested => return false,
            _ => {}
        }
        *state = ScriptState::CancelRequested;
        queued
    }

    fn canceled(&self) -> bool {
        matches!(*self.0.lock().unwrap(), ScriptState::CancelRequested)
    }
}

pub enum Job {
    Connect,
    Tables,
    Info {
        schema: String,
        table: String,
    },
    /// A page of table data plus its total row count.
    Page { query: PageQuery, keys: Vec<(String, bool)>, count_rows: bool },
    Export(Box<crate::export::TableExport>),
    More(Arc<ResultSet>),
    /// Statements run one after another; stops at the first error.
    Script {
        statements: Vec<String>,
        control: ScriptControl,
    },
    /// Statements run inside one transaction; rolled back on error.
    Apply {
        statements: Vec<String>,
    },
}

pub enum Outcome {
    Exported,
    More(ResultSet),
    Connected { version: String },
    Tables(Vec<TableRef>),
    Info(TableInfo),
    Page { rows: ResultSet, total: Option<u64> },
    Script { results: Vec<ResultSet>, error: Option<String>, canceled: bool },
    Applied { affected: u64 },
    Failed(String),
}

pub struct Reply {
    pub ticket: u64,
    pub outcome: Outcome,
}

/// A connection's worker thread.
pub struct Session {
    tx: Sender<(u64, Job)>,
    rx: Receiver<Reply>,
    next: u64,
    pub in_flight: usize,
}

impl Session {
    pub fn start(cfg: ConnConfig, ctx: egui::Context) -> Session {
        let (job_tx, job_rx) = channel::<(u64, Job)>();
        let (reply_tx, reply_rx) = channel::<Reply>();
        std::thread::Builder::new()
            .name(format!("db-{}", cfg.name))
            .spawn(move || worker(cfg, job_rx, reply_tx, ctx))
            .expect("spawn database worker");
        Session { tx: job_tx, rx: reply_rx, next: 1, in_flight: 0 }
    }

    pub fn send(&mut self, job: Job) -> u64 {
        let ticket = self.next;
        self.next += 1;
        if self.tx.send((ticket, job)).is_ok() {
            self.in_flight += 1;
        }
        ticket
    }

    pub fn poll(&mut self) -> Vec<Reply> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(r) => {
                    self.in_flight = self.in_flight.saturating_sub(1);
                    out.push(r);
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        out
    }
}

fn worker(cfg: ConnConfig, jobs: Receiver<(u64, Job)>, replies: Sender<Reply>, ctx: egui::Context) {
    let mut backend: Option<Backend> = None;
    while let Ok((ticket, job)) = jobs.recv() {
        let outcome = handle(&cfg, &mut backend, job);
        if replies.send(Reply { ticket, outcome }).is_err() {
            break;
        }
        ctx.request_repaint();
    }
}

fn handle(cfg: &ConnConfig, backend: &mut Option<Backend>, job: Job) -> Outcome {
    if matches!(&job, Job::Script { control, .. } if control.canceled()) {
        return Outcome::Script { results: Vec::new(), error: None, canceled: true };
    }
    if backend.is_none() {
        match Backend::connect(cfg) {
            Ok(b) => *backend = Some(b),
            Err(e) => return Outcome::Failed(e),
        }
    }
    let b = backend.as_mut().unwrap();
    let result = match job {
        Job::Connect => Ok(Outcome::Connected { version: b.version.clone() }),
        Job::Tables => b.tables().map(Outcome::Tables),
        Job::Info { schema, table } => b.table_info(&schema, &table).map(Outcome::Info),
        Job::Page { query, keys, count_rows } => {
            b.page(query, &keys, count_rows).map(|(rows, total)| Outcome::Page { rows, total })
        }
        Job::More(previous) => {
            let started = Instant::now();
            b.engine.more(&previous).map(|mut next| {
                next.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
                Outcome::More(next)
            })
        }
        Job::Export(export) => {
            export.run(b);
            Ok(Outcome::Exported)
        }
        Job::Script { statements, control } => {
            {
                let mut state = control.0.lock().unwrap();
                if matches!(*state, ScriptState::Queued) {
                    *state = ScriptState::Running(b.engine.interrupt_handle());
                }
            }
            let mut results = Vec::new();
            let mut error = None;
            let mut canceled = false;
            for s in statements {
                if control.canceled() {
                    canceled = true;
                    break;
                }
                match b.run(&s) {
                    Ok(rs) => results.push(rs),
                    Err(e) if e == "interrupted" && control.canceled() => {
                        canceled = true;
                        break;
                    }
                    Err(e) => {
                        error = Some(e);
                        break;
                    }
                }
            }
            // Revoke the handle before the serial worker picks up another job, including an export.
            *control.0.lock().unwrap() = ScriptState::Finished;
            Ok(Outcome::Script { results, error, canceled })
        }
        Job::Apply { statements } => b.apply(&statements).map(|affected| Outcome::Applied { affected }),
    };
    match result {
        Ok(o) => o,
        Err(e) => {
            // A dropped connection: reconnect on the next job.
            let lower = e.to_lowercase();
            if lower.contains("connection closed")
                || lower.contains("broken pipe")
                || lower.contains("connection reset")
                || lower.contains("server has gone away")
            {
                *backend = None;
            }
            Outcome::Failed(e)
        }
    }
}

// --- tests --------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    #[test]
    fn cooperative_cancel_keeps_the_current_result_and_skips_later_statements() {
        struct Cooperative(ScriptControl);
        impl Engine for Cooperative {
            fn version(&self) -> String {
                String::new()
            }
            fn run(&mut self, query: &str) -> Result<ResultSet, String> {
                assert_eq!(query, "first");
                assert!(!self.0.cancel());
                Ok(ResultSet::default())
            }
            fn tables(&mut self) -> Result<Vec<TableRef>, String> {
                unreachable!()
            }
            fn table_info(&mut self, _: &str, _: &str) -> Result<TableInfo, String> {
                unreachable!()
            }
        }
        let control = ScriptControl::default();
        let mut backend = Some(Backend {
            driver: Driver::Postgres,
            engine: Box::new(Cooperative(control.clone())),
            version: String::new(),
            _tunnel: None,
        });
        let job = Job::Script { statements: vec!["first".into(), "second".into()], control };
        let outcome = handle(&blank(), &mut backend, job);
        assert!(matches!(outcome, Outcome::Script { results, canceled: true, error: None } if results.len() == 1));
    }

    #[test]
    fn url_ssh_hop() {
        let mut c = ConnConfig::new(1, Driver::Postgres);
        c.apply_url("postgres://u:p@db.internal:5432/app?ssh=deploy@bastion.example.com:2222").unwrap();
        let ssh = c.ssh.clone().unwrap();
        assert_eq!((ssh.user.as_str(), ssh.host.as_str(), ssh.port), ("deploy", "bastion.example.com", 2222));
        assert_eq!(ssh.auth, SshAuth::Agent);
        assert_eq!(c.host, "db.internal");
        assert!(!c.params.contains_key("ssh"));
        // Re-importing a URL without ssh= keeps the hop already set in the form.
        c.apply_url("postgres://u:p@db2/app").unwrap();
        assert_eq!(c.ssh.as_ref().unwrap().host, "bastion.example.com");
        c.apply_url("mysql://root@db?ssh=me@jump").unwrap();
        assert_eq!(c.ssh.as_ref().unwrap().port, 0);
        assert!(c.apply_url("postgres://db?ssh=nouser").is_err());
        // Engines that cannot tunnel drop it.
        c.apply_url("sqlite:///tmp/a.db").unwrap();
        assert!(c.ssh.is_none());
    }

    fn blank() -> ConnConfig {
        ConnConfig::new(7, Driver::Postgres)
    }

    #[test]
    fn postgres_url_fills_every_field() {
        let mut c = blank();
        c.apply_url(
            "postgresql://app%40corp:p%3Ass%40w0rd@db.example.com:6543/sales%20db?sslmode=require&application_name=x",
        )
        .unwrap();
        assert_eq!(c.driver, Driver::Postgres);
        assert_eq!((c.host.as_str(), c.port), ("db.example.com", 6543));
        assert_eq!((c.user.as_str(), c.password.as_str()), ("app@corp", "p:ss@w0rd"));
        assert_eq!(c.database, "sales db");
        assert_eq!(c.ssl, SslPref::Require);
        assert_eq!(c.name, "sales db @ db.example.com");
        assert_eq!((c.id, c.tag.as_str(), c.safe_mode), (7, "local", true));
    }

    #[test]
    fn mysql_and_defaults() {
        let mut c = blank();
        c.apply_url("jdbc:mysql://localhost/shop?ssl-mode=DISABLED").unwrap();
        assert_eq!((c.driver, c.port, c.user.as_str()), (Driver::MySql, 3306, "root"));
        assert_eq!((c.database.as_str(), c.ssl), ("shop", SslPref::Disable));
        let mut c = blank();
        c.apply_url("mariadb://u:@[::1]:3307").unwrap();
        assert_eq!((c.host.as_str(), c.port, c.user.as_str(), c.database.as_str()), ("::1", 3307, "u", ""));
    }

    #[test]
    fn urls_for_other_engines() {
        let mut c = blank();
        c.apply_url("rediss://:pw@cache.example.com:6380/2").unwrap();
        assert_eq!((c.driver, c.port, c.database.as_str(), c.ssl), (Driver::Redis, 6380, "2", SslPref::Require));
        assert_eq!((c.user.as_str(), c.password.as_str()), ("", "pw"));

        let mut c = blank();
        c.apply_url("mongodb+srv://app:pw@cluster0.ab1cd.mongodb.net/shop?retryWrites=true").unwrap();
        assert_eq!(c.driver, Driver::MongoDb);
        assert!(c.param("uri").starts_with("mongodb+srv://app:pw@cluster0"));
        assert_eq!(c.endpoint(), "cluster0.ab1cd.mongodb.net");

        let mut c = blank();
        c.apply_url("jdbc:sqlserver://sql.local:1433;databaseName=Sales;user=sa;password=P@ss;encrypt=true").unwrap();
        assert_eq!((c.driver, c.host.as_str(), c.database.as_str()), (Driver::SqlServer, "sql.local", "Sales"));
        assert_eq!((c.user.as_str(), c.password.as_str(), c.ssl), ("sa", "P@ss", SslPref::Require));

        let mut c = blank();
        c.apply_url("libsql://shop-acme.turso.io?authToken=abc").unwrap();
        assert_eq!(
            (c.driver, c.path.as_str(), c.param("token")),
            (Driver::LibSql, "https://shop-acme.turso.io", "abc")
        );

        let mut c = blank();
        c.apply_url("cockroachdb://root@localhost:26257/defaultdb?sslmode=disable").unwrap();
        assert_eq!((c.driver, c.port, c.ssl), (Driver::Cockroach, 26257, SslPref::Disable));

        let mut c = blank();
        c.apply_url("C:\\data\\warehouse.duckdb").unwrap();
        assert_eq!(c.driver, Driver::DuckDb);
    }

    #[test]
    fn sqlite_forms() {
        for (url, path) in [
            ("sqlite:///C:/data/app.sqlite", "C:/data/app.sqlite"),
            ("sqlite:///home/me/app.db", "/home/me/app.db"),
            ("file:C:/My%20Data/x.db", "C:/My Data/x.db"),
            ("D:\\work\\local.sqlite3", "D:\\work\\local.sqlite3"),
        ] {
            let mut c = blank();
            c.apply_url(url).unwrap();
            assert_eq!((c.driver, c.path.as_str()), (Driver::Sqlite, path), "{}", url);
        }
    }

    #[test]
    fn libpq_keywords_and_errors() {
        let mut c = blank();
        c.apply_url("host=10.0.0.5 port=5433 dbname=app user=me password='it''s a secret' sslmode=disable").unwrap();
        assert_eq!((c.host.as_str(), c.port, c.database.as_str()), ("10.0.0.5", 5433, "app"));
        assert_eq!((c.password.as_str(), c.ssl), ("it's a secret", SslPref::Disable));
        assert!(blank().apply_url("ftp://localhost").is_err());
        assert!(blank().apply_url("postgres://h:notaport/db").is_err());
        assert!(blank().apply_url("hello").is_err());
    }
    use super::*;

    #[test]
    fn splits_on_semicolons_outside_quotes_and_comments() {
        let s = split_statements("select 1; select ';' -- x;\n; /* a;b */ select \"a;b\";");
        let texts: Vec<&str> = s.iter().map(|x| x.2.as_str()).collect();
        assert_eq!(texts, vec!["select 1", "select ';' -- x;", "/* a;b */ select \"a;b\""]);
    }

    #[test]
    fn splits_dollar_quoted_bodies_as_one() {
        let s = split_statements("create function f() returns int as $$ select 1; $$ language sql; select 2");
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn drops_comment_only_statements() {
        assert!(split_statements("-- nothing\n;  ").is_empty());
    }

    #[test]
    fn duckdb_attached_schema_is_split() {
        assert_eq!(Driver::DuckDb.qualified("other.sales", "t"), r#""other"."sales"."t""#);
        assert_eq!(Driver::DuckDb.qualified("other", "t"), r#""other"."t""#);
    }

    #[test]
    fn statements_and_reads_per_language() {
        let r = Driver::Redis.statements("SET a 1\n\n# note\nGET a\n");
        assert_eq!(r.iter().map(|s| s.2.as_str()).collect::<Vec<_>>(), ["SET a 1", "GET a"]);
        assert!(Driver::Redis.reads_only("hgetall user:1") && !Driver::Redis.reads_only("DEL a"));
        assert!(Driver::MongoDb.reads_only("db.users.find({a: 1}).limit(5)"));
        assert!(!Driver::MongoDb.reads_only("db.users.deleteMany({})"));
        assert!(!Driver::MongoDb.reads_only("db.users.aggregate([{$out: 'x'}])"));
        assert!(Driver::Postgres.reads_only("select 1") && !Driver::Postgres.reads_only("delete from t"));
    }

    #[test]
    fn read_only_detection() {
        assert!(is_read_only("  -- hi\n select 1"));
        assert!(is_read_only("WITH a AS (SELECT 1) SELECT * FROM a"));
        assert!(!is_read_only("with a as (select 1) delete from t"));
        assert!(!is_read_only("UPDATE t SET a = 1"));
        assert!(!is_read_only("drop table x"));
    }

    #[test]
    fn quoting() {
        assert_eq!(Driver::Postgres.quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(Driver::MySql.quote_ident("a`b"), "`a``b`");
        assert_eq!(Driver::MySql.quote_str("it's \\"), "'it''s \\\\'");
        assert_eq!(Driver::Sqlite.qualified("main", "t"), "\"t\"");
        assert_eq!(Driver::Postgres.qualified("public", "t"), "\"public\".\"t\"");
    }

    #[test]
    fn sqlite_end_to_end() {
        let dir = std::env::temp_dir().join(format!("tabula-test-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&dir);
        let cfg = ConnConfig {
            id: 1,
            name: "t".into(),
            driver: Driver::Sqlite,
            host: String::new(),
            port: 0,
            user: String::new(),
            password: String::new(),
            database: String::new(),
            path: dir.to_string_lossy().to_string(),
            ssl: SslPref::Disable,
            tag: String::new(),
            safe_mode: false,
            params: Default::default(),
            ssh: None,
            history: None,
        };
        let mut b = Backend::connect(&cfg).unwrap();
        b.run("CREATE TABLE p (id INTEGER PRIMARY KEY, name TEXT NOT NULL, price REAL)").unwrap();
        let ins = b.run("INSERT INTO p (name, price) VALUES ('a', 1.5), ('b', NULL)").unwrap();
        assert_eq!(ins.affected, Some(2));
        let rs = b.run("SELECT * FROM p ORDER BY id").unwrap();
        assert_eq!(rs.columns, vec!["id", "name", "price"]);
        assert_eq!(rs.rows[1][2], Cell::Null);
        let tables = b.tables().unwrap();
        assert_eq!(tables.len(), 1);
        let info = b.table_info("main", "p").unwrap();
        assert_eq!(info.pk_columns(), vec!["id"]);
        assert!(!info.columns[1].nullable);
        assert!(info.ddl.starts_with("CREATE TABLE p"));
        let mut none = None;
        let out = handle(
            &cfg,
            &mut none,
            Job::Apply { statements: vec!["UPDATE p SET name = 'z' WHERE id = 1".into(), "bogus".into()] },
        );
        assert!(matches!(out, Outcome::Failed(_)));
        let rs = b.run("SELECT name FROM p WHERE id = 1").unwrap();
        assert_eq!(rs.rows[0][0], Cell::Text("a".into()), "failed apply must roll back");
        drop(b);
        let _ = std::fs::remove_file(&dir);
    }
}
