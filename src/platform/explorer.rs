//! Canonical Windows Explorer shell window discovery and system chrome class
//! classification.
//!
//! While Deskmate's dock replaces Windows' taskbar, Deskmate hosts its own
//! topmost `Shell_TrayWnd` to intercept tray icons. Any caller that ran a raw
//! `FindWindowW("Shell_TrayWnd", None)` would hit Deskmate's own window and
//! process instead of Explorer. Every lookup of Windows' real taskbar or
//! Explorer process must go through this module, which always skips our own PID.

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, FindWindowExW, GetForegroundWindow, GetShellWindow, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible};
use windows::core::{BOOL, PCWSTR, w};

/// Windows Settings URI for microphone privacy / input settings.
pub const MIC_SETTINGS: &str = "ms-settings:sound-defaultinputproperties";

/// Window classes that never get a taskbar button: Windows' shell chrome and
/// Deskmate's own overlay/dock surfaces.
pub const IGNORED_SHELL_CLASSES: [&str; 12] = [
    "DeskmateDesktop",
    "DeskmateAltTab",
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

/// Whether `class` is a Windows 11 XAML Island child window hosted inside
/// `Shell_TrayWnd` whose DirectComposition surface ignores parent region/alpha.
pub fn is_tray_xaml_child_class(class: &str) -> bool {
    matches!(class, "Windows.UI.Composition.DesktopWindowContentBridge" | "Windows.UI.Core.CoreWindow")
}

/// Windows 11 XAML Island child windows inside `tray` (empty on Windows 10).
pub fn tray_xaml_children(tray: HWND) -> Vec<HWND> {
    unsafe extern "system" fn collect(child: HWND, lp: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        if is_tray_xaml_child_class(&crate::platform::win_facts::class_of(child)) {
            out.push(child);
        }
        BOOL(1)
    }
    let mut out = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(tray), Some(collect), LPARAM(&mut out as *mut Vec<HWND> as isize));
    }
    out
}

/// Pure classifier matching only Windows' native Start menu host window, never
/// Search (`SearchHost.exe`) or Quick Settings/Notifications (`ShellExperienceHost.exe`).
pub fn is_windows_start_host(class: &str, exe_path: &str) -> bool {
    class == "Windows.UI.Core.CoreWindow"
        && std::path::Path::new(exe_path)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("StartMenuExperienceHost.exe"))
}

/// Pure classifier matching Windows' Start-search foreground host (`SearchHost.exe`
/// on Windows 11, `SearchApp.exe` on Windows 10 2004+), which holds
/// `GetForegroundWindow()` while Windows 11's Start menu is uncloaked.
pub fn is_windows_start_search_host(class: &str, exe_path: &str) -> bool {
    class == "Windows.UI.Core.CoreWindow"
        && std::path::Path::new(exe_path)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("SearchHost.exe") || n.eq_ignore_ascii_case("SearchApp.exe"))
}

/// Pure decision: whether Windows' native Start menu is actively open for the
/// current foreground window. Standalone Search (`Win+S`) keeps Start cloaked
/// (`open_start_present == false`) and is left untouched.
pub fn should_dismiss_windows_start(fg_is_start: bool, fg_is_search: bool, open_start_present: bool) -> bool {
    open_start_present && (fg_is_start || fg_is_search)
}

/// True when `hwnd` is Windows' native Start menu window.
pub fn is_windows_start_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    let class = crate::platform::win_facts::class_of(hwnd);
    if class != "Windows.UI.Core.CoreWindow" {
        return false;
    }
    let (_, exe) = crate::platform::win_facts::process_of(hwnd);
    is_windows_start_host(&class, &exe)
}

/// True when `hwnd` is Windows' Start-search foreground host window.
pub fn is_windows_start_search_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    let class = crate::platform::win_facts::class_of(hwnd);
    if class != "Windows.UI.Core.CoreWindow" {
        return false;
    }
    let (_, exe) = crate::platform::win_facts::process_of(hwnd);
    is_windows_start_search_host(&class, &exe)
}

/// True when Windows' native Start menu window is currently uncloaked (open).
pub fn is_windows_start_open(hwnd: HWND) -> bool {
    is_windows_start_window(hwnd) && !super::dwm::is_cloaked(hwnd)
}

/// Finds an open (uncloaked) `StartMenuExperienceHost.exe` CoreWindow, if any.
pub fn find_open_windows_start() -> Option<HWND> {
    external_windows_of_class(w!("Windows.UI.Core.CoreWindow")).into_iter().find(|&h| is_windows_start_open(h))
}

