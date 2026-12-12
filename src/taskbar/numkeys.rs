//! Win+1 to Win+9 for the dock's apps, in the dock's order (with Shift, a
//! new window). Windows' own taskbar keeps these keys even while hidden and
//! counts by its own order, so a low-level keyboard hook on its own thread
//! takes them first. Every other key passes straight through.
//!
//! The same hook lets the Windows key alone open the dock's Start menu
//! (`[taskbar] start_menu`) when no other app claims it. The key itself
//! passes straight through to other hooks and Windows as it goes down
//! and when it comes up: only if no other hook consumed it, no other
//! app sent an input meanwhile, and no other window took the front,
//! Windows' Start is kept shut on release and ours opens. While ours is
//! open the key is ours: Windows' Start is kept shut from the moment it
//! goes down, and its release closes ours. Win+E and the like work as
//! before.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU,
    VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_UP, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_QUIT,
};

use crate::events::{WM_APP_NUMBER, WM_APP_START};

/// Which modifier keys are down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub win: bool,
    pub shift: bool,
    pub other: bool,
}

/// The app (counted from 0) `vk` asks for, if the dock takes it: 1 to 9
/// with Win, alone or with Shift.
pub fn number(vk: u32, m: Mods) -> Option<usize> {
    let digit = vk.checked_sub(u32::from(b'1')).filter(|d| *d < 9)?;
    (m.win && !m.other).then_some(digit as usize)
}

/// The Windows key as the hook saw it go down and up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WinAlone {
    down: bool,
    /// Nothing else was pressed since.
    alone: bool,
    /// When it was last seen down (ms, the keys' own clock).
    at: u32,
}

/// What a key means for the Start menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartKey {
    Nothing,
    /// A new Windows key press started.
    Begin,
    /// It came up with nothing pressed meanwhile: pass it on first, and
    /// open ours only if no other app takes it.
    Check,
}

/// A key held down repeats sooner than this (ms). A press seen later is a
/// new one, even when its release never came (Win+L, a UAC prompt).
const REPEAT_MS: u32 = 1500;

fn is_win(vk: u32) -> bool {
    vk == u32::from(VK_LWIN.0) || vk == u32::from(VK_RWIN.0)
}

impl WinAlone {
    /// A real key `vk` went down, or `up`, at `at`; `already_down` is
    /// whether Windows already counts `vk` as held right now.
    fn key(&mut self, vk: u32, up: bool, at: u32, already_down: bool) -> StartKey {
        match (is_win(vk), up) {
            (true, false) if self.down && already_down && at.wrapping_sub(self.at) < REPEAT_MS => {
                self.at = at;
                StartKey::Nothing
            }
            (true, false) => {
                *self = WinAlone { down: true, alone: true, at };
                StartKey::Begin
            }
            (true, true) => {
                let alone = self.down && self.alone;
                *self = WinAlone::default();
                if alone { StartKey::Check } else { StartKey::Nothing }
            }
            (false, false) => {
                self.alone = false;
                StartKey::Nothing
            }
            (false, true) => StartKey::Nothing,
        }
    }

    /// An injected key from another program arrived while tracking Win.
    fn external(&mut self, vk: u32, up: bool) {
        if !self.down {
            return;
        }
        if is_win(vk) && up {
            // An earlier hook swallowed the real release and sent its own.
            *self = WinAlone::default();
        } else {
            self.alone = false;
        }
    }
}

/// The window told about a press (`WM_APP_NUMBER`, `WM_APP_START`).
static TARGET: AtomicIsize = AtomicIsize::new(0);
/// Whether the Windows key alone opens our Start menu.
static START_KEY: AtomicBool = AtomicBool::new(false);
/// Whether our Start menu is open: the Windows key then closes it.
static START_OPEN: AtomicBool = AtomicBool::new(false);
/// Incremented on each new Windows key press; cancels older pending checks.
static START_SEQ: AtomicUsize = AtomicUsize::new(0);
/// Incremented whenever another program injects a key.
static EXTERNAL_SEQ: AtomicUsize = AtomicUsize::new(0);
/// The foreground window when the Windows key went down (0 when none).
static FG_AT_DOWN: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    /// The Windows key, on the hook's own thread.
    static WIN: Cell<WinAlone> = const { Cell::new(WinAlone { down: false, alone: false, at: 0 }) };
}

/// The Windows key alone opens our Start menu from now on, or Windows' again.
pub fn set_start_key(on: bool) {
    START_KEY.store(on, Ordering::Relaxed);
}

/// Our Start menu opened or closed.
pub fn set_start_open(open: bool) {
    START_OPEN.store(open, Ordering::Relaxed);
}

/// Whether a lone Win release is ours to take: always while our Start menu
/// is open (it closes it), otherwise only when no other hook took it.
fn takes_release(next_took: bool, start_open: bool) -> bool {
    start_open || !next_took
}

pub fn start_seq() -> usize {
    START_SEQ.load(Ordering::Relaxed)
}

pub fn external_seq() -> usize {
    EXTERNAL_SEQ.load(Ordering::Relaxed)
}

