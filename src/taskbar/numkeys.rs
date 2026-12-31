//! Windows key (`Win` tap deferral to external shortcuts), `Ctrl+Esc`, and
//! `Win+1..9` handling on the shared keyboard hook hub.
//!
//! When `[taskbar] start_menu` is active (`START_KEY == true`), physical
//! `VK_LWIN`/`VK_RWIN` presses and releases are always passed down the hook
//! chain (`CallNextHookEx`) so external launchers or key remappers (e.g.,
//! Raycast, PowerToys, AutoHotkey) can claim the Windows key cleanly.
//!
//! - If another hook claims `Win` (`CallNextHookEx != 0`), injects input while
//!   `Win` is down/up, or takes foreground within `START_SETTLE_MS`, Deskmate
//!   yields to that function and opens neither Deskmate's nor Windows' Start menu.
//! - If no external app claims a lone `Win` tap (or `Ctrl+Esc`), Deskmate
//!   swallows the final release from Windows (`win32k`), queues an asynchronous
//!   `[VK_NOTHING, Win UP]` mask on `key-inject` (avoiding `SendInput` inside
//!   `WH_KEYBOARD_LL`), and opens Deskmate's Start menu after `START_SETTLE_MS`.
//! - `Win+1..9` / `Win+Shift+1..9` activate dock apps locally, and `Win+D`
//!   routes to Desktop Launcher Show Desktop when active.
//! - `Win+L` calls `LockWorkStation()` directly.
//! - All other `Win+<key>` combos (`Win+E`, `Win+R`, etc.) pass natively to
//!   Windows without synthetic combo forwarding.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE,
    VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, PostMessageW, PostThreadMessageW, WM_APP,
};

use crate::events::{WM_APP_NUMBER, WM_APP_SHOW_DESKTOP, WM_APP_START};
use crate::log;
use crate::platform::keyhook::{self, Decision, KeyHook, OWN_INPUT, OWN_MASK_INPUT, PRIO_SHELL, VK_NOTHING};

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

/// A key held down repeats sooner than this (ms). A press seen later is a
/// new one, even when its release never came (Win+L, a UAC prompt).
const REPEAT_MS: u32 = 1500;
/// Safety expiry for in-flight synthetic inputs so a dropped event can never
/// stall the FIFO barrier indefinitely.
const INJECT_TIMEOUT_MS: u32 = 500;

/// Worker thread messages for non-blocking synthetic input / lock dispatch.
const WM_INJECT_MASK: u32 = WM_APP + 1;
const WM_INJECT_LOCK: u32 = WM_APP + 2;
const WM_INJECT_LOCAL_MASK: u32 = WM_APP + 3;
const WM_INJECT_SINGLE: u32 = WM_APP + 4;
const WM_INJECT_MASKED_WIN_UP: u32 = WM_APP + 5;

fn is_win(vk: u32) -> bool {
    vk == u32::from(VK_LWIN.0) || vk == u32::from(VK_RWIN.0)
}

fn is_pure_modifier(vk: u32) -> bool {
    matches!(
        VIRTUAL_KEY(vk as u16),
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_MENU | VK_LMENU | VK_RMENU
    )
}

/// Deterministic state of the Windows-key tracker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WinState {
    #[default]
    Idle,
    /// Physical `Win` went down and was forwarded to downstream hooks/Windows.
    /// Releasing `Win` may open Deskmate Start only if no modifier, combo key,
    /// external input injection, or downstream hook claim occurred.
    Pending { win_vk: u16, win_scan: u16, at: u32, saw_mod: bool, saw_external: bool },
    /// A downstream hook claimed `Win DOWN` (`CallNextHookEx != 0`); repeats
    /// and release pass directly to that hook.
    Claimed { win_vk: u16, at: u32 },
    /// Physical `Win` was used for a Deskmate-local action (`Win+1..9`, `Win+D`)
    /// and masked with `VK_NOTHING`.
    LocalCombo { win_vk: u16, win_scan: u16, at: u32 },
    /// Physical `Win` was used for a normal `Win+<key>` combo and passed natively.
    Forwarded { win_vk: u16, at: u32 },
}

/// Input snapshot passed to `WinMachine::handle`.
#[derive(Clone, Copy, Debug)]
struct KeyEvent {
    vk: u32,
    scan: u32,
    up: bool,
    ext: bool,
    injected: bool,
    extra: usize,
    time: u32,
    start_key: bool,
    show_desktop_key: bool,
    async_win_down: bool,
    ctrl: bool,
    shift: bool,
    alt: bool,
}

/// Side effect produced by `WinMachine::handle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookEffect {
    Pass,
    Swallow,
    ForwardAndSwallow,
    ForwardWinDown,
    CheckStartOnWinUp { win_vk: u16, win_scan: u16 },
    CheckStartOnCtrlEsc,
    ForwardAndQueueWinUp { win_vk: u16, win_scan: u16, ext: bool },
    TriggerNumber { index: usize, shift: bool, local_mask: bool },
    MaskAndNumber { index: usize, shift: bool },
    TriggerShowDesktop { local_mask: bool },
    MaskAndShowDesktop,
    LockWorkStation,
    InjectSingle { vk: u16, scan: u16, up: bool, ext: bool },
    /// External program injected input; let it pass and bump `EXTERNAL_SEQ`.
    ExternalInjected,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WinMachine {
    state: WinState,
    queued_injects: u32,
    queued_at: u32,
    swallowed_local_vk: u32,
    swallowed_local_at: u32,
}

impl WinMachine {
    fn win_in_progress(self) -> bool {
        matches!(self.state, WinState::Pending { .. } | WinState::LocalCombo { .. })
    }

