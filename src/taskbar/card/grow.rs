//! The window growing out of the casino's ace: its live picture (a DWM
//! thumbnail) on a click-through window just under the casino's, from the
//! card out to the window's place on the gold frame's spring. Where it
//! ends, the window itself is brought in front, the same, and the picture
//! goes. The app's window is never moved or resized.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DWMWA_CLOAKED, DwmGetWindowAttribute, DwmRegisterThumbnail,
    DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, GetWindowRect, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos};
use windows::core::BOOL;

use super::casino::{GROW_MS, grown};
use super::glide::Rect;
use crate::layout::RectI;

/// Part of the growth over which the picture comes in.
const FADE_IN: f32 = 0.45;

pub(super) struct Growth {
    hwnd: HWND,
    thumb: isize,
    /// The card and the window's visible frame, in our window's pixels.
    card: Rect,
    window: Rect,
    /// The window's invisible borders round its frame (px): its picture
    /// takes them in.
    border: (f32, f32, f32, f32),
}

impl Growth {
    /// Starts the picture of `source` (whose visible frame is `frame`) on
    /// `card`, just under our window `above`. `None` when Windows has no
    /// picture of it, as for a window on another desktop.
    pub(super) fn start(source: isize, card: RectI, frame: RectI, above: isize) -> Option<Self> {
        let src = HWND(source as *mut _);
        let mut cloaked = 0u32;
        unsafe {
            let _ = DwmGetWindowAttribute(src, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), size_of::<u32>() as u32);
        }
        if cloaked != 0 {
            return None;
        }
        let mut whole = RECT::default();
        unsafe { GetWindowRect(src, &mut whole) }.ok()?;
        // Room for the spring to go a little past the window.
        let pad = ((frame.width().max(frame.height()) as f32) * 0.05) as i32 + 8;
        let host = RectI { left: whole.left - pad, top: whole.top - pad, right: whole.right + pad, bottom: whole.bottom + pad };
        let hwnd = super::overlay_window().ok()?;
        let Ok(thumb) = (unsafe { DwmRegisterThumbnail(hwnd, src) }) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return None;
        };
        let border = ((frame.left - whole.left) as f32, (frame.top - whole.top) as f32, (whole.right - frame.right) as f32, (whole.bottom - frame.bottom) as f32);
        let g = Growth { hwnd, thumb, card: Rect::of(card, host), window: Rect::of(frame, host), border };
        g.step(0.0);
        unsafe {
            SetWindowPos(hwnd, Some(HWND(above as *mut _)), host.left, host.top, host.width(), host.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW).ok()?;
        }
        Some(g)
    }

    /// The picture `ms` into its growth (at the usual pace).
    pub(super) fn step(&self, ms: f32) {
        let p = picture(self.card, self.window, self.border, ms);
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: p.0,
            opacity: p.1,
            fVisible: BOOL(1),
            fSourceClientAreaOnly: BOOL(0),
            ..Default::default()
        };
        unsafe {
            let _ = DwmUpdateThumbnailProperties(self.thumb, &props);
        }
    }
}

/// Where the picture goes `ms` into its growth, borders and all, and how
/// opaque it is.
fn picture(card: Rect, window: Rect, (l, t, r, b): (f32, f32, f32, f32), ms: f32) -> (RECT, u8) {
    let f = grown(card, window, ms);
    let (sx, sy) = (f.w / window.w.max(1.0), f.h / window.h.max(1.0));
    let dest =
        RECT { left: (f.x - l * sx).round() as i32, top: (f.y - t * sy).round() as i32, right: (f.x + f.w + r * sx).round() as i32, bottom: (f.y + f.h + b * sy).round() as i32 };
    (dest, ((ms / (GROW_MS * FADE_IN)).clamp(0.0, 1.0) * 255.0) as u8)
}

impl Drop for Growth {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.thumb);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_grows_out_of_the_card_onto_the_window_borders_and_all() {
        let card = Rect { x: 450.0, y: 300.0, w: 100.0, h: 140.0 };
        let window = Rect { x: 100.0, y: 100.0, w: 800.0, h: 600.0 };
        let border = (7.0, 0.0, 7.0, 7.0);
        let (start, clear) = picture(card, window, border, 0.0);
        assert_eq!(clear, 0, "it comes in from nothing");
        assert!(start.right - start.left < 110, "it starts as small as the card");
        let (end, opaque) = picture(card, window, border, 1000.0);
        assert_eq!(opaque, 255);
        assert_eq!((end.left, end.top, end.right, end.bottom), (93, 100, 907, 707));
        let (mid, _) = picture(card, window, border, GROW_MS / 2.0);
        assert!(mid.right - mid.left > 400, "most of the way by half its time");
    }
}
