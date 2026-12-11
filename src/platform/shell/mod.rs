//! Windows Shell lookup and navigation shared by desktop features.

pub(crate) mod icons;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SHGetIDListFromObject, SHOpenFolderAndSelectItems, SIGDN_NORMALDISPLAY};
use windows::core::{HSTRING, Result};

use crate::log;

const MAX_APP_ID: usize = 512;

/// Whether an app id is safe to look up and open. Any program can set its
/// window's app id, so ids with quotes, control characters or the like are
/// refused rather than passed on.
pub(crate) fn valid_app_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_APP_ID && id.trim() == id && !id.chars().any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '*' | '?' | '/' | '%'))
}

/// Whether the shell can still find an entry (an uninstalled app's pin
/// can't be found).
pub(crate) fn opens(entry: &str) -> bool {
    let item: Result<IShellItem> = unsafe { SHCreateItemFromParsingName(&HSTRING::from(entry), None) };
    item.is_ok()
}

/// An app's name as Start shows it.
pub(crate) fn shell_name(source: &str) -> Option<String> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(source), None).ok()?;
        let p = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty())
    }
}

/// Opens the folder `path` is in, with it selected.
pub(crate) fn show_in_folder(path: &str) {
    let shown = || -> Result<()> {
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
            let list = SHGetIDListFromObject(&item)?;
            let done = SHOpenFolderAndSelectItems(list, None, 0);
            CoTaskMemFree(Some(list as *const _));
            done
        }
    };
    if let Err(e) = shown() {
        log::debug(&format!("showing a file in its folder failed: {e}"));
    }
}
