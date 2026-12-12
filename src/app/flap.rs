//! The closed island's clock turning over like a split-flap board when the
//! minute changes: only the digits that change, top half folding down, then
//! the new bottom half. A few redraws a minute, and none with animations off.

use crate::layout::RectF;
use crate::ui::painter::{Painter, TextStyle};

/// One frame of the turn (ms).
pub const FRAME_MS: u32 = 15;
/// The whole turn (ms).
const LENGTH_MS: u64 = 340;
/// A clock last drawn longer ago than this comes back without turning.
const FRESH_MS: u64 = 70_000;
/// The seam between the halves while they turn, in the text's colour.
const SEAM_ALPHA: u8 = 0x30;

/// How far the turn has come `elapsed` ms in (0..1); `None` once done.
pub fn progress(elapsed: u64) -> Option<f32> {
    (elapsed < LENGTH_MS).then(|| elapsed as f32 / LENGTH_MS as f32)
}

/// Whether going from `shown`, drawn `ago` ms back, to `now` turns the flaps.
pub fn turns(shown: &str, now: &str, ago: u64) -> bool {
    !shown.is_empty() && shown != now && ago < FRESH_MS
}

/// The characters both times start with, and what follows in each.
fn split<'a>(old: &'a str, new: &'a str) -> (&'a str, &'a str, &'a str) {
    let same = old.char_indices().zip(new.chars()).take_while(|((_, a), b)| a == b).last().map_or(0, |((i, c), _)| i + c.len_utf8());
    (&new[..same], &old[same..], &new[same..])
}

/// Draws `new` in `r` as the clock does, turning over from `old` at `t`.
pub fn draw(p: &mut Painter, r: RectF, old: &str, new: &str, t: f32, st: &TextStyle) {
    let (same, from, to) = split(old, new);
    let lead = if same.is_empty() { 0.0 } else { p.text_width(same, st).ceil() };
    if lead > 0.0 {
        p.text(same, RectF { w: lead + 1.0, ..r }, st);
    }
    let x = r.x + lead;
    let wide = |p: &Painter, s: &str| p.text_width(s, st).ceil() + 1.0;
    let w = wide(p, from).max(wide(p, to));
    let mid = r.y + r.h / 2.0;
    let top = RectF { x, y: r.y, w, h: mid - r.y };
    let bottom = RectF { x, y: mid, w, h: r.y + r.h - mid };
    let cell = RectF { x, w, ..r };
    let half = |p: &mut Painter, clip: RectF, s: &str, k: f32| {
        p.push_clip(clip);
        p.squashed(mid, k.max(0.001), |p| p.text(s, cell, st));
        p.pop_clip();
    };
    // Eased, so each half starts quickly and lands softly.
    if t < 0.5 {
        let k = 1.0 - ease(t * 2.0);
        half(p, top, from, k);
        half(p, bottom, from, 1.0);
    } else {
        half(p, top, to, 1.0);
        half(p, bottom, to, ease(t * 2.0 - 1.0));
    }
    let c = st.color;
    p.round_rect(RectF { x, y: mid - 0.5, w, h: 1.0 }, 0.0, crate::config::Rgba(c.0, c.1, c.2, SEAM_ALPHA));
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_digits_that_change_turn() {
        assert_eq!(split("12:34", "12:35"), ("12:3", "4", "5"));
        assert_eq!(split("12:59", "13:00"), ("1", "2:59", "3:00"));
        assert_eq!(split("9:59", "10:00"), ("", "9:59", "10:00"));
        assert_eq!(split("9:59 PM", "10:00 PM"), ("", "9:59 PM", "10:00 PM"));
    }

    #[test]
    fn the_clock_turns_only_on_a_fresh_change() {
        assert!(turns("12:34", "12:35", 60_000));
        assert!(!turns("12:34", "12:34", 1_000));
        assert!(!turns("", "12:35", 1_000));
        assert!(!turns("12:34", "12:50", 16 * 60_000));
        assert_eq!(progress(0), Some(0.0));
        assert!(progress(LENGTH_MS - 1).is_some_and(|t| t < 1.0));
        assert_eq!(progress(LENGTH_MS), None);
    }

    #[test]
    #[ignore = "a picture of the clock turning over"]
    fn picture_clock_turning() {
        use crate::config::{Rgba, Theme};
        let theme = Theme::default();
        let st = TextStyle { size: 13.5, weight: 600, color: theme.text, ..TextStyle::default() };
        let frames = [0.0, 0.2, 0.4, 0.5, 0.6, 0.8, 1.0];
        crate::ui::painter::shot::take("clock-turning", 70 * frames.len() as u32, 30, |p| {
            for (i, t) in frames.iter().enumerate() {
                let r = RectF { x: 70.0 * i as f32 + 8.0, y: 0.0, w: 54.0, h: 30.0 };
                p.round_rect(RectF { x: 70.0 * i as f32 + 2.0, y: 0.0, w: 66.0, h: 30.0 }, 15.0, Rgba(0x16, 0x19, 0x1F, 0xFF));
                draw(p, r, "12:34", "12:35", *t, &st);
            }
        });
    }
}
