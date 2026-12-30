//! A read-only snapshot. A page refresh must not change the row being inspected.
use super::*;
use crate::db::Cell;
use serde_json::Value;

pub(crate) struct Row {
    title: String,
    fields: Vec<(String, Option<Cell>)>,
    pretty: Vec<Option<String>>,
    raw: bool,
    insert: Option<String>,
}

impl Row {
    pub fn capture(tab: &workspace::Tab, driver: Driver, r: usize) -> Option<Self> {
        if tab.is_query() {
            return Self::from_grid(tab.results.get(tab.shown)?, None, r, 0, None);
        }
        let target = match tab.table()? {
            (schema, name, RelKind::Table) if driver.filterable() => Some((driver, schema, name)),
            _ => None,
        };
        Self::from_grid(tab.page.as_ref()?, Some(&tab.edits), r, tab.offset, target)
    }

    fn from_grid(
        rs: &ResultSet,
        edits: Option<&grid::Edits>,
        r: usize,
        offset: usize,
        target: Option<(Driver, &str, &str)>,
    ) -> Option<Self> {
        if r >= rs.rows.len() + edits.map_or(0, |e| e.inserted.len()) {
            return None;
        }
        let title = if r < rs.rows.len() { format!("Row {}", offset + r + 1) } else { "New row".into() };
        let values: Vec<_> = (0..rs.columns.len()).map(|c| grid::cell_at(rs, edits, r, c).cloned()).collect();
        let pretty = values.iter().map(|v| pretty_json(v.as_ref())).collect();
        let insert = target.and_then(|(driver, schema, name)| {
            let changes = grid::Edits { inserted: vec![values.clone()], ..Default::default() };
            workspace::build_commit(driver, schema, name, rs, &[], &changes).ok()?.pop().map(|sql| format!("{sql};"))
        });
        let fields = rs.columns.iter().cloned().zip(values).collect();
        Some(Self { title, fields, pretty, raw: false, insert })
    }

    fn json(&self) -> String {
        let mut object = serde_json::Map::new();
        for (name, cell) in &self.fields {
            // A column left at its database default has no value yet.
            let Some(cell) = cell else { continue };
            let value = match cell {
                Cell::Null => Value::Null,
                Cell::Int(n) => Value::from(*n),
                Cell::Real(n) if n.is_finite() => Value::from(*n),
                _ => Value::String(cell.display_exact()),
            };
            // A join may return several columns with the same alias.
            let mut key = name.clone();
            let mut i = 2;
            while object.contains_key(&key) {
                key = format!("{name} ({i})");
                i += 1;
            }
            object.insert(key, value);
        }
        Value::Object(object).to_string()
    }

    pub fn show(&mut self, ctx: &egui::Context, pal: &Palette) -> bool {
        let mut keep = true;
        modal(ctx, pal, "row-inspector", 580.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&self.title).strong().size(16.0));
                if self.pretty.iter().any(Option::is_some) {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.checkbox(&mut self.raw, "Raw JSON");
                    });
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().max_height(ctx.screen_rect().height() * 0.6).show(ui, |ui| {
                for ((name, cell), pretty) in self.fields.iter().zip(&self.pretty) {
                    ui.label(RichText::new(name).strong().color(pal.dim));
                    let value = match cell {
                        None => RichText::new("DEFAULT").italics().color(pal.dim),
                        Some(Cell::Null) => RichText::new("NULL").italics().color(pal.dim),
                        Some(Cell::Text(s)) if s.is_empty() => RichText::new("Empty string").italics().color(pal.dim),
                        Some(Cell::Text(s)) => RichText::new(if self.raw { s } else { pretty.as_ref().unwrap_or(s) }),
                        Some(v) => RichText::new(v.display_exact()),
                    };
                    ui.add(egui::Label::new(value.monospace()).wrap().selectable(true));
                    ui.add_space(6.0);
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                if soft_button(ui, pal, "Copy row as JSON").clicked() {
                    ctx.copy_text(self.json());
                }
                if let Some(sql) = &self.insert {
                    if soft_button(ui, pal, "Copy INSERT").clicked() {
                        ctx.copy_text(sql.clone());
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    keep = !accent_button(ui, pal, "Done").clicked();
                });
            });
        });
        keep
    }
}

fn pretty_json(cell: Option<&Cell>) -> Option<String> {
    let Cell::Text(text) = cell? else { return None };
    if !text.trim_start().starts_with(['{', '[']) {
        return None;
    }
    serde_json::to_string_pretty(&serde_json::from_str::<Value>(text).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_inspector_preserves_duplicate_names_exact_values_and_json_text() {
        let text = r#"{"a":[1,null]}"#;
        let rs = ResultSet {
            columns: vec!["id".into(), "id".into(), "doc".into(), "bytes".into(), "empty".into()],
            rows: vec![vec![
                Cell::Int(42),
                Cell::Null,
                Cell::Text(text.into()),
                Cell::Blob(vec![0xff; 35]),
                Cell::Text(String::new()),
            ]],
            ..Default::default()
        };
        let row = Row::from_grid(&rs, None, 0, 0, None).unwrap();
        assert!(row.insert.is_none());
        assert!(row.pretty[2].as_ref().unwrap().contains("\n    null"));
        let obj: Value = serde_json::from_str(&row.json()).unwrap();
        assert_eq!(obj["id"], 42);
        assert_eq!(obj.get("id (2)"), Some(&Value::Null));
        assert_eq!(obj["doc"], text);
        assert_eq!(obj["empty"], "");
        assert_eq!(obj["bytes"], format!("X'{}'", "FF".repeat(35)));
        assert!(Row::from_grid(&rs, None, 1, 0, None).is_none());
    }

    #[test]
    fn copy_uses_pending_edits_and_omits_database_defaults() {
        let rs = ResultSet {
            columns: vec!["id".into(), "name".into()],
            rows: vec![vec![Cell::Int(1), Cell::Text("before".into())]],
            ..Default::default()
        };
        let mut edits = grid::Edits::default();
        edits.changed.insert((0, 1), Cell::Text("O'Brien".into()));
        edits.inserted.push(vec![None, Some(Cell::Null)]);
        let target = Some((Driver::Sqlite, "main", "order"));
        let row = Row::from_grid(&rs, Some(&edits), 0, 300, target).unwrap();
        assert_eq!(row.title, "Row 301");
        assert_eq!(row.insert.unwrap(), r#"INSERT INTO "order" ("id", "name") VALUES (1, 'O''Brien');"#);
        let new = Row::from_grid(&rs, Some(&edits), 1, 300, target).unwrap();
        assert_eq!(new.json(), r#"{"name":null}"#);
        assert_eq!(new.insert.unwrap(), r#"INSERT INTO "order" ("name") VALUES (NULL);"#);
        assert_eq!(edits.count(), 2);
    }
}
