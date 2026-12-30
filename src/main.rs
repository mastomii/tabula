// Release builds are GUI apps on Windows: no console window behind them.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod db;
mod dialogs;
mod drafts;
mod driver;
mod editor;
mod engines;
mod export;
mod grid;
mod history;
mod icons;
mod inspector;
mod layout;
mod lock;
mod motion;
mod png;
mod settings;
mod sqlfile;
mod store;
mod theme;
mod update_package;
mod updates;
mod views;
mod widgets;
mod workspace;

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use egui::{Align, Align2, Color32, Key, Layout, Modifiers, RichText, Stroke};

use dialogs::*;
use settings::{LockUi, Reveal, Section, SettingsUi};
use driver::{Category, ConnConfig, Driver, FieldKey, RelKind, ResultSet, SslPref, TableRef};
use store::{Saved, PAGE_SIZES};
use theme::Palette;
use views::*;
use widgets::*;
use workspace::{ConnState, FilterOp, TabKind, View, Workspace};

// --- entry ------------------------------------------------------------------------------

#[derive(Default)]
struct Shot {
    path: PathBuf,
    open: Option<String>,
    table: Option<String>,
    query: Option<String>,
    structure: bool,
    dialog: Option<String>,
    edit_demo: bool,
    /// Capture this many milliseconds into the last stage (to catch an animation mid-way).
    after_ms: Option<f64>,
    /// Shoot without waiting for the connection (to capture the "Connecting…" screen).
    no_wait: bool,
    stage_time: f64,
    frames: u32,
    stage: u8,
    stage_frame: u32,
    sent: bool,
}

fn main() -> eframe::Result<()> {
    let mut shot: Option<Shot> = None;
    let mut light = false;
    let mut open: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (arg.clone(), None),
        };
        let mut value = || inline.clone().or_else(|| args.next());
        match key.as_str() {
            "--screenshot" => {
                shot.get_or_insert_with(Shot::default).path = value().map(PathBuf::from).unwrap_or_default()
            }
            "--home" => {
                if let Some(h) = value() {
                    std::env::set_var("TABULA_HOME", h);
                }
            }
            "--open" => shot.get_or_insert_with(Shot::default).open = value(),
            "--table" => shot.get_or_insert_with(Shot::default).table = value(),
            "--query" => shot.get_or_insert_with(Shot::default).query = value(),
            "--dialog" => shot.get_or_insert_with(Shot::default).dialog = value(),
            "--structure" => shot.get_or_insert_with(Shot::default).structure = true,
            "--no-wait" => shot.get_or_insert_with(Shot::default).no_wait = true,
            "--edit-demo" => shot.get_or_insert_with(Shot::default).edit_demo = true,
            "--after" => shot.get_or_insert_with(Shot::default).after_ms = value().and_then(|v| v.parse().ok()),
            "--light" => light = true,
            // A database file, e.g. from "Open with" or a file association.
            other if !other.starts_with("--") => open = Some(PathBuf::from(arg)),
            _ => {}
        }
    }
    let shot = shot.filter(|s| !s.path.as_os_str().is_empty());
    let headless = shot.is_some();

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1180.0, 740.0])
        .with_min_inner_size([960.0, 560.0])
        .with_title("Tabula")
        .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default())
        // No system frame: Tabula draws its own title bar, window buttons and resize edges.
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(true)
        .with_active(!headless);
    if headless {
        #[cfg(target_os = "windows")]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }

    let shot_cell = std::cell::RefCell::new(shot);
    eframe::run_native(
        "Tabula",
        eframe::NativeOptions { viewport, centered: true, ..Default::default() },
        Box::new(move |cc| {
            let mut app = App::new(&cc.egui_ctx, shot_cell.borrow_mut().take());
            if light {
                app.saved.settings.dark = false;
            }
            app.open_on_start = open;
            Ok(Box::new(app))
        }),
    )
}

// --- app state --------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum ConfirmAction {
    Apply,
    Script,
}

struct Confirm {
    conn: u64,
    tab: u64,
    statements: Vec<String>,
    action: ConfirmAction,
}

