//! Reads windows for the task list and watches them change: Windows'
//! shell hook (created, destroyed, activated, title changes, flashing) and
//! WinEvent hooks for windows hidden, shown, cloaked or uncloaked.

use std::cell::Cell;

use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, LPARAM, PROPERTYKEY, RECT, WPARAM};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, IsWindowEnabled, SendInput};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    DeregisterShellHookWindow, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, EnumWindows, FindWindowExW, GA_ROOT, GA_ROOTOWNER, GW_OWNER,
    GWL_EXSTYLE, HWND_NOTOPMOST, GetAncestor, GetClassNameW, GetForegroundWindow, GetLastActivePopup, GetPropW, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, OBJID_WINDOW, PostMessageW, RegisterShellHookWindow, RegisterWindowMessageW, SC_CLOSE,
    SW_MINIMIZE, SW_RESTORE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SetForegroundWindow, SetWindowPos, ShowWindowAsync, SwitchToThisWindow,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_SYSCOMMAND, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};
use windows::core::{BOOL, PWSTR, w};

use super::tasks::{TaskWindow, WinFacts, counts_as_task};
use crate::events::WM_APP_TASKS;
use crate::taskmgr::sys::exe_path;

/// `PKEY_AppUserModel_ID` (propkey.h), the app a window belongs to.
pub(super) const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };

thread_local! {
    static WINDOW_HOOKS: Cell<[isize; 2]> = const { Cell::new([0; 2]) };
    static TARGET: Cell<isize> = const { Cell::new(0) };
}

pub fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn facts(hwnd: HWND) -> WinFacts {
    unsafe {
        let mut cloaked = 0u32;
        let cloaked_ok = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), size_of::<u32>() as u32);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        WinFacts {
            visible: IsWindowVisible(hwnd).as_bool(),
            cloaked: cloaked_ok.is_ok() && cloaked != 0,
            owned: GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()),
            tool: ex & WS_EX_TOOLWINDOW.0 != 0,
            app_window: ex & WS_EX_APPWINDOW.0 != 0,
            no_activate: ex & WS_EX_NOACTIVATE.0 != 0,
            deleted: !GetPropW(hwnd, w!("ITaskList_Deleted")).is_invalid(),
            class: class_of(hwnd),
        }
    }
}

fn title_of(hwnd: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(hwnd);
        if n <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..got.max(0) as usize])
    }
}

fn aumid_of(hwnd: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let v = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        Some(v.to_string()).filter(|s| !s.is_empty())
    }
}

/// The process behind a window and its program. A Store app's frame
/// belongs to ApplicationFrameHost; the app itself runs the frame's
/// CoreWindow child.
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

/// A packaged (Store) process's app id; desktop programs have none.
fn process_aumid(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let r = GetApplicationUserModelId(h, &mut len, Some(PWSTR(buf.as_mut_ptr())));
        let _ = CloseHandle(h);
        if r != ERROR_SUCCESS || len == 0 {
            return None;
        }
        // len counts the terminating null.
        Some(String::from_utf16_lossy(&buf[..(len as usize - 1).min(buf.len())]))
    }
}

pub fn describe(hwnd: HWND) -> Option<TaskWindow> {
    if hwnd.is_invalid() {
        return None;
    }
    let (pid, exe) = process_of(hwnd);
    let aumid = aumid_of(hwnd).or_else(|| process_aumid(pid));
    Some(TaskWindow { hwnd: hwnd.0 as isize, title: title_of(hwnd), aumid, exe })
}

/// The window as a task, or `None` when it shouldn't have a button.
pub fn task(hwnd: HWND) -> Option<TaskWindow> {
    (!crate::window::notes::owns(hwnd) && !crate::window::notes::todo_owns(hwnd) && counts_as_task(&facts(hwnd))).then(|| describe(hwnd)).flatten()
}

/// Every window that has a button right now, in Z order.
pub fn enum_tasks() -> Vec<TaskWindow> {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Vec passed below, alive for the call.
        let out = unsafe { &mut *(lp.0 as *mut Vec<TaskWindow>) };
        out.extend(task(hwnd));
        BOOL(1)
    }
    let mut out: Vec<TaskWindow> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut Vec<TaskWindow> as isize));
    }
    out
}

