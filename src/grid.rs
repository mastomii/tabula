// The data grid: virtual-scrolled rows, resizable columns, cell selection, keyboard moves,
// inline editing with pending changes (edited / inserted / deleted rows are tinted until
// they are committed), and a right-click menu.

use std::collections::{BTreeMap, BTreeSet};

use egui::{Align, Color32, RichText};
use egui_extras::{Column, TableBuilder};

use crate::db::Cell;
use crate::driver::{Driver, ResultSet, TableInfo};
use crate::theme::Palette;

#[derive(Default)]
pub struct GridState {
    /// (display row, column)
    pub sel: Option<(usize, usize)>,
    pub editing: Option<Editing>,
    scroll_to: Option<usize>,
    hidden: BTreeSet<usize>,
    frozen: Option<usize>,
    schema: Option<egui::Id>,
}

impl GridState {
    // Selection, edits and sorting always use physical result-set indexes.
    fn visible_columns(&mut self, columns: &[String]) -> Vec<usize> {
        let schema = egui::Id::new(columns);
        if self.schema != Some(schema) {
            self.schema = Some(schema);
            self.hidden.clear();
            self.frozen = None;
        }
        self.frozen
            .into_iter()
            .chain((0..columns.len()).filter(|c| Some(*c) != self.frozen && !self.hidden.contains(c)))
            .collect()
    }

    fn can_hide(&self, ncol: usize) -> bool {
        self.editing.is_none() && self.hidden.len() + 1 < ncol
    }

    fn hide(&mut self, c: usize, ncol: usize) {
        if c >= ncol || !self.can_hide(ncol) {
            return;
        }
        self.hidden.insert(c);
        if self.frozen == Some(c) {
            self.frozen = None;
        }
        if let Some((r, selected)) = self.sel {
            if selected == c {
                let next = (c + 1..ncol).chain((0..c).rev()).find(|i| !self.hidden.contains(i));
                self.sel = next.map(|i| (r, i));
            }
        }
    }

    fn column_menu(&mut self, ui: &mut egui::Ui, columns: &[String]) {
        ui.set_min_width(160.0);
        ui.set_max_width(320.0);
        let can_reset = self.editing.is_none() && !self.hidden.is_empty();
        if ui.add_enabled(can_reset, egui::Button::new("Show all columns")).clicked() {
            self.hidden.clear();
        }
        ui.separator();
        egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
            for (c, name) in columns.iter().enumerate() {
                let mut shown = !self.hidden.contains(&c);
                let enabled = if shown { self.can_hide(columns.len()) } else { self.editing.is_none() };
                if ui.add_enabled(enabled, egui::Checkbox::new(&mut shown, name)).changed() {
                    if shown {
                        self.hidden.remove(&c);
                    } else {
                        self.hide(c, columns.len());
                    }
                }
            }
        });
    }
}

#[cfg_attr(test, derive(Default))]
pub struct Editing {
    pub row: usize,
    pub col: usize,
    pub text: String,
    focus: bool,
}

/// Changes not yet written to the database.
#[derive(Default, Clone)]
pub struct Edits {
    pub changed: BTreeMap<(usize, usize), Cell>,
    pub deleted: BTreeSet<usize>,
    /// New rows; `None` means "leave to the column default".
    pub inserted: Vec<Vec<Option<Cell>>>,
}

impl Edits {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.deleted.is_empty() && self.inserted.is_empty()
    }
    pub fn count(&self) -> usize {
        let rows: BTreeSet<usize> = self.changed.keys().map(|k| k.0).collect();
        rows.len() + self.deleted.len() + self.inserted.len()
    }
    pub fn clear(&mut self) {
        *self = Edits::default();
    }
}

pub struct GridOpts<'a> {
    pub id: egui::Id,
    pub editable: bool,
    pub row_offset: usize,
    pub font: f32,
    pub compact: bool,
    pub sort: &'a [(usize, bool)],
    pub multi_sort: bool,
    pub meta: Option<(Driver, &'a TableInfo)>,
}

pub enum GridEvent {
    Related(String, Cell),
    Inspect(usize),
    Sort(usize, bool),
    Status(String),
}

enum Act {
    Copy(String),
    Edit(usize, usize),
    Set(usize, usize, Cell),
    ToggleDelete(usize),
    Duplicate(usize),
}

