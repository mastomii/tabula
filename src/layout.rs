// The two halves of the window: the sidebar (brand, connection switcher, table list,
// status) and the content card that hosts the views.

use super::*;

fn visible_tables<'a>(tables: &'a [TableRef], filter: &str, show_views: bool) -> impl Iterator<Item = &'a TableRef> {
    let filter = filter.trim().to_lowercase();
    tables.iter().filter(move |t| {
        (show_views || t.kind != RelKind::View) && (filter.is_empty() || t.name.to_lowercase().contains(&filter))
    })
}

#[test]
fn filtering_distinguishes_hidden_views_from_missing_names() {
    let tables = [
        TableRef { schema: "main".into(), name: "orders".into(), kind: RelKind::Table },
        TableRef { schema: "main".into(), name: "OrderSummary".into(), kind: RelKind::View },
    ];
    assert_eq!(visible_tables(&[], "", true).count(), 0);
    assert_eq!(visible_tables(&tables, " ORDER ", true).count(), 2);
    assert_eq!(visible_tables(&tables, "summary", false).count(), 0);
    assert_eq!(visible_tables(&tables, "summary", true).count(), 1);
    assert_eq!(visible_tables(&tables, "missing", true).count(), 0);
}

impl App {
    pub(crate) fn sidebar(&mut self, ctx: &egui::Context, pal: &Palette, cmds: &mut Vec<Cmd>) {
        let hidden = self.saved.settings.sidebar_hidden;
        let resp = egui::SidePanel::left("sidebar")
            .resizable(true)
            .default_width(self.saved.settings.sidebar_width)
            .width_range(220.0..=460.0)
            .show_separator_line(false)
            // No fill: the rounded window body painted in `update` shows through.
            .frame(egui::Frame::none().inner_margin(egui::Margin { left: 12.0, right: 12.0, top: 14.0, bottom: 12.0 }))
            .show_animated(ctx, !hidden, |ui| {
                egui::TopBottomPanel::bottom("sidebar-foot")
                    .show_separator_line(false)
                    .frame(egui::Frame::none().inner_margin(egui::Margin {
                        left: 4.0,
                        right: 4.0,
                        top: 10.0,
                        bottom: 0.0,
                    }))
                    .show_inside(ui, |ui| self.sidebar_footer(ui, pal));
                egui::CentralPanel::default()
                    .frame(egui::Frame::none())
                    .show_inside(ui, |ui| self.sidebar_body(ui, pal, cmds));
            });
        // Only a drag on the edge changes the width; the slide in and out must not be saved.
        let Some(resp) = resp else { return };
        let w = resp.response.rect.width();
        let dragging = ctx.input(|i| i.pointer.any_down());
        if dragging && (w - self.saved.settings.sidebar_width).abs() > 1.0 {
            self.saved.settings.sidebar_width = w;
        }
    }

