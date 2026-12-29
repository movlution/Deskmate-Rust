//! The hook only classifies key edges and posts to the overlay. A session
//! can be retired independently on the UI thread (mouse, pause, lost Alt).
use std::{
    cell::RefCell,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use crate::{events::WM_APP_ALT_TAB, platform::keyhook::KeyHook};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(super) enum Action {
    Next = 1,
    Previous,
    Choose,
    Cancel,
    Click,
    Up,
    Down,
}
impl Action {
    pub(super) fn decode(v: usize) -> Option<Self> {
        Some(match v {
            1 => Self::Next,
            2 => Self::Previous,
            3 => Self::Choose,
            4 => Self::Cancel,
            5 => Self::Click,
            6 => Self::Up,
            7 => Self::Down,
            _ => return None,
        })
    }
}

#[derive(Default)]
struct Keys {
    held: u8,
}
#[derive(Default)]
struct Route {
    target: isize,
    live: Arc<AtomicUsize>,
    keys: Keys,
}
thread_local! {static ROUTE:RefCell<Route>=RefCell::default();}
static NEXT: AtomicUsize = AtomicUsize::new(1);

pub(super) fn start(hwnd: HWND, live: Arc<AtomicUsize>) -> Result<KeyHook, String> {
    let target = hwnd.0 as isize;
    KeyHook::start_with_loop(
        "alt-tab",
        hook,
        move |_| {
            ROUTE.replace(Route { target, live, keys: Keys::default() });
            Ok(())
        },
        |_, _| {},
        |_| {},
    )
}

pub(super) fn down(v: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(v.0 as i32) < 0 }
}

impl Keys {
    fn edge(&mut self, key: VIRTUAL_KEY, up: bool, alt: bool, shift: bool, blocked: bool, active: bool) -> (Option<Action>, bool) {
        let bit = match key {
            VK_TAB => 1,
            VK_LEFT => 2,
            VK_RIGHT => 4,
            VK_RETURN => 8,
            VK_ESCAPE => 16,
            VK_UP => 32,
            VK_DOWN => 64,
            _ => 0,
        };
        if up {
            let swallow = self.held & bit != 0;
            self.held &= !bit;
            let release = active && matches!(key, VK_MENU | VK_LMENU | VK_RMENU);
            return (release.then_some(Action::Choose), swallow);
        }
        if blocked || !alt {
            return (active.then_some(Action::Cancel), false);
        }
        let action = match key {
            VK_TAB => {
                if shift {
                    Action::Previous
                } else {
                    Action::Next
                }
            }
            VK_UP if active => Action::Up,
            VK_DOWN if active => Action::Down,
            VK_LEFT if active => Action::Previous,
            VK_RIGHT if active => Action::Next,
            VK_RETURN if active => Action::Choose,
            VK_ESCAPE if active => Action::Cancel,
            VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_MENU | VK_LMENU | VK_RMENU => return (None, false),
            _ => return (active.then_some(Action::Cancel), false),
        };
        self.held |= bit;
        (Some(action), true)
    }
}

unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if !k.flags.contains(LLKHF_INJECTED) {
            let key = VIRTUAL_KEY(k.vkCode as u16);
            let up = k.flags.contains(LLKHF_UP);
            let (swallow, mask) = ROUTE.with_borrow_mut(|r| {
                let id = r.live.load(Ordering::Acquire);
                if id == 0 && key != VK_TAB && r.keys.held == 0 {
                    return (false, false);
                }
                let old = r.keys.held;
                let (action, take) = r.keys.edge(key, up, k.flags.contains(LLKHF_ALTDOWN), down(VK_SHIFT), down(VK_CONTROL) || down(VK_LWIN) || down(VK_RWIN), id != 0);
                let Some(action) = action else { return (take, false) };
                let token = if id == 0 { NEXT.fetch_add(1, Ordering::Relaxed) } else { id };
                let done = matches!(action, Action::Choose | Action::Cancel);
                r.live.store(if done { 0 } else { token }, Ordering::Release);
                if unsafe { PostMessageW(Some(HWND(r.target as *mut _)), WM_APP_ALT_TAB, WPARAM(action as usize), LPARAM(token as isize)) }.is_err() {
                    r.keys.held = old;
                    r.live.store(0, Ordering::Release);
                    return (false, false);
                }
                (take, id == 0)
            });
            // A swallowed Tab must not turn into a bare Alt menu activation.
            if mask {
                super::super::numkeys::mask_start();
            }
            if swallow {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modifiers_and_releases_stay_balanced() {
        let mut k = Keys::default();
        for (alt, blocked) in [(false, false), (true, true)] {
            assert_eq!(k.edge(VK_TAB, false, alt, false, blocked, false), (None, false));
        }
        assert_eq!(k.edge(VK_TAB, false, true, true, false, false), (Some(Action::Previous), true));
        assert_eq!(k.edge(VK_LMENU, true, true, false, false, true), (Some(Action::Choose), false));
        assert_eq!(k.edge(VK_TAB, true, false, false, false, false), (None, true));
        assert_eq!(k.edge(VK_UP, false, true, false, false, false), (None, false));
        assert_eq!(k.edge(VK_DOWN, false, true, false, false, true), (Some(Action::Down), true));
        assert_eq!(k.edge(VK_DOWN, true, false, false, false, false), (None, true));
        assert_eq!(k.edge(VK_ESCAPE, false, true, false, false, true), (Some(Action::Cancel), true));
        assert_eq!(k.edge(VK_ESCAPE, true, true, false, false, false), (None, true));
        assert_eq!(k.edge(VK_LMENU, true, true, false, false, false), (None, false));
    }
}
pub(super) fn watermark() -> usize {
    NEXT.load(Ordering::Relaxed) - 1
}
