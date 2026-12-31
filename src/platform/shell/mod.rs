//! Windows Shell lookup, app activation, URI/path opening, known-folder
//! expansion, Explorer navigation, and `CF_HDROP` extraction shared by desktop
//! features.

pub(crate) mod icons;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CLSIDFromString, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoAllowSetForegroundWindow, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
use windows::Win32::UI::Shell::{
    AO_NONE, ApplicationActivationManager, BHID_EnumItems, DragQueryFileW, HDROP, IApplicationActivationManager, IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DEFAULT,
    SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST, SHCreateItemFromParsingName, SHELLEXECUTEINFOW, SHGetIDListFromObject, SHGetKnownFolderPath, SHOpenFolderAndSelectItems,
    SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, ShellExecuteExW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL};
use windows::core::{HSTRING, PCWSTR, PWSTR, Result, w};

use crate::log;

const MAX_APP_ID: usize = 512;
pub(crate) const APPS_FOLDER_SHELL: &str = "shell:AppsFolder\\";

/// `PKEY_Link_TargetParsingPath`: the program behind a Start entry.
const PKEY_LINK_TARGET: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25), pid: 2 };

/// What a shell entry opens.
#[derive(Clone, Debug, PartialEq)]
pub enum ShellTarget {
    /// An app id in the Applications folder.
    App(String),
    /// A program, shortcut or file path.
    Path(String),
}

/// A path's last part, and the folder it is in.
pub(crate) fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('\\').map_or((path, ""), |(dir, name)| (name, dir))
}

/// Parses a `shell:AppsFolder\<id>` entry vs an ordinary file/program path.
pub fn shell_target(entry: &str) -> ShellTarget {
    match entry.get(..APPS_FOLDER_SHELL.len()) {
        Some(head) if head.eq_ignore_ascii_case(APPS_FOLDER_SHELL) => ShellTarget::App(entry[APPS_FOLDER_SHELL.len()..].to_string()),
        _ => ShellTarget::Path(entry.to_string()),
    }
}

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

/// Reads a string the shell allocated, then frees it.
pub(crate) unsafe fn take_shell_string(p: PWSTR) -> Option<String> {
    let s = unsafe { p.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s.filter(|s| !s.is_empty())
}

/// An app's name as Start shows it.
pub(crate) fn shell_name(source: &str) -> Option<String> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(source), None).ok()?;
        let p = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        take_shell_string(p)
    }
}

/// Replaces a leading `{known folder GUID}` with its path when `resolve` knows it.
pub fn expand_known_folder(path: &str, mut resolve: impl FnMut(&str) -> Option<String>) -> String {
    if path.starts_with('{')
        && let Some(end) = path.find('}')
        && let Some(dir) = resolve(&path[..=end])
    {
        return format!("{dir}{}", &path[end + 1..]);
    }
    path.to_string()
}

/// A known folder's path from its `{GUID}`.
pub fn known_folder(guid: &str) -> Option<String> {
    unsafe {
        let id = CLSIDFromString(&HSTRING::from(guid)).ok()?;
        let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        take_shell_string(p)
    }
}

/// The program behind a desktop app known by its Applications-folder id.
pub fn program_of_app(id: &str) -> Option<String> {
    if !valid_app_id(id) {
        return None;
    }
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(format!("{APPS_FOLDER_SHELL}{id}")), None).ok()?;
        take_shell_string(item.GetString(&PKEY_LINK_TARGET).ok()?)
    }
}

/// Opens a Windows URI, settings page, flyout, or executable path via ShellExecuteW.
pub fn open_target(target: &str) {
    unsafe {
        // Another program shows the page: let it take foreground for this click.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL);
    }
}

/// Opens what the shell finds at `parsing` by invoking its PIDL directly so
/// nothing is ever parsed as a command line.
fn invoke_item(parsing: &str) -> bool {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let item: Result<IShellItem> = SHCreateItemFromParsingName(&HSTRING::from(parsing), None);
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

/// Reads a display name of `kind` from a Shell item, freeing its allocation.
fn item_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    unsafe { take_shell_string(item.GetDisplayName(kind).ok()?) }
}

