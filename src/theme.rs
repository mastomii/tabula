// Colours, type and spacing for Tabula.
//
// Surfaces are neutral; the Tabula brand colours (Ink #0E1B2C, Teal #0A9C88, Mint #2DD4BF,
// Mist #F3F5F8) are used as accents only. Inter is the interface face, Space Grotesk the
// wordmark.

use egui::{Color32, Context, FontId, Rounding, Stroke, TextStyle};

/// Font size limits for the data grid and the SQL editor.
pub const DATA_MIN_FONT_SIZE: f32 = 11.0;
pub const DATA_MAX_FONT_SIZE: f32 = 24.0;
pub const EDITOR_MIN_FONT_SIZE: f32 = 11.0;
pub const EDITOR_MAX_FONT_SIZE: f32 = 28.0;

/// Environment tags a connection can carry; each has a colour (see `tag_color`).
pub const TAGS: [&str; 5] = ["local", "dev", "test", "staging", "prod"];

pub const SIDEBAR_WIDTH_DEFAULT: f32 = 260.0;

#[derive(Clone, Copy, Hash)]
pub struct Palette {
    pub window: Color32,
    pub content: Color32,
    pub toolbar: Color32,
    pub elevated: Color32,
    pub control: Color32,
    pub hover: Color32,
    pub active: Color32,
    pub border: Color32,
    pub border_hi: Color32,
    pub text: Color32,
    pub dim: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub selection: Color32,
    pub header: Color32,
    pub row_alt: Color32,
    pub green: Color32,
    pub amber: Color32,
    pub red: Color32,
    pub teal: Color32,
    pub dark: bool,
}

impl Palette {
    /// Blend from `a` to `b` (0 = a, 1 = b), for the light/dark crossfade. `dark` follows
    /// whichever side the blend is nearer to.
    pub fn blend(a: &Palette, b: &Palette, t: f32) -> Palette {
        let m = |x: Color32, y: Color32| crate::motion::mix(x, y, t);
        Palette {
            window: m(a.window, b.window),
            content: m(a.content, b.content),
            toolbar: m(a.toolbar, b.toolbar),
            elevated: m(a.elevated, b.elevated),
            control: m(a.control, b.control),
            hover: m(a.hover, b.hover),
            active: m(a.active, b.active),
            border: m(a.border, b.border),
            border_hi: m(a.border_hi, b.border_hi),
            text: m(a.text, b.text),
            dim: m(a.dim, b.dim),
            faint: m(a.faint, b.faint),
            accent: m(a.accent, b.accent),
            on_accent: m(a.on_accent, b.on_accent),
            selection: m(a.selection, b.selection),
            header: m(a.header, b.header),
            row_alt: m(a.row_alt, b.row_alt),
            green: m(a.green, b.green),
            amber: m(a.amber, b.amber),
            red: m(a.red, b.red),
            teal: m(a.teal, b.teal),
            dark: if t < 0.5 { a.dark } else { b.dark },
        }
    }

    /// Neutral surfaces; the Tabula brand colours are accents only.
    /// Dark: near-black graphite, Mint #2DD4BF for focus and primary actions.
    /// Light: soft grey-white, with a deeper teal for small text and white button labels.
    /// Ink #0E1B2C is used only as the text colour on Mint.
    /// Green = added/ok, amber = pending, red = delete/error.
    pub fn dark() -> Self {
        Palette {
            window: rgb(0x0B0B0C),
            content: rgb(0x121213),
            toolbar: rgb(0x121213),
            elevated: rgb(0x19191B),
            control: rgb(0x18181A),
            hover: rgb(0x202022),
            active: rgb(0x27272A),
            border: rgb(0x242427),
            border_hi: rgb(0x34343A),
            text: rgb(0xE6E6E8),
            dim: rgb(0xACACB4),
            faint: rgb(0x93939C),
            accent: rgb(0x2DD4BF),
            on_accent: rgb(0x0E1B2C),
            selection: rgb(0x16302D),
            header: rgb(0x121213),
            row_alt: rgb(0x121213),
            green: rgb(0x4CC38A),
            amber: rgb(0xE2A83E),
            red: rgb(0xEF6A62),
            teal: rgb(0x2DD4BF),
            dark: true,
        }
    }

    pub fn light() -> Self {
        Palette {
            window: rgb(0xE9EBEE),
            content: rgb(0xF6F7F9),
            toolbar: rgb(0xF6F7F9),
            elevated: rgb(0xFAFBFC),
            control: rgb(0xFCFCFD),
            hover: rgb(0xE6E9ED),
            active: rgb(0xDDE1E6),
            border: rgb(0xDCE0E5),
            border_hi: rgb(0xC9CFD6),
            text: rgb(0x2B323B),
            dim: rgb(0x505964),
            faint: rgb(0x5B6571),
            accent: rgb(0x007567),
            on_accent: rgb(0xFFFFFF),
            selection: rgb(0xCFEAE5),
            header: rgb(0xF6F7F9),
            row_alt: rgb(0xF6F7F9),
            green: rgb(0x126839),
            amber: rgb(0x835512),
            red: rgb(0xB43932),
            teal: rgb(0x007567),
            dark: false,
        }
    }
}

