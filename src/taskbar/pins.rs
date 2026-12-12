//! Pinned apps: imported once from Windows' own taskbar, then kept in the
//! config as paths or `shell:AppsFolder\<app id>` entries.

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CLSIDFromString, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoAllowSetForegroundWindow, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    AO_NONE, ApplicationActivationManager, IApplicationActivationManager, IShellItem, IShellItem2, IShellLinkW, KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST,
    SHCreateItemFromIDList, SHCreateItemFromParsingName, SHELLEXECUTEINFOW, SHGetIDListFromObject, SHGetKnownFolderPath, SIGDN_DESKTOPABSOLUTEPARSING, ShellExecuteExW,
    ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};

use super::tasks::{PinKeys, TaskWindow};
use super::winwatch::PKEY_APP_USER_MODEL_ID;
pub(super) use crate::platform::shell::valid_app_id;

/// The Applications folder's parsing prefix (`shell:AppsFolder`).
const APPS_FOLDER_PARSING: &str = "::{4234D49B-0245-4DF3-B780-3893943456E1}\\";
const APPS_FOLDER_SHELL: &str = "shell:AppsFolder\\";
/// Where Windows keeps its taskbar pins.
const TASKBAND: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Taskband");

/// Splits Windows' `Taskband\Favorites` value into its item lists:
/// repeated `[0x00][u32 LE length][item list]`, ending at `0xFF`. Stops at
/// any other marker or a length that runs past the end.
pub fn parse_favorites(blob: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while blob.get(i) == Some(&0x00) {
        let Some(len) = blob.get(i + 1..i + 5) else { break };
        let len = u32::from_le_bytes([len[0], len[1], len[2], len[3]]) as usize;
        let start = i + 5;
        let Some(item) = start.checked_add(len).and_then(|end| blob.get(start..end)) else { break };
        out.push(item);
        i = start + len;
    }
    out
}

/// `shell:AppsFolder\<id>` for an Applications-folder item, else `None`.
pub fn apps_folder_entry(parsing: &str) -> Option<String> {
    let head = parsing.get(..APPS_FOLDER_PARSING.len())?;
    let rest = &parsing[APPS_FOLDER_PARSING.len()..];
    (head.eq_ignore_ascii_case(APPS_FOLDER_PARSING) && !rest.is_empty()).then(|| format!("{APPS_FOLDER_SHELL}{rest}"))
}

/// The config entry for a pinned item from its parsing name and its parent
/// folder's. Store-app pins name only their app id, so their parent
/// (the Applications folder) is what tells them apart from paths.
pub fn pin_entry(parsing: &str, parent: Option<&str>) -> String {
    if let Some(e) = apps_folder_entry(parsing) {
        return e;
    }
    let in_apps = parent.is_some_and(|p| p.trim_end_matches('\\').eq_ignore_ascii_case(APPS_FOLDER_PARSING.trim_end_matches('\\')));
    if in_apps && !parsing.is_empty() { format!("{APPS_FOLDER_SHELL}{parsing}") } else { parsing.to_string() }
}

/// Replaces a leading `{known folder GUID}` with its path when `resolve`
/// knows it. Desktop apps in the Applications folder are named this way.
pub fn expand_known_folder(path: &str, mut resolve: impl FnMut(&str) -> Option<String>) -> String {
    if path.starts_with('{')
        && let Some(end) = path.find('}')
        && let Some(dir) = resolve(&path[..=end])
    {
        return format!("{dir}{}", &path[end + 1..]);
    }
    path.to_string()
}

/// What a pin entry opens.
#[derive(Clone, Debug, PartialEq)]
pub enum PinTarget {
    /// An app id in the Applications folder.
    App(String),
    /// A program, shortcut or file.
    Path(String),
}

pub fn pin_target(entry: &str) -> PinTarget {
    match entry.get(..APPS_FOLDER_SHELL.len()) {
        Some(head) if head.eq_ignore_ascii_case(APPS_FOLDER_SHELL) => PinTarget::App(entry[APPS_FOLDER_SHELL.len()..].to_string()),
        _ => PinTarget::Path(entry.to_string()),
    }
}

/// The pins with `entry` added at the end, unless it's already there (in
/// any case) or empty.
pub fn pinned_with(list: &[String], entry: &str) -> Vec<String> {
    let mut out = list.to_vec();
    if !entry.is_empty() && !list.iter().any(|e| e.eq_ignore_ascii_case(entry)) {
        out.push(entry.to_string());
    }
    out
}

