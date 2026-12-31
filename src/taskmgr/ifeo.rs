//! Official Windows Task Manager replacement via Image File Execution Options
//! (`HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe\Debugger`).
//!
//! Unlike user-mode `WH_KEYBOARD_LL` hooks alone, IFEO prevents Windows from
//! ever spawning `Taskmgr.exe` on `Ctrl+Shift+Esc`, `Ctrl+Alt+Del -> Task Manager`,
//! `Win+X -> T`, or `taskmgr`, redirecting every launch to an unpackaged
//! sibling launcher (`deskmate-taskmgr.exe --taskmgr`).
//!
//! A separate unpackaged launcher is required because `deskmate.exe` carries
//! the `Deskmate.Personal` sparse MSIX package identity (needed for Windows
//! notifications), and `kernelbase!CreateProcessInternalW` skips IFEO `Debugger`
//! redirection whenever the resolved debugger binary has an AppX package
//! identity (`BasepAppXExtension`). Patching the 8-byte manifest package name
//! from `Personal` to the unregistered `SetupApp` produces an unpackaged binary
//! (`APPMODEL_ERROR_NO_PACKAGE`) that `CreateProcessInternalW` always honors.

use std::io::Write;
use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows::core::HSTRING;

use crate::platform::process;
use crate::platform::registry::{self, Hive};

pub const IFEO_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe";
pub const DEBUGGER_VALUE: &str = "Debugger";
pub const REPLACE_ARG: &str = "--replace-taskmgr";
pub const RESTORE_ARG: &str = "--restore-taskmgr";
pub const LAUNCHER_EXE: &str = "deskmate-taskmgr.exe";

const MANIFEST_PREFIX: &[u8] = b"packageName=\"Deskmate.";
const MANIFEST_APP: &[u8; 8] = b"Personal";
const MANIFEST_UNPACKAGED: &[u8; 8] = b"SetupApp";

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SystemReplaceState {
    ActiveForUs,
    ActiveOther(String),
    Inactive,
}

fn norm_path(s: &str) -> String {
    s.trim().replace('/', "\\").to_ascii_lowercase()
}

/// True when `exe` is the unpackaged IFEO launcher (`deskmate-taskmgr.exe`).
pub fn is_launcher_exe(exe: &Path) -> bool {
    exe.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(LAUNCHER_EXE))
}

/// Sibling unpackaged launcher path for `exe`.
pub fn launcher_path(exe: &Path) -> Option<PathBuf> {
    if is_launcher_exe(exe) {
        return Some(exe.to_path_buf());
    }
    exe.parent().map(|d| d.join(LAUNCHER_EXE))
}

/// Replaces the single `packageName="Deskmate.(Personal|SetupApp)"` attribute
/// in a Deskmate PE/manifest buffer with the unregistered `SetupApp` name so
/// Windows treats the launcher as unpackaged.
pub fn unpackaged_launcher_bytes(program: &[u8]) -> Result<Vec<u8>, String> {
    let name_range = MANIFEST_PREFIX.len()..MANIFEST_PREFIX.len() + MANIFEST_APP.len();
    let is_name = |w: &[u8]| {
        w.starts_with(MANIFEST_PREFIX)
            && w.ends_with(b"\"")
            && (w[name_range.clone()] == *MANIFEST_APP || w[name_range.clone()] == *MANIFEST_UNPACKAGED)
    };
    let places: Vec<usize> = program
        .windows(name_range.end + 1)
        .enumerate()
        .filter(|(_, w)| is_name(w))
        .map(|(i, _)| i + name_range.start)
        .collect();
    let &[at] = &places[..] else {
        return Err(format!("Unexpected package manifest count in executable ({})", places.len()));
    };
    let mut out = program.to_vec();
    out[at..at + MANIFEST_UNPACKAGED.len()].copy_from_slice(MANIFEST_UNPACKAGED);
    Ok(out)
}

