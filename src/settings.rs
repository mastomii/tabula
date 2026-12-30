// The settings window (sections down the left) and everything around the master password:
// setting, changing and removing it, the recovery key, locking, and the lock screen shown until
// one of them is entered. Deriving a key takes a few hundred milliseconds on purpose, so it runs
// on a thread while the interface shows a spinner.

use std::sync::mpsc::{channel, Receiver, TryRecvError};

use zeroize::{Zeroize, Zeroizing};

use super::*;
use crate::lock::{self, Vault};
use crate::store::{Lock, AUTO_LOCK};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Section {
    #[default]
    Appearance,
    Data,
    Security,
    Storage,
    Updates,
}

impl Section {
    const ALL: [Section; 5] = [Section::Appearance, Section::Data, Section::Security, Section::Storage, Section::Updates];

    fn label(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Data => "Data",
            Section::Security => "Security",
            Section::Storage => "Storage",
            Section::Updates => "Updates",
        }
    }

    /// For `--dialog settings:<name>` in screenshot runs.
    pub(crate) fn named(name: &str) -> Section {
        Section::ALL.into_iter().find(|s| s.label().eq_ignore_ascii_case(name)).unwrap_or_default()
    }
}

#[derive(Default)]
pub(crate) struct SettingsUi {
    pub(crate) section: Section,
    form: Option<PwForm>,
    /// A recovery key that was just made, shown until the user confirms it is saved.
    reveal: Option<Reveal>,
    /// What the last change did, shown under the Security heading.
    notice: Option<String>,
}

impl SettingsUi {
    pub(crate) fn at(section: Section) -> SettingsUi {
        SettingsUi { section, ..Default::default() }
    }

    /// A recovery key is on screen: the window must not close by accident.
    pub(crate) fn revealing(&self) -> bool {
        self.reveal.is_some()
    }
}

/// A recovery key on screen, shown once.
pub(crate) struct Reveal {
    code: Zeroizing<String>,
    saved: bool,
    copied: bool,
}

impl Reveal {
    pub(crate) fn new(code: Zeroizing<String>) -> Reveal {
        Reveal { code, saved: false, copied: false }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PwMode {
    Set,
    Change,
    NewRecovery,
    Remove,
}

struct PwForm {
    mode: PwMode,
    current: String,
    new: String,
    confirm: String,
    error: Option<String>,
    job: Option<Receiver<Result<Outcome, String>>>,
    focus: bool,
}

impl PwForm {
    fn new(mode: PwMode) -> PwForm {
        PwForm {
            mode,
            current: String::new(),
            new: String::new(),
            confirm: String::new(),
            error: None,
            job: None,
            focus: true,
        }
    }

    fn needs_current(&self) -> bool {
        self.mode != PwMode::Set
    }

    fn needs_new(&self) -> bool {
        matches!(self.mode, PwMode::Set | PwMode::Change)
    }
}

impl Drop for PwForm {
    fn drop(&mut self) {
        self.current.zeroize();
        self.new.zeroize();
        self.confirm.zeroize();
    }
}

/// What the worker thread produced: a vault to save (with a recovery key to show, if a new one
/// was made), or a checked password for turning the master password off.
enum Outcome {
    Save(Vault, Option<Zeroizing<String>>),
    Remove,
}

pub(crate) fn spawn<T: Send + 'static>(ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(work());
        ctx.request_repaint();
    });
    rx
}

fn poll<T>(job: &mut Option<Receiver<Result<T, String>>>) -> Option<Result<T, String>> {
    let result = match job.as_ref()?.try_recv() {
        Ok(r) => r,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => Err("The key could not be derived".into()),
    };
    *job = None;
    Some(result)
}

#[derive(Default)]
enum Stage {
    #[default]
    Password,
    /// "Forgot your password?": recovery key or start over.
    Forgot,
    Recovery,
    /// Opened with the recovery key; a new master password is needed before going on.
    NewPassword(Vault),
}

enum LockDone {
    Unlocked(Vault),
    Recovered(Vault),
    Reset(Vault, Zeroizing<String>),
}

/// The lock screen's state.
#[derive(Default)]
pub(crate) struct LockUi {
    stage: Stage,
    password: String,
    confirm: String,
    code: String,
    error: Option<String>,
    job: Option<Receiver<Result<LockDone, String>>>,
    focused: bool,
}

