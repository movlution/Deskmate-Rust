//! What was just removed in a tab, to be put back for a moment, and the pill
//! that offers it. The removal is saved at once; Undo saves it again with the
//! items back, so nothing is lost if the app ends in between.

use crate::config::Rgba;
use crate::layout::RectF;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Painter, TextStyle};

/// How long Undo is offered.
pub const UNDO_MS: u64 = 5000;
/// How often a tab holding something looks whether its time is up.
pub const UNDO_TICK_MS: u32 = 250;
const PILL_H: f32 = 28.0;

/// Removed items with where they were, and when.
pub struct Undo<T> {
    held: Option<(Vec<(usize, T)>, u64)>,
}

impl<T> Default for Undo<T> {
    fn default() -> Self {
        Undo { held: None }
    }
}

impl<T> Undo<T> {
    /// Holds `removed`, taken out at `now`; what was held before is final and returned.
    pub fn hold(&mut self, removed: Vec<(usize, T)>, now: u64) -> Option<Vec<(usize, T)>> {
        let before = self.held.take().map(|(r, _)| r);
        if !removed.is_empty() {
            self.held = Some((removed, now));
        }
        before
    }

    /// What to put back, when Undo was clicked.
    pub fn take(&mut self) -> Option<Vec<(usize, T)>> {
        self.held.take().map(|(r, _)| r)
    }

    /// What is final now that its time is up.
    pub fn expire(&mut self, now: u64) -> Option<Vec<(usize, T)>> {
        if self.held.as_ref().is_some_and(|(_, at)| now.saturating_sub(*at) >= UNDO_MS) { self.take() } else { None }
    }

    /// How many are held, for the pill's words.
    pub fn count(&self) -> Option<usize> {
        self.held.as_ref().map(|(r, _)| r.len())
    }

    pub fn is_held(&self) -> bool {
        self.held.is_some()
    }
}

/// Takes out what `gone` says, each with its place.
pub fn take_out<T: Clone>(items: &[T], gone: impl Fn(&T) -> bool) -> (Vec<T>, Vec<(usize, T)>) {
    let mut kept = Vec::new();
    let mut removed = Vec::new();
    for (i, it) in items.iter().enumerate() {
        if gone(it) { removed.push((i, it.clone())) } else { kept.push(it.clone()) }
    }
    (kept, removed)
}

/// Puts `removed` back where they were, the first place first, skipping any
/// that came back meanwhile.
pub fn put_back<T>(items: &mut Vec<T>, mut removed: Vec<(usize, T)>, same: impl Fn(&T, &T) -> bool) {
    removed.sort_by_key(|(at, _)| *at);
    for (at, it) in removed {
        if !items.iter().any(|i| same(i, &it)) {
            items.insert(at.min(items.len()), it);
        }
    }
}

/// The pill at the bottom centre of `area`: what happened, and Undo.
pub fn pill(p: &mut Painter, area: RectF, words: &str, action: Action, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let undo = crate::i18n::tr("Undo");
    let st = TextStyle { size: 11.5, weight: 600, color: theme.text, ..TextStyle::default() };
    let ust = TextStyle { size: 11.5, weight: 700, color: theme.accent, ..TextStyle::default() };
    let (ww, uw) = (p.text_width(words, &st).ceil(), p.text_width(undo, &ust).ceil());
    let w = (ww + uw + 44.0).min(area.w);
    let b = RectF { x: (area.x + (area.w - w) / 2.0).round(), y: (area.y + area.h - PILL_H - 6.0).round(), w, h: PILL_H };
    p.round_rect(b, PILL_H / 2.0, Rgba(theme.tint.0, theme.tint.1, theme.tint.2, 0xF5));
    p.round_rect_stroke(b, PILL_H / 2.0, 1.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x30));
    p.text(words, RectF { x: b.x + 14.0, w: ww + 1.0, ..b }, &st);
    p.text(undo, RectF { x: b.x + 30.0 + ww, w: uw + 1.0, ..b }, &ust);
    hits.push(HitRegion { rect: b, action, drag: false });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_taken_out_goes_back_where_it_was() {
        let (mut kept, removed) = take_out(&[1, 2, 3, 4, 5], |n| n % 2 == 0);
        assert_eq!(kept, [1, 3, 5]);
        kept.push(9);
        put_back(&mut kept, removed, |a, b| a == b);
        assert_eq!(kept, [1, 2, 3, 4, 5, 9]);
    }

    #[test]
    fn something_back_already_is_not_doubled() {
        let mut items = vec![1, 2];
        put_back(&mut items, vec![(0, 2), (5, 7)], |a, b| a == b);
        assert_eq!(items, [1, 2, 7]);
    }

    #[test]
    fn undo_is_offered_for_a_while_and_a_new_removal_ends_the_last() {
        let mut u = Undo::default();
        assert_eq!(u.hold(vec![(0, 'a')], 100), None);
        assert_eq!(u.expire(100 + UNDO_MS - 1), None);
        assert_eq!(u.hold(vec![(1, 'b'), (2, 'c')], 200), Some(vec![(0, 'a')]));
        assert_eq!(u.count(), Some(2));
        assert_eq!(u.expire(200 + UNDO_MS), Some(vec![(1, 'b'), (2, 'c')]));
        assert!(!u.is_held());
        u.hold(Vec::new(), 300);
        assert!(!u.is_held());
    }
}
