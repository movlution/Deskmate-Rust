//! The app icons while they grow under the pointer, drawn in a click-through
//! window of their own over the dock: the dock's glass clips what is drawn
//! on it, and a grown icon may stand out of it, as far as `zoom_size` says.
//! The window takes no clicks, so the pointer above the dock still reaches
//! what is there.

use windows::Foundation::Numerics::Vector2;
use windows::UI::Composition::{CompositionDrawingSurface, CompositionStretch, Desktop::DesktopWindowTarget, SpriteVisual};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, HWND_TOPMOST, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, ShowWindow};
use windows::core::Result;

use super::super::card::make_overlay;
use super::super::geometry::Side;
use crate::layout::RectI;
use crate::render::device::RenderDevice;

pub(super) struct Pop {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    sprite: SpriteVisual,
    surface: CompositionDrawingSurface,
    /// Where the window is (physical px).
    rect: RectI,
    shown: bool,
    under: Option<HWND>,
}

impl Pop {
    pub(super) fn new(dev: &RenderDevice) -> Result<Pop> {
        let (hwnd, target, root) = make_overlay(dev)?;
        let built = (|| {
            let c = &dev.compositor;
            let sprite = c.CreateSpriteVisual()?;
            root.Children()?.InsertAtTop(&sprite)?;
            let surface = dev.create_surface(1.0, 1.0)?;
            Ok(Pop { hwnd, _target: target, sprite, surface, rect: RectI::default(), shown: false, under: None })
        })();
        if built.is_err() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        built
    }

    /// What to draw on; as large as the window.
    pub(super) fn surface(&self) -> &CompositionDrawingSurface {
        &self.surface
    }

    #[cfg(test)]
    pub(super) fn owned_above(&self) -> Option<HWND> {
        self.shown.then(|| unsafe {windows::Win32::UI::WindowsAndMessaging::GetWindow(self.hwnd,windows::Win32::UI::WindowsAndMessaging::GW_HWNDPREV)}.ok()).flatten()
    }

    pub(super) fn rect(&self) -> RectI {
        self.rect
    }

    /// Prepares the target for drawing without showing a stale or empty frame.
    pub(super) fn prepare(&mut self, dev: &RenderDevice, rect: RectI) -> Result<()> {
        if rect != self.rect {
            self.hide();
            if (rect.width(), rect.height()) != (self.rect.width(), self.rect.height()) {
                let (w, h) = (rect.width() as f32, rect.height() as f32);
                self.surface = dev.create_surface(w, h)?;
                let brush = dev.compositor.CreateSurfaceBrushWithSurface(&self.surface)?;
                brush.SetStretch(CompositionStretch::None)?;
                brush.SetHorizontalAlignmentRatio(0.0)?;
                brush.SetVerticalAlignmentRatio(0.0)?;
                self.sprite.SetBrush(&brush)?;
                self.sprite.SetSize(Vector2 { x: w, y: h })?;
            }
            self.rect = rect;
        }
        Ok(())
    }

    /// Publishes a painted icon frame only after the dock painted successfully.
    pub(super) fn publish(&mut self, under: Option<HWND>) -> Result<()> {
        if !self.shown || (under.is_some() && self.under != under) {
            let r = self.rect;
            unsafe { SetWindowPos(self.hwnd, Some(under.unwrap_or(HWND_TOPMOST)), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW)? };
            self.shown = true;
        }
        self.under = under;
        Ok(())
    }

    /// Back above the dock, which has just been put on top.
    pub(super) fn raise(&self, under: Option<HWND>) {
        if self.shown {
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(under.unwrap_or(HWND_TOPMOST)), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }
        }
    }

    pub(super) fn hide(&mut self) {
        self.under = None;
        if std::mem::take(&mut self.shown) {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
}

impl Drop for Pop {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The window's place for a dock window at `window` on `side`: room for
/// icons standing `out` px out of it into the screen, and `along` px past
/// its ends, kept on monitor `mon`.
pub(super) fn pop_rect(window: RectI, side: Side, out: i32, along: i32, mon: RectI) -> RectI {
    let r = match side {
        Side::Bottom => RectI { left: window.left - along, top: window.top - out, right: window.right + along, bottom: window.bottom },
        Side::Top => RectI { left: window.left - along, top: window.top, right: window.right + along, bottom: window.bottom + out },
        Side::Left => RectI { left: window.left, top: window.top - along, right: window.right + out, bottom: window.bottom + along },
        Side::Right => RectI { left: window.left - out, top: window.top - along, right: window.right, bottom: window.bottom + along },
    };
    RectI { left: r.left.max(mon.left), top: r.top.max(mon.top), right: r.right.min(mon.right), bottom: r.bottom.min(mon.bottom) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_room_for_grown_icons_lies_towards_the_middle_of_the_screen_and_on_it() {
        let mon = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };
        let dock = RectI { left: 600, top: 1020, right: 1300, bottom: 1076 };
        assert_eq!(pop_rect(dock, Side::Bottom, 40, 20, mon), RectI { left: 580, top: 980, right: 1320, bottom: 1076 });
        let left = RectI { left: 4, top: 300, right: 60, bottom: 800 };
        assert_eq!(pop_rect(left, Side::Left, 40, 20, mon), RectI { left: 4, top: 280, right: 100, bottom: 820 });
        let wide = RectI { left: 0, top: 1024, right: 1920, bottom: 1080 };
        assert_eq!(pop_rect(wide, Side::Bottom, 40, 20, mon), RectI { left: 0, top: 984, right: 1920, bottom: 1080 });
    }
}