impl LockUi {
    fn go(&mut self, stage: Stage) {
        self.stage = stage;
        self.error = None;
        self.focused = false;
        self.password.zeroize();
        self.confirm.zeroize();
        self.code.zeroize();
    }
}

impl Drop for LockUi {
    fn drop(&mut self) {
        self.password.zeroize();
        self.confirm.zeroize();
        self.code.zeroize();
    }
}

fn auto_lock_label(m: u32) -> String {
    match m {
        0 => "Never".into(),
        m => format!("After {} minutes idle", m),
    }
}

fn hint(ui: &mut egui::Ui, color: Color32, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(color)).wrap());
}

fn password_field<'a>(text: &'a mut String, placeholder: &str) -> egui::TextEdit<'a> {
    field(text).password(true).hint_text(placeholder.to_string()).desired_width(f32::INFINITY)
}

/// Check a new password and its repetition; the error to show, if any.
fn new_password_problem(new: &str, confirm: &str) -> Option<String> {
    if new.chars().count() < lock::MIN_LEN {
        Some(format!("Use at least {} characters", lock::MIN_LEN))
    } else if new != confirm {
        Some("The two new passwords do not match".into())
    } else {
        None
    }
}

/// A row whose buttons sit at the right. A right-to-left layout alone would take all the height
/// it is offered, so it goes inside a row.
fn buttons_right<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.horizontal(|ui| ui.with_layout(Layout::right_to_left(Align::Center), add).inner).inner
}

/// The recovery key panel: the key, Copy, and "I saved it" before Done. True once done.
fn recovery_panel(ui: &mut egui::Ui, pal: &Palette, r: &mut Reveal) -> bool {
    let mut done = false;
    egui::Frame::none()
        .fill(pal.window)
        .rounding(10.0)
        .stroke(Stroke::new(1.0_f32, pal.accent.gamma_multiply(0.6)))
        .inner_margin(14.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Save your recovery key").strong().color(pal.text));
            ui.add_space(4.0);
            hint(
                ui,
                pal.dim,
                "If you forget your master password, this key is the only way to open your saved connections. \
                 Keep it somewhere safe, such as a password manager. Tabula shows it only now; any earlier \
                 recovery key no longer works.",
            );
            ui.add_space(10.0);
            egui::Frame::none()
                .fill(pal.elevated)
                .rounding(8.0)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .inner_margin(egui::Margin::symmetric(12.0, 10.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        ui.add(
                            egui::Label::new(RichText::new(r.code.as_str()).monospace().size(15.0).color(pal.text))
                                .selectable(true),
                        );
                    });
                });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if soft_button(ui, pal, if r.copied { "Copied" } else { "Copy" }).clicked() {
                    ui.ctx().copy_text(r.code.to_string());
                    r.copied = true;
                }
                ui.add_space(6.0);
                hand(ui.checkbox(&mut r.saved, "I have saved my recovery key"));
            });
            ui.add_space(10.0);
            buttons_right(ui, |ui| {
                ui.add_enabled_ui(r.saved, |ui| {
                    if accent_button(ui, pal, "Done").clicked() {
                        done = true;
                    }
                });
            });
        });
    done
}

/// What the security section asks for once drawing is done.
enum SecurityAction {
    Lock,
}