/// The pins without the one in slot `index`.
pub fn pinned_without(list: &[String], index: usize) -> Vec<String> {
    list.iter().enumerate().filter(|(i, _)| *i != index).map(|(_, e)| e.clone()).collect()
}

/// Reads a string the shell allocated, then frees it.
unsafe fn take_shell_string(p: PWSTR) -> Option<String> {
    let s = unsafe { p.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s.filter(|s| !s.is_empty())
}

/// A known folder's path from its `{GUID}`.
pub fn known_folder(guid: &str) -> Option<String> {
    unsafe {
        let id = CLSIDFromString(&HSTRING::from(guid)).ok()?;
        let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        take_shell_string(p)
    }
}

fn read_favorites() -> Option<Vec<u8>> {
    let mut len = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, TASKBAND, w!("Favorites"), RRF_RT_REG_BINARY, None, None, Some(&mut len)) }.ok().ok()?;
    let mut buf = vec![0u8; len as usize];
    unsafe { RegGetValueW(HKEY_CURRENT_USER, TASKBAND, w!("Favorites"), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) }.ok().ok()?;
    buf.truncate(len as usize);
    Some(buf)
}

/// The entry for one pinned item list: an Applications-folder entry or a
/// file path.
fn item_entry(list: &[u8]) -> Option<String> {
    // A u16-aligned copy with spare zeros, so the list always ends.
    let mut buf = vec![0u16; list.len() / 2 + 2];
    unsafe { std::ptr::copy_nonoverlapping(list.as_ptr(), buf.as_mut_ptr().cast::<u8>(), list.len()) };
    let item: IShellItem = unsafe { SHCreateItemFromIDList(buf.as_ptr().cast::<ITEMIDLIST>()) }.ok()?;
    let name = unsafe { take_shell_string(item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok()?) }?;
    let parent = unsafe { item.GetParent() }.ok().and_then(|p| unsafe { take_shell_string(p.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok()?) });
    Some(pin_entry(&name, parent.as_deref()))
}

/// Windows' own taskbar pins, in its order.
/// Pins of apps that are no longer installed are left out.
pub fn import_windows_pins() -> Vec<String> {
    read_favorites().map(|blob| parse_favorites(&blob).into_iter().filter_map(item_entry).filter(|e| crate::platform::shell::opens(e)).collect()).unwrap_or_default()
}

/// A shortcut's target program and app id.
fn link_keys(path: &str) -> PinKeys {
    let read = || -> windows::core::Result<PinKeys> {
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.cast::<IPersistFile>()?.Load(&HSTRING::from(path), STGM_READ)?;
            let mut buf = [0u16; 1024];
            let exe = link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok().map(|_| {
                let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                String::from_utf16_lossy(&buf[..n])
            });
            let aumid = link.cast::<IPropertyStore>().ok().and_then(|s| s.GetValue(&PKEY_APP_USER_MODEL_ID).ok()).map(|v| v.to_string());
            Ok(PinKeys { aumid: aumid.filter(|s| !s.is_empty()), exe: exe.filter(|s| !s.is_empty()) })
        }
    };
    read().unwrap_or_else(|_| PinKeys { aumid: None, exe: Some(path.to_string()) })
}

/// What identifies a pin's windows.
pub fn keys_for(entry: &str) -> PinKeys {
    match pin_target(entry) {
        PinTarget::App(id) if id.starts_with('{') => PinKeys { aumid: None, exe: Some(expand_known_folder(&id, known_folder)) },
        PinTarget::App(id) => PinKeys { aumid: Some(id), exe: None },
        PinTarget::Path(p) if p.to_lowercase().ends_with(".lnk") => link_keys(&p),
        PinTarget::Path(p) => PinKeys { aumid: None, exe: Some(p) },
    }
}

/// `PKEY_Link_TargetParsingPath`: the program behind a Start entry.
const PKEY_LINK_TARGET: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25), pid: 2 };

/// The program of a desktop app known by its id.
pub fn program_of_app(id: &str) -> Option<String> {
    if !valid_app_id(id) {
        return None;
    }
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(format!("{APPS_FOLDER_SHELL}{id}")), None).ok()?;
        take_shell_string(item.GetString(&PKEY_LINK_TARGET).ok()?)
    }
}

