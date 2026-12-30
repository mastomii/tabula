use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct History {
    limit: usize,
    entries: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    query: String,
    pinned: bool,
}

impl History {
    fn trim(&mut self) {
        let mut recent = 0;
        self.entries.retain(|e| {
            if e.pinned {
                return true;
            }
            recent += 1;
            recent <= self.limit
        });
    }

    fn record(&mut self, driver: Driver, statements: &[String]) -> bool {
        // Keep large imports out of connections.json. A newline before the delimiter
        // prevents a trailing line comment from swallowing it on reopening.
        let separator = if driver == Driver::Redis { "\n" } else { "\n;\n" };
        let bytes =
            statements.iter().map(String::len).sum::<usize>() + separator.len() * statements.len().saturating_sub(1);
        if bytes == 0 || bytes > 16 * 1024 {
            return false;
        }
        let query = statements.join(separator);
        let pinned = match self.entries.iter().position(|e| e.query == query) {
            Some(i) => self.entries.remove(i).pinned,
            None => false,
        };
        self.entries.insert(0, Entry { query, pinned });
        self.trim();
        true
    }

    fn matches(&self, search: &str) -> Vec<usize> {
        let needle = search.trim().to_lowercase();
        let mut matches: Vec<_> = (0..self.entries.len())
            .filter(|&i| needle.is_empty() || self.entries[i].query.to_lowercase().contains(&needle))
            .collect();
        matches.sort_by_key(|&i| !self.entries[i].pinned);
        matches
    }
}

#[derive(Default)]
pub(crate) struct HistoryUi {
    search: String,
    confirm_clear: bool,
}

impl App {
    /// Only explicit submissions reach here, after any safe-mode confirmation.
    pub(crate) fn submit_query(&mut self, conn: u64, tab: u64, statements: Vec<String>) {
        let Some(i) = self.ws_index(conn) else { return };
        let ws = &mut self.workspaces[i];
        if !ws.tab(tab).is_some_and(|t| t.script.is_none()) {
            return;
        }
        let saved = self
            .saved
            .connections
            .iter_mut()
            .find(|c| c.id == conn)
            .and_then(|c| c.history.as_mut())
            .is_some_and(|h| h.record(ws.driver(), &statements));
        ws.run_script(tab, statements);
        if saved {
            self.persist();
        }
    }