impl App {
    pub(crate) fn settings_dialog(&mut self, ctx: &egui::Context, pal: &Palette, st: &mut SettingsUi) -> bool {
        self.finish_password_job(st);
        let mut keep = true;
        let mut action = None;
        let before_update = self.saved.settings.auto_update;
        let before_page = self.saved.settings.page_size;
        let protected = self.saved.protected();
        let saved = &mut self.saved;
        modal(ctx, pal, "settings", 640.0, |ui| {
            ui.label(RichText::new("Settings").size(17.0).strong().color(pal.text));
            ui.add_space(14.0);
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(150.0);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for s in Section::ALL {
                        if nav_item(ui, pal, s.label(), st.section == s).clicked() {
                            st.section = s;
                        }
                    }
                });
                ui.add_space(10.0);
                let (line, _) = ui.allocate_exact_size(egui::vec2(1.0, 360.0), egui::Sense::hover());
                ui.painter().rect_filled(line, 0.0, pal.border);
                ui.add_space(18.0);
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(360.0);
                    ui.multiply_opacity(motion::appear(
                        ui.ctx(),
                        egui::Id::new("settings-section"),
                        st.section as u64,
                        motion::MEDIUM,
                    ));
                    match st.section {
                        Section::Appearance => appearance(ui, pal, &mut saved.settings),
                        Section::Data => data(ui, pal, &mut saved.settings),
                        Section::Security => action = security(ui, pal, saved, st),
                        Section::Storage => storage(ui, pal, protected),
                        Section::Updates => self.updates.settings(ui, pal, &mut saved.settings.auto_update),
                    }
                });
            });
            ui.add_space(14.0);
            buttons_right(ui, |ui| {
                // While a recovery key is on screen, Done is inside its panel.
                ui.add_enabled_ui(st.reveal.is_none(), |ui| {
                    if accent_button(ui, pal, "Done").clicked() {
                        keep = false;
                    }
                });
            });
        });
        self.saved.settings.clamp();
        if self.saved.settings.page_size != before_page {
            for ws in &mut self.workspaces {
                ws.page_size = self.saved.settings.page_size;
            }
        }
        if let Some(SecurityAction::Lock) = action {
            self.lock_requested = true;
            keep = false;
        }
        if !keep || before_update != self.saved.settings.auto_update {
            self.persist();
        }
        keep
    }

    /// The recovery key on its own, after the master password was reset with the old key.
    pub(crate) fn recovery_dialog(&mut self, ctx: &egui::Context, pal: &Palette, r: &mut Reveal) -> bool {
        let mut done = false;
        modal(ctx, pal, "recovery-key", 460.0, |ui| {
            ui.label(RichText::new("New master password set").size(17.0).strong().color(pal.text));
            ui.add_space(12.0);
            done = recovery_panel(ui, pal, r);
        });
        !done
    }

    /// Apply a finished set / change / new recovery key / remove.
    fn finish_password_job(&mut self, st: &mut SettingsUi) {
        let Some(form) = st.form.as_mut() else { return };
        let Some(result) = poll(&mut form.job) else { return };
        let mode = form.mode;
        let outcome = result.and_then(|o| match o {
            Outcome::Save(vault, code) => store::set_master(&mut self.saved, vault).map(|()| code),
            Outcome::Remove => store::remove_master(&mut self.saved).map(|()| None),
        });
        match outcome {
            Ok(code) => {
                let store_name = store::credential_store_name();
                st.notice = Some(match mode {
                    PwMode::Set => format!(
                        "Master password set. Your connections are encrypted in connections.json and no longer \
                         kept in {}.",
                        store_name
                    ),
                    PwMode::Change => "Master password changed. Your recovery key still works.".into(),
                    PwMode::NewRecovery => "New recovery key made. The previous one no longer works.".into(),
                    PwMode::Remove if store::secrets_in_file() => format!(
                        "Master password removed. {} could not be reached, so passwords are now in \
                         connections.json without encryption.",
                        store_name
                    ),
                    PwMode::Remove => format!(
                        "Master password removed, and with it the recovery key. Passwords and tokens are back \
                         in {}.",
                        store_name
                    ),
                });
                st.reveal = code.map(Reveal::new);
                st.form = None;
                self.status = match mode {
                    PwMode::Set => "Master password set".into(),
                    PwMode::Change => "Master password changed".into(),
                    PwMode::NewRecovery => "New recovery key made".into(),
                    PwMode::Remove => "Master password removed".into(),
                };
            }
            Err(e) => {
                form.error = Some(e);
                form.current.zeroize();
                form.focus = true;
            }
        }
    }

    /// Seal the connections, close everything that used them, and show the lock screen.
    pub(crate) fn lock_now(&mut self, ctx: &egui::Context) {
        let Some(vault) = store::master(&self.saved) else { return };
        let work = self.seal_drafts(vault).transpose();
        match store::lock_now(&mut self.saved) {
            Ok(()) => {
                // Drop editor undo stacks and syntax highlighting caches with the sessions.
                ctx.memory_mut(|m| {
                    m.data.clear();
                    m.caches = Default::default();
                    m.close_popup();
                });
                if work.is_some() {
                    self.sealed_work = work;
                }
                if let Some(job) = self.export_job.take() {
                    job.cancel();
                }
                self.workspaces.clear();
                self.current = None;
                self.dialog = None;
                self.finder = None;
                self.lock_ui = LockUi::default();
                self.status = "Locked".into();
                ctx.request_repaint();
            }
            Err(e) => self.status = format!("Could not lock: {}", e),
        }
    }

    /// Lock after the chosen idle time. Any input counts as activity.
    pub(crate) fn auto_lock(&mut self, ctx: &egui::Context) {
        if !matches!(self.saved.lock, Lock::Unlocked(_)) || self.saved.settings.auto_lock == 0 {
            return;
        }
        // Never while a new recovery key is on screen and not yet saved.
        if matches!(&self.dialog, Some(Dialog::RecoveryKey(_)))
            || matches!(&self.dialog, Some(Dialog::Settings(st)) if st.revealing())
        {
            self.last_active = ctx.input(|i| i.time);
            return;
        }
        let (now, active) = ctx.input(|i| (i.time, !i.events.is_empty() || i.pointer.is_moving()));
        if active || self.last_active > now {
            self.last_active = now;
        }
        let limit = f64::from(self.saved.settings.auto_lock) * 60.0;
        let idle = now - self.last_active;
        if idle >= limit {
            self.lock_now(ctx);
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(limit - idle + 0.5));
        }
    }

    /// Apply a finished unlock, recovery or reset.
    fn finish_lock_job(&mut self, ctx: &egui::Context) {
        let Some(result) = poll(&mut self.lock_ui.job) else { return };
        let outcome = result.and_then(|done| match done {
            LockDone::Unlocked(vault) => store::unlock(&mut self.saved, vault).map(|()| None),
            LockDone::Recovered(vault) => {
                // Make sure the key really opens the data before asking for a new password.
                if let Lock::Locked(sealed) = &self.saved.lock {
                    vault.open(sealed)?;
                }
                self.lock_ui.go(Stage::NewPassword(vault));
                Ok(None)
            }
            LockDone::Reset(vault, code) => {
                store::unlock(&mut self.saved, vault)?;
                store::save(&self.saved)?;
                Ok(Some(code))
            }
        });
        match outcome {
            Ok(code) if !self.saved.locked() => {
                self.lock_ui = LockUi::default();
                self.last_active = ctx.input(|i| i.time);
                self.status = "Unlocked".into();
                if let Some(code) = code {
                    self.status = "New master password set".into();
                    self.dialog = Some(Dialog::RecoveryKey(Reveal::new(code)));
                }
            }
            Ok(_) => {}
            Err(e) => {
                self.lock_ui.error = Some(e);
                self.lock_ui.password.zeroize();
                self.lock_ui.confirm.zeroize();
                self.lock_ui.code.zeroize();
                self.lock_ui.focused = false;
            }
        }
    }

    pub(crate) fn lock_screen(&mut self, ctx: &egui::Context, pal: &Palette) {
        self.finish_lock_job(ctx);
        if !self.saved.locked() {
            return;
        }

        egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
            let full = ui.max_rect();
            title_drag(ui, egui::Rect::from_min_size(full.min, egui::vec2(full.width(), 44.0)), "drag-lock");
            let bar = egui::Rect::from_min_size(
                egui::pos2(full.right() - 130.0, full.top() + 8.0),
                egui::vec2(122.0, 28.0),
            );
            ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(Layout::right_to_left(Align::Center)))
                .scope(|ui| window_buttons(ui, pal));
        });

        let busy = self.lock_ui.job.is_some();
        let mut submit = false;
        let mut start_over = false;
        let t = motion::ease_out(motion::since_shown(ctx, egui::Id::new("lock-screen")) / motion::SLOW);
        let st = &mut self.lock_ui;
        egui::Area::new(egui::Id::new("lock-card"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_CENTER, [0.0, (1.0 - t) * 14.0 - 20.0])
            .show(ctx, |ui| {
                ui.set_opacity(t);
                egui::Frame::none()
                    .fill(pal.elevated)
                    .rounding(14.0)
                    .stroke(Stroke::new(1.0_f32, pal.border_hi))
                    .inner_margin(26.0)
                    .show(ui, |ui| {
                        ui.set_width(360.0);
                        let (title, blurb) = match st.stage {
                            Stage::Password => {
                                ("Tabula is locked", "Enter your master password to open your saved connections.")
                            }
                            Stage::Forgot => (
                                "Forgot your password?",
                                "Use the recovery key you saved when you set the master password. Without it the \
                                 saved connections cannot be decrypted, by anyone.",
                            ),
                            Stage::Recovery => {
                                ("Use your recovery key", "Type or paste it; dashes, spaces and case do not matter.")
                            }
                            Stage::NewPassword(_) => (
                                "Set a new master password",
                                "Your recovery key worked. Choose a new master password; you will get a new \
                                 recovery key too, and the one you just used stops working.",
                            ),
                        };
                        ui.vertical_centered(|ui| {
                            logo(ui, pal, 40.0);
                            ui.add_space(10.0);
                            ui.label(RichText::new(title).font(theme::brand(20.0)).color(pal.text));
                            ui.add_space(6.0);
                            hint(ui, pal.dim, blurb);
                        });
                        ui.add_space(14.0);

                        let enter = |r: &egui::Response, ui: &egui::Ui| {
                            r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        };
                        let mut first: Option<egui::Response> = None;
                        match &st.stage {
                            Stage::Password => {
                                let r = ui.add_enabled(!busy, password_field(&mut st.password, "Master password"));
                                submit |= enter(&r, ui);
                                first = Some(r);
                            }
                            Stage::Recovery => {
                                let r = ui.add_enabled(
                                    !busy,
                                    field(&mut st.code)
                                        .font(egui::TextStyle::Monospace)
                                        .hint_text("XXXX-XXXX-XXXX-…")
                                        .desired_width(f32::INFINITY),
                                );
                                submit |= enter(&r, ui);
                                first = Some(r);
                            }
                            Stage::NewPassword(_) => {
                                let r = ui.add_enabled(!busy, password_field(&mut st.password, "New password"));
                                submit |= enter(&r, ui);
                                first = Some(r);
                                ui.add_space(6.0);
                                let r =
                                    ui.add_enabled(!busy, password_field(&mut st.confirm, "Repeat the new password"));
                                submit |= enter(&r, ui);
                            }
                            Stage::Forgot => {}
                        }
                        if let (false, Some(r)) = (st.focused || busy, &first) {
                            r.request_focus();
                            st.focused = true;
                        }
                        if let Some(e) = &st.error {
                            ui.add_space(6.0);
                            hint(ui, pal.red, e);
                        }
                        ui.add_space(14.0);

                        if busy {
                            buttons_right(ui, |ui| {
                                ui.label(RichText::new("Working…").color(pal.dim));
                                spinner(ui, pal, 18.0);
                            });
                            return;
                        }
                        let mut next = None;
                        match st.stage {
                            Stage::Password => {
                                ui.horizontal(|ui| {
                                    if link_button(ui, pal, "Forgot password?").clicked() {
                                        next = Some(Stage::Forgot);
                                    }
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        submit |= accent_button(ui, pal, "Unlock").clicked();
                                    });
                                });
                            }
                            Stage::Forgot => {
                                buttons_right(ui, |ui| {
                                    if accent_button(ui, pal, "Use recovery key").clicked() {
                                        next = Some(Stage::Recovery);
                                    }
                                    if soft_button(ui, pal, "Back").clicked() {
                                        next = Some(Stage::Password);
                                    }
                                });
                                ui.add_space(16.0);
                                ui.separator();
                                ui.add_space(8.0);
                                hint(
                                    ui,
                                    pal.dim,
                                    "No recovery key either? Start over with no saved connections; your settings stay, \
                                     and the encrypted file is kept aside in case you find the password later.",
                                );
                                ui.add_space(10.0);
                                buttons_right(ui, |ui| {
                                    start_over = danger_button(ui, pal, "Delete connections and start over").clicked();
                                });
                            }
                            Stage::Recovery => {
                                buttons_right(ui, |ui| {
                                    submit |= accent_button(ui, pal, "Continue").clicked();
                                    if soft_button(ui, pal, "Back").clicked() {
                                        next = Some(Stage::Forgot);
                                    }
                                });
                            }
                            Stage::NewPassword(_) => {
                                buttons_right(ui, |ui| {
                                    submit |= accent_button(ui, pal, "Set password").clicked();
                                });
                            }
                        }
                        if let Some(stage) = next {
                            st.go(stage);
                        }
                    });
            });
        if busy {
            ctx.request_repaint();
        }
        if submit && !busy {
            self.start_lock_job(ctx);
        }
        if start_over {
            match store::reset(&mut self.saved) {
                Ok(()) => {
                    self.sealed_work = None;
                    self.lock_ui = LockUi::default();
                    self.status = format!(
                        "Started over. The encrypted connections were kept as {}",
                        store::LOCKED_BACKUP
                    );
                }
                Err(e) => self.lock_ui.error = Some(format!("Could not start over: {}", e)),
            }
        }
    }

    fn start_lock_job(&mut self, ctx: &egui::Context) {
        let Lock::Locked(sealed) = &self.saved.lock else { return };
        let sealed = sealed.clone();
        let st = &mut self.lock_ui;
        let job: Box<dyn FnOnce() -> Result<LockDone, String> + Send> = match &st.stage {
            Stage::Password if !st.password.is_empty() => {
                let pw = Zeroizing::new(std::mem::take(&mut st.password));
                Box::new(move || lock::open_with_password(&sealed, &pw).map(LockDone::Unlocked))
            }
            Stage::Recovery if !st.code.trim().is_empty() => {
                let code = Zeroizing::new(std::mem::take(&mut st.code));
                Box::new(move || lock::open_with_recovery(&sealed, &code).map(LockDone::Recovered))
            }
            Stage::NewPassword(vault) => {
                if let Some(problem) = new_password_problem(&st.password, &st.confirm) {
                    st.error = Some(problem);
                    return;
                }
                let vault = vault.clone();
                let pw = Zeroizing::new(std::mem::take(&mut st.password));
                st.confirm.zeroize();
                Box::new(move || {
                    let (vault, code) = vault.with_password(&pw)?.with_new_recovery()?;
                    Ok(LockDone::Reset(vault, code))
                })
            }
            _ => return,
        };
        st.error = None;
        st.job = Some(spawn(ctx, job));
    }
}