/// Resolves the open `StartMenuExperienceHost.exe` window when `hwnd` (either
/// Start itself or Windows 11's foreground `SearchHost.exe`) represents an
/// active native Start menu session.
pub fn active_windows_start_target(hwnd: HWND) -> Option<HWND> {
    if hwnd.is_invalid() || crate::platform::win_facts::class_of(hwnd) != "Windows.UI.Core.CoreWindow" {
        return None;
    }
    let (_, exe) = crate::platform::win_facts::process_of(hwnd);
    let fg = unsafe { GetForegroundWindow() };
    if is_windows_start_host("Windows.UI.Core.CoreWindow", &exe) {
        if !super::dwm::is_cloaked(hwnd) && (fg == hwnd || is_windows_start_search_window(fg)) {
            return Some(hwnd);
        }
        return None;
    }
    if is_windows_start_search_host("Windows.UI.Core.CoreWindow", &exe) && fg == hwnd {
        return find_open_windows_start();
    }
    None
}

/// Dismisses Windows' native Start menu (`StartMenuExperienceHost.exe`) when it
/// is visibly open and either it or `SearchHost.exe`/`SearchApp.exe` holds
/// foreground focus, by transferring focus away to `restore_fg` (or the desktop
/// shell window) and falling back to a tagged `VK_ESCAPE` tap only if Start/Search
/// still holds foreground focus afterward.
pub fn dismiss_windows_start(target: HWND, restore_fg: Option<HWND>, mask_extra_info: usize) -> bool {
    let Some(start_hwnd) = active_windows_start_target(target) else {
        return false;
    };
    let fg = unsafe { GetForegroundWindow() };
    let fg_is_start = fg == start_hwnd;
    let fg_is_search = is_windows_start_search_window(fg);
    if !should_dismiss_windows_start(fg_is_start, fg_is_search, true) {
        return false;
    }
    let restore = restore_fg
        .filter(|&r| {
            r != start_hwnd
                && r != fg
                && !r.is_invalid()
                && unsafe { IsWindow(Some(r)).as_bool() && IsWindowVisible(r).as_bool() && !IsIconic(r).as_bool() }
                && !super::dwm::is_cloaked(r)
                && !is_windows_start_window(r)
                && !is_windows_start_search_window(r)
        })
        .or_else(|| {
            let sh = unsafe { GetShellWindow() };
            (!sh.is_invalid()).then_some(sh)
        });
    if let Some(r) = restore {
        super::win_facts::focus_window(r);
    }
    let still_fg = unsafe { GetForegroundWindow() };
    if is_windows_start_open(start_hwnd) && (still_fg == start_hwnd || is_windows_start_search_window(still_fg)) {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_ESCAPE, dwFlags: KEYBD_EVENT_FLAGS(0), dwExtraInfo: mask_extra_info, ..Default::default() } },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_ESCAPE, dwFlags: KEYEVENTF_KEYUP, dwExtraInfo: mask_extra_info, ..Default::default() } },
            },
        ];
        unsafe {
            SendInput(&inputs, size_of::<INPUT>() as i32);
        }
    }
    true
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
        assert!(is_tray_xaml_child_class("Windows.UI.Composition.DesktopWindowContentBridge"));
        assert!(is_tray_xaml_child_class("Windows.UI.Core.CoreWindow"));
        assert!(!is_tray_xaml_child_class("TrayNotifyWnd"));
        assert!(is_windows_start_host("Windows.UI.Core.CoreWindow", r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe"));
        assert!(!is_windows_start_host("Windows.UI.Core.CoreWindow", r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\SearchHost.exe"));
        assert!(!is_windows_start_host("Windows.UI.Core.CoreWindow", r"C:\Windows\SystemApps\ShellExperienceHost_cw5n1h2txyewy\ShellExperienceHost.exe"));
        assert!(!is_windows_start_host("ApplicationFrameWindow", r"C:\Windows\System32\StartMenuExperienceHost.exe"));

        assert!(is_windows_start_search_host("Windows.UI.Core.CoreWindow", r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\SearchHost.exe"));
        assert!(is_windows_start_search_host("Windows.UI.Core.CoreWindow", r"C:\Windows\SystemApps\Microsoft.Windows.Search_cw5n1h2txyewy\SearchApp.exe"));
        assert!(!is_windows_start_search_host("Windows.UI.Core.CoreWindow", r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe"));
        // Win 10 foreground on StartMenuExperienceHost vs Win 11 foreground on SearchHost while Start is uncloaked,
        // whereas standalone Search (Win+S) leaves Start cloaked and must not be dismissed.
        assert!(should_dismiss_windows_start(true, false, true));
        assert!(should_dismiss_windows_start(false, true, true));
        assert!(!should_dismiss_windows_start(false, true, false));
        assert!(!should_dismiss_windows_start(false, false, true));
    }
}