enum Dialog {
    History(history::HistoryUi),
    Inspect(inspector::Row),
    Recovered(Vec<drafts::Draft>),
    Connection(ConnDraft),
    Settings(SettingsUi),
    /// A new recovery key, after the master password was reset with the old one.
    RecoveryKey(Reveal),
    Confirm(Confirm),
    DeleteConnection(u64),
    DiscardTab { conn: u64, tab: u64 },
    Message(String, String),
}

struct Finder {
    query: String,
    sel: usize,
    focus: bool,
}

enum FinderItem {
    Tab(usize),
    Table(TableRef),
    Connection(u64),
    Action(&'static str),
}

/// Things a view asks the app to do once drawing is finished.
enum Cmd {
    History,
    Inspect(usize),
    Status(String),
    Commit(u64),
    Run(u64, bool),
    Export(std::sync::Arc<ResultSet>, String),
    ExportAll(u64),
    NewQuery(String),
    OpenSql,
    SaveSql { conn: u64, tab: u64, save_as: bool },
    ImportUrl,
    Reconnect,
    EditConnection(u64),
    NewConnection,
    OpenSample,
    OpenFile,
    Connect(u64),
    Disconnect(u64),
    DeleteConnection(u64),
    DuplicateConnection(u64),
    CloseTab(usize),
    ToggleSidebar,
}

#[cfg_attr(test, derive(Default))]
struct App {
    saved: Saved,
    updates: updates::Updates,
    export_job: Option<export::Progress>,
    workspaces: Vec<Workspace>,
    current: Option<usize>,
    dialog: Option<Dialog>,
    finder: Option<Finder>,
    status: String,
    shot: Option<Shot>,
    /// A database file passed on the command line, opened on the first frame.
    open_on_start: Option<PathBuf>,
    style_key: Option<([u8; 4], u32, u32)>,
    title: String,
    /// The lock screen, shown while the master password has not been entered.
    lock_ui: LockUi,
    /// In-memory only. Closed sessions are never retained through a lock.
    sealed_work: Option<Result<lock::Sealed, String>>,
    /// Input time of the last activity, for the automatic lock.
    last_active: f64,
    /// "Lock now" was chosen in a dialog; done once the dialogs are drawn.
    lock_requested: bool,
}

impl App {
    fn new(ctx: &egui::Context, shot: Option<Shot>) -> App {
        install_fonts(ctx);
        egui_extras::install_image_loaders(ctx);
        let first_run = matches!(store::data_dir().join("connections.json").try_exists(), Ok(false));
        let mut saved = store::load();
        let mut status = "Ready".to_string();
        if first_run && saved.connections.is_empty() && !saved.protected() {
            // First run: offer something to click right away.
            match store::sample_connection(1) {
                Ok(c) => {
                    saved.connections.push(c);
                    let _ = store::save(&saved);
                }
                Err(e) => status = format!("Could not create the sample database: {}", e),
            }
        }
        App {
            saved,
            updates: updates::Updates::default(),
            export_job: None,
            workspaces: Vec::new(),
            current: None,
            dialog: None,
            finder: None,
            status,
            shot,
            open_on_start: None,
            style_key: None,
            title: String::new(),
            lock_ui: LockUi::default(),
            sealed_work: None,
            last_active: 0.0,
            lock_requested: false,
        }
    }

    /// The palette, crossfading for a moment after the theme is switched.
    fn pal(&self, ctx: &egui::Context) -> Palette {
        let dark = self.saved.settings.dark;
        let t = ctx.animate_bool_with_time(egui::Id::new("theme-crossfade"), dark, 0.35);
        Palette::blend(&Palette::light(), &Palette::dark(), motion::ease_out(t))
    }

    fn persist(&mut self) {
        if let Err(e) = store::save(&self.saved) {
            self.status = format!("Could not save settings: {}", e);
        }
    }

    fn ws(&self) -> Option<&Workspace> {
        self.current.and_then(|i| self.workspaces.get(i))
    }

