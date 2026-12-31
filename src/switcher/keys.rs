//! The hook only classifies key edges and posts to the overlay. A session
//! can be retired independently on the UI thread (mouse, pause, lost Alt,
//! display/session change). Menu-mask SendInput runs off-hook on a dedicated
//! worker thread so hook callbacks never block or depend on the taskbar dock.
use std::cell::Cell;
use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use crate::{
    events::WM_APP_ALT_TAB,
    platform::keyhook::{self, Decision, KeyHook, OWN_MASK_INPUT, PRIO_SWITCHER},
};

const WM_MASK_MENU: u32 = WM_APP + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(super) enum Action {
    Next = 1,
    Previous = 2,
    Choose = 3,
    Cancel = 4,
    Click = 5,
    Up = 6,
    Down = 7,
    Icons = 8,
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
            8 => Self::Icons,
            _ => return None,
        })
    }
}

pub(super) fn pack_click(card: usize) -> WPARAM {
    WPARAM((card << 8) | Action::Click as usize)
}

pub(super) fn unpack_click(wp: WPARAM) -> usize {
    wp.0 >> 8
}

#[derive(Default)]
struct Keys {
    held: u8,
}

static TARGET: AtomicIsize = AtomicIsize::new(0);
static MASK_TID: AtomicU32 = AtomicU32::new(0);
static HELD: AtomicU8 = AtomicU8::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicUsize = AtomicUsize::new(1);

thread_local! {
    static LAST_REARM_GEN: Cell<u64> = const { Cell::new(0) };
}

pub(super) fn start(hwnd: HWND) -> Result<KeyHook, String> {
    TARGET.store(hwnd.0 as isize, Ordering::Release);
    HELD.store(0, Ordering::Release);
    LIVE.store(0, Ordering::Release);
    match KeyHook::register_with_worker(
        "alt-tab-mask",
        PRIO_SWITCHER,
        hook_handler,
        |thread_id| {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
            }
            MASK_TID.store(thread_id, Ordering::Release);
            Ok(())
        },
        |_state, msg| {
            if msg.message == WM_MASK_MENU {
                keyhook::send_mask_keys(OWN_MASK_INPUT);
            }
        },
        |_state| {
            MASK_TID.store(0, Ordering::Release);
            LIVE.store(0, Ordering::Release);
            HELD.store(0, Ordering::Release);
            TARGET.store(0, Ordering::Release);
        },
    ) {
        Ok(hook) => Ok(hook),
        Err(e) => {
            TARGET.store(0, Ordering::Release);
            HELD.store(0, Ordering::Release);
            LIVE.store(0, Ordering::Release);
            Err(e)
        }
    }
}

pub(super) fn retire(id: usize) {
    let _ = LIVE.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Relaxed);
}

#[cfg(test)]
pub(super) fn set_live_for_test(id: usize) {
    LIVE.store(id, Ordering::Release);
}

#[cfg(test)]
pub(super) fn live_id() -> usize {
    LIVE.load(Ordering::Acquire)
}

pub(super) fn down(v: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(v.0 as i32) < 0 }
}

fn should_enter_hook(id: usize, old_held: u8, key: VIRTUAL_KEY) -> bool {
    id != 0 || old_held != 0 || key == VK_TAB
}

