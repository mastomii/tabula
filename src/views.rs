// The views inside the content card: the welcome page, a table (data and structure) and the
// query editor with its results.

use super::*;

/// The bar at the top of the card when there are no tabs: a breadcrumb.
pub(crate) fn crumb_bar(ui: &mut egui::Ui, pal: &Palette, parts: &[&str], sidebar_hidden: bool, cmds: &mut Vec<Cmd>) {
    let r = egui::Frame::none()
        .inner_margin(egui::Margin { left: 20.0, right: 14.0, top: 0.0, bottom: 0.0 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(TAB_BAR_H);
            let full = egui::Rect::from_min_size(
                ui.max_rect().min - egui::vec2(20.0, 0.0),
                egui::vec2(ui.available_width() + 32.0, TAB_BAR_H),
            );
            title_drag(ui, full, "drag-crumb");
            ui.horizontal_centered(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    window_buttons(ui, pal);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if sidebar_hidden && sidebar_toggle(ui, pal, true).clicked() {
                            cmds.push(Cmd::ToggleSidebar);
                        }
                        for (i, part) in parts.iter().enumerate() {
                            if i > 0 {
                                ui.label(RichText::new("/").size(13.5).color(pal.faint));
                            }
                            let last = i + 1 == parts.len();
                            ui.label(RichText::new(*part).size(13.5).color(if last { pal.text } else { pal.dim }));
                        }
                    });
                });
            });
        })
        .response
        .rect;
    ui.painter().hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0_f32, pal.border));
}

pub(crate) const TAB_BAR_H: f32 = 48.0;

/// The bar at the top of the card: where you are, then the open tabs.
pub(crate) fn tab_bar(ui: &mut egui::Ui, pal: &Palette, ws: &mut Workspace, sidebar_hidden: bool, cmds: &mut Vec<Cmd>) {
    let mut activate = None;
    let bar = egui::Frame::none().inner_margin(egui::Margin { left: 20.0, right: 12.0, top: 0.0, bottom: 0.0 }).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(TAB_BAR_H);
            let full = egui::Rect::from_min_size(
                ui.max_rect().min - egui::vec2(20.0, 0.0),
                egui::vec2(ui.available_width() + 32.0, TAB_BAR_H),
            );
            title_drag(ui, full, "drag-tabs");
            ui.horizontal_centered(|ui| {
                if sidebar_hidden && sidebar_toggle(ui, pal, true).clicked() {
                    cmds.push(Cmd::ToggleSidebar);
                }
                ui.label(RichText::new(&ws.cfg.name).size(13.5).color(pal.dim));
                ui.label(RichText::new("/").size(13.5).color(pal.faint));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    window_buttons(ui, pal);
                    ui.add_space(8.0);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        egui::ScrollArea::horizontal().id_salt("tabs").auto_shrink([false, true]).show(ui, |ui| {
                            ui.horizontal_centered(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for (i, tab) in ws.tabs.iter().enumerate() {
                                    let active = i == ws.active;
                                    let dirty = !tab.edits.is_empty() || tab.sql_dirty();
                                    let glyph = match &tab.kind {
                                        TabKind::Query => "›_",
                                        TabKind::Table { rel: RelKind::View, .. } => "◫",
                                        TabKind::Table { .. } => "▦",
                                    };
                                    let font = egui::FontId::proportional(13.0);
                                    let text_w = ui.fonts(|f| {
                                        f.layout_no_wrap(tab.title.clone(), font.clone(), pal.text).size().x
                                    });
                                    let w = (text_w + 64.0 + if dirty { 10.0 } else { 0.0 }).clamp(84.0, 240.0);
                                    // A new tab grows in from a narrow, faded start.
                                    let grow = motion::ease_out(
                                        motion::since_shown(ui.ctx(), egui::Id::new(("tab", tab.id))) / motion::SLOW,
                                    );
                                    let w = w * (0.55 + 0.45 * grow);
                                    let (rect, r) = ui.allocate_exact_size(egui::vec2(w, 30.0), egui::Sense::click());
                                    let mut r = hand(r);
                                    if let Some(file) = &tab.sql_file {
                                        r = r.on_hover_text(file.path.display().to_string());
                                    }
                                    ui.set_opacity(grow);
                                    let on = motion::toggle(ui.ctx(), r.id, active, motion::MEDIUM);
                                    let hot = motion::hover(ui, &r);
                                    ui.painter().rect_filled(rect, 8.0, pal.hover.gamma_multiply(hot * (1.0 - on)));
                                    ui.painter().rect_filled(rect, 8.0, pal.active.gamma_multiply(on));
                                    // Accent underline that widens from the centre on activation.
                                    if on > 0.0 {
                                        let half = (rect.width() / 2.0 - 12.0) * on;
                                        ui.painter().hline(
                                            (rect.center().x - half)..=(rect.center().x + half),
                                            rect.bottom() + 3.0,
                                            Stroke::new(2.0_f32, pal.accent.gamma_multiply(on)),
                                        );
                                    }
                                    ui.painter().text(
                                        egui::pos2(rect.left() + 12.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        glyph,
                                        egui::FontId::monospace(11.0),
                                        motion::mix(pal.faint, pal.accent, on),
                                    );
                                    let clip = egui::Rect::from_min_max(
                                        rect.min,
                                        egui::pos2(rect.right() - if dirty { 36.0 } else { 26.0 }, rect.bottom()),
                                    );
                                    let title = ui.painter().with_clip_rect(clip).text(
                                        egui::pos2(rect.left() + 32.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        &tab.title,
                                        font,
                                        motion::mix(motion::mix(pal.dim, pal.text, hot), pal.text, on),
                                    );
                                    if dirty {
                                        ui.painter().circle_filled(
                                            egui::pos2(title.right().min(clip.right()) + 7.0, rect.center().y),
                                            3.0,
                                            pal.amber,
                                        );
                                    }
                                    let close = egui::Rect::from_center_size(
                                        egui::pos2(rect.right() - 14.0, rect.center().y),
                                        egui::vec2(18.0, 18.0),
                                    );
                                    let cr = ui.interact(close, ui.id().with(("close", tab.id)), egui::Sense::click());
                                    ui.painter().rect_filled(
                                        close,
                                        5.0,
                                        pal.border_hi.gamma_multiply(motion::hover(ui, &cr)),
                                    );
                                    let cr = icon_action(ui, pal, cr, "Close tab");
                                    let show_x = if cr.has_focus() { 1.0 } else { hot.max(on).max(motion::hover(ui, &cr)) };
                                    if show_x > 0.0 {
                                        ui.painter().text(
                                            close.center(),
                                            Align2::CENTER_CENTER,
                                            "×",
                                            egui::FontId::proportional(14.0),
                                            pal.dim.gamma_multiply(show_x),
                                        );
                                    }
                                    if cr.clicked() || r.middle_clicked() {
                                        cmds.push(Cmd::CloseTab(i));
                                    } else if r.clicked() {
                                        activate = Some(i);
                                    }
                                }
                                ui.set_opacity(1.0);
                                ui.add_space(2.0);
                                if small_icon(ui, pal, "+", "New SQL query (Ctrl+T)").clicked() {
                                    cmds.push(Cmd::NewQuery(String::new()));
                                }
                            });
                        });
                    });
                });
            });
        },
    );
    let r = bar.response.rect;
    ui.painter().hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0_f32, pal.border));
    if let Some(i) = activate {
        ws.active = i;
    }
}

