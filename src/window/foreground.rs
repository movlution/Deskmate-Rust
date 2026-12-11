//! Watches the windows so the island can hide (fullscreen) or go slim
//! (maximized window underneath).
//!
//! Out-of-context WinEvent hooks, delivered on the UI thread:
//! - `EVENT_SYSTEM_FOREGROUND`, system-wide;
//! - windows being minimised or brought back, system-wide: a game left with
//!   Alt+Tab goes a moment after another window has come to the front;
//! - `EVENT_OBJECT_LOCATIONCHANGE`, scoped to the foreground window's
//!   process only (a system-wide one would fire on every mouse move).
//!
//! Each relevant event posts `WM_APP_FOREGROUND`; the app re-evaluates then.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromRect, MonitorFromWindow};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EnumWindows, GA_ROOT, GW_HWNDPREV, GWL_EXSTYLE, GetAncestor,
    GetForegroundWindow, GetPropW, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos, WS_EX_TOPMOST, IsWindowVisible, IsZoomed, OBJID_WINDOW, PostMessageW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};
use windows::core::{BOOL, w};

use crate::events::WM_APP_FOREGROUND;
use crate::layout::RectI;
use crate::monitors::{is_desktop, is_fullscreen};
use crate::taskbar::tasks::counts_as_task;
use crate::taskbar::winwatch::{class_of, facts};

thread_local! {
    static TARGET: Cell<isize> = const { Cell::new(0) };
    static FG_HOOK: Cell<isize> = const { Cell::new(0) };
    static MIN_HOOK: Cell<isize> = const { Cell::new(0) };
    static LOC_HOOK: Cell<isize> = const { Cell::new(0) };
    static LOC_PID: Cell<u32> = const { Cell::new(0) };
}

/// Windows looked at above one of ours; all of them are topmost ones.
const ABOVE_MOST: usize = 64;

/// Whether another app's window is in front of `hwnd` and over `ours`
/// (physical px). Some apps keep their main window always on top (BrowserOS
/// does), and among such windows the one put in front last is on top, so
/// it can cover the island or the dock even after they were raised.
pub fn covered(hwnd: HWND, ours: RectI) -> bool {
    let me = unsafe { GetCurrentProcessId() };
    let mut above = unsafe { GetWindow(hwnd, GW_HWNDPREV) };
    for _ in 0..ABOVE_MOST {
        let Ok(w) = above else { break };
        if w.is_invalid() {
            break;
        }
        if covers(w, ours, me) {
            return true;
        }
        above = unsafe { GetWindow(w, GW_HWNDPREV) };
    }
    false
}

/// Whether `w` is an app's window, not ours, shown over `ours`. Menus,
/// tooltips and the like are no app's window and are left on top.
fn covers(w: HWND, ours: RectI, me: u32) -> bool {
    unsafe {
        if !IsWindowVisible(w).as_bool() || IsIconic(w).as_bool() {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(w, Some(&mut pid));
        let mut r = RECT::default();
        if pid == me || GetWindowRect(w, &mut r).is_err() {
            return false;
        }
        RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom }.overlaps(&ours) && counts_as_task(&facts(w))
    }
}

/// What decides whether a window above the front one is stuck on top.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Above {
    ours: bool,
    /// An app's own window, as the dock would list it.
    task: bool,
    topmost: bool,
    zoomed: bool,
    /// Pinned on top on purpose, with PowerToys' "Always On Top".
    pinned: bool,
    /// Of the same program as the front window.
    same_app: bool,
    overlaps: bool,
}

/// A maximised app window that stays always on top while another app is in
/// front: a fault some Chromium browsers have (BrowserOS does). Nobody keeps
/// a maximised window on top on purpose; small ones (picture in picture,
/// mini players) and pinned ones may be, and are left alone.
fn is_stuck_over(a: &Above) -> bool {
    !a.ours && a.task && a.topmost && a.zoomed && !a.pinned && !a.same_app && a.overlaps
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

fn rect_of(h: HWND) -> Option<RectI> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r) }.ok()?;
    Some(RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
}

