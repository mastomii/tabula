// Saved connections and preferences, kept as JSON in the user's data folder
// (%APPDATA%\Tabula on Windows, ~/.config/tabula elsewhere). A `data` folder next to the
// executable (portable mode) takes precedence, and TABULA_HOME overrides everything.
// Passwords, tokens and URIs with credentials are not written to that file: they go to the OS
// credential store (Windows Credential Manager, macOS Keychain, Secret Service on Linux), one
// entry per connection. Only when no credential store is reachable do they stay in the file.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::db::{self, Cell, TableKind};
use crate::driver::{ConnConfig, Driver, FieldKey, SslPref};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub dark: bool,
    pub ui_font: f32,
    pub data_font: f32,
    pub editor_font: f32,
    pub page_size: usize,
    pub show_views: bool,
    pub sidebar_width: f32,
    /// The sidebar is folded away (Ctrl+B); the content card takes the whole window.
    pub sidebar_hidden: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            dark: true,
            ui_font: 13.0,
            data_font: 13.0,
            editor_font: 14.0,
            page_size: 300,
            show_views: true,
            sidebar_width: crate::theme::SIDEBAR_WIDTH_DEFAULT,
            sidebar_hidden: false,
        }
    }
}

pub const PAGE_SIZES: [usize; 5] = [100, 200, 300, 500, 1000];

impl Settings {
    pub fn clamp(&mut self) {
        use crate::theme::*;
        self.ui_font = self.ui_font.clamp(11.0, 18.0);
        self.data_font = self.data_font.clamp(DATA_MIN_FONT_SIZE, DATA_MAX_FONT_SIZE);
        self.editor_font = self.editor_font.clamp(EDITOR_MIN_FONT_SIZE, EDITOR_MAX_FONT_SIZE);
        if !PAGE_SIZES.contains(&self.page_size) {
            self.page_size = 300;
        }
        self.sidebar_width = self.sidebar_width.clamp(200.0, 480.0);
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub connections: Vec<ConnConfig>,
    pub settings: Settings,
}

impl Saved {
    pub fn next_id(&self) -> u64 {
        self.connections.iter().map(|c| c.id).max().unwrap_or(0) + 1
    }
}

pub fn data_dir() -> PathBuf {
    if let Ok(home) = std::env::var("TABULA_HOME") {
        return PathBuf::from(home);
    }
    if let Some(dir) = portable_dir() {
        return dir;
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("Tabula");
    }
    if let Ok(cfg) = std::env::var("XDG_CONFIG_HOME") {
        return PathBuf::from(cfg).join("tabula");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".config").join("tabula");
    }
    PathBuf::from(".tabula")
}

/// Portable mode: a `data` folder next to the executable holds the connections and settings,
/// so the whole folder can be carried around. The portable zip ships with that folder.
fn portable_dir() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.join("data");
    dir.is_dir().then_some(dir)
}

fn file() -> PathBuf {
    data_dir().join("connections.json")
}

pub fn load() -> Saved {
    let mut saved: Saved =
        std::fs::read_to_string(file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    saved.settings.clamp();
    let mut legacy = false;
    for c in &mut saved.connections {
        let found = Secrets::take(c);
        if !found.is_empty() {
            // Written by a version that kept secrets in the file: put them back and migrate below.
            found.put(c);
            legacy = true;
        } else if let Some(s) = vault::read(c.id) {
            s.put(c);
        }
    }
    if legacy {
        let _ = save(&saved);
    }
    saved
}

pub fn save(saved: &Saved) -> Result<(), String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut on_disk = saved.clone();
    for c in &mut on_disk.connections {
        let secrets = Secrets::take(c);
        if !vault::write(c.id, &secrets) {
            secrets.put(c); // no credential store: keep them in the file rather than lose them
        }
    }
    let json = serde_json::to_string_pretty(&on_disk).map_err(|e| e.to_string())?;
    // Write then rename so a crash never leaves half a file behind.
    let tmp = dir.join("connections.json.tmp");
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, file()).map_err(|e| e.to_string())
}

/// Remove a deleted connection's secrets from the credential store.
pub fn forget(id: u64) {
    vault::write(id, &Secrets::default());
}

/// The secret parts of a connection.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Secrets {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    password: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    params: BTreeMap<String, String>,
    /// The SSH password or key passphrase.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    ssh: String,
}

