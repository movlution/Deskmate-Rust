//! Explicit local keyboard navigation (F6 in our Start menu). The dock stays
//! non-activating on ordinary pointer interaction. No global hotkey is taken.

use super::*;
use crate::ui::painter::Painter;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, SetFocus, VK_APPS, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_F10, VK_F6, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow};

/// An open app button can reorder or disappear while keyboards are in use.
/// Keep its group key, never merely its layout index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Control(BarHit),
    App(String, Option<String>),
}

fn target(hit: BarHit, key: Option<&str>, pin_entry: Option<&str>) -> Option<Target> {
    match hit {
        BarHit::Task(_) => Some(Target::App(key?.to_owned(), pin_entry.map(str::to_owned))),
        // A notification icon needs shell-protocol keyboard activation and
        // a stable server identity, not a pointer click at the user's cursor.
        BarHit::Tray(_) => None,
        control => Some(Target::Control(control)),
    }
}

#[derive(Clone, Copy)]
pub(super) struct ReturnTo {
    hwnd: HWND,
    tid: u32,
    pid: u32,
}

impl ReturnTo {
    pub(super) fn capture(hwnd: HWND) -> Option<Self> {
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0;
        let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        (tid != 0 && pid != 0).then_some(Self { hwnd, tid, pid })
    }

    pub(super) fn matches(self, hwnd: HWND) -> bool {
        self.hwnd == hwnd && Self::capture(hwnd).is_some_and(|now| (now.tid, now.pid) == (self.tid, self.pid))
    }

    fn give_focus(self) {
        if self.matches(self.hwnd) && unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() } {
            let _ = unsafe { SetForegroundWindow(self.hwnd) };
        }
    }
}

pub(super) struct Navigation {
    pub selected: Target,
    pub return_to: Option<ReturnTo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Next,
    Previous,
    First,
    Last,
    Invoke,
    Context,
    Escape,
}

fn command(vk: u16, vertical: bool, shift: bool, ctrl: bool, repeated: bool) -> Option<Key> {
    if ctrl {
        return None;
    }
    match vk {
        key if key == VK_TAB.0 => Some(if shift { Key::Previous } else { Key::Next }),
        key if key == VK_HOME.0 => Some(Key::First),
        key if key == VK_END.0 => Some(Key::Last),
        key if key == if vertical { VK_DOWN.0 } else { VK_RIGHT.0 } => Some(Key::Next),
        key if key == if vertical { VK_UP.0 } else { VK_LEFT.0 } => Some(Key::Previous),
        key if key == VK_ESCAPE.0 && !repeated => Some(Key::Escape),
        key if (key == VK_RETURN.0 || key == VK_SPACE.0) && !repeated => Some(Key::Invoke),
        key if (key == VK_APPS.0 || (key == VK_F10.0 && shift)) && !repeated => Some(Key::Context),
        _ => None,
    }
}

fn selection(current: Option<usize>, len: usize, key: Key) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match key {
        Key::Next => Some(current.map_or(0, |n| (n + 1) % len)),
        Key::Previous => Some(current.map_or(len - 1, |n| if n == 0 { len - 1 } else { n - 1 })),
        Key::First => Some(0),
        Key::Last => Some(len - 1),
        Key::Invoke | Key::Context => current,
        Key::Escape => None,
    }
}

fn first_press(lp: LPARAM) -> bool {
    lp.0 & (1 << 30) == 0
}

fn start_key(vk: usize, lp: LPARAM, ctrl: bool) -> bool {
    vk == usize::from(VK_F6.0) && first_press(lp) && !ctrl
}

pub(super) fn from_start(vk: usize, lp: LPARAM) -> bool {
    start_key(vk, lp, unsafe { GetKeyState(i32::from(VK_CONTROL.0)) < 0 })
}

fn accepts_focus(replacing: bool, from_foreground_start: bool, place: Place, has_launcher: bool) -> bool {
    replacing && from_foreground_start && place == Place::Out && has_launcher
}

pub(super) fn local_f10(wp: WPARAM, lp: LPARAM) -> bool {
    wp.0 == usize::from(VK_F10.0) && lp.0 & (1 << 29) == 0
}

pub(super) fn focused(hwnd: HWND) -> bool {
    unsafe { GetForegroundWindow() == hwnd && GetFocus() == hwnd }
}