/// Atomically writes `deskmate-taskmgr.exe` beside `main_exe`.
pub fn write_launcher_from(main_exe: &Path) -> Result<PathBuf, String> {
    let dst = launcher_path(main_exe).ok_or_else(|| "No install folder for Task Manager launcher.".to_string())?;
    let bytes = std::fs::read(main_exe).map_err(|e| e.to_string())?;
    let out = unpackaged_launcher_bytes(&bytes)?;
    let tmp = dst.with_extension("tmp");
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&out)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    let src_w = HSTRING::from(tmp.as_path());
    let dst_w = HSTRING::from(dst.as_path());
    if let Err(e) = unsafe { MoveFileExW(&src_w, &dst_w, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(dst)
}

/// Refreshes `deskmate-taskmgr.exe` during upgrades when it already exists or
/// when Deskmate is currently registered in HKLM IFEO.
pub fn refresh_launcher_if_present(dir: &Path) {
    if crate::store::STORE {
        return;
    }
    let main_exe = dir.join("deskmate.exe");
    let dst = dir.join(LAUNCHER_EXE);
    if main_exe.is_file() && (dst.is_file() || is_installed_for_deskmate()) {
        let _ = write_launcher_from(&main_exe).inspect_err(|e| crate::log::debug(&format!("taskmgr ifeo launcher refresh failed: {e}")));
    }
}

/// Formats the IFEO `Debugger` command line using the unpackaged launcher.
pub fn format_debugger_cmd(exe: &Path) -> String {
    let target = launcher_path(exe).unwrap_or_else(|| exe.to_path_buf());
    format!("\"{}\" --taskmgr", target.display())
}

/// Refuses relative paths, non-`.exe` binaries, setup/uninstall copies, and the
/// unpackaged launcher itself.
pub fn is_valid_install_exe(exe: &Path) -> bool {
    if !exe.is_absolute() || is_launcher_exe(exe) {
        return false;
    }
    let ext_ok = exe.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !ext_ok {
        return false;
    }
    let Some(stem) = exe.file_stem().and_then(|s| s.to_str()) else { return false };
    let lower = stem.to_ascii_lowercase();
    !lower.contains("setup") && !lower.contains("uninstall")
}

/// True when `raw` points to Deskmate's IFEO launcher (or a legacy
/// `deskmate.exe` entry) invoked with `--taskmgr`.
pub fn is_deskmate_debugger(raw: &str) -> bool {
    let Some((exe, Some(args))) = process::split_command_line(raw) else {
        return false;
    };
    let name_ok = Path::new(&exe)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(LAUNCHER_EXE) || n.eq_ignore_ascii_case("deskmate.exe"));
    let has_flag = args.split_whitespace().any(|a| a == "--taskmgr");
    name_ok && has_flag
}

/// Classifies an existing IFEO `Debugger` string against `our_exe`'s unpackaged
/// launcher path. Legacy `deskmate.exe --taskmgr` entries report `ActiveOther`
/// so callers know they need to be re-applied to `deskmate-taskmgr.exe`.
pub fn classify_debugger(raw: Option<&str>, our_exe: &Path) -> SystemReplaceState {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return SystemReplaceState::Inactive;
    };
    if let Some((exe, Some(args))) = process::split_command_line(raw)
        && let Some(launcher) = launcher_path(our_exe)
    {
        let same_exe = norm_path(&exe) == norm_path(&launcher.to_string_lossy());
        let has_flag = args.split_whitespace().any(|a| a == "--taskmgr");
        if same_exe && has_flag {
            return SystemReplaceState::ActiveForUs;
        }
    }
    SystemReplaceState::ActiveOther(raw.to_string())
}

/// Reads the current HKLM IFEO Task Manager replacement status.
pub fn status() -> SystemReplaceState {
    let raw = registry::read_string(Hive::Hklm, IFEO_KEY, DEBUGGER_VALUE);
    let Ok(exe) = std::env::current_exe() else {
        return raw.map_or(SystemReplaceState::Inactive, SystemReplaceState::ActiveOther);
    };
    let state = classify_debugger(raw.as_deref(), &exe);
    if state == SystemReplaceState::ActiveForUs && !launcher_path(&exe).is_some_and(|p| p.is_file()) {
        return SystemReplaceState::Inactive;
    }
    state
}

/// True when HKLM IFEO currently redirects `taskmgr.exe` to Deskmate.
pub fn is_installed_for_deskmate() -> bool {
    registry::read_string(Hive::Hklm, IFEO_KEY, DEBUGGER_VALUE).is_some_and(|s| is_deskmate_debugger(&s))
}

