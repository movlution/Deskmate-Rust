//! Single process-wide owner for low-level keyboard hooks (`WH_KEYBOARD_LL`).
//!
//! All keyboard consumers register onto one `WH_KEYBOARD_LL` hook running on
//! one `THREAD_PRIORITY_TIME_CRITICAL` thread so:
//! - Windows traverses a single hook instead of 5 separate OS threads/queues,
//!   dramatically reducing timeout and race risk during rapid key spam.
//! - A zero-lock hybrid event-stream `ModTracker` records modifier transitions
//!   inside `hub_proc` before handlers run, eliminating `GetAsyncKeyState` races
//!   during rapid `Win` and `Ctrl+Shift+Esc` bursts while reconciling stale keys
//!   against Windows after `MOD_FRESH_MS`.
//! - A Raw-Input watchdog detects silent `LowLevelHooksTimeout` unhooking and
//!   re-arms the hook automatically (with cooldown).
//! - Dropping the last `KeyHook` posts `WM_QUIT`, calls `UnhookWindowsHookEx`,
//!   and joins the hub thread cleanly.

use std::cell::{Cell, RefCell};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Instant;

use windows::core::{HSTRING, w};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateEventW, CreateWaitableTimerExW, CreateWaitableTimerW, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId,
    INFINITE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_ACCESS_RIGHTS, SetEvent, SetThreadPriority, SetWaitableTimer, THREAD_PRIORITY_TIME_CRITICAL,
    TIMER_ALL_ACCESS, WaitForMultipleObjects,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL, VK_ESCAPE,
    VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEKEYBOARD, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow, GetMessageTime, GetMessageW, GetWindowThreadProcessId, HC_ACTION,
    HWND_MESSAGE, IsWindow, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_UP, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PM_REMOVE, PeekMessageW, PostMessageW,
    PostQuitMessage, PostThreadMessageW, QS_ALLINPUT, RI_KEY_BREAK, RegisterClassW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_INPUT, WM_QUIT, WNDCLASSW,
};

pub const PRIO_SYSTEM: u8 = 10;
pub const PRIO_MEDIA: u8 = 20;
pub const PRIO_SWITCHER: u8 = 30;
pub const PRIO_PREVIEW: u8 = 40;
pub const PRIO_SHELL: u8 = 50;

const WM_HUB_SYNC: u32 = WM_APP + 0x10;
const WM_HUB_REARM: u32 = WM_APP + 0x11;
const WM_HUB_CHECK_REARM: u32 = WM_APP + 0x12;
const WM_HUB_RAW_EVENT: u32 = WM_APP + 0x13;
const RAW_HELPER_SWITCH: &str = "--raw-keyboard";
const MAX_SLOTS: usize = 16;

/// Event-stream modifier transitions younger than this (ms) take precedence
/// over `GetAsyncKeyState`, avoiding hook-timing races during rapid bursts.
const MOD_FRESH_MS: u32 = 400;
/// Unassigned virtual key injected by off-hook workers to mask bare-Alt /
/// bare-Win menu activations without affecting real key state.
pub const VK_NOTHING: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
/// Marker attached to Deskmate's own hotkey/command `SendInput` events so
/// `WH_KEYBOARD_LL` handlers can distinguish them from external injectors.
pub const OWN_INPUT: usize = 0x5050_4552;
/// Marker attached to Deskmate's own mask/dismiss `SendInput` events so
/// `numkeys` passes them without decrementing FIFO `queued_injects` or bumping
/// `EXTERNAL_SEQ`.
pub const OWN_MASK_INPUT: usize = 0x5050_4553;

/// True when `dwExtraInfo` identifies a synthetic key injected by Deskmate itself.
pub fn is_own_injected(extra: usize) -> bool {
    extra == OWN_INPUT || extra == OWN_MASK_INPUT
}

/// Parsed keyboard raw-input event shared by the `WH_KEYBOARD_LL` watchdog
/// and Caps Lock indicator forwarding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawKeyboardEvent {
    pub vkey: u16,
    pub up: bool,
    pub caps_lock_on: Option<bool>,
}

/// Reads one `RIM_TYPEKEYBOARD` record from a `WM_INPUT` `lParam`.
pub fn read_raw_keyboard(lparam: LPARAM) -> Option<RawKeyboardEvent> {
    unsafe {
        let mut raw = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let got = GetRawInputData(HRAWINPUT(lparam.0 as *mut _), RID_INPUT, Some(&mut raw as *mut _ as *mut _), &mut size, size_of::<RAWINPUTHEADER>() as u32);
        if got == u32::MAX || raw.header.dwType != RIM_TYPEKEYBOARD.0 {
            return None;
        }
        let kb = raw.data.keyboard;
        let up = (kb.Flags as u32 & RI_KEY_BREAK) != 0;
        let caps_lock_on = (kb.VKey == VK_CAPITAL.0 && up).then(|| GetKeyState(VK_CAPITAL.0 as i32) & 1 == 1);
        Some(RawKeyboardEvent { vkey: kb.VKey, up, caps_lock_on })
    }
}

/// Sends a `[VK_NOTHING DOWN, VK_NOTHING UP]` pair tagged with `extra`.
/// Must NEVER be called directly from inside `WH_KEYBOARD_LL`; invoke only from
/// an off-hook worker thread or UI thread.
pub fn send_mask_keys(extra: usize) {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_NOTHING, wScan: 0, dwFlags: KEYBD_EVENT_FLAGS(0), dwExtraInfo: extra, ..Default::default() } },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_NOTHING, wScan: 0, dwFlags: KEYEVENTF_KEYUP, dwExtraInfo: extra, ..Default::default() } },
        },
    ];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}
/// Raw-Input watchdog: silence window, critical gap thresholds, hub check wait, cooldown.
const RAW_SILENT_MS: u64 = 350;
const RAW_CONFIRM_MS: u64 = 12;
const CRITICAL_SILENT_MS: u64 = 12;
const CHECK_REARM_WAIT_MS: u32 = 2;
const CHECK_REARM_WAIT_US: u64 = 1_500;
const RAW_MISS_THRESHOLD: u32 = 2;
const REARM_COOLDOWN_MS: u64 = 5_000;

fn now_us() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_micros().max(1) as u64
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    /// Let subsequent Deskmate handlers and Windows process the event.
    Pass,
    /// Suppress the event completely (`LRESULT(1)`).
    Swallow,
    /// Return a specific `LRESULT` obtained from `CallNextHookEx`.
    Forward(LRESULT),
}

/// Authoritative modifier snapshot computed on the hook thread from the
/// event stream (reconciled against `GetAsyncKeyState` only for stale keys).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModState {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub win: bool,
    pub last_shift_up: Option<u32>,
}

