//! Where the island is and how big: its resting size, the content surface,
//! moving the window, and shrinking back after closing.

use super::*;

fn remaining_content_wait(due: u64, now: u64) -> Option<u32> {
    (due > now).then(|| (due - now).min(u32::MAX as u64) as u32)
}

#[cfg(test)]
#[test]
fn old_content_tick_cannot_release_new_fade_before_deadline() {
    assert_eq!(remaining_content_wait(1120, 1048), Some(72));
    assert_eq!(remaining_content_wait(1120, 1119), Some(1));
    assert_eq!(remaining_content_wait(1120, 1120), None);
    assert_eq!(remaining_content_wait(1120, 1200), None);
}

impl App {
    /// The size the island takes while closed.
    pub(super) fn rest_size(&self) -> SizeClass {
        let live = self.panels.iter().any(|p| p.live().is_some());
        let island = &self.cfg.current.island;
        rest_size(self.presence, live, island.idle, island.music_line)
    }

    /// Whether music started or ended while closed, for another size.
    pub(super) fn rest_changed(&self) -> bool {
        let closed = self.size != SizeClass::Expanded && !self.size.is_popup();
        closed && !self.paused && self.presence != Presence::Hidden && self.size != self.rest_size()
    }

    /// The closed island takes its new size.
    pub(super) fn refresh_rest(&mut self) {
        if !self.rest_changed() {
            return;
        }
        self.begin_closed_transition(self.rest_size());
    }