pub fn show(
    ui: &mut egui::Ui,
    pal: &Palette,
    rs: &ResultSet,
    opts: GridOpts,
    state: &mut GridState,
    mut edits: Option<&mut Edits>,
) -> Vec<GridEvent> {
    let mut events = Vec::new();
    let ncol = rs.columns.len();
    let base_rows = rs.rows.len();
    let new_rows = edits.as_ref().map(|e| e.inserted.len()).unwrap_or(0);
    let nrows = base_rows + new_rows;
    let editable = opts.editable && edits.is_some();
    let font = egui::FontId::proportional(opts.font);
    // Cells touch (no item spacing), so the row height is the full row pitch.
    let row_h = if opts.compact {
        (opts.font * 1.9).round().max(24.0)
    } else {
        (opts.font * 2.45).round().max(28.0)
    };
    let header_h = row_h + 2.0;
    // Grid lines and the selection frame are filled rectangles on whole device pixels,
    // so every side comes out the same width at any display scale.
    let ppp = ui.ctx().pixels_per_point();
    let px = 1.0 / ppp;
    let snap = move |v: f32| (v * ppp).round() / ppp;
    let line = pal.border;
    let grid_lines = move |p: &egui::Painter, r: egui::Rect| {
        let (l, t, rt, b) = (snap(r.left()), snap(r.top()), snap(r.right()), snap(r.bottom()));
        p.rect_filled(egui::Rect::from_min_max(egui::pos2(rt - px, t), egui::pos2(rt, b)), 0.0, line);
        p.rect_filled(egui::Rect::from_min_max(egui::pos2(l, b - px), egui::pos2(rt, b)), 0.0, line);
    };
    // The part of a cell inside its lines (its own right/bottom line, the neighbours'
    // lines lie outside it).
    let interior = move |r: egui::Rect| {
        egui::Rect::from_min_max(
            egui::pos2(snap(r.left()), snap(r.top())),
            egui::pos2(snap(r.right()) - px, snap(r.bottom()) - px),
        )
    };
    let frame_w = (1.5 * ppp).round().max(2.0) / ppp;
    let cell_frame = move |p: &egui::Painter, r: egui::Rect, color: egui::Color32| {
        let i = interior(r);
        let w = frame_w;
        for band in [
            egui::Rect::from_min_max(i.min, egui::pos2(i.right(), i.top() + w)),
            egui::Rect::from_min_max(egui::pos2(i.left(), i.bottom() - w), i.max),
            egui::Rect::from_min_max(egui::pos2(i.left(), i.top() + w), egui::pos2(i.left() + w, i.bottom() - w)),
            egui::Rect::from_min_max(egui::pos2(i.right() - w, i.top() + w), egui::pos2(i.right(), i.bottom() - w)),
        ] {
            p.rect_filled(band, 0.0, color);
        }
    };

    let visible = state.visible_columns(&rs.columns);
    if visible.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(RichText::new("No columns").color(pal.faint));
        });
        return events;
    }

    // Keep the selection inside the grid.
    if let Some((r, c)) = state.sel {
        if r >= nrows || c >= ncol {
            state.sel = None;
        }
    }

    keyboard(ui, rs, state, &mut edits, editable, nrows, &visible, &mut events);

    // Column widths from the header and the first rows.
    let char_w = opts.font * 0.56;
    let widths: Vec<f32> = visible
        .iter()
        .map(|&c| {
            let mut chars = rs.columns[c].chars().count() + 3;
            for row in rs.rows.iter().take(60) {
                if let Some(cell) = row.get(c) {
                    chars = chars.max(cell.display().chars().count().min(48));
                }
            }
            (chars as f32 * char_w + 30.0).clamp(72.0, 360.0)
        })
        .collect();
    let num_w = ((nrows + opts.row_offset).max(1).to_string().len() as f32 * char_w + 22.0).max(44.0);
    let frozen = state.frozen;
    let viewport = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    let frozen_w = widths[0].min((viewport.width() * 0.4).max(44.0));
    // Keep the table's virtual rows and vertical clipping. Only the two fixed cells
    // use their viewport x instead of the scroll area's translated x.
    let fixed_cell = |ui: &mut egui::Ui, column: Option<usize>| {
        if frozen.is_none() || (column.is_some() && column != frozen) {
            return None;
        }
        let mut rect = ui.max_rect();
        rect.min.x = viewport.left() + if column.is_some() { num_w } else { 0.0 };
        rect.max.x = rect.min.x + if column.is_some() { frozen_w } else { num_w };
        let mut clip = rect.intersect(viewport);
        clip.min.y = clip.min.y.max(ui.clip_rect().top());
        clip.max.y = clip.max.y.min(ui.clip_rect().bottom());
        let mut fixed = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        fixed.set_clip_rect(clip);
        Some(fixed)
    };

    let mut acts: Vec<Act> = Vec::new();
    let mut commit_edit: Option<(usize, usize, String)> = None;
    let mut cancel_edit = false;
    let scroll_to = state.scroll_to.take();

    egui::ScrollArea::horizontal().id_salt(opts.id.with("hscroll")).auto_shrink([false, false]).show(ui, |ui| {
        ui.push_id(opts.id, |ui| {
            // Header band across the whole visible width, with a hairline below it.
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            let clip = ui.clip_rect();
            let top = ui.max_rect().top();
            let band = egui::Rect::from_min_max(egui::pos2(clip.left(), top), egui::pos2(clip.right(), top + header_h));
            ui.painter().rect_filled(band, 0.0, pal.header);
            ui.painter().rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(clip.left(), snap(band.bottom()) - px),
                    egui::pos2(clip.right(), snap(band.bottom())),
                ),
                0.0,
                line,
            );
            if frozen.is_some() {
                // Clip both painting and hit testing, including column resize handles.
                let mut scroll_clip = clip;
                scroll_clip.min.x = viewport.left() + num_w + frozen_w;
                ui.set_clip_rect(scroll_clip);
            }
            let mut tb = TableBuilder::new(ui)
                .id_salt((&visible, frozen))
                .striped(false)
                .resizable(true)
                .cell_layout(egui::Layout::left_to_right(Align::Center))
                .sense(egui::Sense::click())
                .min_scrolled_height(0.0)
                .max_scroll_height(f32::INFINITY)
                .auto_shrink([false, false])
                .column(Column::exact(num_w).resizable(false));
            for (&c, &w) in visible.iter().zip(&widths) {
                tb = tb.column(if frozen == Some(c) {
                    Column::exact(frozen_w).resizable(false)
                } else {
                    Column::initial(w).at_least(44.0).clip(true)
                });
            }
            if let Some(r) = scroll_to {
                tb = tb.scroll_to_row(r, None);
            }
            tb.header(header_h, |mut header| {
                header.col(|ui| {
                    let mut fixed = fixed_cell(ui, None);
                    let ui = fixed.as_mut().unwrap_or(ui);
                    grid_lines(ui.painter(), ui.max_rect());
                    ui.spacing_mut().interact_size.y = header_h - 4.0;
                    ui.spacing_mut().button_padding = egui::vec2(5.0, 2.0);
                    let color = if state.hidden.is_empty() { pal.dim } else { pal.accent };
                    ui.add_space(5.0);
                    ui.menu_button(RichText::new("☰").color(color), |ui| state.column_menu(ui, &rs.columns))
                        .response
                        .on_hover_text("Show or hide columns");
                });
                for &c in &visible {
                    header.col(|ui| {
                        let mut fixed = fixed_cell(ui, Some(c));
                        let ui = fixed.as_mut().unwrap_or(ui);
                        let cell = ui.max_rect();
                        let hit = crate::widgets::hand(ui.interact(cell, opts.id.with(("hdr", c)), egui::Sense::click()));
                        if hit.hovered() {
                            ui.painter().rect_filled(cell, 0.0, pal.hover);
                        }
                        grid_lines(ui.painter(), cell);
                        if frozen == Some(c) {
                            ui.painter().rect_filled(
                                egui::Rect::from_min_max(cell.left_bottom() - egui::vec2(0.0, 2.0), cell.max),
                                0.0,
                                pal.accent,
                            );
                        }
                        if let Some((rank, (_, asc))) = opts.sort.iter().enumerate().find(|(_, (i, _))| *i == c) {
                            let arrow = if *asc { "▲" } else { "▼" };
                            let marker = if opts.sort.len() > 1 {
                                format!("{arrow}{}", rank + 1)
                            } else {
                                arrow.to_owned()
                            };
                            let rect = ui.painter().text(
                                cell.right_center() - egui::vec2(5.0, 0.0),
                                egui::Align2::RIGHT_CENTER,
                                marker,
                                egui::FontId::proportional((opts.font - 2.0).max(10.0)),
                                pal.accent,
                            );
                            let mut label = cell;
                            label.max.x = rect.left() - 3.0;
                            ui.set_clip_rect(ui.clip_rect().intersect(label));
                            ui.set_max_width(label.width().max(0.0));
                        }
                        let meta = opts.meta.and_then(|(_, m)| m.columns.iter().find(|x| x.name == rs.columns[c]));
                        ui.add_space(10.0);
                        match meta {
                            Some(m) if m.pk => {
                                ui.label(RichText::new("🔑").size(opts.font - 2.0).color(pal.amber));
                                ui.add_space(7.0);
                            }
                            Some(m) => {
                                ui.label(RichText::new(type_glyph(&m.ty)).size(opts.font - 1.0).color(pal.faint));
                                ui.add_space(7.0);
                            }
                            None => {}
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(&rs.columns[c]).font(font.clone()).color(if hit.hovered() {
                                    pal.text
                                } else {
                                    pal.dim
                                }),
                            )
                            .truncate()
                            .selectable(false),
                        );
                        let hint = if opts.multi_sort { "Click to sort · Shift+click to combine" } else { "Click to sort" };
                        let hit = if let Some(m) = meta {
                            hit.on_hover_text(format!(
                                "{}  {}{}{}\n{hint}",
                                m.name,
                                m.ty,
                                if m.nullable { "" } else { "  NOT NULL" },
                                m.default.as_ref().map(|d| format!("  DEFAULT {}", d)).unwrap_or_default()
                            ))
                        } else {
                            hit.on_hover_text(hint)
                        };
                        if hit.clicked() {
                            events.push(GridEvent::Sort(c, opts.multi_sort && ui.input(|i| i.modifiers.shift)));
                        }
                        hit.context_menu(|ui| {
                            let label = if frozen == Some(c) { "Unfreeze column" } else { "Freeze column" };
                            if ui.add_enabled(state.editing.is_none(), egui::Button::new(label)).clicked() {
                                state.frozen = (frozen != Some(c)).then_some(c);
                                ui.close_menu();
                            }
                            if ui.add_enabled(state.can_hide(ncol), egui::Button::new("Hide column")).clicked() {
                                state.hide(c, ncol);
                                ui.close_menu();
                            }
                            ui.menu_button("Columns", |ui| state.column_menu(ui, &rs.columns));
                        });
                    });
                }
            })
            .body(|body| {
                body.rows(row_h, nrows, |mut row| {
                    let r = row.index();
                    let is_new = r >= base_rows;
                    let is_deleted = !is_new && edits.as_ref().map(|e| e.deleted.contains(&r)).unwrap_or(false);
                    let selected = state.sel.map(|s| s.0) == Some(r);
                    row.set_selected(selected);
                    row.col(|ui| {
                        let mut fixed = fixed_cell(ui, None);
                        let ui = fixed.as_mut().unwrap_or(ui);
                        let cell_rect = ui.max_rect();
                        if selected && frozen.is_some() {
                            ui.painter().rect_filled(cell_rect, 0.0, pal.selection);
                        }
                        if is_deleted {
                            ui.painter().rect_filled(cell_rect, 0.0, pal.red.gamma_multiply(0.22));
                        } else if is_new {
                            ui.painter().rect_filled(cell_rect, 0.0, pal.green.gamma_multiply(0.16));
                        }
                        let (label, color) = if is_new {
                            ("+".to_string(), pal.green)
                        } else {
                            ((opts.row_offset + r + 1).to_string(), pal.faint)
                        };
                        grid_lines(ui.painter(), cell_rect);
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(label).font(egui::FontId::proportional(opts.font - 1.5)).color(color),
                            );
                        });
                    });
                    for &c in &visible {
                        let mut fixed_response = None;
                        let (_, resp) = row.col(|ui| {
                            let mut fixed = fixed_cell(ui, Some(c));
                            let ui = fixed.as_mut().unwrap_or(ui);
                            let cell_rect = ui.max_rect();
                            if frozen == Some(c) {
                                fixed_response =
                                    Some(ui.interact(cell_rect, opts.id.with(("fixed", r, c)), egui::Sense::click()));
                                if selected {
                                    ui.painter().rect_filled(cell_rect, 0.0, pal.selection);
                                }
                            }
                            let changed =
                                !is_new && edits.as_ref().map(|e| e.changed.contains_key(&(r, c))).unwrap_or(false);
                            if is_deleted {
                                ui.painter().rect_filled(cell_rect, 0.0, pal.red.gamma_multiply(0.22));
                            } else if is_new {
                                ui.painter().rect_filled(cell_rect, 0.0, pal.green.gamma_multiply(0.16));
                            } else if changed {
                                ui.painter().rect_filled(cell_rect, 0.0, pal.amber.gamma_multiply(0.24));
                            }
                            grid_lines(ui.painter(), cell_rect);
                            let editing_here =
                                state.editing.as_ref().map(|e| e.row == r && e.col == c).unwrap_or(false);
                            if editing_here {
                                // Same geometry as the selection frame: square, flush with the
                                // grid lines, text at the same x as when not editing.
                                ui.painter().rect_filled(interior(cell_rect), 0.0, pal.elevated);
                                let ed = state.editing.as_mut().unwrap();
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut ed.text)
                                        .font(font.clone())
                                        .frame(false)
                                        .desired_width(f32::INFINITY)
                                        .margin(egui::vec2(10.0, 0.0)),
                                );
                                cell_frame(ui.painter(), cell_rect, pal.accent);
                                if ed.focus {
                                    resp.request_focus();
                                    ed.focus = false;
                                }
                                if frozen.is_some() && frozen != Some(c) {
                                    // The outer ScrollArea knows only its full width, not the fixed band.
                                    let mut target = cell_rect;
                                    target.min.x -= num_w + frozen_w;
                                    ui.scroll_to_rect(target, None);
                                }
                                if resp.lost_focus() {
                                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                        cancel_edit = true;
                                    } else {
                                        commit_edit = Some((r, c, ed.text.clone()));
                                    }
                                }
                                return;
                            }
                            let rich = match cell_at(rs, edits.as_deref(), r, c) {
                                None => RichText::new("DEFAULT").italics().color(pal.faint),
                                Some(Cell::Null) => RichText::new("NULL").italics().color(pal.faint),
                                Some(cell) => {
                                    let mut s = cell.display();
                                    if s.len() > 400 {
                                        let cut = s.char_indices().nth(400).map(|x| x.0).unwrap_or(s.len());
                                        s.truncate(cut);
                                        s.push('…');
                                    }
                                    let s = s.replace(['\n', '\r'], " ");
                                    let color = if cell.is_number() { pal.text } else { pal.text.gamma_multiply(0.92) };
                                    let mut t = RichText::new(s).color(color);
                                    if is_deleted {
                                        t = t.strikethrough();
                                    }
                                    t
                                }
                            };
                            ui.add_space(10.0);
                            ui.add(egui::Label::new(rich.font(font.clone())).truncate().selectable(false));
                            if state.sel == Some((r, c)) {
                                cell_frame(ui.painter(), cell_rect, pal.accent);
                            }
                        });
                        let resp = fixed_response.unwrap_or(resp);
                        if resp.clicked() || resp.secondary_clicked() {
                            state.sel = Some((r, c));
                        }
                        if resp.double_clicked() && editable && !is_deleted {
                            acts.push(Act::Edit(r, c));
                        }
                        resp.context_menu(|ui| {
                            ui.set_min_width(170.0);
                            if ui.button("Inspect row    Space").clicked() {
                                events.push(GridEvent::Inspect(r));
                                ui.close_menu();
                            }
                            if let Some((driver, info)) = opts.meta {
                                let name = &rs.columns[c];
                                if let Some((table, key)) = info.references.get(name) {
                                    if let Some(value) = cell_at(rs, edits.as_deref(), r, c)
                                        .filter(|v| crate::workspace::can_follow(driver, v))
                                    {
                                        if ui
                                            .button("Go to related row")
                                            .on_hover_text(format!("{table} ({key})"))
                                            .clicked()
                                        {
                                            events.push(GridEvent::Related(name.clone(), value.clone()));
                                            ui.close_menu();
                                        }
                                    }
                                }
                            }
                            if ui.button("Copy value").clicked() {
                                let text = cell_at(rs, edits.as_deref(), r, c)
                                    .filter(|v| !v.is_null())
                                    .map(Cell::display_exact)
                                    .unwrap_or_default();
                                acts.push(Act::Copy(text));
                                ui.close_menu();
                            }
                            if ui.button("Copy row (tab-separated)").clicked() {
                                let line: Vec<String> = (0..ncol)
                                    .map(|k| {
                                        cell_at(rs, edits.as_deref(), r, k)
                                            .map(|v| if v.is_null() { String::new() } else { v.display_exact() })
                                            .unwrap_or_default()
                                    })
                                    .collect();
                                acts.push(Act::Copy(line.join("\t")));
                                ui.close_menu();
                            }
                            if ui.button("Copy column name").clicked() {
                                acts.push(Act::Copy(rs.columns[c].clone()));
                                ui.close_menu();
                            }
                            if editable {
                                ui.separator();
                                if !is_deleted && ui.button("Edit cell").clicked() {
                                    acts.push(Act::Edit(r, c));
                                    ui.close_menu();
                                }
                                if !is_deleted && ui.button("Set NULL").clicked() {
                                    acts.push(Act::Set(r, c, Cell::Null));
                                    ui.close_menu();
                                }
                                if !is_deleted && ui.button("Set empty string").clicked() {
                                    acts.push(Act::Set(r, c, Cell::Text(String::new())));
                                    ui.close_menu();
                                }
                                if ui.button("Duplicate row").clicked() {
                                    acts.push(Act::Duplicate(r));
                                    ui.close_menu();
                                }
                                let label = if is_deleted { "Undo delete" } else { "Delete row" };
                                if ui.button(label).clicked() {
                                    acts.push(Act::ToggleDelete(r));
                                    ui.close_menu();
                                }
                            }
                        });
                    }
                });
            });
        });
    });

    if cancel_edit {
        state.editing = None;
    }
    if let Some((r, c, text)) = commit_edit {
        state.editing = None;
        if let Some(e) = edits.as_mut() {
            set_value(e, rs, r, c, Cell::Text(text));
        }
    }
    for act in acts {
        match act {
            Act::Copy(s) => {
                ui.ctx().copy_text(s);
                events.push(GridEvent::Status("Copied to clipboard".into()));
            }
            Act::Edit(r, c) => start_edit(state, &edits, rs, r, c),
            Act::Set(r, c, v) => {
                if let Some(e) = edits.as_mut() {
                    set_value(e, rs, r, c, v);
                }
            }
            Act::ToggleDelete(r) => {
                if let Some(e) = edits.as_mut() {
                    toggle_delete(e, base_rows, r);
                }
            }
            Act::Duplicate(r) => {
                if let Some(e) = edits.as_mut() {
                    let row: Vec<Option<Cell>> = (0..ncol).map(|c| cell_at(rs, Some(e), r, c).cloned()).collect();
                    e.inserted.push(row);
                    state.sel = Some((base_rows + e.inserted.len() - 1, visible[0]));
                    state.scroll_to = state.sel.map(|s| s.0);
                }
            }
        }
    }
    events
}

