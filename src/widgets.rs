// Small reusable pieces of the interface: buttons, fields, badges, the logo, modals and the
// frameless window chrome.

use super::*;

/// Corner radius of the window itself; square when maximized or fullscreen.
pub(crate) fn window_rounding(ctx: &egui::Context) -> f32 {
    let full = ctx.input(|i| i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false));
    if full {
        0.0
    } else {
        WINDOW_ROUNDING
    }
}

pub(crate) const WINDOW_ROUNDING: f32 = 12.0;

/// Empty title-bar space: drag to move the window, double-click to maximize.
/// Registered before the bar's own widgets so those still get their clicks.
pub(crate) fn title_drag(ui: &mut egui::Ui, rect: egui::Rect, id: &str) {
    let r = ui.interact(rect, ui.id().with(id), egui::Sense::click_and_drag());
    if r.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if r.double_clicked() {
        let max = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
    }
}

/// Minimize, maximize/restore and close, drawn with plain strokes.
pub(crate) fn window_buttons(ui: &mut egui::Ui, pal: &Palette) {
    let ctx = ui.ctx().clone();
    let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    ui.spacing_mut().item_spacing.x = 2.0;
    let button = |ui: &mut egui::Ui, danger: bool, label: &str| {
        let (rect, r) = ui.allocate_exact_size(egui::vec2(34.0, 28.0), egui::Sense::click());
        let t = motion::hover(ui, &r);
        ui.painter().rect_filled(rect, 7.0, (if danger { pal.red } else { pal.hover }).gamma_multiply(t));
        (rect, icon_action(ui, pal, r, label), t)
    };
    // Right to left: close first.
    let (rect, r, t) = button(ui, true, "Close");
    let c = rect.center();
    let col = motion::mix(pal.dim, Color32::WHITE, t);
    let st = Stroke::new(1.2_f32, col);
    ui.painter().line_segment([c + egui::vec2(-4.5, -4.5), c + egui::vec2(4.5, 4.5)], st);
    ui.painter().line_segment([c + egui::vec2(-4.5, 4.5), c + egui::vec2(4.5, -4.5)], st);
    if r.clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
    let (rect, r, t) = button(ui, false, if max { "Restore" } else { "Maximize" });
    let c = rect.center();
    let st = Stroke::new(1.2_f32, motion::mix(pal.dim, pal.text, t));
    if max {
        ui.painter().rect_stroke(
            egui::Rect::from_center_size(c + egui::vec2(-1.5, 1.5), egui::vec2(8.0, 8.0)),
            1.5,
            st,
        );
        ui.painter().line_segment([c + egui::vec2(-1.5, -4.5), c + egui::vec2(4.5, -4.5)], st);
        ui.painter().line_segment([c + egui::vec2(4.5, -4.5), c + egui::vec2(4.5, 1.5)], st);
    } else {
        ui.painter().rect_stroke(egui::Rect::from_center_size(c, egui::vec2(9.0, 9.0)), 1.5, st);
    }
    if r.clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
    }
    let (rect, r, t) = button(ui, false, "Minimize");
    let c = rect.center();
    let st = Stroke::new(1.2_f32, motion::mix(pal.dim, pal.text, t));
    ui.painter().line_segment([c + egui::vec2(-4.5, 0.0), c + egui::vec2(4.5, 0.0)], st);
    if r.clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }
}

/// Without a system frame the window needs its own resize edges.
pub(crate) fn resize_edges(ctx: &egui::Context) {
    use egui::viewport::ResizeDirection as D;
    use egui::CursorIcon as C;
    if ctx.input(|i| i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)) {
        return;
    }
    let r = ctx.screen_rect();
    let (e, k) = (5.0, 12.0);
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1));
    let edges = [
        (rect(r.left() + k, r.top(), r.right() - k, r.top() + e), D::North, C::ResizeNorth),
        (rect(r.left() + k, r.bottom() - e, r.right() - k, r.bottom()), D::South, C::ResizeSouth),
        (rect(r.left(), r.top() + k, r.left() + e, r.bottom() - k), D::West, C::ResizeWest),
        (rect(r.right() - e, r.top() + k, r.right(), r.bottom() - k), D::East, C::ResizeEast),
        (rect(r.left(), r.top(), r.left() + k, r.top() + k), D::NorthWest, C::ResizeNorthWest),
        (rect(r.right() - k, r.top(), r.right(), r.top() + k), D::NorthEast, C::ResizeNorthEast),
        (rect(r.left(), r.bottom() - k, r.left() + k, r.bottom()), D::SouthWest, C::ResizeSouthWest),
        (rect(r.right() - k, r.bottom() - k, r.right(), r.bottom()), D::SouthEast, C::ResizeSouthEast),
    ];
    egui::Area::new(egui::Id::new("resize-edges")).order(egui::Order::Foreground).fixed_pos(r.min).show(ctx, |ui| {
        for (i, (rect, dir, cursor)) in edges.into_iter().enumerate() {
            let resp = ui.interact(rect, egui::Id::new(("edge", i)), egui::Sense::drag()).on_hover_cursor(cursor);
            if resp.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
            }
        }
    });
}

