//! Global `Ctrl+Shift+Esc` hook replacing Windows' default Task Manager
//! shortcut while `taskmgr.replace_windows` is enabled and Deskmate is active.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_UP, PostMessageW};

use crate::events::WM_APP_TASKMGR;
use crate::platform::keyhook::{self, Decision, KeyHook, PRIO_SYSTEM};

static TARGET: AtomicIsize = AtomicIsize::new(0);
static HELD: AtomicBool = AtomicBool::new(false);
static LAST_POST_MS: AtomicU64 = AtomicU64::new(0);

const POST_COOLDOWN_MS: u64 = 200;
const SHIFT_SLIP_WINDOW_MS: u32 = 180;
const TASKMGR_SLIP_WINDOW_MS: u32 = 600;
const HELD_STALE_MS: u32 = 1_200;

thread_local! {
    static LAST_TASKMGR_CHORD: Cell<Option<u32>> = const { Cell::new(None) };
    static LAST_REARM_GEN: Cell<u64> = const { Cell::new(0) };
    static HELD_AT: Cell<Option<u32>> = const { Cell::new(None) };
}

/// Clears the post-open cooldown (e.g. when the user explicitly closes Task
/// Manager) so an immediate reopen shortcut responds on the very first press.
pub fn reset_post_cooldown() {
    LAST_POST_MS.store(0, Ordering::Release);
}

/// Pure decision: whether an active `HELD` latch is still fresh (or stale from
/// a missed `Esc UP` across lock/UAC/focus transitions).
fn is_held_active(held: bool, held_at: Option<u32>, now: u32) -> bool {
    held && held_at.is_some_and(|at| now.wrapping_sub(at) <= HELD_STALE_MS || at.wrapping_sub(now) <= 50)
}

/// Pure decision: whether to forward another `WM_APP_TASKMGR` notification.
fn should_post_now(now_ms: u64, last_ms: u64, cooldown_ms: u64) -> bool {
    last_ms == 0 || now_ms.saturating_sub(last_ms) >= cooldown_ms
}

/// Pure decision: true only for a `Ctrl+Shift+Esc` key-down without Alt or Win.
pub fn is_taskmgr_chord(vk: u32, up: bool, ctrl: bool, shift: bool, alt: bool, win: bool) -> bool {
    !up && vk == u32::from(VK_ESCAPE.0) && ctrl && shift && !alt && !win
}

/// Pure decision: swallows a `Ctrl+Esc` key-down caused by `Shift` lifting
/// slightly early during rapid `Ctrl+Shift+Esc` spam so Windows Start never opens.
fn should_swallow_ctrl_esc_slip(now: u32, ctrl: bool, shift: bool, alt: bool, win: bool, last_shift_up: Option<u32>, last_taskmgr_chord: Option<u32>) -> bool {
    if !ctrl || shift || alt || win {
        return false;
    }
    let recent_chord = last_taskmgr_chord.is_some_and(|at| now.wrapping_sub(at) <= TASKMGR_SLIP_WINDOW_MS);
    let recent_shift = last_shift_up.is_some_and(|at| now.wrapping_sub(at) <= SHIFT_SLIP_WINDOW_MS);
    recent_chord || recent_shift
}

/// Pure decision: swallows stray `Esc UP` events belonging to an active or
/// just-swallowed `Ctrl+Shift+Esc` burst.
fn should_swallow_esc_up(now: u32, held_was: bool, last_taskmgr_chord: Option<u32>) -> bool {
    held_was || last_taskmgr_chord.is_some_and(|at| now.wrapping_sub(at) <= TASKMGR_SLIP_WINDOW_MS)
}

/// Registration on the shared `WH_KEYBOARD_LL` hub for `Ctrl+Shift+Esc`.
pub struct TaskMgrKey {
    _hook: KeyHook,
}

impl TaskMgrKey {
    pub fn start(target: HWND) -> Result<Self, String> {
        HELD.store(false, Ordering::Release);
        LAST_POST_MS.store(0, Ordering::Release);
        TARGET.store(target.0 as isize, Ordering::Release);
        match KeyHook::register("taskmgr-key", PRIO_SYSTEM, hook_handler) {
            Ok(hook) => Ok(TaskMgrKey { _hook: hook }),
            Err(e) => {
                TARGET.store(0, Ordering::Release);
                Err(e)
            }
        }
    }
}

impl Drop for TaskMgrKey {
    fn drop(&mut self) {
        TARGET.store(0, Ordering::Release);
        HELD.store(false, Ordering::Release);
        LAST_POST_MS.store(0, Ordering::Release);
    }
}