impl Keys {
    fn edge(&mut self, key: VIRTUAL_KEY, up: bool, alt: bool, shift: bool, alt_still_down: bool, blocked: bool, active: bool) -> (Option<Action>, bool) {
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
            let release = active && matches!(key, VK_MENU | VK_LMENU | VK_RMENU) && !alt_still_down;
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

fn effective_modifiers(
    llkhf_altdown: bool,
    mods: keyhook::ModState,
    async_alt: bool,
    async_ctrl: bool,
    async_lwin: bool,
    async_rwin: bool,
    virtual_win: bool,
) -> (bool, bool) {
    let alt_down = llkhf_altdown || (mods.alt && async_alt);
    let ctrl_held = mods.ctrl && async_ctrl;
    let win_held = mods.win && (async_lwin || async_rwin || virtual_win);
    (alt_down, ctrl_held || win_held)
}

fn should_skip_injected(injected: bool, extra: usize) -> bool {
    injected && keyhook::is_own_injected(extra)
}

unsafe fn hook_handler(code: i32, _wp: WPARAM, _lp: LPARAM, k: &KBDLLHOOKSTRUCT) -> Decision {
    if code != HC_ACTION as i32 {
        return Decision::Pass;
    }
    let rearm = keyhook::rearm_gen();
    if LAST_REARM_GEN.with(|g| {
        let prev = g.get();
        if prev != rearm {
            g.set(rearm);
            true
        } else {
            false
        }
    }) {
        HELD.store(0, Ordering::Release);
        let stale = LIVE.swap(0, Ordering::AcqRel);
        if stale != 0 {
            let target = TARGET.load(Ordering::Acquire);
            if target != 0 {
                unsafe {
                    let _ = PostMessageW(Some(HWND(target as *mut _)), WM_APP_ALT_TAB, WPARAM(Action::Cancel as usize), LPARAM(stale as isize));
                }
            }
        }
    }
    if should_skip_injected(k.flags.contains(LLKHF_INJECTED), k.dwExtraInfo) {
        return Decision::Pass;
    }
    let key = VIRTUAL_KEY(k.vkCode as u16);
    let up = k.flags.contains(LLKHF_UP);
    let old_held = HELD.load(Ordering::Acquire);
    let id = LIVE.load(Ordering::Acquire);
    if !should_enter_hook(id, old_held, key) {
        return Decision::Pass;
    }
    let target = TARGET.load(Ordering::Acquire);
    if target == 0 {
        return Decision::Pass;
    }
    let mut keys = Keys { held: old_held };
    let mods = keyhook::modifiers(k.time);
    let (alt_down, blocked) = effective_modifiers(
        k.flags.contains(LLKHF_ALTDOWN),
        mods,
        down(VK_MENU),
        down(VK_LCONTROL) || down(VK_RCONTROL),
        down(VK_LWIN),
        down(VK_RWIN),
        keyhook::virtual_win_down(),
    );
    let (action, take) = keys.edge(key, up, alt_down, mods.shift, mods.alt, blocked, id != 0);
    if let Some(action) = action {
        let token = if id == 0 { NEXT.fetch_add(1, Ordering::Relaxed) } else { id };
        let done = matches!(action, Action::Choose | Action::Cancel);
        HELD.store(keys.held, Ordering::Release);
        LIVE.store(if done { 0 } else { token }, Ordering::Release);
        if unsafe { PostMessageW(Some(HWND(target as *mut _)), WM_APP_ALT_TAB, WPARAM(action as usize), LPARAM(token as isize)) }.is_err() {
            HELD.store(old_held, Ordering::Release);
            LIVE.store(0, Ordering::Release);
            return Decision::Pass;
        }
        // A swallowed Tab must not turn into a bare Alt menu activation.
        if id == 0 {
            let tid = MASK_TID.load(Ordering::Acquire);
            if tid != 0 {
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_MASK_MENU, WPARAM(0), LPARAM(0));
                }
            }
        }
    } else {
        HELD.store(keys.held, Ordering::Release);
    }
    if take { Decision::Swallow } else { Decision::Pass }
}