impl ModState {
    pub fn any(self) -> bool {
        self.ctrl || self.shift || self.alt || self.win
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KeyEdge {
    down: bool,
    at: Option<u32>,
}

fn is_edge_fresh(now: u32, at: u32, window_ms: u32) -> bool {
    now.wrapping_sub(at) <= window_ms || at.wrapping_sub(now) <= 50
}

impl KeyEdge {
    fn set(&mut self, down: bool, time: u32) {
        self.down = down;
        self.at = Some(time);
    }

    fn resolve(&mut self, now: u32, vk: u16, async_down: &mut impl FnMut(u16) -> bool) -> bool {
        if let Some(at) = self.at
            && is_edge_fresh(now, at, MOD_FRESH_MS)
        {
            return self.down;
        }
        let live = async_down(vk);
        self.down = live;
        self.at = live.then_some(now);
        live
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ModTracker {
    lctrl: KeyEdge,
    rctrl: KeyEdge,
    lshift: KeyEdge,
    rshift: KeyEdge,
    lalt: KeyEdge,
    ralt: KeyEdge,
    lwin: KeyEdge,
    rwin: KeyEdge,
    last_shift_up: Option<u32>,
}

impl ModTracker {
    fn observe(&mut self, vk: u32, up: bool, time: u32) {
        match vk as u16 {
            x if x == VK_LCONTROL.0 || x == VK_CONTROL.0 => self.lctrl.set(!up, time),
            x if x == VK_RCONTROL.0 => self.rctrl.set(!up, time),
            x if x == VK_LSHIFT.0 || x == VK_SHIFT.0 => {
                self.lshift.set(!up, time);
                if up {
                    self.last_shift_up = Some(time);
                }
            }
            x if x == VK_RSHIFT.0 => {
                self.rshift.set(!up, time);
                if up {
                    self.last_shift_up = Some(time);
                }
            }
            x if x == VK_LMENU.0 || x == VK_MENU.0 => self.lalt.set(!up, time),
            x if x == VK_RMENU.0 => self.ralt.set(!up, time),
            x if x == VK_LWIN.0 => self.lwin.set(!up, time),
            x if x == VK_RWIN.0 => self.rwin.set(!up, time),
            _ => {}
        }
    }

    fn resolve(&mut self, now: u32, virtual_win: bool, mut async_down: impl FnMut(u16) -> bool) -> ModState {
        let ctrl = self.lctrl.resolve(now, VK_LCONTROL.0, &mut async_down) || self.rctrl.resolve(now, VK_RCONTROL.0, &mut async_down);
        let shift = self.lshift.resolve(now, VK_LSHIFT.0, &mut async_down) || self.rshift.resolve(now, VK_RSHIFT.0, &mut async_down);
        let alt = self.lalt.resolve(now, VK_LMENU.0, &mut async_down) || self.ralt.resolve(now, VK_RMENU.0, &mut async_down);
        let win = self.lwin.resolve(now, VK_LWIN.0, &mut async_down) || self.rwin.resolve(now, VK_RWIN.0, &mut async_down) || virtual_win;
        ModState { ctrl, shift, alt, win, last_shift_up: self.last_shift_up }
    }
}

pub type Handler = unsafe fn(i32, WPARAM, LPARAM, &KBDLLHOOKSTRUCT) -> Decision;

#[derive(Clone, Copy)]
struct Slot {
    id: u64,
    priority: u8,
    handler: Handler,
}

enum Cmd {
    Add { id: u64, priority: u8, handler: Handler, ack: Sender<()> },
    Remove { id: u64, ack: Sender<()> },
}

struct Hub {
    thread_id: u32,
    tx: Sender<Cmd>,
    refs: usize,
    handle: Option<JoinHandle<()>>,
}

static HUB: OnceLock<Mutex<Option<Hub>>> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_RAW_GEN: AtomicU64 = AtomicU64::new(1);
static HUB_TID: AtomicU32 = AtomicU32::new(0);
static VIRTUAL_WIN_DOWN: AtomicBool = AtomicBool::new(false);
static HUB_ACTIVE: AtomicBool = AtomicBool::new(false);
static HUB_RAW_OWNED: AtomicBool = AtomicBool::new(false);
static CAPS_HWND: AtomicUsize = AtomicUsize::new(0);
static CAPS_MSG: AtomicU32 = AtomicU32::new(0);
static HUB_EVENT_SEQ: AtomicU64 = AtomicU64::new(1);
static LAST_HOOK_KTIME: AtomicU32 = AtomicU32::new(0);
static LAST_HOOK_EVENT_MS: AtomicU64 = AtomicU64::new(0);
static LAST_REARM_MS: AtomicU64 = AtomicU64::new(0);
static LAST_PROACTIVE_REARM_MS: AtomicU64 = AtomicU64::new(0);
static SUSPECT_RAW_MS: AtomicU64 = AtomicU64::new(0);
static SUSPECT_SEQ: AtomicU64 = AtomicU64::new(0);
static SUSPECT_US: AtomicU64 = AtomicU64::new(0);
static RAW_MISS_STREAK: AtomicU32 = AtomicU32::new(0);
static REARM_GEN: AtomicU64 = AtomicU64::new(0);
static HELPER_TARGET_HWND: AtomicUsize = AtomicUsize::new(0);

/// Tracks whether the shell keyboard handler is currently holding a physical
/// Windows key down virtually (swallowed from Windows while waiting for a combo).
pub fn set_virtual_win_down(down: bool) {
    VIRTUAL_WIN_DOWN.store(down, Ordering::Release);
}

/// True when the shell keyboard handler is holding a physical Windows key down
/// that Windows itself has not seen yet.
pub fn virtual_win_down() -> bool {
    VIRTUAL_WIN_DOWN.load(Ordering::Acquire)
}

/// Incremented each time `WH_KEYBOARD_LL` is re-installed on the hub thread so
/// stateful consumers can clear stale held-key state.
pub fn rearm_gen() -> u64 {
    REARM_GEN.load(Ordering::Acquire)
}

/// Current modifier snapshot for handlers running on the hub thread.
pub fn modifiers(now: u32) -> ModState {
    let vwin = virtual_win_down();
    MOD_TRACKER.with(|cell| {
        let mut t = cell.get();
        let state = t.resolve(now, vwin, |vk| unsafe { GetAsyncKeyState(i32::from(vk)) < 0 });
        cell.set(t);
        state
    })
}

/// True when at least one consumer currently holds a registration on the
/// process-wide `WH_KEYBOARD_LL` hub (used to keep the raw-input watchdog active).
pub fn is_active() -> bool {
    HUB_ACTIVE.load(Ordering::Acquire)
}

/// True while `keyhook-hub` owns the process-wide `RIDEV_INPUTSINK` raw
/// keyboard registration on its dedicated `HWND_MESSAGE` sink.
pub fn owns_raw_input() -> bool {
    HUB_RAW_OWNED.load(Ordering::Acquire)
}

/// Configures the UI window and `WM_APP_*` notification message that receive
/// Caps Lock state updates from `keyhook-hub`'s raw-input sink via non-blocking
/// `PostMessageW`.
pub fn set_caps_lock_target(target: Option<(HWND, u32)>) {
    match target {
        Some((hwnd, msg)) => {
            CAPS_MSG.store(msg, Ordering::Release);
            CAPS_HWND.store(hwnd.0 as usize, Ordering::Release);
        }
        None => {
            CAPS_HWND.store(0, Ordering::Release);
            CAPS_MSG.store(0, Ordering::Release);
        }
    }
}

fn is_external_claim_vk(vk: u16) -> bool {
    vk == VK_LWIN.0 || vk == VK_RWIN.0
}

fn is_critical_hook_vk(vk: u16) -> bool {
    vk == VK_ESCAPE.0 || vk == VK_MENU.0 || vk == VK_LMENU.0 || vk == VK_RMENU.0 || vk == VK_TAB.0
}

/// Pure decision for the Raw-Input silent-unhook watchdog.
///
/// Never rearms on the very first raw key-down edge alone: `WM_INPUT` on the
/// foreground UI thread and `WH_KEYBOARD_LL` on `keyhook-hub` run concurrently,
/// so an initial critical key-down (`Alt`/`Tab`/`Esc`) only arms confirmation
/// and rearms on its release (`>= RAW_CONFIRM_MS` later), via the bounded UI
/// confirmation timer while held, or on a subsequent silent key.
fn should_rearm_after_raw_miss(
    hub_active: bool,
    fg_elevated: bool,
    critical_key: bool,
    up: bool,
    now_ms: u64,
    last_hook_ms: u64,
    last_rearm_ms: u64,
    streak: u32,
    suspect_ms: u64,
) -> (bool, u32, u64) {
    if !hub_active || fg_elevated || now_ms.saturating_sub(last_hook_ms) <= RAW_SILENT_MS {
        return (false, 0, 0);
    }
    let cooled = last_rearm_ms == 0 || now_ms.saturating_sub(last_rearm_ms) >= REARM_COOLDOWN_MS;
    if up {
        if critical_key
            && suspect_ms != 0
            && last_hook_ms < suspect_ms
            && now_ms.saturating_sub(suspect_ms) >= RAW_CONFIRM_MS
            && cooled
        {
            return (true, 0, 0);
        }
        return (false, streak, suspect_ms);
    }
    let next_streak = streak.saturating_add(1);
    let confirmed_repeat =
        critical_key && suspect_ms != 0 && last_hook_ms < suspect_ms && now_ms.saturating_sub(suspect_ms) >= RAW_CONFIRM_MS;
    let next_suspect = if critical_key && suspect_ms == 0 { now_ms.max(1) } else { suspect_ms };
    if (confirmed_repeat || next_streak >= RAW_MISS_THRESHOLD) && cooled {
        (true, 0, 0)
    } else {
        (false, next_streak, next_suspect)
    }
}

fn is_critical_silent(msg_time: u32, last_hook_ktime: u32, now_ms: u64, last_hook_ms: u64) -> bool {
    if now_ms.saturating_sub(last_hook_ms) > RAW_SILENT_MS {
        return true;
    }
    if last_hook_ktime == 0 {
        return now_ms.saturating_sub(last_hook_ms) > CRITICAL_SILENT_MS;
    }
    let gap = msg_time.wrapping_sub(last_hook_ktime) as i32;
    gap > CRITICAL_SILENT_MS as i32
}

fn should_check_critical_raw(
    hub_active: bool,
    fg_elevated: bool,
    critical_key: bool,
    up: bool,
    msg_time: u32,
    last_hook_ktime: u32,
    now_ms: u64,
    last_hook_ms: u64,
    last_rearm_ms: u64,
) -> bool {
    if !hub_active || fg_elevated || !critical_key || up {
        return false;
    }
    let cooled = last_rearm_ms == 0 || now_ms.saturating_sub(last_rearm_ms) >= REARM_COOLDOWN_MS;
    cooled && is_critical_silent(msg_time, last_hook_ktime, now_ms, last_hook_ms)
}

fn should_rearm_after_hub_check(
    hub_active: bool,
    fg_elevated: bool,
    suspect_seq: u64,
    current_seq: u64,
    now_ms: u64,
    last_rearm_ms: u64,
) -> bool {
    if !hub_active || fg_elevated || suspect_seq == 0 || current_seq != suspect_seq {
        return false;
    }
    last_rearm_ms == 0 || now_ms.saturating_sub(last_rearm_ms) >= REARM_COOLDOWN_MS
}

fn foreground_is_elevated() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    super::process::is_pid_elevated(pid)
}

/// Called from `WM_INPUT` on raw keyboard edges with `now_ms` and the raw
/// message enqueue tick (`msg_time = GetMessageTime()`).
///
/// For critical keys (`Alt`, `Tab`, `Esc`), detects silence past `CRITICAL_SILENT_MS`
/// (12 ms via hardware `k.time` vs `msg_time`, immune to UI paint stalls) and
/// posts `WM_HUB_CHECK_REARM` directly to `keyhook-hub` (`TIME_CRITICAL`), which
/// confirms hook absence in ~2 ms and re-installs `WH_KEYBOARD_LL` while held
/// `Alt` is still down—before `Tab DOWN` arrives. Ignores elevated windows (UIPI)
/// and bare Windows keys (`VK_LWIN`/`VK_RWIN`).
pub fn note_raw_keyboard(now_ms: u64, msg_time: u32, vk: u16, up: bool) {
    // External launchers and key remappers (e.g. Raycast, PowerToys, AHK)
    // commonly install their own WH_KEYBOARD_LL hook ahead of ours and
    // legitimately consume bare Windows keys. Treating missed Win edges as a
    // dropped hook would fight those hooks for priority.
    if is_external_claim_vk(vk) {
        return;
    }
    let active = HUB_ACTIVE.load(Ordering::Acquire);
    if !active {
        RAW_MISS_STREAK.store(0, Ordering::Relaxed);
        SUSPECT_RAW_MS.store(0, Ordering::Relaxed);
        return;
    }
    let last_hook = LAST_HOOK_EVENT_MS.load(Ordering::Relaxed);
    let last_ktime = LAST_HOOK_KTIME.load(Ordering::Acquire);
    let critical = is_critical_hook_vk(vk);
    let check_critical = critical && !up && is_critical_silent(msg_time, last_ktime, now_ms, last_hook);
    let silent = now_ms.saturating_sub(last_hook) > RAW_SILENT_MS;
    if !silent && !check_critical {
        RAW_MISS_STREAK.store(0, Ordering::Relaxed);
        SUSPECT_RAW_MS.store(0, Ordering::Relaxed);
        return;
    }
    let fg_elevated = foreground_is_elevated();
    let last_rearm = LAST_REARM_MS.load(Ordering::Relaxed);
    if check_critical {
        let seq_before = HUB_EVENT_SEQ.load(Ordering::Acquire);
        if should_check_critical_raw(active, fg_elevated, critical, up, msg_time, last_ktime, now_ms, last_hook, last_rearm) {
            let tid = HUB_TID.load(Ordering::Acquire);
            if tid != 0 {
                let _ = SUSPECT_SEQ.compare_exchange(0, seq_before, Ordering::AcqRel, Ordering::Acquire);
                let _ = SUSPECT_US.compare_exchange(0, now_us(), Ordering::AcqRel, Ordering::Acquire);
                SUSPECT_RAW_MS.store(now_ms.max(1), Ordering::Relaxed);
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_HUB_CHECK_REARM, WPARAM(0), LPARAM(0));
                }
            }
        }
        if !silent {
            return;
        }
    }
    let streak = RAW_MISS_STREAK.load(Ordering::Relaxed);
    let suspect = SUSPECT_RAW_MS.load(Ordering::Relaxed);
    let (do_rearm, next_streak, next_suspect) =
        should_rearm_after_raw_miss(active, fg_elevated, critical, up, now_ms, last_hook, last_rearm, streak, suspect);
    RAW_MISS_STREAK.store(next_streak, Ordering::Relaxed);
    SUSPECT_RAW_MS.store(next_suspect, Ordering::Relaxed);
    if do_rearm {
        LAST_REARM_MS.store(now_ms, Ordering::Relaxed);
        crate::log::debug(&format!("keyhook: raw streak rearm vk={vk:#x}"));
        rearm();
    }
}

fn should_rearm_if_cooled(hub_active: bool, fg_elevated: bool, now_ms: u64, last_rearm_ms: u64) -> bool {
    if !hub_active || fg_elevated {
        return false;
    }
    last_rearm_ms == 0 || now_ms.saturating_sub(last_rearm_ms) >= REARM_COOLDOWN_MS
}

/// Re-installs the shared `WH_KEYBOARD_LL` hook at the front of Windows' chain
/// (e.g., after resume from sleep/hibernate or silent hook drop) without
/// dropping registered slots.
pub fn rearm() {
    let guard = hub_cell().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hub) = guard.as_ref() {
        unsafe {
            let _ = PostThreadMessageW(hub.thread_id, WM_HUB_REARM, WPARAM(0), LPARAM(0));
        }
    }
}