    fn reset(&mut self) {
        self.state = WinState::Idle;
        self.queued_injects = 0;
        self.queued_at = 0;
        self.swallowed_local_vk = 0;
        self.swallowed_local_at = 0;
    }

    fn mark_claimed_down(&mut self, vk: u32, time: u32) {
        if let WinState::Pending { win_vk, .. } = self.state
            && u32::from(win_vk) == vk
        {
            self.state = WinState::Claimed { win_vk, at: time };
        }
    }

    fn mark_external_during_down(&mut self) {
        if let WinState::Pending { win_vk, win_scan, at, saw_mod, .. } = self.state {
            self.state = WinState::Pending { win_vk, win_scan, at, saw_mod, saw_external: true };
        }
    }

    fn handle(&mut self, ev: KeyEvent) -> HookEffect {
        if ev.injected {
            if ev.extra == OWN_MASK_INPUT {
                return HookEffect::Pass;
            }
            if ev.extra == OWN_INPUT {
                self.queued_injects = self.queued_injects.saturating_sub(1);
                // If a fresh Win tap already began before the previous tap's delayed
                // masked Win-UP landed, swallow the stale release so Windows keeps Win down.
                if is_win(ev.vk)
                    && ev.up
                    && matches!(self.state, WinState::Pending { win_vk, .. } if u32::from(win_vk) == ev.vk)
                {
                    return HookEffect::Swallow;
                }
                return HookEffect::Pass;
            }
            if matches!(self.state, WinState::Pending { .. }) {
                if is_win(ev.vk) && ev.up {
                    self.state = WinState::Idle;
                } else {
                    self.mark_external_during_down();
                }
            }
            return HookEffect::ExternalInjected;
        }

        if self.queued_injects > 0 && ev.time.wrapping_sub(self.queued_at) > INJECT_TIMEOUT_MS {
            self.queued_injects = 0;
        }

        // Strict FIFO barrier: keep physical typing strictly behind any in-flight
        // asynchronous `[VK_NOTHING, Win UP]` mask while still letting fresh Win
        // taps, Ctrl+Esc, local-combo keys, and releases of swallowed keys act at once.
        let is_swallowed_local = self.swallowed_local_vk != 0 && ev.vk == self.swallowed_local_vk;
        let bypass_barrier = is_swallowed_local
            || (ev.start_key
                && (matches!(self.state, WinState::Pending { .. } | WinState::LocalCombo { .. })
                    || (self.state == WinState::Idle
                        && (is_win(ev.vk) || (!ev.up && ev.vk == u32::from(VK_ESCAPE.0) && ev.ctrl && !ev.shift && !ev.alt)))));
        if self.queued_injects > 0 && !bypass_barrier {
            self.queued_injects = self.queued_injects.saturating_add(1);
            self.queued_at = ev.time;
            return HookEffect::InjectSingle { vk: ev.vk as u16, scan: ev.scan as u16, up: ev.up, ext: ev.ext };
        }

        // Swallow auto-repeats and release of any key consumed locally (while still
        // letting downstream hooks observe the balanced release).
        if self.swallowed_local_vk != 0 && ev.vk == self.swallowed_local_vk {
            if !ev.up && ev.time.wrapping_sub(self.swallowed_local_at) > REPEAT_MS {
                self.swallowed_local_vk = 0;
                self.swallowed_local_at = 0;
            } else {
                if ev.up {
                    self.swallowed_local_vk = 0;
                    self.swallowed_local_at = 0;
                    return HookEffect::ForwardAndSwallow;
                }
                self.swallowed_local_at = ev.time;
                return HookEffect::Swallow;
            }
        }

        if !ev.start_key {
            if matches!(self.state, WinState::Pending { .. } | WinState::LocalCombo { .. } | WinState::Claimed { .. }) {
                self.state = WinState::Idle;
            }
            if !ev.up {
                if ev.show_desktop_key && ev.async_win_down && !ev.ctrl && !ev.alt && !ev.shift && ev.vk == u32::from(b'D') {
                    self.swallowed_local_vk = ev.vk;
                    self.swallowed_local_at = ev.time;
                    return HookEffect::MaskAndShowDesktop;
                }
                let m = Mods { win: ev.async_win_down, shift: ev.shift, other: ev.ctrl || ev.alt };
                if let Some(index) = number(ev.vk, m) {
                    self.swallowed_local_vk = ev.vk;
                    self.swallowed_local_at = ev.time;
                    return HookEffect::MaskAndNumber { index, shift: m.shift };
                }
            }
            return HookEffect::Pass;
        }

        if is_win(ev.vk) {
            return self.handle_win_key(ev);
        }

        // Recover immediately if an upstream hook swallowed Win UP without injecting.
        if let WinState::Pending { at, .. } = self.state
            && !ev.async_win_down
            && ev.time.wrapping_sub(at) >= 100
        {
            self.state = WinState::Idle;
        }

        match self.state {
            WinState::Pending { win_vk, win_scan, at, saw_mod: _, saw_external } => {
                if ev.up {
                    return HookEffect::Pass;
                }
                if is_pure_modifier(ev.vk) {
                    self.state = WinState::Pending { win_vk, win_scan, at, saw_mod: true, saw_external };
                    return HookEffect::Pass;
                }
                if let Some(effect) = self.handle_local_win_chord(win_vk, win_scan, at, ev) {
                    return effect;
                }
                self.state = WinState::Forwarded { win_vk, at: ev.time };
                HookEffect::Pass
            }
            WinState::LocalCombo { win_vk, win_scan, at } => {
                if ev.up || is_pure_modifier(ev.vk) {
                    return HookEffect::Pass;
                }
                if let Some(effect) = self.handle_local_win_chord(win_vk, win_scan, at, ev) {
                    return effect;
                }
                self.state = WinState::Forwarded { win_vk, at: ev.time };
                HookEffect::Pass
            }
            WinState::Claimed { .. } | WinState::Forwarded { .. } => HookEffect::Pass,
            WinState::Idle => {
                if !ev.up && ev.vk == u32::from(VK_ESCAPE.0) && ev.ctrl && !ev.shift && !ev.alt {
                    self.swallowed_local_vk = ev.vk;
                    self.swallowed_local_at = ev.time;
                    return HookEffect::CheckStartOnCtrlEsc;
                }
                HookEffect::Pass
            }
        }
    }