impl Host {
    pub(super) fn start_focus_return(&self) -> Option<ReturnTo> {
        let previous = unsafe { GetForegroundWindow() };
        self.bars
            .iter()
            .find(|b| b.hwnd == previous)
            .and_then(|b| b.keyboard.as_ref().and_then(|k| k.return_to))
            .or_else(|| (!self.is_ours(previous.0 as isize)).then(|| ReturnTo::capture(previous)).flatten())
    }

    /// F6 is local to an explicitly focused Deskmate Start window. Preview
    /// does not claim input, and fullscreen retains the existing dock hide.
    pub(super) fn focus_dock_from_start(&mut self) -> bool {
        let Some(start) = self.flyout.as_ref().filter(|f| f.start.is_some()) else {
            return false;
        };
        let (i, return_to) = (start.bar, start.start_return);
        let Some(bar) = self.bars.get(i) else { return false };
        if !accepts_focus(self.takeover.is_some(), unsafe { GetForegroundWindow() } == start.flyout.hwnd, bar.hiding.place(), bar.part_on_screen(BarHit::Start).is_some()) {
            return false;
        }
        let hwnd = bar.hwnd;
        // Deliberate focus transfer only; never change the NOACTIVATE style
        // or inject input. If Windows refuses, leave Start in place.
        if !unsafe { SetForegroundWindow(hwnd) }.as_bool() {
            return false;
        }
        let _ = unsafe { SetFocus(Some(hwnd)) };
        if !focused(hwnd) {
            return false;
        }
        self.bars[i].keyboard = Some(Navigation { selected: Target::Control(BarHit::Start), return_to });
        self.close_flyout();
        true
    }

    pub(super) fn clear_dock_keyboard(&mut self, hwnd: HWND) {
        if let Some(i) = self.bar_index(hwnd)
            && self.bars[i].keyboard.take().is_some()
            && self.bars[i].hiding.place() == Place::Out
        {
            self.redraw(i);
        }
    }

    pub(super) fn dock_keyboard_key(&mut self, i: usize, wp: WPARAM, lp: LPARAM) -> bool {
        let bar = &self.bars[i];
        if self.takeover.is_none() || bar.hiding.place() != Place::Out || !focused(bar.hwnd) {
            return false;
        }
        let Some(nav) = &bar.keyboard else { return false };
        let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 };
        let ctrl = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) < 0 };
        let Some(key) = command(wp.0 as u16, self.side.is_vertical(), shift, ctrl, !first_press(lp)) else {
            return false;
        };
        if key == Key::Escape {
            let (hwnd, return_to) = (bar.hwnd, nav.return_to);
            self.clear_dock_keyboard(hwnd);
            self.close_peek();
            self.close_flyout();
            if let Some(previous) = return_to {
                previous.give_focus();
            }
            if focused(hwnd) {
                let _ = unsafe { SetFocus(None) };
            }
            return true;
        }
        // Resolve group indices from today's drawn buttons and current list.
        // A stale selection after a redraw may navigate again, never launch
        // whatever app moved into its old slot.
        let groups = self.bar_groups(i);
        let cells: Vec<_> = bar
            .hits
            .iter()
            .filter_map(|(_, hit)| {
                let hit = *hit;
                if let BarHit::Task(index) = hit {
                    let live = groups.get(index)?;
                    let pin = self.pin_entry(live);
                    let (key, shown_pin) = bar.identity_of(index)?;
                    if key != live.key.as_str() || shown_pin != pin.as_deref() {
                        return None;
                    }
                    Some((hit, target(hit, Some(key), shown_pin)?))
                } else {
                    Some((hit, target(hit, None, None)?))
                }
            })
            .collect();
        let old = cells.iter().position(|(_, id)| *id == nav.selected);
        let Some(n) = selection(old, cells.len(), key) else { return true };
        let (hit, id) = &cells[n];
        match key {
            Key::Invoke => {
                let state = *hit == BarHit::Battery && self.cfg.battery == BatteryOpens::Windows && windows_quick::is_open();
                self.activate_dock_hit(i, *hit, shift, state);
            }
            Key::Context => self.context_dock_hit(i, Some(*hit), None),
            _ => {
                if let Some(current) = &mut self.bars[i].keyboard {
                    current.selected = id.clone();
                }
                self.redraw(i);
            }
        }
        true
    }
}

