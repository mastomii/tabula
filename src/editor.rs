// SQL syntax colouring and on-demand identifier completion.

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId};

use crate::theme::Palette;
use crate::workspace::Workspace;

/// Continuation rows have no line number. Use the editor's actual row heights
/// so empty lines and fallback fonts stay aligned when the viewport resizes.
pub(crate) fn line_numbers(ui: &egui::Ui, out: &egui::text_edit::TextEditOutput, font: &FontId, color: Color32) {
    let clip = ui.clip_rect();
    let mut line = 1;
    let mut first = true;
    for row in &out.galley.rows {
        let top = out.galley_pos.y + row.rect.top();
        if top > clip.bottom() {
            break;
        }
        if first && top + row.rect.height() >= clip.top() {
            let pos = egui::pos2(out.galley_pos.x - 14.0, top);
            ui.painter().text(pos, egui::Align2::RIGHT_TOP, line.to_string(), font.clone(), color);
        }
        first = row.ends_with_newline;
        if first {
            line += 1;
        }
    }
}

pub(crate) struct Completion {
    selected: usize,
    accept: bool,
}

// Consume navigation before TextEdit sees it, only while this editor owns the popup.
pub(crate) fn completion_keys(ctx: &egui::Context, id: egui::Id) -> Option<Completion> {
    use egui::{Key, Modifiers};
    let active = ctx.data_mut(|d| d.remove_temp::<usize>(id.with("complete")));
    if !ctx.memory(|m| m.has_focus(id) && !m.any_popup_open()) {
        return None;
    }
    ctx.input_mut(|i| {
        let mut selected = if i.consume_key(Modifiers::CTRL, Key::Space) { 0 } else { active? };
        if i.consume_key(Modifiers::NONE, Key::Escape) || i.modifiers.command && i.key_pressed(Key::Enter) {
            return None;
        }
        if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
            selected = selected.saturating_sub(1);
        }
        if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
            selected += 1;
        }
        let accept = i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Tab);
        Some(Completion { selected, accept })
    })
}

fn suggestions(ws: &Workspace, before: &str, prefix: &str) -> Vec<String> {
    let driver = ws.driver();
    let mut items = Vec::new();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let qualifier =
        before.strip_suffix('.').map(|s| s.trim_end_matches(['"', '`', ']']).rsplit(|c| !word(c)).next().unwrap_or(""));
    let matches = |s: &str| s.get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(prefix));
    for t in &ws.tables {
        if matches(&t.name) && qualifier.is_none_or(|q| q.eq_ignore_ascii_case(&t.schema)) {
            items.push(if qualifier.is_some() {
                driver.quote_ident(&t.name)
            } else {
                driver.qualified(&t.schema, &t.name)
            });
            if items.len() == 8 {
                return items;
            }
        }
    }
    // Columns are available for tables whose metadata has already been loaded.
    for tab in &ws.tabs {
        let (Some((_, name, _)), Some(info)) = (tab.table(), &tab.info) else { continue };
        if qualifier.is_some_and(|q| !q.eq_ignore_ascii_case(name)) {
            continue;
        }
        for col in &info.columns {
            if matches(&col.name) {
                let quoted = driver.quote_ident(&col.name);
                if !items.contains(&quoted) {
                    items.push(quoted);
                    if items.len() == 8 {
                        return items;
                    }
                }
            }
        }
    }
    items
}

pub(crate) fn complete(
    ctx: &egui::Context,
    ws: &mut Workspace,
    mut out: egui::text_edit::TextEditOutput,
    intent: Completion,
) {
    use egui::text::{CCursor, CCursorRange};
    // A pointer press on the popup temporarily surrenders TextEdit focus.
    let Some(cr) = out.state.cursor.range(&out.galley).filter(|range| range.is_empty()) else { return };
    let sql = &ws.tabs[ws.active].sql;
    let caret = cr.primary.ccursor.index;
    let end = sql.char_indices().nth(caret).map_or(sql.len(), |(i, _)| i);
    let before = sql[..end].trim_end_matches(|c: char| c.is_alphanumeric() || c == '_');
    let prefix = &sql[before.len()..end];
    let items = suggestions(ws, before, prefix);
    if items.is_empty() {
        return;
    }
    let selected = intent.selected.min(items.len() - 1);
    let id = out.response.id;
    let popup = id.with("complete");
    let mut pick = intent.accept.then_some(selected);
    if pick.is_none() {
        let pos = out.galley_pos + out.galley.pos_from_cursor(&cr.primary).left_bottom().to_vec2();
        let area = egui::Area::new(popup).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(320.0);
                for (i, text) in items.iter().enumerate() {
                    if ui.selectable_label(i == selected, text).clicked() {
                        pick = Some(i);
                    }
                }
            });
        });
        if area.response.clicked_elsewhere() {
            return;
        }
        if area.response.contains_pointer() && ctx.input(|i| i.pointer.any_down()) {
            out.response.request_focus();
        }
    }
    if let Some(i) = pick {
        let cursor = caret - prefix.chars().count() + items[i].chars().count();
        let start = before.len();
        let tab = &mut ws.tabs[ws.active];
        tab.sql.replace_range(start..end, &items[i]);
        tab.cursor = (cursor, cursor);
        out.state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(cursor))));
        out.state.store(ctx, id);
        out.response.request_focus();
        ctx.request_repaint();
    } else {
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(
                id,
                egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
            )
        });
        ctx.data_mut(|d| d.insert_temp(popup, selected));
    }
}

