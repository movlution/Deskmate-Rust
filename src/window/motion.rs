//! The Windows accessibility preference for client animations.

use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
use windows::core::BOOL;

pub fn enabled() -> bool {
    let mut setting = BOOL(1);
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&mut setting as *mut BOOL).cast()), Default::default()) }.is_err()
        || setting.as_bool()
}