/// Applies or removes the HKLM IFEO entry. Must run elevated (outside Store).
pub fn apply_elevated(enable: bool) -> Result<(), String> {
    if crate::store::STORE {
        return Err(k!("Not available in the Microsoft Store version.").into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if enable {
        if !is_valid_install_exe(&exe) {
            return Err(k!("Cannot register setup or temporary executable as Task Manager.").into());
        }
        let launcher = write_launcher_from(&exe)?;
        registry::write_hklm_string(IFEO_KEY, DEBUGGER_VALUE, &format_debugger_cmd(&launcher))
    } else {
        if let Some(cur) = registry::read_string(Hive::Hklm, IFEO_KEY, DEBUGGER_VALUE) {
            if !is_deskmate_debugger(&cur) {
                return Err(k!("Another program is set as Task Manager.").into());
            }
            registry::delete_hklm_value(IFEO_KEY, DEBUGGER_VALUE)?;
            registry::delete_hklm_key_if_empty(IFEO_KEY);
        }
        if let Some(p) = launcher_path(&exe) {
            let _ = std::fs::remove_file(p);
        }
        Ok(())
    }
}

/// Requests system-level IFEO activation or removal (elevating via UAC if needed)
/// and verifies the resulting HKLM state before returning `Ok(())`.
pub fn request_system_replace(enable: bool) -> Result<(), String> {
    if crate::store::STORE {
        return Err(k!("Not available in the Microsoft Store version.").into());
    }
    if process::is_current_elevated() {
        apply_elevated(enable)?;
    } else {
        process::run_self_elevated_wait(if enable { REPLACE_ARG } else { RESTORE_ARG })?;
    }
    let ok = if enable { status() == SystemReplaceState::ActiveForUs } else { !is_installed_for_deskmate() };
    if ok {
        Ok(())
    } else {
        Err(k!("Windows did not apply the Task Manager change.").into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_quoted_launcher_debugger_command() {
        assert_eq!(
            format_debugger_cmd(Path::new(r"E:\Apps\Deskmate\deskmate.exe")),
            r#""E:\Apps\Deskmate\deskmate-taskmgr.exe" --taskmgr"#
        );
        assert_eq!(
            format_debugger_cmd(Path::new(r"E:\Apps\Deskmate\deskmate-taskmgr.exe")),
            r#""E:\Apps\Deskmate\deskmate-taskmgr.exe" --taskmgr"#
        );
    }

    #[test]
    fn unpackaged_launcher_patches_manifest_idempotently() {
        let setup_manifest = include_bytes!("../../res/app.manifest");
        let patched_from_setup = unpackaged_launcher_bytes(setup_manifest).unwrap();
        let text = String::from_utf8(patched_from_setup.clone()).unwrap();
        assert!(text.contains(r#"packageName="Deskmate.SetupApp""#));
        assert!(!text.contains(r#"packageName="Deskmate.Personal""#));

        let personal_manifest = text.replace(r#"packageName="Deskmate.SetupApp""#, r#"packageName="Deskmate.Personal""#);
        let patched_from_personal = unpackaged_launcher_bytes(personal_manifest.as_bytes()).unwrap();
        assert_eq!(patched_from_personal, patched_from_setup);

        assert!(unpackaged_launcher_bytes(b"no manifest here").is_err());
        assert!(unpackaged_launcher_bytes(&[&patched_from_setup[..], &patched_from_setup[..]].concat()).is_err());
    }

    #[test]
    fn validates_install_exe_and_rejects_setup_relative_or_launcher() {
        assert!(is_valid_install_exe(Path::new(r"E:\PROJECT\Other\Deskmate-Rust\app\deskmate.exe")));
        assert!(!is_valid_install_exe(Path::new(r"E:\PROJECT\Other\Deskmate-Rust\app\deskmate-taskmgr.exe")));
        assert!(!is_valid_install_exe(Path::new(r"deskmate.exe")));
        assert!(!is_valid_install_exe(Path::new(r"E:\Downloads\Deskmate-Setup.exe")));
        assert!(!is_valid_install_exe(Path::new(r"E:\Temp\Deskmate-Uninstall.exe")));
        assert!(!is_valid_install_exe(Path::new(r"E:\Apps\deskmate.bin")));
    }

    #[test]
    fn detects_launcher_and_legacy_deskmate_without_touching_process_explorer() {
        assert!(is_deskmate_debugger(r#""E:\Apps\Deskmate\deskmate-taskmgr.exe" --taskmgr"#));
        assert!(is_deskmate_debugger(r#""E:\Apps\Deskmate\deskmate.exe" --taskmgr"#));
        assert!(is_deskmate_debugger(r#"E:\Deskmate\DESKMATE.EXE --taskmgr"#));
        assert!(!is_deskmate_debugger(r#""C:\Tools\procexp64.exe""#));
        assert!(!is_deskmate_debugger(r#""E:\Apps\Deskmate\deskmate-taskmgr.exe" --settings"#));
    }

    #[test]
    fn classifies_launcher_as_active_and_legacy_deskmate_as_other() {
        let ours = Path::new(r"E:\Apps\Deskmate\deskmate.exe");
        assert_eq!(classify_debugger(None, ours), SystemReplaceState::Inactive);
        assert_eq!(classify_debugger(Some("   "), ours), SystemReplaceState::Inactive);
        assert_eq!(
            classify_debugger(Some(r#""e:/apps/deskmate/DESKMATE-TASKMGR.EXE" --taskmgr"#), ours),
            SystemReplaceState::ActiveForUs
        );
        assert_eq!(
            classify_debugger(Some(r#""e:/apps/deskmate/DESKMATE.EXE" --taskmgr"#), ours),
            SystemReplaceState::ActiveOther(r#""e:/apps/deskmate/DESKMATE.EXE" --taskmgr"#.into())
        );
        assert_eq!(
            classify_debugger(Some(r#""C:\Tools\procexp64.exe""#), ours),
            SystemReplaceState::ActiveOther(r#""C:\Tools\procexp64.exe""#.into())
        );
        assert_eq!(
            classify_debugger(Some(r#""D:\Other\deskmate-taskmgr.exe" --taskmgr"#), ours),
            SystemReplaceState::ActiveOther(r#""D:\Other\deskmate-taskmgr.exe" --taskmgr"#.into())
        );
    }
}