/// Keep a cell edit that is still open (e.g. when Ctrl+S is pressed while typing).
pub fn finish_edit(state: &mut GridState, edits: &mut Edits, rs: &ResultSet) {
    if let Some(ed) = state.editing.take() {
        set_value(edits, rs, ed.row, ed.col, Cell::Text(ed.text));
    }
}

/// Append an empty row and start editing its first cell.
pub fn add_row(state: &mut GridState, edits: &mut Edits, rs: &ResultSet) {
    edits.inserted.push(vec![None; rs.columns.len()]);
    let r = rs.rows.len() + edits.inserted.len() - 1;
    state.sel = state.visible_columns(&rs.columns).first().map(|&c| (r, c));
    state.scroll_to = Some(r);
}

/// Mark (or unmark) the selected row for deletion.
pub fn delete_selected(state: &mut GridState, edits: &mut Edits, rs: &ResultSet) -> bool {
    match state.sel {
        Some((r, _)) => {
            toggle_delete(edits, rs.rows.len(), r);
            true
        }
        None => false,
    }
}

fn start_edit(state: &mut GridState, edits: &Option<&mut Edits>, rs: &ResultSet, r: usize, c: usize) {
    let text = match cell_at(rs, edits.as_deref(), r, c) {
        Some(Cell::Null) | None => String::new(),
        Some(Cell::Blob(_)) => return,
        Some(v) => v.display_exact(),
    };
    state.sel = Some((r, c));
    state.editing = Some(Editing { row: r, col: c, text, focus: true });
}