pub(super) fn outline(p: &mut Painter, rect: crate::layout::RectF) {
    // Two concentric strokes retain contrast on either glass palette. The
    // outline is static and doesn't change layout, hit tests or the pointer.
    let r = rect.inset((rect.w.min(rect.h) * 0.15).min(3.0));
    if r.w >= 5.0 && r.h >= 5.0 {
        use crate::config::Rgba;
        p.round_rect_stroke(r, 6.0, 3.5, Rgba(0x12, 0x16, 0x1E, 255));
        p.round_rect_stroke(r, 6.0, 1.5, Rgba(0xFF, 0xFD, 0xF7, 255));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_dock_keyboard_supports_oriented_navigation_wrapping_and_no_repeat_activation() {
        let c = |vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY, v, shift, ctrl, repeat| command(vk.0, v, shift, ctrl, repeat);
        assert_eq!(c(VK_RIGHT, false, false, false, false), Some(Key::Next));
        assert_eq!(c(VK_LEFT, false, false, false, false), Some(Key::Previous));
        assert_eq!(c(VK_UP, false, false, false, false), None);
        assert_eq!(c(VK_DOWN, true, false, false, true), Some(Key::Next));
        assert_eq!(c(VK_TAB, true, true, false, false), Some(Key::Previous));
        assert_eq!(c(VK_TAB, false, false, true, false), None);
        assert_eq!(c(VK_F10, false, true, false, false), Some(Key::Context));
        assert_eq!(c(VK_F10, false, false, false, false), None);
        assert_eq!(c(VK_SPACE, false, false, false, false), Some(Key::Invoke));
        assert_eq!(c(VK_SPACE, false, false, false, true), None);
        assert_eq!(c(VK_RETURN, false, true, false, true), None);
        assert_eq!(selection(Some(2), 3, Key::Next), Some(0));
        assert_eq!(selection(Some(0), 3, Key::Previous), Some(2));
        assert_eq!(selection(None, 3, Key::First), Some(0));
        assert_eq!(selection(None, 3, Key::Last), Some(2));
        assert_eq!(selection(None, 0, Key::First), None);
        assert_eq!(selection(None, 3, Key::Invoke), None);
    }

    #[test]
    fn dock_handoff_requires_explicit_local_f6_and_a_present_replacement() {
        assert!(start_key(usize::from(VK_F6.0), LPARAM(0), false));
        assert!(!start_key(usize::from(VK_F6.0), LPARAM(1 << 30), false));
        assert!(!start_key(usize::from(VK_F6.0), LPARAM(0), true));
        assert!(!start_key(usize::from(VK_TAB.0), LPARAM(0), false));
        assert!(accepts_focus(true, true, Place::Out, true));
        assert!(!accepts_focus(false, true, Place::Out, true));
        assert!(!accepts_focus(true, false, Place::Out, true));
        assert!(!accepts_focus(true, true, Place::Gone, true));
        assert!(!accepts_focus(true, true, Place::Tucked, true));
        assert!(!accepts_focus(true, true, Place::Out, false));
        assert!(local_f10(WPARAM(VK_F10.0 as usize), LPARAM(0)));
        assert!(!local_f10(WPARAM(VK_F10.0 as usize), LPARAM(1 << 29)));
    }

    #[test]
    fn same_exe_shortcuts_have_distinct_focus_and_keep_focus_through_reorder() {
        let a = target(BarHit::Task(0), Some("editor.exe"), Some("alpha.lnk")).unwrap();
        let b = target(BarHit::Task(1), Some("editor.exe"), Some("beta.lnk")).unwrap();
        let cells = [a.clone(), b.clone(), Target::Control(BarHit::Clock)];
        assert_ne!(a, b);
        let current = cells.iter().position(|c| *c == b);
        assert_eq!(selection(current, cells.len(), Key::Invoke), Some(1));
        assert_eq!(selection(current, cells.len(), Key::Next), Some(2));
        assert_eq!(target(BarHit::Task(0), Some("editor.exe"), Some("beta.lnk")), Some(b));
    }

    #[test]
    fn dock_keyboard_tracks_app_identity_not_layout_slot_and_ignores_pointer_only_tray() {
        assert_eq!(target(BarHit::Task(0), Some("app-A"), None), target(BarHit::Task(5), Some("app-A"), None));
        assert_ne!(target(BarHit::Task(0), Some("app-A"), None), target(BarHit::Task(0), Some("app-B"), None));
        assert_eq!(target(BarHit::Task(0), None, None), None);
        assert_eq!(target(BarHit::Tray(0), Some("app-A"), None), None);
        assert_eq!(target(BarHit::Clock, None, None), Some(Target::Control(BarHit::Clock)));
        assert_eq!(target(BarHit::Notes, None, None), Some(Target::Control(BarHit::Notes)));
    }
}
