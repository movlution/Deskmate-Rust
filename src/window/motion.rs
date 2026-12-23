//! The Windows accessibility preference for client animations.

use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
use windows::core::BOOL;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};

/// Only a window created and owned by Deskmate may opt out of DWM transitions.
/// This attribute is available on Windows since Vista; no global preference is changed.
/// Keep native dispatch as the fallback if the attribute cannot be set.
pub(crate) fn set_native_transitions_disabled(hwnd: HWND, disabled: bool) -> bool {
    let on = BOOL(i32::from(disabled));
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, (&on as *const BOOL).cast(), size_of::<BOOL>() as u32) }.is_ok()
}

pub fn enabled() -> bool {
    let mut setting = BOOL(1);
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&mut setting as *mut BOOL).cast()), Default::default()) }.is_err() || setting.as_bool()
}
