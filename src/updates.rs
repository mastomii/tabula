//! Manual release checks. The GitHub request lives off the UI thread.
use super::*;
use std::io::Read;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/mastomii/tabula/releases/latest";

#[derive(serde::Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

// The release workflow requires an exact vMAJOR.MINOR.PATCH tag.
fn version(s: &str) -> Option<[u64; 3]> {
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

#[derive(Default)]
pub(crate) struct Updates {
    checking: Option<Receiver<Result<Option<Release>, String>>>,
    toast: Option<(String, Instant)>,
}

impl Updates {
    pub(crate) fn settings(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        section(ui, pal, "Updates");
        ui.label(format!("Tabula {CURRENT}"));
        ui.add_space(8.0);
        if self.checking.is_some() {
            ui.horizontal(|ui| {
                spinner(ui, pal, 16.0);
                ui.label("Checking for updates…");
            });
        } else if soft_button(ui, pal, "Check for updates").clicked() {
            self.toast = None;
            self.checking = Some(settings::spawn(ui.ctx(), check));
        }
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context, pal: &Palette) {
        if let Some(rx) = &self.checking {
            let message = match rx.try_recv() {
                Ok(Ok(Some(release))) => format!("Tabula {} is available.", release.tag_name),
                Ok(Ok(None)) => "Tabula is up to date.".into(),
                Ok(Err(e)) => e,
                Err(TryRecvError::Disconnected) => "Update check interrupted.".into(),
                Err(TryRecvError::Empty) => return,
            };
            self.checking = None;
            self.toast = Some((message, Instant::now() + Duration::from_secs(8)));
        }
        let Some((message, until)) = &self.toast else { return };
        let mut close = false;
        egui::Area::new(egui::Id::new("update-toast"))
            .order(egui::Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, [-20.0, -20.0])
            .show(ctx, |ui| {
                ctx.move_to_top(ui.layer_id());
                egui::Frame::popup(ui.style()).fill(pal.elevated).inner_margin(12.0).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(message);
                        close = soft_button(ui, pal, "Dismiss").clicked();
                    });
                });
            });
        let remaining = until.saturating_duration_since(Instant::now());
        if close || remaining.is_zero() {
            self.toast = None;
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(remaining);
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
    #[ignore = "requires public GitHub access"]
    fn live_latest_release() {
        check().unwrap();
    }
}