    pub(crate) fn sidebar_body(&mut self, ui: &mut egui::Ui, pal: &Palette, cmds: &mut Vec<Cmd>) {
        // Brand row; its empty space moves the window, like a title bar.
        let drag_rect = egui::Rect::from_min_size(
            ui.max_rect().min - egui::vec2(12.0, 14.0),
            egui::vec2(ui.available_width() + 24.0, 42.0),
        );
        title_drag(ui, drag_rect, "drag-sidebar");
        ui.horizontal(|ui| {
            ui.set_height(28.0);
            ui.add_space(4.0);
            logo(ui, pal, 22.0);
            ui.add_space(2.0);
            ui.label(RichText::new("Tabula").font(theme::brand(18.0)).color(pal.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if sidebar_toggle(ui, pal, false).clicked() {
                    cmds.push(Cmd::ToggleSidebar);
                }
                if small_icon(ui, pal, "⚙").on_hover_text("Settings").clicked() {
                    self.dialog = Some(Dialog::Settings(SettingsUi::default()));
                }
                let (glyph, tip) = if self.saved.settings.dark { ("☀", "Light mode") } else { ("☾", "Dark mode") };
                if small_icon(ui, pal, glyph).on_hover_text(tip).clicked() {
                    self.saved.settings.dark = !self.saved.settings.dark;
                    self.persist();
                }
            });
        });
        ui.add_space(14.0);

        // Connection switcher and "new query".
        let current = self.ws().map(|w| (w.cfg.clone(), ()));
        let popup_id = ui.make_persistent_id("conn-switch");
        let switch = ui
            .horizontal(|ui| {
                let w = ui.available_width() - SWITCH_H - ui.spacing().item_spacing.x;
                let r = switcher_button(ui, pal, current.as_ref().map(|c| &c.0), w);
                ui.add_enabled_ui(current.is_some(), |ui| {
                    if square_button(ui, pal, "✎", SWITCH_H).on_hover_text("New SQL query (Ctrl+T)").clicked() {
                        cmds.push(Cmd::NewQuery(String::new()));
                    }
                });
                r
            })
            .inner;
        if switch.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup_id));
        }
        let menu_w = ui.available_width();
        egui::popup_below_widget(ui, popup_id, &switch, egui::PopupCloseBehavior::CloseOnClick, |ui| {
            ui.set_width(menu_w - 18.0);
            ui.label(RichText::new("Connections").small().color(pal.faint));
            for c in &self.saved.connections {
                let active = current.as_ref().map(|x| x.0.id == c.id).unwrap_or(false);
                if menu_conn_row(ui, pal, c, active).clicked() {
                    cmds.push(Cmd::Connect(c.id));
                }
            }
            ui.separator();
            if ui.button("New connection…").clicked() {
                cmds.push(Cmd::NewConnection);
            }
            if ui.button("Import from URL…").clicked() {
                cmds.push(Cmd::ImportUrl);
            }
            if ui.button("Open SQLite file…").clicked() {
                cmds.push(Cmd::OpenFile);
            }
            if ui.button("Open sample database").clicked() {
                cmds.push(Cmd::OpenSample);
            }
            if let Some((c, _)) = &current {
                ui.separator();
                if ui.button("Edit this connection…").clicked() {
                    cmds.push(Cmd::EditConnection(c.id));
                }
                if ui.button("Disconnect").clicked() {
                    cmds.push(Cmd::Disconnect(c.id));
                }
            }
        });
        ui.add_space(8.0);
        if search_field_button(ui, pal, "Open anything", "Ctrl+P").clicked() {
            self.finder = Some(Finder { query: String::new(), sel: 0, focus: true });
        }
        ui.add_space(20.0);

        let show_views = self.saved.settings.show_views;
        let Some(ws) = self.current.and_then(|i| self.workspaces.get_mut(i)) else {
            // Not connected: the saved connections are the navigation.
            sidebar_section(ui, pal, "Connections", Some(self.saved.connections.len()), |ui| {
                if small_icon(ui, pal, "+").on_hover_text("New connection (Ctrl+N)").clicked() {
                    cmds.push(Cmd::NewConnection);
                }
            });
            egui::ScrollArea::vertical().id_salt("conn-list").auto_shrink([false, false]).show(ui, |ui| {
                for c in &self.saved.connections {
                    let r = conn_row(ui, pal, c);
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
                if self.saved.connections.is_empty() {
                    ui.label(RichText::new("No saved connections yet").color(pal.faint));
                }
            });
            return;
        };

        if matches!(ws.state, ConnState::Failed(_)) {
            if !ws.tabs.is_empty() && soft_button(ui, pal, "Reconnect").clicked() {
                cmds.push(Cmd::Reconnect);
            }
            return;
        }
        let mut refresh = false;
        let listing = ws.tables_loading;
        let count = (!listing && ws.tables_error.is_none()).then(|| {
            if show_views && ws.filter.trim().is_empty() {
                ws.tables.len()
            } else {
                visible_tables(&ws.tables, &ws.filter, show_views).count()
            }
        });
        sidebar_section(ui, pal, "Tables", count, |ui| {
            let hint = if listing { "Loading tables…" } else { "Refresh table list" };
            if refresh_button(ui, pal, true, listing).on_hover_text(hint).clicked() {
                refresh = true;
            }
        });
        if refresh {
            ws.refresh_tables();
        }
        ui.add(
            field(&mut ws.filter).hint_text("Filter tables").desired_width(f32::INFINITY).margin(egui::vec2(10.0, 6.0)),
        );
        ui.add_space(6.0);
        if let Some(error) = &ws.tables_error {
            ui.label(RichText::new("Could not load tables").color(pal.red)).on_hover_text(error);
            if soft_button(ui, pal, "Retry").clicked() {
                ws.refresh_tables();
            }
            if visible_tables(&ws.tables, &ws.filter, show_views).next().is_none() {
                return;
            }
        }
        let visible: Vec<_> = visible_tables(&ws.tables, &ws.filter, show_views).collect();
        if visible.is_empty() {
            if ws.tables_loading {
                skeleton(ui, pal, 7, 32.0);
            } else if ws.tables.is_empty() {
                ui.label(RichText::new("No tables yet").color(pal.dim));
                if !ws.tabs.is_empty() && soft_button(ui, pal, "New query").clicked() {
                    cmds.push(Cmd::NewQuery(String::new()));
                }
            } else if !show_views && visible_tables(&ws.tables, &ws.filter, true).next().is_some() {
                ui.label(RichText::new("Views are hidden").color(pal.dim));
                if soft_button(ui, pal, "Show views").clicked() {
                    self.saved.settings.show_views = true;
                    self.persist();
                }
            } else {
                ui.label(RichText::new("No matching tables").color(pal.dim));
                if soft_button(ui, pal, "Clear filter").clicked() {
                    ws.filter.clear();
                }
            }
            return;
        }
        let schemas = ws.schemas();
        let multi = schemas.len() > 1;
        let active = ws.active_tab().and_then(|t| t.table().map(|(s, n, _)| (s.to_string(), n.to_string())));
        let mut open: Option<(TableRef, View)> = None;
        let mut toggle: Option<String> = None;
        egui::ScrollArea::vertical().id_salt("table-list").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for schema in &schemas {
                let mut tables = visible.iter().copied().filter(|t| &t.schema == schema).peekable();
                if tables.peek().is_none() {
                    continue;
                }
                let collapsed = ws.collapsed.contains(schema) && ws.filter.trim().is_empty();
                if multi {
                    if schema_row(ui, pal, schema, !collapsed).clicked() {
                        toggle = Some(schema.clone());
                    }
                    if collapsed {
                        continue;
                    }
                }
                for t in tables {
                    let is_active = active.as_ref().map(|(s, n)| s == &t.schema && n == &t.name).unwrap_or(false);
                    let r = table_row(ui, pal, &t.name, t.kind, is_active, multi);
                    if r.clicked() {
                        open = Some((t.clone(), View::Data));
                    }
                    r.context_menu(|ui| {
                        if ui.button("Open data").clicked() {
                            open = Some((t.clone(), View::Data));
                            ui.close_menu();
                        }
                        if ui.button("Open structure").clicked() {
                            open = Some((t.clone(), View::Structure));
                            ui.close_menu();
                        }
                        if ui.button("New query: SELECT …").clicked() {
                            let q = ws.cfg.driver.sample_query(&t.schema, &t.name);
                            cmds.push(Cmd::NewQuery(q));
                            ui.close_menu();
                        }
                        if ui.button("Copy name").clicked() {
                            ui.ctx().copy_text(t.name.clone());
                            ui.close_menu();
                        }
                    });
                }
            }
        });
        if let Some(s) = toggle {
            if !ws.collapsed.remove(&s) {
                ws.collapsed.insert(s);
            }
        }
        if let Some((t, v)) = open {
            ws.open_table(&t, v);
        }
    }

    pub(crate) fn sidebar_footer(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        let busy = self.ws().map(|w| w.busy()).unwrap_or(false);
        if let Some(ws) = self.ws() {
            let (dot, state) = match &ws.state {
                ConnState::Connecting => (pal.amber, "Connecting…".to_string()),
                ConnState::Ready => (pal.green, ws.version.clone()),
                ConnState::Failed(_) => (pal.red, "Connection failed".to_string()),
            };
            // The badge is placed first (from the right) so a long server version is
            // truncated in the space that is left instead of running under it.
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (text, color) =
                        if ws.cfg.safe_mode { ("Safe mode", pal.green) } else { ("Safe mode off", pal.amber) };
                    badge(ui, text, color, color.gamma_multiply(0.10), Some(color.gamma_multiply(0.35)), Some(color))
                        .on_hover_text("Safe mode asks before any statement that changes data");
                    ui.add_space(6.0);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
                        // A soft ring breathes around the dot while the connection is working.
                        if busy || matches!(ws.state, ConnState::Connecting) {
                            let t = motion::pulse(ui.ctx(), 1.4);
                            ui.painter().circle_filled(r.center(), 3.5 + 3.5 * t, dot.gamma_multiply(0.35 * (1.0 - t)));
                        }
                        ui.painter().circle_filled(r.center(), 3.5, dot);
                        ui.add(egui::Label::new(RichText::new(&state).small().color(pal.dim)).truncate())
                            .on_hover_text(&state);
                    });
                });
            });
            ui.add_space(2.0);
        }
        ui.horizontal(|ui| {
            if busy {
                spinner(ui, pal, 12.0);
            }
            ui.add(egui::Label::new(RichText::new(&self.status).small().color(pal.faint)).truncate());
        });
    }

    pub(crate) fn central(&mut self, ctx: &egui::Context, pal: &Palette, cmds: &mut Vec<Cmd>) {
        let settings = self.saved.settings.clone();
        let saved_count = self.saved.connections.len();
        let recent: Vec<ConnConfig> = self.saved.connections.iter().take(9).cloned().collect();
        let card = egui::Frame::none().fill(pal.content).rounding(CARD_ROUNDING).outer_margin(egui::Margin {
            // The sidebar's own margin is the gap on the left; without it, use the gutter.
            left: if settings.sidebar_hidden { GUTTER } else { 0.0 },
            right: GUTTER,
            top: GUTTER,
            bottom: GUTTER,
        });
        let shown = egui::CentralPanel::default().frame(card).show(ctx, |ui| {
            if matches!(self.dialog, Some(Dialog::Inspect(_))) {
                ui.disable();
            }
            let Some(ws) = self.current.and_then(|i| self.workspaces.get_mut(i)) else {
                crumb_bar(ui, pal, &["Home"], settings.sidebar_hidden, cmds);
                ui.multiply_opacity(motion::appear(ui.ctx(), egui::Id::new("page"), 0, motion::SLOW));
                welcome(ui, pal, &recent, saved_count, cmds);
                return;
            };
            if let ConnState::Failed(e) = &ws.state {
                if ws.tabs.is_empty() {
                    let e = e.clone();
                    let id = ws.cfg.id;
                    crumb_bar(ui, pal, &[&ws.cfg.name.clone()], settings.sidebar_hidden, cmds);
                    failed_card(ui, pal, &ws.cfg, &e, id, cmds);
                    return;
                }
            }
            tab_bar(ui, pal, ws, settings.sidebar_hidden, cmds);
            let Some(tab) = ws.tabs.get(ws.active) else {
                let visible = visible_tables(&ws.tables, &ws.filter, settings.show_views).next().is_some();
                connected_empty(ui, pal, ws, settings.sidebar_hidden, visible, cmds);
                return;
            };
            // Each tab's content fades in when it is shown.
            let key = ws.cfg.id << 32 | tab.id;
            ui.multiply_opacity(motion::appear(ui.ctx(), egui::Id::new("page"), key, motion::MEDIUM));
            if tab.is_query() {
                query_view(ui, pal, &settings, ws, cmds);
            } else {
                table_view(ui, pal, &settings, ws, cmds);
            }
        });
        // The hairline, painted last so neighbouring panels cannot clip it.
        let r = shown.response.rect;
        let r = egui::Rect::from_min_max(
            egui::pos2(r.min.x, r.min.y + GUTTER),
            egui::pos2(r.max.x - GUTTER, r.max.y - GUTTER),
        );
        let p = ctx.layer_painter(egui::LayerId::background());
        p.rect_stroke(r.shrink(0.5), CARD_ROUNDING, Stroke::new(1.0_f32, pal.border));
        // Outline of the window body, so its rounded edge reads on any background.
        let wr = window_rounding(ctx);
        if wr > 0.0 {
            p.rect_stroke(ctx.screen_rect().shrink(0.5), wr, Stroke::new(1.0_f32, pal.border_hi));
        }
    }
}

