//! Notification-area (tray) icon and its right-click menu.

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, LoadIconW, MF_SEPARATOR, MF_STRING, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu,
};
use windows::core::{HSTRING, PCWSTR};

use crate::i18n::tr;
use crate::events::WM_APP_TRAY;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrayCommand {
    OpenSettings,
    OpenTaskManager,
    TogglePause,
    Restart,
    Quit,
    /// Turn our taskbar off and give Windows' back.
    ShowWindowsTaskbar,
    /// Put the fetched update in place.
    Update,
}

const ID_SETTINGS: u32 = 1;
const ID_PAUSE: u32 = 2;
const ID_RESTART: u32 = 3;
const ID_QUIT: u32 = 4;
const ID_SHOW_TASKBAR: u32 = 5;
const ID_UPDATE: u32 = 6;
const ID_TASKMGR: u32 = 7;
/// A separator line in `menu_items`.
const SEPARATOR: u32 = 0;

/// The menu's entries, top to bottom: (command id, label); id 0 is a
/// separator. "Show Windows taskbar" appears only while our bar replaces it,
/// "Install update" only when there is one.
pub fn menu_items(paused: bool, taskbar: bool, update: bool) -> Vec<(u32, &'static str)> {
    let mut items = if update { vec![(ID_UPDATE, tr("Install update")), (SEPARATOR, "")] } else { Vec::new() };
    items.extend([(ID_SETTINGS, tr("Settings")), (ID_TASKMGR, tr("Task Manager")), (ID_PAUSE, if paused { tr("Show notch") } else { tr("Pause notch") })]);
    if taskbar {
        items.push((ID_SHOW_TASKBAR, tr("Show Windows taskbar")));
    }
    items.extend([(SEPARATOR, ""), (ID_RESTART, tr("Restart")), (ID_QUIT, tr("Quit"))]);
    items
}

pub struct Tray {
    hwnd: HWND,
    shown: bool,
}

impl Tray {
    /// Adds the icon, unless it is to be hidden.
    pub fn add(hwnd: HWND, shown: bool) -> Tray {
        let tray = Tray { hwnd, shown };
        tray.readd();
        tray
    }

    /// Shows or hides the icon (`[general] show_tray_icon`).
    pub fn set_shown(&mut self, shown: bool) {
        if shown == self.shown {
            return;
        }
        self.shown = shown;
        if shown {
            self.readd();
        } else {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
            }
        }
    }

    /// Call again after Explorer restarts (`TaskbarCreated`).
    pub fn readd(&self) {
        if !self.shown {
            return;
        }
        unsafe {
            let mut nid = self.data();
            nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            nid.uCallbackMessage = WM_APP_TRAY;
            // Icon resource 1 from res/app.rc.
            if let Ok(inst) = GetModuleHandleW(None) {
                nid.hIcon = LoadIconW(Some(inst.into()), PCWSTR(1 as _)).unwrap_or_default();
            }
            let tip: Vec<u16> = "Deskmate".encode_utf16().collect();
            nid.szTip[..tip.len()].copy_from_slice(&tip);
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.hwnd, uID: 1, ..Default::default() }
    }

    /// Shows the menu at the cursor and returns the chosen command.
    /// `taskbar`: our bar is replacing Windows' (offers to undo that);
    /// `update`: one can be installed.
    pub fn show_menu(&self, paused: bool, taskbar: bool, update: bool) -> Option<TrayCommand> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for (id, label) in menu_items(paused, taskbar, update) {
                if id == SEPARATOR {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                } else {
                    let _ = AppendMenuW(menu, MF_STRING, id as usize, &HSTRING::from(label));
                }
            }

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            // Required so the menu closes when clicking elsewhere (documented quirk).
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, self.hwnd, None);
            let _ = DestroyMenu(menu);
            match cmd.0 as u32 {
                ID_SETTINGS => Some(TrayCommand::OpenSettings),
                ID_TASKMGR => Some(TrayCommand::OpenTaskManager),
                ID_PAUSE => Some(TrayCommand::TogglePause),
                ID_RESTART => Some(TrayCommand::Restart),
                ID_QUIT => Some(TrayCommand::Quit),
                ID_SHOW_TASKBAR => Some(TrayCommand::ShowWindowsTaskbar),
                ID_UPDATE => Some(TrayCommand::Update),
                _ => None,
            }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_menu_offers_show_windows_taskbar_only_with_the_bar_on() {
        assert!(menu_items(false, true, false).iter().any(|(_, s)| *s == "Show Windows taskbar"));
        assert!(!menu_items(false, false, false).iter().any(|(_, s)| *s == "Show Windows taskbar"));
        assert!(menu_items(true, false, false).iter().any(|(_, s)| *s == "Show notch"));
        let has = |update| menu_items(false, false, update).iter().any(|(_, s)| *s == "Install update");
        assert!(has(true) && !has(false));
    }
}
