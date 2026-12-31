//! Centralized Desktop Window Manager (DWM) attributes with explicit
//! Windows 10 (build 19041+) and Windows 11 (22000+ / 22621+) build gating.
//!
//! Every call to a post-19041 DWM attribute (`DWMWA_USE_HOSTBACKDROPBRUSH`,
//! `DWMWA_SYSTEMBACKDROP_TYPE`) is routed through this module so Windows 10
//! never receives unsupported backdrop calls or unguarded frame extensions.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DWMSBT_TRANSIENTWINDOW, DWMWA_CLOAKED,
    DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_HOSTBACKDROPBRUSH, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DwmExtendFrameIntoClientArea, DwmGetWindowAttribute, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmSetWindowAttribute, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::core::{BOOL, Result};

use crate::layout::RectI;
use crate::support;

/// Pure decision: desktop composition host-backdrop blur arrived in Windows 11 (22000).
pub const fn wants_host_backdrop(is_win11: bool) -> bool {
    is_win11
}

/// Pure decision: whole-window DWM system backdrop arrived in Windows 11 22H2 (22621).
pub const fn wants_window_backdrop(has_system_backdrop: bool) -> bool {
    has_system_backdrop
}

/// Opts a composition-hosted desktop window into host-backdrop blur on Windows 11.
/// Returns `false` cleanly on Windows 10 (build < 22000) without invoking the Win11 attribute.
pub fn enable_host_backdrop(hwnd: HWND) -> bool {
    if !wants_host_backdrop(support::is_windows_11()) {
        return false;
    }
    let on = BOOL(1);
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&on as *const BOOL).cast(), size_of::<BOOL>() as u32) }.is_ok()
}

/// Applies dark title bar (Windows 10 2004+, build 19041) and transient acrylic
/// system backdrop (Windows 11 22H2+, build 22621) to a normal top-level window.
pub fn enable_window_backdrop(hwnd: HWND) {
    unsafe {
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&dark as *const BOOL).cast(), size_of::<BOOL>() as u32);
        if wants_window_backdrop(support::system_backdrop()) {
            let kind = DWMSBT_TRANSIENTWINDOW;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, (&raw const kind).cast(), size_of_val(&kind) as u32);
            let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
    }
}

/// Opts a Deskmate-owned window out of (or back into) native DWM transitions.
pub fn set_transitions_disabled(hwnd: HWND, disabled: bool) -> bool {
    let on = BOOL(i32::from(disabled));
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, (&on as *const BOOL).cast(), size_of::<BOOL>() as u32) }.is_ok()
}

/// Reads DWM cloaked state; `None` if DWM declined the query.
pub fn cloaked_state(hwnd: HWND) -> Option<bool> {
    let mut cloaked = 0u32;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32) }.ok()?;
    Some(cloaked != 0)
}

/// True when DWM reports `hwnd` as cloaked (another virtual desktop, suspended UWP, etc.).
pub fn is_cloaked(hwnd: HWND) -> bool {
    cloaked_state(hwnd).unwrap_or(false)
}

/// Visible window frame bounds in physical pixels, excluding invisible resize borders.
pub fn extended_frame_bounds(hwnd: HWND) -> Option<RectI> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut r).cast(), size_of::<RECT>() as u32) }.ok()?;
    (r.right > r.left && r.bottom > r.top).then_some(RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
}

/// Live DWM thumbnail handle registered for a source window onto a destination
/// HWND; unregistered cleanly on drop.
pub struct Thumbnail(isize);

impl Thumbnail {
    /// Registers `source`'s live picture onto `dest`. Returns `None` if DWM rejects it.
    pub fn new(dest: HWND, source: HWND) -> Option<Self> {
        unsafe { DwmRegisterThumbnail(dest, source) }.ok().map(Self)
    }

    pub fn source_size(&self) -> Option<(f32, f32)> {
        let (w, h) = self.raw_source_size()?;
        Some((w as f32, h as f32))
    }

    pub fn raw_source_size(&self) -> Option<(i32, i32)> {
        let s = unsafe { DwmQueryThumbnailSourceSize(self.0) }.ok()?;
        (s.cx > 0 && s.cy > 0).then_some((s.cx, s.cy))
    }

    /// Shows the thumbnail at `r` (destination client physical px) at full opacity.
    pub fn place(&self, r: RECT) -> Result<()> {
        self.place_faded(r, 255)
    }

    /// Shows or hides the thumbnail at `r` with `opacity` (0 hides DWM output).
    pub fn place_faded(&self, r: RECT, opacity: u8) -> Result<()> {
        let props = thumbnail_props(r, None, opacity, opacity != 0);
        unsafe { DwmUpdateThumbnailProperties(self.0, &props) }
    }

    /// Shows or hides a cropped `src` region at `dest` with explicit visibility and opacity.
    #[allow(dead_code)]
    pub fn place_cropped(&self, dest: RECT, src: RECT, opacity: u8, visible: bool) -> Result<()> {
        let props = thumbnail_props(dest, Some(src), opacity, visible);
        unsafe { DwmUpdateThumbnailProperties(self.0, &props) }
    }
}

fn thumbnail_props(dest: RECT, src: Option<RECT>, opacity: u8, visible: bool) -> DWM_THUMBNAIL_PROPERTIES {
    let mut flags = DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY;
    if src.is_some() {
        flags |= DWM_TNP_RECTSOURCE;
    }
    DWM_THUMBNAIL_PROPERTIES {
        dwFlags: flags,
        rcDestination: dest,
        rcSource: src.unwrap_or_default(),
        opacity,
        fVisible: BOOL(i32::from(visible)),
        fSourceClientAreaOnly: BOOL(0),
    }
}

impl Drop for Thumbnail {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dwm_backdrop_policies_gate_windows_10_and_early_windows_11() {
        // Windows 10 (19041 / 19045): neither host backdrop nor system backdrop.
        assert!(!wants_host_backdrop(false));
        assert!(!wants_window_backdrop(false));
        // Windows 11 21H2 (22000): host backdrop only; 22H2+ (22621+): both.
        assert!(wants_host_backdrop(true));
        assert!(wants_window_backdrop(true));
    }

    #[test]
    fn thumbnail_props_sets_crop_flags_only_when_cropped() {
        let dest = RECT { left: 10, top: 20, right: 110, bottom: 120 };
        let plain = thumbnail_props(dest, None, 200, true);
        let plain_flags = { plain.dwFlags };
        let plain_vis = { plain.fVisible.0 };
        assert_eq!(plain_flags & DWM_TNP_RECTSOURCE, 0);
        assert_eq!(plain_vis, 1);

        let crop = RECT { left: 8, top: 0, right: 608, bottom: 400 };
        let cropped = thumbnail_props(dest, Some(crop), 255, false);
        let crop_flags = { cropped.dwFlags };
        let crop_left = { cropped.rcSource.left };
        let crop_vis = { cropped.fVisible.0 };
        assert_ne!(crop_flags & DWM_TNP_RECTSOURCE, 0);
        assert_eq!(crop_left, 8);
        assert_eq!(crop_vis, 0);
    }
}