pub(crate) const SWITCH_H: f32 = 34.0;

/// The connection switcher: a mark, the connection's name and kind, and a chevron.
pub(crate) fn switcher_button(
    ui: &mut egui::Ui,
    pal: &Palette,
    cfg: Option<&ConnConfig>,
    width: f32,
) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(width, SWITCH_H), egui::Sense::click());
    let fill = motion::mix(pal.control, pal.hover, motion::hover(ui, &r));
    let p = ui.painter();
    p.rect(rect, 9.0, fill, Stroke::new(1.0_f32, pal.border));
    let mark = egui::Rect::from_center_size(egui::pos2(rect.left() + 19.0, rect.center().y), egui::vec2(22.0, 22.0));
    match cfg {
        Some(c) => {
            icons::paint(ui, pal, c.driver, mark);
            let p = ui.painter();
            let clip =
                p.with_clip_rect(egui::Rect::from_min_max(rect.min, egui::pos2(rect.right() - 26.0, rect.bottom())));
            clip.text(
                egui::pos2(rect.left() + 38.0, rect.center().y - 7.0),
                Align2::LEFT_CENTER,
                &c.name,
                theme::semibold(13.0),
                pal.text,
            );
            clip.text(
                egui::pos2(rect.left() + 38.0, rect.center().y + 8.0),
                Align2::LEFT_CENTER,
                c.driver.label(),
                egui::FontId::proportional(11.0),
                pal.faint,
            );
        }
        None => {
            p.rect_stroke(mark.shrink(0.5), 6.0, Stroke::new(1.0_f32, pal.border_hi));
            p.text(mark.center(), Align2::CENTER_CENTER, "+", egui::FontId::proportional(14.0), pal.dim);
            p.text(
                egui::pos2(rect.left() + 38.0, rect.center().y),
                Align2::LEFT_CENTER,
                "No connection",
                egui::FontId::proportional(13.0),
                pal.dim,
            );
        }
    }
    p.text(
        egui::pos2(rect.right() - 14.0, rect.center().y),
        Align2::CENTER_CENTER,
        "⌄",
        egui::FontId::proportional(14.0),
        pal.dim,
    );
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A square button with one glyph.
pub(crate) fn square_button(ui: &mut egui::Ui, pal: &Palette, glyph: &str, size: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click());
    let enabled = ui.is_enabled();
    let fill = motion::mix(pal.control, pal.hover, if enabled { motion::hover(ui, &resp) } else { 0.0 });
    ui.painter().rect(rect, 9.0, fill, Stroke::new(1.0_f32, pal.border));
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(15.0),
        if enabled { pal.text } else { pal.faint },
    );
    hand(resp)
}

