//! Query files are explicit user saves. Restored drafts have no file binding.
use crate::{workspace::Tab, App, Dialog};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(crate) struct SqlFile {
    pub path: PathBuf,
    saved: String,
}

impl Tab {
    pub fn sql_dirty(&self) -> bool {
        self.is_query() && self.sql != self.sql_file.as_ref().map_or("", |f| f.saved.as_str())
    }

    fn bind_sql(&mut self, path: PathBuf) {
        self.title = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.sql_file = Some(SqlFile { path, saved: self.sql.clone() });
    }
}

fn check_path(path: &Path) -> io::Result<()> {
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("sql")) {
        return Err(io::Error::other("Choose a file ending in .sql."));
    }
    Ok(())
}

fn read_sql(path: &Path) -> io::Result<String> {
    check_path(path)?;
    let sql = fs::read_to_string(path)?;
    if sql.contains('\0') {
        return Err(io::Error::other("Choose a UTF-8 SQL text file."));
    }
    Ok(sql)
}

fn write_sql(tab: &mut Tab, path: PathBuf) -> io::Result<()> {
    check_path(&path)?;
    let existing = path.try_exists()?;
    if existing {
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || meta.permissions().readonly() {
            return Err(io::Error::other("Choose a writable SQL file."));
        }
        let current = read_sql(&path)?;
        if let Some(file) = tab.sql_file.as_ref().filter(|f| f.path == path) {
            if file.saved != current {
                return Err(io::Error::other("This file changed on disk. Use Save as to keep both versions."));
            }
        }
    }

    // A failed write must not truncate the user's previous query.
    let nonce = getrandom::u64().map_err(|e| io::Error::other(e.to_string()))?;
    let temp = path.with_file_name(format!(".tabula-{nonce:016x}.part"));
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.create_new(true).write(true).open(&temp)?;
    let result = (|| {
        file.write_all(tab.sql.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(temp);
        return Err(e);
    }
    tab.bind_sql(path);
    Ok(())
}

impl App {
    pub(crate) fn open_sql(&mut self) {
        let Some(ws) = self.ws_mut() else { return };
        let Some(path) = rfd::FileDialog::new().set_title("Open SQL").add_filter("SQL", &["sql"]).pick_file() else {
            return;
        };
        match read_sql(&path) {
            Ok(sql) => {
                ws.new_query(&sql);
                ws.tabs[ws.active].bind_sql(path);
            }
            Err(e) => self.dialog = Some(Dialog::Message("Could not open SQL".into(), e.to_string())),
        }
    }

    /// False on cancellation or failure, so a close prompt keeps its tab.
    pub(crate) fn save_sql(&mut self, conn: u64, id: u64, save_as: bool) -> bool {
        let Some(i) = self.ws_index(conn) else { return false };
        let Some(tab) = self.workspaces[i].tab(id).filter(|t| t.is_query()) else { return false };
        let path = match &tab.sql_file {
            Some(f) if !save_as => f.path.clone(),
            _ => {
                let name = if tab.sql_file.is_some() { tab.title.clone() } else { format!("{}.sql", tab.title) };
                let picker =
                    rfd::FileDialog::new().set_title("Save SQL as").add_filter("SQL", &["sql"]).set_file_name(name);
                let Some(path) = picker.save_file() else { return false };
                path
            }
        };
        if path.canonicalize().is_ok_and(|target| {
            self.saved
                .connections
                .iter()
                .any(|c| !c.path.is_empty() && Path::new(&c.path).canonicalize().is_ok_and(|p| p == target))
        }) {
            self.dialog =
                Some(Dialog::Message("Could not save SQL".into(), "Choose a different file from the database.".into()));
            return false;
        }
        let Some(tab) = self.workspaces[i].tabs.iter_mut().find(|t| t.id == id) else { return false };
        match write_sql(tab, path) {
            Ok(()) => {
                self.status = format!("Saved {}", tab.title);
                true
            }
            Err(e) => {
                self.dialog = Some(Dialog::Message("Could not save SQL".into(), e.to_string()));
                false
            }
        }
    }
}

#[test]
fn query_shortcuts_keep_database_open_and_grid_commit_distinct() {
    use crate::{Cmd, ConnConfig, Driver, RelKind, TableRef, View, Workspace};
    use egui::{Key, Modifiers};
    let ctx = egui::Context::default();
    let mut app = App::default();
    let mut cfg = ConnConfig::new(7, Driver::Sqlite);
    cfg.path = ":memory:".into();
    let mut ws = Workspace::open(cfg, &ctx, 300);
    ws.new_query("SELECT 1");
    app.workspaces.push(ws);
    app.current = Some(0);
    let press = |app: &mut App, key, modifiers| {
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
        ctx.begin_pass(input);
        let cmds = app.shortcuts(&ctx);
        let _ = ctx.end_pass();
        cmds
    };
    let cmd = Modifiers::COMMAND;
    let shift = cmd | Modifiers::SHIFT;
    assert!(matches!(press(&mut app, Key::O, cmd).as_slice(), [Cmd::OpenFile]));
    assert!(matches!(press(&mut app, Key::O, shift).as_slice(), [Cmd::OpenSql]));
    assert!(matches!(press(&mut app, Key::S, cmd).as_slice(), [Cmd::SaveSql { conn: 7, save_as: false, .. }]));
    assert!(matches!(press(&mut app, Key::S, shift).as_slice(), [Cmd::SaveSql { conn: 7, save_as: true, .. }]));
    app.workspaces[0]
        .open_table(&TableRef { schema: "main".into(), name: "t".into(), kind: RelKind::Table }, View::Data);
    assert!(matches!(press(&mut app, Key::S, cmd).as_slice(), [Cmd::Commit(_)]));
}

#[test]
fn sql_save_tracks_changes_and_protects_external_edits() {
    use crate::{ConnConfig, Driver, Workspace};
    let mut app = App::default();
    let mut cfg = ConnConfig::new(7, Driver::Sqlite);
    cfg.path = ":memory:".into();
    let mut ws = Workspace::open(cfg, &egui::Context::default(), 300);
    ws.new_query("SELECT 'ü';");
    let tab = &mut ws.tabs[0];
    let path = std::env::temp_dir().join(format!("tabula-{}.sql", getrandom::u64().unwrap()));
    assert!(tab.sql_dirty());
    assert!(write_sql(tab, path.with_extension("db")).is_err());
    write_sql(tab, path.clone()).unwrap();
    assert_eq!(read_sql(&path).unwrap(), tab.sql);
    assert!(!tab.sql_dirty());
    tab.sql.push(' ');
    assert!(tab.sql_dirty());
    tab.sql.pop();
    assert!(!tab.sql_dirty());
    tab.sql.clear();
    fs::write(&path, "another editor").unwrap();
    assert!(write_sql(tab, path.clone()).is_err());
    assert_eq!(read_sql(&path).unwrap(), "another editor");
    fs::remove_file(path).unwrap();
    app.workspaces.push(ws);
    app.current = Some(0);
    app.close_tab(0);
    assert!(matches!(app.dialog, Some(Dialog::DiscardTab { conn: 7, .. })));
    app.dialog = None;
    assert!(!app.disconnect(7));
    assert!(!app.can_close_workspace(0));
    assert_eq!(app.workspaces[0].tabs.len(), 1);
}