const KEYWORDS: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "AUTO_INCREMENT",
    "BEGIN",
    "BETWEEN",
    "BIGINT",
    "BOOLEAN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT_DATE",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DESCRIBE",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FETCH",
    "FOREIGN",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "IF",
    "ILIKE",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTEGER",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PRAGMA",
    "PRIMARY",
    "REFERENCES",
    "RENAME",
    "REPLACE",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "SCHEMA",
    "SELECT",
    "SET",
    "SHOW",
    "TABLE",
    "TEXT",
    "THEN",
    "TO",
    "TRANSACTION",
    "TRUE",
    "TRUNCATE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USE",
    "USING",
    "VALUES",
    "VARCHAR",
    "VIEW",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
];

const FUNCTIONS: &[&str] = &[
    "AVG",
    "COALESCE",
    "CONCAT",
    "COUNT",
    "DATE",
    "GROUP_CONCAT",
    "IFNULL",
    "LENGTH",
    "LOWER",
    "MAX",
    "MIN",
    "NOW",
    "NULLIF",
    "ROUND",
    "STRING_AGG",
    "SUBSTR",
    "SUBSTRING",
    "SUM",
    "TRIM",
    "UPPER",
    "ROW_NUMBER",
    "RANK",
];

/// `highlight`, memoised per frame on (text, font, theme): the editor's layouter runs every
/// frame, and re-tokenising a long script each time is wasted work.
pub fn highlight_cached(ctx: &egui::Context, text: &str, font: &FontId, pal: &Palette) -> LayoutJob {
    #[derive(Default)]
    struct Highlighter;
    impl egui::util::cache::ComputerMut<(&str, &FontId, Palette), LayoutJob> for Highlighter {
        fn compute(&mut self, (text, font, pal): (&str, &FontId, Palette)) -> LayoutJob {
            highlight(text, font.clone(), &pal)
        }
    }
    type Cache = egui::util::cache::FrameCache<LayoutJob, Highlighter>;
    ctx.memory_mut(|m| m.caches.cache::<Cache>().get((text, font, *pal)))
}

