// Saved connections and preferences, kept as JSON in the user's data folder
// (%APPDATA%\Tabula on Windows, ~/.config/tabula elsewhere). A `data` folder next to the
// executable (portable mode) takes precedence, and TABULA_HOME overrides everything.
// Passwords, tokens and URIs with credentials are not written to that file: they go to the OS
// credential store (Windows Credential Manager, macOS Keychain, Secret Service on Linux), one
// entry per connection. Only when no credential store is reachable do they stay in the file,
// and the interface says so.
// With a master password set (see `lock`), the whole connection list is sealed into the file
// instead and the credential store is not used; the settings stay readable.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::db::{self, Cell, TableKind};
use crate::driver::{ConnConfig, Driver, FieldKey, SslPref};
use crate::lock::{Sealed, Vault};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub auto_update: bool,
    pub dark: bool,
    pub ui_font: f32,
    pub data_font: f32,
    pub compact_rows: bool,
    pub editor_font: f32,
    pub page_size: usize,
    pub show_views: bool,
    pub sidebar_width: f32,
    /// The sidebar is folded away (Ctrl+B); the content card takes the whole window.
    pub sidebar_hidden: bool,
    /// With a master password: lock after this many idle minutes (0 = never).
    pub auto_lock: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            auto_update: false,
            dark: true,
            ui_font: 13.0,
            data_font: 13.0,
            compact_rows: false,
            editor_font: 14.0,
            page_size: 300,
            show_views: true,
            sidebar_width: crate::theme::SIDEBAR_WIDTH_DEFAULT,
            sidebar_hidden: false,
            auto_lock: 15,
        }
    }
}

pub const PAGE_SIZES: [usize; 5] = [100, 200, 300, 500, 1000];
/// Idle minutes before an automatic lock; 0 is "never".
pub const AUTO_LOCK: [u32; 5] = [0, 5, 15, 30, 60];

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
        if !AUTO_LOCK.contains(&self.auto_lock) {
            self.auto_lock = 15;
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Saved {
    /// Empty while locked.
    pub connections: Vec<ConnConfig>,
    pub settings: Settings,
    pub lock: Lock,
}

/// The master password's state.
#[derive(Clone, Debug, Default)]
pub enum Lock {
    /// No master password: secrets live in the OS credential store.
    #[default]
    Off,
    /// Set, and not entered yet: the connections are still sealed.
    Locked(Sealed),
    /// Entered: the connections are open and every save seals them again with this data key.
    Unlocked(Vault),
}

impl Saved {
    pub fn next_id(&self) -> u64 {
        self.connections.iter().map(|c| c.id).max().unwrap_or(0) + 1
    }

    pub fn locked(&self) -> bool {
        matches!(self.lock, Lock::Locked(_))
    }

    /// A master password is set.
    pub fn protected(&self) -> bool {
        !matches!(self.lock, Lock::Off)
    }
}

/// connections.json as written. `sealed` replaces `connections` under a master password.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct OnDisk {
    connections: Vec<ConnConfig>,
    settings: Settings,
    #[serde(skip_serializing_if = "Option::is_none")]
    sealed: Option<Sealed>,
}

/// Set when the last save had to leave secrets in the file (no credential store reachable).
static SECRETS_IN_FILE: AtomicBool = AtomicBool::new(false);

/// Some passwords or tokens are sitting unencrypted in connections.json.
pub fn secrets_in_file() -> bool {
    SECRETS_IN_FILE.load(Ordering::Relaxed)
}

/// The credential store's name on this system, for the interface.
pub fn credential_store_name() -> &'static str {
    if cfg!(windows) {
        "Windows Credential Manager"
    } else if cfg!(target_os = "macos") {
        "the macOS Keychain"
    } else {
        "the system keyring (Secret Service)"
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
pub(crate) fn portable_dir() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.join("data");
    dir.is_dir().then_some(dir)
}

pub fn load() -> Saved {
    load_in(&data_dir())
}

