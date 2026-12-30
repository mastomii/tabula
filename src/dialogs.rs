// Modal dialogs: the connection editor (engine picker, URL import, per-engine form),
// settings, confirmations and the quick finder.

use super::*;
use crate::driver::SshAuth;

pub(crate) struct ConnDraft {
    pub(crate) editing: Option<u64>,
    pub(crate) cfg: ConnConfig,
    pub(crate) port: String,
    pub(crate) test: Option<Receiver<Result<String, String>>>,
    pub(crate) test_result: Option<Result<String, String>>,
    pub(crate) error: Option<String>,
    /// Connection URL pasted into the import field, and what parsing it gave.
    pub(crate) url: String,
    pub(crate) url_result: Option<Result<(), String>>,
    /// Name the last import filled in, so a new import may replace it.
    pub(crate) url_name: Option<String>,
    pub(crate) focus_url: bool,
    /// Showing the engine picker (step one of a new connection).
    pub(crate) picking: bool,
    /// The SSH port as typed.
    pub(crate) ssh_port: String,
}

fn ssh_port_text(cfg: &ConnConfig) -> String {
    match &cfg.ssh {
        Some(s) if s.port != 0 => s.port.to_string(),
        _ => String::new(),
    }
}

impl ConnDraft {
    pub(crate) fn new(id: u64) -> ConnDraft {
        let cfg = ConnConfig::new(id, Driver::Postgres);
        ConnDraft {
            editing: None,
            port: cfg.port.to_string(),
            cfg,
            test: None,
            test_result: None,
            error: None,
            url: String::new(),
            url_result: None,
            url_name: None,
            focus_url: false,
            picking: true,
            ssh_port: String::new(),
        }
    }

    /// Switch the draft to another engine, keeping what the user typed that still applies.
    pub(crate) fn set_driver(&mut self, driver: Driver) {
        let fresh = ConnConfig::new(self.cfg.id, driver);
        let old = std::mem::replace(&mut self.cfg, fresh);
        self.cfg.name = old.name;
        self.cfg.tag = old.tag;
        self.cfg.safe_mode = old.safe_mode;
        if driver.networked() && old.driver.networked() {
            self.cfg.host = old.host;
            self.cfg.password = old.password;
            self.cfg.database = old.database;
        }
        if driver.tunnels() {
            self.cfg.ssh = old.ssh;
        }
        self.port = if driver.default_port() == 0 { String::new() } else { driver.default_port().to_string() };
        self.test_result = None;
        self.error = None;
        self.picking = false;
    }

    pub(crate) fn edit(cfg: &ConnConfig) -> ConnDraft {
        ConnDraft {
            editing: Some(cfg.id),
            port: if cfg.port == 0 { String::new() } else { cfg.port.to_string() },
            cfg: ConnConfig { history: None, ..cfg.clone() },
            test: None,
            test_result: None,
            error: None,
            url: String::new(),
            url_result: None,
            url_name: None,
            focus_url: false,
            picking: false,
            ssh_port: ssh_port_text(cfg),
        }
    }

    /// Parse `self.url` into the form. Fields the URL does not carry keep their defaults.
    pub(crate) fn import_url(&mut self) {
        if self.url.trim().is_empty() {
            self.url_result = None;
            return;
        }
        let mut cfg = self.cfg.clone();
        if self.url_name.as_deref() == Some(cfg.name.as_str()) {
            cfg.name.clear();
        }
        match cfg.apply_url(&self.url) {
            Ok(()) => {
                if let Some(feature) = engines::unavailable(cfg.driver) {
                    self.url_result = Some(Err(engines::not_built(cfg.driver, feature)));
                    return;
                }
                self.port = if cfg.port == 0 { String::new() } else { cfg.port.to_string() };
                self.url_name = Some(cfg.name.clone());
                self.ssh_port = ssh_port_text(&cfg);
                self.cfg = cfg;
                self.test_result = None;
                self.error = None;
                self.url_result = Some(Ok(()));
                self.picking = false;
            }
            Err(e) => self.url_result = Some(Err(e)),
        }
    }

    /// Validate and return the config the form describes.
    pub(crate) fn finish(&self) -> Result<ConnConfig, String> {
        let mut cfg = self.cfg.clone();
        cfg.name = cfg.name.trim().to_string();
        cfg.params.retain(|_, v| !v.trim().is_empty());
        for f in cfg.driver.fields() {
            let value = match f.key {
                FieldKey::Host => cfg.host.as_str(),
                FieldKey::User => cfg.user.as_str(),
                FieldKey::Database => cfg.database.as_str(),
                FieldKey::Path => cfg.path.as_str(),
                FieldKey::Param(k) => cfg.param(k),
                FieldKey::Password | FieldKey::Ssl => continue,
            };
            if f.required && value.trim().is_empty() {
                return Err(format!("{} is required.", f.label));
            }
        }
        if cfg.driver.networked() {
            cfg.port = if self.port.trim().is_empty() {
                cfg.driver.default_port()
            } else {
                self.port.trim().parse().map_err(|_| "Port must be a number.".to_string())?
            };
        }
        if !cfg.driver.tunnels() {
            cfg.ssh = None;
        }
        if let Some(ssh) = cfg.ssh.as_mut() {
            ssh.host = ssh.host.trim().to_string();
            ssh.user = ssh.user.trim().to_string();
            ssh.key_path = ssh.key_path.trim().to_string();
            if ssh.host.is_empty() {
                return Err("SSH host is required.".into());
            }
            if ssh.user.is_empty() {
                return Err("SSH user is required.".into());
            }
            if ssh.auth == SshAuth::Key && ssh.key_path.is_empty() {
                return Err("Choose the SSH private key file.".into());
            }
            ssh.port = if self.ssh_port.trim().is_empty() {
                0
            } else {
                self.ssh_port.trim().parse().map_err(|_| "SSH port must be a number.".to_string())?
            };
        }
        if cfg.name.is_empty() {
            cfg.name = match cfg.driver {
                Driver::Sqlite | Driver::DuckDb if !cfg.path.trim().is_empty() => std::path::Path::new(cfg.path.trim())
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| cfg.driver.short().into()),
                _ if cfg.driver.networked() => format!("{}@{}", cfg.driver.short(), cfg.host.trim()),
                _ => format!("{} · {}", cfg.driver.short(), cfg.endpoint()),
            };
        }
        Ok(cfg)
    }
}