/// A tag or state: tinted fill, faint border in the same hue, a dot.
pub(crate) fn status_pill(p: &egui::Painter, left_center: egui::Pos2, text: &str, color: Color32) {
    paint_badge(
        p,
        left_center.x,
        left_center.y,
        text,
        color,
        color.gamma_multiply(0.10),
        Some(color.gamma_multiply(0.5)),
        Some(color),
    );
}

pub(crate) const CONTROL_H: f32 = 30.0;

/// A read-only table that spans the full width: fixed widths for all but the last column,
/// which takes the rest. Rows are 32 px with a hairline between them.
pub(crate) fn simple_table(
    ui: &mut egui::Ui,
    pal: &Palette,
    headers: &[&str],
    widths: &[f32],
    rows: Vec<Vec<RichText>>,
    link_last_cell: impl Fn(usize) -> bool,
) -> Option<usize> {
    let mut clicked = None;
    egui::Frame::none().fill(pal.elevated).rounding(10.0).stroke(Stroke::new(1.0_f32, pal.border)).show(ui, |ui| {
        let width = ui.available_width();
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 0.0;
        let pad = 14.0;
        let mut draw = |ui: &mut egui::Ui, cells: Vec<RichText>, h: f32, row: Option<usize>, last: bool| {
            let header = row.is_none();
            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, h), egui::Sense::hover());
            if header {
                ui.painter().rect_filled(rect, egui::Rounding { nw: 10.0, ne: 10.0, sw: 0.0, se: 0.0 }, pal.header);
            }
            if !last {
                ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0_f32, pal.border));
            }
            let mut x = rect.left() + pad;
            for (i, text) in cells.into_iter().enumerate() {
                let w = widths.get(i).copied().unwrap_or(rect.right() - pad - x);
                let cell = egui::Rect::from_min_max(
                    egui::pos2(x, rect.top()),
                    egui::pos2((x + w - 10.0).min(rect.right() - pad), rect.bottom()),
                );
                let mut child =
                    ui.new_child(egui::UiBuilder::new().max_rect(cell).layout(Layout::left_to_right(Align::Center)));
                child.set_clip_rect(cell.intersect(ui.clip_rect()));
                if i + 1 == headers.len() && row.is_some_and(&link_last_cell) {
                    if child.link(text.color(pal.accent)).on_hover_text("Open referenced table").clicked() {
                        clicked = row;
                    }
                } else {
                    child.add(egui::Label::new(text).truncate().selectable(!header));
                }
                x += w;
            }
        };
        let head: Vec<RichText> =
            headers.iter().map(|h| RichText::new(*h).size(11.5).strong().color(pal.faint)).collect();
        let n = rows.len();
        draw(ui, head, 32.0, None, n == 0);
        for (i, r) in rows.into_iter().enumerate() {
            draw(ui, r, 32.0, Some(i), i + 1 == n);
        }
    });
    clicked
}

// --- drawing helpers --------------------------------------------------------------------

pub(crate) fn install_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontFamily};
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("inter".into(), FontData::from_static(include_bytes!("../assets/fonts/Inter-Regular.ttf")));
    fonts
        .font_data
        .insert("inter-semi".into(), FontData::from_static(include_bytes!("../assets/fonts/Inter-SemiBold.ttf")));
    fonts
        .font_data
        .insert("grotesk".into(), FontData::from_static(include_bytes!("../assets/fonts/SpaceGrotesk-SemiBold.ttf")));
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let dir = std::path::Path::new(&windir).join("Fonts");
    let load = |name: &str| std::fs::read(dir.join(name)).ok();
    // Fallbacks for anything the Latin subsets of Inter do not cover.
    let mut fallback: Vec<String> = Vec::new();
    if let Some(bytes) = load("segoeui.ttf") {
        fonts.font_data.insert("segoe".into(), FontData::from_owned(bytes));
        fallback.push("segoe".into());
    }
    if let Some(bytes) = load("seguisym.ttf") {
        fonts.font_data.insert("symbols".into(), FontData::from_owned(bytes));
        fallback.push("symbols".into());
    }
    let defaults = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let chain = |first: &str| {
        let mut v = vec![first.to_string()];
        v.extend(fallback.iter().cloned());
        v.extend(defaults.iter().cloned());
        v
    };
    fonts.families.insert(FontFamily::Proportional, chain("inter"));
    fonts.families.insert(FontFamily::Name("semibold".into()), chain("inter-semi"));
    fonts.families.insert(FontFamily::Name("brand".into()), chain("grotesk"));
    for name in ["CascadiaMono.ttf", "consola.ttf"] {
        if let Some(bytes) = load(name) {
            fonts.font_data.insert("mono".into(), FontData::from_owned(bytes));
            fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "mono".into());
            break;
        }
    }
    if fallback.iter().any(|f| f == "symbols") {
        fonts.families.entry(FontFamily::Monospace).or_default().push("symbols".into());
    }
    ctx.set_fonts(fonts);
}