/// The windows that have a button right now: cheaper than `enum_tasks`.
pub fn task_handles() -> Vec<isize> {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Vec passed below, alive for the call.
        let out = unsafe { &mut *(lp.0 as *mut Vec<isize>) };
        if !crate::window::notes::owns(hwnd) && !crate::window::notes::todo_owns(hwnd) && counts_as_task(&facts(hwnd)) {
            out.push(hwnd.0 as isize);
        }
        BOOL(1)
    }
    let mut out: Vec<isize> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut Vec<isize> as isize));
    }
    out
}

/// Which window counts as in front right now: prefers the live foreground
/// window unless one of our own flyouts/bars currently holds focus.
pub fn effective_active(recorded: Option<isize>, live_fg: Option<isize>, fg_is_ours: bool) -> Option<isize> {
    if fg_is_ours { recorded } else { live_fg }
}

/// Brings a window forward, restoring it if minimised. Satisfies Windows'
/// foreground lock and activates an owned modal dialog when one is open.
pub fn activate(h: isize) {
    let hwnd = HWND(h as *mut _);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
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
        if !SetForegroundWindow(target).as_bool() {
            let nothing = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            SendInput(&[nothing], size_of::<INPUT>() as i32);
            if !SetForegroundWindow(target).as_bool() {
                SwitchToThisWindow(target, true);
            }
        }
    }
}

fn popup_can_activate(visible: bool, enabled: bool, style: u32) -> bool {
    visible && enabled && style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
}

pub fn is_minimized(h: isize) -> bool {
    unsafe { IsIconic(HWND(h as *mut _)).as_bool() }
}

pub fn minimize(h: isize) {
    unsafe {
        let _ = ShowWindowAsync(HWND(h as *mut _), SW_MINIMIZE);
    }
}

/// Routes Close through the window's system-command handler.
pub fn close(h: isize) {
    let hwnd = HWND(h as *mut _);
    unsafe {
        if IsWindowVisible(hwnd).as_bool() && IsWindowEnabled(hwnd).as_bool() {
            let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0));
        }
    }
}

const WHATSAPP_AUMID: &str = "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App";

pub fn is_whatsapp_main(task: &TaskWindow) -> bool {
    task.title == "WhatsApp" && task.aumid.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(WHATSAPP_AUMID))
}

fn overlaps(a: RECT, b: RECT) -> bool {
    a.left.max(b.left) < a.right.min(b.right) && a.top.max(b.top) < a.bottom.min(b.bottom)
}

fn put_behind(window: HWND, foreground: HWND) -> windows::core::Result<()> {
    unsafe { SetWindowPos(window, Some(foreground), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS) }
}

/// Clear WhatsApp's unexpected topmost flag when it takes focus or covers the next app.
/// Calls, owned dialogs and intentionally pinned windows are left alone.
pub fn normalize_whatsapp_order(task: &TaskWindow, activated: isize) {
    let hwnd = HWND(task.hwnd as *mut _);
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() || (fg.0 as isize != activated && unsafe { GetAncestor(fg, GA_ROOTOWNER) }.0 as isize != activated) {
        return;
    }
    unsafe {
        let whatsapp_active = hwnd == fg;
        let style = |h| GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        if style(hwnd) & WS_EX_TOPMOST.0 == 0
            || (!whatsapp_active && style(fg) & WS_EX_TOPMOST.0 != 0)
            || !GetPropW(hwnd, w!("AlwaysOnTop_Pinned")).is_invalid()
            || IsIconic(hwnd).as_bool()
        {
            return;
        }
        let state = facts(hwnd);
        if !counts_as_task(&state) || state.owned || state.class != "WinUIDesktopWin32WindowClass" {
            return;
        }
        let last_popup = GetLastActivePopup(hwnd);
        if last_popup != hwnd && !last_popup.is_invalid() && IsWindowVisible(last_popup).as_bool() {
            return;
        }

        let mut foreground_pid = 0;
        let mut whatsapp_pid = 0;
        GetWindowThreadProcessId(fg, Some(&mut foreground_pid));
        GetWindowThreadProcessId(hwnd, Some(&mut whatsapp_pid));
        if (!whatsapp_active && foreground_pid == whatsapp_pid)
            || !process_aumid(whatsapp_pid).is_some_and(|id| id.eq_ignore_ascii_case(WHATSAPP_AUMID))
            || title_of(hwnd) != "WhatsApp"
        {
            return;
        }

        let insert_after = if whatsapp_active {
            HWND_NOTOPMOST
        } else {
            let mut a = RECT::default();
            let mut b = RECT::default();
            if GetWindowRect(hwnd, &mut a).is_err() || GetWindowRect(fg, &mut b).is_err() || !overlaps(a, b) {
                return;
            }
            // Inserting after a normal window drops topmost without changing focus.
            fg
        };
        if GetForegroundWindow() == fg
            && let Err(e) = put_behind(hwnd, insert_after)
        {
            crate::log::debug(&format!("taskbar: could not normalize WhatsApp window order: {e}"));
        }
    }
}

