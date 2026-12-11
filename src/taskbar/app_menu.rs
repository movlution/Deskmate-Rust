//! App-specific dock shortcuts and Windows' per-app recent destinations.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::Win32::UI::Shell::{ADLT_RECENT, ApplicationDocumentLists, IApplicationDocumentLists, IShellItem, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL};
use windows::core::{HSTRING, PWSTR, w};

pub(super) const MAX_RECENT: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Profile {
    Chrome,
    Edge,
    Firefox,
    Brave,
    Explorer,
}

impl Profile {
    pub(super) fn for_app(exe: &str, id: Option<&str>) -> Option<Self> {
        let path = Path::new(exe);
        if !path.is_absolute() || exe.chars().any(char::is_control) {
            return None;
        }
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        let id = id.unwrap_or("").to_ascii_lowercase();
        let matches_id = |prefix: &str| id.is_empty() || id == prefix || id.starts_with(&format!("{prefix}."));
        match name.as_str() {
            "chrome.exe" if matches_id("chrome") && !id.contains("._crx_") => Some(Self::Chrome),
            "msedge.exe" if (matches_id("msedge") || matches_id("microsoft.msedge")) && !id.contains("._crx_") => Some(Self::Edge),
            "firefox.exe" if id.is_empty() || id.starts_with("firefox") || id.starts_with("mozilla.firefox") => Some(Self::Firefox),
            "brave.exe" if (matches_id("brave") || matches_id("bravesoftware.brave")) && !id.contains("._crx_") => Some(Self::Brave),
            "explorer.exe" if id.is_empty() || id == "microsoft.windows.explorer" => Some(Self::Explorer),
            _ => None,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Chrome => "Google Chrome",
            Self::Edge => "Microsoft Edge",
            Self::Firefox => "Mozilla Firefox",
            Self::Brave => "Brave",
            Self::Explorer => k!("File Explorer"),
        }
    }

    pub(super) fn browser_actions(self) -> Option<[(&'static str, &'static str); 2]> {
        let private = match self {
            Self::Chrome | Self::Brave => (k!("New incognito window"), "--incognito --new-window"),
            Self::Edge => (k!("New InPrivate window"), "--inprivate --new-window"),
            Self::Firefox => (k!("New private window"), "-private-window about:blank"),
            Self::Explorer => return None,
        };
        Some([(k!("New window"), if self == Self::Firefox { "-new-window about:blank" } else { "--new-window" }), private])
    }
}

pub(super) fn launch_browser(exe: String, args: &'static str) {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let _ = std::thread::Builder::new().name("dock-app-action".into()).spawn(move || {
        let result = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(exe), &HSTRING::from(args), None, SW_SHOWNORMAL) };
        if result.0 as isize <= 32 {
            crate::log::debug("taskbar: browser shortcut failed");
        }
    });
}

#[derive(Debug)]
pub(super) struct Recent {
    pub label: String,
    pub path: String,
}

pub(super) fn recent_async(id: String) -> Receiver<Vec<Recent>> {
    let (tx, rx) = mpsc::sync_channel(1);
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::AcqRel) {
        return rx;
    }
    if std::thread::Builder::new()
        .name("dock-recent".into())
        .spawn(move || {
            let items = recent(&id).unwrap_or_default();
            BUSY.store(false, Ordering::Release);
            let _ = tx.send(items);
        })
        .is_err()
    {
        BUSY.store(false, Ordering::Release);
    }
    rx
}

struct Sta;
impl Drop for Sta {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn shell_string(ptr: PWSTR) -> Option<String> {
    if ptr.0.is_null() {
        return None;
    }
    unsafe {
        let value = ptr.to_string().ok();
        CoTaskMemFree(Some(ptr.0.cast()));
        value
    }
}

fn recent(id: &str) -> Option<Vec<Recent>> {
    use crate::controls::registry::read_number;
    let explorer = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");
    let policy = w!(r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer");
    if !super::pins::valid_app_id(id) || read_number(explorer, w!("Start_TrackDocs")) == Some(0) || read_number(policy, w!("NoRecentDocsHistory")) == Some(1) {
        return None;
    }
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok().ok()?;
        let _sta = Sta;
        let list: IApplicationDocumentLists = CoCreateInstance(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER).ok()?;
        list.SetAppID(&HSTRING::from(id)).ok()?;
        let items: IObjectArray = list.GetList(ADLT_RECENT, 12).ok()?;
        let mut result: Vec<Recent> = Vec::new();
        for i in 0..items.GetCount().ok()?.min(12) {
            // Only filesystem destinations, not Shell links with command-line arguments.
            let Ok(item) = items.GetAt::<IShellItem>(i) else { continue };
            let Some(path) = item.GetDisplayName(SIGDN_FILESYSPATH).ok().and_then(shell_string) else { continue };
            if !Path::new(&path).is_absolute() || result.iter().any(|x| x.path.eq_ignore_ascii_case(&path)) {
                continue;
            }
            let Some(label) = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok().and_then(shell_string) else { continue };
            if !label.is_empty() {
                result.push(Recent { label, path });
            }
            if result.len() == MAX_RECENT {
                break;
            }
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_profiles_map_private_modes_without_matching_unrelated_windows() {
        let chrome = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let edge = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
        let private = |path, id| Profile::for_app(path, id).and_then(Profile::browser_actions).map(|a| a[1].1);
        assert_eq!(private(chrome, Some("Chrome")), Some("--incognito --new-window"));
        assert_eq!(private(edge, Some("MSEdge")), Some("--inprivate --new-window"));
        assert_eq!(private(chrome, Some("Chrome._crx_example")), None);
        assert_eq!(private(chrome, Some("WhatsAppDesktop_pkg!App")), None);
        assert_eq!(private("chrome.exe", None), None);
        assert_eq!(Profile::for_app(r"C:\Windows\explorer.exe", Some("Microsoft.Windows.Explorer")), Some(Profile::Explorer));
        assert_eq!(Profile::for_app(r"C:\Apps\WhatsApp.exe", None), None);
    }
}