fn load_in(dir: &Path) -> Saved {
    let path = dir.join("connections.json");
    let disk: OnDisk = match std::fs::read_to_string(&path) {
        Err(_) => OnDisk::default(),
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| {
            // Never save over a file we cannot read (it may hold sealed connections): set it aside.
            let _ = std::fs::rename(&path, dir.join("connections.unreadable.json"));
            OnDisk::default()
        }),
    };
    let mut saved = Saved { connections: disk.connections, settings: disk.settings, lock: Lock::Off };
    saved.settings.clamp();
    if let Some(sealed) = disk.sealed {
        saved.connections.clear();
        saved.lock = Lock::Locked(sealed);
        return saved;
    }
    let mut legacy = false;
    for c in &mut saved.connections {
        let found = Secrets::take(c);
        if !found.is_empty() {
            // Written by a version (or a save) that kept secrets in the file: migrate below.
            found.put(c);
            legacy = true;
        } else if let Some(s) = vault::read(dir, c.id) {
            s.put(c);
        }
    }
    if legacy {
        let _ = save_in(dir, &saved);
    }
    saved
}

pub fn save(saved: &Saved) -> Result<(), String> {
    save_in(&data_dir(), saved)
}

fn save_in(dir: &Path, saved: &Saved) -> Result<(), String> {
    let mut disk = OnDisk { settings: saved.settings.clone(), ..Default::default() };
    let mut in_file = false;
    match &saved.lock {
        Lock::Locked(sealed) => disk.sealed = Some(sealed.clone()),
        Lock::Unlocked(vault) => disk.sealed = Some(seal_connections(vault, &saved.connections)?),
        Lock::Off => {
            disk.connections = saved.connections.clone();
            for c in &mut disk.connections {
                let secrets = Secrets::take(c);
                if !vault::write(dir, c.id, &secrets) {
                    // No credential store: keep them in the file rather than lose them.
                    secrets.put(c);
                    in_file = true;
                }
            }
        }
    }
    write_disk(dir, &disk)?;
    SECRETS_IN_FILE.store(in_file, Ordering::Relaxed);
    Ok(())
}

fn seal_connections(vault: &Vault, connections: &[ConnConfig]) -> Result<Sealed, String> {
    let plain = Zeroizing::new(serde_json::to_vec(connections).map_err(|e| e.to_string())?);
    vault.seal(&plain)
}

fn write_disk(dir: &Path, disk: &OnDisk) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let json = Zeroizing::new(serde_json::to_string_pretty(disk).map_err(|e| e.to_string())?);
    // Write then rename so a crash never leaves half a file behind.
    let tmp = dir.join("connections.json.tmp");
    write_private(&tmp, json.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dir.join("connections.json")).map_err(|e| e.to_string())
}

/// Readable by the owner only on Unix (the default umask leaves files world-readable). On
/// Windows the per-user AppData folder already keeps other accounts out.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f =
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        // `mode` only applies to a new file; tighten one left over from an older version too.
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(bytes)?;
        f.sync_all()
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

/// Open the sealed connections with the data key (from the master password or recovery key).
pub fn unlock(saved: &mut Saved, vault: Vault) -> Result<(), String> {
    let Lock::Locked(sealed) = &saved.lock else { return Ok(()) };
    let plain = vault.open(sealed)?;
    let connections: Vec<ConnConfig> = serde_json::from_slice(&plain)
        .map_err(|e| format!("The decrypted connections could not be read: {}", e))?;
    saved.connections = connections;
    saved.lock = Lock::Unlocked(vault);
    Ok(())
}

/// Seal the connections and drop them, and the key, until the next unlock.
pub fn lock_now(saved: &mut Saved) -> Result<(), String> {
    lock_in(&data_dir(), saved)
}

fn lock_in(dir: &Path, saved: &mut Saved) -> Result<(), String> {
    let Lock::Unlocked(vault) = &saved.lock else { return Ok(()) };
    let sealed = seal_connections(vault, &saved.connections)?;
    write_disk(dir, &OnDisk { settings: saved.settings.clone(), sealed: Some(sealed.clone()), ..Default::default() })?;
    saved.connections.clear();
    saved.lock = Lock::Locked(sealed);
    Ok(())
}