unsafe fn hook_handler(code: i32, _wp: WPARAM, _lp: LPARAM, k: &KBDLLHOOKSTRUCT) -> Decision {
    if code == HC_ACTION as i32 {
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
            HELD.store(false, Ordering::Release);
            HELD_AT.with(|c| c.set(None));
            LAST_TASKMGR_CHORD.with(|c| c.set(None));
        }
        if (k.flags.0 & LLKHF_INJECTED.0) == 0 && k.vkCode == u32::from(VK_ESCAPE.0) {
            let up = k.flags.0 & LLKHF_UP.0 != 0;
            let last_chord = LAST_TASKMGR_CHORD.with(Cell::get);
            if up {
                let held_was = HELD.swap(false, Ordering::AcqRel);
                HELD_AT.with(|c| c.set(None));
                if should_swallow_esc_up(k.time, held_was, last_chord) {
                    return Decision::Swallow;
                }
                return Decision::Pass;
            }
            let held = HELD.load(Ordering::Acquire);
            let held_at = HELD_AT.with(Cell::get);
            if is_held_active(held, held_at, k.time) {
                // Swallow auto-repeat even if Shift lifts early so Ctrl+Esc cannot leak.
                HELD_AT.with(|c| c.set(Some(k.time)));
                return Decision::Swallow;
            }
            if held {
                // Stale latch after a missed Esc UP; clear so this press works immediately.
                HELD.store(false, Ordering::Release);
                HELD_AT.with(|c| c.set(None));
            }
            let m = keyhook::modifiers(k.time);
            if is_taskmgr_chord(k.vkCode, false, m.ctrl, m.shift, m.alt, m.win) {
                LAST_TASKMGR_CHORD.with(|c| c.set(Some(k.time)));
                HELD_AT.with(|c| c.set(Some(k.time)));
                if !HELD.swap(true, Ordering::AcqRel) {
                    let now = unsafe { GetTickCount64() };
                    let last = LAST_POST_MS.load(Ordering::Acquire);
                    if should_post_now(now, last, POST_COOLDOWN_MS) {
                        LAST_POST_MS.store(now, Ordering::Release);
                        let target = HWND(TARGET.load(Ordering::Acquire) as *mut _);
                        if !target.is_invalid() {
                            unsafe {
                                let _ = PostMessageW(Some(target), WM_APP_TASKMGR, WPARAM(0), LPARAM(0));
                            }
                        }
                    }
                }
                return Decision::Swallow;
            }
            if should_swallow_ctrl_esc_slip(k.time, m.ctrl, m.shift, m.alt, m.win, m.last_shift_up, last_chord) {
                LAST_TASKMGR_CHORD.with(|c| c.set(Some(k.time)));
                HELD_AT.with(|c| c.set(Some(k.time)));
                HELD.store(true, Ordering::Release);
                return Decision::Swallow;
            }
        }
    }
    Decision::Pass
}

#[cfg(test)]
mod tests {
    use super::*;

    const ESC: u32 = VK_ESCAPE.0 as u32;

    #[test]
    fn only_ctrl_shift_esc_down_matches_taskmgr_chord() {
        assert!(is_taskmgr_chord(ESC, false, true, true, false, false));
        assert!(!is_taskmgr_chord(ESC, true, true, true, false, false));
        assert!(!is_taskmgr_chord(ESC, false, true, false, false, false));
        assert!(!is_taskmgr_chord(ESC, false, false, true, false, false));
        assert!(!is_taskmgr_chord(ESC, false, true, true, true, false));
        assert!(!is_taskmgr_chord(ESC, false, true, true, false, true));
        assert!(!is_taskmgr_chord(b'A' as u32, false, true, true, false, false));
    }

    #[test]
    fn post_throttle_coalesces_spam_within_cooldown() {
        assert!(should_post_now(1_000, 0, POST_COOLDOWN_MS));
        assert!(!should_post_now(1_050, 1_000, POST_COOLDOWN_MS));
        assert!(!should_post_now(1_199, 1_000, POST_COOLDOWN_MS));
        assert!(should_post_now(1_200, 1_000, POST_COOLDOWN_MS));
    }

    #[test]
    fn ctrl_esc_slip_is_swallowed_only_after_recent_shift_up_or_chord() {
        assert!(should_swallow_ctrl_esc_slip(1_150, true, false, false, false, Some(1_000), None));
        assert!(!should_swallow_ctrl_esc_slip(1_250, true, false, false, false, Some(1_000), None));
        assert!(should_swallow_ctrl_esc_slip(1_550, true, false, false, false, None, Some(1_000)));
        assert!(!should_swallow_ctrl_esc_slip(1_650, true, false, false, false, None, Some(1_000)));
        assert!(!should_swallow_ctrl_esc_slip(1_050, false, false, false, false, Some(1_000), Some(1_000)));
        assert!(!should_swallow_ctrl_esc_slip(1_050, true, false, true, false, Some(1_000), Some(1_000)));
        assert!(!should_swallow_ctrl_esc_slip(1_050, true, false, false, true, Some(1_000), Some(1_000)));
    }

    #[test]
    fn stale_held_latch_expires_and_post_cooldown_resets() {
        assert!(!is_held_active(false, Some(1_000), 1_010));
        assert!(!is_held_active(true, None, 1_010));
        assert!(is_held_active(true, Some(1_000), 1_500));
        assert!(is_held_active(true, Some(1_000), 970)); // backward tick jitter
        assert!(!is_held_active(true, Some(1_000), 1_000 + HELD_STALE_MS + 1));

        LAST_POST_MS.store(5_000, Ordering::Release);
        reset_post_cooldown();
        assert_eq!(LAST_POST_MS.load(Ordering::Acquire), 0);
    }

    #[test]
    fn stray_esc_up_is_swallowed_during_spam_window() {
        assert!(should_swallow_esc_up(1_500, true, None));
        assert!(should_swallow_esc_up(1_500, false, Some(1_000)));
        assert!(!should_swallow_esc_up(1_700, false, Some(1_000)));
        assert!(!should_swallow_esc_up(1_500, false, None));
    }
}