/// Looks like a search field, acts like a button (opens the finder).
pub(crate) fn search_field_button(ui: &mut egui::Ui, pal: &Palette, label: &str, keys: &str) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::click());
    let p = ui.painter();
    p.rect(rect, 9.0, motion::mix(pal.control, pal.hover, motion::hover(ui, &r)), Stroke::new(1.0_f32, pal.border));
    p.text(
        egui::pos2(rect.left() + 13.0, rect.center().y),
        Align2::LEFT_CENTER,
        "⌕",
        egui::FontId::proportional(15.0),
        pal.dim,
    );
    p.text(
        egui::pos2(rect.left() + 32.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.0),
        pal.dim,
    );
    let w = badge_width(p, keys, false);
    paint_badge(p, rect.right() - 7.0 - w, rect.center().y, keys, pal.dim, pal.content, Some(pal.border), None);
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A sidebar section title in sentence case, an optional count, and room for actions.
pub(crate) fn sidebar_section(
    ui: &mut egui::Ui,
    pal: &Palette,
    title: &str,
    count: Option<usize>,
    actions: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.set_height(22.0);
        ui.add_space(6.0);
        ui.label(RichText::new(title).size(12.5).color(pal.dim));
        if let Some(n) = count {
            badge(ui, &n.to_string(), pal.faint, pal.hover, None, None);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), actions);
    });
    ui.add_space(4.0);
}

