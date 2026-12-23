//! App-specific dock shortcuts and Windows' per-app recent destinations.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::Win32::UI::Shell::{ADLT_FREQUENT, ADLT_RECENT, ApplicationDocumentLists, IApplicationDocumentLists, IShellItem, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, ShellExecuteW};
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

/// Only documented Windows destination lists. Never execute embedded Shell tasks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind { Recent, Frequent }

impl ListKind {
    pub(super) fn title(self) -> &'static str {
        match self { Self::Recent => k!("Recent items"), Self::Frequent => k!("Frequent") }
    }
    pub(super) fn status(self, pending: bool) -> &'static str {
        match (self, pending) {
            (Self::Recent, true) => k!("Loading recent items..."),
            (Self::Recent, false) => k!("No recent items"),
            (Self::Frequent, true) => k!("Loading frequent items..."),
            (Self::Frequent, false) => k!("No frequent items"),
        }
    }
}

pub(super) fn recent_async(id: String, kind: ListKind) -> Receiver<Vec<Recent>> {
    let (tx, rx) = mpsc::sync_channel(1);
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::AcqRel) {
        return rx;
    }
    if std::thread::Builder::new()
        .name("dock-recent".into())
        .spawn(move || {
            let items = recent(&id, kind);
            BUSY.store(false, Ordering::Release);
            if let Some(items) = items {
                let _ = tx.send(items);
            }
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

fn recent(id: &str, kind: ListKind) -> Option<Vec<Recent>> {
    use crate::controls::registry::read_number;
    let explorer = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");
    let policy = w!(r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer");
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
    if !super::pins::valid_app_id(id) || read_number(explorer, w!("Start_TrackDocs")) == Some(0) || read_number(policy, w!("NoRecentDocsHistory")).is_some_and(|v| v != 0) {
        return Some(Vec::new());
    }
    // Machine policy can prohibit history even if the user preference permits it.
    let mut restriction = 0u32;
    let mut n = 4u32;
    let rc = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, policy, w!("NoRecentDocsHistory"), RRF_RT_REG_DWORD, None, Some((&mut restriction as *mut u32).cast()), Some(&mut n)) };
    match rc {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => {}
        ERROR_SUCCESS if restriction == 0 => {}
        _ => return Some(Vec::new()),
    }
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok().ok()?;
        let _sta = Sta;
        let list: IApplicationDocumentLists = CoCreateInstance(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER).ok()?;
        list.SetAppID(&HSTRING::from(id)).ok()?;
        let items: IObjectArray = list.GetList(match kind { ListKind::Recent => ADLT_RECENT, ListKind::Frequent => ADLT_FREQUENT }, 12).ok()?;
        let mut result: Vec<Recent> = Vec::new();
        for i in 0..items.GetCount().ok()?.min(12) {
            // Only filesystem destinations, not Shell links with command-line arguments.
            let Ok(item) = items.GetAt::<IShellItem>(i) else { continue };
            let Some(path) = item.GetDisplayName(SIGDN_FILESYSPATH).ok().and_then(shell_string) else { continue };
            if !destination_ok(&path) || result.iter().any(|x| x.path.eq_ignore_ascii_case(&path)) {
                continue;
            }
            // Keep Shell's friendly names for fixed local drives. For UNC, mapped
            // or removable storage use the path we already have without opening it.
            let local = path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic()
                && GetDriveTypeW(&HSTRING::from(format!(r"{}:\", path.as_bytes()[0] as char))) == 3;
            let label = local.then(|| item.GetDisplayName(SIGDN_NORMALDISPLAY).ok().and_then(shell_string)).flatten()
                .filter(|name| !name.is_empty()).unwrap_or_else(|| Path::new(&path).file_name().and_then(|s| s.to_str()).unwrap_or(&path).to_owned());
            result.push(Recent { label, path });
            if result.len() == MAX_RECENT {
                break;
            }
        }
        distinguish(&mut result);
        Some(result)
    }
}

/// Accept filesystem paths only, not device namespaces or malformed input.
fn destination_ok(path: &str) -> bool {
    use std::path::{Component, Prefix};
    !path.chars().any(char::is_control) && Path::new(path).is_absolute()
        && matches!(Path::new(path).components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(_, _) | Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(_, _)))
}

fn distinguish(rows: &mut [Recent]) {
    let labels: Vec<_> = rows.iter().map(|r| r.label.to_lowercase()).collect();
    for (i, row) in rows.iter_mut().enumerate() {
        if labels.iter().enumerate().any(|(j, l)| i != j && *l == labels[i]) {
            // Distinct full paths remain distinct even when their immediate folders share a name.
            row.label = row.path.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinations_are_filesystem_only_and_ambiguous_names_keep_both_paths() {
        for p in [r"C:\folder\plan.txt", r"\\host\share\plan.txt", r"\\?\C:\long\plan.txt"] { assert!(destination_ok(p)); }
        for p in ["https://example.test/", r"shell:AppsFolder\x", r"\\.\pipe\x", r"\\?\GLOBALROOT\x", "bad\nname", "relative.txt"] { assert!(!destination_ok(p)); }
        let mut rows = [Recent { label:"Plan.txt".into(),path:r"C:\A\Box\Plan.txt".into() },
            Recent { label:"plan.TXT".into(),path:r"C:\B\Box\plan.TXT".into() },
            Recent { label:"Only.txt".into(),path:r"C:\B\Only.txt".into() }];
        distinguish(&mut rows);
        assert_eq!(rows[0].label, rows[0].path);
        assert_eq!(rows[1].label, rows[1].path);
        assert_eq!(rows[2].label, "Only.txt");
        assert_ne!(ListKind::Recent.title(), ListKind::Frequent.title());
    }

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
