//! Features that some PCs or Windows builds don't offer: a control shows
//! greyed out with the reason instead of breaking. Also which Windows this
//! is, for what Windows 10 does differently from Windows 11.

use std::sync::OnceLock;

/// The oldest Windows that runs Deskmate: Windows 10 version 2004, the first
/// to give a program in its own folder a package identity.
pub const OLDEST_BUILD: u32 = 19041;
/// The first Windows 11.
const WINDOWS_11: u32 = 22000;
/// The first Windows 11 with acrylic and Mica for any window (22H2).
const SYSTEM_BACKDROP: u32 = 22621;

/// This Windows' build number, as Windows itself has it (no compatibility
/// shims in between).
pub fn windows_build() -> u32 {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| {
        use windows::Wdk::System::SystemServices::RtlGetVersion;
        use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
        let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
        let _ = unsafe { RtlGetVersion(&mut v) };
        v.dwBuildNumber
    })
}

/// Windows 11 or later; else Windows 10.
pub fn is_windows_11() -> bool {
    windows_11(windows_build())
}

fn windows_11(build: u32) -> bool {
    build >= WINDOWS_11
}

/// Whether Windows draws acrylic behind a whole window of ours (Settings,
/// setup); before that, those draw an opaque background.
pub fn system_backdrop() -> bool {
    backdrop(windows_build())
}

fn backdrop(build: u32) -> bool {
    build >= SYSTEM_BACKDROP
}

#[derive(Clone, Debug, PartialEq)]
pub enum Support<T> {
    Available(T),
    Unsupported(String),
}

/// Runs an OS call; a failure becomes `Unsupported` (and is logged).
pub fn guard<T>(f: impl FnOnce() -> windows::core::Result<T>) -> Support<T> {
    match f() {
        Ok(v) => Support::Available(v),
        Err(e) => {
            crate::log::debug(&format!("unsupported: {:#010x} {}", e.code().0, e.message()));
            Support::Unsupported(crate::i18n::tr("Not supported on this Windows build").into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_NOTIMPL;

    #[test]
    fn windows_10_is_told_from_windows_11_by_its_build() {
        assert!(!windows_11(OLDEST_BUILD) && !windows_11(19045));
        assert!(windows_11(22000) && windows_11(26100));
        assert!(!backdrop(19045) && !backdrop(22000) && backdrop(22621));
        assert!(windows_build() >= OLDEST_BUILD, "the PC running the tests");
    }

    #[test]
    fn guard_maps_error_to_unsupported_with_message() {
        let r: Support<u8> = guard(|| Err(windows::core::Error::from_hresult(E_NOTIMPL)));
        assert_eq!(r, Support::Unsupported("Not supported on this Windows build".into()));
        assert_eq!(guard(|| Ok(5u8)), Support::Available(5));
    }
}