fn is_topmost(h: HWND) -> bool {
    unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

/// Puts a window stuck on top just behind the app in front, which also
/// takes its always-on-top flag away, so the app the user went to shows.
/// Nothing changes while the front window is on top itself (it may be the
/// stuck one, in use) or is one of ours. Returns whether one was moved.
pub fn unstick_over_front() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let front = GetAncestor(fg, GA_ROOT);
        let me = GetCurrentProcessId();
        let front_pid = pid_of(front);
        if front.is_invalid() || front_pid == me || is_topmost(front) || !counts_as_task(&facts(front)) {
            return false;
        }
        let Some(front_rect) = rect_of(front) else { return false };
        let mut moved = false;
        let mut above = GetWindow(front, GW_HWNDPREV);
        for _ in 0..ABOVE_MOST {
            let Ok(w) = above else { break };
            if w.is_invalid() {
                break;
            }
            above = GetWindow(w, GW_HWNDPREV);
            if !IsWindowVisible(w).as_bool() || IsIconic(w).as_bool() || !is_topmost(w) {
                continue;
            }
            let pid = pid_of(w);
            let f = facts(w);
            let a = Above {
                ours: pid == me,
                task: counts_as_task(&f) && !f.owned,
                topmost: true,
                zoomed: IsZoomed(w).as_bool(),
                pinned: !GetPropW(w, w!("AlwaysOnTop_Pinned")).is_invalid(),
                same_app: pid == front_pid,
                overlaps: rect_of(w).is_some_and(|r| r.overlaps(&front_rect)),
            };
            if is_stuck_over(&a) {
                // Inserting after a window that is not on top drops the flag.
                match SetWindowPos(w, Some(front), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS) {
                    Ok(()) => moved = true,
                    Err(e) => crate::log::debug(&format!("could not unstick a window on top: {e}")),
                }
            }
        }
        moved
    }
}

/// An app's window on the island's screen.
#[derive(Clone, Debug, PartialEq)]
pub struct AppWindow {
    pub rect: RectI,
    pub class: String,
    pub zoomed: bool,
}

/// (fullscreen, maximized) for a screen showing `windows`, front one first.
/// Only apps count: Start, Windows' key popups, menus and our own windows
/// come and go over a maximised window without uncovering it.
pub fn screen_state(windows: &[AppWindow], screen: RectI) -> (bool, bool) {
    // A maximized window can cover the whole monitor when no taskbar holds
    // any of it; that is "maximized", not "fullscreen".
    let fills = |w: &AppWindow| !w.zoomed && is_fullscreen(w.rect, screen, &w.class);
    // What is behind the desktop can't be seen.
    let windows = windows.split(|w| is_desktop(&w.class)).next().unwrap_or_default();
    (windows.first().is_some_and(fills), windows.iter().any(|w| w.zoomed || fills(w)))
}

/// The app windows on the screen at `screen` that can matter to
/// `screen_state`: the front one, every one covering the screen, and the
/// desktop.
pub fn app_windows(screen: RectI) -> Vec<AppWindow> {
    struct Walk {
        monitor: HMONITOR,
        screen: RectI,
        found: Vec<AppWindow>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Walk passed below, alive for the call.
        let walk = unsafe { &mut *(lp.0 as *mut Walk) };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return BOOL(1);
            }
            // The desktop is one window over all screens.
            if MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) != walk.monitor && !is_desktop(&class_of(hwnd)) {
                return BOOL(1);
            }
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err() {
                return BOOL(1);
            }
            let rect = RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
            let zoomed = IsZoomed(hwnd).as_bool();
            if !walk.found.is_empty() && !zoomed && !is_fullscreen(rect, walk.screen, "") {
                return BOOL(1);
            }
            let f = facts(hwnd);
            let desktop = is_desktop(&f.class) && is_fullscreen(rect, walk.screen, "");
            if desktop || counts_as_task(&f) {
                walk.found.push(AppWindow { rect, class: f.class, zoomed });
            }
        }
        BOOL(1)
    }
    let r = RECT { left: screen.left, top: screen.top, right: screen.right, bottom: screen.bottom };
    let mut walk = Walk { monitor: unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) }, screen, found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut walk as *mut Walk as isize));
    }
    walk.found
}

fn post() {
    let h = TARGET.with(|t| t.get());
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_APP_FOREGROUND, WPARAM(0), LPARAM(0));
        }
    }
}

/// Re-scopes the location hook to the current foreground window's process.
fn rehook_location() {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        if pid == LOC_PID.with(|p| p.get()) && LOC_HOOK.with(|h| h.get()) != 0 {
            return;
        }
        let old = LOC_HOOK.with(|h| h.replace(0));
        if old != 0 {
            let _ = UnhookWinEvent(HWINEVENTHOOK(old as *mut _));
        }
        LOC_PID.with(|p| p.set(pid));
        if pid == 0 {
            return;
        }
        let h = SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_event), pid, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        LOC_HOOK.with(|c| c.set(h.0 as isize));
    }
}