    fn handle_win_key(&mut self, ev: KeyEvent) -> HookEffect {
        if !ev.up {
            match self.state {
                WinState::Pending { win_vk, win_scan, at, saw_mod, saw_external }
                    if u32::from(win_vk) == ev.vk && ev.time.wrapping_sub(at) < REPEAT_MS =>
                {
                    self.state = WinState::Pending { win_vk, win_scan, at: ev.time, saw_mod, saw_external };
                    HookEffect::Pass
                }
                WinState::LocalCombo { win_vk, win_scan, at }
                    if u32::from(win_vk) == ev.vk && ev.time.wrapping_sub(at) < REPEAT_MS =>
                {
                    self.state = WinState::LocalCombo { win_vk, win_scan, at: ev.time };
                    HookEffect::Pass
                }
                WinState::Claimed { win_vk, at } if u32::from(win_vk) == ev.vk && ev.time.wrapping_sub(at) < REPEAT_MS => {
                    self.state = WinState::Claimed { win_vk, at: ev.time };
                    HookEffect::Pass
                }
                WinState::Forwarded { win_vk, .. } if u32::from(win_vk) == ev.vk && ev.async_win_down => {
                    self.state = WinState::Forwarded { win_vk, at: ev.time };
                    HookEffect::Pass
                }
                _ => {
                    self.state = WinState::Pending { win_vk: ev.vk as u16, win_scan: ev.scan as u16, at: ev.time, saw_mod: false, saw_external: false };
                    HookEffect::ForwardWinDown
                }
            }
        } else {
            match self.state {
                WinState::Pending { win_vk, win_scan, saw_mod, saw_external, .. } => {
                    self.state = WinState::Idle;
                    if !saw_mod && !saw_external {
                        HookEffect::CheckStartOnWinUp { win_vk, win_scan }
                    } else {
                        HookEffect::Pass
                    }
                }
                WinState::LocalCombo { .. } => {
                    self.state = WinState::Idle;
                    if self.queued_injects > 0 {
                        self.queued_injects = self.queued_injects.saturating_add(1);
                        self.queued_at = ev.time;
                        HookEffect::ForwardAndQueueWinUp { win_vk: ev.vk as u16, win_scan: ev.scan as u16, ext: ev.ext }
                    } else {
                        HookEffect::Pass
                    }
                }
                WinState::Claimed { .. } | WinState::Forwarded { .. } | WinState::Idle => {
                    self.state = WinState::Idle;
                    HookEffect::Pass
                }
            }
        }
    }

    fn handle_local_win_chord(&mut self, win_vk: u16, win_scan: u16, at: u32, ev: KeyEvent) -> Option<HookEffect> {
        let m = Mods { win: true, shift: ev.shift, other: ev.ctrl || ev.alt };
        if let Some(index) = number(ev.vk, m) {
            self.state = WinState::LocalCombo { win_vk, win_scan, at };
            self.swallowed_local_vk = ev.vk;
            self.swallowed_local_at = ev.time;
            self.queued_injects = self.queued_injects.saturating_add(2);
            self.queued_at = ev.time;
            return Some(HookEffect::TriggerNumber { index, shift: m.shift, local_mask: true });
        }
        if ev.show_desktop_key && ev.vk == u32::from(b'D') && !ev.ctrl && !ev.alt && !ev.shift {
            self.state = WinState::LocalCombo { win_vk, win_scan, at };
            self.swallowed_local_vk = ev.vk;
            self.swallowed_local_at = ev.time;
            self.queued_injects = self.queued_injects.saturating_add(2);
            self.queued_at = ev.time;
            return Some(HookEffect::TriggerShowDesktop { local_mask: true });
        }
        if ev.vk == u32::from(b'L') && !ev.ctrl && !ev.alt && !ev.shift {
            self.state = WinState::Idle;
            self.swallowed_local_vk = ev.vk;
            self.swallowed_local_at = ev.time;
            return Some(HookEffect::LockWorkStation);
        }
        None
    }
}

/// The window told about a press (`WM_APP_NUMBER`, `WM_APP_START`).
static TARGET: AtomicIsize = AtomicIsize::new(0);
/// Dedicated input injector worker thread ID (0 while stopped).
static INJECT_TID: AtomicU32 = AtomicU32::new(0);
/// Whether the Windows key alone opens our Start menu.
static START_KEY: AtomicBool = AtomicBool::new(false);
/// True while `WinMachine` is actively tracking an in-progress `Win` hold.
static WIN_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
/// Whether Win+D routes through Deskmate Show Desktop (showing the Desktop Launcher).
static SHOW_DESKTOP_KEY: AtomicBool = AtomicBool::new(false);
/// Incremented on each new Windows key press or deliberate `Ctrl+Esc`;
/// cancels older pending checks.
static START_SEQ: AtomicUsize = AtomicUsize::new(0);
/// Incremented whenever another program injects a key.
static EXTERNAL_SEQ: AtomicUsize = AtomicUsize::new(0);
/// Snapshot of `EXTERNAL_SEQ` captured when the current `Win` key went down.
static EXT_AT_DOWN: AtomicUsize = AtomicUsize::new(0);
/// The foreground window when the Windows key went down (0 when none).
static FG_AT_DOWN: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    /// Windows-key state machine, owned exclusively by the hub hook thread.
    static MACHINE: Cell<WinMachine> = const { Cell::new(WinMachine { state: WinState::Idle, queued_injects: 0, queued_at: 0, swallowed_local_vk: 0, swallowed_local_at: 0 }) };
    static LAST_REARM_GEN: Cell<u64> = const { Cell::new(0) };
}

