//! Startup apps enumeration and Windows-compatible enable/disable toggling
//! through `StartupApproved` registry keys and Startup folders.

use std::path::Path;

use super::endtask::ActionFeedback;
use crate::i18n::{tr, trf};
use crate::platform::process::{file_company, file_description, split_command_line};
use crate::platform::registry::{self, Hive};
use crate::platform::shell;

const HKCU_RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const HKLM_RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const HKLM_RUN32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";

const HKCU_APPROVED_RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const HKLM_APPROVED_RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const HKLM_APPROVED_RUN32: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run32";
const HKCU_APPROVED_FOLDER: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
const HKLM_APPROVED_FOLDER: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
const HKCU_UWP_STARTUP: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData";

const FOLDERID_STARTUP: &str = "{B97D20BB-F46A-4C97-BA10-5E3608430854}";
const FOLDERID_COMMON_STARTUP: &str = "{82A5EA35-D9CD-47C5-9629-E15D2F714E6E}";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum StartupSource {
    HkcuRun,
    HklmRun,
    HklmRun32,
    UserFolder,
    CommonFolder,
    PackagedApp,
}

impl StartupSource {
    pub fn label_key(self) -> &'static str {
        match self {
            StartupSource::HkcuRun => k!("Registry (User)"),
            StartupSource::HklmRun | StartupSource::HklmRun32 => k!("Registry (Machine)"),
            StartupSource::UserFolder => k!("Startup folder (User)"),
            StartupSource::CommonFolder => k!("Startup folder (All users)"),
            StartupSource::PackagedApp => k!("Store app"),
        }
    }

    pub fn is_machine_scope(self) -> bool {
        matches!(self, StartupSource::HklmRun | StartupSource::HklmRun32 | StartupSource::CommonFolder)
    }
}

#[derive(Clone, Debug)]
pub struct StartupItem {
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub command: String,
    pub exe_path: Option<String>,
    pub source: StartupSource,
    pub enabled: bool,
    pub disabled_by_policy: bool,
    #[allow(dead_code)]
    pub reg_key: String,
    pub reg_name: String,
    pub approval_key: String,
}

/// Windows treats byte 0 even (`0x02`, `0x06`, `0x00`) as enabled and odd (`0x03`, `0x01`) as disabled.
pub fn startup_approved_enabled(bytes: &[u8]) -> bool {
    bytes.first().is_none_or(|b| b % 2 == 0)
}

/// Builds a 12-byte `StartupApproved` value matching Windows Task Manager format.
pub fn make_startup_approved(enabled: bool, existing: Option<&[u8]>) -> [u8; 12] {
    let mut out = [0u8; 12];
    if let Some(prev) = existing {
        let copy = prev.len().min(12);
        out[..copy].copy_from_slice(&prev[..copy]);
    }
    out[0] = if enabled { 0x02 } else { 0x03 };
    if enabled {
        out[4..12].fill(0);
    }
    out
}

/// Packaged app `State` DWORD: `2` = enabled by user, `1` = disabled by user, `3` = disabled by policy.
pub fn uwp_state_enabled(state: u32) -> bool {
    state == 2
}

/// True when a packaged app startup task is locked off by policy (`State == 3`).
pub fn uwp_disabled_by_policy(state: u32) -> bool {
    state == 3
}

/// Extracts a usable executable path from a Run command line, if present.
pub fn extract_command_exe(cmd: &str) -> Option<String> {
    let (exe, _) = split_command_line(cmd)?;
    let lower = exe.to_ascii_lowercase();
    if lower.ends_with(".exe") || lower.ends_with(".lnk") || lower.ends_with(".bat") || lower.ends_with(".cmd") {
        Some(exe)
    } else {
        None
    }
}

/// Scans all standard Windows startup locations. Call off the UI thread.
pub fn scan_startup_apps() -> Vec<StartupItem> {
    let mut items = Vec::new();
    scan_run_key(Hive::Hkcu, HKCU_RUN, HKCU_APPROVED_RUN, StartupSource::HkcuRun, &mut items);
    scan_run_key(Hive::Hklm, HKLM_RUN, HKLM_APPROVED_RUN, StartupSource::HklmRun, &mut items);
    scan_run_key(Hive::Hklm, HKLM_RUN32, HKLM_APPROVED_RUN32, StartupSource::HklmRun32, &mut items);
    scan_folder(FOLDERID_STARTUP, Hive::Hkcu, HKCU_APPROVED_FOLDER, StartupSource::UserFolder, &mut items);
    scan_folder(FOLDERID_COMMON_STARTUP, Hive::Hklm, HKLM_APPROVED_FOLDER, StartupSource::CommonFolder, &mut items);
    scan_packaged_apps(&mut items);
    items.sort_by(|a, b| super::rows::name_order(&a.name, &b.name).then_with(|| a.id.cmp(&b.id)));
    items
}

fn scan_run_key(hive: Hive, run_key: &str, approval_key: &str, source: StartupSource, out: &mut Vec<StartupItem>) {
    for (val_name, cmd) in registry::enum_string_values(hive, run_key) {
        let enabled = registry::read_bytes(hive, approval_key, &val_name).is_none_or(|b| startup_approved_enabled(&b));
        let exe_path = extract_command_exe(&cmd);
        let desc = exe_path.as_deref().and_then(file_description);
        let publisher = exe_path.as_deref().and_then(file_company).unwrap_or_default();
        let name = desc.unwrap_or_else(|| val_name.clone());
        let id = format!("{source:?}:{val_name}");
        out.push(StartupItem {
            id,
            name,
            publisher,
            command: cmd,
            exe_path,
            source,
            enabled,
            disabled_by_policy: false,
            reg_key: run_key.to_string(),
            reg_name: val_name,
            approval_key: approval_key.to_string(),
        });
    }
}