    pub(super) fn kill_content_swap(&mut self) {
        self.content_due = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_CONTENT);
        }
    }

    /// A WM_TIMER can already be queued from an earlier transition. Honor only
    /// the current deadline, and fall back to a correct reveal if arming fails.
    pub(super) fn on_content_swap(&mut self) {
        let Some(due) = self.content_due else { return; };
        if let Some(wait) = remaining_content_wait(due, Self::now_ms()) {
            if unsafe { SetTimer(Some(self.hwnd()), TIMER_CONTENT, wait, None) } != 0 { return; }
        }
        self.kill_content_swap();
        if self.size != SizeClass::Expanded && !self.size.is_popup() {
            let _ = self.visual.set_content_opacity(0.0);
            self.finish_shrink(false);
        }
    }

    /// Release a settled hit region before mutating visibility, content or panel state.
    /// If Windows rejects the release, the previous image and hit target remain intact.
    pub(super) fn preflight_shape_change(&mut self) -> bool {
        let hwnd = self.hwnd();
        if let Err(e) = self.rest_region.apply(hwnd, None) {
            log::debug(&format!("notch shape release deferred: {e}"));
            return false;
        }
        true
    }

    pub(super) fn restore_failed_placement(&mut self) {
        self.kill_content_swap();
        self.content_shown = true;
        let _ = self.visual.set_content_opacity(1.0);
        self.redraw();
        self.update_bars();
        self.sync_rest_input();
    }

    /// Fades out old content, animates to `size`, and schedules the new closed
    /// content to appear once the fade-out finishes.
    pub(super) fn begin_closed_transition(&mut self, size: SizeClass) {
        if !self.preflight_shape_change() { return; }
        self.kill_content_swap();
        let _ = self.visual.set_bars(None);
        overlay::set_click_through(self.hwnd(), true);
        self.content_shown = false;
        self.clear_notch_ack();
        self.hits.clear();
        self.sync_notch_access();
        let motion = windows_animates();
        if !motion || self.cfg.current.island.open_on == OpenOn::Click {
            self.kill_content_swap();
            // In Click mode the actual shell, hit region and layout must publish
            // together. Cross-fade only the new content, not the hit geometry.
            let _ = self.visual.set_content_opacity(0.0);
            if let Err(e) = self.place(size, false) {
                log::debug(&format!("closed placement failed: {e}"));
                self.restore_failed_placement();
                return;
            }
            self.content_shown = true;
            self.redraw();
            self.update_bars();
            if !motion || self.visual.fade_content(1.0, FADE_IN_MS, 0).is_err() {
                let _ = self.visual.set_content_opacity(1.0);
            }
            self.sync_notch_access();
            return;
        }
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        if let Err(e) = self.place_with(size, true, true) {
            log::debug(&format!("closed transition failed: {e}"));
            self.restore_failed_placement();
            return;
        }
        let delay = self.visual.motion_ms(CONTENT_SWAP_MS as i64) as u32;
        self.content_due = Some(Self::now_ms().saturating_add(delay as u64));
        if unsafe { SetTimer(Some(self.hwnd()), TIMER_CONTENT, delay, None) } == 0 {
            self.kill_content_swap();
            let _ = self.visual.set_content_opacity(0.0);
            self.finish_shrink(false);
        }
    }

    /// The content surface is always expanded-size; the island clip reveals part of it.
    pub(super) fn resize_content(&mut self) -> Result<()> {
        let (w, h) = self.content_px();
        self.visual.resize_content(&self.dev, w, h)
    }

    /// The content surface's size (px).
    pub(super) fn content_px(&self) -> (f32, f32) {
        let (w, h) = island_size_dip(&self.cfg.current.island, SizeClass::Expanded);
        let s = self.monitor.scale;
        ((w * s).ceil(), (h * s).ceil())
    }

    /// Where the content is drawn (DIP): inside the body, as a hanging
    /// notch's shoulders take the outer columns.
    pub(super) fn body_rect(&self) -> RectF {
        let (cw, ch) = island_size_dip(&self.cfg.current.island, self.size);
        let sh = crate::layout::shoulder_snapped_dip(&self.cfg.current.island, self.size, self.monitor.scale);
        RectF { x: sh, y: 0.0, w: cw - 2.0 * sh, h: ch }
    }

    /// Moves/resizes the island to `size` on the current monitor.
    ///
    /// The window stays where it is (`frame_rect`, room for every size) and
    /// the island springs to its new size and place inside it. The window
    /// moves only for another monitor or island settings.
    pub fn place(&mut self, size: SizeClass, animate: bool) -> Result<()> {
        self.place_with(size, animate, false)
    }

    fn place_with(&mut self, size: SizeClass, animate: bool, hold_content: bool) -> Result<()> {
        // Clear the old native target before any animated, resized or moved visual.
        // A failed release must not clip a larger or relocated surface.
        let hwnd = self.hwnd();
        self.rest_region.apply(hwnd, None)?;
        let island = &self.cfg.current.island;
        let scale = self.monitor.scale;
        let target = island_rect(self.monitor.rect, scale, island, size);
        let (radius, hang, shoulder) = shape_of(island, size, scale);
        let tsize = Vector2 { x: target.width() as f32, y: target.height() as f32 };
        let frame = frame_rect(self.monitor.rect, scale, island);
        let moved = self.window_rect != frame;
        if moved {
            self.move_window(frame)?;
        } else {
            self.raise();
        }
        let offset = Vector2 { x: (target.left - frame.left) as f32, y: (target.top - frame.top) as f32 };
        // Clickable closed popups (including the post-update message and
        // volume level) also need their real input rectangle immediately.
        let click_rest = self.cfg.current.island.open_on == OpenOn::Click && size != SizeClass::Expanded;
        let animated = animate && !moved && !click_rest && windows_animates();
        self.visual.set_shape_holding(tsize, offset, radius, hang, shoulder, animated, hold_content)?;
        self.shape_recovery = animated.then(|| (self.visual.animation_token(), Self::now_ms().saturating_add(2_000)));
        self.shape_at_rest = !animated;
        self.size = size;
        self.target_rect = target;
        self.sync_rest_input();
        self.update_volume_keys();
        Ok(())
    }

    /// Puts the island above other always-on-top windows again. Some apps
    /// keep their main window so (BrowserOS does), and the one in front
    /// last is on top: it would hide the island, even open.
    pub(super) fn raise(&self) {
        unsafe {
            let _ = SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    /// Raise our own island without rearranging any other app's windows.
    pub(super) fn keep_on_top(&self) {
        if !self.paused && self.presence != Presence::Hidden && foreground::notch_covered(self.hwnd(), self.target_rect) {
            self.raise();
        }
    }

    fn move_window(&mut self, r: RectI) -> Result<()> {
        unsafe {
            SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE)?;
        }
        self.window_rect = r;
        Ok(())
    }

    /// A shape animation finished (or the fade-out window closed): settle
    /// content & retracting shoulders, and fade closed content back in once.
    pub(super) fn finish_shrink(&mut self, from_anim: bool) {
        if from_anim {
            self.shape_at_rest = true; // only a current compositor generation reaches this branch
            self.shape_recovery = None;
            self.sync_rest_input();
            if let Err(e) = self.visual.settle_content() {
                log::debug(&format!("content settle failed: {e}"));
            }
        } else if let Err(e) = self.visual.settle_anchor() {
            log::debug(&format!("content anchor settle failed: {e}"));
        }
        // A valid shape completion may precede the content fade. The current
        // timer still owns the publication deadline; never reveal it early.
        if self.content_due.is_some_and(|due| Self::now_ms() < due) && windows_animates() { return; }
        self.kill_content_swap();
        if self.size != SizeClass::Expanded && !self.size.is_popup() && !self.content_shown {
            self.content_shown = true;
            self.redraw();
            if !windows_animates() || self.visual.fade_content(1.0, FADE_IN_MS, 0).is_err() {
                let _ = self.visual.set_content_opacity(1.0);
            }
        }
        self.update_bars();
    }

    /// If a completion is lost, snap that same spring to its real target
    /// before bounding the HWND. Never clip a newer or still-moving generation.
    pub(super) fn recover_shape(&mut self, now: u64) {
        let Some((generation, deadline)) = self.shape_recovery else { return };
        if now < deadline { return; }
        if self.paused || self.presence == Presence::Hidden || self.shape_at_rest || !self.visual.is_current_anim(generation) {
            self.shape_recovery = None;
            return;
        }
        if self.place(self.size, false).is_ok() {
            self.finish_shrink(true);
        } else {
            self.shape_recovery = Some((generation, now.saturating_add(2_000)));
        }
    }

    /// Where the island's top-left is in the window (pixels): the window has
    /// room for every size.
    pub(super) fn island_origin(&self) -> (i32, i32) {
        (self.target_rect.left - self.window_rect.left, self.target_rect.top - self.window_rect.top)
    }
}