    pub(crate) fn history_dialog(&mut self, ctx: &egui::Context, pal: &Palette, state: &mut HistoryUi) -> bool {
        let Some(ws) = self.ws() else { return false };
        let id = ws.cfg.id;
        let Some(cfg) = self.saved.connections.iter_mut().find(|c| c.id == id) else { return false };
        let mut open = None;
        let mut disable = false;
        let mut changed = false;
        let mut keep = true;
        modal(ctx, pal, "history", 510.0, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Query history");
                ui.add(egui::Label::new(&cfg.name).truncate());
            });
            ui.add_space(10.0);
            if let Some(history) = &mut cfg.history {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Keep recent");
                    for n in [10, 25, 50, 100] {
                        if ui.selectable_value(&mut history.limit, n, n.to_string()).clicked() {
                            history.trim();
                            changed = true;
                        }
                    }
                });
                ui.add_space(8.0);
                if !history.entries.is_empty() {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.search)
                            .id_source(("history-search", id))
                            .hint_text("Search queries")
                            .desired_width(f32::INFINITY),
                    );
                }
                let matches = history.matches(&state.search);
                if history.entries.is_empty() {
                    ui.label("No saved queries.");
                    if accent_button(ui, pal, "New query").clicked() {
                        open = Some(String::new());
                    }
                } else if matches.is_empty() {
                    ui.label("No matching queries.");
                    if soft_button(ui, pal, "Clear search").clicked() {
                        state.search.clear();
                    }
                } else {
                    let pins = history.entries.iter().filter(|e| e.pinned).count();
                    egui::ScrollArea::vertical().max_height(ctx.screen_rect().height() * 0.42).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for i in matches {
                            let e = &mut history.entries[i];
                            ui.horizontal(|ui| {
                                let pin = egui::Button::new(if e.pinned { "Unpin" } else { "Pin" })
                                    .min_size(egui::vec2(60.0, 26.0));
                                if ui
                                    .add_enabled(e.pinned || pins < 25, pin)
                                    .on_disabled_hover_text("Up to 25 pins")
                                    .clicked()
                                {
                                    e.pinned = !e.pinned;
                                    changed = true;
                                }
                                let preview: String = e.query.chars().take(100).collect();
                                let row =
                                    egui::Label::new(RichText::new(preview.replace(['\n', '\r'], " ")).monospace())
                                        .truncate()
                                        .sense(egui::Sense::click());
                                if hand(ui.add(row)).on_hover_text("Open in a new query tab").clicked() {
                                    open = Some(e.query.clone());
                                }
                            });
                        }
                    });
                    if changed {
                        history.trim();
                    }
                }
                ui.add_space(10.0);
                if state.confirm_clear {
                    ui.label("Delete all queries and pins for this connection?");
                    ui.horizontal_wrapped(|ui| {
                        if soft_button(ui, pal, "Clear all").clicked() {
                            history.entries.clear();
                            *state = HistoryUi::default();
                            changed = true;
                        }
                        if soft_button(ui, pal, "Clear and disable").clicked() {
                            disable = true;
                            *state = HistoryUi::default();
                            changed = true;
                        }
                        if soft_button(ui, pal, "Cancel").clicked() {
                            state.confirm_clear = false;
                        }
                    });
                } else if soft_button(ui, pal, "Clear or disable…").clicked() {
                    state.confirm_clear = true;
                }
            } else {
                ui.label("History is off. Enabling it saves queries up to 16 KiB locally, including any secrets. Without a master password, this is plain text.");
                ui.add_space(10.0);
                if accent_button(ui, pal, "Enable history").clicked() {
                    cfg.history = Some(History { limit: 25, entries: vec![] });
                    changed = true;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if soft_button(ui, pal, "Close").clicked() {
                    keep = false;
                }
            });
        });
        if disable {
            cfg.history = None;
        }
        if changed {
            self.persist();
        }
        if let Some(query) = open {
            self.ws_mut().unwrap().new_query(&query);
            keep = false;
        }
        keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keeps_pins_and_latest_unique_queries_per_connection() {
        let mut c = ConnConfig::new(1, Driver::Sqlite);
        assert!(!serde_json::to_string(&c).unwrap().contains("history"));
        let mut history = History { limit: 1, entries: vec![] };
        for sql in ["SELECT 1", "SELECT 1", "SELECT 2", "SELECT 3"] {
            history.record(c.driver, &[sql.to_owned()]);
            if history.entries[0].query == "SELECT 1" {
                history.entries[0].pinned = true;
            }
        }
        assert!(!history.record(c.driver, &["X".repeat(16385)]));
        assert_eq!(history.matches("select"), vec![1, 0]);
        assert!(history.matches("2").is_empty());
        assert_eq!(history.matches(" 3 "), vec![0]);
        c.history = Some(history);
        let restored: ConnConfig = serde_json::from_slice(&serde_json::to_vec(&c).unwrap()).unwrap();
        assert_eq!(c, restored);
        assert!(ConnDraft::edit(&restored).cfg.history.is_none());
    }

    #[test]
    fn history_empty_filtered_and_cleared_states() {
        let ctx = egui::Context::default();
        let mut app = App::default();
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        cfg.history = Some(History { limit: 25, entries: vec![] });
        app.saved.connections.push(cfg);
        app.connect(&ctx, 1);
        let mut state = HistoryUi::default();
        let mut labels = |app: &mut App, search: &str| {
            state.search = search.into();
            let mut found = Vec::new();
            for _ in 0..24 {
                let out = ctx.run(Default::default(), |ctx| {
                    app.history_dialog(ctx, &Palette::dark(), &mut state);
                });
                found = out
                    .shapes
                    .into_iter()
                    .filter_map(|shape| match shape.shape {
                        egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
            }
            found.join(" ")
        };
        let first = labels(&mut app, "");
        assert!(first.contains("No saved queries.") && first.contains("New query"));
        app.saved.connections[0].history.as_mut().unwrap().record(Driver::Sqlite, &["SELECT 1".into()]);
        let filtered = labels(&mut app, "missing");
        assert!(filtered.contains("No matching queries.") && filtered.contains("Clear search"));
        app.saved.connections[0].history.as_mut().unwrap().entries.clear();
        let cleared = labels(&mut app, "");
        assert_eq!(first, cleared);
    }

    #[test]
    fn history_reopens_without_execution_or_overwriting_the_editor() {
        let mut app = App::default();
        let ctx = egui::Context::default();
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut history = History { limit: 10, entries: vec![] };
        history.record(cfg.driver, &["SELECT 1 -- A".into(), "SELECT 2".into()]);
        let sql = history.entries[0].query.clone();
        assert_eq!(cfg.driver.statements(&sql).len(), 2);
        cfg.history = Some(history);
        app.saved.connections.push(cfg);
        app.connect(&ctx, 1);
        assert!(app.ws().unwrap().cfg.history.is_none());
        app.ws_mut().unwrap().new_query("unsaved");
        let mut state = HistoryUi::default();
        let mut draw = |events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 650.0))),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                app.history_dialog(ctx, &Palette::dark(), &mut state);
            })
        };
        for _ in 0..24 {
            draw(vec![]);
        }
        let pos = draw(vec![])
            .shapes
            .iter()
            .find_map(|shape| {
                if let egui::Shape::Text(t) = &shape.shape {
                    if t.galley.text().starts_with("SELECT 1") {
                        return Some(t.pos + egui::vec2(10.0, 5.0));
                    }
                }
                None
            })
            .unwrap();
        for pressed in [true, false] {
            draw(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        let ws = app.ws().unwrap();
        assert_eq!(ws.tabs.len(), 2);
        assert_eq!(ws.tabs[0].sql, "unsaved");
        let reopened = ws.active_tab().unwrap();
        assert_eq!(reopened.sql, sql);
        assert!(reopened.script.is_none());
    }
}