/// The Windows key alone opens our Start menu from now on, or Windows' again.
pub fn set_start_key(on: bool) {
    let was = START_KEY.swap(on, Ordering::AcqRel);
    if was && !on {
        WIN_IN_PROGRESS.store(false, Ordering::Release);
        keyhook::set_virtual_win_down(false);
    }
}

/// Whether `Win+D` toggles Deskmate's Desktop Launcher instead of Windows Explorer's Show Desktop.
pub fn set_show_desktop_key(on: bool) {
    SHOW_DESKTOP_KEY.store(on, Ordering::Release);
}

/// Compatibility no-op kept for callers tracking Start flyout state.
pub fn set_start_open(_open: bool) {}

/// True while `WinMachine` is tracking an active physical `Win` hold (`Pending` or `LocalCombo`).
pub fn win_in_progress() -> bool {
    START_KEY.load(Ordering::Acquire) && WIN_IN_PROGRESS.load(Ordering::Acquire)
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

/// Registration on the shared keyboard hub plus its dedicated `key-inject`
/// worker thread; dropping it gives the keys back to Windows cleanly.
pub struct NumberKeys {
    _hook: KeyHook,
}

impl NumberKeys {
    pub fn start(target: HWND) -> Result<NumberKeys, String> {
        TARGET.store(target.0 as isize, Ordering::Release);
        keyhook::set_virtual_win_down(false);
        let hook = KeyHook::register_with_worker(
            "key-inject",
            PRIO_SHELL,
            hook_handler,
            |thread_id| {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
                }
                INJECT_TID.store(thread_id, Ordering::Release);
                Ok(())
            },
            |_state, msg| match msg.message {
                WM_INJECT_MASK => send_mask_sync(OWN_MASK_INPUT),
                WM_INJECT_LOCK => {
                    if let Err(e) = unsafe { LockWorkStation() } {
                        log::debug(&format!("taskbar: LockWorkStation failed: {e}"));
                    }
                }
                WM_INJECT_LOCAL_MASK => send_mask_sync(OWN_INPUT),
                WM_INJECT_SINGLE => {
                    let (vk, scan, up, ext) = unpack_single(msg.wParam, msg.lParam);
                    send_single(vk, scan, up, ext);
                }
                WM_INJECT_MASKED_WIN_UP => {
                    send_masked_win_up(msg.wParam.0 as u16, msg.lParam.0 as u16);
                }
                _ => {}
            },
            |_state| {
                INJECT_TID.store(0, Ordering::Release);
            },
        );
        match hook {
            Ok(hook) => Ok(NumberKeys { _hook: hook }),
            Err(e) => {
                TARGET.store(0, Ordering::Release);
                keyhook::set_virtual_win_down(false);
                Err(e)
            }
        }
    }

    /// Presses go to another window from now on.
    pub fn report_to(&self, target: HWND) {
        TARGET.store(target.0 as isize, Ordering::Release);
    }
}

impl Drop for NumberKeys {
    fn drop(&mut self) {
        TARGET.store(0, Ordering::Release);
        WIN_IN_PROGRESS.store(false, Ordering::Release);
        keyhook::set_virtual_win_down(false);
    }
}

fn pack_single(vk: u16, scan: u16, up: bool, ext: bool) -> (WPARAM, LPARAM) {
    let wp = (vk as usize) | ((scan as usize) << 16);
    let lp = isize::from(up) | (isize::from(ext) << 1);
    (WPARAM(wp), LPARAM(lp))
}

fn unpack_single(wp: WPARAM, lp: LPARAM) -> (u16, u16, bool, bool) {
    let w = wp.0;
    let l = lp.0;
    (w as u16, (w >> 16) as u16, l & 1 != 0, l & 2 != 0)
}

fn key_input_tagged(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS, extra: usize) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, dwExtraInfo: extra, ..Default::default() } },
    }
}

fn key_input(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    key_input_tagged(vk, scan, flags, OWN_INPUT)
}

fn send_mask_sync(extra: usize) {
    keyhook::send_mask_keys(extra);
}