pub(crate) fn tag_color(pal: &Palette, tag: &str) -> Color32 {
    match tag {
        "prod" | "production" => pal.red,
        "staging" => pal.amber,
        "dev" | "development" => pal.green,
        "test" | "testing" => pal.teal,
        "local" => pal.dim,
        _ => pal.faint,
    }
}

/// The Tabula mark: a 3×3 table whose filled cells spell a T, with one active cell
/// like a cursor on the selected row. Drawn on a 64-unit grid, as in the brand sheet.
pub(crate) fn logo(ui: &mut egui::Ui, pal: &Palette, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    paint_logo(ui.painter(), rect, pal);
}

pub(crate) fn paint_logo(p: &egui::Painter, rect: egui::Rect, pal: &Palette) {
    // Laid out on whole pixels so the gaps stay open at small sizes: at the 64-unit
    // brand size the gap is 4 units, but never less than 2 pt here.
    let size = rect.width();
    let snap = |v: f32| p.round_to_pixel(v);
    let pad = if size <= 32.0 { 0.0 } else { size * 4.0 / 64.0 };
    let gap = (size * 4.0 / 64.0).max(2.0);
    let cell = ((size - 2.0 * pad - 2.0 * gap) / 3.0).floor();
    let at = |col: f32, row: f32| {
        let min = egui::pos2(snap(rect.left() + pad + col * (cell + gap)), snap(rect.top() + pad + row * (cell + gap)));
        egui::Rect::from_min_size(min, egui::vec2(cell, cell))
    };
    let round = (cell * 0.25).max(1.0);
    for (c, r) in [(0.0, 0.0), (1.0, 0.0), (2.0, 0.0), (1.0, 1.0)] {
        p.rect_filled(at(c, r), round, pal.text);
    }
    p.rect_filled(at(1.0, 2.0), round, pal.accent);
    // Empty cells: an outline drawn inside the cell, dropped at favicon size.
    if size > 16.0 {
        let w = (cell / 8.0).clamp(1.0, 2.0);
        for (c, r) in [(0.0, 1.0), (2.0, 1.0), (0.0, 2.0), (2.0, 2.0)] {
            p.rect_stroke(at(c, r).shrink(w / 2.0), (round - w / 2.0).max(0.5), Stroke::new(w, pal.faint));
        }
    }
}

pub(crate) fn action_size(ui: &egui::Ui) -> f32 {
    // Scale dense toolbar actions more gently than body text within the 30-point control height.
    12.5 + (egui::TextStyle::Button.resolve(ui.style()).size - 13.0) * 0.4
}

pub(crate) fn accent_button(ui: &mut egui::Ui, pal: &Palette, label: &str) -> egui::Response {
    let hi = motion::mix(pal.accent, Color32::WHITE, if pal.dark { 0.14 } else { 0.04 });
    eased_button(ui, RichText::new(label).strong().color(pal.on_accent), pal.accent, hi, Stroke::NONE)
}

pub(crate) fn soft_button(ui: &mut egui::Ui, pal: &Palette, label: &str) -> egui::Response {
    eased_button(
        ui,
        RichText::new(label).color(pal.text),
        pal.control,
        pal.hover,
        Stroke::new(1.0_f32, pal.border),
    )
}

/// A text button whose fill eases to `hot` under the pointer and dips while pressed. The hover
/// state is read from the previous frame (the response only exists after the button is added).
fn eased_button(ui: &mut egui::Ui, text: RichText, fill: Color32, hot: Color32, stroke: Stroke) -> egui::Response {
    let text = text.size(action_size(ui));
    let id = ui.next_auto_id().with("eased-button");
    let (was_hot, was_down) = ui.ctx().data(|d| d.get_temp::<(bool, bool)>(id)).unwrap_or_default();
    let t = motion::ease_out(ui.ctx().animate_bool_with_time(id, was_hot && ui.is_enabled(), motion::FAST));
    let press = motion::ease_out(ui.ctx().animate_bool_with_time(id.with("down"), was_down, 0.08));
    let colour = motion::mix(motion::mix(fill, hot, t), fill, press * 0.6);
    let resp =
        ui.add(egui::Button::new(text).fill(colour).stroke(stroke).rounding(7.0).min_size(egui::vec2(0.0, CONTROL_H)));
    let state = (resp.hovered(), resp.is_pointer_button_down_on());
    ui.ctx().data_mut(|d| d.insert_temp(id, state));
    resp
}