    fn ws_mut(&mut self) -> Option<&mut Workspace> {
        self.current.and_then(|i| self.workspaces.get_mut(i))
    }

    fn ws_index(&self, conn: u64) -> Option<usize> {
        self.workspaces.iter().position(|w| w.cfg.id == conn)
    }

    fn connect(&mut self, ctx: &egui::Context, id: u64) {
        if let Some(i) = self.ws_index(id) {
            self.current = Some(i);
            return;
        }
        let Some(cfg) = self.saved.connections.iter().find(|c| c.id == id).cloned() else { return };
        self.status = format!("Connecting to {}…", cfg.name);
        let ws = Workspace::open(cfg, ctx, self.saved.settings.page_size);
        self.workspaces.push(ws);
        self.current = Some(self.workspaces.len() - 1);
    }

    /// Show the tab that needs attention, including on background connections.
    fn can_close_workspace(&mut self, i: usize) -> bool {
        let ws = &mut self.workspaces[i];
        let Some(index) = ws.tabs.iter().position(|t| t.write_in_flight() || t.has_edits() || t.sql_dirty()) else {
            return true;
        };
        if self.dialog.is_none() {
            self.current = Some(i);
            ws.active = index;
            self.finder = None;
            let tab = &ws.tabs[index];
            if tab.sql_dirty() && !tab.write_in_flight() {
                self.dialog = Some(Dialog::DiscardTab { conn: ws.cfg.id, tab: tab.id });
                return false;
            }
            let message = if tab.write_in_flight() {
                "Wait for the current operation to finish before closing."
            } else {
                "Commit or discard your changes before closing."
            };
            self.dialog = Some(Dialog::Message(format!("{} · {}", ws.cfg.name, tab.title), message.into()));
        }
        false
    }

    fn disconnect(&mut self, id: u64) -> bool {
        if let Some(i) = self.ws_index(id) {
            if !self.can_close_workspace(i) {
                return false;
            }
            let name = self.workspaces[i].cfg.name.clone();
            self.workspaces.remove(i);
            self.current = match self.current {
                Some(c) if c == i => {
                    if self.workspaces.is_empty() {
                        None
                    } else {
                        Some(i.min(self.workspaces.len() - 1))
                    }
                }
                Some(c) if c > i => Some(c - 1),
                other => other,
            };
            self.status = format!("Disconnected from {}", name);
        }
        true
    }

    fn open_sample(&mut self, ctx: &egui::Context) {
        if let Some(c) =
            self.saved.connections.iter().find(|c| c.driver == Driver::Sqlite && c.path.ends_with("sample.sqlite"))
        {
            let id = c.id;
            self.connect(ctx, id);
            return;
        }
        match store::sample_connection(self.saved.next_id()) {
            Ok(c) => {
                let id = c.id;
                self.saved.connections.push(c);
                self.persist();
                self.connect(ctx, id);
            }
            Err(e) => self.dialog = Some(Dialog::Message("Sample database".into(), e)),
        }
    }

    fn open_file(&mut self, ctx: &egui::Context) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Open a database file")
            .add_filter("SQLite or DuckDB", &["sqlite", "sqlite3", "db", "db3", "s3db", "duckdb", "ddb"])
            .add_filter("All files", &["*"])
            .pick_file()
        else {
            return;
        };
        self.open_path(ctx, &path);
    }