/// The open vault, to check a typed password against it or rewrap its key.
pub fn master(saved: &Saved) -> Option<&Vault> {
    match &saved.lock {
        Lock::Unlocked(k) => Some(k),
        _ => None,
    }
}

/// Turn the master password on, or save a changed password or recovery key: the connections
/// are sealed with `vault` from now on.
pub fn set_master(saved: &mut Saved, vault: Vault) -> Result<(), String> {
    set_master_in(&data_dir(), saved, vault)
}

fn set_master_in(dir: &Path, saved: &mut Saved, vault: Vault) -> Result<(), String> {
    if saved.locked() {
        return Err("Unlock Tabula first".into());
    }
    let was_off = !saved.protected();
    let previous = std::mem::replace(&mut saved.lock, Lock::Unlocked(vault));
    if let Err(e) = save_in(dir, saved) {
        saved.lock = previous;
        return Err(e);
    }
    if was_off {
        // The sealed file holds the secrets now; take them out of the credential store.
        for c in &saved.connections {
            vault::write(dir, c.id, &Secrets::default());
        }
    }
    Ok(())
}

/// Turn the master password off: the secrets go back to the credential store.
pub fn remove_master(saved: &mut Saved) -> Result<(), String> {
    if !matches!(saved.lock, Lock::Unlocked(_)) {
        return Err("Unlock Tabula first".into());
    }
    let previous = std::mem::replace(&mut saved.lock, Lock::Off);
    if let Err(e) = save(saved) {
        saved.lock = previous;
        return Err(e);
    }
    Ok(())
}

/// Where `reset` leaves the sealed file, in case the password comes back to mind.
pub const LOCKED_BACKUP: &str = "connections.locked-backup.json";

/// The master password is forgotten: start over with no connections. The sealed file is kept
/// aside (still encrypted) rather than destroyed.
pub fn reset(saved: &mut Saved) -> Result<(), String> {
    let dir = data_dir();
    let _ = std::fs::copy(dir.join("connections.json"), dir.join(LOCKED_BACKUP));
    saved.connections.clear();
    saved.lock = Lock::Off;
    save_in(&dir, saved)
}

/// Remove a deleted connection's secrets from the credential store. False when that failed.
pub fn forget(id: u64) -> bool {
    vault::write(&data_dir(), id, &Secrets::default())
}

/// Engine settings that are secret whichever engine holds them.
const SECRET_PARAMS: [&str; 5] = ["uri", "token", "api_key", "secret_key", "session_token"];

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
    /// Move the secrets out of `c`: the password, every engine field marked secret, and the
    /// keys that are secret for any engine (a pasted URL can leave a `token` on an engine that
    /// has no such field), including a MongoDB URI, which usually carries credentials.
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
        keys.extend(SECRET_PARAMS);
        keys.sort_unstable();
        keys.dedup();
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
/// Windows caps one credential at 2,560 bytes of UTF-16; longer secrets (an AWS session token
/// can come close on its own) are split over extra entries `…#id.1`, `…#id.2`, and the main
/// entry then only says how many parts there are.
mod vault {
    use super::*;

    pub(super) static WRITTEN: Mutex<Option<HashMap<(PathBuf, u64), Secrets>>> = Mutex::new(None);

    /// UTF-16 units per entry, under the Windows limit of 1,280.
    const PART: usize = 1200;
    const PARTS: &str = "\u{1}tabula-parts:";
    /// Leftover parts deleted after a shorter write; more than any real secret needs.
    const MAX_PARTS: usize = 64;

    fn entry(dir: &Path, id: u64, part: usize) -> Option<keyring::Entry> {
        let user = match part {
            0 => format!("{}#{}", dir.display(), id),
            n => format!("{}#{}.{}", dir.display(), id, n),
        };
        keyring::Entry::new("Tabula", &user).ok()
    }