/// Re-installs the shared `WH_KEYBOARD_LL` hook if active, non-elevated
/// foreground, and outside `REARM_COOLDOWN_MS` (5 s) to avoid thrashing.
pub fn rearm_if_cooled() {
    let now_ms = unsafe { GetTickCount64() };
    let last_rearm = LAST_PROACTIVE_REARM_MS.load(Ordering::Relaxed).max(LAST_REARM_MS.load(Ordering::Relaxed));
    if should_rearm_if_cooled(HUB_ACTIVE.load(Ordering::Acquire), foreground_is_elevated(), now_ms, last_rearm) {
        rearm();
    }
}

thread_local! {
    static SLOTS: RefCell<Vec<Slot>> = const { RefCell::new(Vec::new()) };
    static CMD_RX: RefCell<Option<Receiver<Cmd>>> = const { RefCell::new(None) };
    static MOD_TRACKER: Cell<ModTracker> = const { Cell::new(ModTracker {
        lctrl: KeyEdge { down: false, at: None },
        rctrl: KeyEdge { down: false, at: None },
        lshift: KeyEdge { down: false, at: None },
        rshift: KeyEdge { down: false, at: None },
        lalt: KeyEdge { down: false, at: None },
        ralt: KeyEdge { down: false, at: None },
        lwin: KeyEdge { down: false, at: None },
        rwin: KeyEdge { down: false, at: None },
        last_shift_up: None,
    }) };
}