// --- views ------------------------------------------------------------------------------

pub(crate) fn welcome(ui: &mut egui::Ui, pal: &Palette, recent: &[ConnConfig], count: usize, cmds: &mut Vec<Cmd>) {
    egui::Frame::none().inner_margin(egui::Margin { left: PAGE_X, right: PAGE_X, top: 22.0, bottom: 16.0 }).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("Connections").font(theme::semibold(24.0)).color(pal.text));
                if count > 0 {
                    ui.add_space(2.0);
                    count_badge(ui, pal, &count.to_string());
                }
            });
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                if accent_button(ui, pal, "+ New connection").on_hover_text("Ctrl+N").clicked() {
                    cmds.push(Cmd::NewConnection);
                }
                if soft_button(ui, pal, "Import from URL…").on_hover_text("Ctrl+Shift+N").clicked() {
                    cmds.push(Cmd::ImportUrl);
                }
                if soft_button(ui, pal, "Open SQLite file…").on_hover_text("Ctrl+O").clicked() {
                    cmds.push(Cmd::OpenFile);
                }
                if !recent.iter().any(|c| c.driver == Driver::Sqlite && c.path.ends_with("sample.sqlite"))
                    && link_button(ui, pal, "Open sample database").clicked()
                {
                    cmds.push(Cmd::OpenSample);
                }
            });
            ui.add_space(18.0);

            if recent.is_empty() {
                ui.add_space(60.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("No saved connections yet").color(pal.dim));
                });
                return;
            }

            // Saved connections as a table, in the same grid language as the data view.
            let widths = [0.30, 0.16, 0.30, 0.24];
            let heads = [("Aa", "Name"), ("◉", "Type"), ("⌂", "Host / file"), ("#", "Tag")];
            let full = ui.available_width();
            let row_h = 44.0;
            let line = Stroke::new(1.0_f32, pal.border);
            let (hdr, _) = ui.allocate_exact_size(egui::vec2(full, 40.0), egui::Sense::hover());
            let p = ui.painter();
            p.hline(hdr.x_range(), hdr.top() + 0.5, line);
            p.hline(hdr.x_range(), hdr.bottom() - 0.5, line);
            let mut x = hdr.left();
            for (i, (glyph, h)) in heads.iter().enumerate() {
                let w = full * widths[i];
                p.text(
                    egui::pos2(x + 14.0, hdr.center().y),
                    Align2::LEFT_CENTER,
                    *glyph,
                    egui::FontId::proportional(12.0),
                    pal.faint,
                );
                p.text(
                    egui::pos2(x + 36.0, hdr.center().y),
                    Align2::LEFT_CENTER,
                    *h,
                    egui::FontId::proportional(13.5),
                    pal.dim,
                );
                if i + 1 < heads.len() {
                    p.vline(x + w - 0.5, hdr.y_range(), line);
                }
                x += w;
            }
            for c in recent {
                let (row, r) = ui.allocate_exact_size(egui::vec2(full, row_h), egui::Sense::click());
                let p = ui.painter();
                p.rect_filled(row, 0.0, pal.hover.gamma_multiply(motion::hover(ui, &r)));
                p.hline(row.x_range(), row.bottom() - 0.5, line);
                let mut x = row.left();
                for i in 0..4 {
                    let w = full * widths[i];
                    let cell = egui::Rect::from_min_size(egui::pos2(x, row.top()), egui::vec2(w, row_h));
                    let pc = p.with_clip_rect(cell.shrink2(egui::vec2(4.0, 0.0)));
                    let y = cell.center().y;
                    match i {
                        0 => {
                            let mark = egui::Rect::from_center_size(egui::pos2(x + 25.0, y), egui::vec2(24.0, 24.0));
                            icons::paint(ui, pal, c.driver, mark);
                            pc.text(
                                egui::pos2(x + 46.0, y),
                                Align2::LEFT_CENTER,
                                &c.name,
                                egui::FontId::proportional(14.0),
                                pal.text,
                            );
                        }
                        1 => {
                            pc.text(
                                egui::pos2(x + 14.0, y),
                                Align2::LEFT_CENTER,
                                c.driver.label(),
                                egui::FontId::proportional(14.0),
                                pal.text,
                            );
                        }
                        2 => {
                            pc.text(
                                egui::pos2(x + 14.0, y),
                                Align2::LEFT_CENTER,
                                c.endpoint(),
                                egui::FontId::proportional(14.0),
                                pal.dim,
                            );
                        }
                        _ => {
                            if !c.tag.is_empty() {
                                status_pill(&pc, egui::pos2(x + 14.0, y), &c.tag, tag_color(pal, &c.tag));
                            } else {
                                pc.text(
                                    egui::pos2(x + 14.0, y),
                                    Align2::LEFT_CENTER,
                                    "—",
                                    egui::FontId::proportional(14.0),
                                    pal.faint,
                                );
                            }
                        }
                    }
                    if i < 3 {
                        p.vline(x + w - 0.5, row.y_range(), line);
                    }
                    x += w;
                }
                let r = r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Click to connect");
                if r.clicked() {
                    cmds.push(Cmd::Connect(c.id));
                }
                r.context_menu(|ui| {
                    if ui.button("Connect").clicked() {
                        cmds.push(Cmd::Connect(c.id));
                        ui.close_menu();
                    }
                    if ui.button("Edit…").clicked() {
                        cmds.push(Cmd::EditConnection(c.id));
                        ui.close_menu();
                    }
                    if ui.button("Duplicate…").clicked() {
                        cmds.push(Cmd::DuplicateConnection(c.id));
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button(RichText::new("Delete…").color(pal.red)).clicked() {
                        cmds.push(Cmd::DeleteConnection(c.id));
                        ui.close_menu();
                    }
                });
            }
            ui.add_space(14.0);
            ui.label(
                RichText::new("Ctrl+N new connection  ·  Ctrl+O open file  ·  Ctrl+P open anything")
                    .small()
                    .color(pal.faint),
            );
        },
    );
}

