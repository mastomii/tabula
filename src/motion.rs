// Motion: short, eased transitions for hover, selection and entrances. Everything here is
// driven by egui's per-id animation state, so a widget only has to say what it is now and the
// value glides there; repaints are requested while anything is still moving.

use egui::{Color32, Context, Id, Response, Ui};

/// Hover and press feedback.
pub const FAST: f32 = 0.12;
/// Selection pills, indicators and panels.
pub const MEDIUM: f32 = 0.2;
/// Dialogs and page entrances.
pub const SLOW: f32 = 0.26;

/// Cubic ease-out: quick start, soft landing.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// 0 → 1 as the pointer rests on `r`, eased both ways.
pub fn hover(ui: &Ui, r: &Response) -> f32 {
    ease_out(ui.ctx().animate_bool_with_time(r.id.with("motion-hover"), r.hovered(), FAST))
}

/// An eased 0/1 toggle for any state keyed by `id`.
pub fn toggle(ctx: &Context, id: Id, on: bool, secs: f32) -> f32 {
    ease_out(ctx.animate_bool_with_time(id.with("motion-toggle"), on, secs))
}

/// A number that glides to `target` (positions and widths of sliding indicators).
pub fn glide(ctx: &Context, id: Id, target: f32) -> f32 {
    ctx.animate_value_with_time(id.with("motion-glide"), target, MEDIUM)
}

/// Progress 0 → 1 since `key` was first seen under `id`: replays whenever `key` changes,
/// e.g. when a dialog opens or another tab is shown.
pub fn appear(ctx: &Context, id: Id, key: u64, secs: f32) -> f32 {
    let now = ctx.input(|i| i.time);
    let store = id.with("motion-appear");
    let start = ctx.data_mut(|d| {
        let entry = d.get_temp_mut_or_insert_with(store, || (key, now));
        if entry.0 != key {
            *entry = (key, now);
        }
        entry.1
    });
    let t = ((now - start) as f32 / secs).clamp(0.0, 1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    ease_out(t)
}

/// Seconds since whatever is drawn under `id` became visible: it restarts when `id` was
/// not drawn on the previous frame, so a dialog or panel replays its entrance each time it opens.
pub fn since_shown(ctx: &Context, id: Id) -> f32 {
    let (now, frame) = (ctx.input(|i| i.time), ctx.cumulative_pass_nr());
    let store = id.with("motion-shown");
    let start = ctx.data_mut(|d| {
        let entry = d.get_temp_mut_or_insert_with(store, || (frame, now));
        if entry.0 + 1 < frame {
            entry.1 = now;
        }
        entry.0 = frame;
        entry.1
    });
    let t = (now - start) as f32;
    if t < 1.0 {
        ctx.request_repaint();
    }
    t
}

/// Entrance progress of item `index` in a staggered list, from `since_shown` seconds.
pub fn stagger(since: f32, index: usize) -> f32 {
    ease_out((since - index as f32 * 0.014) / 0.22)
}

/// Mix two colours; `t` 0 gives `a`, 1 gives `b`.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()), m(a.a(), b.a()))
}

/// A slow 0 → 1 → 0 pulse, for "working" indicators.
pub fn pulse(ctx: &Context, period: f32) -> f32 {
    ctx.request_repaint();
    let t = (ctx.input(|i| i.time) as f32 / period) * std::f32::consts::TAU;
    0.5 - 0.5 * t.cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_and_mixing() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert!(ease_out(0.5) > 0.5, "ease-out runs ahead of linear");
        let (a, b) = (Color32::from_rgb(0, 0, 0), Color32::from_rgb(200, 100, 50));
        assert_eq!(mix(a, b, 0.0), a);
        assert_eq!(mix(a, b, 1.0), b);
        assert_eq!(mix(a, b, 0.5), Color32::from_rgb(100, 50, 25));
    }
}
