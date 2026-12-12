//! A level popup's number rolling like an odometer to its new value, its
//! bar gliding along: only the digits that change move, up when the value
//! rises, down when it falls. A few redraws per change.

use crate::layout::RectF;
use crate::ui::painter::{Align, Painter, TextStyle};

/// The whole roll (ms).
const LENGTH_MS: u64 = 260;

/// Where a level popup rolls from: its number and level as last shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Roll {
    pub text: String,
    pub level: f32,
    /// How far it has come (0..1).
    pub t: f32,
}

/// How far a roll has come `elapsed` ms in; `None` once done.
pub fn progress(elapsed: u64) -> Option<f32> {
    (elapsed < LENGTH_MS).then(|| elapsed as f32 / LENGTH_MS as f32)
}

/// Starts and ends gently.
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn number(s: &str) -> Option<u32> {
    s.strip_suffix('%')?.parse().ok()
}

/// Whether going from `old` to `new` rolls: both numbers, and different.
pub fn rolls(old: &str, new: &str) -> bool {
    matches!((number(old), number(new)), (Some(a), Some(b)) if a != b)
}

/// The two texts' characters column by column, from the right.
fn columns(old: &str, new: &str) -> Vec<(Option<char>, Option<char>)> {
    let (mut a, mut b) = (old.chars().rev(), new.chars().rev());
    let mut out = Vec::new();
    loop {
        match (a.next(), b.next()) {
            (None, None) => return out,
            pair => out.push(pair),
        }
    }
}

/// Draws `new` right-aligned in `r`, rolling over from `roll`.
pub fn draw(p: &mut Painter, r: RectF, new: &str, roll: &Roll, st: &TextStyle) {
    let up = number(new) >= number(&roll.text);
    let e = ease(roll.t);
    let cell = |p: &Painter, c: Option<char>| c.map_or(0.0, |c| p.text_width(&c.to_string(), st));
    let st = TextStyle { align: Align::Center, ..st.clone() };
    let mut right = r.x + r.w;
    for (was, now) in columns(&roll.text, new) {
        let w = cell(p, was).max(cell(p, now)).ceil() + 1.0;
        let column = RectF { x: right - w, w, ..r };
        right -= w;
        let line = |p: &mut Painter, c: Option<char>, dy: f32| {
            if let Some(c) = c {
                p.text(&c.to_string(), RectF { y: column.y + dy, ..column }, &st);
            }
        };
        if was == now {
            line(p, now, 0.0);
            continue;
        }
        // The old digit leaves the way the value goes; the new one follows.
        let away = if up { -r.h } else { r.h } * 0.6;
        p.push_clip(column);
        line(p, was, away * e);
        line(p, now, away * (e - 1.0));
        p.pop_clip();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changed_numbers_roll_column_by_column() {
        assert!(rolls("40%", "42%"));
        assert!(rolls("8%", "10%"));
        assert!(!rolls("40%", "40%"));
        assert!(!rolls("Muted", "40%"));
        assert_eq!(columns("8%", "10%"), [(Some('%'), Some('%')), (Some('8'), Some('0')), (None, Some('1'))]);
        assert_eq!(progress(0), Some(0.0));
        assert_eq!(progress(LENGTH_MS), None);
        assert_eq!((ease(0.0), ease(1.0)), (0.0, 1.0));
    }
}