fn appearance(ui: &mut egui::Ui, pal: &Palette, s: &mut store::Settings) {
    section(ui, pal, "Appearance");
    ui.add_space(4.0);
    egui::Grid::new("settings-appearance").num_columns(2).spacing([18.0, 12.0]).show(ui, |ui| {
        field_label(ui, pal, "Theme");
        if let Some(i) = segmented(ui, pal, &["Dark", "Light"], if s.dark { 0 } else { 1 }) {
            s.dark = i == 0;
        }
        ui.end_row();
        field_label(ui, pal, "Interface text");
        size_slider(ui, pal, &mut s.ui_font, 11.0..=18.0);
        ui.end_row();
        field_label(ui, pal, "Data grid text");
        size_slider(ui, pal, &mut s.data_font, theme::DATA_MIN_FONT_SIZE..=theme::DATA_MAX_FONT_SIZE);
        ui.end_row();
        field_label(ui, pal, "SQL editor text");
        size_slider(ui, pal, &mut s.editor_font, theme::EDITOR_MIN_FONT_SIZE..=theme::EDITOR_MAX_FONT_SIZE);
        ui.end_row();
    });
}

fn data(ui: &mut egui::Ui, pal: &Palette, s: &mut store::Settings) {
    section(ui, pal, "Data");
    ui.add_space(4.0);
    egui::Grid::new("settings-data").num_columns(2).spacing([18.0, 12.0]).show(ui, |ui| {
        field_label(ui, pal, "Row density");
        if let Some(index) = segmented(ui, pal, &["Comfortable", "Compact"], usize::from(s.compact_rows)) {
            s.compact_rows = index == 1;
        }
        ui.end_row();
        field_label(ui, pal, "Rows per page");
        hand(
            egui::ComboBox::from_id_salt("page-size")
                .selected_text(s.page_size.to_string())
                .show_ui(ui, |ui| {
                    for p in PAGE_SIZES {
                        hand(ui.selectable_value(&mut s.page_size, p, p.to_string()));
                    }
                })
                .response,
        );
        ui.end_row();
        field_label(ui, pal, "Sidebar");
        hand(ui.checkbox(&mut s.show_views, "Show views in the table list"));
        ui.end_row();
    });
}