fn hub_cell() -> &'static Mutex<Option<Hub>> {
    HUB.get_or_init(|| Mutex::new(None))
}

fn ensure_hub<'a>(slot: &'a mut Option<Hub>) -> Result<&'a mut Hub, String> {
    if slot.is_none() {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("keyhook-hub".into())
            .spawn(move || run_hub(cmd_rx, ready_tx))
            .map_err(|e| format!("keyhook-hub: {e}"))?;
        match ready_rx.recv() {
            Ok(Ok(thread_id)) => {
                *slot = Some(Hub { thread_id, tx: cmd_tx, refs: 0, handle: Some(handle) });
            }
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(e);
            }
            Err(_) => {
                let _ = handle.join();
                return Err("keyhook-hub ended early".into());
            }
        }
    }
    Ok(slot.as_mut().unwrap())
}

fn reset_hub_state_after_rearm() {
    VIRTUAL_WIN_DOWN.store(false, Ordering::Release);
    MOD_TRACKER.with(|c| c.set(ModTracker::default()));
    RAW_MISS_STREAK.store(0, Ordering::Relaxed);
    SUSPECT_RAW_MS.store(0, Ordering::Relaxed);
    SUSPECT_SEQ.store(0, Ordering::Release);
    SUSPECT_US.store(0, Ordering::Release);
    let tick = unsafe { GetTickCount64() };
    LAST_HOOK_EVENT_MS.store(tick, Ordering::Release);
    LAST_HOOK_KTIME.store(tick as u32, Ordering::Release);
    HUB_EVENT_SEQ.fetch_add(1, Ordering::Release);
    REARM_GEN.fetch_add(1, Ordering::Release);
}

fn create_check_timer() -> Option<HANDLE> {
    unsafe {
        if let Ok(h) = CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) {
            return Some(h);
        }
        CreateWaitableTimerW(None, false, None).ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RawHelperArgs {
    parent_pid: u32,
    generation: u64,
    target_hwnd: isize,
}

fn parse_raw_helper_args(args: &[String]) -> Option<RawHelperArgs> {
    let [_, flag, pid, generation, hwnd] = args else { return None };
    if flag != RAW_HELPER_SWITCH {
        return None;
    }
    let parent_pid = pid.parse::<u32>().ok()?;
    let generation = generation.parse::<u64>().ok()?;
    let target_hwnd = hwnd.parse::<isize>().ok()?;
    (parent_pid != 0 && generation != 0 && target_hwnd != 0).then_some(RawHelperArgs { parent_pid, generation, target_hwnd })
}

fn raw_helper_stop_event_name(pid: u32, generation: u64) -> HSTRING {
    HSTRING::from(format!(r"Local\Deskmate.RawKeyboard.{pid}.{generation}"))
}

fn pack_raw_event(vkey: u16, up: bool, caps_lock_on: Option<bool>) -> usize {
    let caps = match caps_lock_on {
        None => 0usize,
        Some(false) => 1usize,
        Some(true) => 2usize,
    };
    usize::from(vkey) | (usize::from(up) << 16) | (caps << 17)
}

fn unpack_raw_event(wp: usize) -> RawKeyboardEvent {
    let vkey = (wp & 0xFFFF) as u16;
    let up = ((wp >> 16) & 1) != 0;
    let caps_lock_on = match (wp >> 17) & 3 {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    };
    RawKeyboardEvent { vkey, up, caps_lock_on }
}

unsafe extern "system" fn raw_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_HUB_RAW_EVENT {
        let ev = unpack_raw_event(wparam.0);
        let now_ms = unsafe { GetTickCount64() };
        let msg_time = lparam.0 as u32;
        note_raw_keyboard(now_ms, msg_time, ev.vkey, ev.up);
        if let Some(on) = ev.caps_lock_on {
            let target = CAPS_HWND.load(Ordering::Acquire);
            let cap_msg = CAPS_MSG.load(Ordering::Acquire);
            if target != 0 && cap_msg != 0 {
                unsafe {
                    let _ = PostMessageW(Some(HWND(target as *mut _)), cap_msg, WPARAM(usize::from(on)), LPARAM(0));
                }
            }
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Hosts the parent-side `HWND_MESSAGE` receiver and owns the out-of-process
/// `--raw-keyboard` helper lifetime.
///
/// Keeping `RegisterRawInputDevices(0x01, 0x06)` out-of-process is mandatory:
/// on Windows, registering keyboard Raw Input in the same process that holds
/// the leading `WH_KEYBOARD_LL` causes `win32k` to skip `WH_KEYBOARD_LL` while
/// an own-process window (`DeskmateDesktop`, `DeskmateTaskManager`) is foreground.
struct RawSink {
    hwnd: HWND,
    stop_event: Option<OwnedHandle>,
    _child: Option<Child>,
}

impl RawSink {
    fn create() -> Option<Self> {
        let hinst = unsafe { GetModuleHandleW(None) }.ok()?;
        let cls = w!("DeskmateKeyhookRaw");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(raw_wndproc),
            hInstance: hinst.into(),
            lpszClassName: cls,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                cls,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinst.into()),
                None,
            )
        }
        .ok()?;
        if cfg!(test) {
            return Some(Self { hwnd, stop_event: None, _child: None });
        }
        let pid = unsafe { GetCurrentProcessId() };
        let generation = NEXT_RAW_GEN.fetch_add(1, Ordering::Relaxed);
        let stop = unsafe { CreateEventW(None, true, false, &raw_helper_stop_event_name(pid, generation)) }.ok().map(OwnedHandle);
        let child = stop.as_ref().and_then(|_| {
            let exe = std::env::current_exe().ok()?;
            std::process::Command::new(exe)
                .arg(RAW_HELPER_SWITCH)
                .arg(pid.to_string())
                .arg(generation.to_string())
                .arg((hwnd.0 as isize).to_string())
                .spawn()
                .inspect_err(|e| crate::log::debug(&format!("keyhook: raw helper spawn failed: {e}")))
                .ok()
        });
        HUB_RAW_OWNED.store(child.is_some(), Ordering::Release);
        Some(Self { hwnd, stop_event: stop, _child: child })
    }
}