pub fn fg_at_down() -> Option<isize> {
    let h = FG_AT_DOWN.load(Ordering::Relaxed);
    (h != 0).then_some(h)
}

/// The digit taken and still held, whose repeats do nothing.
static HELD: AtomicU32 = AtomicU32::new(0);
/// A key Windows gives no meaning: pressed while Win is down, it keeps
/// Start from opening when Win is let go (the digit itself never arrives).
const VK_NOTHING: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
/// Marks inputs we send ourselves so the hook tells them apart from
/// another program's shortcuts or Start-key helpers.
const OWN_INPUT: usize = 0x5050_4552;

/// The hook and its thread; dropping it gives the keys back to Windows.
pub struct NumberKeys {
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

impl NumberKeys {
    pub fn start(target: HWND) -> Result<NumberKeys, String> {
        TARGET.store(target.0 as isize, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::Builder::new().name("number-keys".into()).spawn(move || run(&tx)).map_err(|e| format!("number keys: {e}"))?;
        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(NumberKeys { thread_id, handle: Some(handle) }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("number keys thread ended early".into()),
        }
    }

    /// Presses go to another window from now on.
    pub fn report_to(&self, target: HWND) {
        TARGET.store(target.0 as isize, Ordering::Relaxed);
    }
}

impl Drop for NumberKeys {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run(ready: &Sender<Result<u32, String>>) {
    let mut msg = MSG::default();
    let id = unsafe {
        // Give the thread its message queue before anyone posts to it.
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    };
    let hook = unsafe { GetModuleHandleW(None).and_then(|m| SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(m.into()), 0)) };
    let hook = match hook {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(format!("number keys hook: {e}")));
            return;
        }
    };
    let _ = ready.send(Ok(id));
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {}
    unsafe {
        let _ = UnhookWindowsHookEx(hook);
    }
}

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(i32::from(vk.0)) < 0 }
}

fn mods() -> Mods {
    Mods { win: down(VK_LWIN) || down(VK_RWIN), shift: down(VK_SHIFT), other: down(VK_CONTROL) || down(VK_MENU) }
}

fn foreground_hwnd() -> isize {
    let h = unsafe { GetForegroundWindow() };
    if h.is_invalid() { 0 } else { h.0 as isize }
}

fn key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, dwExtraInfo: OWN_INPUT, ..Default::default() } } }
}

/// Keeps Windows' Start shut when the held Windows key comes up.
pub fn mask_start() {
    press_nothing();
}

fn press_nothing() {
    let inputs = [key_input(VK_NOTHING, KEYBD_EVENT_FLAGS(0)), key_input(VK_NOTHING, KEYEVENTF_KEYUP)];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

/// Keeps Windows' Start menu shut when a lone Win release is swallowed, and
/// releases `vk` so Windows never leaves the modifier stuck down. Returns
/// `false` if Windows refused the injected inputs (e.g. UIPI over an admin
/// window); in that case the caller must not swallow the real release.
fn suppress_start_on_up(vk: u32) -> bool {
    let win = VIRTUAL_KEY(vk as u16);
    let inputs = [key_input(VK_NOTHING, KEYBD_EVENT_FLAGS(0)), key_input(VK_NOTHING, KEYEVENTF_KEYUP), key_input(win, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY)];
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == inputs.len() as u32 }
}

fn post(msg: u32, wp: WPARAM, lp: LPARAM) {
    let target = HWND(TARGET.load(Ordering::Relaxed) as *mut _);
    unsafe {
        let _ = PostMessageW(Some(target), msg, wp, lp);
    }
}