fn storage(ui: &mut egui::Ui, pal: &Palette, protected: bool) {
    section(ui, pal, "Storage");
    ui.add_space(4.0);
    field_label(ui, pal, "Settings and connections");
    ui.add(
        egui::Label::new(
            RichText::new(store::data_dir().join("connections.json").display().to_string()).monospace().color(pal.text),
        )
        .wrap(),
    );
    ui.add_space(14.0);
    field_label(ui, pal, "Passwords and tokens");
    let store_name = store::credential_store_name();
    if protected {
        hint(ui, pal.text, "Encrypted inside connections.json with your master password (Argon2id and AES-256-GCM).");
    } else if store::secrets_in_file() {
        hint(
            ui,
            pal.amber,
            &format!(
                "{} could not be reached, so some passwords are in connections.json without encryption. Set \
                 a master password under Security to encrypt them.",
                store_name
            ),
        );
    } else {
        let mut text = store_name.to_string();
        if let Some(first) = text.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        hint(ui, pal.text, &format!("{}, one entry per connection.", text));
    }
}

fn security(ui: &mut egui::Ui, pal: &Palette, saved: &mut Saved, st: &mut SettingsUi) -> Option<SecurityAction> {
    let mut action = None;
    let on = saved.protected();
    ui.horizontal(|ui| {
        section(ui, pal, "Master password");
        let (text, color) = if on { ("On", pal.green) } else { ("Off", pal.faint) };
        ui.label(RichText::new(text).size(12.0).strong().color(color));
    });
    hint(
        ui,
        pal.dim,
        if on {
            "Every saved connection (names, hosts, users, passwords and tokens) is encrypted with your master \
             password. Tabula asks for it when it starts and after it locks. Your recovery key opens it too."
        } else {
            "Encrypt every saved connection (names, hosts, users, passwords and tokens) with a password only you \
             know. If someone copies your files, they cannot read them. You also get a recovery key, in case \
             you forget the password."
        },
    );
    ui.add_space(12.0);

    if let Some(r) = st.reveal.as_mut() {
        if recovery_panel(ui, pal, r) {
            st.reveal = None;
        }
    } else if let Some(form) = st.form.as_mut() {
        match password_form(ui, pal, form) {
            FormEvent::Cancel => st.form = None,
            FormEvent::Submit => start_job(ui.ctx(), form, store::master(saved).cloned()),
            FormEvent::None => {}
        }
    } else {
        if let Some(n) = &st.notice {
            hint(ui, pal.green, n);
            ui.add_space(10.0);
        }
        let mut open = None;
        ui.horizontal_wrapped(|ui| {
            if !on {
                if accent_button(ui, pal, "Set master password…").clicked() {
                    open = Some(PwMode::Set);
                }
            } else {
                if soft_button(ui, pal, "Change password…").clicked() {
                    open = Some(PwMode::Change);
                }
                if soft_button(ui, pal, "New recovery key…").clicked() {
                    open = Some(PwMode::NewRecovery);
                }
                if soft_button(ui, pal, "Remove…").clicked() {
                    open = Some(PwMode::Remove);
                }
                if soft_button(ui, pal, "Lock now").clicked() {
                    action = Some(SecurityAction::Lock);
                }
            }
        });
        if let Some(mode) = open {
            st.form = Some(PwForm::new(mode));
            st.notice = None;
        }
    }

    ui.add_space(18.0);
    egui::Grid::new("settings-security").num_columns(2).spacing([18.0, 12.0]).show(ui, |ui| {
        field_label(ui, pal, "Lock automatically");
        ui.add_enabled_ui(on, |ui| {
            let s = &mut saved.settings;
            hand(
                egui::ComboBox::from_id_salt("auto-lock")
                    .selected_text(auto_lock_label(s.auto_lock))
                    .show_ui(ui, |ui| {
                        for m in AUTO_LOCK {
                            hand(ui.selectable_value(&mut s.auto_lock, m, auto_lock_label(m)));
                        }
                    })
                    .response,
            );
        });
        ui.end_row();
    });
    hint(
        ui,
        pal.faint,
        if on {
            "Locking closes every open connection; edits that were not committed are lost."
        } else {
            "Available once a master password is set."
        },
    );
    action
}

