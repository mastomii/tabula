//! Session-only recovery. SQL text can reopen in a fresh editor. Grid data is a
//! read-only record because row offsets and transaction outcomes may have changed.

use super::*;
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use zeroize::{Zeroize, Zeroizing};

#[derive(Serialize, Deserialize)]
pub(crate) struct Draft {
    connection: u64,
    title: String,
    text: String,
    query: bool,
    uncertain: bool,
}

impl Drop for Draft {
    fn drop(&mut self) {
        self.text.zeroize();
        self.title.zeroize();
    }
}

fn review(tab: &workspace::Tab) -> String {
    // Quote text so "NULL" and "123" remain distinct from typed values.
    let value_text = |value: &db::Cell| match value {
        db::Cell::Text(text) => format!("{text:?}"),
        _ => value.display_exact(),
    };
    let mut text = String::new();
    if let Some(page) = &tab.page {
        // Include the original row even without a primary key.
        let rows: std::collections::BTreeSet<_> = tab
            .edits
            .changed
            .keys()
            .map(|&(row, _)| row)
            .chain(tab.edits.deleted.iter().copied())
            .chain(tab.grid.editing.iter().map(|e| e.row))
            .collect();
        for r in rows {
            if let Some(row) = page.rows.get(r) {
                let action = if tab.edits.deleted.contains(&r) { "Delete" } else { "Edit" };
                let _ = writeln!(text, "{action} row {}", tab.offset + r + 1);
                for (c, (name, value)) in page.columns.iter().zip(row).enumerate() {
                    let _ = write!(text, "  {name}: {}", value_text(value));
                    if let Some(new) = tab.edits.changed.get(&(r, c)) {
                        let _ = write!(text, " → {}", value_text(new));
                    }
                    text.push('\n');
                }
            }
        }
        for (i, row) in tab.edits.inserted.iter().enumerate() {
            let _ = writeln!(text, "New row {}", i + 1);
            for (name, value) in page.columns.iter().zip(row) {
                if let Some(value) = value {
                    let _ = writeln!(text, "  {name}: {}", value_text(value));
                }
            }
        }
        if let Some(ed) = &tab.grid.editing {
            let col = page.columns.get(ed.col).map_or("?", String::as_str);
            let row = if ed.row < page.rows.len() {
                format!("row {}", tab.offset + ed.row + 1)
            } else {
                format!("new row {}", ed.row - page.rows.len() + 1)
            };
            let _ = writeln!(text, "Typing in {row}, {col}: {:?}", ed.text);
        }
    }
    text
}

impl App {
    pub(crate) fn seal_drafts(&self, vault: &lock::Vault) -> Result<Option<lock::Sealed>, String> {
        let mut drafts = Vec::new();
        for ws in &self.workspaces {
            for tab in &ws.tabs {
                let (title, text) = if tab.is_query() && !tab.sql.is_empty() {
                    (tab.title.clone(), tab.sql.clone())
                } else if let Some((schema, table, _)) = tab.table().filter(|_| tab.has_edits()) {
                    (ws.driver().qualified(schema, table), review(tab))
                } else {
                    continue;
                };
                drafts.push(Draft {
                    connection: ws.cfg.id,
                    title: format!("{} · {title}", ws.cfg.name),
                    text,
                    query: tab.is_query(),
                    uncertain: tab.write_in_flight(),
                });
            }
        }
        if drafts.is_empty() {
            return Ok(None);
        }
        let bytes = Zeroizing::new(serde_json::to_vec(&drafts).map_err(|e| e.to_string())?);
        vault.seal(&bytes).map(Some)
    }

    pub(crate) fn offer_drafts(&mut self) {
        // A password reset may need to display a new recovery key first.
        if self.dialog.is_some() {
            return;
        }
        let (Some(sealed), Some(vault)) = (&self.sealed_work, store::master(&self.saved)) else { return };
        let opened = sealed.as_ref().map_err(Clone::clone).and_then(|s| vault.open(s));
        match opened.and_then(|data| serde_json::from_slice(&data).map_err(|e| e.to_string())) {
            Ok(drafts) => self.dialog = Some(Dialog::Recovered(drafts)),
            Err(_) => {
                self.sealed_work = None;
                self.dialog =
                    Some(Dialog::Message("Recovery failed".into(), "Could not open the locked drafts.".into()));
            }
        }
    }