/// Visit valid Applications-folder entries on the caller's COM thread.
/// Search needs errors, while best-effort consumers can keep a partial list.
pub(crate) fn visit_apps_folder(mut visit: impl FnMut(String, String)) -> Result<()> {
    unsafe {
        let folder: IShellItem = SHCreateItemFromParsingName(w!("shell:AppsFolder"), None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut next = [None];
            let mut got = 0;
            items.Next(&mut next, Some(&mut got))?;
            let Some(item) = next[0].take().filter(|_| got == 1) else { break };
            if let (Some(name), Some(id)) = (item_name(&item, SIGDN_NORMALDISPLAY), item_name(&item, SIGDN_PARENTRELATIVEPARSING))
                && valid_app_id(&id)
            {
                visit(name, id);
            }
        }
    }
    Ok(())
}

pub fn list_apps_folder() -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let _ = visit_apps_folder(|name, id| entries.push((name, id)));
    entries
}

/// Pure matcher: selects a visible `AppsFolder` app ID belonging to packaged
/// `family` (the `PackageFamilyName` before `!`). Prefers `!App` when multiple
/// entry points exist inside the same package.
pub fn match_apps_folder_by_family(entries: &[(String, String)], family: &str) -> Option<String> {
    let family = family.trim();
    if family.is_empty() {
        return None;
    }
    let mut matches: Vec<&str> = entries
        .iter()
        .map(|(_, id)| id.as_str())
        .filter(|id| id.split_once('!').is_some_and(|(f, _)| f.eq_ignore_ascii_case(family)))
        .collect();
    if matches.is_empty() {
        return None;
    }
    matches.sort_unstable_by_key(|id| id.to_ascii_lowercase());
    matches.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    if let Some(primary) = matches.iter().find(|id| id.split_once('!').is_some_and(|(_, app)| app.eq_ignore_ascii_case("App"))) {
        return Some((*primary).to_string());
    }
    Some(matches[0].to_string())
}

/// Pure matcher: returns the `AppsFolder` app ID whose display name matches
/// `display_name` (case-insensitive), ONLY when strictly unambiguous (exactly
/// one distinct app ID matches).
pub fn match_apps_folder_by_name(entries: &[(String, String)], display_name: &str) -> Option<String> {
    let want = display_name.trim();
    if want.len() < 2 {
        return None;
    }
    let mut found: Option<&str> = None;
    for (name, id) in entries {
        if name.trim().eq_ignore_ascii_case(want) {
            match found {
                None => found = Some(id.as_str()),
                Some(prev) if prev.eq_ignore_ascii_case(id) => {}
                Some(_) => return None,
            }
        }
    }
    found.map(str::to_string)
}

/// Finds a visible `shell:AppsFolder` entry for packaged `family` (resolving
/// background/headless `AppListEntry="none"` notification handlers to their
/// package's foreground application).
pub fn find_apps_folder_by_family(family: &str) -> Option<String> {
    if family.trim().is_empty() {
        return None;
    }
    match_apps_folder_by_family(&list_apps_folder(), family)
}

/// Finds the unique `shell:AppsFolder` app ID matching `display_name`.
pub fn find_apps_folder_by_name(display_name: &str) -> Option<String> {
    if display_name.trim().len() < 2 {
        return None;
    }
    match_apps_folder_by_name(&list_apps_folder(), display_name)
}

