//! Window identity, Alt+Tab/taskbar eligibility facts, packaged-app process
//! lookup, and synthetic key chord helpers shared across windowing, dock,
//! controls, and screen time.

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, LPARAM, PROPERTYKEY};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, IsWindowEnabled, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, EnumWindows, FindWindowExW, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetLastActivePopup,
    GetPropW, GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
    SwitchToThisWindow, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, GUID, HSTRING, PWSTR, w};

use super::dwm::is_cloaked;
use super::explorer::IGNORED_SHELL_CLASSES;
use super::process::exe_path;

/// `PKEY_AppUserModel_ID` (propkey.h), the app identity attached to a window.
pub const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };

/// Window class name, or empty string if unavailable.
pub fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// What taskbar and foreground eligibility rules need to know about a window.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct WinFacts {
    pub visible: bool,
    pub cloaked: bool,
    pub owned: bool,
    pub tool: bool,
    pub app_window: bool,
    pub no_activate: bool,
    /// The window asked to be left off taskbars (`ITaskList_Deleted`).
    pub deleted: bool,
    pub class: String,
}

/// Alt+Tab and taskbar eligibility rules: visible, not cloaked, not deleted,
/// not shell/overlay chrome, and either `WS_EX_APPWINDOW` or an unowned,
/// activatable, non-tool window.
pub fn counts_as_task(f: &WinFacts) -> bool {
    f.visible && !f.cloaked && !f.deleted && !IGNORED_SHELL_CLASSES.contains(&f.class.as_str()) && (f.app_window || (!f.owned && !f.tool && !f.no_activate))
}

/// Reads live Win32 + DWM eligibility facts for `hwnd`.
pub fn window_facts(hwnd: HWND) -> WinFacts {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        WinFacts {
            visible: IsWindowVisible(hwnd).as_bool(),
            cloaked: is_cloaked(hwnd),
            owned: GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()),
            tool: ex & WS_EX_TOOLWINDOW.0 != 0,
            app_window: ex & WS_EX_APPWINDOW.0 != 0,
            no_activate: ex & WS_EX_NOACTIVATE.0 != 0,
            deleted: !GetPropW(hwnd, w!("ITaskList_Deleted")).is_invalid(),
            class: class_of(hwnd),
        }
    }
}

/// The process behind a window and its executable path. For packaged UWP/Store
/// apps hosted inside `ApplicationFrameHost.exe`, resolves the inner
/// `Windows.UI.Core.CoreWindow` process.
pub fn process_of(hwnd: HWND) -> (u32, String) {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let exe = exe_path(pid).unwrap_or_default();
    if exe.to_lowercase().ends_with("\\applicationframehost.exe")
        && let Ok(core) = unsafe { FindWindowExW(Some(hwnd), None, w!("Windows.UI.Core.CoreWindow"), None) }
    {
        let mut app_pid = 0u32;
        unsafe { GetWindowThreadProcessId(core, Some(&mut app_pid)) };
        if let Some(app) = exe_path(app_pid) {
            return (app_pid, app);
        }
    }
    (pid, exe)
}

/// A packaged (Store) process's AppUserModelID; desktop programs return `None`.
pub fn process_aumid(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let r = GetApplicationUserModelId(h, &mut len, Some(PWSTR(buf.as_mut_ptr())));
        let _ = CloseHandle(h);
        if r != ERROR_SUCCESS || len == 0 {
            return None;
        }
        // `len` counts the terminating NUL.
        Some(String::from_utf16_lossy(&buf[..(len as usize - 1).min(buf.len())]))
    }
}

/// Window-level `PKEY_AppUserModel_ID`, if explicitly set on `hwnd`.
pub fn window_aumid(hwnd: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let v = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        Some(v.to_string()).filter(|s| !s.is_empty())
    }
}

fn popup_can_activate(visible: bool, enabled: bool, style: u32) -> bool {
    visible && enabled && style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
}

