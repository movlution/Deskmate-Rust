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
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromRect, MonitorFromWindow};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EnumWindows, GW_HWNDPREV, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, OBJID_WINDOW, PostMessageW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    GUI_INMOVESIZE, GUITHREADINFO, GWL_STYLE, GetGUIThreadInfo, GetWindowTextLengthW, WS_CAPTION, WS_THICKFRAME, WS_MAXIMIZEBOX, WS_POPUP,
};
use windows::core::BOOL;

use crate::events::WM_APP_FOREGROUND;
use crate::layout::RectI;
use crate::monitors::{is_desktop, is_fullscreen, presents_fullscreen};
use crate::taskbar::tasks::{WinFacts, counts_as_task};
use crate::taskbar::winwatch::facts;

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
    covered_by(hwnd, ours, false)
}

/// The notch may also be obscured by a floating editor pane that Windows
/// deliberately omits from the dock. Use only the painted notch's bounds.
pub fn notch_covered(hwnd: HWND, painted: RectI) -> bool {
    covered_by(hwnd, painted, true)
}

fn covered_by(hwnd: HWND, ours: RectI, notch: bool) -> bool {
    let me = unsafe { GetCurrentProcessId() };
    let mut above = unsafe { GetWindow(hwnd, GW_HWNDPREV) };
    for _ in 0..ABOVE_MOST {
        let Ok(w) = above else { break };
        if w.is_invalid() {
            break;
        }
        if covers(w, ours, me, notch) {
            return true;
        }
        above = unsafe { GetWindow(w, GW_HWNDPREV) };
    }
    false
}

/// Whether `w` is an app's window, not ours, shown over `ours`. Menus,
/// tooltips and the like are no app's window and are left on top.
fn covers(w: HWND, ours: RectI, me: u32, notch: bool) -> bool {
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
        let outer = RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
        if !outer.overlaps(&ours) || (notch && !visible_bounds(w, outer).overlaps(&ours)) {
            return false;
        }
        let f = facts(w);
        counts_as_task(&f) || (notch && floating_editor_window(&f, has_caption(window_style(w)), GetWindowTextLengthW(w) > 0))
    }
}

fn window_style(w: HWND) -> u32 {
    unsafe { GetWindowLongPtrW(w, GWL_STYLE) as u32 }
}

fn has_caption(style: u32) -> bool {
    style & WS_CAPTION.0 == WS_CAPTION.0
}

fn normal_frame(style: u32) -> bool {
    has_caption(style) || style & WS_THICKFRAME.0 != 0
}

pub(crate) fn frame_flags(hwnd: HWND) -> (bool, bool) {
    let style = window_style(hwnd);
    (normal_frame(style), style & WS_POPUP.0 != 0 && style & WS_MAXIMIZEBOX.0 == 0)
}

fn floating_editor_window(f: &WinFacts, caption: bool, titled: bool) -> bool {
    f.visible && !f.cloaked && !f.deleted && (f.owned || f.tool) && caption && titled
}

/// Physical pixels, excluding invisible resize borders. Some windows don't
/// expose this DWM attribute; the frame-style guard still applies to them.
pub(crate) fn visible_bounds(w: HWND, outer: RectI) -> RectI {
    let mut r = RECT::default();
    let ok = unsafe { DwmGetWindowAttribute(w, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut r).cast(), size_of::<RECT>() as u32) }.is_ok();
    if ok && r.right > r.left && r.bottom > r.top { RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom } } else { outer }
}

/// A native move/size gesture already belongs to the app under the notch.
/// Do not open the notch when a title bar is dragged through its hover zone.
pub fn moving_or_sizing() -> bool {
    let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    unsafe { GetGUIThreadInfo(0, &mut info) }.is_ok() && info.flags.0 & GUI_INMOVESIZE.0 != 0
}

/// An app's window on the island's screen.
#[derive(Clone, Debug, PartialEq)]
pub struct AppWindow {
    pub rect: RectI,
    pub class: String,
    pub zoomed: bool,
    /// An ordinary resizable frame or title bar, even on an oversized window.
    pub framed: bool,
    pub game_popup: bool,
}

