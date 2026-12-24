//! Dragging app buttons along the dock to put them in another order. The
//! others make way as the pointer passes them. Pinned and other apps mix
//! freely, and a drag never pins or unpins. The pins' order among
//! themselves is kept for good; where the others stand, until they close.

use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG};

use super::Host;
use super::bar::BarHit;
use crate::layout::RectF;

/// A button held down, and dragged once the pointer has moved enough.
pub(super) struct Press {
    /// The dock (index), the app's group key, and where it was pressed (px).
    bar: usize,
    key: String,
    pin: Option<String>,
    at: (i32, i32),
    dragging: bool,
}

impl Press {
    pub(super) fn bar(&self) -> usize {
        self.bar
    }
}

/// The button a pointer at `pos` (along the dock) is on, the ends reaching
/// to infinity.
pub fn slot_at(cells: &[RectF], pos: f32, vertical: bool) -> Option<usize> {
    let end = |r: &RectF| if vertical { r.y + r.h } else { r.x + r.w };
    let last = cells.len().checked_sub(1)?;
    Some(cells.iter().position(|r| pos < end(r)).unwrap_or(last))
}

/// `all` with the items also in `shown` put in `shown`'s order, each in one
/// of the places they held: a screen's dock shows only some of the apps.
pub fn reordered<T: Clone + PartialEq>(all: &[T], shown: &[T]) -> Vec<T> {
    let mut next = shown.iter();
    all.iter().map(|x| if shown.contains(x) { next.next().unwrap_or(x).clone() } else { x.clone() }).collect()
}

/// The new order of the pins (their old indices) when the buttons stand in
/// the order of `pins`, each a button's pin or `None`.
pub fn pin_order(pins: &[Option<usize>]) -> Vec<usize> {
    pins.iter().flatten().copied().collect()
}

/// `list` with the item at `from` moved to `to`.
pub fn moved<T: Clone>(list: &[T], from: usize, to: usize) -> Vec<T> {
    let mut v = list.to_vec();
    if from < v.len() && to < v.len() {
        let item = v.remove(from);
        v.insert(to, item);
    }
    v
}

impl Host {
    pub(super) fn on_press(&mut self, i: usize, x: i32, y: i32) {
        let Some(BarHit::Task(g)) = self.bars[i].hit(x, y) else { return };
        let Some((key, pin)) = self.bars[i].identity_of(g) else { return };
        self.press = Some(Press { bar: i, key: key.to_string(), pin: pin.map(str::to_owned), at: (x, y), dragging: false });
    }

    /// The pointer moved with the button down; whether a drag is on.
    pub(super) fn on_drag(&mut self, i: usize, x: i32, y: i32) -> bool {
        let far = (unsafe { GetSystemMetrics(SM_CXDRAG) } * 2).max(12);
        let Some(p) = self.press.as_mut().filter(|p| p.bar == i) else { return false };
        if !p.dragging {
            if (x - p.at.0).abs().max((y - p.at.1).abs()) < far {
                return false;
            }
            p.dragging = true;
            let hwnd = self.bars[i].hwnd;
            unsafe {
                SetCapture(hwnd);
            }
            self.tip.hide();
            self.close_peek();
        }
        self.drag_to(i, x, y);
        true
    }

    fn drag_to(&mut self, i: usize, x: i32, y: i32) {
        let Some(held) = self.press.as_ref() else { return };
        let vertical = self.side.is_vertical();
        let pos = if vertical { y } else { x } as f32 / self.bars[i].scale();
        let groups = self.bar_groups(i);
        let Some(to) = slot_at(&self.bars[i].parts.tasks, pos, vertical) else { return };
        // Pin entries remain stable when pin indices change; generated
        // "pin:<slot>" keys do not. Missing target means no reorder.
        let Some(from) = groups.iter().position(|g| match &held.pin {
            Some(pin) => self.pin_entry(g).as_ref() == Some(pin),
            None => g.pin.is_none() && g.key == held.key,
        }) else { return };
        if to == from || to >= groups.len() {
            return;
        }
        // A button is its key and, for a pin, its slot: two pins may share
        // a key (profiles of one browser).
        let id = |g: &super::tasks::Group| (g.key.clone(), g.pin);
        let all: Vec<_> = self.tasks.groups().iter().map(id).collect();
        let shown: Vec<_> = groups.iter().map(id).collect();
        let order = reordered(&all, &moved(&shown, from, to));
        let pins = pin_order(&order.iter().map(|(_, p)| *p).collect::<Vec<_>>());
        self.tasks.set_order(order.into_iter().map(|(k, _)| k).collect());
        let list = self.cfg.pinned.clone().unwrap_or_default();
        if pins.len() == list.len() && pins.iter().enumerate().any(|(i, p)| i != *p) {
            self.cfg.pinned = Some(pins.iter().map(|p| list[*p].clone()).collect());
            // Pins without an app of their own are told apart by place.
            if groups.iter().any(|g| g.key.starts_with("pin:")) {
                self.icons.clear();
            }
            self.load_pins();
        }
        self.redraw_all();
        self.set_hover(i, Some(BarHit::Task(to)));
    }

    /// The button came up, or the drag was broken off. Whether it ends a
    /// drag (and so isn't a click).
    pub(super) fn end_press(&mut self) -> bool {
        let Some(p) = self.press.take().filter(|p| p.dragging) else { return false };
        if self.bars.get(p.bar).is_some_and(|b| unsafe { GetCapture() } == b.hwnd) {
            let _ = unsafe { ReleaseCapture() };
        }
        if p.pin.is_some()
            && let Some(list) = self.cfg.pinned.clone()
        {
            self.save("pinned", &crate::settings::edit::toml_array(&list));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_is_always_over_some_button() {
        let cells: Vec<RectF> = (0..3).map(|i| RectF { x: 0.0, y: 50.0 + 36.0 * i as f32, w: 36.0, h: 36.0 }).collect();
        assert_eq!(slot_at(&cells, 0.0, true), Some(0));
        assert_eq!(slot_at(&cells, 100.0, true), Some(1));
        assert_eq!(slot_at(&cells, 900.0, true), Some(2));
        assert_eq!(slot_at(&[], 10.0, true), None);
    }

    #[test]
    fn a_screens_new_order_takes_the_places_its_apps_held() {
        // "c" is on another screen and keeps its place.
        assert_eq!(reordered(&["a", "b", "c", "d"], &["d", "a", "b"]), ["d", "a", "c", "b"]);
        assert_eq!(reordered(&["a", "b"], &["b", "a"]), ["b", "a"]);
    }

    #[test]
    fn pins_follow_where_they_were_dragged_among_the_apps() {
        assert_eq!(pin_order(&[None, Some(1), None, Some(0)]), [1, 0]);
        assert_eq!(pin_order(&[Some(0), None, Some(1)]), [0, 1]);
    }

    #[test]
    fn the_others_make_way() {
        assert_eq!(moved(&["a", "b", "c", "d"], 0, 2), ["b", "c", "a", "d"]);
        assert_eq!(moved(&["a", "b", "c", "d"], 3, 1), ["a", "d", "b", "c"]);
        assert_eq!(moved(&["a"], 0, 4), ["a"]);
    }
}