/// Brings an existing top-level window (or its active modal dialog) to the
/// foreground, restoring it if minimized. Works reliably both from the UI
/// thread and from background worker threads after a non-activating click.
pub fn focus_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let popup = GetLastActivePopup(hwnd);
        let target = if popup != hwnd
            && !popup.is_invalid()
            && popup_can_activate(IsWindowVisible(popup).as_bool(), IsWindowEnabled(popup).as_bool(), GetWindowLongPtrW(popup, GWL_EXSTYLE) as u32)
        {
            popup
        } else {
            hwnd
        };
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        let _ = BringWindowToTop(target);
        if SetForegroundWindow(target).as_bool() {
            return true;
        }
        // Background worker fallback: briefly share input state with the current
        // foreground thread so Windows permits bringing `target` forward.
        let fg = GetForegroundWindow();
        let fg_tid = if !fg.is_invalid() { GetWindowThreadProcessId(fg, None) } else { 0 };
        let our_tid = GetCurrentThreadId();
        let attached = fg_tid != 0 && fg_tid != our_tid && AttachThreadInput(our_tid, fg_tid, true).as_bool();
        let _ = BringWindowToTop(target);
        let raised = SetForegroundWindow(target).as_bool();
        if attached {
            let _ = AttachThreadInput(our_tid, fg_tid, false);
        }
        if !raised {
            let nothing = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            SendInput(&[nothing], size_of::<INPUT>() as i32);
            if !SetForegroundWindow(target).as_bool() {
                SwitchToThisWindow(target, true);
            }
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowMatch {
    Exact,
    SamePackageFamily,
}

/// Extracts the `PackageFamilyName` portion before `!` from a packaged AUMID.
fn package_family(aumid: &str) -> Option<&str> {
    let (family, app_id) = aumid.split_once('!')?;
    (!family.is_empty() && !app_id.is_empty()).then_some(family)
}

/// Pure identity check: whether a top-level task window belongs to the app
/// identified by `target_aumid` (and optional resolved `target_exe`).
fn match_app_window(win_aumid: Option<&str>, win_exe: &str, target_aumid: &str, target_exe: Option<&str>) -> Option<WindowMatch> {
    if !target_aumid.is_empty() && win_aumid.is_some_and(|a| a.eq_ignore_ascii_case(target_aumid)) {
        return Some(WindowMatch::Exact);
    }
    if !win_exe.is_empty() {
        if target_exe.is_some_and(|e| !e.is_empty() && win_exe.eq_ignore_ascii_case(e)) {
            return Some(WindowMatch::Exact);
        }
        if target_aumid.to_ascii_lowercase().ends_with(".exe") && win_exe.eq_ignore_ascii_case(target_aumid) {
            return Some(WindowMatch::Exact);
        }
    }
    if let (Some(want_fam), Some(got_fam)) = (package_family(target_aumid), win_aumid.and_then(package_family))
        && want_fam.eq_ignore_ascii_case(got_fam)
    {
        return Some(WindowMatch::SamePackageFamily);
    }
    None
}

/// Pure display-name check against a window's executable stem and PE version
/// strings (`ProductName` / `FileDescription`).
fn matches_app_display_name(win_exe: &str, product_name: Option<&str>, file_desc: Option<&str>, app_name: &str) -> bool {
    let want = app_name.trim();
    if want.len() < 2 {
        return false;
    }
    if let Some(stem) = Path::new(win_exe).file_stem().and_then(|s| s.to_str()) {
        if stem.eq_ignore_ascii_case(want) {
            return true;
        }
        let compact: String = want.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.len() >= 3 && stem.eq_ignore_ascii_case(&compact) {
            return true;
        }
    }
    product_name.is_some_and(|p| p.trim().eq_ignore_ascii_case(want))
        || file_desc.is_some_and(|d| d.trim().eq_ignore_ascii_case(want))
}

/// Reads `(ProductName, FileDescription)` from an executable's PE version
/// resource, if present.
fn exe_version_names(exe: &str) -> (Option<String>, Option<String>) {
    if exe.is_empty() {
        return (None, None);
    }
    unsafe {
        let path = HSTRING::from(exe);
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(&path, Some(&mut handle));
        if size == 0 || size > 4 * 1024 * 1024 {
            return (None, None);
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(&path, Some(0), size, buf.as_mut_ptr().cast()).is_err() {
            return (None, None);
        }
        let mut trans_ptr: *mut c_void = std::ptr::null_mut();
        let mut trans_len = 0u32;
        let (lang, cp) = if VerQueryValueW(buf.as_ptr().cast(), w!(r"\VarFileInfo\Translation"), &mut trans_ptr, &mut trans_len).as_bool()
            && !trans_ptr.is_null()
            && trans_len >= 4
        {
            let pair = std::slice::from_raw_parts(trans_ptr.cast::<u16>(), 2);
            (pair[0], pair[1])
        } else {
            (0x0409u16, 0x04B0u16)
        };
        let query = |field: &str| -> Option<String> {
            let sub = HSTRING::from(format!(r"\StringFileInfo\{lang:04X}{cp:04X}\{field}"));
            let mut ptr: *mut c_void = std::ptr::null_mut();
            let mut len = 0u32;
            if !VerQueryValueW(buf.as_ptr().cast(), &sub, &mut ptr, &mut len).as_bool() || ptr.is_null() || len == 0 {
                return None;
            }
            let slice = std::slice::from_raw_parts(ptr.cast::<u16>(), len as usize);
            let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let s = String::from_utf16_lossy(&slice[..end]).trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        (query("ProductName"), query("FileDescription"))
    }
}

/// Finds the topmost external task window belonging to `aumid`, `exe`, or
/// `app_name` and brings it to the foreground. Priority order:
/// 1. Exact AUMID / resolved executable match
/// 2. Same packaged `PackageFamilyName` (handles sibling `AppListEntry="none"` handlers)
/// 3. Unambiguous verified `app_name` match against exe stem or PE metadata
///    (only when all matched windows belong to the exact same executable).
pub fn focus_app_window(aumid: &str, exe: Option<&str>, app_name: Option<&str>) -> bool {
    struct Search<'a> {
        own_pid: u32,
        aumid: &'a str,
        exe: Option<&'a str>,
        app_name: Option<&'a str>,
        exact: Option<HWND>,
        family: Option<HWND>,
        by_name: Option<(HWND, String)>,
        by_name_ambiguous: bool,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let s = unsafe { &mut *(lp.0 as *mut Search<'_>) };
        let mut raw_pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut raw_pid)) };
        if raw_pid == 0 || raw_pid == s.own_pid {
            return BOOL(1);
        }
        if !counts_as_task(&window_facts(hwnd)) {
            return BOOL(1);
        }
        let (pid, win_exe) = process_of(hwnd);
        if pid == s.own_pid {
            return BOOL(1);
        }
        let win_aumid = window_aumid(hwnd).or_else(|| process_aumid(pid));
        match match_app_window(win_aumid.as_deref(), &win_exe, s.aumid, s.exe) {
            Some(WindowMatch::Exact) => {
                s.exact = Some(hwnd);
                return BOOL(0);
            }
            Some(WindowMatch::SamePackageFamily) => {
                if s.family.is_none() {
                    s.family = Some(hwnd);
                }
                return BOOL(1);
            }
            None => {}
        }
        if !s.by_name_ambiguous
            && !win_exe.is_empty()
            && let Some(want_name) = s.app_name
        {
            let (prod, desc) = exe_version_names(&win_exe);
            if matches_app_display_name(&win_exe, prod.as_deref(), desc.as_deref(), want_name) {
                match &s.by_name {
                    None => s.by_name = Some((hwnd, win_exe)),
                    Some((_, prev_exe)) if prev_exe.eq_ignore_ascii_case(&win_exe) => {}
                    Some(_) => {
                        s.by_name = None;
                        s.by_name_ambiguous = true;
                    }
                }
            }
        }
        BOOL(1)
    }
    let app_name = app_name.map(str::trim).filter(|n| n.len() >= 2);
    let mut search = Search {
        own_pid: std::process::id(),
        aumid,
        exe,
        app_name,
        exact: None,
        family: None,
        by_name: None,
        by_name_ambiguous: false,
    };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut search as *mut Search<'_> as isize));
    }
    let target = search.exact.or(search.family).or_else(|| search.by_name.map(|(h, _)| h));
    target.is_some_and(focus_window)
}