pub(crate) fn failed_card(
    ui: &mut egui::Ui,
    pal: &Palette,
    cfg: &ConnConfig,
    error: &str,
    id: u64,
    cmds: &mut Vec<Cmd>,
) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.18).max(20.0));
        egui::Frame::none()
            .fill(pal.elevated)
            .rounding(12.0)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .inner_margin(22.0)
            .show(ui, |ui| {
                ui.set_width(520.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(format!("Could not connect to {}", cfg.name)).size(16.0).strong().color(pal.text),
                    );
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("{} · {}", cfg.driver.label(), cfg.endpoint())).color(pal.faint));
                    ui.add_space(12.0);
                    egui::Frame::none().fill(pal.red.gamma_multiply(0.12)).rounding(8.0).inner_margin(10.0).show(
                        ui,
                        |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(error).color(pal.red).monospace());
                        },
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if accent_button(ui, pal, "Try again").clicked() {
                            cmds.push(Cmd::Reconnect);
                        }
                        if soft_button(ui, pal, "Edit connection").clicked() {
                            cmds.push(Cmd::EditConnection(id));
                        }
                        if soft_button(ui, pal, "Close").clicked() {
                            cmds.push(Cmd::Disconnect(id));
                        }
                    });
                });
            });
    });
}

pub(crate) fn connected_empty(
    ui: &mut egui::Ui,
    pal: &Palette,
    ws: &mut Workspace,
    sidebar_hidden: bool,
    visible: bool,
    cmds: &mut Vec<Cmd>,
) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.3).max(20.0));
        match ws.state {
            ConnState::Connecting => {
                matrix_loader(ui, pal, 4.0);
                ui.add_space(18.0);
                let body = ui.style().text_styles[&egui::TextStyle::Body].size;
                shimmer_label(ui, pal, &format!("Connecting to {}…", ws.cfg.name), body);
                if ws.cfg.ssh.is_some() {
                    ui.add_space(2.0);
                    ui.label(RichText::new("through SSH").size(12.0).color(pal.faint));
                }
            }
            _ if ws.tables_loading && !visible => {
                matrix_loader(ui, pal, 4.0);
                ui.label(RichText::new("Loading tables…").color(pal.dim));
            }
            _ if ws.tables_error.is_some() && sidebar_hidden => {
                ui.label(RichText::new("Could not load tables").color(pal.red))
                    .on_hover_text(ws.tables_error.as_deref().unwrap_or_default());
                if accent_button(ui, pal, "Retry").clicked() {
                    ws.refresh_tables();
                }
            }
            _ if sidebar_hidden && !ws.tables.is_empty() => {
                if accent_button(ui, pal, "Show tables").clicked() {
                    cmds.push(Cmd::ToggleSidebar);
                }
            }
            _ => {
                if ws.tables.is_empty() && ws.tables_error.is_none() {
                    ui.label(RichText::new("No tables yet").size(16.0).color(pal.text));
                } else if visible {
                    ui.label(RichText::new("Pick a table on the left").size(16.0).color(pal.text));
                }
                if accent_button(ui, pal, "New query").on_hover_text("Ctrl+T").clicked() {
                    cmds.push(Cmd::NewQuery(String::new()));
                }
            }
        }
    });
}

/// Horizontal padding of a page inside the card.
pub(crate) const PAGE_X: f32 = 24.0;

pub(crate) enum TableAct {
    Reference(String, Option<db::Cell>),
    Reload,
    ApplyFilter,
    ClearFilter,
    Sort(usize, bool),
    Page(i64),
    PageSize(usize),
    ToggleRowCount,
    AddRow,
    DeleteRow,
    Discard,
    Commit,
    Export,
    ExportAll,
    View(View),
}

fn count_option(ui: &mut egui::Ui, tab: &workspace::Tab, driver: Driver, acts: &mut Vec<TableAct>) {
    if driver.filterable() {
        ui.separator();
        let mut enabled = tab.count_rows;
        if ui.add_enabled(!tab.loading, egui::Checkbox::new(&mut enabled, "Count all rows")).changed() {
            acts.push(TableAct::ToggleRowCount);
            ui.close_menu();
        }
    }
}

fn export_options(ui: &mut egui::Ui, tab: &workspace::Tab, driver: Driver, acts: &mut Vec<TableAct>) {
    let ready = !tab.loading && tab.error.is_none() && !tab.has_edits();
    ui.add_enabled_ui(ready, |ui| {
        if ui.button("Export page as CSV").clicked() {
            acts.push(TableAct::Export);
            ui.close_menu();
        }
        if driver.filterable() && tab.info.as_ref().is_some_and(|info| info.columns.iter().any(|c| c.pk)) {
            let label = if tab.applied_filter.is_some() { "Export all filtered rows as CSV" } else { "Export all rows as CSV" };
            if ui.button(label).clicked() {
                acts.push(TableAct::ExportAll);
                ui.close_menu();
            }
        }
    }).response.on_disabled_hover_text("Finish loading or resolve pending changes first");
}

fn filter_fields(ui: &mut egui::Ui, f: &mut workspace::Filter, cols: &[String]) -> bool {
    let label = if f.column == 0 { "Any column" } else { cols.get(f.column - 1).map_or("Select column", String::as_str) };
    hand(egui::ComboBox::from_id_salt("fcol").selected_text(label).width(140.0).truncate().show_ui(ui, |ui| {
        hand(ui.selectable_value(&mut f.column, 0, "Any column"));
        for (i, c) in cols.iter().enumerate() {
            hand(ui.selectable_value(&mut f.column, i + 1, c));
        }
    }).response);
    if !f.op.available_for(f.column) {
        f.op = FilterOp::Contains;
    }
    hand(egui::ComboBox::from_id_salt("fop").selected_text(f.op.label()).width(100.0).show_ui(ui, |ui| {
        for op in FilterOp::ALL.into_iter().filter(|op| op.available_for(f.column)) {
            hand(ui.selectable_value(&mut f.op, op, op.label()));
        }
    }).response);
    if !f.op.needs_value() {
        return false;
    }
    let width = (ui.available_width() - 70.0).clamp(90.0, 220.0);
    let hint = if width >= 200.0 { "Value — Enter to apply" } else { "Value" };
    let r = ui.add(field(&mut f.value).hint_text(hint).desired_width(width).margin(egui::vec2(10.0, 5.0)));
    r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
}