/// Share the tooltip and accessible name across custom-painted icon buttons.
pub(crate) fn icon_action(ui: &egui::Ui, pal: &Palette, r: egui::Response, label: &str) -> egui::Response {
    let enabled = r.enabled() && r.sense.click;
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    if enabled && r.has_focus() {
        ui.painter().rect_stroke(r.rect.shrink(1.0), 6.0, Stroke::new(2.0_f32, pal.accent));
        if r.gained_focus() {
            r.scroll_to_me(None);
        }
    }
    hand(r).on_hover_text(label)
}

#[test]
fn icon_actions_show_focus_and_announce_names() {
    let ctx = egui::Context::default();
    let pal = Palette::dark();
    let draw = |events| {
        ctx.run(egui::RawInput { events, ..Default::default() }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                refresh_button(ui, &pal, true, true, "Loading");
                small_icon(ui, &pal, "+", "New connection");
                sidebar_toggle(ui, &pal, true);
            });
        })
    };
    draw(vec![]);
    for name in ["New connection", "Show sidebar (Ctrl+B)"] {
        let output = draw(vec![egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(output.platform_output.events.iter().any(|e| e.widget_info().label.as_deref() == Some(name)));
        assert!(output.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Rect(r) if r.stroke == Stroke::new(2.0_f32, pal.accent))
        }));
    }
}

/// A square button with one glyph, the same height as every other control.
pub(crate) fn icon_button(ui: &mut egui::Ui, pal: &Palette, glyph: &str, label: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(CONTROL_H, CONTROL_H), egui::Sense::click());
    let enabled = ui.is_enabled();
    let fill = motion::mix(pal.control, pal.hover, if enabled { motion::hover(ui, &resp) } else { 0.0 });
    ui.painter().rect(rect, 7.0, fill, Stroke::new(1.0_f32, pal.border));
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(15.0),
        if enabled { pal.text } else { pal.faint },
    );
    icon_action(ui, pal, resp, label)
}

/// The show/hide sidebar button: a small window outline with its left column filled.
pub(crate) fn sidebar_toggle(ui: &mut egui::Ui, pal: &Palette, hidden: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
    let hot = motion::hover(ui, &resp);
    let p = ui.painter();
    p.rect_filled(rect, 6.0, pal.hover.gamma_multiply(hot));
    let c = motion::mix(pal.dim, pal.text, hot);
    let frame = egui::Rect::from_center_size(rect.center(), egui::vec2(14.0, 12.0));
    p.rect_stroke(frame, 2.5, Stroke::new(1.3_f32, c));
    let col = egui::Rect::from_min_max(frame.min, egui::pos2(frame.left() + 5.0, frame.bottom()));
    if hidden {
        p.vline(col.right(), frame.y_range(), Stroke::new(1.3_f32, c));
    } else {
        p.rect_filled(col, egui::Rounding { nw: 2.5, sw: 2.5, ne: 0.0, se: 0.0 }, c);
    }
    let tip = if hidden { "Show sidebar (Ctrl+B)" } else { "Hide sidebar (Ctrl+B)" };
    icon_action(ui, pal, resp, tip)
}

pub(crate) fn small_icon(ui: &mut egui::Ui, pal: &Palette, glyph: &str, label: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
    let enabled = ui.is_enabled();
    if enabled {
        ui.painter().rect_filled(rect, 6.0, pal.hover.gamma_multiply(motion::hover(ui, &resp)));
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(14.0),
        motion::mix(pal.dim, pal.text, motion::hover(ui, &resp)),
    );
    icon_action(ui, pal, resp, label)
}

/// A single-line text field with comfortable padding; every field in the app uses it.
pub(crate) fn field(text: &mut String) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).margin(egui::vec2(10.0, 6.0))
}

/// A font-size slider: slim rail and handle, value shown beside it at control height.
pub(crate) fn size_slider(ui: &mut egui::Ui, pal: &Palette, value: &mut f32, range: std::ops::RangeInclusive<f32>) {
    ui.horizontal(|ui| {
        ui.scope(|ui| {
            ui.spacing_mut().interact_size.y = 16.0;
            ui.spacing_mut().slider_width = 200.0;
            ui.spacing_mut().slider_rail_height = 4.0;
            ui.visuals_mut().widgets.inactive.bg_fill = pal.border_hi;
            ui.add(egui::Slider::new(value, range).step_by(0.5).show_value(false));
        });
        ui.add_space(6.0);
        ui.label(RichText::new(format!("{:.1} px", value)).size(12.5).color(pal.dim));
    });
}

/// A small pill with a number, next to a title.
pub(crate) fn count_badge(ui: &mut egui::Ui, pal: &Palette, text: &str) {
    badge(ui, text, pal.dim, pal.hover, None, None);
}