impl Secrets {
    /// Move the secrets out of `c`: the password, every engine field marked secret, and a
    /// MongoDB URI (which usually carries credentials).
    fn take(c: &mut ConnConfig) -> Secrets {
        let mut keys: Vec<&str> = c
            .driver
            .fields()
            .iter()
            .filter_map(|f| match f.key {
                FieldKey::Param(k) if f.secret => Some(k),
                _ => None,
            })
            .collect();
        keys.push("uri");
        let params = keys.into_iter().filter_map(|k| c.params.remove(k).map(|v| (k.to_string(), v))).collect();
        let ssh = c.ssh.as_mut().map(|s| std::mem::take(&mut s.password)).unwrap_or_default();
        Secrets { password: std::mem::take(&mut c.password), params, ssh }
    }

    fn put(self, c: &mut ConnConfig) {
        c.password = self.password;
        c.params.extend(self.params);
        if let Some(s) = c.ssh.as_mut() {
            if !self.ssh.is_empty() {
                s.password = self.ssh;
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.password.is_empty() && self.params.is_empty() && self.ssh.is_empty()
    }
}

/// One credential-store entry per connection, keyed by the data folder so separate
/// `TABULA_HOME`s never share secrets. Writes are skipped when nothing changed.
mod vault {
    use super::*;

    pub(super) static WRITTEN: Mutex<Option<HashMap<u64, Secrets>>> = Mutex::new(None);

    fn entry(id: u64) -> Option<keyring::Entry> {
        keyring::Entry::new("Tabula", &format!("{}#{}", data_dir().display(), id)).ok()
    }

    pub(super) fn read(id: u64) -> Option<Secrets> {
        let text = entry(id)?.get_password().ok()?;
        let s: Secrets = serde_json::from_str(&text).ok()?;
        remember(id, &s);
        Some(s)
    }

    /// Store (or, when empty, delete) the secrets. False when the credential store failed.
    pub(super) fn write(id: u64, s: &Secrets) -> bool {
        if WRITTEN.lock().ok().and_then(|w| w.as_ref().map(|m| m.get(&id) == Some(s))).unwrap_or(false) {
            return true;
        }
        let Some(e) = entry(id) else { return s.is_empty() };
        let ok = if s.is_empty() {
            matches!(e.delete_credential(), Ok(()) | Err(keyring::Error::NoEntry))
        } else {
            serde_json::to_string(s).ok().is_some_and(|text| e.set_password(&text).is_ok())
        };
        if ok {
            remember(id, s);
        }
        ok
    }

    fn remember(id: u64, s: &Secrets) {
        if let Ok(mut w) = WRITTEN.lock() {
            w.get_or_insert_with(HashMap::new).insert(id, s.clone());
        }
    }
}

/// A connection to the bundled sample database, created on first use.
pub fn sample_connection(id: u64) -> Result<ConnConfig, String> {
    let path = data_dir().join("sample.sqlite");
    if !path.exists() {
        std::fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
        build_sample(&path)?;
    }
    Ok(ConnConfig {
        id,
        name: "Sample database".into(),
        driver: Driver::Sqlite,
        host: String::new(),
        port: 0,
        user: String::new(),
        password: String::new(),
        database: String::new(),
        path: path.to_string_lossy().to_string(),
        ssl: SslPref::Disable,
        tag: "local".into(),
        safe_mode: false,
        params: Default::default(),
        ssh: None,
    })
}

/// Write the generated sample data into a real SQLite file.
pub fn build_sample(path: &std::path::Path) -> Result<(), String> {
    let tmp = path.with_extension("building");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut conn = rusqlite::Connection::open(&tmp).map_err(|e| e.to_string())?;
        let q = |s: &str| Driver::Sqlite.quote_ident(s);
        let data = db::sample_database();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            for table in data.tables.iter().filter(|t| t.kind == TableKind::Table) {
                let mut cols: Vec<String> = Vec::new();
                for c in &table.columns {
                    // An integer primary key becomes SQLite's rowid alias, so new rows get ids.
                    let int_pk = c.pk && matches!(c.ty.as_str(), "bigint" | "integer" | "int");
                    let ty = if int_pk { "INTEGER" } else { c.ty.as_str() };
                    let mut def = format!("{} {}", q(&c.name), ty);
                    if c.pk {
                        def.push_str(" PRIMARY KEY");
                    } else if c.notnull {
                        def.push_str(" NOT NULL");
                    }
                    // The generated defaults are PostgreSQL-flavoured; translate them.
                    let default = c.default.as_deref().and_then(|d| match d {
                        d if d.starts_with("nextval(") => None,
                        "now()" => Some("CURRENT_TIMESTAMP"),
                        "true" => Some("1"),
                        "false" => Some("0"),
                        d => Some(d),
                    });
                    if let Some(d) = default {
                        def.push_str(&format!(" DEFAULT {}", d));
                    }
                    if let Some(fk) = &c.fk {
                        // "main.users(id)" -> REFERENCES "users"(id)
                        let target = fk.rsplit('.').next().unwrap_or(fk);
                        if let Some((t, col)) = target.split_once('(') {
                            def.push_str(&format!(" REFERENCES {}({}", q(t), col));
                        }
                    }
                    cols.push(def);
                }
                tx.execute_batch(&format!("CREATE TABLE {} (\n  {}\n);", q(&table.name), cols.join(",\n  ")))
                    .map_err(|e| e.to_string())?;
                let names: Vec<String> = table.columns.iter().map(|c| q(&c.name)).collect();
                let marks: Vec<String> = (1..=names.len()).map(|i| format!("?{}", i)).collect();
                let sql =
                    format!("INSERT INTO {} ({}) VALUES ({})", q(&table.name), names.join(", "), marks.join(", "));
                let mut stmt = tx.prepare(&sql).map_err(|e| e.to_string())?;
                for row in &table.rows {
                    let values: Vec<rusqlite::types::Value> = row
                        .iter()
                        .map(|c| match c {
                            Cell::Null => rusqlite::types::Value::Null,
                            Cell::Int(v) => rusqlite::types::Value::Integer(*v),
                            Cell::Real(v) => rusqlite::types::Value::Real((*v * 100.0).round() / 100.0),
                            Cell::Text(s) if s == "true" => rusqlite::types::Value::Integer(1),
                            Cell::Text(s) if s == "false" => rusqlite::types::Value::Integer(0),
                            Cell::Text(s) => rusqlite::types::Value::Text(s.clone()),
                        })
                        .collect();
                    stmt.execute(rusqlite::params_from_iter(values)).map_err(|e| e.to_string())?;
                }
            }
        }
        tx.execute_batch(
            "CREATE VIEW active_users AS SELECT * FROM users WHERE is_active = 1;\n\
             CREATE INDEX idx_orders_user ON orders(user_id);\n\
             CREATE INDEX idx_events_day ON events(day);",
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn sample_builds_and_reads() {
        let path = std::env::temp_dir().join(format!("tabula-sample-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        super::build_sample(&path).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 248);
        let v: i64 = conn.query_row("SELECT COUNT(*) FROM active_users", [], |r| r.get(0)).unwrap();
        assert!(v > 0 && v < 248);
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod secret_tests {
    use super::*;

    #[test]
    fn secrets_are_split_from_the_config() {
        let mut c = ConnConfig::new(3, Driver::Elasticsearch);
        c.password = "pw".into();
        c.params.insert("api_key".into(), "k".into());
        c.params.insert("uri".into(), "mongodb://u:p@h".into());
        let before = c.clone();
        let s = Secrets::take(&mut c);
        assert!(c.password.is_empty() && c.params.is_empty());
        let json = serde_json::to_string(&c).unwrap();
        assert!(!json.contains("pw") && !json.contains("api_key") && !json.contains("mongodb://"));
        s.put(&mut c);
        assert_eq!((c.password.as_str(), &c.params), (before.password.as_str(), &before.params));
    }

    #[test]
    #[ignore = "writes to the real OS credential store (under a temporary TABULA_HOME)"]
    fn live_credential_store_roundtrip() {
        let home = std::env::temp_dir().join(format!("tabula-vault-test-{}", std::process::id()));
        std::env::set_var("TABULA_HOME", &home);
        let mut c = ConnConfig::new(9, Driver::Postgres);
        c.password = "s3cret-value".into();
        save(&Saved { connections: vec![c], ..Default::default() }).unwrap();
        let file_text = std::fs::read_to_string(home.join("connections.json")).unwrap();
        assert!(!file_text.contains("s3cret-value"), "password leaked into the file");
        *vault::WRITTEN.lock().unwrap() = None; // force a real read
        assert_eq!(load().connections[0].password, "s3cret-value");
        forget(9);
        *vault::WRITTEN.lock().unwrap() = None;
        assert!(load().connections[0].password.is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }
}