fn send_masked_win_up(win_vk: u16, win_scan: u16) {
    let inputs = [
        key_input(VK_NOTHING, 0, KEYBD_EVENT_FLAGS(0)),
        key_input(VK_NOTHING, 0, KEYEVENTF_KEYUP),
        key_input(VIRTUAL_KEY(win_vk), win_scan, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

fn send_single(vk: u16, scan: u16, up: bool, ext: bool) {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if ext {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let inputs = [key_input(VIRTUAL_KEY(vk), scan, flags)];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

fn post_inject(msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    let tid = INJECT_TID.load(Ordering::Acquire);
    if tid == 0 {
        return false;
    }
    unsafe { PostThreadMessageW(tid, msg, wp, lp) }.is_ok()
}

/// Synchronous mask helper for off-hook UI callers (e.g. open Start flyout
/// backstop) so `VK_NOTHING` completes before an unhandled `Win` key-up can
/// reach Explorer. Must NEVER be called from inside `WH_KEYBOARD_LL`.
pub fn mask_start_sync() {
    send_mask_sync(OWN_MASK_INPUT);
}

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(i32::from(vk.0)) < 0 }
}

fn foreground_hwnd() -> isize {
    let h = unsafe { GetForegroundWindow() };
    if h.is_invalid() { 0 } else { h.0 as isize }
}

fn post(msg: u32, wp: WPARAM, lp: LPARAM) {
    let target = HWND(TARGET.load(Ordering::Acquire) as *mut _);
    if !target.is_invalid() {
        unsafe {
            let _ = PostMessageW(Some(target), msg, wp, lp);
        }
    }
}

/// Runs for every key on the system at `PRIO_SHELL` (last in Deskmate's hub).
unsafe fn hook_handler(code: i32, wp: WPARAM, lp: LPARAM, k: &KBDLLHOOKSTRUCT) -> Decision {
    if code != HC_ACTION as i32 {
        return Decision::Pass;
    }
    let start_key = START_KEY.load(Ordering::Acquire);
    let show_desktop_key = SHOW_DESKTOP_KEY.load(Ordering::Acquire);
    let injected = k.flags.0 & LLKHF_INJECTED.0 != 0;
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
        MACHINE.with(|cell| {
            let mut m = cell.get();
            m.reset();
            cell.set(m);
        });
        WIN_IN_PROGRESS.store(false, Ordering::Release);
        keyhook::set_virtual_win_down(false);
    }
    let need_async_win = !injected;
    let mods = if injected { keyhook::ModState::default() } else { keyhook::modifiers(k.time) };
    let ev = KeyEvent {
        vk: k.vkCode,
        scan: k.scanCode,
        up: k.flags.0 & LLKHF_UP.0 != 0,
        ext: k.flags.0 & LLKHF_EXTENDED.0 != 0,
        injected,
        extra: k.dwExtraInfo,
        time: k.time,
        start_key,
        show_desktop_key,
        async_win_down: if need_async_win { down(VK_LWIN) || down(VK_RWIN) } else { false },
        ctrl: mods.ctrl,
        shift: mods.shift,
        alt: mods.alt,
    };

    let (effect, active_win) = MACHINE.with(|cell| {
        let mut m = cell.get();
        let effect = m.handle(ev);
        cell.set(m);
        (effect, m.win_in_progress())
    });
    WIN_IN_PROGRESS.store(active_win, Ordering::Release);
    keyhook::set_virtual_win_down(false);

    match effect {
        HookEffect::Pass => Decision::Pass,
        HookEffect::Swallow => Decision::Swallow,
        HookEffect::ForwardAndSwallow => {
            let _ = unsafe { CallNextHookEx(None, code, wp, lp) };
            Decision::Swallow
        }
        HookEffect::ExternalInjected => {
            EXTERNAL_SEQ.fetch_add(1, Ordering::Relaxed);
            Decision::Pass
        }
        HookEffect::ForwardWinDown => {
            START_SEQ.fetch_add(1, Ordering::Relaxed);
            let ext_at_down = EXTERNAL_SEQ.load(Ordering::Relaxed);
            EXT_AT_DOWN.store(ext_at_down, Ordering::Relaxed);
            FG_AT_DOWN.store(foreground_hwnd(), Ordering::Relaxed);
            let next = unsafe { CallNextHookEx(None, code, wp, lp) };
            if next.0 != 0 {
                MACHINE.with(|cell| {
                    let mut m = cell.get();
                    m.mark_claimed_down(ev.vk, ev.time);
                    cell.set(m);
                });
                WIN_IN_PROGRESS.store(false, Ordering::Release);
            } else if EXTERNAL_SEQ.load(Ordering::Relaxed) != ext_at_down {
                MACHINE.with(|cell| {
                    let mut m = cell.get();
                    m.mark_external_during_down();
                    cell.set(m);
                });
            }
            Decision::Forward(next)
        }
        HookEffect::CheckStartOnWinUp { win_vk, win_scan } => {
            let next = unsafe { CallNextHookEx(None, code, wp, lp) };
            let ext_at_down = EXT_AT_DOWN.load(Ordering::Relaxed);
            if next.0 != 0 {
                return Decision::Forward(next);
            }
            if EXTERNAL_SEQ.load(Ordering::Relaxed) != ext_at_down {
                return Decision::Forward(LRESULT(0));
            }
            MACHINE.with(|cell| {
                let mut m = cell.get();
                m.queued_injects = m.queued_injects.saturating_add(3);
                m.queued_at = ev.time;
                cell.set(m);
            });
            if !post_inject(WM_INJECT_MASKED_WIN_UP, WPARAM(win_vk as usize), LPARAM(win_scan as isize)) {
                MACHINE.with(|cell| {
                    let mut m = cell.get();
                    m.queued_injects = m.queued_injects.saturating_sub(3);
                    cell.set(m);
                });
                return Decision::Forward(LRESULT(0));
            }
            let seq = START_SEQ.load(Ordering::Relaxed);
            post(WM_APP_START, WPARAM(seq), LPARAM(ext_at_down as isize));
            Decision::Swallow
        }
        HookEffect::CheckStartOnCtrlEsc => {
            let fg = foreground_hwnd();
            let ext_at_down = EXTERNAL_SEQ.load(Ordering::Relaxed);
            let next = unsafe { CallNextHookEx(None, code, wp, lp) };
            if next.0 != 0 || EXTERNAL_SEQ.load(Ordering::Relaxed) != ext_at_down {
                MACHINE.with(|cell| {
                    let mut m = cell.get();
                    m.swallowed_local_vk = 0;
                    m.swallowed_local_at = 0;
                    cell.set(m);
                });
                return Decision::Forward(next);
            }
            let seq = START_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
            FG_AT_DOWN.store(fg, Ordering::Relaxed);
            EXT_AT_DOWN.store(ext_at_down, Ordering::Relaxed);
            post(WM_APP_START, WPARAM(seq), LPARAM(ext_at_down as isize));
            Decision::Swallow
        }
        HookEffect::ForwardAndQueueWinUp { win_vk, win_scan, ext } => {
            let next = unsafe { CallNextHookEx(None, code, wp, lp) };
            let (p_wp, p_lp) = pack_single(win_vk, win_scan, true, ext);
            if next.0 != 0 || !post_inject(WM_INJECT_SINGLE, p_wp, p_lp) {
                MACHINE.with(|cell| {
                    let mut m = cell.get();
                    m.queued_injects = m.queued_injects.saturating_sub(1);
                    cell.set(m);
                });
                return Decision::Forward(next);
            }
            Decision::Swallow
        }
        HookEffect::TriggerNumber { index, shift, local_mask } => {
            let _ = unsafe { CallNextHookEx(None, code, wp, lp) };
            if local_mask && !post_inject(WM_INJECT_LOCAL_MASK, WPARAM(0), LPARAM(0)) {
                MACHINE.with(|cell| {
                    let mut m = cell.get();
                    m.queued_injects = m.queued_injects.saturating_sub(2);
                    cell.set(m);
                });
            }
            post(WM_APP_NUMBER, WPARAM(index), LPARAM(isize::from(shift)));
            Decision::Swallow
        }
        HookEffect::MaskAndNumber { index, shift } => {
            let _ = unsafe { CallNextHookEx(None, code, wp, lp) };
            let _ = post_inject(WM_INJECT_MASK, WPARAM(0), LPARAM(0));
            post(WM_APP_NUMBER, WPARAM(index), LPARAM(isize::from(shift)));
            Decision::Swallow
        }
        HookEffect::TriggerShowDesktop { local_mask } => {
            let _ = unsafe { CallNextHookEx(None, code, wp, lp) };
            if local_mask && !post_inject(WM_INJECT_LOCAL_MASK, WPARAM(0), LPARAM(0)) {
                MACHINE.with(|cell| {
                    let mut m = cell.get();
                    m.queued_injects = m.queued_injects.saturating_sub(2);
                    cell.set(m);
                });
            }
            post(WM_APP_SHOW_DESKTOP, WPARAM(0), LPARAM(0));
            Decision::Swallow
        }
        HookEffect::MaskAndShowDesktop => {
            let _ = unsafe { CallNextHookEx(None, code, wp, lp) };
            let _ = post_inject(WM_INJECT_MASK, WPARAM(0), LPARAM(0));
            post(WM_APP_SHOW_DESKTOP, WPARAM(0), LPARAM(0));
            Decision::Swallow
        }
        HookEffect::LockWorkStation => {
            let _ = unsafe { CallNextHookEx(None, code, wp, lp) };
            let _ = post_inject(WM_INJECT_LOCK, WPARAM(0), LPARAM(0));
            Decision::Swallow
        }
        HookEffect::InjectSingle { vk, scan, up, ext } => {
            let (wp, lp) = pack_single(vk, scan, up, ext);
            if !post_inject(WM_INJECT_SINGLE, wp, lp) {
                MACHINE.with(|cell| {
                    let mut m = cell.get();
                    m.queued_injects = m.queued_injects.saturating_sub(1);
                    cell.set(m);
                });
                return Decision::Pass;
            }
            Decision::Swallow
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LWIN: u32 = VK_LWIN.0 as u32;
    const ESC: u32 = VK_ESCAPE.0 as u32;
    const E: u32 = b'E' as u32;
    const D: u32 = b'D' as u32;
    const L: u32 = b'L' as u32;
    const DIGIT_1: u32 = b'1' as u32;
    const LSHIFT: u32 = VK_LSHIFT.0 as u32;

    fn key(vk: u32, up: bool, time: u32) -> KeyEvent {
        KeyEvent {
            vk,
            scan: vk & 0xFF,
            up,
            ext: is_win(vk),
            injected: false,
            extra: 0,
            time,
            start_key: true,
            show_desktop_key: false,
            async_win_down: false,
            ctrl: false,
            shift: false,
            alt: false,
        }
    }

    fn own_inj(vk: u32, up: bool, time: u32) -> KeyEvent {
        KeyEvent { injected: true, extra: OWN_INPUT, ..key(vk, up, time) }
    }

    #[test]
    fn only_win_and_a_digit_is_taken() {
        let win = Mods { win: true, ..Mods::default() };
        assert_eq!(number(u32::from(b'1'), win), Some(0));
        assert_eq!(number(u32::from(b'9'), win), Some(8));
        assert_eq!(number(u32::from(b'3'), Mods { shift: true, ..win }), Some(2));
        assert_eq!(number(u32::from(b'1'), Mods::default()), None);
        assert_eq!(number(u32::from(b'0'), win), None);
        assert_eq!(number(u32::from(b'D'), win), None);
        assert_eq!(number(u32::from(b'1'), Mods { other: true, ..win }), None);
    }

    #[test]
    fn lone_win_tap_forwards_for_external_hooks_and_rapid_50x_spam_stays_clean() {
        let mut m = WinMachine::default();
        for i in 0..50u32 {
            let t = i * 20;
            assert_eq!(m.handle(key(LWIN, false, t)), HookEffect::ForwardWinDown);
            assert!(m.win_in_progress());
            // Auto-repeat while held passes straight through.
            assert_eq!(m.handle(key(LWIN, false, t + 5)), HookEffect::Pass);
            assert_eq!(
                m.handle(key(LWIN, true, t + 10)),
                HookEffect::CheckStartOnWinUp { win_vk: LWIN as u16, win_scan: (LWIN as u16) & 0xFF }
            );
            assert!(!m.win_in_progress());
        }
    }

    #[test]
    fn delayed_own_win_up_is_swallowed_if_a_new_win_press_already_started() {
        let mut m = WinMachine::default();
        assert_eq!(m.handle(key(LWIN, false, 100)), HookEffect::ForwardWinDown);
        assert_eq!(
            m.handle(key(LWIN, true, 110)),
            HookEffect::CheckStartOnWinUp { win_vk: LWIN as u16, win_scan: (LWIN as u16) & 0xFF }
        );
        // Simulate hook_handler queueing WM_INJECT_MASKED_WIN_UP (3 events).
        m.queued_injects = 3;
        m.queued_at = 110;

        // While queued mask is in flight, normal typing serializes behind Win UP.
        assert_eq!(
            m.handle(key(E, false, 111)),
            HookEffect::InjectSingle { vk: E as u16, scan: E as u16, up: false, ext: false }
        );
        assert_eq!(m.queued_injects, 4);

        // Fresh Win DOWN bypasses the FIFO barrier.
        assert_eq!(m.handle(key(LWIN, false, 112)), HookEffect::ForwardWinDown);
        assert!(m.win_in_progress());

        // Previous tap's VK_NOTHING echoes pass; its delayed Win UP is swallowed so #2 stays held.
        assert_eq!(m.handle(own_inj(VK_NOTHING.0 as u32, false, 113)), HookEffect::Pass);
        assert_eq!(m.handle(own_inj(VK_NOTHING.0 as u32, true, 113)), HookEffect::Pass);
        assert_eq!(m.handle(own_inj(LWIN, true, 113)), HookEffect::Swallow);
        assert_eq!(m.handle(own_inj(E, false, 114)), HookEffect::Pass);
        assert_eq!(m.queued_injects, 0);
        assert!(m.win_in_progress());
    }

    #[test]
    fn external_claim_or_injection_cancels_start_without_stuck_state() {
        // Downstream hook claims Win DOWN.
        let mut m = WinMachine::default();
        assert_eq!(m.handle(key(LWIN, false, 10)), HookEffect::ForwardWinDown);
        m.mark_claimed_down(LWIN, 10);
        assert!(!m.win_in_progress());
        assert_eq!(m.handle(key(LWIN, false, 20)), HookEffect::Pass);
        assert_eq!(m.handle(key(LWIN, true, 30)), HookEffect::Pass);

        // External hook injects a mask key (or hotkey like Alt+Space) during Win hold.
        assert_eq!(m.handle(key(LWIN, false, 100)), HookEffect::ForwardWinDown);
        assert_eq!(m.handle(KeyEvent { injected: true, extra: 0, ..key(0xFF, false, 110) }), HookEffect::ExternalInjected);
        assert_eq!(m.handle(key(LWIN, true, 120)), HookEffect::Pass);
        assert!(!m.win_in_progress());

        // Upstream hook passes Win DOWN, swallows Win UP, and injects its own Win UP.
        assert_eq!(m.handle(key(LWIN, false, 200)), HookEffect::ForwardWinDown);
        assert_eq!(m.handle(KeyEvent { injected: true, extra: 0, ..key(LWIN, true, 220) }), HookEffect::ExternalInjected);
        assert!(!m.win_in_progress());

        // Upstream hook passes Win DOWN and swallows Win UP without injecting: recovers past 100ms.
        assert_eq!(m.handle(key(LWIN, false, 300)), HookEffect::ForwardWinDown);
        assert_eq!(m.handle(KeyEvent { async_win_down: false, ..key(E, false, 410) }), HookEffect::Pass);
        assert!(!m.win_in_progress());
    }

    #[test]
    fn win_e_passes_natively_and_fifo_timeout_recovers() {
        let mut m = WinMachine::default();
        assert_eq!(m.handle(key(LWIN, false, 100)), HookEffect::ForwardWinDown);
        assert_eq!(m.handle(key(E, false, 110)), HookEffect::Pass);
        assert_eq!(m.handle(key(E, true, 120)), HookEffect::Pass);
        assert_eq!(m.handle(key(LWIN, true, 130)), HookEffect::Pass);
        assert_eq!(m.state, WinState::Idle);

        // Lost echo recovers after INJECT_TIMEOUT_MS.
        m.queued_injects = 2;
        m.queued_at = 200;
        assert_eq!(m.handle(key(E, true, 200 + INJECT_TIMEOUT_MS + 1)), HookEffect::Pass);
        assert_eq!(m.queued_injects, 0);
    }

    #[test]
    fn win_digits_and_win_l_stay_local_and_serialize_fast_release() {
        let mut m = WinMachine::default();
        assert_eq!(m.handle(key(LWIN, false, 10)), HookEffect::ForwardWinDown);
        assert_eq!(
            m.handle(KeyEvent { shift: true, ..key(DIGIT_1, false, 20) }),
            HookEffect::TriggerNumber { index: 0, shift: true, local_mask: true }
        );
        assert_eq!(m.queued_injects, 2);
        assert_eq!(m.handle(key(DIGIT_1, false, 30)), HookEffect::Swallow);
        assert_eq!(m.handle(key(DIGIT_1, true, 40)), HookEffect::ForwardAndSwallow);
        // Win UP before local mask echoed serializes behind it.
        assert_eq!(
            m.handle(key(LWIN, true, 50)),
            HookEffect::ForwardAndQueueWinUp { win_vk: LWIN as u16, win_scan: (LWIN as u16) & 0xFF, ext: true }
        );
        assert_eq!(m.queued_injects, 3);

        // Drain echoes.
        m.handle(own_inj(VK_NOTHING.0 as u32, false, 55));
        m.handle(own_inj(VK_NOTHING.0 as u32, true, 55));
        m.handle(own_inj(LWIN, true, 55));
        assert_eq!(m.queued_injects, 0);

        assert_eq!(m.handle(key(LWIN, false, 200)), HookEffect::ForwardWinDown);
        assert_eq!(m.handle(key(L, false, 210)), HookEffect::LockWorkStation);
        assert_eq!(m.handle(key(L, true, 220)), HookEffect::ForwardAndSwallow);
        assert_eq!(m.handle(key(LWIN, true, 230)), HookEffect::Pass);
        assert_eq!(m.queued_injects, 0);
    }

    #[test]
    fn win_shift_alone_does_not_open_start_and_ctrl_esc_checks_external_hooks() {
        let mut m = WinMachine::default();
        assert_eq!(m.handle(key(LWIN, false, 10)), HookEffect::ForwardWinDown);
        assert_eq!(m.handle(key(LSHIFT, false, 20)), HookEffect::Pass);
        assert_eq!(m.handle(key(LWIN, true, 30)), HookEffect::Pass);
        assert!(!m.win_in_progress());

        assert_eq!(m.handle(KeyEvent { ctrl: true, ..key(ESC, false, 100) }), HookEffect::CheckStartOnCtrlEsc);
        assert_eq!(m.handle(key(ESC, true, 120)), HookEffect::ForwardAndSwallow);
        // When start_key is off, Ctrl+Esc passes straight to Windows.
        assert_eq!(m.handle(KeyEvent { ctrl: true, start_key: false, ..key(ESC, false, 200) }), HookEffect::Pass);
    }

    #[test]
    fn orphan_win_up_and_mask_tag_isolation() {
        let mut m = WinMachine::default();
        assert_eq!(m.handle(key(LWIN, true, 10)), HookEffect::Pass);

        m.queued_injects = 2;
        m.queued_at = 100;
        // OWN_MASK_INPUT from Alt+Tab or Start flyout must NOT decrement queued_injects.
        assert_eq!(m.handle(KeyEvent { injected: true, extra: OWN_MASK_INPUT, ..key(VK_NOTHING.0 as u32, false, 111) }), HookEffect::Pass);
        assert_eq!(m.queued_injects, 2);

        // Fresh Win tap and Ctrl+Esc bypass the FIFO barrier.
        assert_eq!(m.handle(key(LWIN, false, 113)), HookEffect::ForwardWinDown);
        assert!(m.win_in_progress());
        assert_eq!(
            m.handle(key(LWIN, true, 114)),
            HookEffect::CheckStartOnWinUp { win_vk: LWIN as u16, win_scan: (LWIN as u16) & 0xFF }
        );
        assert_eq!(m.handle(KeyEvent { ctrl: true, ..key(ESC, false, 115) }), HookEffect::CheckStartOnCtrlEsc);
        assert_eq!(m.handle(key(ESC, true, 116)), HookEffect::ForwardAndSwallow);
        assert_eq!(m.queued_injects, 2);
    }

    #[test]
    fn pack_and_unpack_round_trip() {
        let (wp, lp) = pack_single(VK_RWIN.0, 0x5C, true, true);
        assert_eq!(unpack_single(wp, lp), (VK_RWIN.0, 0x5C, true, true));
    }

    #[test]
    fn win_d_routes_to_show_desktop_only_when_enabled_and_unmodified() {
        let mut m = WinMachine::default();
        let d_key = |up, t, show_desktop_key| KeyEvent { show_desktop_key, ..key(D, up, t) };

        // Disabled: passes Win+D natively to Windows Explorer.
        assert_eq!(m.handle(key(LWIN, false, 10)), HookEffect::ForwardWinDown);
        assert_eq!(m.handle(d_key(false, 20, false)), HookEffect::Pass);
        assert_eq!(m.handle(d_key(true, 30, false)), HookEffect::Pass);
        assert_eq!(m.handle(key(LWIN, true, 40)), HookEffect::Pass);

        // Enabled: swallows D locally from Windows and triggers WM_APP_SHOW_DESKTOP once per tap.
        assert_eq!(m.handle(key(LWIN, false, 100)), HookEffect::ForwardWinDown);
        assert_eq!(m.handle(d_key(false, 110, true)), HookEffect::TriggerShowDesktop { local_mask: true });
        assert_eq!(m.handle(d_key(false, 130, true)), HookEffect::Swallow);
        assert_eq!(m.handle(d_key(true, 140, true)), HookEffect::ForwardAndSwallow);
        // Pressing D again while holding Win toggles Show Desktop a second time.
        assert_eq!(m.handle(d_key(false, 150, true)), HookEffect::TriggerShowDesktop { local_mask: true });
        assert_eq!(m.handle(d_key(true, 160, true)), HookEffect::ForwardAndSwallow);
        m.queued_injects = 0;
        assert_eq!(m.handle(key(LWIN, true, 170)), HookEffect::Pass);

        // Ctrl+Win+D still goes through natively to Windows even with show_desktop_key on.
        assert_eq!(m.handle(key(LWIN, false, 200)), HookEffect::ForwardWinDown);
        assert_eq!(m.handle(KeyEvent { ctrl: true, show_desktop_key: true, ..key(D, false, 210) }), HookEffect::Pass);
        assert_eq!(m.handle(key(D, true, 215)), HookEffect::Pass);
        assert_eq!(m.handle(key(LWIN, true, 220)), HookEffect::Pass);

        // start_key=false with show_desktop_key=true masks Windows Start and triggers Show Desktop.
        assert_eq!(
            m.handle(KeyEvent { start_key: false, show_desktop_key: true, async_win_down: true, ..key(D, false, 300) }),
            HookEffect::MaskAndShowDesktop
        );
        assert_eq!(m.handle(KeyEvent { start_key: false, show_desktop_key: true, ..key(D, true, 310) }), HookEffect::ForwardAndSwallow);
    }
}