/// (fullscreen, maximized) for a screen showing `windows`, front one first.
/// Only apps count: Start, Windows' key popups, menus and our own windows
/// come and go over a maximised window without uncovering it.
pub fn screen_state(windows: &[AppWindow], screen: RectI) -> (bool, bool) {
    let fills = |w: &AppWindow| presents_fullscreen(w.rect, screen, &w.class, w.zoomed, w.framed, w.game_popup);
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
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err() {
                return BOOL(1);
            }
            let outer = RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
            let assigned = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) == walk.monitor;
            let may_cover = is_fullscreen(outer, walk.screen, "");
            if !assigned && !may_cover {
                return BOOL(1);
            }
            let zoomed = IsZoomed(hwnd).as_bool();
            if !walk.found.is_empty() && !zoomed && !may_cover {
                return BOOL(1);
            }
            let f = facts(hwnd);
            let desktop = is_desktop(&f.class) && may_cover;
            if desktop || counts_as_task(&f) {
                let (framed, game_popup) = frame_flags(hwnd);
                let rect = if may_cover && !desktop { visible_bounds(hwnd, outer) } else { outer };
                let presentation = presents_fullscreen(rect, walk.screen, &f.class, zoomed, framed, game_popup);
                // A game spanning monitors can cover this screen even when
                // Windows assigned its HWND to the other one.
                if desktop || assigned || presentation {
                    walk.found.push(AppWindow { rect, class: f.class, zoomed, framed, game_popup });
                }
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

    const SCREEN: RectI = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };

    fn app(rect: RectI, zoomed: bool) -> AppWindow {
        AppWindow { rect, class: "App".into(), zoomed, framed: zoomed, game_popup: false }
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
    fn a_restored_captioned_editor_never_counts_as_fullscreen() {
        // An ordinary Unity-like title bar overlaps the notch and the
        // editor happens to be slightly bigger than its monitor.
        let small = RectI { left: 400, top: 0, right: 1550, bottom: 820 };
        let oversized = RectI { left: -8, top: -8, right: 1928, bottom: 1088 };
        for r in [small, SCREEN, oversized] {
            assert_eq!(screen_state(&[AppWindow { framed: true, ..app(r, false) }], SCREEN), (false, false));
        }
        assert_eq!(screen_state(&[app(SCREEN, false)], SCREEN), (true, true));
        assert_eq!(screen_state(&[app(SCREEN, true)], SCREEN), (false, true));
        assert_eq!(screen_state(&[app(small, false)], SCREEN), (false, false));
    }

    #[test]
    fn a_frameless_native_maximize_is_not_a_game_presentation() {
        let plain_max = AppWindow { framed: false, ..app(SCREEN, true) };
        let game = AppWindow { game_popup: true, class: "UnityWndClass".into(), ..plain_max.clone() };
        assert_eq!(screen_state(&[plain_max], SCREEN), (false, true));
        assert_eq!(screen_state(&[game], SCREEN), (true, true));
    }

    #[test]
    fn fullscreen_bounds_are_local_to_the_selected_physical_monitor() {
        let secondary = RectI { left: -2560, top: -320, right: 0, bottom: 1120 };
        let almost = RectI { bottom: secondary.bottom - 1, ..secondary };
        assert_eq!(screen_state(&[app(secondary, false)], secondary), (true, true));
        assert_eq!(screen_state(&[app(almost, false)], secondary), (false, false));
        assert_eq!(screen_state(&[app(secondary, false)], SCREEN), (false, false));
    }

    #[test]
    fn framed_editor_panes_can_cover_the_notch_but_untitled_menus_cannot() {
        assert!(normal_frame(WS_CAPTION.0));
        assert!(normal_frame(WS_THICKFRAME.0));
        assert!(!normal_frame(0));
        let pane = WinFacts { visible: true, owned: true, tool: true, ..Default::default() };
        assert!(!counts_as_task(&pane));
        assert!(floating_editor_window(&pane, true, true));
        assert!(!floating_editor_window(&pane, false, true));
        assert!(!floating_editor_window(&pane, true, false));
        assert!(!floating_editor_window(&WinFacts { cloaked: true, ..pane }, true, true));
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