fn filter_bar(ui: &mut egui::Ui, pal: &Palette, tab: &mut workspace::Tab, acts: &mut Vec<TableAct>) {
    let cols = workspace::table_columns(tab);
    let multiple = tab.filters.len() > 1;
    let mut apply = false;
    if multiple {
        let mut remove = None;
        egui::ScrollArea::vertical().id_salt(("filters", tab.id)).max_height(110.0).stick_to_bottom(true).show(ui, |ui| {
            for (i, f) in tab.filters.iter_mut().enumerate() {
                ui.push_id(i, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        apply |= filter_fields(ui, f, &cols);
                        if icon_button(ui, pal, "×", "Remove condition").clicked() {
                            remove = Some(i);
                        }
                    });
                });
            }
        });
        if let Some(i) = remove {
            tab.filters.remove(i);
        }
    }
    ui.horizontal_wrapped(|ui| {
        if multiple {
            hand(ui.selectable_value(&mut tab.filter_any, false, "AND"));
            hand(ui.selectable_value(&mut tab.filter_any, true, "OR"));
        } else {
            apply = filter_fields(ui, &mut tab.filters[0], &cols);
        }
        if icon_button(ui, pal, "+", "Add filter condition").clicked() {
            tab.filters.push(workspace::Filter::default());
        }
        let complete = tab.filters.len() == 1 || tab.filters.iter().all(|f| {
            f.column <= cols.len() && (!f.op.needs_value() || !f.value.trim().is_empty())
        });
        let button = ui.add_enabled_ui(complete, |ui| link_button(ui, pal, "Apply filter")).inner
            .on_disabled_hover_text("Complete or remove empty conditions");
        if complete && (apply || button.clicked()) {
            acts.push(TableAct::ApplyFilter);
        }
        if (multiple || tab.applied_filter.is_some()) && link_button(ui, pal, "Clear").clicked() {
            acts.push(TableAct::ClearFilter);
        }
    });
}