impl Drop for RawSink {
    fn drop(&mut self) {
        HUB_RAW_OWNED.store(false, Ordering::Release);
        if let Some(ev) = &self.stop_event {
            let _ = unsafe { SetEvent(ev.0) };
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        if let Some(mut child) = self._child.take() {
            // Bounded wait prevents overlapping helpers across rapid restarts without stalling shutdown.
            let deadline = Instant::now() + std::time::Duration::from_millis(250);
            while Instant::now() < deadline {
                if !matches!(child.try_wait(), Ok(None)) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

unsafe extern "system" fn helper_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_INPUT {
        if let Some(ev) = read_raw_keyboard(lparam) {
            let msg_time = unsafe { GetMessageTime() } as u32;
            let target = HWND(HELPER_TARGET_HWND.load(Ordering::Acquire) as *mut _);
            if target.is_invalid()
                || !unsafe { IsWindow(Some(target)) }.as_bool()
                || unsafe { PostMessageW(Some(target), WM_HUB_RAW_EVENT, WPARAM(pack_raw_event(ev.vkey, ev.up, ev.caps_lock_on)), LPARAM(msg_time as isize)) }.is_err()
            {
                unsafe {
                    PostQuitMessage(0);
                }
            }
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct HelperRawGuard(HWND);
impl Drop for HelperRawGuard {
    fn drop(&mut self) {
        HELPER_TARGET_HWND.store(0, Ordering::Release);
        let dev = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x06, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() };
        unsafe {
            let _ = RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32);
            let _ = DestroyWindow(self.0);
        }
    }
}

/// Out-of-process entrypoint for `--raw-keyboard <pid> <gen> <hwnd>`.
/// Returns `true` when `args` matched and the helper finished (never start app UI).
pub fn dispatch_raw_helper(args: &[String]) -> bool {
    if args.get(1).map(String::as_str) != Some(RAW_HELPER_SWITCH) {
        return false;
    }
    if let Some(req) = parse_raw_helper_args(args) {
        run_raw_helper(req);
    }
    true
}

fn run_raw_helper(req: RawHelperArgs) {
    unsafe {
        let Ok(parent) = OpenProcess(PROCESS_SYNCHRONIZE, false, req.parent_pid).map(OwnedHandle) else {
            return;
        };
        let Ok(stop) = OpenEventW(SYNCHRONIZATION_ACCESS_RIGHTS(PROCESS_SYNCHRONIZE.0), false, &raw_helper_stop_event_name(req.parent_pid, req.generation)).map(OwnedHandle)
        else {
            return;
        };
        let target = HWND(req.target_hwnd as *mut _);
        let mut target_pid = 0u32;
        if !IsWindow(Some(target)).as_bool() {
            return;
        }
        GetWindowThreadProcessId(target, Some(&mut target_pid));
        if target_pid != req.parent_pid {
            return;
        }
        let Ok(hinst) = GetModuleHandleW(None) else {
            return;
        };
        let cls = w!("DeskmateRawKeyboardHelper");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(helper_wndproc),
            hInstance: hinst.into(),
            lpszClassName: cls,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            cls,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        ) else {
            return;
        };
        HELPER_TARGET_HWND.store(req.target_hwnd as usize, Ordering::Release);
        let dev = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x06, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
        if let Err(e) = RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32) {
            crate::log::debug(&format!("keyhook raw helper: RegisterRawInputDevices failed: {e}"));
            let _ = DestroyWindow(hwnd);
            HELPER_TARGET_HWND.store(0, Ordering::Release);
            return;
        }
        let _guard = HelperRawGuard(hwnd);
        let handles = [parent.0, stop.0];
        let mut msg = MSG::default();
        'pump: loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'pump;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if WaitForMultipleObjects(&handles, false, 0) != WAIT_TIMEOUT {
                break 'pump;
            }
            let wait = MsgWaitForMultipleObjectsEx(Some(&handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            if wait == WAIT_OBJECT_0 || wait.0 == WAIT_OBJECT_0.0 + 1 || wait == WAIT_FAILED {
                break 'pump;
            }
        }
    }
}

fn run_hub(cmd_rx: Receiver<Cmd>, ready: Sender<Result<u32, String>>) {
    let mut msg = MSG::default();
    let tid = unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    };
    let hook = unsafe { GetModuleHandleW(None).and_then(|m| SetWindowsHookExW(WH_KEYBOARD_LL, Some(hub_proc), Some(m.into()), 0)) };
    let mut hook = match hook {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(format!("keyhook-hub: {e}")));
            return;
        }
    };
    let check_timer = create_check_timer();
    let _raw_sink = RawSink::create();
    HUB_TID.store(tid, Ordering::Release);
    HUB_ACTIVE.store(true, Ordering::Release);
    let tick = unsafe { GetTickCount64() };
    LAST_HOOK_EVENT_MS.store(tick, Ordering::Release);
    LAST_HOOK_KTIME.store(tick as u32, Ordering::Release);
    RAW_MISS_STREAK.store(0, Ordering::Relaxed);
    SUSPECT_RAW_MS.store(0, Ordering::Relaxed);
    SUSPECT_SEQ.store(0, Ordering::Release);
    SUSPECT_US.store(0, Ordering::Release);
    MOD_TRACKER.with(|c| c.set(ModTracker::default()));
    CMD_RX.with(|c| *c.borrow_mut() = Some(cmd_rx));
    let _ = ready.send(Ok(tid));
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        match msg.message {
            WM_HUB_SYNC => drain_cmds(),
            WM_HUB_REARM => {
                let renewed = unsafe { GetModuleHandleW(None).and_then(|m| SetWindowsHookExW(WH_KEYBOARD_LL, Some(hub_proc), Some(m.into()), 0)) };
                if let Ok(new_hook) = renewed {
                    unsafe {
                        let _ = UnhookWindowsHookEx(hook);
                    }
                    hook = new_hook;
                    LAST_PROACTIVE_REARM_MS.store(unsafe { GetTickCount64() }, Ordering::Release);
                    reset_hub_state_after_rearm();
                    crate::log::debug(&format!("keyhook: rearm gen={}", REARM_GEN.load(Ordering::Relaxed)));
                }
            }
            WM_HUB_CHECK_REARM => {
                let suspect_seq = SUSPECT_SEQ.load(Ordering::Acquire);
                let suspect_us = SUSPECT_US.load(Ordering::Acquire);
                let mut peek = MSG::default();
                unsafe {
                    let _ = PeekMessageW(&mut peek, None, 0, 0, PM_NOREMOVE);
                }
                if suspect_seq != 0 && HUB_EVENT_SEQ.load(Ordering::Acquire) == suspect_seq {
                    let elapsed = now_us().saturating_sub(suspect_us);
                    if elapsed < CHECK_REARM_WAIT_US {
                        let remain_us = CHECK_REARM_WAIT_US - elapsed;
                        let remain_ms = ((remain_us + 999) / 1_000).clamp(1, u64::from(CHECK_REARM_WAIT_MS)) as u32;
                        unsafe {
                            if let Some(timer) = check_timer {
                                let due = -((remain_us.max(200) * 10) as i64);
                                if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                                    let handles = [timer];
                                    let _ = MsgWaitForMultipleObjectsEx(Some(&handles), remain_ms + 4, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                                    let _ = CancelWaitableTimer(timer);
                                } else {
                                    let _ = MsgWaitForMultipleObjectsEx(None, remain_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                                }
                            } else {
                                let _ = MsgWaitForMultipleObjectsEx(None, remain_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                            }
                            let _ = PeekMessageW(&mut peek, None, 0, 0, PM_NOREMOVE);
                        }
                    }
                }
                let current_seq = HUB_EVENT_SEQ.load(Ordering::Acquire);
                let now_ms = unsafe { GetTickCount64() };
                let last_rearm = LAST_REARM_MS.load(Ordering::Relaxed);
                if should_rearm_after_hub_check(HUB_ACTIVE.load(Ordering::Acquire), foreground_is_elevated(), suspect_seq, current_seq, now_ms, last_rearm) {
                    let renewed = unsafe { GetModuleHandleW(None).and_then(|m| SetWindowsHookExW(WH_KEYBOARD_LL, Some(hub_proc), Some(m.into()), 0)) };
                    if let Ok(new_hook) = renewed {
                        unsafe {
                            let _ = UnhookWindowsHookEx(hook);
                        }
                        hook = new_hook;
                        LAST_REARM_MS.store(now_ms, Ordering::Release);
                        reset_hub_state_after_rearm();
                        crate::log::debug(&format!("keyhook: watchdog rearm gen={}", REARM_GEN.load(Ordering::Relaxed)));
                    } else {
                        SUSPECT_SEQ.store(0, Ordering::Release);
                        SUSPECT_US.store(0, Ordering::Release);
                    }
                } else {
                    SUSPECT_SEQ.store(0, Ordering::Release);
                    SUSPECT_US.store(0, Ordering::Release);
                }
            }
            _ => unsafe {
                let _ = DispatchMessageW(&msg);
            },
        }
    }
    drain_cmds();
    drop(_raw_sink);
    if let Some(timer) = check_timer {
        unsafe {
            let _ = CloseHandle(timer);
        }
    }
    unsafe {
        let _ = UnhookWindowsHookEx(hook);
    }
    HUB_ACTIVE.store(false, Ordering::Release);
    HUB_TID.store(0, Ordering::Release);
    VIRTUAL_WIN_DOWN.store(false, Ordering::Release);
    RAW_MISS_STREAK.store(0, Ordering::Relaxed);
    SUSPECT_RAW_MS.store(0, Ordering::Relaxed);
    SUSPECT_SEQ.store(0, Ordering::Release);
    SUSPECT_US.store(0, Ordering::Release);
    LAST_HOOK_KTIME.store(0, Ordering::Release);
    MOD_TRACKER.with(|c| c.set(ModTracker::default()));
    SLOTS.with(|s| s.borrow_mut().clear());
    CMD_RX.with(|c| *c.borrow_mut() = None);
}

fn drain_cmds() {
    let mut pending = Vec::new();
    CMD_RX.with(|cell| {
        if let Some(rx) = cell.borrow().as_ref() {
            while let Ok(cmd) = rx.try_recv() {
                pending.push(cmd);
            }
        }
    });
    for cmd in pending {
        match cmd {
            Cmd::Add { id, priority, handler, ack } => {
                SLOTS.with(|s| {
                    let mut v = s.borrow_mut();
                    v.retain(|x| x.id != id);
                    if v.len() < MAX_SLOTS {
                        v.push(Slot { id, priority, handler });
                        v.sort_by_key(|x| (x.priority, x.id));
                    }
                });
                let _ = ack.send(());
            }
            Cmd::Remove { id, ack } => {
                SLOTS.with(|s| s.borrow_mut().retain(|x| x.id != id));
                let _ = ack.send(());
            }
        }
    }
}

fn dispatch_decisions<T: Copy>(entries: &[T], mut run_one: impl FnMut(T) -> Decision) -> Decision {
    for &entry in entries {
        match run_one(entry) {
            Decision::Pass => {}
            other => return other,
        }
    }
    Decision::Pass
}

unsafe extern "system" fn hub_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if (k.flags.0 & LLKHF_INJECTED.0) == 0 {
            HUB_EVENT_SEQ.fetch_add(1, Ordering::Release);
            LAST_HOOK_KTIME.store(k.time, Ordering::Release);
            LAST_HOOK_EVENT_MS.store(unsafe { GetTickCount64() }, Ordering::Relaxed);
            RAW_MISS_STREAK.store(0, Ordering::Relaxed);
            SUSPECT_RAW_MS.store(0, Ordering::Relaxed);
            SUSPECT_SEQ.store(0, Ordering::Release);
            SUSPECT_US.store(0, Ordering::Release);
            let up = k.flags.0 & LLKHF_UP.0 != 0;
            MOD_TRACKER.with(|cell| {
                let mut t = cell.get();
                t.observe(k.vkCode, up, k.time);
                cell.set(t);
            });
        }
        let mut handlers: [Option<Handler>; MAX_SLOTS] = [None; MAX_SLOTS];
        let mut count = 0usize;
        SLOTS.with(|s| {
            let v = s.borrow();
            for (dst, src) in handlers.iter_mut().zip(v.iter()) {
                *dst = Some(src.handler);
                count += 1;
            }
        });
        match dispatch_decisions(&handlers[..count], |h| match h {
            Some(f) => unsafe { f(code, wp, lp, k) },
            None => Decision::Pass,
        }) {
            Decision::Swallow => return LRESULT(1),
            Decision::Forward(r) => return r,
            Decision::Pass => {}
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

struct Worker {
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    fn start<S: 'static>(
        name: &str,
        setup: impl FnOnce(u32) -> Result<S, String> + Send + 'static,
        mut on_msg: impl FnMut(&mut S, &MSG) + Send + 'static,
        on_exit: impl FnOnce(S) + Send + 'static,
    ) -> Result<Self, String> {
        let label = name.to_string();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name(label.clone())
            .spawn(move || {
                let mut msg = MSG::default();
                let tid = unsafe {
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                    GetCurrentThreadId()
                };
                let mut state = match setup(tid) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                let _ = tx.send(Ok(tid));
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                    on_msg(&mut state, &msg);
                }
                on_exit(state);
            })
            .map_err(|e| format!("{name}: {e}"))?;
        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(Worker { thread_id, handle: Some(handle) }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                let _ = handle.join();
                Err(format!("{name} ended early"))
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Registration handle for a consumer attached to the single shared keyboard hub.
/// Dropping it unregisters the handler (and shuts down the hub if it was the last
/// consumer) before joining any optional worker thread.
pub struct KeyHook {
    id: u64,
    active: bool,
    worker: Option<Worker>,
}

impl KeyHook {
    /// Registers `handler` on the single shared `WH_KEYBOARD_LL` hub thread.
    pub fn register(_name: &str, priority: u8, handler: Handler) -> Result<KeyHook, String> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (ack_tx, ack_rx) = mpsc::channel();
        let mut guard = hub_cell().lock().unwrap_or_else(|e| e.into_inner());
        let hub = ensure_hub(&mut guard)?;
        hub.tx.send(Cmd::Add { id, priority, handler, ack: ack_tx }).map_err(|_| "keyhook-hub closed".to_string())?;
        unsafe {
            let _ = PostThreadMessageW(hub.thread_id, WM_HUB_SYNC, WPARAM(0), LPARAM(0));
        }
        hub.refs += 1;
        drop(guard);
        let _ = ack_rx.recv();
        Ok(KeyHook { id, active: true, worker: None })
    }

    /// Starts a lightweight worker thread (no extra OS hook) and registers
    /// `handler` on the shared hub. On drop, the handler is removed first.
    pub fn register_with_worker<S: 'static>(
        name: &str,
        priority: u8,
        handler: Handler,
        setup: impl FnOnce(u32) -> Result<S, String> + Send + 'static,
        on_msg: impl FnMut(&mut S, &MSG) + Send + 'static,
        on_exit: impl FnOnce(S) + Send + 'static,
    ) -> Result<KeyHook, String> {
        let worker = Worker::start(name, setup, on_msg, on_exit)?;
        match Self::register(name, priority, handler) {
            Ok(mut hook) => {
                hook.worker = Some(worker);
                Ok(hook)
            }
            Err(e) => {
                drop(worker);
                Err(e)
            }
        }
    }
}

impl Drop for KeyHook {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let (ack_tx, ack_rx) = mpsc::channel();
            let join_hub = {
                let mut guard = hub_cell().lock().unwrap_or_else(|e| e.into_inner());
                let mut to_join = None;
                let mut sent = false;
                if let Some(hub) = guard.as_mut() {
                    if hub.tx.send(Cmd::Remove { id: self.id, ack: ack_tx }).is_ok() {
                        sent = true;
                        unsafe {
                            let _ = PostThreadMessageW(hub.thread_id, WM_HUB_SYNC, WPARAM(0), LPARAM(0));
                        }
                    }
                    hub.refs = hub.refs.saturating_sub(1);
                    if hub.refs == 0 {
                        let dead = guard.take().unwrap();
                        unsafe {
                            let _ = PostThreadMessageW(dead.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                        }
                        to_join = dead.handle;
                    }
                }
                (sent, to_join)
            };
            if join_hub.0 {
                let _ = ack_rx.recv();
            }
            if let Some(h) = join_hub.1 {
                let _ = h.join();
            }
        }
        // Drop the worker only after the handler has been detached from the hub.
        drop(self.worker.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_win_flag_round_trips() {
        let prev = virtual_win_down();
        set_virtual_win_down(true);
        assert!(virtual_win_down());
        set_virtual_win_down(false);
        assert!(!virtual_win_down());
        set_virtual_win_down(prev);
    }

    #[test]
    fn mod_tracker_prefers_fresh_events_and_reconciles_stale_keys() {
        let mut t = ModTracker::default();
        t.observe(u32::from(VK_LCONTROL.0), false, 100);
        t.observe(u32::from(VK_LSHIFT.0), false, 110);
        // Fresh DOWN beats lagging async state (all false).
        let s = t.resolve(150, false, |_| false);
        assert!(s.ctrl && s.shift && !s.alt && !s.win && s.any());

        // Fresh UP beats lagging async state on that key and records last_shift_up.
        t.observe(u32::from(VK_LSHIFT.0), true, 180);
        let s2 = t.resolve(200, false, |vk| vk == VK_LSHIFT.0);
        assert!(s2.ctrl && !s2.shift && !s2.alt && !s2.win);
        assert_eq!(s2.last_shift_up, Some(180));

        // Sustained hold past MOD_FRESH_MS reconciles with live async state.
        let s3 = t.resolve(100 + MOD_FRESH_MS + 1, false, |vk| vk == VK_LCONTROL.0);
        assert!(s3.ctrl && !s3.shift);

        // Lost UP past MOD_FRESH_MS auto-heals to released.
        let s4 = t.resolve(100 + MOD_FRESH_MS * 3, false, |_| false);
        assert!(!s4.any());
        // Virtual win always counts as win even when OS has not seen it.
        assert!(t.resolve(100 + MOD_FRESH_MS * 3, true, |_| false).win);

        // Backward tick jitter up to 50 ms keeps a freshly observed edge intact.
        let mut tj = ModTracker::default();
        tj.observe(u32::from(VK_CONTROL.0), false, 1_000);
        tj.observe(u32::from(VK_SHIFT.0), false, 1_000);
        tj.observe(u32::from(VK_MENU.0), false, 1_000);
        let sj = tj.resolve(970, false, |_| false);
        assert!(sj.ctrl && sj.shift && sj.alt);
        tj.observe(u32::from(VK_SHIFT.0), true, 1_020);
        assert_eq!(tj.resolve(1_010, false, |_| true).last_shift_up, Some(1_020));
        assert!(!is_edge_fresh(900, 1_000, MOD_FRESH_MS));
        assert!(is_edge_fresh(960, 1_000, MOD_FRESH_MS));
    }

    #[test]
    fn raw_watchdog_rearms_only_after_silence_threshold_confirmation_and_cooldown() {
        // Inactive hub, elevated foreground, or recent hook activity resets streak and suspect.
        assert_eq!(should_rearm_after_raw_miss(false, false, false, false, 10_000, 1_000, 0, 1, 5_000), (false, 0, 0));
        assert_eq!(should_rearm_after_raw_miss(true, true, true, false, 10_000, 1_000, 0, 1, 5_000), (false, 0, 0));
        assert_eq!(should_rearm_after_raw_miss(true, false, false, false, 1_200, 1_000, 0, 1, 1_100), (false, 0, 0));
        // Consecutive non-critical misses past RAW_SILENT_MS trigger on the 2nd press.
        assert_eq!(should_rearm_after_raw_miss(true, false, false, false, 1_500, 1_000, 0, 0, 0), (false, 1, 0));
        assert_eq!(should_rearm_after_raw_miss(true, false, false, false, 1_600, 1_000, 0, 1, 0), (true, 0, 0));
        // Critical keys (Esc) arm confirmation on down (preventing UI-thread WM_INPUT races),
        // then rearm immediately on release or repeat if hub_proc stayed silent past RAW_CONFIRM_MS.
        // Windows keys are excluded from raw-miss rearming because upstream launchers consume them.
        assert!(is_external_claim_vk(VK_LWIN.0) && is_external_claim_vk(VK_RWIN.0));
        assert!(!is_external_claim_vk(VK_ESCAPE.0) && !is_external_claim_vk(u16::from(b'A')));
        assert!(is_critical_hook_vk(VK_ESCAPE.0));
        assert!(is_critical_hook_vk(VK_MENU.0) && is_critical_hook_vk(VK_LMENU.0) && is_critical_hook_vk(VK_RMENU.0));
        assert!(is_critical_hook_vk(VK_TAB.0));
        assert!(!is_critical_hook_vk(VK_LWIN.0) && !is_critical_hook_vk(VK_RWIN.0));
        assert!(!is_critical_hook_vk(u16::from(b'A')));
        assert_eq!(should_rearm_after_raw_miss(true, false, true, false, 1_500, 1_000, 0, 0, 0), (false, 1, 1_500));
        assert_eq!(should_rearm_after_raw_miss(true, false, true, true, 1_505, 1_000, 0, 1, 1_500), (false, 1, 1_500));
        assert_eq!(should_rearm_after_raw_miss(true, false, true, true, 1_520, 1_000, 0, 1, 1_500), (true, 0, 0));
        // If hub_proc ran at 1_500, key-up sees updated last_hook_ms and never false-rearms.
        assert_eq!(should_rearm_after_raw_miss(true, false, true, true, 1_520, 1_500, 0, 0, 0), (false, 0, 0));
        // Fast hub check triggers off hardware k.time vs GetMessageTime() past CRITICAL_SILENT_MS (12 ms)
        // even right after a prior key (like Win+D -> desktop), while remaining immune to UI paint stalls.
        assert!(!should_check_critical_raw(true, false, true, false, 1_000, 1_000, 1_000, 1_000, 0));
        assert!(!should_check_critical_raw(true, false, true, false, 1_000, 1_000, 1_200, 1_000, 0));
        assert!(!should_check_critical_raw(true, false, true, false, 1_005, 1_000, 1_005, 1_000, 0));
        assert!(should_check_critical_raw(true, false, true, false, 1_020, 1_000, 1_020, 1_000, 0));
        assert!(!should_check_critical_raw(true, true, true, false, 1_020, 1_000, 1_020, 1_000, 0));
        assert!(!should_check_critical_raw(true, false, false, false, 1_020, 1_000, 1_020, 1_000, 0));
        assert!(!should_check_critical_raw(true, false, true, true, 1_020, 1_000, 1_020, 1_000, 0));
        // Inside keyhook-hub WM_HUB_CHECK_REARM: rearms only if sequence did not advance and not elevated/cooled.
        assert!(should_rearm_after_hub_check(true, false, 42, 42, 1_025, 0));
        assert!(!should_rearm_after_hub_check(true, false, 42, 43, 1_025, 0));
        assert!(!should_rearm_after_hub_check(true, true, 42, 42, 1_025, 0));
        assert!(!should_rearm_after_hub_check(false, false, 42, 42, 1_025, 0));
        assert!(!should_rearm_after_hub_check(true, false, 42, 42, 4_000, 1_600));
        assert!(should_rearm_after_hub_check(true, false, 42, 42, 1_600 + REARM_COOLDOWN_MS, 1_600));
        // Cooldown prevents rearm thrashing inside REARM_COOLDOWN_MS.
        assert_eq!(should_rearm_after_raw_miss(true, false, true, true, 4_000, 1_000, 1_600, 1, 1_500), (false, 1, 1_500));
        assert_eq!(should_rearm_after_raw_miss(true, false, true, true, 1_600 + REARM_COOLDOWN_MS, 1_000, 1_600, 1, 1_500), (true, 0, 0));
        // Cooled rearm check + own-injected marker check.
        assert!(!should_rearm_if_cooled(false, false, 10_000, 0));
        assert!(!should_rearm_if_cooled(true, true, 10_000, 0));
        assert!(should_rearm_if_cooled(true, false, 1_000, 0));
        assert!(!should_rearm_if_cooled(true, false, 4_000, 1_000));
        assert!(should_rearm_if_cooled(true, false, 1_000 + REARM_COOLDOWN_MS, 1_000));
        assert!(is_own_injected(OWN_INPUT) && is_own_injected(OWN_MASK_INPUT));
        assert!(!is_own_injected(0) && !is_own_injected(0x1234));

        // Out-of-process raw keyboard packet packing and CLI argument validation.
        for vkey in [0u16, 1, VK_MENU.0, VK_TAB.0, VK_CAPITAL.0, u16::MAX] {
            for up in [false, true] {
                for caps in [None, Some(false), Some(true)] {
                    let ev = unpack_raw_event(pack_raw_event(vkey, up, caps));
                    assert_eq!(ev, RawKeyboardEvent { vkey, up, caps_lock_on: caps });
                }
            }
        }
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_raw_helper_args(&s(&["deskmate.exe", RAW_HELPER_SWITCH, "42", "7", "12345"])),
            Some(RawHelperArgs { parent_pid: 42, generation: 7, target_hwnd: 12345 })
        );
        assert!(parse_raw_helper_args(&s(&["deskmate.exe", RAW_HELPER_SWITCH, "0", "7", "12345"])).is_none());
        assert!(parse_raw_helper_args(&s(&["deskmate.exe", RAW_HELPER_SWITCH, "42", "0", "12345"])).is_none());
        assert!(parse_raw_helper_args(&s(&["deskmate.exe", RAW_HELPER_SWITCH, "42", "7", "0"])).is_none());
        assert!(parse_raw_helper_args(&s(&["deskmate.exe", "--watchdog", "42", "7", "12345"])).is_none());
        assert!(parse_raw_helper_args(&s(&["deskmate.exe", RAW_HELPER_SWITCH, "42", "7"])).is_none());
    }

    #[test]
    fn dispatch_respects_priority_and_short_circuits() {
        let mut seen = Vec::new();
        let res = dispatch_decisions(&[1u8, 2, 3], |n| {
            seen.push(n);
            if n == 2 { Decision::Swallow } else { Decision::Pass }
        });
        assert_eq!(res, Decision::Swallow);
        assert_eq!(seen, vec![1, 2]);

        let mut seen2 = Vec::new();
        let res2 = dispatch_decisions(&[1u8, 2, 3], |n| {
            seen2.push(n);
            if n == 1 { Decision::Forward(LRESULT(42)) } else { Decision::Swallow }
        });
        assert_eq!(res2, Decision::Forward(LRESULT(42)));
        assert_eq!(seen2, vec![1]);

        let mut seen3 = Vec::new();
        let res3 = dispatch_decisions(&[1u8, 2], |n| {
            seen3.push(n);
            Decision::Pass
        });
        assert_eq!(res3, Decision::Pass);
        assert_eq!(seen3, vec![1, 2]);
    }
}
