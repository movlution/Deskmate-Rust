//! Deskmate was called PixelPerch. When Deskmate takes the place of an
//! installed PixelPerch, what that left on the PC goes, so there is one app
//! in Windows' list, one Start menu entry and one Run entry.

use std::path::Path;

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyValueW, RegDeleteTreeW};
use windows::core::{PCWSTR, w};

use crate::log;

/// Its window, to close a PixelPerch that still runs.
pub const CLASS_NAME: PCWSTR = w!("PixelPerchOverlay");
/// How Windows' list of apps knew it.
pub const APPS_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\PixelPerch");
/// Its notification package and the certificate that signed it.
pub const PACKAGE: &str = "PixelPerch.Personal";
pub const PUBLISHER: &str = "CN=PixelPerch Dev";
pub const SUBJECT: PCWSTR = w!("PixelPerch Dev");
const FILES: [&str; 3] = ["pixelperch.exe", "pixelperch.old", "pixelperch.new"];
const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = w!("PixelPerch");
const SHORTCUT: &str = "PixelPerch.lnk";

/// Once Deskmate is in `dir`: PixelPerch's program, its place in Windows'
/// list, its Run entry, its shortcut and its package go. Its `data` folder
/// stays: Deskmate goes on with it.
pub fn clear(dir: &Path, programs: Option<&Path>) {
    for f in FILES {
        let file = dir.join(f);
        // Its watchdog can take a moment to end.
        if file.exists()
            && let Err(e) = super::install::patiently(|| std::fs::remove_file(&file))
        {
            log::debug(&format!("setup: {f} stays: {e}"));
        }
    }
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, APPS_KEY);
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
    }
    if let Some(p) = programs {
        let _ = std::fs::remove_file(p.join(SHORTCUT));
    }
    super::identity::remove_former();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_former_names_are_cleared() {
        assert!(FILES.iter().all(|f| f.starts_with("pixelperch.")));
        assert_ne!(PACKAGE, super::super::identity::NAME);
        assert!(PUBLISHER.ends_with(&unsafe { SUBJECT.to_string() }.unwrap()));
    }
}
