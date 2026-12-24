//! The row of panel tabs at the top of the expanded island.

use crate::i18n::tr;
use crate::layout::RectF;
use crate::panels::PanelId;
use crate::ui::hit::{Action, HitRegion};
use crate::config::Rgba;
use crate::ui::painter::{Align, Painter, TextStyle};

/// Arcade Ace is decoration on the island content pass only. These opaque,
/// quiet inks give a stable reading surface over glass without tinting an
/// app's bitmap. Only the local painter opts in; matching a colour is not
/// permission to restyle another surface.
pub(crate) mod arcade_notch {
    use crate::config::Rgba;
    use crate::layout::RectF;
    use crate::ui::painter::Painter;

    pub(crate) const SURFACE: Rgba = Rgba(35, 39, 58, 249);
    pub(crate) const INDIGO: Rgba = Rgba(67, 82, 120, 255);
    pub(crate) const CHERRY: Rgba = Rgba(133, 55, 75, 255);
    /// Printed edge ink, not a replacement for the user's functional accent.
    pub(crate) const GOLD: Rgba = Rgba(210, 171, 106, 255);
    pub(crate) const SELECTED: Rgba = Rgba(51, 43, 59, 251);
    pub(crate) const EDGE: Rgba = Rgba(95, 106, 140, 161);

    pub(crate) fn alpha(c: Rgba, a: u8) -> Rgba { Rgba(c.0, c.1, c.2, a) }

    pub(crate) fn stock(p: &mut Painter, r: RectF, radius: f32, face: Rgba, edge: Rgba) {
        if r.w <= 1.0 || r.h <= 1.0 { return; }
        p.round_rect(r, radius, face);
        p.round_rect_stroke(r.inset(0.5), (radius - 0.5).max(0.0), 1.0, edge);
    }
}

pub const TAB_ROW_HEIGHT: f32 = 40.0;
const TAB_HEIGHT: f32 = 28.0;
const TAB_MAX: f32 = 34.0;
const TAB_MIN: f32 = 24.0;
const TITLE_MAX: f32 = 132.0;
const TITLE_MIN: f32 = 96.0;
const EDGE: f32 = 16.0;
const UPDATE_W: f32 = 64.0;
const ARROW_W: f32 = 24.0;
const UPDATE_CLEAR: f32 = EDGE + ARROW_W + 4.0;

fn row(full: RectF, tabs: usize, update: bool) -> (f32, f32) {
    let n = tabs.max(1) as f32;
    let clear = if update { UPDATE_CLEAR } else { EDGE };
    let title = (full.w - clear - n * TAB_MIN).clamp(TITLE_MIN, TITLE_MAX);
    let step = ((full.w - title - clear) / n).clamp(0.0, TAB_MAX);
    (full.x + title, step)
}

fn update_place(full: RectF, tabs: usize, word_w: f32) -> RectF {
    let (start, step) = row(full, tabs, true);
    let free = full.x + full.w - EDGE - start - step * tabs as f32;
    let wide = word_w.max(UPDATE_W);
    let w = if free >= wide + 4.0 { wide } else { ARROW_W };
    RectF { x: full.x + full.w - EDGE - w, y: full.y + 6.0, w, h: 26.0 }
}

fn tone(c: Rgba, alpha: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, alpha)
}