    /// Open a SQLite or DuckDB file, reusing its saved connection when there is one.
    fn open_path(&mut self, ctx: &egui::Context, path: &std::path::Path) {
        let path = std::fs::canonicalize(path)
            .map(|p| PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\")))
            .unwrap_or_else(|_| path.to_path_buf());
        let path_s = path.to_string_lossy().to_string();
        if let Some(c) = self.saved.connections.iter().find(|c| c.path == path_s) {
            let id = c.id;
            self.connect(ctx, id);
            return;
        }
        let id = self.saved.next_id();
        let mut cfg = ConnConfig::new(id, Driver::Sqlite);
        // The URL parser picks SQLite or DuckDB from the extension and names the connection.
        if cfg.apply_url(&path_s).is_err() {
            cfg.path = path_s;
        }
        cfg.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Database".into());
        cfg.ssl = SslPref::Disable;
        cfg.safe_mode = false;
        self.saved.connections.push(cfg);
        self.persist();
        self.connect(ctx, id);
    }

    /// Commit a table tab's pending edits (after a safe-mode confirmation if needed).
    fn request_commit(&mut self, tab_id: u64) {
        let Some(ws) = self.ws_mut() else { return };
        if let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == tab_id) {
            if tab.loading {
                return;
            }
            if let Some(page) = &tab.page {
                grid::finish_edit(&mut tab.grid, &mut tab.edits, page);
            }
            if tab.edits.is_empty() {
                return;
            }
        }
        match ws.commit_statements(tab_id) {
            Ok(statements) if statements.is_empty() => {}
            Ok(statements) => {
                if ws.cfg.safe_mode {
                    self.dialog = Some(Dialog::Confirm(Confirm {
                        conn: ws.cfg.id,
                        tab: tab_id,
                        statements,
                        action: ConfirmAction::Apply,
                    }));
                } else {
                    ws.apply(tab_id, statements);
                }
            }
            Err(e) => self.dialog = Some(Dialog::Message("Cannot commit".into(), e)),
        }
    }

    fn request_run(&mut self, tab_id: u64, all: bool) {
        let Some(ws) = self.ws_mut() else { return };
        if ws.tab(tab_id).map(|t| t.script.is_some()).unwrap_or(true) {
            return;
        }
        let statements = ws.statements_to_run(tab_id, all);
        if statements.is_empty() {
            self.status = "Nothing to run".into();
            return;
        }
        let writes = statements.iter().any(|s| !ws.cfg.driver.reads_only(s));
        if writes && ws.cfg.safe_mode {
            self.dialog = Some(Dialog::Confirm(Confirm {
                conn: ws.cfg.id,
                tab: tab_id,
                statements,
                action: ConfirmAction::Script,
            }));
        } else {
            let conn = ws.cfg.id;
            self.submit_query(conn, tab_id, statements);
        }
    }

    fn close_tab(&mut self, i: usize) {
        let Some(ws) = self.ws_mut() else { return };
        let Some(tab) = ws.tabs.get(i) else { return };
        if tab.write_in_flight() {
            self.dialog = Some(Dialog::Message(
                tab.title.clone(),
                "Wait for the current operation to finish before closing.".into(),
            ));
        } else if tab.has_edits() || tab.sql_dirty() {
            let (conn, tab) = (ws.cfg.id, tab.id);
            self.dialog = Some(Dialog::DiscardTab { conn, tab });
        } else {
            ws.close_tab(i);
        }
    }