#[test]
fn unavailable_engine_urls_keep_the_draft_intact() {
    let mut draft = ConnDraft::new(1);
    draft.url = "redis://localhost:6379".into();
    draft.import_url();
    if cfg!(feature = "redis") {
        assert_eq!(draft.cfg.driver, Driver::Redis);
        assert!(!draft.picking);
    } else {
        assert!(draft.picking);
        assert_eq!(draft.cfg.driver, Driver::Postgres);
        assert!(matches!(draft.url_result, Some(Err(_))));
    }
    draft.url = "postgres://localhost/db".into();
    draft.import_url();
    assert!(!draft.picking);
    assert_eq!(draft.url_result, Some(Ok(())));
}

pub(crate) const FORM_W: f32 = 360.0;

/// Step one of a new connection: pick an engine (or paste a URL). Returns false on Cancel.
pub(crate) fn driver_picker(ui: &mut egui::Ui, pal: &Palette, d: &mut ConnDraft) -> bool {
    ui.label(RichText::new("New connection").font(theme::semibold(17.0)).color(pal.text));
    ui.add_space(2.0);
    ui.label(
        RichText::new("Choose a database, or paste a connection URL to fill everything in.").size(13.0).color(pal.dim),
    );
    ui.add_space(16.0);
    url_import(ui, pal, d, false);
    ui.add_space(8.0);
    const GAP: f32 = 8.0;
    let size = (egui::TextStyle::Button.resolve(ui.style()).size - 1.0).max(12.0);
    let font = egui::FontId::proportional(size);
    let min_width = Driver::ALL
        .iter()
        .map(|d| ui.painter().layout_no_wrap(d.label().into(), font.clone(), pal.text).size().x + 12.0)
        .fold(98.0, f32::max);
    let columns = (((ui.available_width() + GAP) / (min_width + GAP)).floor() as usize).clamp(1, 6);
    let tile_size = egui::vec2((ui.available_width() + GAP) / columns as f32 - GAP, 72.0 + (size - 12.0) * 2.5);
    let mut chosen = None;
    let shown = motion::since_shown(ui.ctx(), egui::Id::new("driver-picker"));
    egui::ScrollArea::vertical().max_height(ui.ctx().screen_rect().height() - 250.0).auto_shrink([false, true]).show(
        ui,
        |ui| {
            for cat in Category::ALL {
                ui.add_space(8.0);
                ui.label(RichText::new(cat.label()).size(12.0).color(pal.faint));
                ui.add_space(8.0);
                let drivers: Vec<Driver> = Driver::ALL.into_iter().filter(|x| x.category() == cat).collect();
                for row in drivers.chunks(columns) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GAP;
                        for &drv in row {
                            let missing = engines::unavailable(drv);
                            let sense = if missing.is_some() { egui::Sense::hover() } else { egui::Sense::click() };
                            let (slot, r) = ui.allocate_exact_size(tile_size, sense);
                            r.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::WidgetType::Button, missing.is_none(), drv.label())
                            });
                            if r.gained_focus() {
                                r.scroll_to_me(None);
                            }
                            let current = drv == d.cfg.driver;
                            // Tiles rise in one after another, then lift a little under the pointer.
                            let order = Driver::ALL.iter().position(|x| *x == drv).unwrap_or(0);
                            let enter = motion::stagger(shown, order);
                            let hot = if missing.is_some() { 0.0 } else { motion::hover(ui, &r) };
                            let rect = slot.translate(egui::vec2(0.0, (1.0 - enter) * 10.0 - hot * 2.0));
                            let base = if current { pal.accent } else { pal.border };
                            let fill = motion::mix(pal.control, pal.hover, hot);
                            let stroke = motion::mix(base, pal.border_hi, if current { 0.0 } else { hot });
                            // Painted in a child so the entrance fade multiplies the dialog's own fade.
                            let mut tile = ui.new_child(egui::UiBuilder::new().max_rect(rect.expand(20.0)));
                            tile.multiply_opacity(enter);
                            if hot > 0.0 {
                                tile.painter().add(
                                    egui::epaint::Shadow {
                                        offset: egui::vec2(0.0, 6.0),
                                        blur: 16.0,
                                        spread: 0.0,
                                        color: Color32::from_black_alpha((hot * 70.0) as u8),
                                    }
                                    .as_shape(rect, 10.0),
                                );
                            }
                            let edge =
                                if r.has_focus() { Stroke::new(2.0_f32, pal.accent) } else { Stroke::new(1.0_f32, stroke) };
                            tile.painter().rect(rect, 10.0, fill, edge);
                            if let Some(feature) = missing {
                                tile.painter().text(
                                    rect.center_bottom() - egui::vec2(0.0, 3.0),
                                    egui::Align2::CENTER_BOTTOM,
                                    "Unavailable",
                                    egui::FontId::proportional(size - 1.0),
                                    pal.dim,
                                );
                                r.on_hover_text(engines::not_built(drv, feature));
                                tile.multiply_opacity(0.6);
                                icons::paint(&tile, pal, drv, egui::Rect::from_center_size(
                                    rect.center_top() + egui::vec2(0.0, 18.0), egui::vec2(24.0, 24.0),
                                ));
                                tile.painter().text(
                                    rect.center_top() + egui::vec2(0.0, 34.0),
                                    egui::Align2::CENTER_TOP,
                                    drv.label(),
                                    font.clone(),
                                    pal.text,
                                );
                                continue;
                            }
                            let icon = egui::Rect::from_center_size(
                                egui::pos2(rect.center().x, rect.top() + 22.0),
                                egui::vec2(30.0, 30.0),
                            );
                            icons::paint(&tile, pal, drv, icon);
                            tile.painter().text(
                                rect.center_top() + egui::vec2(0.0, 41.0),
                                egui::Align2::CENTER_TOP,
                                drv.label(),
                                font.clone(),
                                pal.text,
                            );
                            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                chosen = Some(drv);
                            }
                        }
                    });
                    ui.add_space(GAP);
                }
            }
        },
    );
    if let Some(drv) = chosen {
        d.set_driver(drv);
    }
    ui.add_space(12.0);
    let mut keep = true;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if soft_button(ui, pal, "Cancel").clicked() {
            keep = false;
        }
    });
    keep
}

