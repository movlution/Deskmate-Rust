//! Monitor enumeration (Win32) plus pure monitor selection and fullscreen detection.

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::BOOL;

use crate::config::FollowMode;
use crate::layout::RectI;

/// All connected monitors with their full rectangles and DPI scale.
pub fn enumerate() -> Vec<MonitorInfo> {
    monitor_handles().unwrap_or_default().into_iter().filter_map(info_for).collect()
}

/// A complete topology snapshot, or none if Windows couldn't give us one.
/// Used before moving or removing dock windows.
pub fn try_enumerate() -> Option<Vec<MonitorInfo>> {
    monitor_handles()?.into_iter().map(info_for).collect()
}

fn monitor_handles() -> Option<Vec<HMONITOR>> {
    unsafe extern "system" fn collect(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(h);
        BOOL(1)
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    let complete = unsafe { EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut _ as isize)) }.as_bool();
    complete.then_some(handles)
}

/// Monitor info for one HMONITOR; `None` if Windows can't describe it.
pub fn info_for(h: HMONITOR) -> Option<MonitorInfo> {
    unsafe {
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(h, &mut mi as *mut _ as *mut _).as_bool() {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let r = mi.monitorInfo.rcMonitor;
        let name_len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
        Some(MonitorInfo {
            id: String::from_utf16_lossy(&mi.szDevice[..name_len]),
            rect: RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
            scale: dx as f32 / 96.0,
            primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorInfo {
    /// Device name, e.g. `\\.\DISPLAY1`.
    pub id: String,
    /// Full monitor rectangle (not the work area) in physical pixels.
    pub rect: RectI,
    /// DPI / 96.
    pub scale: f32,
    pub primary: bool,
}

/// Chooses the monitor for the island. Falls back to the primary, then the
/// first monitor; `None` only when there are no monitors.
pub fn pick_monitor<'a>(mode: FollowMode, fixed: Option<&str>, cursor_monitor: Option<&str>, monitors: &'a [MonitorInfo]) -> Option<&'a MonitorInfo> {
    let by_id = |id: Option<&str>| id.and_then(|id| monitors.iter().find(|m| m.id == id));
    let preferred = match mode {
        FollowMode::Follow => by_id(cursor_monitor),
        FollowMode::Fixed => by_id(fixed),
        FollowMode::Primary => None,
    };
    preferred.or_else(|| monitors.iter().find(|m| m.primary)).or_else(|| monitors.first())
}

/// Window classes that cover the screen but are never "fullscreen apps".
const NEVER_FULLSCREEN: [&str; 4] = ["Progman", "WorkerW", "Shell_TrayWnd", "Windows.UI.Core.CoreWindow"];

/// The desktop's own window. It is behind everything, until "Show desktop"
/// lifts it before the windows that can't be minimised (games).
pub fn is_desktop(class_name: &str) -> bool {
    matches!(class_name, "Progman" | "WorkerW")
}

/// True when a window covers the whole monitor and isn't the desktop or shell.
pub fn is_fullscreen(window: RectI, monitor: RectI, class_name: &str) -> bool {
    if NEVER_FULLSCREEN.contains(&class_name) {
        return false;
    }
    window.left <= monitor.left && window.top <= monitor.top && window.right >= monitor.right && window.bottom >= monitor.bottom
}

/// Fullscreen presentation is different from an ordinary native maximize.
/// An exact, frameless popup of a known game runtime may additionally
/// report WS_MAXIMIZE; do not extend that exception to custom app title bars.
pub(crate) fn presents_fullscreen(rect: RectI, screen: RectI, class: &str, zoomed: bool, framed: bool, game_popup: bool) -> bool {
    if framed || !is_fullscreen(rect, screen, class) {
        return false;
    }
    !zoomed || (game_popup && rect == screen && matches!(class, "UnityWndClass" | "UnrealWindow"))
}

/// The monitor under the mouse cursor, if any.
pub fn cursor_monitor() -> Option<MonitorInfo> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt).ok()?;
        info_for(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FollowMode;
    use crate::layout::RectI;

    fn mons() -> Vec<MonitorInfo> {
        vec![
            MonitorInfo { id: r"\.\DISPLAY1".into(), rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 }, scale: 1.0, primary: true },
            MonitorInfo { id: r"\.\DISPLAY2".into(), rect: RectI { left: 1920, top: 0, right: 4480, bottom: 1440 }, scale: 1.25, primary: false },
        ]
    }

    #[test]
    fn pick_monitor_falls_back_to_primary_when_fixed_missing() {
        let m = mons();
        let p = pick_monitor(FollowMode::Fixed, Some(r"\.\DISPLAY9"), None, &m).unwrap();
        assert_eq!(p.id, r"\.\DISPLAY1");
    }

    #[test]
    fn pick_monitor_fixed_uses_named_monitor() {
        let m = mons();
        assert_eq!(pick_monitor(FollowMode::Fixed, Some(r"\.\DISPLAY2"), None, &m).unwrap().id, r"\.\DISPLAY2");
    }

    #[test]
    fn pick_monitor_follow_uses_cursor_monitor() {
        let m = mons();
        assert_eq!(pick_monitor(FollowMode::Follow, None, Some(r"\.\DISPLAY2"), &m).unwrap().id, r"\.\DISPLAY2");
    }

    #[test]
    fn pick_monitor_primary_ignores_cursor() {
        let m = mons();
        assert_eq!(pick_monitor(FollowMode::Primary, None, Some(r"\.\DISPLAY2"), &m).unwrap().id, r"\.\DISPLAY1");
    }

    #[test]
    fn pick_monitor_without_primary_uses_first() {
        let mut m = mons();
        m[0].primary = false;
        assert_eq!(pick_monitor(FollowMode::Primary, None, None, &m).unwrap().id, r"\.\DISPLAY1");
    }

    #[test]
    fn pick_monitor_empty_is_none() {
        assert!(pick_monitor(FollowMode::Follow, None, Some("x"), &[]).is_none());
    }

    #[test]
    fn a_real_presentation_needs_visible_coverage_and_the_zoomed_game_exception_is_narrow() {
        let screen = RectI { left: -1920, top: -140, right: 0, bottom: 940 };
        let surrounds = RectI { left: -1928, right: 8, bottom: 948, ..screen };
        let inside = RectI { left: -1919, ..screen };
        assert!(!presents_fullscreen(surrounds, screen, "UnityContainerWndClass", false, true, false));
        assert!(!presents_fullscreen(inside, screen, "Game", false, false, true));
        assert!(!presents_fullscreen(screen, screen, "Chrome_WidgetWin_1", true, false, true));
        assert!(!presents_fullscreen(screen, screen, "UnrealWindow", true, false, false));
        assert!(!presents_fullscreen(surrounds, screen, "UnrealWindow", true, false, true));
        assert!(presents_fullscreen(screen, screen, "UnrealWindow", true, false, true));
        assert!(presents_fullscreen(surrounds, screen, "Game", false, false, false));
    }

    #[test]
    fn fullscreen_requires_full_cover_and_ignores_desktop() {
        let m = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(is_fullscreen(m, m, "Chrome_WidgetWin_1"));
        assert!(!is_fullscreen(m, m, "WorkerW"));
        assert!(!is_fullscreen(m, m, "Progman"));
        assert!(!is_fullscreen(RectI { bottom: 1040, ..m }, m, "Chrome_WidgetWin_1"));
        let bigger = RectI { left: -8, top: -8, right: 1928, bottom: 1088 };
        assert!(is_fullscreen(bigger, m, "UnrealWindow"));
    }
}