pub(super) fn watermark() -> usize {
    NEXT.load(Ordering::Relaxed) - 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifiers_and_releases_stay_balanced() {
        let mut k = Keys::default();
        for (alt, blocked) in [(false, false), (true, true)] {
            assert_eq!(k.edge(VK_TAB, false, alt, false, false, blocked, false), (None, false));
        }
        assert_eq!(k.edge(VK_TAB, false, true, true, true, false, false), (Some(Action::Previous), true));
        assert_eq!(k.edge(VK_LMENU, true, true, false, false, false, true), (Some(Action::Choose), false));
        assert_eq!(k.edge(VK_TAB, true, false, false, false, false, false), (None, true));
        assert_eq!(k.edge(VK_UP, false, true, false, true, false, false), (None, false));
        assert_eq!(k.edge(VK_DOWN, false, true, false, true, false, true), (Some(Action::Down), true));
        assert_eq!(k.edge(VK_DOWN, true, false, false, true, false, false), (None, true));
        assert_eq!(k.edge(VK_ESCAPE, false, true, false, true, false, true), (Some(Action::Cancel), true));
        assert_eq!(k.edge(VK_ESCAPE, true, true, false, true, false, false), (None, true));
        assert_eq!(k.edge(VK_LMENU, true, true, false, false, false, false), (None, false));
    }

    #[test]
    fn normal_alt_tab_release_after_tab_up_and_dual_alt_work_properly() {
        // After Tab DOWN -> Tab UP, held == 0 while live session id != 0:
        // releasing Alt, arrows, Enter, and Esc must still enter the hook!
        assert!(should_enter_hook(1, 0, VK_LMENU));
        assert!(should_enter_hook(1, 0, VK_RMENU));
        assert!(should_enter_hook(1, 0, VK_RIGHT));
        assert!(should_enter_hook(1, 0, VK_RETURN));
        assert!(should_enter_hook(1, 0, VK_ESCAPE));
        assert!(!should_enter_hook(0, 0, VK_LMENU));
        assert!(!should_enter_hook(0, 0, VK_RIGHT));
        assert!(should_enter_hook(0, 0, VK_TAB));
        assert!(should_enter_hook(0, 1, VK_TAB));

        let mut k = Keys::default();
        // 1. Alt+Tab down -> Next (swallow), Tab up -> None (swallow), held back to 0.
        assert_eq!(k.edge(VK_TAB, false, true, false, true, false, false), (Some(Action::Next), true));
        assert_eq!(k.held, 1);
        assert_eq!(k.edge(VK_TAB, true, true, false, true, false, true), (None, true));
        assert_eq!(k.held, 0);

        // 2. Navigate while Alt held (active == true, held == 0).
        assert_eq!(k.edge(VK_RIGHT, false, true, false, true, false, true), (Some(Action::Next), true));
        assert_eq!(k.edge(VK_RIGHT, true, true, false, true, false, true), (None, true));
        assert_eq!(k.held, 0);

        // 3. Releasing one Alt while the other Alt is still held does NOT commit yet.
        assert_eq!(k.edge(VK_RMENU, true, true, false, true, false, true), (None, false));
        // 4. Releasing the last Alt commits Choose.
        assert_eq!(k.edge(VK_LMENU, true, false, false, false, false, true), (Some(Action::Choose), false));
    }

    #[test]
    fn click_packing_round_trips() {
        for idx in [0, 1, 7, 127] {
            let wp = pack_click(idx);
            assert_eq!(Action::decode(wp.0 & 255), Some(Action::Click));
            assert_eq!(unpack_click(wp), idx);
        }
    }

    #[test]
    fn stale_win_and_ctrl_up_never_block_alt_tab_when_physically_up() {
        let stale_win = keyhook::ModState { win: true, alt: true, ..Default::default() };
        assert_eq!(effective_modifiers(true, stale_win, true, false, false, false, false), (true, false));
        assert_eq!(effective_modifiers(true, stale_win, true, false, true, false, false), (true, true));
        assert_eq!(effective_modifiers(true, stale_win, true, false, false, false, true), (true, true));
        let ctrl_held = keyhook::ModState { ctrl: true, alt: true, ..Default::default() };
        assert_eq!(effective_modifiers(true, ctrl_held, true, false, false, false, false), (true, false));
        assert_eq!(effective_modifiers(true, ctrl_held, true, true, false, false, false), (true, true));
        // Hardware Alt confirmed via async + tracked Alt even if LLKHF_ALTDOWN lagged.
        let alt_only = keyhook::ModState { alt: true, ..Default::default() };
        assert_eq!(effective_modifiers(false, alt_only, true, false, false, false, false), (true, false));
        assert_eq!(effective_modifiers(false, alt_only, false, false, false, false, false), (false, false));
        // Only Deskmate's own synthetic keys are skipped; external remappers still pass through switcher.
        assert!(!should_skip_injected(false, 0));
        assert!(!should_skip_injected(false, keyhook::OWN_INPUT));
        assert!(should_skip_injected(true, keyhook::OWN_INPUT));
        assert!(should_skip_injected(true, OWN_MASK_INPUT));
        assert!(!should_skip_injected(true, 0));
    }
}