    fn cached(dir: &Path, id: u64, s: &Secrets) -> bool {
        WRITTEN
            .lock()
            .ok()
            .and_then(|w| w.as_ref().map(|m| m.get(&(dir.to_path_buf(), id)) == Some(s)))
            .unwrap_or(false)
    }

    pub(super) fn read(dir: &Path, id: u64) -> Option<Secrets> {
        let main = entry(dir, id, 0)?.get_password().ok()?;
        let text = match main.strip_prefix(PARTS) {
            Some(n) => {
                let n: usize = n.parse().ok()?;
                (1..=n.min(MAX_PARTS)).map(|i| entry(dir, id, i)?.get_password().ok()).collect::<Option<String>>()?
            }
            None => main,
        };
        let text = Zeroizing::new(text);
        let s: Secrets = serde_json::from_str(&text).ok()?;
        remember(dir, id, &s);
        Some(s)
    }

    /// Split on UTF-16 length, never inside a character.
    fn split(text: &str) -> Vec<String> {
        let mut parts = vec![String::new()];
        let mut units = 0;
        for ch in text.chars() {
            if units + ch.len_utf16() > PART {
                parts.push(String::new());
                units = 0;
            }
            units += ch.len_utf16();
            parts.last_mut().expect("never empty").push(ch);
        }
        parts
    }

    /// Delete the parts after `keep`, stopping at the first that is not there.
    fn delete_parts_after(dir: &Path, id: u64, keep: usize) -> bool {
        for i in keep + 1..=MAX_PARTS {
            let Some(e) = entry(dir, id, i) else { return false };
            match e.delete_credential() {
                Ok(()) => {}
                Err(keyring::Error::NoEntry) => return true,
                Err(_) => return false,
            }
        }
        true
    }

    /// Store (or, when empty, delete) the secrets. False when the credential store failed.
    pub(super) fn write(dir: &Path, id: u64, s: &Secrets) -> bool {
        if cached(dir, id, s) {
            return true;
        }
        let Some(main) = entry(dir, id, 0) else { return s.is_empty() };
        let ok = if s.is_empty() {
            matches!(main.delete_credential(), Ok(()) | Err(keyring::Error::NoEntry))
                && delete_parts_after(dir, id, 0)
        } else {
            let Ok(text) = serde_json::to_string(s).map(Zeroizing::new) else { return false };
            let parts = split(&text);
            if parts.len() == 1 {
                main.set_password(&text).is_ok() && delete_parts_after(dir, id, 0)
            } else {
                // Parts first, then the main entry that points at them.
                parts.iter().enumerate().all(|(i, p)| entry(dir, id, i + 1).is_some_and(|e| e.set_password(p).is_ok()))
                    && main.set_password(&format!("{}{}", PARTS, parts.len())).is_ok()
                    && delete_parts_after(dir, id, parts.len())
            }
        };
        if ok {
            remember(dir, id, s);
        }
        ok
    }

    fn remember(dir: &Path, id: u64, s: &Secrets) {
        if let Ok(mut w) = WRITTEN.lock() {
            w.get_or_insert_with(HashMap::new).insert((dir.to_path_buf(), id), s.clone());
        }
    }

