//! Release checks and downloads run off the UI thread. Only an explicit click launches a package.
use super::*;
use crate::update_package::{Asset, Package};
use std::io::Read;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/mastomii/tabula/releases/latest";

#[derive(serde::Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

// The release workflow requires an exact vMAJOR.MINOR.PATCH tag.
pub(crate) fn version(s: &str) -> Option<[u64; 3]> {
    let mut parts = s.split('.');
    let mut numbers = [0; 3];
    for n in &mut numbers {
        let part = parts.next()?;
        if !part.bytes().all(|c| c.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        *n = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

fn newer_release(data: &[u8], current: &str) -> Result<Option<Release>, String> {
    let invalid = "Could not verify the release version.";
    let release: Release = serde_json::from_slice(data).map_err(|_| invalid)?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let latest = release.tag_name.strip_prefix('v').and_then(version).ok_or(invalid)?;
    Ok((latest > version(current).ok_or(invalid)?).then_some(release))
}

fn check() -> Result<Option<Release>, String> {
    let response = engines::util::http()
        .get(LATEST)
        .set("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .call()
        .map_err(|_| "Could not check for updates. Try again later.")?;
    let mut data = Vec::new();
    response.into_reader().take(1_048_577).read_to_end(&mut data).map_err(|_| "Could not read release data.")?;
    if data.len() > 1_048_576 {
        return Err("Release metadata is too large.".into());
    }
    newer_release(&data, CURRENT)
}

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

enum Event {
    Checked(Result<Option<Release>, String>),
    Progress(u64, u64),
    Downloaded(Result<(Package, PathBuf), String>),
    Launched(Result<(), String>),
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Checking,
    Downloading(String, f32),
    Ready(String, Package, PathBuf),
    Opening,
    Notice(String, Instant),
}

#[derive(Default)]
pub(crate) struct Updates {
    state: State,
    job: Option<Receiver<Event>>,
    next: Option<Instant>,
    hidden: bool,
    manual: bool,
}

impl Updates {
    fn start(&mut self, ctx: &egui::Context, manual: bool) {
        self.manual = manual;
        self.hidden = false;
        self.state = State::Checking;
        self.next = Some(Instant::now() + DAY);
        self.job = Some(settings::spawn(ctx, || Event::Checked(check())));
    }

    fn notice(&mut self, message: String) {
        self.hidden = false;
        self.state = State::Notice(message, Instant::now() + Duration::from_secs(8));
    }

    fn checked(&mut self, ctx: &egui::Context, result: Result<Option<Release>, String>, auto: bool) {
        let release = match result {
            Ok(Some(r)) => r,
            Ok(None) if self.manual => return self.notice("Tabula is up to date.".into()),
            Ok(None) => {
                self.state = State::Idle;
                return;
            }
            Err(e) => return self.notice(e),
        };
        let tag = release.tag_name;
        if !auto {
            self.notice(format!("Tabula {tag} is available."));
            return;
        }
        let package = match Package::for_release(&tag, &release.assets) {
            Ok(p) => p,
            Err(e) => return self.notice(format!("Tabula {tag} is available. {e}")),
        };
        self.state = State::Downloading(tag, 0.0);
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = package.download(|bytes, total| {
                let active = tx.send(Event::Progress(bytes, total)).is_ok();
                ctx.request_repaint();
                active
            });
            let _ = tx.send(Event::Downloaded(result.map(|path| (package, path))));
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context, auto: bool) {
        while let Some(rx) = &self.job {
            let event = match rx.try_recv() {
                Ok(Event::Progress(bytes, total)) => {
                    if let State::Downloading(_, fraction) = &mut self.state {
                        *fraction = bytes as f32 / total.max(1) as f32;
                    }
                    continue;
                }
                Ok(e) => e,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    self.notice("Update interrupted. Please retry.".into());
                    break;
                }
            };
            self.job = None;
            match event {
                Event::Checked(result) => self.checked(ctx, result, auto),
                Event::Downloaded(Ok((package, path))) => {
                    if let State::Downloading(tag, _) = &self.state {
                        self.state = State::Ready(tag.clone(), package, path);
                        self.hidden = false;
                    }
                }
                Event::Launched(Ok(())) => self.state = State::Idle,
                Event::Launched(Err(e)) | Event::Downloaded(Err(e)) => self.notice(e),
                Event::Progress(..) => unreachable!(),
            }
        }
    }

    pub(crate) fn settings(&mut self, ui: &mut egui::Ui, pal: &Palette, auto: &mut bool) {
        section(ui, pal, "Updates");
        ui.label(format!("Tabula {CURRENT}"));
        ui.add_space(8.0);
        if hand(ui.checkbox(auto, "Automatically check for and download updates")).changed() {
            self.next = None;
            if !*auto && matches!(self.state, State::Downloading(..) | State::Checking | State::Ready(..)) {
                self.job = None;
                self.state = State::Idle;
            }
        }
        ui.label(RichText::new("Installation always requires your approval.").small().color(pal.dim));
        ui.add_space(8.0);
        match self.state {
            State::Checking => {
                ui.label("Checking for updates…");
            }
            State::Opening => {
                ui.label("Opening update…");
            }
            State::Downloading(..) | State::Ready(..) => {
                if soft_button(ui, pal, "Show update").clicked() {
                    self.hidden = false;
                }
            }
            _ => {
                if soft_button(ui, pal, "Check for updates").clicked() {
                    self.start(ui.ctx(), true);
                }
            }
        }
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context, pal: &Palette, auto: bool, busy: bool) {
        self.poll(ctx, auto);
        if auto && self.job.is_none() && !matches!(self.state, State::Ready(..)) {
            let delay = self.next.map(|n| n.saturating_duration_since(Instant::now())).unwrap_or_default();
            if delay.is_zero() {
                self.start(ctx, false);
            } else {
                ctx.request_repaint_after(delay);
            }
        }
        if let State::Notice(_, until) = &self.state {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.state = State::Idle;
            } else {
                ctx.request_repaint_after(remaining);
            }
        }
        if self.hidden || matches!(self.state, State::Idle | State::Checking) {
            return;
        }
        let mut install = false;
        egui::Area::new(egui::Id::new("update-toast"))
            .order(egui::Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, [-20.0, -20.0])
            .show(ctx, |ui| {
                ctx.move_to_top(ui.layer_id());
                egui::Frame::popup(ui.style()).fill(pal.elevated).inner_margin(12.0).show(ui, |ui| {
                    ui.set_width(320.0);
                    match &self.state {
                        State::Downloading(tag, progress) => {
                            ui.strong(format!("Downloading Tabula {tag}"));
                            ui.add(egui::ProgressBar::new(*progress).show_percentage());
                        }
                        State::Ready(tag, ..) => {
                            ui.strong(format!("Tabula {tag} is ready to install."));
                        }
                        State::Opening => {
                            ui.label("Verifying update…");
                        }
                        State::Notice(text, _) => {
                            ui.label(text);
                        }
                        _ => {}
                    }
                    ui.horizontal(|ui| {
                        if matches!(self.state, State::Ready(..)) {
                            ui.add_enabled_ui(!busy, |ui| {
                                install = accent_button(ui, pal, "Install").clicked();
                            })
                            .response
                            .on_disabled_hover_text("Finish pending edits and running queries first.");
                        }
                        if soft_button(ui, pal, "Dismiss").clicked() {
                            self.hidden = true;
                        }
                    });
                });
            });
        if install {
            if let State::Ready(_, package, path) = std::mem::replace(&mut self.state, State::Opening) {
                self.job = Some(settings::spawn(ctx, move || Event::Launched(package.install(&path))));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_releases_compare_numerically() {
        let data = br#"{"tag_name":"v0.10.1","draft":false,"prerelease":false}"#;
        assert!(newer_release(data, "0.9.9").unwrap().is_some());
        assert!(newer_release(data, "0.10.1").unwrap().is_none());
        assert!(newer_release(data, "1.0.0").unwrap().is_none());
        for s in ["", "0.1", "0.0.2.3", "1.2.3-beta", "1.02.3", "1.2.+3"] {
            assert!(version(s).is_none());
        }
        assert!(newer_release(b"{}", CURRENT).is_err());
        let preview = br#"{"tag_name":"v9.0.0-beta","draft":false,"prerelease":true}"#;
        assert!(newer_release(preview, CURRENT).unwrap().is_none());
    }

    #[test]
    fn manual_check_never_downloads_or_installs() {
        let ctx = egui::Context::default();
        let mut updates = Updates { manual: true, ..Default::default() };
        assert!(!serde_json::from_str::<store::Settings>("{}").unwrap().auto_update);
        let data = br#"{"tag_name":"v9.0.0","draft":false,"prerelease":false}"#;
        updates.checked(&ctx, newer_release(data, "1.0.0"), false);
        assert!(matches!(&updates.state, State::Notice(text, _) if text.contains("v9.0.0")));
        assert!(updates.job.is_none());
        updates.checked(&ctx, Ok(None), false);
        assert!(matches!(&updates.state, State::Notice(text, _) if text.contains("up to date")));
        updates.manual = false;
        updates.checked(&ctx, Ok(None), true);
        assert!(matches!(updates.state, State::Idle));
    }

    #[test]
    fn finished_download_waits_for_an_explicit_click() {
        let ctx = egui::Context::default();
        let mut updates = Updates { state: State::Downloading("v9.0.0".into(), 0.0), ..Default::default() };
        let (tx, rx) = mpsc::channel();
        updates.job = Some(rx);
        tx.send(Event::Progress(20, 100)).unwrap();
        updates.poll(&ctx, true);
        assert!(matches!(updates.state, State::Downloading(_, 0.2)));
        let assets: Vec<Asset> = [
            "setup.exe",
            "windows-x64-portable.zip",
            "macos-universal.dmg",
            "linux-x86_64.tar.gz",
            "linux-aarch64.tar.gz",
        ]
        .iter()
        .map(|suffix| {
            serde_json::from_value(serde_json::json!({
                "name": format!("tabula-9.0.0-{suffix}"), "size": 100, "digest": format!("sha256:{}", "ab".repeat(32))
            }))
            .unwrap()
        })
        .collect();
        let pkg = Package::for_release("v9.0.0", &assets).unwrap();
        tx.send(Event::Downloaded(Ok((pkg, PathBuf::from("test-only"))))).unwrap();
        for _ in 0..3 {
            let _ = ctx.run(Default::default(), |ctx| updates.show(ctx, &Palette::dark(), true, false));
            assert!(matches!(updates.state, State::Ready(..)));
            assert!(updates.job.is_none());
        }
    }

    #[test]
    #[ignore = "requires public GitHub access"]
    fn live_latest_release() {
        check().unwrap();
    }
}