/// One row of the connection form, by field kind.
/// The "Over SSH" rows of the connection form: a switch, then the SSH server and how to log in.
fn ssh_rows(ui: &mut egui::Ui, pal: &Palette, d: &mut ConnDraft) {
    field_label(ui, pal, "SSH");
    let mut on = d.cfg.ssh.is_some();
    let toggle = hand(ui.checkbox(&mut on, "Connect through an SSH server"));
    if toggle.changed() {
        if on {
            // Bring the new rows into view inside the fixed-height form.
            toggle.scroll_to_me(Some(Align::Min));
        }
        d.cfg.ssh = on.then(|| driver::SshConfig { auth: SshAuth::Password, ..Default::default() });
        d.ssh_port.clear();
        d.test_result = None;
    }
    ui.end_row();
    let Some(ssh) = d.cfg.ssh.as_mut() else { return };
    let appear = motion::appear(ui.ctx(), egui::Id::new("ssh-rows"), 1, motion::MEDIUM);
    ui.multiply_opacity(appear);

    field_label(ui, pal, "SSH host");
    ui.horizontal(|ui| {
        ui.add(field(&mut ssh.host).hint_text("bastion.example.com").desired_width(FORM_W - 124.0));
        ui.label(RichText::new("Port").color(pal.dim));
        ui.add(field(&mut d.ssh_port).hint_text("22").desired_width(60.0));
    });
    ui.end_row();

    field_label(ui, pal, "SSH user");
    ui.add(field(&mut ssh.user).hint_text("ubuntu").desired_width(FORM_W));
    ui.end_row();

    field_label(ui, pal, "SSH login");
    let labels: Vec<&str> = SshAuth::ALL.iter().map(|a| a.label()).collect();
    let cur = SshAuth::ALL.iter().position(|a| *a == ssh.auth).unwrap_or(0);
    if let Some(i) = segmented(ui, pal, &labels, cur) {
        ssh.auth = SshAuth::ALL[i];
    }
    ui.end_row();

    match ssh.auth {
        SshAuth::Password => {
            field_label(ui, pal, "SSH password");
            ui.add(field(&mut ssh.password).password(true).desired_width(FORM_W));
            ui.end_row();
        }
        SshAuth::Key => {
            field_label(ui, pal, "Key file");
            ui.horizontal(|ui| {
                ui.add(field(&mut ssh.key_path).hint_text("~/.ssh/id_ed25519").desired_width(FORM_W - 92.0));
                if soft_button(ui, pal, "Browse…").clicked() {
                    let mut pick = rfd::FileDialog::new();
                    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
                        pick = pick.set_directory(std::path::PathBuf::from(home).join(".ssh"));
                    }
                    if let Some(p) = pick.pick_file() {
                        ssh.key_path = p.to_string_lossy().to_string();
                    }
                }
            });
            ui.end_row();
            field_label(ui, pal, "Passphrase");
            ui.add(field(&mut ssh.password).password(true).hint_text("If the key has one").desired_width(FORM_W));
            ui.end_row();
        }
        SshAuth::Agent => {
            field_label(ui, pal, "");
            let agent = if cfg!(windows) { "the OpenSSH agent or Pageant" } else { "ssh-agent" };
            ui.label(RichText::new(format!("Uses the keys loaded in {}.", agent)).size(12.5).color(pal.dim));
            ui.end_row();
        }
    }
}