    #[cfg(test)]
    pub(super) fn split_for_test(text: &str) -> Vec<String> {
        split(text)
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
        history: None,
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
                            Cell::Blob(bytes) => rusqlite::types::Value::Blob(bytes.clone()),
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
    fn tokens_are_secret_on_any_engine() {
        // `postgres://…?token=…` leaves a token on an engine with no token field.
        let mut c = ConnConfig::new(4, Driver::Postgres);
        c.params.insert("token".into(), "tok".into());
        c.params.insert("session_token".into(), "st".into());
        let s = Secrets::take(&mut c);
        assert!(c.params.is_empty());
        assert_eq!(s.params.len(), 2);
    }

    #[test]
    fn long_secrets_split_under_the_windows_limit() {
        let text = format!("{}€{}", "a".repeat(1199), "b".repeat(1500));
        let parts = vault::split_for_test(&text);
        assert_eq!(parts.concat(), text);
        assert!(parts.len() == 3 && parts.iter().all(|p| p.encode_utf16().count() <= 1200));
        assert_eq!(vault::split_for_test("short"), vec!["short".to_string()]);
    }

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tabula-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    // The real cost is slow in a debug build; the flow is what is under test here.
    fn quick_vault(pw: &str) -> (Vault, zeroize::Zeroizing<String>) {
        crate::lock::create_with(pw, crate::lock::tests::QUICK).unwrap()
    }

    #[test]
    fn master_password_seals_everything() {
        let dir = temp_home("sealed");
        let mut c = ConnConfig::new(1, Driver::Postgres);
        c.name = "Billing prod".into();
        c.host = "billing.internal".into();
        c.password = "pg-pass".into();
        c.params.insert("token".into(), "tok-123".into());
        let (vault, code) = quick_vault("hunter22");
        let mut saved = Saved { lock: Lock::Unlocked(vault), ..Default::default() };
        saved.connections.push(c.clone());
        saved.settings.dark = false;
        save_in(&dir, &saved).unwrap();

        let text = std::fs::read_to_string(dir.join("connections.json")).unwrap();
        for leak in ["Billing prod", "billing.internal", "pg-pass", "tok-123"] {
            assert!(!text.contains(leak), "{} is readable in the file", leak);
        }
        assert!(!secrets_in_file());

        let mut back = load_in(&dir);
        assert!(back.locked() && back.connections.is_empty());
        assert!(!back.settings.dark, "settings stay readable while locked");
        let Lock::Locked(sealed) = back.lock.clone() else { unreachable!() };
        assert!(crate::lock::open_with_password(&sealed, "wrong one").is_err());
        assert!(back.locked());
        unlock(&mut back, crate::lock::open_with_password(&sealed, "hunter22").unwrap()).unwrap();
        assert_eq!(back.connections, vec![c]);

        // Saving while locked keeps the sealed data instead of an empty list.
        lock_in(&dir, &mut back).unwrap();
        assert!(back.locked() && back.connections.is_empty());
        save_in(&dir, &back).unwrap();
        let mut again = load_in(&dir);
        let Lock::Locked(sealed) = again.lock.clone() else { panic!("not sealed") };
        // The recovery key opens it too.
        unlock(&mut again, crate::lock::open_with_recovery(&sealed, &code).unwrap()).unwrap();
        assert_eq!(again.connections.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_file_is_set_aside_not_overwritten() {
        let dir = temp_home("unreadable");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("connections.json"), "{ not json").unwrap();
        let saved = load_in(&dir);
        assert!(saved.connections.is_empty() && !saved.protected());
        assert!(dir.join("connections.unreadable.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_home("perms");
        save_in(&dir, &Saved { lock: Lock::Unlocked(quick_vault("hunter22").0), ..Default::default() }).unwrap();
        let mode = std::fs::metadata(dir.join("connections.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "writes to the real OS credential store (under a temporary folder)"]
    fn live_credential_store_roundtrip() {
        let home = temp_home("vault-test");
        let mut c = ConnConfig::new(9, Driver::DynamoDb);
        c.password = "s3cret-value".into();
        // Longer than one Windows credential holds.
        c.params.insert("session_token".into(), "t".repeat(3000));
        save_in(&home, &Saved { connections: vec![c.clone()], ..Default::default() }).unwrap();
        assert!(!secrets_in_file());
        let file_text = std::fs::read_to_string(home.join("connections.json")).unwrap();
        assert!(!file_text.contains("s3cret-value"), "password leaked into the file");
        *vault::WRITTEN.lock().unwrap() = None; // force a real read
        assert_eq!(load_in(&home).connections[0], c);
        assert!(vault::write(&home, 9, &Secrets::default()));
        *vault::WRITTEN.lock().unwrap() = None;
        assert!(load_in(&home).connections[0].password.is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }
}