    fn run_cmds(&mut self, ctx: &egui::Context, cmds: Vec<Cmd>) {
        for cmd in cmds {
            match cmd {
                Cmd::History => self.dialog = Some(Dialog::History(Default::default())),
                Cmd::Inspect(r) => {
                    if let Some(row) = self.ws().and_then(|ws| inspector::Row::capture(ws.active_tab()?, ws.driver(), r)) {
                        self.dialog = Some(Dialog::Inspect(row));
                    }
                }
                Cmd::Status(s) => self.status = s,
                Cmd::Commit(t) => self.request_commit(t),
                Cmd::Run(t, all) => self.request_run(t, all),
                Cmd::Export(rs, name) => self.export_result(rs, name),
                Cmd::ExportAll(id) => self.export_all(id),
                Cmd::OpenSql => self.open_sql(),
                Cmd::SaveSql { conn, tab, save_as } => {
                    self.save_sql(conn, tab, save_as);
                }
                Cmd::NewQuery(sql) => {
                    if let Some(ws) = self.ws_mut() {
                        ws.new_query(&sql);
                    }
                }
                Cmd::Reconnect => {
                    if let Some(ws) = self.ws_mut() {
                        ws.reconnect(ctx);
                    }
                }
                Cmd::EditConnection(id) => {
                    if let Some(c) = self.saved.connections.iter().find(|c| c.id == id) {
                        self.dialog = Some(Dialog::Connection(ConnDraft::edit(c)));
                    }
                }
                Cmd::NewConnection => self.dialog = Some(Dialog::Connection(ConnDraft::new(self.saved.next_id()))),
                Cmd::ImportUrl => {
                    let mut d = ConnDraft::new(self.saved.next_id());
                    d.focus_url = true;
                    self.dialog = Some(Dialog::Connection(d));
                }
                Cmd::OpenSample => self.open_sample(ctx),
                Cmd::OpenFile => self.open_file(ctx),
                Cmd::Connect(id) => self.connect(ctx, id),
                Cmd::Disconnect(id) => {
                    self.disconnect(id);
                }
                Cmd::DeleteConnection(id) => self.dialog = Some(Dialog::DeleteConnection(id)),
                Cmd::DuplicateConnection(id) => {
                    if let Some(c) = self.saved.connections.iter().find(|c| c.id == id).cloned() {
                        let mut d = ConnDraft::edit(&c);
                        d.editing = None;
                        d.cfg.id = self.saved.next_id();
                        d.cfg.name = format!("{} copy", c.name);
                        self.dialog = Some(Dialog::Connection(d));
                    }
                }
                Cmd::CloseTab(i) => self.close_tab(i),
                Cmd::ToggleSidebar => {
                    self.saved.settings.sidebar_hidden = !self.saved.settings.sidebar_hidden;
                    self.persist();
                }
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) -> Vec<Cmd> {
        let mut cmds = Vec::new();
        if self.dialog.is_some() || self.finder.is_some() {
            return cmds;
        }
        let pressed = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        if pressed(Modifiers::COMMAND, Key::P) || pressed(Modifiers::COMMAND, Key::K) {
            self.finder = Some(Finder { query: String::new(), sel: 0, focus: true });
        }
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::N) {
            cmds.push(Cmd::ImportUrl);
        }
        if pressed(Modifiers::COMMAND, Key::N) {
            cmds.push(Cmd::NewConnection);
        }
        if self.ws().is_some() && pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::O) {
            cmds.push(Cmd::OpenSql);
        } else if pressed(Modifiers::COMMAND, Key::O) {
            cmds.push(Cmd::OpenFile);
        }
        if pressed(Modifiers::COMMAND, Key::B) {
            cmds.push(Cmd::ToggleSidebar);
        }
        if self.ws().is_some() {
            if let Some(tab) = self.ws().and_then(|w| w.active_tab()).filter(|t| t.is_query()) {
                if self.finder.is_none() && !ctx.memory(|m| m.any_popup_open()) {
                    let all = pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter);
                    if all || pressed(Modifiers::COMMAND, Key::Enter) {
                        cmds.push(Cmd::Run(tab.id, all));
                    }
                }
            }
            if pressed(Modifiers::COMMAND, Key::T) {
                cmds.push(Cmd::NewQuery(String::new()));
            }
            if pressed(Modifiers::COMMAND, Key::W) {
                if let Some(ws) = self.ws() {
                    if !ws.tabs.is_empty() {
                        cmds.push(Cmd::CloseTab(ws.active));
                    }
                }
            }
            let save_as = pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
            if save_as || pressed(Modifiers::COMMAND, Key::S) {
                if let Some((conn, t)) = self.ws().and_then(|w| w.active_tab().map(|t| (w.cfg.id, t))) {
                    if t.is_query() {
                        cmds.push(Cmd::SaveSql { conn, tab: t.id, save_as });
                    } else if !save_as {
                        cmds.push(Cmd::Commit(t.id));
                    }
                }
            }
            if pressed(Modifiers::COMMAND, Key::R) || pressed(Modifiers::NONE, Key::F5) {
                if let Some(ws) = self.ws_mut() {
                    match ws.active_tab().map(|t| (t.id, t.is_query())) {
                        Some((id, false)) => ws.reload(id),
                        _ => ws.refresh_tables(),
                    }
                }
            }
            // Ctrl+Tab cycles tabs.
            if pressed(Modifiers::CTRL, Key::Tab) {
                if let Some(ws) = self.ws_mut() {
                    if !ws.tabs.is_empty() {
                        ws.active = (ws.active + 1) % ws.tabs.len();
                    }
                }
            }
        }
        cmds
    }

    fn drive_screenshot(&mut self, ctx: &egui::Context) {
        let Some(mut shot) = self.shot.take() else { return };
        shot.frames += 1;
        ctx.request_repaint();
        let since = shot.frames - shot.stage_frame;
        match shot.stage {
            0 => {
                if let Some(name) = shot.open.clone().filter(|_| !self.saved.locked()) {
                    if name == "sample" {
                        self.open_sample(ctx);
                    } else if let Some(c) = self.saved.connections.iter().find(|c| c.name == name) {
                        let id = c.id;
                        self.connect(ctx, id);
                    }
                }
                shot.stage = 1;
                shot.stage_frame = shot.frames;
            }
            1 => {
                let ready = self.ws().map(|w| matches!(w.state, ConnState::Ready) && !w.tables_loading).unwrap_or(true);
                let failed = self.ws().map(|w| matches!(w.state, ConnState::Failed(_))).unwrap_or(false);
                if ready || failed || since > 400 || shot.no_wait {
                    if let Some(ws) = self.ws_mut() {
                        if let Some(name) = &shot.table {
                            if let Some(t) = ws.tables.iter().find(|t| &t.name == name).cloned() {
                                ws.open_table(&t, if shot.structure { View::Structure } else { View::Data });
                            }
                        }
                        if let Some(q) = &shot.query {
                            ws.new_query(q);
                            let id = ws.tabs[ws.active].id;
                            let stmts = ws.statements_to_run(id, true);
                            ws.run_script(id, stmts);
                        }
                    }
                    shot.stage = 2;
                    shot.stage_frame = shot.frames;
                }
            }
            2 => {
                let busy = self.ws().map(|w| w.busy()).unwrap_or(false);
                if (!busy && since > 30) || since > 600 {
                    if shot.edit_demo {
                        if let Some(ws) = self.ws_mut() {
                            if let Some(tab) = ws.tabs.iter_mut().find(|t| !t.is_query()) {
                                if tab.page.as_ref().map(|p| p.rows.len() > 4).unwrap_or(false) {
                                    tab.edits.changed.insert((1, 1), db::Cell::Text("edited value".into()));
                                    tab.edits.deleted.insert(3);
                                    tab.grid.sel = Some((1, 1));
                                }
                            }
                        }
                    }
                    match shot.dialog.as_deref() {
                        Some(which @ ("connection" | "ssh")) => {
                            let mut d = ConnDraft::new(self.saved.next_id());
                            d.picking = false;
                            d.cfg.name = "Production API".into();
                            d.cfg.host = "db.internal.example".into();
                            d.cfg.database = "app".into();
                            d.cfg.tag = "production".into();
                            if which == "ssh" {
                                d.cfg.ssh = Some(driver::SshConfig {
                                    host: "bastion.example.com".into(),
                                    user: "deploy".into(),
                                    auth: driver::SshAuth::Key,
                                    key_path: "~/.ssh/id_ed25519".into(),
                                    ..Default::default()
                                });
                            }
                            self.dialog = Some(Dialog::Connection(d));
                        }
                        Some("import") => {
                            let mut d = ConnDraft::new(self.saved.next_id());
                            d.url =
                                "postgresql://report_ro:s3cret@db.acme.internal:6543/analytics?sslmode=require".into();
                            d.import_url();
                            self.dialog = Some(Dialog::Connection(d));
                        }
                        Some("picker") => self.dialog = Some(Dialog::Connection(ConnDraft::new(self.saved.next_id()))),
                        Some(s) if s.starts_with("settings") => {
                            let section = Section::named(s.split_once(':').map(|(_, n)| n).unwrap_or(""));
                            self.dialog = Some(Dialog::Settings(SettingsUi::at(section)));
                        }
                        Some("history") => self.run_cmds(ctx, vec![Cmd::History]),
                        Some("inspect") => self.run_cmds(ctx, vec![Cmd::Inspect(0)]),
                        Some("finder") => {
                            self.finder = Some(Finder { query: "ord".into(), sel: 0, focus: true });
                        }
                        _ => {}
                    }
                    shot.stage = 3;
                    shot.stage_frame = shot.frames;
                    shot.stage_time = ctx.input(|i| i.time);
                }
            }
            _ => {
                let due = match shot.after_ms {
                    Some(ms) => (ctx.input(|i| i.time) - shot.stage_time) * 1000.0 >= ms,
                    None => since > 20,
                };
                if due && !shot.sent {
                    shot.sent = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
                }
                let image = ctx.input(|i| {
                    i.events.iter().find_map(|e| match e {
                        egui::Event::Screenshot { image, .. } => Some(image.clone()),
                        _ => None,
                    })
                });
                if let Some(image) = image {
                    let [w, h] = image.size;
                    let mut bytes = Vec::with_capacity(w * h * 4);
                    for px in &image.pixels {
                        bytes.extend_from_slice(&px.to_array());
                    }
                    match png::write_rgba(&shot.path, w, h, &bytes) {
                        Ok(_) => println!("screenshot: {}x{} saved to {}", w, h, shot.path.display()),
                        Err(e) => eprintln!("screenshot failed: {}", e),
                    }
                    println!("status: {}", self.status);
                    if let Some(ws) = self.ws() {
                        if let ConnState::Failed(e) = &ws.state {
                            println!("connection error: {}", e);
                        }
                        for t in &ws.tabs {
                            if let Some(e) = &t.error {
                                println!("tab {} error: {}", t.title, e);
                            }
                            for (ok, m) in &t.messages {
                                println!("tab {} {}: {}", t.title, if *ok { "ok" } else { "error" }, m);
                            }
                        }
                    }
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        self.shot = Some(shot);
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drive_screenshot(ctx);

        let pal = self.pal(ctx);
        let s = &self.saved.settings;
        // The style is rebuilt only when it changes, which includes every step of the crossfade.
        let key = (pal.window.to_array(), (s.ui_font * 10.0) as u32, (s.editor_font * 10.0) as u32);
        if self.style_key != Some(key) {
            theme::apply(ctx, &pal, s.ui_font, s.editor_font);
            self.style_key = Some(key);
        }

        if let Some(job) = &self.export_job {
            if ctx.input(|i| i.viewport().close_requested()) {
                job.cancel();
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }
        // Nothing but the lock screen until the master password is entered.
        if self.saved.locked() {
            ctx.layer_painter(egui::LayerId::background()).rect_filled(ctx.screen_rect(), window_rounding(ctx), pal.window);
            self.lock_screen(ctx, &pal);
            if self.title != "Tabula" {
                ctx.send_viewport_cmd(egui::ViewportCommand::Title("Tabula".into()));
                self.title = "Tabula".into();
            }
            let p = ctx.layer_painter(egui::LayerId::background());
            if window_rounding(ctx) > 0.0 {
                p.rect_stroke(ctx.screen_rect().shrink(0.5), window_rounding(ctx), Stroke::new(1.0_f32, pal.border_hi));
            }
            resize_edges(ctx);
            return;
        }
        if let Some(path) = self.open_on_start.take() {
            self.open_path(ctx, &path);
        }
        self.auto_lock(ctx);
        if self.saved.locked() {
            ctx.request_repaint();
            return;
        }
        self.offer_drafts();

        for ws in &mut self.workspaces {
            if let Some(st) = ws.poll() {
                self.status = st;
            }
        }

        let title = match self.ws() {
            Some(ws) => format!("{} — Tabula", ws.cfg.name),
            None => "Tabula".to_string(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        let mut cmds = self.shortcuts(ctx);
        // Window colour behind everything; the content card sits on it with rounded corners.
        ctx.layer_painter(egui::LayerId::background()).rect_filled(ctx.screen_rect(), window_rounding(ctx), pal.window);
        self.sidebar(ctx, &pal, &mut cmds);
        self.central(ctx, &pal, &mut cmds);
        self.run_cmds(ctx, cmds);
        self.export_progress(ctx);
        self.dialogs(ctx, &pal);
        self.finder_ui(ctx, &pal);
        if self.shot.is_none() {
            let busy = self.export_job.is_some()
                || self.workspaces.iter().any(|w| w.tabs.iter().any(|t| t.has_edits() || t.write_in_flight() || t.sql_dirty()));
            self.updates.show(ctx, &pal, self.saved.settings.auto_update, busy);
        }
        if self.shot.is_none()
            && ctx.input(|i| i.viewport().close_requested())
            && (0..self.workspaces.len()).any(|i| !self.can_close_workspace(i))
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.request_repaint();
        }
        if std::mem::take(&mut self.lock_requested) {
            self.lock_now(ctx);
        }
        resize_edges(ctx);
    }

    /// The window is transparent; `update` paints its rounded body.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.shot.is_none() {
            let _ = store::save(&self.saved);
        }
    }
}

#[test]
fn query_shortcuts_respect_modals() {
    let ctx = egui::Context::default();
    let mut app = App::default();
    let mut cfg = ConnConfig::new(1, Driver::Sqlite);
    cfg.path = ":memory:".into();
    app.workspaces.push(Workspace::open(cfg, &ctx, 300));
    app.current = Some(0);
    app.workspaces[0].new_query("SELECT 1");
    let run = |app: &mut App| {
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        });
        ctx.begin_pass(input);
        let cmds = app.shortcuts(&ctx);
        let _ = ctx.end_pass();
        cmds.iter().any(|c| matches!(c, Cmd::Run(_, false)))
    };
    assert!(run(&mut app));
    app.dialog = Some(Dialog::Message("Test".into(), String::new()));
    assert!(!run(&mut app));
    app.dialog = None;
    app.finder = Some(Finder { query: String::new(), sel: 0, focus: true });
    assert!(!run(&mut app));
}