pub(crate) fn conn_field(ui: &mut egui::Ui, pal: &Palette, d: &mut ConnDraft, f: &driver::Field) {
    let drv = d.cfg.driver;
    match f.key {
        FieldKey::Host => {
            ui.horizontal(|ui| {
                ui.add(field(&mut d.cfg.host).hint_text(f.hint).desired_width(FORM_W - 124.0));
                ui.label(RichText::new("Port").color(pal.dim));
                ui.add(field(&mut d.port).hint_text(drv.default_port().to_string()).desired_width(60.0));
            });
        }
        FieldKey::User => {
            ui.add(field(&mut d.cfg.user).hint_text(drv.default_user()).desired_width(FORM_W));
        }
        FieldKey::Password => {
            ui.add(field(&mut d.cfg.password).password(true).desired_width(FORM_W));
        }
        FieldKey::Database => {
            ui.add(field(&mut d.cfg.database).hint_text(f.hint).desired_width(FORM_W));
        }
        FieldKey::Ssl => {
            if drv.http() {
                let cur = usize::from(d.cfg.ssl == SslPref::Require);
                if let Some(i) = segmented(ui, pal, &["HTTP", "HTTPS"], cur) {
                    d.cfg.ssl = if i == 1 { SslPref::Require } else { SslPref::Disable };
                }
            } else {
                let labels: Vec<&str> = SslPref::ALL.iter().map(|s| s.label()).collect();
                let cur = SslPref::ALL.iter().position(|x| *x == d.cfg.ssl).unwrap_or(1);
                if let Some(i) = segmented(ui, pal, &labels, cur) {
                    d.cfg.ssl = SslPref::ALL[i];
                }
            }
        }
        FieldKey::Path | FieldKey::Param(_) => {
            let value = match f.key {
                FieldKey::Param(k) => d.cfg.params.entry(k.to_string()).or_default(),
                _ => &mut d.cfg.path,
            };
            ui.horizontal(|ui| {
                let w = if f.file { FORM_W - 92.0 } else { FORM_W };
                ui.add(field(value).hint_text(f.hint).password(f.secret).desired_width(w));
                if f.file && soft_button(ui, pal, "Browse…").clicked() {
                    let (name, exts): (&str, &[&str]) = match drv {
                        Driver::DuckDb => ("DuckDB", &["duckdb", "ddb", "db"]),
                        Driver::BigQuery => ("JSON key", &["json"]),
                        _ => ("SQLite", &["sqlite", "sqlite3", "db", "db3", "s3db"]),
                    };
                    let pick = rfd::FileDialog::new().add_filter(name, exts).add_filter("All files", &["*"]);
                    // A new file is fine for embedded engines: they create it on first open.
                    let picked = if matches!(drv, Driver::Sqlite | Driver::DuckDb) && ui.input(|i| i.modifiers.shift) {
                        pick.save_file()
                    } else {
                        pick.pick_file()
                    };
                    if let Some(p) = picked {
                        *value = p.to_string_lossy().to_string();
                    }
                }
            });
        }
    }
}

/// "Import from URL" row of the connection form: parses as the user types or pastes, and
/// fills the form below on success.
pub(crate) fn url_import(ui: &mut egui::Ui, pal: &Palette, d: &mut ConnDraft, examples: bool) {
    ui.label(RichText::new("Import from URL").size(12.5).color(pal.dim));
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let r = ui.add(
            field(&mut d.url)
                .hint_text("postgres://user@host/db")
                .desired_width(ui.available_width() - 84.0),
        );
        if std::mem::take(&mut d.focus_url) {
            r.request_focus();
        }
        if r.changed() {
            d.import_url();
        }
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if soft_button(ui, pal, "Import").clicked() || enter {
            d.import_url();
        }
    });
    let (text, color) = match &d.url_result {
        Some(Ok(())) => ("✓ Form filled from the URL. Check it, then save.".to_string(), pal.green),
        Some(Err(e)) => (e.clone(), pal.red),
        None if !examples => return,
        None => (
            "Works with postgres://, mysql://, sqlserver://, mongodb+srv://, redis://, libsql://, JDBC URLs and more"
                .into(),
            pal.faint,
        ),
    };
    ui.add_space(4.0);
    ui.label(RichText::new(text).size(12.0).color(color));
}

fn same_target(previous: &ConnConfig, cfg: &ConnConfig) -> bool {
    let target = ConnConfig {
        name: cfg.name.clone(),
        tag: cfg.tag.clone(),
        safe_mode: cfg.safe_mode,
        history: None,
        ..previous.clone()
    };
    target == *cfg
}

/// Never carry a page, its keys or pending SQL across database sessions.
fn update_connection(ws: &mut Workspace, cfg: &ConnConfig, ctx: &egui::Context) -> Result<(), String> {
    if same_target(&ws.cfg, cfg) {
        ws.cfg = cfg.clone();
        return Ok(());
    }
    for tab in &ws.tabs {
        if tab.script.is_some() || tab.loading {
            return Err(format!("Wait for {} to finish before changing the connection.", tab.title));
        }
        if tab.has_edits() {
            return Err(format!("Commit or discard the changes in {} first.", tab.title));
        }
        if tab.sql_dirty() {
            return Err(format!("Save or discard the query in {} before changing the connection.", tab.title));
        }
    }
    *ws = Workspace::open(cfg.clone(), ctx, ws.page_size);
    Ok(())
}