unsafe extern "system" fn on_event(_hook: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _thread: u32, _time: u32) {
    if event == EVENT_SYSTEM_FOREGROUND {
        rehook_location();
        post();
        return;
    }
    if event == EVENT_SYSTEM_MINIMIZESTART || event == EVENT_SYSTEM_MINIMIZEEND {
        post();
        return;
    }
    // Location: only the foreground window itself, not carets/cursors/children.
    if id_object == OBJID_WINDOW.0 && id_child == 0 && hwnd == unsafe { GetForegroundWindow() } {
        post();
    }
}

/// Starts watching; events go to `hwnd` as `WM_APP_FOREGROUND`.
pub fn start(hwnd: HWND) {
    TARGET.with(|t| t.set(hwnd.0 as isize));
    if FG_HOOK.with(|h| h.get()) != 0 {
        return;
    }
    unsafe {
        let h = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        FG_HOOK.with(|c| c.set(h.0 as isize));
        let h = SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        MIN_HOOK.with(|c| c.set(h.0 as isize));
    }
    rehook_location();
}

/// Stops watching (hide_in_fullscreen and dodge both off, or shutdown).
pub fn stop() {
    for hook in [&FG_HOOK, &MIN_HOOK, &LOC_HOOK] {
        let old = hook.with(|h| h.replace(0));
        if old != 0 {
            unsafe {
                let _ = UnhookWinEvent(HWINEVENTHOOK(old as *mut _));
            }
        }
    }
    LOC_PID.with(|p| p.set(0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_maximised_app_window_stuck_on_top_of_another_app_is_moved() {
        let stuck = Above { task: true, topmost: true, zoomed: true, overlaps: true, ..Default::default() };
        assert!(is_stuck_over(&stuck));
        assert!(!is_stuck_over(&Above { zoomed: false, ..stuck }), "picture in picture, mini players");
        assert!(!is_stuck_over(&Above { pinned: true, ..stuck }), "pinned with PowerToys");
        assert!(!is_stuck_over(&Above { ours: true, ..stuck }));
        assert!(!is_stuck_over(&Above { task: false, ..stuck }), "menus, tooltips, owned windows");
        assert!(!is_stuck_over(&Above { same_app: true, ..stuck }), "its own dialogs and windows");
        assert!(!is_stuck_over(&Above { overlaps: false, ..stuck }), "on another screen");
        assert!(!is_stuck_over(&Above { topmost: false, ..stuck }));
    }

    const SCREEN: RectI = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };

    fn app(rect: RectI, zoomed: bool) -> AppWindow {
        AppWindow { rect, class: "App".into(), zoomed }
    }

    #[test]
    fn a_small_window_in_front_does_not_uncover_a_maximised_one() {
        let max = app(RectI { left: -8, top: -8, right: 1928, bottom: 1088 }, true);
        let small = app(RectI { left: 400, top: 200, right: 900, bottom: 600 }, false);
        assert_eq!(screen_state(&[max.clone()], SCREEN), (false, true));
        assert_eq!(screen_state(&[small.clone(), max], SCREEN), (false, true));
        assert_eq!(screen_state(&[small], SCREEN), (false, false));
        assert_eq!(screen_state(&[], SCREEN), (false, false));
    }

    #[test]
    fn only_the_app_in_front_is_fullscreen() {
        let full = app(SCREEN, false);
        let small = app(RectI { left: 400, top: 200, right: 900, bottom: 600 }, false);
        assert_eq!(screen_state(&[full.clone(), small.clone()], SCREEN), (true, true));
        assert_eq!(screen_state(&[small, full], SCREEN), (false, true));
    }

    #[test]
    fn nothing_behind_the_lifted_desktop_counts() {
        // "Show desktop": a game isn't minimised, the desktop comes before it.
        let desktop = AppWindow { class: "Progman".into(), ..app(SCREEN, false) };
        let full = app(SCREEN, false);
        let max = app(SCREEN, true);
        assert_eq!(screen_state(&[desktop.clone(), full.clone(), max.clone()], SCREEN), (false, false));
        assert_eq!(screen_state(&[full, desktop.clone()], SCREEN), (true, true));
        assert_eq!(screen_state(&[max, desktop], SCREEN), (false, true));
    }
}