/// Text centred on its baseline: every label in a badge sits at the same height
/// whatever its letters, using the ink box of a digit as the reference.
pub(crate) fn centered_text(
    p: &egui::Painter,
    center: egui::Pos2,
    text: &str,
    font: egui::FontId,
    color: Color32,
) -> egui::Rect {
    let g = p.layout_no_wrap(text.to_string(), font.clone(), color);
    let reference = p.layout_no_wrap("0".to_string(), font, color);
    let ink = reference.mesh_bounds;
    let pos = egui::pos2(p.round_to_pixel(center.x - g.size().x / 2.0), p.round_to_pixel(center.y - ink.center().y));
    let r = egui::Rect::from_min_size(pos, g.size());
    p.galley(pos, g, color);
    r
}

pub(crate) const BADGE_H: f32 = 20.0;

pub(crate) fn badge_width(p: &egui::Painter, text: &str, dot: bool) -> f32 {
    let w = p.layout_no_wrap(text.to_string(), egui::FontId::proportional(11.5), Color32::WHITE).size().x;
    (w + 16.0 + if dot { 11.0 } else { 0.0 }).max(BADGE_H)
}

/// Paint a badge whose left edge is at `left`, vertically centred on `cy`.
pub(crate) fn paint_badge(
    p: &egui::Painter,
    left: f32,
    cy: f32,
    text: &str,
    fg: Color32,
    fill: Color32,
    border: Option<Color32>,
    dot: Option<Color32>,
) -> egui::Rect {
    let w = badge_width(p, text, dot.is_some());
    let rect = egui::Rect::from_min_size(
        egui::pos2(p.round_to_pixel(left), p.round_to_pixel(cy - BADGE_H / 2.0)),
        egui::vec2(w, BADGE_H),
    );
    p.rect_filled(rect, 6.0, fill);
    if let Some(b) = border {
        p.rect_stroke(rect.shrink(0.75), 6.0, Stroke::new(1.5_f32, b));
    }
    let mut text_center = rect.center();
    if let Some(d) = dot {
        p.circle_filled(egui::pos2(rect.left() + 10.0, rect.center().y), 3.0, d);
        text_center.x += 5.5;
    }
    centered_text(p, text_center, text, egui::FontId::proportional(11.5), fg);
    rect
}

/// One badge style for counts, tags, states and keys: 20 pt tall, 8 pt side padding.
pub(crate) fn badge(
    ui: &mut egui::Ui,
    text: &str,
    fg: Color32,
    fill: Color32,
    border: Option<Color32>,
    dot: Option<Color32>,
) -> egui::Response {
    let w = badge_width(ui.painter(), text, dot.is_some());
    let (rect, r) = ui.allocate_exact_size(egui::vec2(w, BADGE_H), egui::Sense::hover());
    paint_badge(ui.painter(), rect.left(), rect.center().y, text, fg, fill, border, dot);
    r
}

/// Text-only button, for secondary actions in a row of controls.
/// The pointing hand over anything clickable and enabled. Plain `egui::Button`s get it from
/// `Visuals::interact_cursor` (see `theme::apply`); everything drawn by hand passes its
/// response through here.
pub(crate) fn hand(r: egui::Response) -> egui::Response {
    if r.enabled() && r.sense.click {
        r.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        r
    }
}

/// A destructive action: white on red.
pub(crate) fn danger_button(ui: &mut egui::Ui, pal: &Palette, label: &str) -> egui::Response {
    let hi = motion::mix(pal.red, Color32::WHITE, 0.12);
    eased_button(ui, RichText::new(label).strong().color(Color32::WHITE), pal.red, hi, Stroke::NONE)
}

