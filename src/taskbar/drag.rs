//! Dragging app buttons along the dock to put them in another order. The
//! others make way as the pointer passes them. Pinned apps keep their new
//! order for good; the rest, until they close.

use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG};

use super::Host;
use super::bar::BarHit;
use crate::layout::RectF;

/// A button held down, and dragged once the pointer has moved enough.
pub(super) struct Press {
    /// The dock (index), the app's group key, and where it was pressed (px).
    bar: usize,
    key: String,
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
        self.press = self.bar_groups(i).get(g).map(|g| Press { bar: i, key: g.key.clone(), at: (x, y), dragging: false });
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
        let Some(key) = self.press.as_ref().map(|p| p.key.clone()) else { return };
        let vertical = self.side.is_vertical();
        let pos = if vertical { y } else { x } as f32 / self.bars[i].scale();
        let groups = self.bar_groups(i);
        let Some(to) = slot_at(&self.bars[i].parts.tasks, pos, vertical) else { return };
        let Some(from) = groups.iter().position(|g| g.key == key) else { return };
        let Some(target) = groups.get(to).filter(|_| to != from).cloned() else { return };
        match (groups[from].pin, target.pin) {
            (Some(a), Some(b)) => {
                let list = self.cfg.pinned.clone().unwrap_or_default();
                self.cfg.pinned = Some(moved(&list, a, b));
                // Pins without an app of their own are told apart by place.
                if groups.iter().any(|g| g.key.starts_with("pin:")) {
                    self.icons.clear();
                }
                self.load_pins();
            }
            (None, None) => self.tasks.move_group(&key, &target.key),
            // Pinned apps stay in front of the rest.
            _ => return,
        }
        self.redraw_all();
        self.set_hover(i, Some(BarHit::Task(to)));
    }

    /// The button came up, or the drag was broken off. Whether it ends a
    /// drag (and so isn't a click).
    pub(super) fn end_press(&mut self) -> bool {
        let Some(p) = self.press.take().filter(|p| p.dragging) else { return false };
        unsafe {
            let _ = ReleaseCapture();
        }
        if self.tasks.groups().iter().any(|g| g.key == p.key && g.pin.is_some())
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
    fn the_others_make_way() {
        assert_eq!(moved(&["a", "b", "c", "d"], 0, 2), ["b", "c", "a", "d"]);
        assert_eq!(moved(&["a", "b", "c", "d"], 3, 1), ["a", "d", "b", "c"]);
        assert_eq!(moved(&["a"], 0, 4), ["a"]);
    }
}