fn highlight(text: &str, font: FontId, pal: &Palette) -> LayoutJob {
    let mut job = LayoutJob::default();
    let keyword = pal.accent;
    let func = pal.teal;
    let string = pal.green;
    let number = pal.amber;
    let comment = pal.faint;
    let plain = pal.text;
    let punct = pal.dim;

    let fmt = |c: Color32| TextFormat { font_id: font.clone(), color: c, ..Default::default() };
    let bytes: Vec<(usize, char)> = text.char_indices().collect();
    let len = bytes.len();
    let at = |i: usize| bytes.get(i).map(|x| x.1);
    let pos = |i: usize| bytes.get(i).map(|x| x.0).unwrap_or(text.len());
    let mut i = 0usize;
    while i < len {
        let c = bytes[i].1;
        let start = i;
        let color;
        if c == '-' && at(i + 1) == Some('-') || c == '#' {
            while i < len && bytes[i].1 != '\n' {
                i += 1;
            }
            color = comment;
        } else if c == '/' && at(i + 1) == Some('*') {
            i += 2;
            while i < len && !(bytes[i].1 == '*' && at(i + 1) == Some('/')) {
                i += 1;
            }
            i = (i + 2).min(len);
            color = comment;
        } else if c == '\'' || c == '"' || c == '`' {
            i += 1;
            while i < len {
                if bytes[i].1 == c {
                    if at(i + 1) == Some(c) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            color = if c == '\'' { string } else { plain };
        } else if c.is_ascii_digit() {
            while i < len && (bytes[i].1.is_ascii_alphanumeric() || bytes[i].1 == '.') {
                i += 1;
            }
            color = number;
        } else if c.is_alphabetic() || c == '_' {
            while i < len && (bytes[i].1.is_alphanumeric() || bytes[i].1 == '_') {
                i += 1;
            }
            let word = text[pos(start)..pos(i)].to_uppercase();
            let next_is_paren = text[pos(i)..].trim_start().starts_with('(');
            color = if KEYWORDS.binary_search(&word.as_str()).is_ok() {
                keyword
            } else if next_is_paren && FUNCTIONS.contains(&word.as_str()) {
                func
            } else {
                plain
            };
        } else {
            i += 1;
            color = if c.is_whitespace() { plain } else { punct };
        }
        job.append(&text[pos(start)..pos(i)], 0.0, fmt(color));
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{ColumnInfo, ConnConfig, Driver, RelKind, TableInfo, TableRef};
    use egui::{Event, Key, Modifiers};

    #[test]
    fn wrap_lines_numbers_logical_rows_including_blank_lines() {
        let ctx = egui::Context::default();
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &ctx, 50);
        let sql = "SELECT customer_id, updated_at, order_date, total_amount, order_id, tax FROM orders;\n\nSELECT 2;\n";
        ws.new_query(sql);
        assert!(!ws.tabs[0].wrap_lines);
        for wrap in [false, true, false] {
            ws.tabs[0].wrap_lines = wrap;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(440.0, 740.0))),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    crate::views::query_view(ui, &Palette::dark(), &Default::default(), &mut ws, &mut vec![]);
                });
            });
            let text: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t),
                    _ => None,
                })
                .collect();
            let editor = text.iter().find(|t| t.galley.text() == sql).unwrap();
            let rows = &editor.galley.rows;
            assert_eq!(rows.len() > 4, wrap);
            let numbers: Vec<_> =
                text.iter().filter_map(|t| t.galley.text().parse::<usize>().ok().map(|n| (n, t.pos.y))).collect();
            assert_eq!(numbers.len(), 4);
            for (i, (number, y)) in numbers.into_iter().enumerate() {
                assert_eq!(number, i + 1);
                let row = if i == 0 { 0 } else { rows.len() - 4 + i };
                assert!((y - editor.pos.y - rows[row].rect.top()).abs() < 1.0);
            }
        }
        ws.tabs[0].wrap_lines = true;
        ws.new_query("");
        assert!(!ws.tabs[1].wrap_lines);
        assert!(ws.tabs[0].wrap_lines);
    }

    #[test]
    fn complete_sql_from_workspace_only() {
        let ctx = egui::Context::default();
        let mut cfg = ConnConfig::new(1, Driver::Sqlite);
        cfg.path = ":memory:".into();
        let mut ws = Workspace::open(cfg, &ctx, 50);
        assert!(suggestions(&ws, "", "").is_empty());
        let table = TableRef { schema: "main".into(), name: "orders".into(), kind: RelKind::Table };
        ws.open_table(&table, crate::workspace::View::Structure);
        ws.tabs[0].info = Some(TableInfo {
            columns: vec![ColumnInfo { name: "order id".into(), ..Default::default() }],
            ..Default::default()
        });
        ws.tables = vec![table];
        assert!(suggestions(&ws, "other.", "ord").is_empty());
        assert!(suggestions(&ws, "", "missing").is_empty());
        assert_eq!(suggestions(&ws, "orders.", "Ord"), ["\"order id\""]);
        assert_eq!(suggestions(&ws, "\"orders\".", "Ord"), ["\"order id\""]);
        ws.new_query("SELECT 'é' FROM ord");
        let id = egui::Id::new(("sql", ws.tabs[ws.active].id));
        let draw = |ws: &mut Workspace, events| {
            ctx.run(egui::RawInput { events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    crate::views::query_view(ui, &Palette::dark(), &Default::default(), ws, &mut vec![]);
                });
            })
        };
        let key =
            |key, modifiers| vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }];
        draw(&mut ws, vec![]);
        ctx.memory_mut(|m| m.request_focus(id));
        draw(&mut ws, vec![]);
        draw(&mut ws, key(Key::Space, Modifiers::CTRL));
        draw(&mut ws, key(Key::Escape, Modifiers::NONE));
        assert_eq!(ws.tabs[1].sql, "SELECT 'é' FROM ord");
        draw(&mut ws, key(Key::Space, Modifiers::CTRL));
        draw(&mut ws, key(Key::ArrowDown, Modifiers::NONE));
        draw(&mut ws, key(Key::Enter, Modifiers::NONE));
        assert_eq!(ws.tabs[1].sql, "SELECT 'é' FROM \"order id\"");
        draw(&mut ws, vec![Event::Text("!".into())]);
        assert_eq!(ws.tabs[1].sql, "SELECT 'é' FROM \"order id\"!");
        assert!(ws.tabs[1].script.is_none());
        ws.tabs[1].wrap_lines = true;
        draw(&mut ws, vec![Event::Text(" ord".into())]);
        draw(&mut ws, key(Key::Space, Modifiers::CTRL));
        for _ in 0..12 {
            draw(&mut ws, vec![]);
        }
        let pos = draw(&mut ws, vec![])
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "\"orders\"" => Some(t.pos + egui::vec2(5.0, 5.0)),
                _ => None,
            })
            .unwrap();
        for pressed in [true, false] {
            draw(
                &mut ws,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(ws.tabs[1].sql.ends_with("\"orders\""));
    }

    #[test]
    fn keywords_are_sorted_for_binary_search() {
        let mut sorted = super::KEYWORDS.to_vec();
        sorted.sort();
        assert_eq!(sorted, super::KEYWORDS);
    }
}