pub(crate) fn table_view(
    ui: &mut egui::Ui,
    pal: &Palette,
    settings: &store::Settings,
    ws: &mut Workspace,
    cmds: &mut Vec<Cmd>,
) {
    let ti = ws.active;
    let driver = ws.driver();
    let page_size = ws.tabs[ti].page_size;
    let tab = &mut ws.tabs[ti];
    let id = tab.id;
    let rel = tab.table().map(|t| t.2).unwrap_or(RelKind::Table);
    let editable = rel == RelKind::Table && driver.editable();
    let mut acts: Vec<TableAct> = Vec::new();

    // Page header: table name, row count, where it lives.
    egui::TopBottomPanel::top(egui::Id::new(("tbl-head", id)))
        .frame(egui::Frame::none().inner_margin(egui::Margin { left: PAGE_X, right: PAGE_X, top: 22.0, bottom: 0.0 }))
        .show_separator_line(false)
        .show_inside(ui, |ui| {
            let (schema, name) = tab.table().map(|(s, n, _)| (s.to_string(), n.to_string())).unwrap_or_default();
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(&name).font(theme::semibold(20.0)).color(pal.text))
                    .truncate()).on_hover_text(&name);
                if let Some(t) = tab.total {
                    count_badge(ui, pal, &group_digits(t));
                }
                let kind = if rel == RelKind::View { "View" } else { "Table" };
                let location = if schema.is_empty() { kind } else { &schema };
                let details = format!("{} · {}", location, driver.label());
                ui.add(egui::Label::new(RichText::new(&details).color(pal.dim)).truncate()).on_hover_text(details);
            });
            tab.navigation_blocked &= tab.has_edits();
            if tab.navigation_blocked {
                let action = if tab.grid.editing.is_some() {
                    "Finish the cell edit with Enter or cancel it with Esc first."
                } else {
                    "Commit or discard your changes in Data before continuing."
                };
                ui.label(RichText::new(action).size(13.5).color(pal.amber));
            }
            ui.add_space(8.0);
            // View tabs, with actions on the right, over a hairline.
            let row = ui.horizontal(|ui| {
                let cur = if tab.view == View::Data { 0 } else { 1 };
                if let Some(i) = view_tabs(ui, pal, &[("▦", "Data"), ("☰", "Structure")], cur) {
                    acts.push(TableAct::View(if i == 0 { View::Data } else { View::Structure }));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let hint = if tab.loading { "Loading…" } else { "Refresh (Ctrl+R / F5)" };
                    if refresh_button(ui, pal, false, tab.loading, hint).clicked() {
                        acts.push(TableAct::Reload);
                    }
                });
            });
            ui.add_space(10.0);
            let y = row.response.rect.bottom() + 9.5;
            ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0_f32, pal.border));
            if tab.view == View::Data && tab.info.is_some() && driver.filterable() {
                ui.add_space(2.0);
                filter_bar(ui, pal, tab, &mut acts);
                ui.add_space(14.0);
            } else {
                ui.add_space(8.0);
            }
        });

    if tab.view == View::Structure || tab.info.is_none() {
        egui::CentralPanel::default().frame(egui::Frame::none()).show_inside(ui, |ui| {
            structure(ui, pal, tab, driver, &mut acts);
        });
    } else {
        // Bottom bar: row actions, pending changes, pagination.
        let pending = !tab.edits.is_empty();
        let empty = !pending && !tab.loading && tab.error.is_none()
            && tab.page.as_ref().is_some_and(|rs| rs.rows.is_empty());
        let split = pending && ui.available_width() - PAGE_X * 2.0 < 800.0;
        egui::TopBottomPanel::bottom(egui::Id::new(("tbl-bottom", id)))
            .exact_height(if split { 56.0 + CONTROL_H + ui.spacing().item_spacing.y } else { 56.0 })
            .show_separator_line(false)
            .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(PAGE_X, 10.0)))
            .show_inside(ui, |ui| {
                let pending_actions = |ui: &mut egui::Ui, acts: &mut Vec<TableAct>| {
                    let n = tab.edits.count();
                    let text = format!("{} pending {}", n, if n == 1 { "change" } else { "changes" });
                    badge(
                        ui,
                        &text,
                        pal.amber,
                        pal.amber.gamma_multiply(0.10),
                        Some(pal.amber.gamma_multiply(0.35)),
                        Some(pal.amber),
                    );
                    ui.add_space(4.0);
                    ui.add_enabled_ui(!tab.loading, |ui| {
                        if soft_button(ui, pal, "Discard").clicked() {
                            acts.push(TableAct::Discard);
                        }
                        if accent_button(ui, pal, "Commit changes").on_hover_text("Ctrl+S").clicked() {
                            acts.push(TableAct::Commit);
                        }
                    });
                };
                if split {
                    ui.horizontal(|ui| pending_actions(ui, &mut acts));
                }
                ui.horizontal_centered(|ui| {
                    if editable && !empty {
                        ui.add_enabled_ui(!tab.loading, |ui| {
                            if soft_button(ui, pal, "+ Row").on_hover_text("Add a new row").clicked() {
                                acts.push(TableAct::AddRow);
                            }
                            if soft_button(ui, pal, "− Row").on_hover_text("Delete the selected row (Delete)").clicked()
                            {
                                acts.push(TableAct::DeleteRow);
                            }
                        });
                    } else if !editable {
                        ui.label(RichText::new("Read-only").small().color(pal.faint));
                    }
                    if pending && !split {
                        ui.add_space(8.0);
                        pending_actions(ui, &mut acts);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let total = tab.total;
                        let shown = tab.page.as_ref().map(|p| p.rows.len()).unwrap_or(0);
                        let has_next = match total {
                            Some(t) => (tab.offset + shown) < t as usize,
                            None => shown == page_size,
                        };
                        ui.add_enabled_ui(has_next && !tab.loading, |ui| {
                            if icon_button(ui, pal, "›", "Next page").clicked() {
                                acts.push(TableAct::Page(1));
                            }
                        });
                        ui.add_enabled_ui(tab.offset > 0 && !tab.loading, |ui| {
                            if icon_button(ui, pal, "‹", "Previous page").clicked() {
                                acts.push(TableAct::Page(-1));
                            }
                        });
                        let range = if shown == 0 {
                            "0 rows".to_string()
                        } else {
                            format!("{}–{}", tab.offset + 1, tab.offset + shown)
                        };
                        let of = total.filter(|&t| t > 0).map(|t| format!(" of {}", group_digits(t))).unwrap_or_default();
                        let range = format!("{}{}", range, of);
                        let text = RichText::new(&range).size(12.0).color(pal.dim);
                        // Use the space left after the edit controls and arrows, including long row counts.
                        let width = ui
                            .painter()
                            .layout_no_wrap(range.clone(), egui::FontId::proportional(12.0), pal.dim)
                            .size()
                            .x;
                        if ui.available_width() < width + 320.0 {
                            ui.menu_button("More", |ui| {
                                if let Some(p) = &tab.page {
                                    export_options(ui, tab, driver, &mut acts);
                                    ui.label(RichText::new(format!("{:.1} ms", p.elapsed_ms)).small().color(pal.dim));
                                    ui.separator();
                                }
                                for size in PAGE_SIZES {
                                    if ui.selectable_label(size == page_size, format!("{} / page", size)).clicked() {
                                        if size != page_size {
                                            acts.push(TableAct::PageSize(size));
                                        }
                                        ui.close_menu();
                                    }
                                }
                                count_option(ui, tab, driver, &mut acts);
                            });
                            ui.add(egui::Label::new(text).truncate()).on_hover_text(range);
                            return;
                        }
                        ui.add_space(2.0);
                        ui.label(text);
                        ui.add_space(2.0);
                        let mut ps = page_size;
                        hand(
                            egui::ComboBox::from_id_salt(("psize", id))
                                .selected_text(format!("{} / page", ps))
                                .width(96.0)
                                .show_ui(ui, |ui| {
                                    for s in PAGE_SIZES {
                                        hand(ui.selectable_value(&mut ps, s, format!("{} / page", s)));
                                    }
                                    count_option(ui, tab, driver, &mut acts);
                                })
                                .response,
                        );
                        if ps != page_size {
                            acts.push(TableAct::PageSize(ps));
                        }
                        if let Some(p) = &tab.page {
                            ui.menu_button("Export CSV", |ui| export_options(ui, tab, driver, &mut acts));
                            let duration = RichText::new(format!("{:.1} ms", p.elapsed_ms)).size(12.0).color(pal.faint);
                            ui.add(egui::Label::new(duration).truncate());
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().inner_margin(egui::Margin {
                left: PAGE_X,
                right: PAGE_X,
                top: 0.0,
                bottom: 0.0,
            }))
            .show_inside(ui, |ui| {
                if let Some(err) = &tab.error {
                    egui::Frame::none().fill(pal.red.gamma_multiply(0.12)).inner_margin(10.0).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(err).color(pal.red).monospace());
                    });
                }
                if empty {
                    let (message, label, action) = if tab.applied_filter.is_some() {
                        ("No matching rows", "Clear filter", TableAct::ClearFilter)
                    } else if tab.offset > 0 {
                        ("No rows on this page", "Previous page", TableAct::Page(-1))
                    } else if editable {
                        ("This table is empty", "Add row", TableAct::AddRow)
                    } else {
                        ("No rows to display", "Refresh", TableAct::Reload)
                    };
                    ui.vertical_centered(|ui| {
                        ui.add_space((ui.available_height() * 0.3).max(8.0));
                        ui.label(RichText::new(message).color(pal.dim));
                        if accent_button(ui, pal, label).clicked() {
                            acts.push(action);
                        }
                    });
                    return;
                }
                let workspace::Tab { page, grid: gstate, edits, info, sort, .. } = tab;
                match page {
                    Some(rs) => {
                        let sort_idx: Vec<_> = sort.iter().filter_map(|(c, asc)| rs.col(c).map(|i| (i, *asc))).collect();
                        let meta = info.as_ref().map(|i| (driver, i));
                        let events = grid::show(
                            ui,
                            pal,
                            rs,
                            grid::GridOpts {
                                id: egui::Id::new(("grid", id)),
                                editable: editable && !tab.loading,
                                row_offset: tab.offset,
                                compact: settings.compact_rows,
                                font: settings.data_font,
                                sort: &sort_idx,
                                multi_sort: driver.filterable(),
                                meta,
                            },
                            gstate,
                            Some(edits),
                        );
                        for e in events {
                            match e {
                                grid::GridEvent::Sort(c, extend) => acts.push(TableAct::Sort(c, extend)),
                                grid::GridEvent::Related(name, value) => {
                                    acts.push(TableAct::Reference(name, Some(value)))
                                }
                                grid::GridEvent::Inspect(r) => cmds.push(Cmd::Inspect(r)),
                                grid::GridEvent::Status(s) => cmds.push(Cmd::Status(s)),
                            }
                        }
                    }
                    None => {
                        if tab.loading {
                            ui.vertical_centered(|ui| {
                                ui.add_space((ui.available_height() * 0.32).max(16.0));
                                matrix_loader(ui, pal, 3.5);
                            });
                        }
                    }
                }
            });
    }

    for a in acts {
        match a {
            TableAct::Reference(name, value) => {
                if let Err(error) = ws.open_reference(id, &name, value) {
                    cmds.push(Cmd::Status(error));
                }
            }
            TableAct::Reload => ws.reload(id),
            TableAct::ApplyFilter => ws.apply_filter(id),
            TableAct::ClearFilter => ws.clear_filter(id),
            TableAct::Sort(c, extend) => ws.sort_by(id, c, extend),
            TableAct::Page(d) => ws.go_page(id, d),
            TableAct::PageSize(s) => ws.set_page_size(id, s),
            TableAct::ToggleRowCount => ws.toggle_row_count(id),
            TableAct::AddRow => {
                let tab = &mut ws.tabs[ti];
                if let Some(p) = &tab.page {
                    grid::add_row(&mut tab.grid, &mut tab.edits, p);
                }
            }
            TableAct::DeleteRow => {
                let tab = &mut ws.tabs[ti];
                if let Some(p) = &tab.page {
                    if !grid::delete_selected(&mut tab.grid, &mut tab.edits, p) {
                        cmds.push(Cmd::Status("Select a row first".into()));
                    }
                }
            }
            TableAct::Discard => {
                let tab = &mut ws.tabs[ti];
                tab.edits.clear();
                tab.grid.editing = None;
            }
            TableAct::Commit => cmds.push(Cmd::Commit(id)),
            TableAct::Export => {
                let tab = &ws.tabs[ti];
                if let Some(p) = &tab.page {
                    cmds.push(Cmd::Export(p.clone().into(), format!("{}-page", tab.title)));
                }
            }
            TableAct::ExportAll => cmds.push(Cmd::ExportAll(id)),
            TableAct::View(v) => ws.tabs[ti].view = v,
        }
    }
}