/// Opens what the shell finds at `parsing` by invoking its item directly,
/// so nothing is ever parsed as a command line.
fn invoke_item(parsing: &str) -> bool {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let item: windows::core::Result<IShellItem> = SHCreateItemFromParsingName(&HSTRING::from(parsing), None);
        let Ok(item) = item else { return false };
        let Ok(pidl) = SHGetIDListFromObject(&item) else { return false };
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_FLAG_NO_UI,
            lpIDList: pidl.cast(),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let ok = ShellExecuteExW(&mut info).is_ok();
        CoTaskMemFree(Some(pidl as *const _));
        ok
    }
}

fn activate_app_id(id: &str) -> bool {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let Ok(mgr) = CoCreateInstance::<_, IApplicationActivationManager>(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER) else {
            return false;
        };
        let _ = CoAllowSetForegroundWindow(&mgr, None);
        mgr.ActivateApplication(&HSTRING::from(id), PCWSTR::null(), AO_NONE).is_ok()
    }
}

fn open_path(path: &str) -> bool {
    if path.chars().any(char::is_control) {
        return false;
    }
    if invoke_item(path) {
        return true;
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let h = ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL);
        (h.0 as isize) > 32
    }
}

/// Opens an app by its id (packaged or desktop) from the Applications
/// folder.
pub fn launch_app(id: &str) -> bool {
    if !valid_app_id(id) {
        return false;
    }
    invoke_item(&format!("{APPS_FOLDER_SHELL}{id}"))
        || activate_app_id(id)
        || (id.starts_with('{') && open_path(&expand_known_folder(id, known_folder)))
        || program_of_app(id).is_some_and(|p| open_path(&p))
}

/// Opens a pin (or a new window of an app). False when it couldn't.
pub fn launch(entry: &str) -> bool {
    let ok = match pin_target(entry) {
        PinTarget::App(id) => launch_app(&id),
        PinTarget::Path(p) => open_path(&p),
    };
    if !ok {
        crate::log::debug("taskbar: an app failed to open");
    }
    ok
}

struct StaGuard(bool);

impl Drop for StaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Opens `primary` (falling back to `fallback`) on an STA worker thread so
/// Shell / COM activation never blocks the dock UI thread.
pub fn launch_async(primary: String, fallback: Option<String>) {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let spawned = std::thread::Builder::new().name("dock-launch".into()).spawn(move || {
        let _com = StaGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok() });
        if !launch(&primary)
            && let Some(fb) = fallback.filter(|s| !s.is_empty() && *s != primary)
        {
            launch(&fb);
        }
    });
    if let Err(e) = spawned {
        crate::log::debug(&format!("dock launch thread failed: {e}"));
    }
}