/// The foreground window, as a raw handle.
pub fn foreground() -> Option<isize> {
    let h = unsafe { GetForegroundWindow() };
    (!h.is_invalid()).then_some(h.0 as isize)
}

/// The live active task window (or its root owner), falling back to
/// `recorded` when one of our own windows has focus.
pub fn active_task(recorded: Option<isize>, is_ours: impl Fn(isize) -> bool) -> Option<isize> {
    let fg = foreground();
    let ours = fg.is_some_and(is_ours);
    let root = fg.filter(|_| !ours).map(|h| {
        let r = unsafe { GetAncestor(HWND(h as *mut _), GA_ROOTOWNER) };
        if r.is_invalid() { h } else { r.0 as isize }
    });
    effective_active(recorded, root, ours)
}

unsafe extern "system" fn on_visibility(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, id_object: i32, id_child: i32, _thread: u32, _time: u32) {
    // Top-level windows only.
    if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.is_invalid() || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
        return;
    }
    let target = TARGET.get();
    if target != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(target as *mut _)), WM_APP_TASKS, WPARAM(hwnd.0 as usize), LPARAM(0));
        }
    }
}

/// Posts `WM_APP_TASKS` for top-level visibility changes and returns the shell hook message ID.
pub fn start(hwnd: HWND) -> u32 {
    TARGET.set(hwnd.0 as isize);
    unsafe {
        let _ = RegisterShellHookWindow(hwnd);
        let ranges = [(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED), (EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE)];
        let mut hooks = WINDOW_HOOKS.get();
        for (hook, (first, last)) in hooks.iter_mut().zip(ranges) {
            if *hook == 0 {
                *hook = SetWinEventHook(first, last, None, Some(on_visibility), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS).0 as isize;
            }
        }
        WINDOW_HOOKS.set(hooks);
        RegisterWindowMessageW(w!("SHELLHOOK"))
    }
}