enum FormEvent {
    None,
    Submit,
    Cancel,
}

fn password_form(ui: &mut egui::Ui, pal: &Palette, form: &mut PwForm) -> FormEvent {
    let busy = form.job.is_some();
    let mut submit = false;
    let mut cancel = false;
    egui::Frame::none()
        .fill(pal.window)
        .rounding(10.0)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .inner_margin(14.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let title = match form.mode {
                PwMode::Set => "Set a master password",
                PwMode::Change => "Change the master password",
                PwMode::NewRecovery => "Make a new recovery key",
                PwMode::Remove => "Remove the master password",
            };
            ui.label(RichText::new(title).strong().color(pal.text));
            ui.add_space(8.0);
            let mut first = None;
            ui.add_enabled_ui(!busy, |ui| {
                let enter =
                    |r: &egui::Response, ui: &egui::Ui| r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if form.needs_current() {
                    let r = ui.add(password_field(&mut form.current, "Current password"));
                    submit |= enter(&r, ui);
                    first.get_or_insert(r);
                    ui.add_space(6.0);
                }
                if form.needs_new() {
                    let r = ui.add(password_field(&mut form.new, "New password"));
                    submit |= enter(&r, ui);
                    first.get_or_insert(r);
                    ui.add_space(6.0);
                    let r = ui.add(password_field(&mut form.confirm, "Repeat the new password"));
                    submit |= enter(&r, ui);
                }
            });
            if form.focus {
                if let Some(r) = first {
                    r.request_focus();
                }
                form.focus = false;
            }
            ui.add_space(8.0);
            match (&form.error, form.mode) {
                (Some(e), _) => hint(ui, pal.red, e),
                (None, PwMode::Remove) => hint(
                    ui,
                    pal.dim,
                    &format!(
                        "Passwords and tokens go back to {}; the rest of each connection is saved unencrypted. \
                         The recovery key stops working.",
                        store::credential_store_name()
                    ),
                ),
                (None, PwMode::NewRecovery) => hint(
                    ui,
                    pal.dim,
                    "The current recovery key stops working as soon as the new one is made. Your password stays \
                     the same.",
                ),
                (None, PwMode::Change) => {
                    hint(ui, pal.dim, "Your recovery key keeps working with the new password.")
                }
                (None, PwMode::Set) => hint(
                    ui,
                    pal.dim,
                    &format!(
                        "At least {} characters. Next you get a recovery key: keep it safe, it is the only way \
                         back in if you forget the password.",
                        lock::MIN_LEN
                    ),
                ),
            }
            ui.add_space(12.0);
            buttons_right(ui, |ui| {
                if busy {
                    ui.label(RichText::new("Deriving key…").color(pal.dim));
                    spinner(ui, pal, 18.0);
                    ui.ctx().request_repaint();
                    return;
                }
                let go = match form.mode {
                    PwMode::Set => accent_button(ui, pal, "Set password"),
                    PwMode::Change => accent_button(ui, pal, "Change password"),
                    PwMode::NewRecovery => accent_button(ui, pal, "Make new key"),
                    PwMode::Remove => danger_button(ui, pal, "Remove password"),
                };
                submit |= go.clicked();
                cancel = soft_button(ui, pal, "Cancel").clicked();
            });
        });
    if cancel {
        FormEvent::Cancel
    } else if submit && !busy {
        FormEvent::Submit
    } else {
        FormEvent::None
    }
}