/// Runs for every key on the system: only looks closer at the Windows key
/// and a digit.
unsafe extern "system" fn hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to the key's KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let injected = k.flags.0 & LLKHF_INJECTED.0 != 0;
        let up = k.flags.0 & LLKHF_UP.0 != 0;
        if injected {
            if k.dwExtraInfo != OWN_INPUT {
                EXTERNAL_SEQ.fetch_add(1, Ordering::Relaxed);
                WIN.with(|w| {
                    let mut s = w.get();
                    s.external(k.vkCode, up);
                    w.set(s);
                });
            }
            return unsafe { CallNextHookEx(None, code, wp, lp) };
        }
        let already_down = is_win(k.vkCode) && !up && down(VIRTUAL_KEY(k.vkCode as u16));
        let said = WIN.with(|w| {
            let mut s = w.get();
            let said = s.key(k.vkCode, up, k.time, already_down);
            w.set(s);
            said
        });
        match said {
            StartKey::Begin => {
                START_SEQ.fetch_add(1, Ordering::Relaxed);
                FG_AT_DOWN.store(foreground_hwnd(), Ordering::Relaxed);
                if START_KEY.load(Ordering::Relaxed) && START_OPEN.load(Ordering::Relaxed) {
                    // Shut Windows' Start now, not only on release: whatever
                    // comes in between, the release closes ours instead.
                    press_nothing();
                }
            }
            StartKey::Check if START_KEY.load(Ordering::Relaxed) => {
                let next = unsafe { CallNextHookEx(None, code, wp, lp) };
                if !takes_release(next.0 != 0, START_OPEN.load(Ordering::Relaxed)) {
                    return next;
                }
                if suppress_start_on_up(k.vkCode) {
                    let seq = START_SEQ.load(Ordering::Relaxed);
                    let ext = EXTERNAL_SEQ.load(Ordering::Relaxed);
                    post(WM_APP_START, WPARAM(seq), LPARAM(ext as isize));
                    return LRESULT(1);
                }
                return next;
            }
            StartKey::Check | StartKey::Nothing => {}
        }
        let digit = (u32::from(b'1')..=u32::from(b'9')).contains(&k.vkCode);
        if digit {
            let held = HELD.load(Ordering::Relaxed) == k.vkCode;
            if up {
                if held {
                    // Its press never arrived anywhere; nor does this.
                    HELD.store(0, Ordering::Relaxed);
                    return LRESULT(1);
                }
            } else if held {
                return LRESULT(1);
            } else {
                let m = mods();
                if let Some(n) = number(k.vkCode, m) {
                    HELD.store(k.vkCode, Ordering::Relaxed);
                    press_nothing();
                    post(WM_APP_NUMBER, WPARAM(n), LPARAM(isize::from(m.shift)));
                    return LRESULT(1);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_win_and_a_digit_is_taken() {
        let win = Mods { win: true, ..Mods::default() };
        assert_eq!(number(u32::from(b'1'), win), Some(0));
        assert_eq!(number(u32::from(b'9'), win), Some(8));
        assert_eq!(number(u32::from(b'3'), Mods { shift: true, ..win }), Some(2));
        // Typing a digit, Win+0, Win+D and Win+Alt+1 are not ours.
        assert_eq!(number(u32::from(b'1'), Mods::default()), None);
        assert_eq!(number(u32::from(b'0'), win), None);
        assert_eq!(number(u32::from(b'D'), win), None);
        assert_eq!(number(u32::from(b'1'), Mods { other: true, ..win }), None);
    }

    const LWIN: u32 = VK_LWIN.0 as u32;
    const E: u32 = b'E' as u32;

    #[test]
    fn the_windows_key_alone_checks_start_and_with_another_does_not() {
        let mut w = WinAlone::default();
        assert_eq!(w.key(LWIN, false, 0, false), StartKey::Begin);
        // Held down, it repeats.
        assert_eq!(w.key(LWIN, false, 500, true), StartKey::Nothing);
        assert_eq!(w.key(LWIN, false, 530, true), StartKey::Nothing);
        assert_eq!(w.key(LWIN, true, 600, true), StartKey::Check);
        // Win+E.
        assert_eq!(w.key(LWIN, false, 1000, false), StartKey::Begin);
        assert_eq!(w.key(E, false, 1100, false), StartKey::Nothing);
        assert_eq!(w.key(E, true, 1150, false), StartKey::Nothing);
        assert_eq!(w.key(LWIN, true, 1200, true), StartKey::Nothing);
        // A key let go of that was pressed before changes nothing.
        assert_eq!(w.key(LWIN, false, 2000, false), StartKey::Begin);
        assert_eq!(w.key(E, true, 2050, false), StartKey::Nothing);
        assert_eq!(w.key(LWIN, true, 2100, true), StartKey::Check);
    }

    #[test]
    fn an_open_start_menu_takes_the_windows_key_even_from_other_hooks() {
        assert!(takes_release(false, false));
        assert!(!takes_release(true, false), "another app claimed it");
        assert!(takes_release(true, true));
        assert!(takes_release(false, true));
    }

    #[test]
    fn a_press_whose_release_never_came_is_followed_by_a_new_one() {
        let mut w = WinAlone::default();
        // Win+L: the release goes to the lock screen.
        w.key(LWIN, false, 0, false);
        w.key(u32::from(b'L'), false, 100, false);
        assert_eq!(w.key(LWIN, false, 60_000, false), StartKey::Begin);
        assert_eq!(w.key(LWIN, true, 60_100, true), StartKey::Check);
        // An earlier hook swallowed the release, so the next tap is not a repeat.
        assert_eq!(w.key(LWIN, false, 60_200, false), StartKey::Begin);
        assert_eq!(w.key(LWIN, false, 60_400, false), StartKey::Begin);
        // A release without a press seen.
        assert_eq!(WinAlone::default().key(LWIN, true, 5, false), StartKey::Nothing);
    }

    #[test]
    fn an_external_injected_key_yields_the_start_key_to_that_app() {
        let mut w = WinAlone::default();
        assert_eq!(w.key(LWIN, false, 0, false), StartKey::Begin);
        // Another app injected a key to suppress Windows' Start menu.
        w.external(0xE8, false);
        assert_eq!(w.key(LWIN, true, 80, true), StartKey::Nothing);

        // An earlier hook swallowed the real release and injected Win up.
        assert_eq!(w.key(LWIN, false, 1000, false), StartKey::Begin);
        w.external(LWIN, true);
        assert_eq!(w.key(LWIN, true, 1050, false), StartKey::Nothing);
        assert_eq!(w.key(LWIN, false, 1200, false), StartKey::Begin);
    }
}