pub(crate) fn menu_conn_row(ui: &mut egui::Ui, pal: &Palette, c: &ConnConfig, active: bool) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), egui::Sense::click());
    if active {
        ui.painter().rect_filled(rect, 7.0, pal.active);
    } else {
        ui.painter().rect_filled(rect, 7.0, pal.hover.gamma_multiply(motion::hover(ui, &r)));
    }
    let mark = egui::Rect::from_center_size(egui::pos2(rect.left() + 18.0, rect.center().y), egui::vec2(24.0, 24.0));
    icons::paint(ui, pal, c.driver, mark);
    let p = ui.painter().with_clip_rect(rect.shrink(4.0));
    p.text(
        egui::pos2(rect.left() + 38.0, rect.center().y - 8.0),
        Align2::LEFT_CENTER,
        &c.name,
        egui::FontId::proportional(13.0),
        pal.text,
    );
    p.text(
        egui::pos2(rect.left() + 38.0, rect.center().y + 9.0),
        Align2::LEFT_CENTER,
        format!("{} · {}", c.driver.short(), c.endpoint()),
        egui::FontId::proportional(11.0),
        pal.faint,
    );
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(crate) fn conn_row(ui: &mut egui::Ui, pal: &Palette, c: &ConnConfig) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), egui::Sense::click());
    ui.painter().rect_filled(rect, 8.0, pal.hover.gamma_multiply(motion::hover(ui, &resp)));
    let mark = egui::Rect::from_center_size(egui::pos2(rect.left() + 17.0, rect.center().y), egui::vec2(20.0, 20.0));
    icons::paint(ui, pal, c.driver, mark);
    let p = ui.painter().with_clip_rect(rect.shrink(2.0));
    p.circle_filled(egui::pos2(rect.right() - 12.0, rect.center().y), 3.5, tag_color(pal, &c.tag));
    let name = p.text(
        egui::pos2(rect.left() + 36.0, rect.center().y),
        Align2::LEFT_CENTER,
        &c.name,
        egui::FontId::proportional(13.5),
        pal.text,
    );
    p.text(
        egui::pos2(name.right() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        c.driver.short(),
        egui::FontId::proportional(11.5),
        pal.faint,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(crate) fn schema_row(ui: &mut egui::Ui, pal: &Palette, name: &str, open: bool) -> egui::Response {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 24.0), egui::Sense::click());
    ui.painter().rect_filled(rect, 6.0, pal.hover.gamma_multiply(motion::hover(ui, &resp)));
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        if open { "▾" } else { "▸" },
        egui::FontId::proportional(12.0),
        pal.faint,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 22.0, rect.center().y),
        Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(12.5),
        pal.dim,
    );
    hand(resp)
}

pub(crate) fn table_row(
    ui: &mut egui::Ui,
    pal: &Palette,
    name: &str,
    kind: RelKind,
    active: bool,
    indent: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::click());
    if active {
        ui.painter().rect_filled(rect, 8.0, pal.active);
    } else {
        ui.painter().rect_filled(rect, 8.0, pal.hover.gamma_multiply(motion::hover(ui, &resp)));
    }
    let x = rect.left() + if indent { 24.0 } else { 10.0 };
    let glyph = if kind == RelKind::View { "◫" } else { "▦" };
    let gcol = if active {
        pal.accent
    } else if kind == RelKind::View {
        pal.teal.gamma_multiply(0.8)
    } else {
        pal.faint
    };
    ui.painter().text(
        egui::pos2(x, rect.center().y),
        Align2::LEFT_CENTER,
        glyph,
        egui::FontId::proportional(13.0),
        gcol,
    );
    ui.painter().with_clip_rect(rect.shrink(2.0)).text(
        egui::pos2(x + 22.0, rect.center().y),
        Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(13.5),
        if active || resp.hovered() { pal.text } else { pal.dim },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