fn structure(ui: &mut egui::Ui, pal: &Palette, tab: &workspace::Tab, driver: Driver, acts: &mut Vec<TableAct>) {
    let Some(info) = &tab.info else {
        if let Some(e) = &tab.error {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.3).max(8.0));
                ui.label(RichText::new("Could not load table structure").color(pal.red));
                if accent_button(ui, pal, "Retry").clicked() {
                    acts.push(TableAct::Reload);
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.label(RichText::new(e).color(pal.dim));
                });
            });
        } else {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.32).max(16.0));
                matrix_loader(ui, pal, 3.5);
            });
        }
        return;
    };
    egui::ScrollArea::vertical().id_salt(("structure", tab.id)).auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::none().inner_margin(egui::Margin { left: PAGE_X, right: PAGE_X, top: 6.0, bottom: 16.0 }).show(
            ui,
            |ui| {
                section(ui, pal, &format!("Columns ({})", info.columns.len()));
                let rows: Vec<Vec<RichText>> = info
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let mut extra = String::new();
                        if c.pk {
                            extra.push_str("PRIMARY KEY  ");
                        }
                        extra.push_str(&c.extra);
                        vec![
                            RichText::new((i + 1).to_string()).color(pal.faint),
                            RichText::new(if c.pk { format!("🔑 {}", c.name) } else { c.name.clone() })
                                .strong()
                                .color(pal.text),
                            RichText::new(&c.ty).monospace().color(pal.dim),
                            RichText::new(if c.nullable { "YES" } else { "NO" }).color(if c.nullable {
                                pal.dim
                            } else {
                                pal.amber
                            }),
                            RichText::new(c.default.clone().unwrap_or_else(|| "—".into())).monospace().color(pal.dim),
                            RichText::new(extra.trim()).color(pal.dim),
                        ]
                    })
                    .collect();
                egui::ScrollArea::horizontal().id_salt("columns").show(ui, |ui| {
                    ui.set_min_width(850.0);
                    let clicked = simple_table(
                        ui,
                        pal,
                        &["#", "Column", "Type", "Nullable", "Default", "Key / extra"],
                        &[44.0, 180.0, 150.0, 90.0, 170.0],
                        rows,
                        |i| info.references.contains_key(&info.columns[i].name),
                    );
                    if let Some(i) = clicked {
                        acts.push(TableAct::Reference(info.columns[i].name.clone(), None));
                    }
                });
                ui.add_space(18.0);
                let available = !matches!(driver, Driver::Redis | Driver::Vertica | Driver::Elasticsearch);
                let heading = if driver == Driver::BigQuery {
                    "Partitioning and clustering".into()
                } else if available && info.index_error.is_none() {
                    format!("Indexes ({})", info.indexes.len())
                } else {
                    "Indexes".into()
                };
                section(ui, pal, &heading);
                if let Some(error) = &info.index_error {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Could not load indexes").color(pal.red)).on_hover_text(error);
                        if soft_button(ui, pal, "Retry").clicked() {
                            acts.push(TableAct::Reload);
                        }
                    });
                } else if info.indexes.is_empty() {
                    let message = if !available {
                        "Index information unavailable"
                    } else if driver == Driver::BigQuery {
                        "No partitioning or clustering"
                    } else {
                        "No indexes"
                    };
                    card(ui, pal, |ui| {
                        ui.label(RichText::new(message).color(pal.dim));
                    });
                } else {
                    let rows = info
                        .indexes
                        .iter()
                        .map(|(n, d)| {
                            vec![RichText::new(n).strong().color(pal.text), RichText::new(d).monospace().color(pal.dim)]
                        })
                        .collect();
                    simple_table(ui, pal, &["Name", "Definition"], &[240.0], rows, |_| false);
                }
                ui.add_space(18.0);
                ui.horizontal(|ui| {
                    section(ui, pal, &format!("Definition ({})", driver.short()));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if soft_button(ui, pal, "Copy").clicked() {
                            ui.ctx().copy_text(info.ddl.clone());
                        }
                    });
                });
                card(ui, pal, |ui| {
                    let mut ddl = info.ddl.clone();
                    ui.add(egui::TextEdit::multiline(&mut ddl).code_editor().desired_width(f32::INFINITY).frame(false));
                });
            },
        );
    });
}