pub fn apply(ctx: &Context, p: &Palette, body: f32, mono: f32) {
    let mut v = if p.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = p.window;
    v.window_fill = p.elevated;
    v.extreme_bg_color = p.content;
    v.faint_bg_color = p.row_alt;
    v.code_bg_color = p.content;
    v.selection.bg_fill = p.selection;
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);
    v.hyperlink_color = p.accent;
    v.window_rounding = Rounding::same(12.0);
    v.menu_rounding = Rounding::same(10.0);
    v.window_stroke = Stroke::new(1.0_f32, p.border_hi);
    v.window_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 12.0),
        blur: 32.0,
        spread: 0.0,
        color: Color32::from_black_alpha(140),
    };
    v.popup_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 6.0),
        blur: 18.0,
        spread: 0.0,
        color: Color32::from_black_alpha(110),
    };
    v.widgets.noninteractive.bg_fill = p.toolbar;
    v.widgets.noninteractive.weak_bg_fill = p.toolbar;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.inactive.bg_fill = p.control;
    v.widgets.inactive.weak_bg_fill = p.control;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.hovered.bg_fill = p.hover;
    v.widgets.hovered.weak_bg_fill = p.hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.border_hi);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.active.bg_fill = p.active;
    v.widgets.active.weak_bg_fill = p.active;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.open.bg_fill = p.elevated;
    v.widgets.open.weak_bg_fill = p.elevated;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, p.border_hi);
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (TextStyle::Small, FontId::proportional((body - 1.5).max(10.0))),
        (TextStyle::Body, FontId::proportional(body)),
        (TextStyle::Button, FontId::proportional(body)),
        (TextStyle::Heading, semibold(body + 7.0)),
        (TextStyle::Monospace, FontId::monospace(mono)),
    ]
    .into();
    style.spacing.item_spacing = egui::vec2(8.0, 7.0);
    // One control height everywhere (buttons, combos, text fields): 30 pt.
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.window_margin = egui::Margin::same(14.0);
    style.spacing.menu_margin = egui::Margin::same(9.0);
    style.spacing.interact_size.y = 30.0;
    style.spacing.combo_width = 120.0;
    style.spacing.icon_width = 14.0;
    style.spacing.icon_spacing = 6.0;
    style.spacing.scroll.bar_width = 9.0;
    // Every egui::Button (menus, dialogs, the accent and soft buttons) shows the pointing hand;
    // widgets drawn by hand get it through `widgets::hand`.
    style.visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
    style.visuals.widgets.inactive.rounding = Rounding::same(8.0);
    style.visuals.widgets.hovered.rounding = Rounding::same(8.0);
    style.visuals.widgets.active.rounding = Rounding::same(8.0);
    style.visuals.widgets.noninteractive.rounding = Rounding::same(8.0);
    style.visuals.widgets.open.rounding = Rounding::same(8.0);
    // egui grows a hovered or pressed widget's frame by a point; sweeping the pointer over a
    // form full of fields and buttons then reads as the dialog shaking. Hover is shown by colour.
    style.visuals.widgets.hovered.expansion = 0.0;
    style.visuals.widgets.active.expansion = 0.0;
    style.visuals.text_cursor.stroke = Stroke::new(2.0_f32, p.accent);
    style.visuals.striped = false;
    ctx.set_style(style);
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Inter SemiBold, for titles and emphasis (egui's `strong()` only changes colour).
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name("semibold".into()))
}

/// Space Grotesk SemiBold, for the wordmark only.
pub fn brand(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name("brand".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color32, b: Color32) -> f32 {
        let linear = |channel: u8| {
            let c = channel as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let lum = |c: Color32| 0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b());
        let (a, b) = (lum(a), lum(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn small_text_retains_contrast_in_both_themes() {
        for p in [Palette::light(), Palette::dark()] {
            for bg in [p.window, p.content, p.control, p.selection, p.elevated] {
                for fg in [p.faint, p.dim, p.text] {
                    assert!(contrast(fg, bg) >= 4.5, "{fg:?} on {bg:?}");
                }
            }
            for color in [p.accent, p.red, p.green, p.amber] {
                assert!(contrast(color, p.content) >= 4.5);
            }
            assert!(contrast(p.on_accent, p.accent) >= 4.5);
            assert!(contrast(p.on_accent, p.red) >= 4.5);
        }
    }
}