fn luma(c: Rgba) -> f64 {
    let linear = |c: u8| {
        let c = c as f64 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * linear(c.0) + 0.7152 * linear(c.1) + 0.0722 * linear(c.2)
}

fn button_ink(bg: Rgba) -> Rgba {
    if luma(bg) >= 0.179 { Rgba(0, 0, 0, 255) } else { Rgba(255, 255, 255, 255) }
}

pub fn draw_update(p: &mut Painter, full: RectF, tabs: usize, hits: &mut Vec<HitRegion>) {
    let accent = tone(p.theme.accent, 255);
    let ink = button_ink(accent);
    let st = TextStyle { size: 11.5, weight: 700, color: ink, align: Align::Center, ..TextStyle::default() };
    let word = tr("Update");
    let r = update_place(full, tabs, p.text_width(word, &st).ceil() + 20.0);
    p.round_rect(r, 8.0, accent);
    if r.w < UPDATE_W {
        p.icon('\u{E896}', r, 11.0, ink);
    } else {
        p.text(word, r, &st);
    }
    hits.push(HitRegion { rect: r, action: Action::Update, drag: false });
}

#[cfg(test)]
pub fn draw_tabs(p: &mut Painter, full: RectF, order: &[PanelId], active: PanelId, hits: &mut Vec<HitRegion>) -> RectF {
    draw_tabs_with_update(p, full, order, active, false, hits)
}

pub fn draw_tabs_with_update(p: &mut Painter, full: RectF, order: &[PanelId], active: PanelId, update: bool, hits: &mut Vec<HitRegion>) -> RectF {
    let (mut x, step) = row(full, order.len(), update);
    let y = full.y + 5.0;
    let text = p.theme.text;
    let accent = p.theme.accent_ink();
    let title = title_style(text);
    let title_box = title_rect(full, x);
    let title_x = title_box.x;
    let full_name = tr(active.title());
    let label = if active == PanelId::Controls && p.text_width(full_name, &title).ceil() > title_box.w { tr("Controls") } else { full_name };
    p.text(label, title_box, &title);
    let rail_w = step * order.len() as f32;
    if rail_w > 0.0 {
        let rail = RectF { x: x - 2.0, y, w: rail_w + 4.0, h: TAB_HEIGHT };
        p.round_rect(rail, 9.0, if p.notch_arcade() { arcade_notch::SURFACE } else { tone(text, 0x0B) });
    }
    for &id in order {
        let r = RectF { x, y, w: step, h: TAB_HEIGHT };
        if id == active {
            let card = RectF { x: x + 2.0, y: y + 1.0, w: (step - 4.0).max(0.0), h: TAB_HEIGHT - 2.0 };
            if p.notch_arcade() {
                arcade_notch::stock(p, card, 7.0, arcade_notch::CHERRY, tone(arcade_notch::GOLD, 0xBC));
            } else {
                p.round_rect(card, 7.0, tone(text, 0x24));
            }
            p.round_rect(RectF { x: x + (step - 10.0) / 2.0, y: y + 22.0, w: 10.0, h: 2.0 }, 1.0, accent);
        }
        p.icon(id.glyph(), RectF { y: y - 1.0, h: 26.0, ..r }, 14.0, text);
        hits.push(HitRegion { rect: r, action: Action::SelectTab(id), drag: false });
        x += step;
    }
    p.round_rect(RectF { x: title_x, y: full.y + 37.0, w: (full.w - 2.0 * EDGE).max(0.0), h: 1.0 }, 0.5, if p.notch_arcade() { arcade_notch::EDGE } else { tone(text, 0x24) });
    RectF { x: full.x + EDGE, y: full.y + TAB_ROW_HEIGHT + 6.0, w: full.w - 2.0 * EDGE, h: full.h - TAB_ROW_HEIGHT - 18.0 }
}

fn title_style(color: Rgba) -> TextStyle {
    TextStyle { size: 13.5, weight: 600, color, align: Align::Left, ..TextStyle::default() }
}

fn title_rect(full: RectF, rail_start: f32) -> RectF {
    let x = full.x + EDGE;
    RectF { x, y: full.y + 5.0, w: (rail_start - x - 8.0).max(0.0), h: TAB_HEIGHT }
}

/// Avoid painting a second title on top of the pane when its full name
/// already fits in the active header. Uses the exact same text measurement.
fn full_controls_title_fits(p: &Painter, full: RectF, first_tab_x: f32) -> bool {
    let title = title_style(p.theme.text);
    p.text_width(tr(PanelId::Controls.title()), &title).ceil() <= title_rect(full, first_tab_x).w
}

/// Full canonical name for a shortened Controls header or an inactive tab.
pub fn draw_controls_title_tip(p: &mut Painter, full: RectF, body: RectF, active: PanelId, first_tab_x: Option<f32>) -> bool {
    if active == PanelId::Controls && first_tab_x.is_some_and(|x| full_controls_title_fits(p, full, x)) {
        return false;
    }
    let Rgba(r, g, b, _) = p.theme.tint;
    let back = Rgba(r, g, b, 255);
    let text = tr(PanelId::Controls.title());
    let style = TextStyle { size: 13.5, weight: 600, color: crate::config::readable_ink(p.theme.text, back), ..TextStyle::default() };
    let w = (p.text_width(text, &style).ceil() + 20.0).min(body.w);
    let tip = RectF { x: body.x, y: body.y - 3.0, w, h: 28.0 };
    p.round_rect(tip, 8.0, back);
    p.round_rect_stroke(tip, 8.0, 1.0, tone(style.color, 0x70));
    p.text(text, RectF { x: tip.x + 10.0, w: tip.w - 20.0, ..tip }, &style);
    true
}

/// One wheel notch (Windows' WHEEL_DELTA).
const NOTCH: i32 = 120;

/// Turns wheel and touchpad steps into tab moves: one tab per notch, so a
/// swipe goes as far as the fingers do.
#[derive(Default)]
pub struct TabWheel {
    acc: i32,
}

impl TabWheel {
    /// Adds `delta` (positive: towards the next tab); returns how many tabs
    /// to move.
    pub fn turn(&mut self, delta: i32) -> i32 {
        // Turning back drops what was left of the other way.
        if delta.signum() == -self.acc.signum() {
            self.acc = 0;
        }
        self.acc += delta;
        let steps = self.acc / NOTCH;
        self.acc -= steps * NOTCH;
        steps
    }
}

/// The tab `step` away from `active` among `count`, stopping at the ends.
pub fn step_tab(active: usize, count: usize, step: i32) -> usize {
    (active as i64 + step as i64).clamp(0, count.saturating_sub(1) as i64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arcade_stock_keeps_display_ink_readable() {
        let cream = Rgba(244, 232, 204, 255);
        for face in [arcade_notch::SURFACE, arcade_notch::INDIGO, arcade_notch::CHERRY, arcade_notch::SELECTED] {
            assert!((luma(cream) + 0.05) / (luma(face) + 0.05) >= 4.5);
        }
    }

    #[test]
    fn the_update_button_stays_clear_of_the_tabs() {
        let full = |w| RectF { x: 0.0, y: 0.0, w, h: 260.0 };
        for (w, n) in [(560.0, 14), (520.0, 14), (800.0, 14), (520.0, 6), (520.0, 1)] {
            let (x, step) = row(full(w), n, true);
            let r = update_place(full(w), n, UPDATE_W);
            assert!(r.x >= x + n as f32 * step && r.x + r.w <= w, "{w} {n}");
        }
        assert_eq!(update_place(full(560.0), 6, UPDATE_W).w, UPDATE_W);
    }

    #[test]
    fn dense_tabs_keep_24_dip_targets_and_few_dont_spread() {
        let full = RectF { x: 12.0, y: 0.0, w: 496.0, h: 260.0 };
        for n in 1..=14 {
            let (x, step) = row(full, n, true);
            let update = update_place(full, n, UPDATE_W);
            assert!(step >= TAB_MIN && x >= full.x + TITLE_MIN);
            assert!(x + step * n as f32 <= update.x);
        }
        assert_eq!(row(full, 4, true).1, TAB_MAX);
        let (with_update, with_step) = row(full, 14, true);
        let (without_update, without_step) = row(full, 14, false);
        // At 520 DIP overall, the title reaches its 132 DIP cap. The rest
        // of the recovered badge reserve widens the tab targets.
        assert_eq!(without_update, full.x + TITLE_MAX);
        assert!(without_update > with_update && without_step > with_step);
        let reclaimed = without_update - with_update + 14.0 * (without_step - with_step);
        assert!((reclaimed - (UPDATE_CLEAR - EDGE)).abs() < 0.01);
        assert!(without_step >= TAB_MIN);

        // Before the title hits its cap, all of the reclaimed space goes
        // directly to the title instead of shrinking the tab hit regions.
        let narrow = RectF { w: 480.0, ..full };
        let (with_update, with_step) = row(narrow, 14, true);
        let (without_update, without_step) = row(narrow, 14, false);
        assert_eq!(without_update - with_update, UPDATE_CLEAR - EDGE);
        assert_eq!((with_step, without_step), (TAB_MIN, TAB_MIN));
    }

    #[test]
    fn update_text_contrasts_with_light_and_dark_accents() {
        for u in 0..=255 {
            let bg = Rgba(u, u, u, 255);
            let (a, b) = (luma(bg), luma(button_ink(bg)));
            assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5);
        }
    }

    #[test]
    fn one_wheel_notch_moves_one_tab_and_stops_at_the_ends() {
        let mut w = TabWheel::default();
        assert_eq!(w.turn(120), 1);
        assert_eq!(step_tab(0, 5, 1), 1);
        assert_eq!(step_tab(4, 5, 1), 4);
        assert_eq!(step_tab(0, 5, -1), 0);
        assert_eq!(step_tab(3, 5, -1), 2);
    }

    #[test]
    fn a_touchpad_swipe_moves_as_far_as_the_fingers_go() {
        let mut w = TabWheel::default();
        // 750 in small steps: six tabs, as six wheel notches would.
        let moved: i32 = (0..30).map(|_| w.turn(-25)).sum();
        assert_eq!(moved, -6);
        // Turning back starts afresh, without the rest of the last swipe.
        let back: i32 = (0..10).map(|_| w.turn(25)).sum();
        assert_eq!(back, 2);
    }

    #[test]
    fn a_fast_wheel_spin_moves_one_tab_per_notch() {
        let mut w = TabWheel::default();
        let moved: i32 = (0..5).map(|_| w.turn(120)).sum();
        assert_eq!(moved, 5);
        // Windows may join a fast spin's notches into one message.
        assert_eq!(w.turn(360), 3);
        assert_eq!(w.turn(-120), -1);
        // A wheel notch right after a touchpad swipe still counts.
        let mut w = TabWheel::default();
        let _: i32 = (0..8).map(|_| w.turn(25)).sum();
        assert_eq!(w.turn(120), 1);
    }

    #[test]
    fn a_small_nudge_moves_no_tab() {
        let mut w = TabWheel::default();
        assert_eq!(w.turn(40) + w.turn(40), 0);
    }
}