#[test]
fn changing_database_requires_clean_tabs_and_starts_a_fresh_workspace() {
    let ctx = egui::Context::default();
    let mut cfg = ConnConfig::new(1, Driver::Sqlite);
    cfg.path = ":memory:".into();
    let mut ws = Workspace::open(cfg.clone(), &ctx, 300);
    ws.new_query("SELECT 1");
    cfg.name = "Renamed".into();
    update_connection(&mut ws, &cfg, &ctx).unwrap();
    assert_eq!(ws.tabs[0].sql, "SELECT 1");

    cfg.path = "file:second?mode=memory".into();
    assert!(update_connection(&mut ws, &cfg, &ctx).is_err());
    ws.tabs[0].sql.clear();
    ws.tabs[0].edits.deleted.insert(0);
    assert!(update_connection(&mut ws, &cfg, &ctx).is_err());
    assert_eq!(ws.cfg.path, ":memory:");
    assert!(ws.tabs[0].edits.deleted.contains(&0));
    ws.tabs[0].edits.clear();
    update_connection(&mut ws, &cfg, &ctx).unwrap();
    assert_eq!(ws.cfg, cfg);
    assert!(ws.tabs.is_empty());
}

#[test]
fn finder_ranks_before_limiting_and_limits_tabs_to_the_current_workspace() {
    let mut app = App::default();
    assert!(app.finder_items("new SQL query").is_empty());
    let mut cfg = ConnConfig::new(1, Driver::Sqlite);
    cfg.path = ":memory:".into();
    let mut ws = Workspace::open(cfg, &egui::Context::default(), 300);
    ws.new_query("");
    ws.tabs[0].title = "Totals".into();
    for i in 0..100 {
        ws.tables.push(TableRef { schema: "main".into(), name: format!("orders_{i}"), kind: RelKind::Table });
    }
    ws.tables.push(TableRef { schema: "main".into(), name: "orders".into(), kind: RelKind::Table });
    app.workspaces.push(ws);
    assert!(app.finder_items("totals").is_empty());
    app.current = Some(0);
    assert!(matches!(app.finder_items("totals")[0].0, FinderItem::Tab(0)));
    assert_eq!(app.finder_items(" ORDERS ")[0].1, "orders");
    let all = app.finder_items("");
    assert_eq!(all.len(), 60);
    assert!(all.iter().any(|(item, _, _)| matches!(item, FinderItem::Action("New SQL query"))));
}