pub(crate) fn query_view(
    ui: &mut egui::Ui,
    pal: &Palette,
    settings: &store::Settings,
    ws: &mut Workspace,
    cmds: &mut Vec<Cmd>,
) {
    let ti = ws.active;
    let driver = ws.driver();
    let loading_more = ws.loading_more(ws.tabs[ti].id, ws.tabs[ti].shown);
    let mut more = None;
    let tab = &mut ws.tabs[ti];
    let id = tab.id;

    let mut cancel = false;
    egui::TopBottomPanel::top(egui::Id::new(("q-tool", id)))
        .frame(egui::Frame::none().inner_margin(egui::Margin { left: PAGE_X, right: PAGE_X, top: 16.0, bottom: 12.0 }))
        .show_separator_line(false)
        .show_inside(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("Open SQL…    Ctrl+Shift+O").clicked() {
                        cmds.push(Cmd::OpenSql);
                        ui.close_menu();
                    }
                    for (label, save_as) in [("Save    Ctrl+S", false), ("Save as…    Ctrl+Shift+S", true)] {
                        if ui.button(label).clicked() {
                            cmds.push(Cmd::SaveSql { conn: ws.cfg.id, tab: id, save_as });
                            ui.close_menu();
                        }
                    }
                    ui.separator();
                    if ui.button("Query history…").clicked() {
                        cmds.push(Cmd::History);
                        ui.close_menu();
                    }
                    ui.separator();
                    ui.checkbox(&mut tab.wrap_lines, "Wrap lines");
                });
                if let Some(script) = &tab.script {
                    let (status, cancel_hint) = script.status();
                    spinner(ui, pal, 16.0);
                    ui.label(RichText::new(status).small().color(pal.dim));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(hint) = cancel_hint {
                            cancel = soft_button(ui, pal, "Cancel").on_hover_text(hint).clicked();
                        }
                    });
                    return;
                }
                let (a, b) = tab.cursor;
                let label = if a != b { "▶ Run selection" } else { "▶ Run current" };
                let mut hint = format!("{} · Ctrl+Enter", driver.language());
                if driver.language() == "SQL" {
                    hint.push_str("\nComplete table or column · Ctrl+Space");
                }
                if accent_button(ui, pal, label).on_hover_text(hint).clicked() {
                    cmds.push(Cmd::Run(id, false));
                }
                if soft_button(ui, pal, "Run all").on_hover_text("Ctrl+Shift+Enter").clicked() {
                    cmds.push(Cmd::Run(id, true));
                }
                if let Some(rs) = tab.results.get(tab.shown) {
                    let label = if rs.more.is_some() { "Export partial CSV" } else { "Export CSV" };
                    let font = egui::FontId::proportional(action_size(ui));
                    let width = ui.painter().layout_no_wrap(label.into(), font, pal.text).size().x;
                    if ui.available_size_before_wrap().x < width + ui.spacing().button_padding.x * 2.0 {
                        ui.end_row();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if soft_button(ui, pal, label).clicked() {
                            cmds.push(Cmd::Export(
                                rs.clone(),
                                format!("{}-result", tab.title.replace(' ', "-").to_lowercase()),
                            ));
                        }
                    });
                }
            });
        });

    let editor_id = egui::Id::new(("sql", id));
    let completion = if driver.language() == "SQL" { editor::completion_keys(ui.ctx(), editor_id) } else { None };
    let mut editor_out = None;
    let max_h = (ui.available_height() - 120.0).max(100.0);
    egui::TopBottomPanel::top(egui::Id::new(("q-editor", id)))
        .resizable(true)
        .default_height((ui.available_height() * 0.42).clamp(120.0, 360.0))
        .height_range(80.0..=max_h)
        .show_separator_line(false)
        .frame(egui::Frame::none().inner_margin(egui::Margin { left: PAGE_X, right: PAGE_X, top: 0.0, bottom: 14.0 }))
        .show_inside(ui, |ui| {
            egui::Frame::none()
                .fill(pal.control)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .rounding(10.0)
                .inner_margin(egui::Margin { left: 8.0, right: 8.0, top: 12.0, bottom: 8.0 })
                .show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
                    let wrap = tab.wrap_lines;
                    let scroll = egui::ScrollArea::new([!wrap, true]).id_salt(("q-scroll", id, wrap));
                    scroll.auto_shrink([false, false]).show(ui, |ui| {
                        let font = egui::FontId::monospace(settings.editor_font);
                        let pal2 = *pal;
                        let mut layouter = |ui: &egui::Ui, text: &str, width: f32| {
                            let mut job = editor::highlight_cached(ui.ctx(), text, &font, &pal2);
                            job.wrap.max_width = if wrap { width } else { f32::INFINITY };
                            ui.fonts(|f| f.layout_job(job))
                        };
                        let lines = tab.sql.split('\n').count().max(1);
                        let digits = lines.to_string().len().max(2);
                        let gutter = digits as f32 * ui.fonts(|f| f.glyph_width(&font, '0'));
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.horizontal_top(|ui| {
                            ui.add_space(4.0 + gutter + 14.0);
                            let out = egui::TextEdit::multiline(&mut tab.sql)
                                .id(editor_id)
                                .code_editor()
                                .hint_text(driver.editor_hint())
                                .desired_width(f32::INFINITY)
                                .min_size(ui.available_size())
                                .margin(egui::vec2(0.0, 0.0))
                                .lock_focus(true)
                                .frame(false)
                                .layouter(&mut layouter)
                                .show(ui);
                            editor::line_numbers(ui, &out, &font, pal.faint);
                            if let Some(cr) = out.cursor_range {
                                tab.cursor = (cr.primary.ccursor.index, cr.secondary.ccursor.index);
                            }
                            editor_out = Some(out);
                        });
                    });
                });
        });

    if let (Some(intent), Some(out)) = (completion, editor_out) {
        editor::complete(ui.ctx(), ws, out, intent);
    }
    let tab = &mut ws.tabs[ti];
    egui::CentralPanel::default()
        .frame(egui::Frame::none().inner_margin(egui::Margin { left: PAGE_X, right: PAGE_X, top: 0.0, bottom: 0.0 }))
        .show_inside(ui, |ui| {
            // Result switcher, over a hairline.
            let bar = egui::Frame::none()
                .inner_margin(egui::Margin { left: 0.0, right: 0.0, top: 0.0, bottom: 10.0 })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let key = egui::Id::new(("query-results", ws.cfg.id, id));
                        let glyph = if tab.messages.iter().any(|m| !m.0) { "⚠" } else { "☰" };
                        if tab.results.is_empty() {
                            ui.data_mut(|d| d.remove::<(usize, u32)>(key));
                            view_tabs(ui, pal, &[(glyph, "Messages")], 0);
                            return;
                        }
                        // Reserve the right edge before sizing the scrollable strip of results.
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if hand(ui.selectable_label(tab.show_messages, format!("{glyph} Messages"))).clicked() {
                                tab.show_messages = true;
                            }
                            if !tab.show_messages && tab.results.get(tab.shown).is_some_and(|rs| rs.more.is_some()) {
                                if loading_more {
                                    spinner(ui, pal, 16.0);
                                } else if soft_button(ui, pal, "Load more").clicked() {
                                    more = Some(tab.shown);
                                }
                            } else if ui.available_width() > 300.0 {
                                if let Some(rs) = tab.results.get(tab.shown) {
                                    ui.label(RichText::new(format!("{:.1} ms", rs.elapsed_ms)).small().color(pal.dim));
                                }
                            }
                            // Reveal on selection or resize only, leaving manual scrolling alone.
                            let state = (tab.shown, ui.available_width().round() as u32);
                            let reveal = ui.data_mut(|d| {
                                let changed = d.get_temp(key) != Some(state);
                                d.insert_temp(key, state);
                                changed
                            });
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                egui::ScrollArea::horizontal().id_salt(key).auto_shrink([false, true]).show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    for (i, rs) in tab.results.iter().enumerate() {
                                        let label = format!("▦ Result {} · {}", i + 1, rs.row_label());
                                        let active = !tab.show_messages && tab.shown == i;
                                        let response = hand(ui.selectable_label(active, label));
                                        if response.clicked() && !active {
                                            tab.shown = i;
                                            tab.show_messages = false;
                                            tab.result_sort = None;
                                            tab.result_grid = grid::GridState::default();
                                        }
                                        if (active && reveal) || response.clicked() || response.gained_focus() {
                                            response.scroll_to_me(None);
                                        }
                                    }
                                });
                            });
                        });
                    });
                });
            let r = bar.response.rect;
            ui.painter().hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0_f32, pal.border));
            if tab.show_messages || tab.results.is_empty() {
                egui::ScrollArea::vertical().id_salt(("msgs", id)).auto_shrink([false, false]).show(ui, |ui| {
                    egui::Frame::none().inner_margin(egui::Margin::symmetric(4.0, 14.0)).show(ui, |ui| {
                        if tab.messages.is_empty() && tab.script.is_none() {
                            ui.label(RichText::new("Run a query to see results here.").color(pal.faint));
                        }
                        for (ok, m) in &tab.messages {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(if *ok { "✓" } else { "✕" }).color(if *ok {
                                    pal.green
                                } else {
                                    pal.red
                                }));
                                ui.label(RichText::new(m).monospace().color(if *ok { pal.text } else { pal.red }));
                            });
                            ui.add_space(4.0);
                        }
                    });
                });
            } else if let Some(rs) = tab.results.get_mut(tab.shown) {
                let events = grid::show(
                    ui,
                    pal,
                    rs,
                    grid::GridOpts {
                        id: egui::Id::new(("qgrid", id, tab.shown)),
                        editable: false,
                        row_offset: 0,
                        compact: settings.compact_rows,
                        font: settings.data_font,
                        sort: tab.result_sort.as_slice(),
                        multi_sort: false,
                        meta: None,
                    },
                    &mut tab.result_grid,
                    None,
                );
                for e in events {
                    match e {
                        grid::GridEvent::Sort(c, _) => {
                            let asc = !matches!(tab.result_sort, Some((sc, true)) if sc == c);
                            tab.result_sort = Some((c, asc));
                            sort_rows(&mut std::sync::Arc::make_mut(rs).rows, c, asc);
                        }
                        grid::GridEvent::Related(..) => {} // Query results have no table metadata.
                        grid::GridEvent::Status(s) => cmds.push(Cmd::Status(s)),
                        grid::GridEvent::Inspect(r) => cmds.push(Cmd::Inspect(r)),
                    }
                }
            }
        });
    if let Some(index) = more {
        ws.load_more(id, index);
    }
    if cancel {
        ws.cancel_script(id);
    }
}