/// Check what was typed and start the slow part on a thread. `current` is the open vault, for
/// checking the current password and rewrapping its key.
fn start_job(ctx: &egui::Context, form: &mut PwForm, current: Option<Vault>) {
    if form.needs_current() && form.current.is_empty() {
        form.error = Some("Enter the current password".into());
        return;
    }
    if form.needs_new() {
        if let Some(problem) = new_password_problem(&form.new, &form.confirm) {
            form.error = Some(problem);
            return;
        }
    }
    form.error = None;
    let mode = form.mode;
    let typed = Zeroizing::new(form.current.clone());
    let new = Zeroizing::new(form.new.clone());
    form.job = Some(spawn(ctx, move || {
        if mode == PwMode::Set {
            let (vault, code) = lock::create(&new)?;
            return Ok(Outcome::Save(vault, Some(code)));
        }
        let vault = current.ok_or("Unlock Tabula first")?;
        vault.check_password(&typed).map_err(|_| "The current password is not right".to_string())?;
        Ok(match mode {
            PwMode::Change => Outcome::Save(vault.with_password(&new)?, None),
            PwMode::NewRecovery => {
                let (vault, code) = vault.with_new_recovery()?;
                Outcome::Save(vault, Some(code))
            }
            PwMode::Remove | PwMode::Set => Outcome::Remove,
        })
    }));
}