/// Presses `keys` together: down in order, up in reverse.
pub fn key_sequence(keys: &[u16]) -> Vec<(u16, bool)> {
    keys.iter().map(|k| (*k, false)).chain(keys.iter().rev().map(|k| (*k, true))).collect()
}

/// Sends a synthetic key chord via `SendInput`.
pub fn send_keys(keys: &[u16]) {
    let inputs: Vec<INPUT> = key_sequence(keys)
        .into_iter()
        .map(|(vk, up)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
        })
        .collect();
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alt_tab_rules_decide_which_windows_are_tasks() {
        let base = WinFacts { visible: true, class: "X".into(), ..WinFacts::default() };
        assert!(counts_as_task(&base));
        assert!(!counts_as_task(&WinFacts { tool: true, ..base.clone() }));
        assert!(counts_as_task(&WinFacts { tool: true, app_window: true, ..base.clone() }));
        assert!(!counts_as_task(&WinFacts { owned: true, ..base.clone() }));
        assert!(counts_as_task(&WinFacts { owned: true, app_window: true, ..base.clone() }));
        assert!(!counts_as_task(&WinFacts { cloaked: true, ..base.clone() }));
        assert!(!counts_as_task(&WinFacts { visible: false, ..base.clone() }));
        assert!(!counts_as_task(&WinFacts { no_activate: true, ..base.clone() }));
        assert!(!counts_as_task(&WinFacts { deleted: true, app_window: true, ..base.clone() }));
        assert!(!counts_as_task(&WinFacts { class: "Progman".into(), ..base.clone() }));
        assert!(!counts_as_task(&WinFacts { class: "Shell_SecondaryTrayWnd".into(), ..base }));
    }

    #[test]
    fn key_chord_presses_down_in_order_and_releases_in_reverse() {
        assert_eq!(key_sequence(&[0x5B, b'D' as u16]), [(0x5B, false), (b'D' as u16, false), (b'D' as u16, true), (0x5B, true)]);
    }

    #[test]
    fn a_process_that_cannot_be_opened_has_no_app_id() {
        assert_eq!(process_aumid(0), None);
        assert_eq!(process_aumid(u32::MAX), None);
    }

    #[test]
    fn app_window_matching_checks_exact_family_exe_and_display_name() {
        assert_eq!(
            match_app_window(Some("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App"), "", "5319275a.whatsappdesktop_cv1g1gvanyjgm!app", None),
            Some(WindowMatch::Exact)
        );
        assert_eq!(
            match_app_window(Some("Vendor.Sample_abc!App"), "", "vendor.sample_abc!BackgroundHelper", None),
            Some(WindowMatch::SamePackageFamily)
        );
        assert_eq!(
            match_app_window(None, r"C:\Program Files\App\app.exe", "Custom.App", Some(r"c:\program files\app\app.exe")),
            Some(WindowMatch::Exact)
        );
        assert_eq!(
            match_app_window(None, r"C:\Tools\demo.exe", r"C:\tools\DEMO.EXE", None),
            Some(WindowMatch::Exact)
        );
        assert_eq!(
            match_app_window(Some("Other.App"), r"C:\Other\other.exe", "Target.App", Some(r"C:\Target\target.exe")),
            None
        );
        assert_eq!(match_app_window(None, "", "Target.App", Some("")), None);
        assert!(matches_app_display_name(r"C:\Tools\TeamChat.exe", None, None, "Team Chat"));
        assert!(matches_app_display_name(r"C:\Tools\app.exe", Some("Sample Mail"), None, "sample mail"));
        assert!(matches_app_display_name(r"C:\Tools\app.exe", None, Some("Studio Messenger"), "Studio Messenger"));
        assert!(!matches_app_display_name(r"C:\Tools\other.exe", Some("Other"), Some("Other"), "Sample Mail"));
        assert!(!matches_app_display_name(r"C:\Tools\a.exe", None, None, "a"));
    }
}