#[test]
fn closing_checks_background_edits_and_in_flight_writes() {
    let mut app = App::default();
    let mut cfg = ConnConfig::new(1, Driver::Sqlite);
    cfg.path = ":memory:".into();
    let mut ws = Workspace::open(cfg, &egui::Context::default(), 300);
    ws.open_table(&TableRef { schema: "main".into(), name: "t".into(), kind: RelKind::Table }, View::Data);
    ws.tabs[0].loading = false;
    ws.tabs[0].grid.editing = Some(Default::default());
    ws.new_query("");
    app.workspaces.push(ws);

    // Exit and disconnect must find a live editor outside the visible tab.
    assert!(!app.can_close_workspace(0));
    assert_eq!(app.current, Some(0));
    assert_eq!(app.workspaces[0].active, 0);
    app.close_tab(0);
    assert!(matches!(app.dialog, Some(Dialog::DiscardTab { .. })));
    assert!(app.workspaces[0].tabs[0].grid.editing.is_some());

    let tab = &mut app.workspaces[0].tabs[0];
    tab.grid.editing = None;
    tab.edits.deleted.insert(0);
    tab.loading = true;
    app.close_tab(0);
    assert!(matches!(app.dialog, Some(Dialog::Message(..))));
    assert!(!app.disconnect(1));
    assert_eq!(app.workspaces[0].tabs.len(), 2);

    app.workspaces[0].tabs[0].edits.clear();
    app.workspaces[0].tabs[1].script = Some(driver::ScriptControl::default());
    app.close_tab(1);
    assert!(!app.disconnect(1));
    assert_eq!(app.workspaces[0].tabs.len(), 2);
    app.workspaces[0].tabs[1].script = None;
    assert!(app.disconnect(1), "A plain page read must not block closing");
    assert!(app.workspaces.is_empty());
}

// --- chrome -----------------------------------------------------------------------------

/// Gap between the window edge and the content card.
const GUTTER: f32 = 8.0;
const CARD_ROUNDING: f32 = 12.0;