/// One entry in a vertical section list (the settings window's left column).
pub(crate) fn nav_item(ui: &mut egui::Ui, pal: &Palette, label: &str, selected: bool) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
    let on = motion::toggle(ui.ctx(), r.id, selected, motion::MEDIUM);
    let hot = if selected { 0.0 } else { motion::hover(ui, &r) };
    ui.painter().rect(rect, 7.0, pal.active.gamma_multiply(on), Stroke::new(1.0_f32, pal.border_hi.gamma_multiply(on)));
    ui.painter().rect_filled(rect, 7.0, pal.hover.gamma_multiply(hot * 0.7));
    ui.painter().text(
        egui::pos2(rect.left() + 10.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.0),
        motion::mix(pal.dim, pal.text, on.max(hot)),
    );
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(crate) fn link_button(ui: &mut egui::Ui, pal: &Palette, label: &str) -> egui::Response {
    let font = egui::FontId::proportional(13.0);
    let g = ui.painter().layout_no_wrap(label.to_string(), font, pal.dim);
    let (rect, r) = ui.allocate_exact_size(egui::vec2(g.size().x + 16.0, CONTROL_H), egui::Sense::click());
    ui.painter().rect_filled(rect, 7.0, pal.hover.gamma_multiply(motion::hover(ui, &r)));
    ui.painter().galley(rect.center() - g.size() / 2.0, g, motion::mix(pal.dim, pal.text, motion::hover(ui, &r)));
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Page-level view switch: glyph + label, the chosen one on a soft pill.
pub(crate) fn view_tabs(ui: &mut egui::Ui, pal: &Palette, items: &[(&str, &str)], selected: usize) -> Option<usize> {
    let mut clicked = None;
    ui.spacing_mut().item_spacing.x = 4.0;
    let font = egui::FontId::proportional(13.5);
    let galleys: Vec<_> =
        items.iter().map(|(_, label)| ui.painter().layout_no_wrap(label.to_string(), font.clone(), pal.text)).collect();
    // Lay the tabs out first so the selection pill can be painted underneath, gliding between them.
    let rects: Vec<_> = galleys
        .iter()
        .map(|g| ui.allocate_exact_size(egui::vec2(g.size().x + 46.0, 32.0), egui::Sense::click()))
        .collect();
    let id = ui.id().with("view-tabs");
    if let Some((sel, _)) = rects.get(selected) {
        let left = motion::glide(ui.ctx(), id.with("l"), sel.left());
        let right = motion::glide(ui.ctx(), id.with("r"), sel.right());
        let pill = egui::Rect::from_x_y_ranges(left..=right, sel.y_range());
        ui.painter().rect_filled(pill, 8.0, pal.active);
    }
    for (i, ((glyph, _), (g, (rect, r)))) in items.iter().zip(galleys.into_iter().zip(rects)).enumerate() {
        let on = i == selected;
        let hot = motion::hover(ui, &r);
        if !on {
            ui.painter().rect_filled(rect, 8.0, pal.hover.gamma_multiply(hot));
        }
        let on_t = motion::toggle(ui.ctx(), r.id, on, motion::MEDIUM);
        let color = motion::mix(motion::mix(pal.dim, pal.text, hot), pal.text, on_t);
        ui.painter().text(
            egui::pos2(rect.left() + 13.0, rect.center().y),
            Align2::LEFT_CENTER,
            *glyph,
            egui::FontId::proportional(13.0),
            motion::mix(pal.faint, pal.accent, on_t),
        );
        ui.painter().galley(egui::pos2(rect.left() + 33.0, rect.center().y - g.size().y / 2.0), g, color);
        if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !on {
            clicked = Some(i);
        }
    }
    clicked
}

/// A segmented control: one track, equal-height segments, the chosen one raised.
/// Returns the index that was clicked, if any.
pub(crate) fn segmented(ui: &mut egui::Ui, pal: &Palette, labels: &[&str], selected: usize) -> Option<usize> {
    let font = egui::FontId::proportional(12.5);
    let pad = 2.0;
    let galleys: Vec<_> =
        labels.iter().map(|l| ui.painter().layout_no_wrap(l.to_string(), font.clone(), pal.text)).collect();
    let widths: Vec<f32> = galleys.iter().map(|g| (g.size().x + 24.0).max(56.0)).collect();
    let total = widths.iter().sum::<f32>() + pad * 2.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(total, CONTROL_H), egui::Sense::hover());
    ui.painter().rect(rect, 7.0, pal.control, Stroke::new(1.0_f32, pal.border));
    let mut x = rect.left() + pad;
    let segs: Vec<egui::Rect> = widths
        .iter()
        .map(|w| {
            let seg = egui::Rect::from_min_size(egui::pos2(x, rect.top() + pad), egui::vec2(*w, CONTROL_H - pad * 2.0));
            x += w;
            seg
        })
        .collect();
    // The thumb slides to the selected segment.
    let id = ui.id().with(("segmented", labels.first().copied().unwrap_or("")));
    if let Some(sel) = segs.get(selected) {
        let left = motion::glide(ui.ctx(), id.with("l"), sel.left());
        let right = motion::glide(ui.ctx(), id.with("r"), sel.right());
        let thumb = egui::Rect::from_x_y_ranges(left..=right, sel.y_range());
        ui.painter().rect(thumb, 5.0, pal.active, Stroke::new(1.0_f32, pal.border_hi));
    }
    let mut clicked = None;
    for (i, (g, seg)) in galleys.into_iter().zip(segs).enumerate() {
        let r = hand(ui.interact(seg, ui.id().with(("seg", labels[i], i)), egui::Sense::click()));
        let on = i == selected;
        let hot = if on { 0.0 } else { motion::hover(ui, &r) };
        ui.painter().rect_filled(seg.shrink(1.0), 5.0, pal.hover.gamma_multiply(hot * 0.7));
        let on_t = motion::toggle(ui.ctx(), r.id, on, motion::MEDIUM);
        let color = motion::mix(motion::mix(pal.dim, pal.text, hot), pal.text, on_t);
        ui.painter().galley(seg.center() - g.size() / 2.0, g, color);
        if r.clicked() && !on {
            clicked = Some(i);
        }
    }
    clicked
}

pub(crate) fn section(ui: &mut egui::Ui, pal: &Palette, title: &str) {
    ui.label(RichText::new(title).size(12.5).color(pal.dim));
    ui.add_space(4.0);
}