/// Activates an installed Windows app (packaged UWP/WinUI/MSIX or registered
/// desktop AUMID) via `IApplicationActivationManager::ActivateApplication`,
/// optionally passing opaque launch arguments.
pub fn activate_app_with_args(id: &str, args: Option<&str>) -> bool {
    if !valid_app_id(id) || args.is_some_and(|a| a.contains('\0')) {
        return false;
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let Ok(mgr) = CoCreateInstance::<_, IApplicationActivationManager>(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER) else {
            return false;
        };
        let _ = CoAllowSetForegroundWindow(&mgr, None);
        let args_h = args.filter(|a| !a.is_empty()).map(HSTRING::from);
        let args_ptr = args_h.as_ref().map_or(PCWSTR::null(), |s| PCWSTR(s.as_ptr()));
        match mgr.ActivateApplication(&HSTRING::from(id), args_ptr, AO_NONE) {
            Ok(pid) => {
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
                true
            }
            Err(_) => false,
        }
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

/// Opens an app by its id (packaged or desktop) from the Applications folder.
pub fn launch_app(id: &str) -> bool {
    if !valid_app_id(id) {
        return false;
    }
    invoke_item(&format!("{APPS_FOLDER_SHELL}{id}"))
        || activate_app_with_args(id, None)
        || (id.starts_with('{') && open_path(&expand_known_folder(id, known_folder)))
        || program_of_app(id).is_some_and(|p| open_path(&p))
}

/// Opens a shell entry (`shell:AppsFolder\<id>` or a file/program path).
pub fn launch(entry: &str) -> bool {
    let ok = match shell_target(entry) {
        ShellTarget::App(id) => launch_app(&id),
        ShellTarget::Path(p) => open_path(&p),
    };
    if !ok {
        log::debug("shell: an app or file failed to open");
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
/// Shell / COM activation never blocks the UI thread.
pub fn launch_async(primary: String, fallback: Option<String>) {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let spawned = std::thread::Builder::new().name("shell-launch".into()).spawn(move || {
        let _com = StaGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok() });
        if !launch(&primary)
            && let Some(fb) = fallback.filter(|s| !s.is_empty() && *s != primary)
        {
            launch(&fb);
        }
    });
    if let Err(e) = spawned {
        log::debug(&format!("shell launch thread failed: {e}"));
    }
}

/// Opens the folder `path` is in, with it selected.
pub(crate) fn show_in_folder(path: &str) -> bool {
    let shown = || -> Result<()> {
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
            let list = SHGetIDListFromObject(&item)?;
            let done = SHOpenFolderAndSelectItems(list, None, 0);
            CoTaskMemFree(Some(list as *const _));
            done
        }
    };
    shown().inspect_err(|e| log::debug(&format!("showing a file in its folder failed: {e}"))).is_ok()
}

/// The paths in a `CF_HDROP` handle.
pub fn files_in_hdrop(drop: HDROP) -> Vec<String> {
    unsafe {
        let n = DragQueryFileW(drop, u32::MAX, None);
        let one = |i: u32| {
            let len = DragQueryFileW(drop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(drop, i, Some(&mut buf));
            String::from_utf16_lossy(&buf[..len])
        };
        (0..n).map(one).collect()
    }
}

fn hdrop_format() -> FORMATETC {
    FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

/// Extracts `CF_HDROP` file paths from an OLE drag-and-drop `IDataObject`.
pub fn dropped_files(data: &IDataObject) -> Vec<String> {
    unsafe {
        let Ok(mut m) = data.GetData(&hdrop_format()) else { return Vec::new() };
        let files = files_in_hdrop(HDROP(m.u.hGlobal.0));
        ReleaseStgMedium(&mut m);
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_splits_into_name_and_folder() {
        assert_eq!(split_path("C:\\a\\b.txt"), ("b.txt", "C:\\a"));
        assert_eq!(split_path("b.txt"), ("b.txt", ""));
    }

    #[test]
    fn apps_folder_family_and_name_matchers_prefer_primary_and_reject_ambiguity() {
        let entries = vec![
            ("Sample App".into(), "Vendor.Sample_abc!Helper".into()),
            ("Sample App".into(), "Vendor.Sample_abc!App".into()),
            ("Duplicate Name".into(), "First.App".into()),
            ("Duplicate Name".into(), "Second.App".into()),
            ("Unique Tool".into(), r"{6D809377-6AF0-444B-8957-A3773F02200E}\Tool\tool.exe".into()),
        ];
        assert_eq!(match_apps_folder_by_family(&entries, "vendor.sample_abc"), Some("Vendor.Sample_abc!App".into()));
        assert_eq!(match_apps_folder_by_family(&entries, "Missing_123"), None);
        assert_eq!(match_apps_folder_by_name(&entries, "unique tool"), Some(r"{6D809377-6AF0-444B-8957-A3773F02200E}\Tool\tool.exe".into()));
        assert_eq!(match_apps_folder_by_name(&entries, "Duplicate Name"), None);
        assert_eq!(match_apps_folder_by_name(&entries, "x"), None);
    }
}