fn set_value(e: &mut Edits, rs: &ResultSet, r: usize, c: usize, v: Cell) {
    let base = rs.rows.len();
    if r < base {
        let original = &rs.rows[r][c];
        let same = match (&v, original) {
            (Cell::Null, Cell::Null) => true,
            (Cell::Null, _) | (_, Cell::Null) => false,
            (a, b) => a.display_exact() == b.display_exact(),
        };
        if same {
            e.changed.remove(&(r, c));
        } else {
            e.changed.insert((r, c), v);
        }
    } else if let Some(row) = e.inserted.get_mut(r - base) {
        row[c] = Some(v);
    }
}

fn toggle_delete(e: &mut Edits, base: usize, r: usize) {
    if r >= base {
        if r - base < e.inserted.len() {
            e.inserted.remove(r - base);
        }
    } else if !e.deleted.remove(&r) {
        e.deleted.insert(r);
    }
}

#[allow(clippy::too_many_arguments)]
fn keyboard(
    ui: &mut egui::Ui,
    rs: &ResultSet,
    state: &mut GridState,
    edits: &mut Option<&mut Edits>,
    editable: bool,
    nrows: usize,
    visible: &[usize],
    events: &mut Vec<GridEvent>,
) {
    // Only when nothing else (a text field) has keyboard focus.
    if !ui.is_enabled() || state.editing.is_some() || ui.ctx().memory(|m| m.focused().is_some() || m.any_popup_open()) {
        return;
    }
    let Some((r, c)) = state.sel else { return };
    if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space)) {
        events.push(GridEvent::Inspect(r));
        return;
    }
    let (up, down, left, right, enter, del, copy, tab) = ui.input(|i| {
        (
            i.key_pressed(egui::Key::ArrowUp),
            i.key_pressed(egui::Key::ArrowDown),
            i.key_pressed(egui::Key::ArrowLeft),
            i.key_pressed(egui::Key::ArrowRight),
            i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::F2),
            i.key_pressed(egui::Key::Delete),
            i.events.iter().any(|e| matches!(e, egui::Event::Copy)),
            i.key_pressed(egui::Key::Tab),
        )
    });
    let mut nr = r;
    let mut nc = c;
    if up && r > 0 {
        nr = r - 1;
    }
    if down && r + 1 < nrows {
        nr = r + 1;
    }
    if left || right || tab {
        if let Some(index) = visible.iter().position(|&i| i == c) {
            let next = if left { index.saturating_sub(1) } else { index + 1 };
            nc = visible.get(next).copied().unwrap_or(c);
        }
    }
    if (nr, nc) != (r, c) {
        state.sel = Some((nr, nc));
        if nr != r {
            state.scroll_to = Some(nr);
        }
    }
    if enter && editable {
        start_edit(state, edits, rs, r, c);
    }
    if del && editable {
        if let Some(e) = edits.as_mut() {
            toggle_delete(e, rs.rows.len(), r);
        }
    }
    if copy {
        let text = match cell_at(rs, edits.as_deref(), r, c) {
            Some(Cell::Null) | None => String::new(),
            Some(v) => v.display_exact(),
        };
        ui.ctx().copy_text(text);
        events.push(GridEvent::Status("Copied cell value".into()));
    }
}