pub(crate) fn card(ui: &mut egui::Ui, pal: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(pal.elevated)
        .rounding(10.0)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

pub(crate) fn field_label(ui: &mut egui::Ui, pal: &Palette, text: &str) {
    ui.label(RichText::new(text).color(pal.dim));
}

pub(crate) fn modal(ctx: &egui::Context, pal: &Palette, id: &str, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    // Fade the backdrop in and let the card rise a few points while it fades in.
    let t = motion::ease_out(motion::since_shown(ctx, egui::Id::new(("modal", id))) / motion::SLOW);
    egui::Area::new(egui::Id::new("modal-backdrop")).order(egui::Order::Middle).fixed_pos(egui::Pos2::ZERO).show(
        ctx,
        |ui| {
            let rect = ctx.screen_rect();
            ui.allocate_rect(rect, egui::Sense::click());
            let alpha = if pal.dark { 150.0 } else { 80.0 } * t;
            ui.painter().rect_filled(rect, window_rounding(ctx), Color32::from_black_alpha(alpha as u8));
        },
    );
    egui::Area::new(egui::Id::new(id))
        .order(egui::Order::Foreground)
        .anchor(Align2::CENTER_CENTER, [0.0, (1.0 - t) * 14.0])
        .show(ctx, |ui| {
            ui.set_opacity(t);
            egui::Frame::none()
                .fill(pal.elevated)
                .rounding(14.0)
                .stroke(Stroke::new(1.0_f32, pal.border_hi))
                .shadow(egui::epaint::Shadow {
                    offset: egui::vec2(0.0, 16.0),
                    blur: 40.0,
                    spread: 0.0,
                    color: Color32::from_black_alpha((110.0 * t) as u8),
                })
                .inner_margin(22.0)
                .show(ui, |ui| {
                    ui.set_width(width);
                    add(ui);
                });
        });
}

pub(crate) fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Placeholder rows with a highlight sweeping across them, shown while a list loads.
pub(crate) fn skeleton(ui: &mut egui::Ui, pal: &Palette, rows: usize, row_h: f32) {
    let sweep = (ui.ctx().input(|i| i.time) as f32 * 0.8).fract();
    ui.ctx().request_repaint();
    for i in 0..rows {
        let width = ui.available_width() * [0.72, 0.55, 0.8, 0.62, 0.48, 0.7, 0.58][i % 7];
        let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), row_h), egui::Sense::hover());
        let bar = egui::Rect::from_min_size(
            egui::pos2(row.left() + 10.0, row.center().y - 5.0),
            egui::vec2(width - 10.0, 10.0),
        );
        ui.painter().rect_filled(bar, 5.0, pal.hover);
        // The sweep runs diagonally: lower rows trail a little behind.
        let x = bar.left() - 60.0 + (bar.width() + 120.0) * ((sweep - i as f32 * 0.04).rem_euclid(1.0));
        let shine = egui::Rect::from_center_size(egui::pos2(x, bar.center().y), egui::vec2(60.0, 10.0)).intersect(bar);
        if shine.is_positive() {
            ui.painter().rect_filled(shine, 5.0, pal.active);
        }
    }
}

/// Points along a circle arc (screen angles: 0 = right, growing clockwise).
fn arc_points(c: egui::Pos2, r: f32, from: f32, to: f32) -> Vec<egui::Pos2> {
    let steps = ((to - from).abs() * r / 2.0).clamp(12.0, 64.0) as usize;
    (0..=steps)
        .map(|i| {
            let a = from + (to - from) * i as f32 / steps as f32;
            c + egui::vec2(a.cos(), a.sin()) * r
        })
        .collect()
}

/// The refresh glyph, drawn rather than taken from a font so it sits exactly centred: an open
/// ring with the gap at the top and an arrowhead closing it clockwise.
fn paint_refresh(p: &egui::Painter, c: egui::Pos2, r: f32, color: Color32) {
    use std::f32::consts::{FRAC_PI_2, TAU};
    let gap = 0.95;
    let (from, to) = (-FRAC_PI_2 + gap / 2.0, -FRAC_PI_2 + TAU - gap / 2.0);
    let w = (r * 0.17).max(1.4);
    p.add(egui::Shape::line(arc_points(c, r, from, to - 0.25), Stroke::new(w, color)));
    // Arrowhead at the end of the ring, pointing along it.
    let end = c + egui::vec2(to.cos(), to.sin()) * r;
    let along = egui::vec2(-to.sin(), to.cos());
    let out = egui::vec2(to.cos(), to.sin());
    let h = r * 0.8;
    let tip = end + along * h * 0.55;
    let back = end - along * h * 0.45;
    p.add(egui::Shape::convex_polygon(vec![tip, back + out * h * 0.55, back - out * h * 0.55], color, Stroke::NONE));
}