fn scan_folder(folder_guid: &str, hive: Hive, approval_key: &str, source: StartupSource, out: &mut Vec<StartupItem>) {
    let Some(dir) = shell::known_folder(folder_guid) else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if file_name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let full = path.to_string_lossy().to_string();
        let enabled = registry::read_bytes(hive, approval_key, file_name).is_none_or(|b| startup_approved_enabled(&b));
        let stem = Path::new(file_name).file_stem().and_then(|s| s.to_str()).unwrap_or(file_name).to_string();
        let publisher = file_company(&full).unwrap_or_default();
        out.push(StartupItem {
            id: format!("{source:?}:{file_name}"),
            name: stem,
            publisher,
            command: full.clone(),
            exe_path: Some(full),
            source,
            enabled,
            disabled_by_policy: false,
            reg_key: dir.clone(),
            reg_name: file_name.to_string(),
            approval_key: approval_key.to_string(),
        });
    }
}

fn scan_packaged_apps(out: &mut Vec<StartupItem>) {
    for pfn in registry::enum_subkeys(Hive::Hkcu, HKCU_UWP_STARTUP) {
        let base = format!(r"{HKCU_UWP_STARTUP}\{pfn}");
        for sub in registry::enum_subkeys(Hive::Hkcu, &base) {
            let full = format!(r"{base}\{sub}");
            let Some(state) = registry::read_dword(Hive::Hkcu, &full, "State") else { continue };
            let name = pfn.split('_').next().unwrap_or(&pfn).to_string();
            let publisher = registry::read_string(Hive::Hkcu, &full, "Publisher").unwrap_or_default();
            out.push(StartupItem {
                id: format!("uwp:{pfn}:{sub}"),
                name,
                publisher,
                command: sub.clone(),
                exe_path: None,
                source: StartupSource::PackagedApp,
                enabled: uwp_state_enabled(state),
                disabled_by_policy: uwp_disabled_by_policy(state),
                reg_key: full.clone(),
                reg_name: "State".to_string(),
                approval_key: full,
            });
        }
    }
}

/// Enables or disables a startup entry. Uses Store-safe `reg.exe` routing for HKCU
/// and elevates System32 `reg.exe` for HKLM entries when required.
pub fn set_startup_enabled(item: &StartupItem, enable: bool) -> ActionFeedback {
    if item.source == StartupSource::PackagedApp {
        if item.disabled_by_policy || registry::read_dword(Hive::Hkcu, &item.approval_key, "State").is_some_and(uwp_disabled_by_policy) {
            return ActionFeedback::Error(tr("Windows refused the change").into());
        }
        let val = if enable { 2u32 } else { 1u32 };
        return match registry::write_hkcu_number(&item.approval_key, "State", val) {
            Ok(()) => ActionFeedback::Success(if enable { trf("Enabled {}", &[&item.name]) } else { trf("Disabled {}", &[&item.name]) }),
            Err(e) => ActionFeedback::Error(tr(&e).to_string()),
        };
    }

    let hive = if item.source.is_machine_scope() { Hive::Hklm } else { Hive::Hkcu };
    let existing = registry::read_bytes(hive, &item.approval_key, &item.reg_name);
    let bytes = make_startup_approved(enable, existing.as_deref());
    let res = if hive == Hive::Hklm {
        registry::write_hklm_bytes_elevated(&item.approval_key, &item.reg_name, &bytes)
    } else {
        registry::write_hkcu_bytes(&item.approval_key, &item.reg_name, &bytes)
    };
    match res {
        Ok(()) => ActionFeedback::Success(if enable { trf("Enabled {}", &[&item.name]) } else { trf("Disabled {}", &[&item.name]) }),
        Err(e) => ActionFeedback::Error(tr(&e).to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_approved_parity_matches_windows_task_manager() {
        assert!(startup_approved_enabled(&[]));
        assert!(startup_approved_enabled(&[0x02, 0, 0, 0]));
        assert!(startup_approved_enabled(&[0x06, 0, 0, 0]));
        assert!(!startup_approved_enabled(&[0x03, 0, 0, 0]));
        assert!(!startup_approved_enabled(&[0x01, 0, 0, 0]));

        let disabled = make_startup_approved(false, None);
        assert_eq!(disabled[0], 0x03);
        assert!(!startup_approved_enabled(&disabled));

        let enabled = make_startup_approved(true, Some(&disabled));
        assert_eq!(enabled[0], 0x02);
        assert!(startup_approved_enabled(&enabled));
    }

    #[test]
    fn uwp_state_and_command_extraction_behave_accurately() {
        assert!(uwp_state_enabled(2));
        assert!(!uwp_state_enabled(1));
        assert!(!uwp_state_enabled(3));
        assert!(!uwp_state_enabled(0));
        assert!(uwp_disabled_by_policy(3));
        assert!(!uwp_disabled_by_policy(1));
        assert!(!uwp_disabled_by_policy(2));
        assert_eq!(extract_command_exe(r#""C:\Program Files\App\app.exe" --minimized"#), Some(r"C:\Program Files\App\app.exe".into()));
        assert_eq!(extract_command_exe("foo.exe"), Some("foo.exe".into()));
        assert_eq!(extract_command_exe("invalid"), None);
    }
}
