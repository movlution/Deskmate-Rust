//! Canonical Windows Explorer shell window discovery and system chrome class
//! classification.
//!
//! While Deskmate's dock replaces Windows' taskbar, Deskmate hosts its own
//! topmost `Shell_TrayWnd` to intercept tray icons. Any caller that ran a raw
//! `FindWindowW("Shell_TrayWnd", None)` would hit Deskmate's own window and
//! process instead of Explorer. Every lookup of Windows' real taskbar or
//! Explorer process must go through this module, which always skips our own PID.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetShellWindow, GetWindowThreadProcessId};
use windows::core::{PCWSTR, w};

/// Windows Settings URI for microphone privacy / input settings.
pub const MIC_SETTINGS: &str = "ms-settings:sound-defaultinputproperties";

/// Window classes that never get a taskbar button: Windows' shell chrome and
/// Deskmate's own overlay/dock surfaces.
pub const IGNORED_SHELL_CLASSES: [&str; 11] = [
    "DeskmateDesktop",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Progman",
    "WorkerW",
    // Start, Search and Windows' other panels (Store apps run inside ApplicationFrameWindow).
    "Windows.UI.Core.CoreWindow",
    "DeskmateBar",
    "DeskmateFlyout",
    "DeskmateTip",
    "DeskmatePeek",
    "DeskmateOverlay",
];

/// Window classes that cover a monitor or desktop edge but are never
/// fullscreen user applications.
const NEVER_FULLSCREEN_CLASSES: [&str; 6] = ["DeskmateDesktop", "Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd", "Windows.UI.Core.CoreWindow"];

/// Desktop and taskbar windows where synthetic Ctrl+V paste must never run.
const NO_PASTE_CLASSES: [&str; 5] = ["DeskmateDesktop", "Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];

/// Whether `class` is Windows' desktop window (`Progman` or `WorkerW`).
pub fn is_desktop_class(class: &str) -> bool {
    matches!(class, "DeskmateDesktop" | "Progman" | "WorkerW")
}

/// Whether `class` is an Explorer taskbar window (`Shell_TrayWnd` or `Shell_SecondaryTrayWnd`).
pub fn is_explorer_tray_class(class: &str) -> bool {
    matches!(class, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Whether `class` is Windows shell chrome that must never count as fullscreen.
pub fn is_never_fullscreen_class(class: &str) -> bool {
    NEVER_FULLSCREEN_CLASSES.contains(&class)
}

/// Whether `class` is a desktop or taskbar window that must not receive auto-paste.
pub fn is_no_paste_class(class: &str) -> bool {
    NO_PASTE_CLASSES.contains(&class)
}

fn external_windows_of_class(class: PCWSTR) -> Vec<HWND> {
    let me = std::process::id();
    let mut out = Vec::new();
    let mut after: Option<HWND> = None;
    unsafe {
        while let Ok(h) = FindWindowExW(None, after, class, None) {
            if h.is_invalid() {
                break;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != 0 && pid != me {
                out.push(h);
            }
            after = Some(h);
        }
    }
    out
}

/// Windows' taskbar windows (main and per-monitor), never Deskmate's own `Shell_TrayWnd`.
pub fn explorer_trays() -> Vec<HWND> {
    let mut all = external_windows_of_class(w!("Shell_TrayWnd"));
    all.extend(external_windows_of_class(w!("Shell_SecondaryTrayWnd")));
    all
}

/// Windows' main taskbar window (Explorer's `Shell_TrayWnd`), never ours.
pub fn explorer_main_tray() -> Option<HWND> {
    external_windows_of_class(w!("Shell_TrayWnd")).into_iter().next()
}

/// Pure selection rule for Explorer's PID: prefer its real `Shell_TrayWnd`
/// owner, fall back to `GetShellWindow()`'s owner, and never return our own PID.
fn choose_external_pid(tray_pid: u32, shell_pid: u32, own_pid: u32) -> u32 {
    if tray_pid != 0 && tray_pid != own_pid {
        tray_pid
    } else if shell_pid != 0 && shell_pid != own_pid {
        shell_pid
    } else {
        0
    }
}

/// PID of the real Windows Explorer shell process, never Deskmate's own PID.
pub fn explorer_process_id() -> u32 {
    let me = std::process::id();
    let pid_of = |hwnd: HWND| -> u32 {
        if hwnd.is_invalid() {
            return 0;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        pid
    };
    let tray_pid = explorer_main_tray().map_or(0, pid_of);
    let shell_pid = if tray_pid != 0 && tray_pid != me { 0 } else { pid_of(unsafe { GetShellWindow() }) };
    choose_external_pid(tray_pid, shell_pid, me)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_pid_selection_never_returns_our_own_process() {
        assert_eq!(choose_external_pid(100, 200, 42), 100);
        assert_eq!(choose_external_pid(42, 200, 42), 200);
        assert_eq!(choose_external_pid(0, 200, 42), 200);
        assert_eq!(choose_external_pid(42, 42, 42), 0);
        assert_eq!(choose_external_pid(0, 0, 42), 0);
    }

    #[test]
    fn shell_class_predicates_cover_primary_and_secondary_taskbars() {
        assert!(is_explorer_tray_class("Shell_TrayWnd"));
        assert!(is_explorer_tray_class("Shell_SecondaryTrayWnd"));
        assert!(!is_explorer_tray_class("Progman"));
        assert!(!is_explorer_tray_class("CabinetWClass"));

        for class in ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            assert!(is_never_fullscreen_class(class), "{class}");
            assert!(is_no_paste_class(class), "{class}");
            assert!(IGNORED_SHELL_CLASSES.contains(&class), "{class}");
        }
        assert!(is_never_fullscreen_class("Windows.UI.Core.CoreWindow"));
        assert!(!is_never_fullscreen_class("Chrome_WidgetWin_1"));
        assert!(is_desktop_class("Progman") && is_desktop_class("WorkerW") && !is_desktop_class("Shell_TrayWnd"));
    }
}