/// The value a cell shows: a pending edit, else the loaded value; `None` for a new row's
/// column left at its default.
pub(crate) fn cell_at<'a>(rs: &'a ResultSet, edits: Option<&'a Edits>, r: usize, c: usize) -> Option<&'a Cell> {
    let base = rs.rows.len();
    if r < base {
        edits.and_then(|e| e.changed.get(&(r, c))).or_else(|| rs.rows[r].get(c))
    } else {
        edits.and_then(|e| e.inserted.get(r - base)).and_then(|row| row.get(c)).and_then(|v| v.as_ref())
    }
}

fn csv_field(s: &str) -> String {
    if s.is_empty() || s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Keep NULL unquoted and quote an empty string so they can round-trip distinctly.
pub fn write_csv(
    out: &mut impl std::io::Write,
    rs: &ResultSet,
    header: bool,
    mut before_row: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<()> {
    if header {
        write!(out, "{}\r\n", rs.columns.iter().map(|c| csv_field(c)).collect::<Vec<_>>().join(","))?;
    }
    for row in &rs.rows {
        before_row()?;
        for (i, cell) in row.iter().enumerate() {
            if i != 0 {
                out.write_all(b",")?;
            }
            if !cell.is_null() {
                out.write_all(csv_field(&cell.display_exact()).as_bytes())?;
            }
        }
        out.write_all(b"\r\n")?;
    }
    Ok(())
}

#[cfg(test)]
pub fn to_csv(rs: &ResultSet) -> String {
    let mut out = Vec::new();
    write_csv(&mut out, rs, true, || Ok(())).unwrap();
    String::from_utf8(out).unwrap()
}

#[allow(dead_code)]
pub fn tint(c: Color32, a: f32) -> Color32 {
    c.gamma_multiply(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frozen_cells_stay_aligned_and_receive_clicks_after_horizontal_scroll() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("frozen-grid");
        let rs = ResultSet {
            columns: (0..10).map(|i| format!("field{i}")).collect(),
            rows: vec![(0..10).map(Cell::Int).collect()],
            ..Default::default()
        };
        let mut state = GridState::default();
        state.visible_columns(&rs.columns);
        state.frozen = Some(3);
        let draw = |state: &mut GridState, offset: f32, events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 220.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let scroll_id = ui.make_persistent_id(egui::Id::new(id.with("hscroll")));
                    let mut scroll = egui::scroll_area::State::default();
                    scroll.offset.x = offset;
                    scroll.store(ctx, scroll_id);
                    let opts = GridOpts {
                        id,
                        editable: false,
                        row_offset: 0,
                        font: 13.0,
                        compact: false,
                        sort: &[],
                        multi_sort: false,
                        meta: None,
                    };
                    show(ui, &Palette::dark(), &rs, opts, state, None);
                });
            });
        };
        let header = |c: usize| ctx.read_response(id.with(("hdr", c))).unwrap();
        draw(&mut state, 0.0, vec![]);
        let fixed = header(3).rect;
        let moving = header(0).rect;
        draw(&mut state, 120.0, vec![]);
        // egui swaps current and previous widget rectangles at the end of each pass.
        // Settle the scrolled layout before reading hit targets between frames.
        draw(&mut state, 120.0, vec![]);
        assert_eq!(header(3).rect, fixed);
        assert!(header(0).rect.left() < moving.left());
        let cell = ctx.read_response(id.with(("fixed", 0usize, 3usize))).unwrap();
        assert_eq!(cell.rect.x_range(), fixed.x_range());
        let pos = cell.rect.center();
        for pressed in [true, false] {
            let event = egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            draw(&mut state, 120.0, vec![egui::Event::PointerMoved(pos), event]);
        }
        assert_eq!(state.sel, Some((0, 3)));
        draw(
            &mut state,
            120.0,
            vec![egui::Event::Key {
                key: egui::Key::ArrowRight,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(state.sel, Some((0, 0)));
        state.hide(3, 10);
        assert_eq!(state.frozen, None);
        assert_eq!(state.visible_columns(&rs.columns), [0, 1, 2, 4, 5, 6, 7, 8, 9]);
        state.frozen = Some(2);
        assert!(state.visible_columns(&[]).is_empty());
        assert_eq!(state.frozen, None);
    }

    #[test]
    fn hiding_columns_keeps_a_visible_selection_and_resets_on_schema_change() {
        let columns = vec!["id".to_owned(), "name".to_owned(), "id".to_owned()];
        let mut state = GridState { sel: Some((5, 2)), ..Default::default() };
        assert_eq!(state.visible_columns(&columns), [0, 1, 2]);
        state.hide(0, 3);
        assert_eq!(state.sel, Some((5, 2)));
        state.hide(2, 3);
        state.hide(1, 3);
        assert_eq!(state.visible_columns(&columns), [1]);
        assert_eq!(state.sel, Some((5, 1)));
        let rs = ResultSet { columns, ..Default::default() };
        let mut edits = Edits::default();
        add_row(&mut state, &mut edits, &rs);
        assert_eq!(state.sel, Some((0, 1)));
        assert_eq!(edits.inserted[0].len(), 3);
        assert_eq!(state.visible_columns(&["key".into(), "value".into()]), [0, 1]);
    }

    #[test]
    fn keyboard_skips_hidden_columns_and_edits_the_original_cell() {
        let rs = ResultSet {
            columns: vec!["a".into(), "b".into(), "c".into()],
            rows: vec![vec![Cell::Int(10), Cell::Int(20), Cell::Int(30)]],
            ..Default::default()
        };
        let mut state = GridState { sel: Some((0, 0)), ..Default::default() };
        state.visible_columns(&rs.columns);
        state.hide(1, 3);
        let visible = state.visible_columns(&rs.columns);
        let mut edits = Edits::default();
        for (key, col) in
            [(egui::Key::ArrowRight, 2), (egui::Key::ArrowLeft, 0), (egui::Key::Tab, 2), (egui::Key::F2, 2)]
        {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
            let _ = egui::Context::default().run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    keyboard(ui, &rs, &mut state, &mut Some(&mut edits), true, 1, &visible, &mut Vec::new());
                });
            });
            assert_eq!(state.sel, Some((0, col)));
        }
        state.hide(2, 3);
        assert_eq!(state.visible_columns(&rs.columns), [0, 2]);
        let ed = state.editing.as_mut().unwrap();
        assert_eq!(ed.text, "30");
        ed.text = "31".into();
        finish_edit(&mut state, &mut edits, &rs);
        assert_eq!(edits.changed[&(0, 2)], Cell::Text("31".into()));
    }

    #[test]
    fn csv_quotes_when_needed() {
        let rs = ResultSet {
            columns: vec!["a".into(), "b".into()],
            rows: vec![vec![Cell::Text("x,y".into()), Cell::Null], vec![Cell::Int(3), Cell::Text("q\"".into())]],
            ..Default::default()
        };
        assert_eq!(to_csv(&rs), "a,b\r\n\"x,y\",\r\n3,\"q\"\"\"\r\n");
        let rs = ResultSet { rows: vec![vec![Cell::Null, Cell::Text(String::new())]], ..rs };
        assert_eq!(to_csv(&rs), "a,b\r\n,\"\"\r\n");
    }

    #[test]
    fn edits_revert_when_value_matches_original() {
        let rs = ResultSet { columns: vec!["a".into()], rows: vec![vec![Cell::Int(5)]], ..Default::default() };
        let mut e = Edits::default();
        set_value(&mut e, &rs, 0, 0, Cell::Text("6".into()));
        assert_eq!(e.count(), 1);
        set_value(&mut e, &rs, 0, 0, Cell::Text("5".into()));
        assert!(e.is_empty());
    }
}

/// A one-glyph hint of a column's type, for the header.
fn type_glyph(ty: &str) -> &'static str {
    let t = ty.to_ascii_lowercase();
    let has = |k: &[&str]| k.iter().any(|x| t.contains(x));
    if has(&["bool", "bit"]) {
        "◉"
    } else if has(&["int", "serial", "numeric", "decimal", "real", "double", "float", "money"]) {
        "#"
    } else if has(&["date", "time", "year", "interval"]) {
        "◷"
    } else if has(&["json"]) {
        "{}"
    } else if has(&["blob", "bytea", "binary"]) {
        "⬚"
    } else {
        "Aa"
    }
}