    pub(crate) fn review_drafts(&mut self, ctx: &egui::Context, pal: &Palette, drafts: &[Draft]) -> bool {
        let mut done = false;
        let mut restore = false;
        modal(ctx, pal, "locked-work", 600.0, |ui| {
            ui.heading("Work recovered after lock");
            if drafts.iter().any(|d| !d.query) {
                ui.label("Grid changes are read-only. Copy them before closing and verify the current rows.");
            }
            egui::ScrollArea::vertical().max_height(ctx.screen_rect().height() - 230.0).show(ui, |ui| {
                for d in drafts {
                    ui.horizontal(|ui| {
                        if soft_button(ui, pal, "Copy").clicked() {
                            ctx.copy_text(d.text.clone());
                        }
                        ui.strong(&d.title);
                    });
                    if d.uncertain {
                        ui.colored_label(pal.amber, "Outcome unknown. Check the database before retrying.");
                    }
                    ui.add(egui::Label::new(RichText::new(&d.text).monospace()).wrap().selectable(true));
                    ui.separator();
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if drafts.iter().any(|d| d.query) {
                    restore = accent_button(ui, pal, "Reconnect & reopen queries").clicked();
                }
                done = soft_button(ui, pal, "Discard drafts").clicked();
            });
        });
        if restore {
            self.reopen_queries(ctx, drafts);
        }
        // Keep the original sealed snapshot until an explicit decision, including
        // if the app locks again while this dialog is still on screen.
        if done || restore {
            self.sealed_work = None;
        }
        !(done || restore)
    }

    fn reopen_queries(&mut self, ctx: &egui::Context, drafts: &[Draft]) {
        for d in drafts.iter().filter(|d| d.query) {
            self.connect(ctx, d.connection);
            if let Some(i) = self.ws_index(d.connection) {
                self.workspaces[i].new_query(&d.text);
            }
        }
    }
}

#[test]
fn locked_drafts_reopen_sql_without_running_and_never_replay_grid_changes() {
    use db::Cell;
    let ctx = egui::Context::default();
    let mut app = App::default();
    let mut cfg = ConnConfig::new(9, Driver::Sqlite);
    cfg.path = ":memory:".into();
    app.saved.connections.push(cfg);
    app.connect(&ctx, 9);
    let ws = &mut app.workspaces[0];
    ws.new_query("DELETE FROM notes");
    ws.open_table(&TableRef { schema: "main".into(), name: "notes".into(), kind: RelKind::Table }, View::Data);
    let tab = &mut ws.tabs[1];
    tab.page = Some(ResultSet {
        columns: vec!["body".into()],
        rows: vec![vec![Cell::Text("old".into())], vec![Cell::Null]],
        ..Default::default()
    });
    tab.edits.changed.insert((0, 0), Cell::Text("pending".into()));
    tab.edits.deleted.insert(1);
    tab.edits.inserted.push(vec![Some(Cell::Int(4))]);
    tab.grid.editing = Some(Default::default());
    tab.grid.editing.as_mut().unwrap().text = "typing".into();
    let (vault, _) = lock::create_with("password", lock::tests::QUICK).unwrap();
    app.sealed_work = app.seal_drafts(&vault).transpose();
    app.workspaces.clear();
    app.current = None;
    app.offer_drafts();
    assert!(app.dialog.is_none());
    app.saved.lock = store::Lock::Unlocked(vault);
    app.offer_drafts();
    let Some(Dialog::Recovered(drafts)) = app.dialog.take() else { panic!("expected recovery") };
    assert_eq!(drafts.len(), 2);
    assert!(drafts[1].uncertain);
    for value in ["old", "pending", "Delete row 2", "body: 4", "typing"] {
        assert!(drafts[1].text.contains(value));
    }
    app.reopen_queries(&ctx, &drafts);
    let ws = app.ws().unwrap();
    assert_eq!(ws.cfg.id, 9);
    assert_eq!(ws.tabs.len(), 1);
    assert_eq!(ws.tabs[0].sql, "DELETE FROM notes");
    assert!(ws.tabs[0].script.is_none());
}