/// An arc chasing itself round a ring: the app's one busy indicator for small spaces.
pub(crate) fn paint_spinner(ctx: &egui::Context, p: &egui::Painter, c: egui::Pos2, r: f32, color: Color32) {
    use std::f32::consts::TAU;
    let t = ctx.input(|i| i.time) as f32;
    let start = t * TAU * 0.9;
    let len = TAU * (0.42 + 0.26 * (t * 2.4).sin());
    let w = (r * 0.2).max(1.5);
    p.circle_stroke(c, r, Stroke::new(w, color.gamma_multiply(0.18)));
    p.add(egui::Shape::line(arc_points(c, r, start, start + len), Stroke::new(w, color)));
    ctx.request_repaint();
}

/// A small inline busy indicator (status bar, "Running…").
pub(crate) fn spinner(ui: &mut egui::Ui, pal: &Palette, size: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    paint_spinner(ui.ctx(), ui.painter(), rect.center(), size * 0.38, pal.accent);
    resp
}

/// Refresh that turns into its own spinner while `busy` (and cannot be clicked then), so the
/// action and its progress share one place. `small` is the borderless sidebar size.
pub(crate) fn refresh_button(ui: &mut egui::Ui, pal: &Palette, small: bool, busy: bool, label: &str) -> egui::Response {
    let side = if small { 22.0 } else { CONTROL_H };
    let sense = if busy { egui::Sense::hover() } else { egui::Sense::click() };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side), sense);
    let hover = if busy { 0.0 } else { motion::hover(ui, &resp) };
    let p = ui.painter();
    if small {
        p.rect_filled(rect, 6.0, pal.hover.gamma_multiply(hover));
    } else {
        p.rect(rect, 7.0, motion::mix(pal.control, pal.hover, hover), Stroke::new(1.0_f32, pal.border));
    }
    let t = motion::toggle(ui.ctx(), resp.id.with("busy"), busy, motion::FAST);
    let r = side * if small { 0.27 } else { 0.25 };
    let idle = if small { motion::mix(pal.dim, pal.text, hover) } else { pal.text };
    if t < 1.0 {
        paint_refresh(p, rect.center(), r, idle.gamma_multiply(1.0 - t));
    }
    if t > 0.0 {
        paint_spinner(ui.ctx(), p, rect.center(), r, pal.accent.gamma_multiply(t));
    }
    icon_action(ui, pal, resp, label)
}

/// A 9×9 dot matrix with a light sweeping across it diagonally, echoing the logo's grid:
/// the loader for whole-page waits such as opening a connection. `dot` is one dot's size.
pub(crate) fn matrix_loader(ui: &mut egui::Ui, pal: &Palette, dot: f32) -> egui::Response {
    const N: usize = 9;
    let gap = dot * 0.6;
    let side = N as f32 * dot + (N - 1) as f32 * gap;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    let t = ui.input(|i| i.time) as f32;
    let p = ui.painter();
    for row in 0..N {
        for col in 0..N {
            // A soft band moving from the top-left corner to the bottom-right, then again.
            let d = (row + col) as f32 / (2 * (N - 1)) as f32;
            let v = sweep(t, d, 3.2);
            let c =
                rect.min + egui::vec2(col as f32 * (dot + gap), row as f32 * (dot + gap)) + egui::vec2(dot, dot) / 2.0;
            let s = dot * (0.7 + 0.3 * v);
            let color = motion::mix(pal.border_hi, pal.accent, v);
            p.rect_filled(egui::Rect::from_center_size(c, egui::vec2(s, s)), s * 0.28, color);
        }
    }
    ui.ctx().request_repaint();
    resp
}

/// Brightness (0–1) of the loaders' travelling light at position `d` (0 = start, 1 = end)
/// at time `t`. Shared so the matrix and the text under it shine in step.
/// `sharp` narrows the band (higher is narrower).
fn sweep(t: f32, d: f32, sharp: f32) -> f32 {
    let phase = (t * 0.7 - d * 0.75 + 0.12).rem_euclid(1.0) - 0.12;
    if phase < 0.0 {
        // A short soft lead-in so the light fades up instead of switching on.
        return (1.0 + phase / 0.12).powi(2) * 0.6;
    }
    (1.0 - (phase * sharp).min(1.0)).powi(2)
}

/// Centred text with the same light sweeping through it, left to right, as the matrix loader.
pub(crate) fn shimmer_label(ui: &mut egui::Ui, pal: &Palette, text: &str, size: f32) -> egui::Response {
    let t = ui.input(|i| i.time) as f32;
    let n = text.chars().count().max(1) as f32;
    let mut job = egui::text::LayoutJob::default();
    for (i, ch) in text.chars().enumerate() {
        let v = sweep(t, (i as f32 + 0.5) / n, 1.8);
        let color = motion::mix(pal.dim, motion::mix(pal.text, pal.accent, 0.6), v);
        job.append(
            ch.encode_utf8(&mut [0; 4]),
            0.0,
            egui::TextFormat { font_id: egui::FontId::proportional(size), color, ..Default::default() },
        );
    }
    ui.ctx().request_repaint();
    ui.label(job)
}