impl App {
    pub(crate) fn dialogs(&mut self, ctx: &egui::Context, pal: &Palette) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let mut keep = true;
        if ctx.input(|i| i.key_pressed(Key::Escape)) && !ctx.memory(|m| m.any_popup_open()) {
            keep = false;
        }
        match &mut dialog {
            Dialog::History(state) => keep &= self.history_dialog(ctx, pal, state),
            Dialog::Inspect(row) => keep &= row.show(ctx, pal),
            Dialog::Recovered(drafts) => keep = self.review_drafts(ctx, pal, drafts),
            Dialog::Connection(d) => keep &= self.connection_dialog(ctx, pal, d),
            // Escape never closes a recovery key that has not been confirmed as saved.
            Dialog::Settings(st) => keep = (keep || st.revealing()) && self.settings_dialog(ctx, pal, st),
            Dialog::RecoveryKey(r) => keep = self.recovery_dialog(ctx, pal, r),
            Dialog::Confirm(c) => {
                let mut go = false;
                let title = match c.action {
                    ConfirmAction::Apply => "Commit these changes?",
                    ConfirmAction::Script => "Run statements that change data?",
                };
                modal(ctx, pal, "confirm", 620.0, |ui| {
                    ui.label(RichText::new(title).size(16.0).strong().color(pal.text));
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Safe mode is on for this connection. Review the SQL before it runs.")
                            .color(pal.dim),
                    );
                    ui.add_space(10.0);
                    egui::Frame::none().fill(pal.window).rounding(8.0).inner_margin(10.0).show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for s in &c.statements {
                                ui.label(RichText::new(format!("{};", s)).monospace().color(pal.text));
                            }
                        });
                    });
                    ui.add_space(14.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if accent_button(ui, pal, "Execute").clicked() {
                            go = true;
                        }
                        if soft_button(ui, pal, "Cancel").clicked() {
                            keep = false;
                        }
                    });
                });
                if go {
                    keep = false;
                    if let Some(i) = self.ws_index(c.conn) {
                        let ws = &mut self.workspaces[i];
                        let statements = std::mem::take(&mut c.statements);
                        match c.action {
                            ConfirmAction::Apply => ws.apply(c.tab, statements),
                            ConfirmAction::Script => self.submit_query(c.conn, c.tab, statements),
                        }
                    }
                }
            }
            Dialog::DeleteConnection(id) => {
                let id = *id;
                let name =
                    self.saved.connections.iter().find(|c| c.id == id).map(|c| c.name.clone()).unwrap_or_default();
                let mut delete = false;
                modal(ctx, pal, "delete-conn", 420.0, |ui| {
                    ui.label(RichText::new("Delete connection?").size(16.0).strong().color(pal.text));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "\"{}\" will be removed from Tabula. The database itself is not touched.",
                            name
                        ))
                        .color(pal.dim),
                    );
                    ui.add_space(14.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Delete").color(Color32::WHITE))
                                    .fill(pal.red)
                                    .rounding(7.0),
                            )
                            .clicked()
                        {
                            delete = true;
                        }
                        if soft_button(ui, pal, "Cancel").clicked() {
                            keep = false;
                        }
                    });
                });
                if delete {
                    keep = false;
                    if !self.disconnect(id) {
                        return;
                    }
                    self.saved.connections.retain(|c| c.id != id);
                    self.persist();
                    self.status = format!("Deleted {}", name);
                    if !self.saved.protected() && !store::forget(id) {
                        self.status = format!(
                            "Deleted {}, but its password could not be removed from {}",
                            name,
                            store::credential_store_name()
                        );
                    }
                }
            }
            Dialog::DiscardTab { conn, tab } => {
                let (conn, tab) = (*conn, *tab);
                let query = self.ws_index(conn).and_then(|i| self.workspaces[i].tab(tab)).filter(|t| t.is_query());
                let mut save = false;
                let mut close = false;
                modal(ctx, pal, "discard", 420.0, |ui| {
                    if let Some(query) = query {
                        ui.label(RichText::new(format!("Save changes to {}?", query.title)).size(16.0).strong().color(pal.text));
                    } else {
                        ui.label(RichText::new("Discard pending changes?").size(16.0).strong().color(pal.text));
                        ui.add_space(6.0);
                        ui.label(RichText::new("This tab has edits that were not committed.").color(pal.dim));
                    }
                    ui.add_space(14.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if query.is_some() {
                            save = accent_button(ui, pal, "Save").clicked();
                        }
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Discard").color(Color32::WHITE))
                                    .fill(pal.red)
                                    .rounding(7.0),
                            )
                            .clicked()
                        {
                            close = true;
                        }
                        if soft_button(ui, pal, "Keep editing").clicked() {
                            keep = false;
                        }
                    });
                });
                if close || (save && self.save_sql(conn, tab, false)) {
                    keep = false;
                    if let Some(i) = self.ws_index(conn) {
                        let ws = &mut self.workspaces[i];
                        if let Some(ti) = ws.tabs.iter().position(|t| t.id == tab) {
                            ws.close_tab(ti);
                        }
                    }
                }
            }
            Dialog::Message(title, body) => {
                modal(ctx, pal, "message", 460.0, |ui| {
                    ui.label(RichText::new(title.as_str()).size(16.0).strong().color(pal.text));
                    ui.add_space(8.0);
                    ui.label(RichText::new(body.as_str()).color(pal.dim));
                    ui.add_space(14.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if accent_button(ui, pal, "OK").clicked() {
                            keep = false;
                        }
                    });
                });
            }
        }
        if keep && self.dialog.is_none() {
            self.dialog = Some(dialog);
        }
    }

    /// Returns false when the dialog should close.
    pub(crate) fn connection_dialog(&mut self, ctx: &egui::Context, pal: &Palette, d: &mut ConnDraft) -> bool {
        if let Some(rx) = &d.test {
            match rx.try_recv() {
                Ok(r) => {
                    d.test_result = Some(r);
                    d.test = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100))
                }
                Err(_) => d.test = None,
            }
        }
        let mut keep = true;
        let mut save: Option<bool> = None; // Some(connect afterwards?)
        let title = if d.editing.is_some() { "Edit connection" } else { "New connection" };
        let width = if d.picking { 628.0 } else { 540.0 };
        modal(ctx, pal, "conn-dialog", width, |ui| {
            if d.picking {
                keep &= driver_picker(ui, pal, d);
                return;
            }
            ui.horizontal(|ui| {
                icons::mark(ui, pal, d.cfg.driver, 34.0);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).font(theme::semibold(17.0)).color(pal.text));
                    ui.label(RichText::new(d.cfg.driver.label()).size(12.5).color(pal.dim));
                });
                if d.editing.is_none() {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if link_button(ui, pal, "Change type").clicked() {
                            d.picking = true;
                        }
                    });
                }
            });
            ui.add_space(16.0);
            if d.editing.is_none() {
                url_import(ui, pal, d, true);
                ui.add_space(16.0);
            }
            // The field area has one fixed height, so the dialog keeps its size whatever the engine
            // or the SSH switch adds: longer forms scroll inside it. It shrinks only in a short window.
            let chrome = if d.editing.is_none() { 330.0 } else { 230.0 };
            let room = (ui.ctx().screen_rect().height() - chrome).clamp(200.0, 420.0);
            egui::ScrollArea::vertical()
                .id_salt("conn-form-scroll")
                .min_scrolled_height(room)
                .max_height(room)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::Grid::new("conn-form").num_columns(2).spacing([16.0, 12.0]).min_col_width(92.0).show(
                        ui,
                        |ui| {
                            field_label(ui, pal, "Name");
                            ui.add(field(&mut d.cfg.name).hint_text("My database").desired_width(FORM_W));
                            ui.end_row();

                            field_label(ui, pal, "Tag");
                            ui.horizontal(|ui| {
                                for t in theme::TAGS {
                                    let on = d.cfg.tag == t;
                                    let c = tag_color(pal, t);
                                    let text = RichText::new(t).size(12.5).color(if on { pal.on_accent } else { c });
                                    let b = egui::Button::new(text)
                                        .fill(if on { c } else { c.gamma_multiply(0.12) })
                                        .stroke(Stroke::new(1.5_f32, if on { c } else { c.gamma_multiply(0.55) }))
                                        .rounding(8.0)
                                        .min_size(egui::vec2(0.0, 28.0));
                                    if ui.add(b).clicked() {
                                        d.cfg.tag = if on { String::new() } else { t.to_string() };
                                    }
                                }
                            });
                            ui.end_row();

                            for f in d.cfg.driver.fields() {
                                field_label(ui, pal, f.label);
                                conn_field(ui, pal, d, &f);
                                ui.end_row();
                            }
                            if d.cfg.driver.tunnels() {
                                ssh_rows(ui, pal, d);
                            }
                            field_label(ui, pal, "Safe mode");
                            hand(ui.checkbox(&mut d.cfg.safe_mode, "Ask before running statements that change data"));
                            ui.end_row();
                        },
                    );
                });

            ui.add_space(10.0);
            if let Some(e) = &d.error {
                ui.label(RichText::new(e).color(pal.red));
            }
            match &d.test_result {
                Some(Ok(v)) => {
                    ui.label(RichText::new(format!("✓ Connection OK — {}", v)).color(pal.green));
                }
                Some(Err(e)) => {
                    egui::Frame::none().fill(pal.red.gamma_multiply(0.12)).rounding(6.0).inner_margin(8.0).show(
                        ui,
                        |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(e).color(pal.red));
                        },
                    );
                }
                None => {}
            }
            let has_secret = !d.cfg.password.is_empty()
                || d.cfg.ssh.as_ref().is_some_and(|s| !s.password.is_empty())
                || d.cfg
                    .driver
                    .fields()
                    .iter()
                    .any(|f| f.secret && matches!(f.key, FieldKey::Param(k) if !d.cfg.param(k).is_empty()));
            if has_secret {
                let (text, color) = if self.saved.protected() {
                    ("Passwords and tokens are encrypted with your master password.".to_string(), pal.faint)
                } else if store::secrets_in_file() {
                    (
                        format!(
                            "{} could not be reached, so passwords are saved in connections.json without \
                             encryption. Set a master password in Settings to encrypt them.",
                            store::credential_store_name()
                        ),
                        pal.amber,
                    )
                } else {
                    (format!("Passwords and tokens are kept in {}.", store::credential_store_name()), pal.faint)
                };
                ui.add(egui::Label::new(RichText::new(text).small().color(color)).wrap());
            }
            if let Some(previous) = self.saved.connections.iter().find(|c| Some(c.id) == d.editing && c.history.is_some()) {
                if d.finish().is_ok_and(|cfg| !same_target(previous, &cfg)) {
                    ui.colored_label(pal.amber, "Saving these changes clears query history and pins and turns recording off.");
                }
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let testing = d.test.is_some();
                ui.add_enabled_ui(!testing, |ui| {
                    if soft_button(ui, pal, "Test").clicked() {
                        match d.finish() {
                            Ok(cfg) => {
                                d.error = None;
                                d.test_result = None;
                                let (tx, rx) = std::sync::mpsc::channel();
                                let ctx2 = ctx.clone();
                                std::thread::spawn(move || {
                                    let r = driver::Backend::connect(&cfg).map(|b| b.version.clone());
                                    let _ = tx.send(r);
                                    ctx2.request_repaint();
                                });
                                d.test = Some(rx);
                            }
                            Err(e) => d.error = Some(e),
                        }
                    }
                });
                if testing {
                    spinner(ui, pal, 16.0);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if accent_button(ui, pal, "Save & connect").clicked() {
                        save = Some(true);
                    }
                    if soft_button(ui, pal, "Save").clicked() {
                        save = Some(false);
                    }
                    if soft_button(ui, pal, "Cancel").clicked() {
                        keep = false;
                    }
                });
            });
        });
        if let Some(connect) = save {
            match d.finish() {
                Ok(mut cfg) => {
                    let id = cfg.id;
                    if let Some(i) = self.ws_index(id) {
                        if let Err(e) = update_connection(&mut self.workspaces[i], &cfg, ctx) {
                            d.error = Some(e);
                            return true;
                        }
                    }
                    if let Some(existing) = self.saved.connections.iter_mut().find(|c| c.id == id) {
                        if same_target(existing, &cfg) {
                            cfg.history = existing.history.take();
                        }
                        *existing = cfg;
                    } else {
                        self.saved.connections.push(cfg);
                    }
                    self.persist();
                    if connect {
                        self.connect(ctx, id);
                    }
                    keep = false;
                }
                Err(e) => d.error = Some(e),
            }
        }
        keep
    }

    fn finder_items(&self, query: &str) -> Vec<(FinderItem, String, String)> {
        const LIMIT: usize = 60;
        let q = query.trim().to_lowercase();
        let rank = |s: &str| {
            if q.is_empty() {
                return Some(0);
            }
            let name = s.to_lowercase();
            name.find(&q).map(|pos| match pos {
                0 if name == q => 0,
                0 => 1,
                _ => 2,
            })
        };
        // Reserve matching actions even if hundreds of table names match.
        let mut groups = [Vec::new(), Vec::new(), Vec::new()];
        for a in ["New connection", "Open SQLite file", "New SQL query", "Query history", "Settings"] {
            if matches!(a, "New SQL query" | "Query history") && self.ws().is_none() {
                continue;
            }
            if let Some(score) = rank(a) {
                groups[score].push((FinderItem::Action(a), a.to_string(), "action".into()));
            }
        }
        let mut room = LIMIT - groups.iter().map(Vec::len).sum::<usize>();
        // Bound allocations per rank, but keep looking for exact matches after the first page.
        let mut add = |name: &str, details: &dyn Fn() -> (FinderItem, String)| {
            if let Some(i) = rank(name).filter(|&i| groups[i].len() < LIMIT) {
                let (item, sub) = details();
                groups[i].push((item, name.to_string(), sub));
            }
        };
        if let Some(ws) = self.ws() {
            for (index, tab) in ws.tabs.iter().enumerate() {
                add(&tab.title, &|| {
                    let sub = tab.table().map_or_else(|| "open tab".into(), |(s, _, _)| format!("open tab · {}", s));
                    (FinderItem::Tab(index), sub)
                });
            }
        }
        for c in &self.saved.connections {
            add(&c.name, &|| (FinderItem::Connection(c.id), format!("connection · {}", c.driver.short())));
        }
        if let Some(ws) = self.ws() {
            for t in &ws.tables {
                add(&t.name, &|| {
                    let kind = if t.kind == RelKind::View { "view" } else { "table" };
                    (FinderItem::Table(t.clone()), format!("{} · {}", kind, t.schema))
                });
            }
        }
        groups
            .into_iter()
            .flatten()
            .filter(|(item, _, _)| {
                if matches!(item, FinderItem::Action(_)) {
                    return true;
                }
                if room == 0 {
                    return false;
                }
                room -= 1;
                true
            })
            .collect()
    }

    pub(crate) fn finder_ui(&mut self, ctx: &egui::Context, pal: &Palette) {
        let Some(mut f) = self.finder.take() else { return };
        let mut items = Vec::new();
        let (down, up, enter, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        let mut chosen = None;
        let mut close = esc;

        egui::Area::new(egui::Id::new("finder-backdrop")).order(egui::Order::Middle).fixed_pos(egui::Pos2::ZERO).show(
            ctx,
            |ui| {
                let rect = ctx.screen_rect();
                let r = ui.allocate_rect(rect, egui::Sense::click());
                ui.painter().rect_filled(
                    rect,
                    window_rounding(ctx),
                    Color32::from_black_alpha(if pal.dark { 140 } else { 70 }),
                );
                if r.clicked() {
                    close = true;
                }
            },
        );
        egui::Area::new(egui::Id::new("finder"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_TOP, [0.0, 90.0])
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(pal.elevated)
                    .rounding(12.0)
                    .stroke(Stroke::new(1.0_f32, pal.border_hi))
                    .shadow(egui::epaint::Shadow {
                        offset: egui::vec2(0.0, 12.0),
                        blur: 32.0,
                        spread: 0.0,
                        color: Color32::from_black_alpha(90),
                    })
                    .inner_margin(10.0)
                    .show(ui, |ui| {
                        ui.set_width(560.0);
                        let r = ui.add(
                            field(&mut f.query)
                                .hint_text("Find a tab, table, connection or action…")
                                .desired_width(f32::INFINITY)
                                .font(egui::FontId::proportional(15.0))
                                .margin(egui::vec2(10.0, 8.0)),
                        );
                        if f.focus {
                            r.request_focus();
                            f.focus = false;
                        }
                        if r.changed() {
                            f.sel = 0;
                        }
                        items = self.finder_items(&f.query);
                        f.sel = f.sel.min(items.len().saturating_sub(1));
                        if down && f.sel + 1 < items.len() {
                            f.sel += 1;
                        }
                        if up && f.sel > 0 {
                            f.sel -= 1;
                        }
                        if enter && !items.is_empty() {
                            chosen = Some(f.sel);
                        }
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                            if items.is_empty() {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("No matches").color(pal.dim));
                                    if soft_button(ui, pal, "Clear search").clicked() {
                                        f.query.clear();
                                        f.sel = 0;
                                        f.focus = true;
                                    }
                                });
                            }
                            for (i, (_, name, sub)) in items.iter().enumerate() {
                                let (rect, resp) = ui
                                    .allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::click());
                                let resp = hand(resp);
                                if i == f.sel || resp.hovered() {
                                    ui.painter().rect_filled(
                                        rect,
                                        7.0,
                                        if i == f.sel { pal.selection } else { pal.hover },
                                    );
                                }
                                if i == f.sel && (down || up || r.changed()) {
                                    ui.scroll_to_rect(rect, None);
                                }
                                ui.painter().text(
                                    egui::pos2(rect.left() + 12.0, rect.center().y),
                                    Align2::LEFT_CENTER,
                                    name,
                                    egui::FontId::proportional(13.5),
                                    pal.text,
                                );
                                ui.painter().text(
                                    egui::pos2(rect.right() - 12.0, rect.center().y),
                                    Align2::RIGHT_CENTER,
                                    sub,
                                    egui::FontId::proportional(11.5),
                                    pal.faint,
                                );
                                if resp.clicked() {
                                    chosen = Some(i);
                                }
                            }
                        });
                    });
            });

        if let Some(i) = chosen {
            close = true;
            if let Some((item, _, _)) = items.into_iter().nth(i) {
                match item {
                    FinderItem::Tab(index) => {
                        if let Some(ws) = self.ws_mut() {
                            ws.active = index;
                        }
                    }
                    FinderItem::Table(t) => {
                        if let Some(ws) = self.ws_mut() {
                            ws.open_table(&t, View::Data);
                        }
                    }
                    FinderItem::Connection(id) => self.connect(ctx, id),
                    FinderItem::Action(a) => match a {
                        "New connection" => {
                            self.dialog = Some(Dialog::Connection(ConnDraft::new(self.saved.next_id())))
                        }
                        "Open SQLite file" => self.open_file(ctx),
                        "Query history" => self.dialog = Some(Dialog::History(Default::default())),
                        "New SQL query" => {
                            if let Some(ws) = self.ws_mut() {
                                ws.new_query("");
                            }
                        }
                        "Settings" => self.dialog = Some(Dialog::Settings(SettingsUi::default())),
                        _ => {}
                    },
                }
            }
        }
        if !close {
            self.finder = Some(f);
        }
    }
}