pub fn stop(hwnd: HWND) {
    unsafe {
        let _ = DeregisterShellHookWindow(hwnd);
        for h in WINDOW_HOOKS.replace([0; 2]).into_iter().filter(|h| *h != 0) {
            let _ = UnhookWinEvent(HWINEVENTHOOK(h as *mut _));
        }
    }
    TARGET.set(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::taskbar::tasks::TaskList;

    #[test]
    fn whatsapp_workaround_only_matches_the_official_main_window() {
        let mut task = TaskWindow { hwnd: 1, title: "WhatsApp".into(), aumid: Some(WHATSAPP_AUMID.into()), exe: String::new() };
        assert!(is_whatsapp_main(&task));
        task.title = "WhatsApp Call".into();
        assert!(!is_whatsapp_main(&task));
        task.title = "WhatsApp".into();
        task.aumid = Some("Another.App!App".into());
        assert!(!is_whatsapp_main(&task));
        let a = RECT { left: 0, top: 0, right: 100, bottom: 100 };
        assert!(!overlaps(a, RECT { left: 100, right: 200, ..a }));
        assert!(overlaps(a, RECT { left: 99, right: 200, ..a }));
    }

    #[test]
    fn placing_a_topmost_window_after_a_normal_window_drops_the_pin() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, GW_HWNDPREV, SW_SHOWNOACTIVATE, ShowWindow, WINDOW_EX_STYLE, WS_POPUP};
        unsafe {
            let normal = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP, -32000, -32000, 10, 10, None, None, None, None).unwrap();
            let pinned = CreateWindowExW(WS_EX_TOPMOST, w!("STATIC"), w!(""), WS_POPUP, -32000, -32000, 10, 10, None, None, None, None).unwrap();
            let _ = ShowWindow(normal, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(pinned, SW_SHOWNOACTIVATE);
            let fg_before = GetForegroundWindow();
            let before = GetWindowLongPtrW(pinned, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0;
            let result = put_behind(pinned, normal);
            let after = GetWindowLongPtrW(pinned, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0;
            let previous = GetWindow(pinned, GW_HWNDPREV).ok();
            let fg_after = GetForegroundWindow();
            let _ = DestroyWindow(pinned);
            let _ = DestroyWindow(normal);
            assert_ne!(before, 0);
            result.unwrap();
            assert_eq!(after, 0);
            assert_eq!(previous, Some(normal));
            assert_eq!(fg_before, fg_after);
        }
    }

    #[test]
    fn only_an_interactive_visible_popup_can_take_a_tasks_focus() {
        assert!(popup_can_activate(true, true, 0));
        assert!(!popup_can_activate(false, true, 0));
        assert!(!popup_can_activate(true, false, 0));
        assert!(!popup_can_activate(true, true, WS_EX_TOOLWINDOW.0));
        assert!(!popup_can_activate(true, true, WS_EX_NOACTIVATE.0));
    }

    #[test]
    fn close_posts_the_system_command_and_leaves_hiding_to_the_app() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, MSG, PM_REMOVE, PeekMessageW, SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow, WM_CLOSE, WS_POPUP};

        unsafe {
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("STATIC"), w!(""), WS_POPUP, -32000, -32000, 1, 1, None, None, None, None).expect("test window");
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            close(hwnd.0 as isize);
            let mut command = MSG::default();
            let got_command = PeekMessageW(&mut command, Some(hwnd), WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE).as_bool();
            let mut direct = MSG::default();
            let got_direct = PeekMessageW(&mut direct, Some(hwnd), WM_CLOSE, WM_CLOSE, PM_REMOVE).as_bool();
            let still_visible = IsWindowVisible(hwnd).as_bool();

            // Simulate an app that hides its window instead of exiting.
            let _ = ShowWindow(hwnd, SW_HIDE);
            close(hwnd.0 as isize);
            let mut hidden_command = MSG::default();
            let got_hidden = PeekMessageW(&mut hidden_command, Some(hwnd), WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE).as_bool();
            let _ = DestroyWindow(hwnd);

            assert!(got_command);
            assert_eq!(command.wParam.0, SC_CLOSE as usize);
            assert!(!got_direct);
            assert!(still_visible);
            assert!(!got_hidden);
        }
    }

    /// Live check on this PC (run with --ignored): counts only, never titles
    /// or program names.
    #[test]
    #[ignore]
    fn live_windows_group_into_buttons() {
        let all = enum_tasks();
        let mut t = TaskList::new();
        for w in all.clone() {
            t.upsert(w);
        }
        let with_id = all.iter().filter(|w| w.aumid.is_some()).count();
        let with_exe = all.iter().filter(|w| !w.exe.is_empty()).count();
        println!("windows {} (app id {with_id}, program {with_exe}), buttons {}", all.len(), t.groups().len());
        assert!(!all.is_empty());

        // Windows' own packaged shell processes always run: their windows
        // must report an app id through the process lookup.
        unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
            // SAFETY: lp is the &mut usize passed below, alive for the call.
            let n = unsafe { &mut *(lp.0 as *mut usize) };
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if process_aumid(pid).is_some() {
                *n += 1;
            }
            BOOL(1)
        }
        let mut packaged = 0usize;
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut packaged as *mut usize as isize));
        }
        println!("top-level windows of packaged apps: {packaged}");
        assert!(packaged > 0);
    }

    #[test]
    fn a_process_that_cannot_be_opened_has_no_app_id() {
        // Deskmate itself has a package identity on the owner's PC (for
        // notifications), so only processes that can't be opened are
        // certain to have none.
        assert_eq!(process_aumid(0), None);
        assert_eq!(process_aumid(u32::MAX), None);
    }

    #[test]
    fn live_foreground_overrides_stale_shell_hook_unless_ours_is_open() {
        assert_eq!(effective_active(Some(1), Some(2), false), Some(2));
        assert_eq!(effective_active(Some(1), None, false), None);
        assert_eq!(effective_active(Some(1), Some(99), true), Some(1));
    }
}
