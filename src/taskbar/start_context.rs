//! Native Windows commands for a Start app, with an explicit dock pin action.

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Shell::{BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, GCS_VERBW, IContextMenu, IContextMenu2, IContextMenu3, IShellItem, SHCreateItemFromParsingName};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DeleteMenu, DestroyMenu, GetMenuItemCount, GetMenuItemID, GetSubMenu, HMENU, MF_BYPOSITION, MF_SEPARATOR, MF_STRING, SW_SHOWNORMAL,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
};
use windows::core::{HSTRING, Interface, PCSTR, PSTR};

use crate::i18n::tr;

const FIRST: u32 = 1;
const LAST: u32 = 0x3FFF;
const OPEN: u32 = 0x4000;
const DOCK_PIN: u32 = 0x4001;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Dismissed,
    Open,
    DockPin,
    Native,
}

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<(isize, IContextMenu)>> = const { RefCell::new(None) };
}

struct Tracking;
impl Drop for Tracking {
    fn drop(&mut self) {
        ACTIVE.with_borrow_mut(|m| *m = None);
    }
}

pub(super) fn on_menu_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if !matches!(msg, WM_DRAWITEM | WM_INITMENUPOPUP | WM_MEASUREITEM | WM_MENUCHAR) {
        return None;
    }
    let active = ACTIVE.with_borrow(|a| a.as_ref().filter(|(h, _)| *h == hwnd.0 as isize).map(|(_, m)| m.clone()))?;
    let mut result = LRESULT(0);
    if let Ok(handler) = active.cast::<IContextMenu3>() {
        if unsafe { handler.HandleMenuMsg2(msg, wp, lp, Some(&mut result)) }.is_ok() {
            return Some(result);
        }
    } else if msg != WM_MENUCHAR
        && let Ok(handler) = active.cast::<IContextMenu2>()
        && unsafe { handler.HandleMenuMsg(msg, wp, lp) }.is_ok()
    {
        return Some(result);
    }
    None
}

fn shell_menu(id: &str) -> Option<IContextMenu> {
    if !super::pins::valid_app_id(id) {
        return None;
    }
    let name = HSTRING::from(format!(r"shell:AppsFolder\{id}"));
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&name, None).ok()?;
        item.BindToHandler(None, &BHID_SFUIObject).ok()
    }
}

fn replaces_taskbar_verb(verb: &str) -> bool {
    matches!(verb.to_ascii_lowercase().as_str(), "taskbarpin" | "taskbarunpin" | "pintotaskbar" | "unpintaskbar" | "unpinfromtaskbar")
}

fn strip_native_taskbar_pins(h: HMENU, shell: &IContextMenu, depth: u8) {
    if depth > 4 {
        return;
    }
    unsafe {
        for pos in (0..GetMenuItemCount(Some(h))).rev() {
            let sub = GetSubMenu(h, pos);
            if !sub.is_invalid() {
                strip_native_taskbar_pins(sub, shell, depth + 1);
            }
            let cmd = GetMenuItemID(h, pos);
            if !(FIRST..=LAST).contains(&cmd) {
                continue;
            }
            let mut verb = [0u16; 96];
            if shell.GetCommandString((cmd - FIRST) as usize, GCS_VERBW, None, PSTR(verb.as_mut_ptr().cast()), verb.len() as u32).is_ok() {
                let end = verb.iter().position(|c| *c == 0).unwrap_or(verb.len());
                if replaces_taskbar_verb(&String::from_utf16_lossy(&verb[..end])) {
                    let _ = DeleteMenu(h, pos as u32, MF_BYPOSITION);
                }
            }
        }
    }
}

pub(super) fn show(hwnd: HWND, at: POINT, id: &str, pinned: bool) -> Choice {
    if !super::pins::valid_app_id(id) || ACTIVE.with_borrow(Option::is_some) {
        return Choice::Dismissed;
    }
    let Ok(h) = (unsafe { CreatePopupMenu() }) else { return Choice::Dismissed };
    let menu = Menu(h);
    let shell = shell_menu(id);
    let count = shell
        .as_ref()
        .and_then(|s| {
            let hr = unsafe { s.QueryContextMenu(menu.0, 0, FIRST, LAST, CMF_NORMAL) };
            hr.is_ok().then_some((hr.0 as u32 & 0xFFFF).min(LAST - FIRST + 1))
        })
        .unwrap_or(0);
    if let Some(s) = shell.as_ref().filter(|_| count > 0) {
        strip_native_taskbar_pins(h, s, 0);
    } else {
        let _ = unsafe { AppendMenuW(h, MF_STRING, OPEN as usize, &HSTRING::from(tr("Open"))) };
    }
    if unsafe { GetMenuItemCount(Some(h)) } > 0 {
        let _ = unsafe { AppendMenuW(h, MF_SEPARATOR, 0, None) };
    }
    let label = if pinned { tr("Unpin from taskbar") } else { tr("Pin to taskbar") };
    let _ = unsafe { AppendMenuW(h, MF_STRING, DOCK_PIN as usize, &HSTRING::from(label)) };
    ACTIVE.with_borrow_mut(|entry| *entry = shell.as_ref().filter(|_| count > 0).map(|s| (hwnd.0 as isize, s.clone())));
    let tracking = Tracking;
    let cmd = unsafe { TrackPopupMenu(h, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, hwnd, None) }.0 as u32;
    drop(tracking);
    match cmd {
        OPEN => Choice::Open,
        DOCK_PIN => Choice::DockPin,
        cmd if cmd >= FIRST && cmd - FIRST < count => {
            let Some(s) = shell else { return Choice::Dismissed };
            let invoke = CMINVOKECOMMANDINFO {
                cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                hwnd,
                lpVerb: PCSTR((cmd - FIRST) as usize as *const u8),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            match unsafe { s.InvokeCommand(&invoke) } {
                Ok(()) => Choice::Native,
                Err(e) => {
                    crate::log::debug(&format!("Start app command failed: {e}"));
                    Choice::Dismissed
                }
            }
        }
        _ => Choice::Dismissed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_pin_substitutes_only_taskbar_verbs() {
        assert!(replaces_taskbar_verb("TaskbarPin"));
        assert!(replaces_taskbar_verb("unpinFromTaskbar"));
        assert!(!replaces_taskbar_verb("PinToStartScreen"));
        assert!(!replaces_taskbar_verb("runas"));
        assert!(!replaces_taskbar_verb("uninstall"));
        assert!(shell_menu("invalid/app").is_none());
    }

    #[test]
    #[ignore = "queries this Windows install's app menu without showing or running it"]
    fn windows_supplies_commands_for_installed_start_apps() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.unwrap();
        let candidates = [
            "Microsoft.Windows.Explorer",
            "{6D809377-6AF0-444B-8957-A3773F02200E}\\PDF-XChange\\PDF Editor\\PXCEditor.exe",
            "Microsoft.Paint_8wekyb3d8bbwe!App",
            "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
        ];
        let mut working = 0;
        for id in candidates {
            let Some(s) = shell_menu(id) else { continue };
            let h = Menu(unsafe { CreatePopupMenu() }.unwrap());
            if unsafe { s.QueryContextMenu(h.0, 0, FIRST, LAST, CMF_NORMAL) }.is_ok() && unsafe { GetMenuItemCount(Some(h.0)) } > 0 {
                working += 1;
                println!("{id}: native menu");
            }
        }
        unsafe { CoUninitialize() };
        assert!(working > 0);
    }
}