/// The pin entry for a running window's app: its app id when it has a
/// sound one, else its program.
pub fn entry_for_window(w: &TaskWindow) -> String {
    match w.aumid.as_deref() {
        Some(id) if valid_app_id(id) => format!("{APPS_FOLDER_SHELL}{id}"),
        _ => w.exe.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favorites_blob_splits_into_item_lists_and_stops_at_the_end_mark() {
        let blob = [0u8, 2, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0xFF, 0, 9];
        assert_eq!(parse_favorites(&blob), vec![&[0u8, 0][..], &[1u8, 0, 0][..]]);
    }

    #[test]
    fn truncated_favorites_blob_is_read_safely() {
        assert!(parse_favorites(&[0, 200, 0, 0, 0, 1, 2]).is_empty());
        assert!(parse_favorites(&[]).is_empty());
        assert!(parse_favorites(&[0, 1]).is_empty());
        // A marker that isn't 0x00 ends the list too.
        assert_eq!(parse_favorites(&[0, 1, 0, 0, 0, 7, 5, 1, 0, 0, 0, 8]), vec![&[7u8][..]]);
    }

    #[test]
    fn apps_folder_items_become_shell_entries() {
        assert_eq!(
            apps_folder_entry("::{4234d49b-0245-4df3-b780-3893943456e1}\\Microsoft.WindowsStore_8wekyb3d8bbwe!App"),
            Some("shell:AppsFolder\\Microsoft.WindowsStore_8wekyb3d8bbwe!App".into())
        );
        assert_eq!(apps_folder_entry("C:\\x.lnk"), None);
    }

    #[test]
    fn store_app_pins_named_by_their_bare_id_become_shell_entries() {
        let apps = Some("::{4234D49B-0245-4DF3-B780-3893943456E1}");
        assert_eq!(pin_entry("Pkg.Name_abc123!App", apps), "shell:AppsFolder\\Pkg.Name_abc123!App");
        assert_eq!(pin_entry("::{4234d49b-0245-4df3-b780-3893943456e1}\\Pkg!App", None), "shell:AppsFolder\\Pkg!App");
        assert_eq!(pin_entry("C:\\a\\b.lnk", Some("C:\\a")), "C:\\a\\b.lnk");
        assert_eq!(pin_entry("C:\\a\\b.exe", None), "C:\\a\\b.exe");
    }

    #[test]
    fn known_folder_prefix_is_expanded() {
        let r = |g: &str| (g == "{6D809377-6AF0-444B-8957-A3773F02200E}").then(|| "C:\\Program Files".to_string());
        assert_eq!(expand_known_folder("{6D809377-6AF0-444B-8957-A3773F02200E}\\Steam\\steam.exe", r), "C:\\Program Files\\Steam\\steam.exe");
        assert_eq!(expand_known_folder("D:\\a.exe", r), "D:\\a.exe");
        // An unknown folder is left as it was.
        assert_eq!(expand_known_folder("{00000000-0000-0000-0000-000000000000}\\a.exe", r), "{00000000-0000-0000-0000-000000000000}\\a.exe");
    }

    /// Live check on this PC (run with --ignored): counts only, never app
    /// names or paths.
    #[test]
    #[ignore]
    fn live_windows_pins_import_and_resolve() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let blob = read_favorites().unwrap_or_default();
        let lists = parse_favorites(&blob).len();
        let list = import_windows_pins();
        let apps = list.iter().filter(|e| matches!(pin_target(e), PinTarget::App(_))).count();
        let links = list.iter().filter(|e| e.to_lowercase().ends_with(".lnk")).count();
        let keys: Vec<PinKeys> = list.iter().map(|e| keys_for(e)).collect();
        let ids = keys.iter().filter(|k| k.aumid.is_some()).count();
        let exes = keys.iter().filter(|k| k.exe.as_deref().is_some_and(|e| std::path::Path::new(e).exists())).count();
        let none = keys.iter().filter(|k| k.aumid.is_none() && k.exe.is_none()).count();
        println!(
            "blob {} bytes, end mark {}, item lists {lists}, pins {} (apps {apps}, shortcuts {links}), keys: app id {ids}, existing program {exes}, nothing {none}",
            blob.len(),
            blob.last() == Some(&0xFF),
            list.len()
        );
        // An uninstalled app's pin can linger in Windows' list; it's skipped.
        assert!(list.len() <= lists);
        let opens = list.iter().filter(|e| crate::platform::shell::opens(e)).count();
        println!("pins that open something: {opens} of {}", list.len());
        assert_eq!(opens, list.len(), "every imported pin opens something");
        assert_eq!(none, 0);
    }

    #[test]
    fn pinning_adds_once_and_unpinning_removes_by_slot() {
        let list = vec!["E:\\a.exe".to_string(), "shell:AppsFolder\\Pkg!App".to_string()];
        assert_eq!(pinned_with(&list, "E:\\c.exe"), vec!["E:\\a.exe", "shell:AppsFolder\\Pkg!App", "E:\\c.exe"]);
        assert_eq!(pinned_with(&list, "SHELL:APPSFOLDER\\pkg!app"), list);
        assert_eq!(pinned_with(&list, ""), list);
        assert_eq!(pinned_without(&list, 0), vec!["shell:AppsFolder\\Pkg!App"]);
        assert_eq!(pinned_without(&list, 5), list);
    }

    #[test]
    fn app_ids_from_windows_are_checked_before_use() {
        assert!(valid_app_id("Microsoft.WindowsStore_8wekyb3d8bbwe!App"));
        assert!(valid_app_id("{6D809377-6AF0-444B-8957-A3773F02200E}\\Steam\\steam.exe"));
        assert!(valid_app_id("Chrome"));
        assert!(!valid_app_id(""));
        assert!(!valid_app_id("a!b\" /root,C:\\x"));
        assert!(!valid_app_id("a!b\nc"));
        assert!(!valid_app_id(&"a".repeat(600)));
        let w = |id: &str| TaskWindow { hwnd: 1, title: String::new(), aumid: Some(id.into()), exe: "C:\\p.exe".into() };
        assert_eq!(entry_for_window(&w("Pkg!App")), "shell:AppsFolder\\Pkg!App");
        assert_eq!(entry_for_window(&w("x\" /select,C:\\y")), "C:\\p.exe");
    }

    #[test]
    fn pin_entries_name_an_app_or_a_path() {
        assert_eq!(pin_target("SHELL:AppsFolder\\Pkg!App"), PinTarget::App("Pkg!App".into()));
        assert_eq!(pin_target("E:\\x.exe"), PinTarget::Path("E:\\x.exe".into()));
    }
}