pub(crate) fn sort_rows(rows: &mut [Vec<db::Cell>], c: usize, asc: bool) {
    use db::Cell;
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum Key {
        Null,
        Number(i64, i128),
        Text(String),
        Binary(Vec<u8>),
    }
    // Sort the float bits as in total_cmp, then resolve rounded integer ties exactly.
    let numeric = |v: f64, exact: i128| {
        let bits = v.to_bits() as i64;
        Key::Number(if bits < 0 { bits ^ i64::MAX } else { bits }, exact)
    };
    let key = |row: &Vec<Cell>| match row.get(c) {
        None | Some(Cell::Null) => Key::Null,
        Some(Cell::Int(n)) => numeric(*n as f64, *n as i128),
        Some(Cell::Real(v)) => numeric(*v, *v as i128),
        Some(Cell::Text(s)) => {
            if let Ok(n) = s.parse::<i128>() {
                numeric(n as f64, n)
            } else if let Ok(v) = s.parse::<f64>() {
                numeric(v, v as i128)
            } else {
                Key::Text(s.to_lowercase())
            }
        }
        Some(Cell::Blob(b)) => Key::Binary(b.clone()),
    };
    if asc {
        rows.sort_by_cached_key(key);
    } else {
        rows.sort_by_cached_key(|row| std::cmp::Reverse(key(row)));
    }
}

#[test]
fn result_sort_keeps_large_integers_and_mixed_types_in_order() {
    use db::Cell::*;
    let mut rows = vec![
        vec![Text("1z".into())], vec![Int(i64::MAX)], vec![Int(i64::MAX - 1)],
        vec![Real(2.5)], vec![Text("10".into())], vec![Int(2)], vec![Null],
    ];
    sort_rows(&mut rows, 0, true);
    assert_eq!(rows[0][0], Null);
    assert_eq!(rows[1][0], Int(2));
    assert_eq!(rows[2][0], Real(2.5));
    assert_eq!(rows[3][0], Text("10".into()));
    assert_eq!(rows[4][0], Int(i64::MAX - 1));
    assert_eq!(rows[5][0], Int(i64::MAX));
    assert_eq!(rows[6][0], Text("1z".into()));
    let mut reversed = rows.clone();
    reversed.reverse();
    sort_rows(&mut rows, 0, false);
    assert_eq!(rows, reversed);
}

// --- dialogs ----------------------------------------------------------------------------
