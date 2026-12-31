//! What the closed island watches: the pointer near it, the window in
//! front, fullscreen apps and the screen, and when it hides or pauses.

use super::*;

fn should_take_pointer(target: RectI, point: (i32, i32), interactive: bool, system_drag: bool) -> bool {
    interactive && !system_drag && target.contains(point.0, point.1)
}

fn should_rearm_on_desktop_foreground(fg_is_desktop: bool, prev_fg_is_desktop: bool, hook_active: bool) -> bool {
    hook_active && fg_is_desktop && !prev_fg_is_desktop
}

#[cfg(test)]
mod desktop_keyhook_tests {
    use super::*;

    #[test]
    fn desktop_foreground_transition_rearms_only_on_entry_while_hook_active() {
        assert!(should_rearm_on_desktop_foreground(true, false, true));
        assert!(!should_rearm_on_desktop_foreground(true, true, true));
        assert!(!should_rearm_on_desktop_foreground(false, false, true));
        assert!(!should_rearm_on_desktop_foreground(false, true, true));
        assert!(!should_rearm_on_desktop_foreground(true, false, false));
    }
}

/// Watch the pointer only when useful. A fixed hidden Notch still needs a
/// slow chance to recover when a browser exits fullscreen without a WinEvent.
fn poll_interval(visible: bool, paused: bool, follow: FollowMode, monitors: usize, hide_full: bool) -> Option<u32> {
    if paused { None }
    else if visible || (follow == FollowMode::Follow && monitors > 1) { Some(POLL_MS) }
    else if hide_full { Some(TOP_CHECK_MS as u32) }
    else { None }
}

impl App {
    pub(super) fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        self.sync_theme_surfaces();
        if paused {
            self.collapse();
            self.apply_visibility();
            self.refresh_rest();
        } else {
            // The cursor can have changed screens while paused.
            self.refresh_monitor();
        }
    }

    fn notch_visible(&self) -> bool {
        !self.paused && self.presence != Presence::Hidden
    }

    /// Apply this output's visibility separately from tracking the pointer
    /// across outputs when Follow Mouse is active.
    pub(super) fn apply_visibility(&mut self) {
        let show = self.notch_visible();
        if !show && self.startup_presented { self.present_visibility(); }
        self.update_volume_keys();
        // Leave the system Search shortcut alone when the notch can't open.
        self.update_hotkeys();
        if show && self.startup_presented { self.present_visibility(); }
        for p in self.panels.iter_mut() { p.on_visibility(show); }
        self.sync_notch_access();
    }

    /// Publish native input and pixels together, through the attached wndproc.
    pub(super) fn present_visibility(&mut self) {
        let show = self.notch_visible();
        // A fullscreen transition withdraws native pixels/hits first; a
        // returning Notch establishes its input region before first show.
        if !show { let _ = unsafe { ShowWindow(self.hwnd(), SW_HIDE) }; }
        self.sync_rest_input();
        let _ = self.visual.set_visible(show);
        if show { let _ = unsafe { ShowWindow(self.hwnd(), SW_SHOWNOACTIVATE) }; }
        self.set_polling(poll_interval(show, self.paused, self.cfg.current.general.follow, self.monitor_count, self.cfg.current.island.hide_in_fullscreen));
        if !show {
            // Hidden success messages may remain valid, but their unseen
            // celebration must never replay when the Notch returns.
            self.popups.discard_celebrations();
            self.arm_dwell(None);
        }
    }

    /// A closed click-mode surface (including a popup) owns a native target
    /// even when the cursor is elsewhere. Hover and moving shapes keep their
    /// previous per-position policy. No input window or click replay.
    pub(super) fn sync_rest_input(&mut self) {
        let hwnd = self.hwnd();
        let visible = self.startup_presented && self.notch_visible() && self.picker.is_none();
        let closed_click = visible && self.shape_at_rest && self.cfg.current.island.open_on == OpenOn::Click
            && self.size != SizeClass::Expanded;
        let r = self.target_rect;
        let want = (closed_click && r.width() > 0 && r.height() > 0).then(|| overlay::relative_target(r, self.window_rect));
        if let Err(e) = self.rest_region.apply(hwnd, want) {
            log::debug(&format!("notch input region unavailable: {e}")); // retain pointer-poll fallback
        }
        if self.owns_pointer_sequence() { return; }
        let mut pt = POINT::default();
        let inside = unsafe { GetCursorPos(&mut pt) }.is_ok() && r.contains(pt.x, pt.y);
        let popup = self.size == SizeClass::Popup && matches!(self.popups.peek(), Some(PopupKind::Notification { .. }));
        let interactive = self.size == SizeClass::Expanded || popup || self.cfg.current.island.open_on == OpenOn::Click;
        let drag = inside && foreground::moving_or_sizing();
        let take = visible && interactive && !drag && ((want.is_some() && self.rest_region.bounded()) || inside);
        overlay::set_click_through(hwnd, !take);
    }

    fn set_polling(&mut self, interval: Option<u32>) {
        if interval == self.polling_ms { return; }
        if let Some(ms) = interval {
            self.polling_ms = (unsafe { SetTimer(Some(self.hwnd()), TIMER_POLL, ms, None) } != 0).then_some(ms);
        } else {
            let _ = unsafe { KillTimer(Some(self.hwnd()), TIMER_POLL) };
            self.polling_ms = None;
            self.arm_dwell(None);
        }
    }

    /// Sets the hover delay's timer to `ms`, or kills it; only when that
    /// changes, as the delay runs down in step with the timer.
    pub(super) fn arm_dwell(&mut self, ms: Option<u32>) {
        match ms {
            Some(ms) if !self.dwell_armed => unsafe {
                self.dwell_armed = SetTimer(Some(self.hwnd()), TIMER_DWELL, ms.max(1), None) != 0;
            },
            None if self.dwell_armed => unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_DWELL);
                self.dwell_armed = false;
            },
            _ => {}
        }
    }

    pub(super) fn refresh_monitor(&mut self) {
        self.monitor_count = monitors::enumerate().len();
        if let Some(m) = choose_monitor(&self.cfg.current) {
            self.monitor = m;
        }
        self.refresh_on_monitor();
    }

    fn refresh_on_monitor(&mut self) {
        self.presence = self.compute_presence();
        // On entry to fullscreen hide before moving/resizing the HWND.
        // For a clear output, present it only after placing and painting.
        let show = self.notch_visible();
        if !show {
            self.apply_visibility();
            self.collapse();
        }
        if self.size != SizeClass::Expanded && !self.size.is_popup() {
            self.size = self.rest_size();
        }
        self.kill_content_swap();
        self.finish_switch();
        self.content_shown = true;
        self.clear_hover_highlight();
        self.sync_notch_arcade_chrome();
        if let Err(e) = self.resize_content().and_then(|_| self.place(self.size, false)) {
            log::debug(&format!("place failed: {e}"));
        }
        self.redraw();
        let _ = self.visual.set_content_opacity(1.0);
        self.update_bars();
        if show {
            self.apply_visibility();
        }
    }

    /// Dragged files go to the tabs there are.
    pub(super) fn tell_tabs(&self) {
        let has = |id| self.panels.iter().any(|p| p.id() == id);
        crate::shelf::drop::set_tabs(has(PanelId::Shelf), has(PanelId::Tools));
    }

    /// Foreground hooks run only when something depends on them.
    pub(super) fn update_foreground_watch(&self) {
        let i = &self.cfg.current.island;
        if i.hide_in_fullscreen || i.dodge != Dodge::Off || taskbar::tracking_windows() || crate::platform::keyhook::is_active() {
            foreground::start(self.hwnd());
        } else {
            foreground::stop();
        }
    }

    pub(super) fn sync_desktop_keyhook_focus(&mut self) {
        let hook_active = crate::platform::keyhook::is_active() && !self.paused;
        let fg_is_desktop = if hook_active {
            let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
            !fg.is_invalid() && crate::platform::explorer::is_desktop_class(&crate::platform::win_facts::class_of(fg))
        } else {
            false
        };
        let prev = self.fg_was_desktop;
        self.fg_was_desktop = fg_is_desktop;
        if should_rearm_on_desktop_foreground(fg_is_desktop, prev, hook_active) {
            crate::platform::keyhook::rearm_if_cooled();
        }
    }

    pub(super) fn compute_presence(&self) -> Presence {
        let cfg = &self.cfg.current.island;
        let screen = self.monitor.rect;
        let (fullscreen, maximized) = foreground::screen_state(&foreground::app_windows(screen), screen);
        presence(fullscreen, maximized, cfg)
    }

    pub(super) fn on_foreground(&mut self) {
        self.sync_desktop_keyhook_focus();
        let new = self.compute_presence();
        if new != Presence::Hidden && !self.paused && (self.presence == Presence::Hidden || foreground::notch_covered(self.hwnd(), self.target_rect)) {
            self.raise();
        }
        if new == self.presence {
            return;
        }
        let was_hidden = self.presence == Presence::Hidden;
        self.presence = new;
        if new == Presence::Hidden {
            self.apply_visibility(); // before close callbacks or animation can place/paint
            self.collapse();
            let _ = self.visual.set_bars(None);
            return;
        }
        if was_hidden && self.size.is_popup() && self.popups.current(Self::now_ms()).is_some() {
            self.show_current_popup(); // replay only a live popup, then rearm its own expiry
        } else if self.size != SizeClass::Expanded && (!self.size.is_popup() || was_hidden) {
            if was_hidden {
                self.kill_content_swap();
                self.content_shown = true;
                if let Err(e) = self.place(self.rest_size(), false) {
                    log::debug(&format!("presence place failed: {e}"));
                }
                self.redraw();
                let _ = self.visual.set_content_opacity(1.0);
                self.update_bars();
            } else {
                self.begin_closed_transition(self.rest_size());
            }
        }
        if self.size != SizeClass::Collapsed {
            let _ = self.visual.set_bars(None);
        }
        self.apply_visibility();
    }

    /// Cursor poll: hover dwell opens the island; follows the cursor across
    /// monitors while closed; collapses if the cursor left without a leave event.
    pub(super) fn on_poll(&mut self) {
        if self.paused { return; } // a queued tick can outlive KillTimer
        let now = Self::now_ms();
        if now >= self.next_top_check {
            self.next_top_check = now.saturating_add(TOP_CHECK_MS);
            // A browser may change fullscreen without changing the foreground
            // HWND. Never raise using stale state; and do not need a cursor
            // sample to withdraw or restore the native window.
            if self.cfg.current.island.hide_in_fullscreen { self.on_foreground(); }
            else {
                self.keep_on_top();
                self.sync_desktop_keyhook_focus();
            }
            if self.notch_visible() && self.shape_at_rest && !self.rest_region.bounded() && self.picker.is_none()
                && self.size != SizeClass::Expanded && self.cfg.current.island.open_on == OpenOn::Click {
                self.sync_rest_input();
            }
        }
        if self.notch_visible() { self.recover_shape(now); }
        #[cfg(not(test))]
        let qa_sample: Option<POINT> = None;
        #[cfg(test)]
        let qa_sample = QA_POLL_SAMPLE.get().filter(|(owner, _, _)| *owner == self.hwnd().0 as isize).map(|(_, x, y)| POINT { x, y });
        let Some(pt) = qa_sample.or_else(|| {
            let mut p = POINT::default();
            unsafe { GetCursorPos(&mut p) }.ok().map(|_| p)
        }) else { return };
        if self.owns_pointer_sequence() || self.picker.is_some() {
            return;
        }
        if self.size != SizeClass::Expanded
            && self.cfg.current.general.follow == FollowMode::Follow
            && self.monitor_count > 1
            && !self.monitor.rect.contains(pt.x, pt.y)
            && let Some(m) = monitors::cursor_monitor()
            && m.id != self.monitor.id
        {
            self.monitor = m;
            self.refresh_on_monitor();
        }
        if !self.notch_visible() {
            return; // No hover, hit shape or pending popups while fullscreen.
        }
        let inside = self.hot_zone().contains(pt.x, pt.y);
        let delay = self.cfg.current.island.hover_delay_ms;
        let notif_popup = self.size == SizeClass::Popup && matches!(self.popups.peek(), Some(PopupKind::Notification { .. }));
        let by_click = self.cfg.current.island.open_on == OpenOn::Click;
        let interactive = self.size == SizeClass::Expanded || notif_popup || by_click;
        let system_drag = inside && foreground::moving_or_sizing();
        // The HWND is fitted to the largest animation, not the painted
        // notch. Keep the space around the actual panel click-through.
        let bounded = self.shape_at_rest && self.rest_region.bounded() && by_click && self.size != SizeClass::Expanded;
        let takes_pointer = if bounded { !system_drag } else { should_take_pointer(self.target_rect, (pt.x, pt.y), interactive, system_drag) };
        overlay::set_click_through(self.hwnd(), !takes_pointer);
        if system_drag {
            self.dwell.update(false, now, delay);
            self.arm_dwell(None);
            return;
        }
        if self.size == SizeClass::Expanded {
            self.dwell.update(inside, now, delay);
            if inside {
                self.held_until = None;
            }
            if !inside && !self.collapse_pending && !held_open(self.held_until, now) && !self.panels[self.active].holds_open() && !self.notch_keys.has_keyboard() {
                self.schedule_collapse();
            }
            return;
        }
        if !inside && self.popups.is_paused() {
            self.resume_notification_popup();
        }
        let dwells = !notif_popup && !by_click;
        if dwells && self.dwell.update(inside, now, delay) {
            self.arm_dwell(None);
            self.open_from_pointer(now);
            return;
        }
        self.arm_dwell(dwells.then(|| self.dwell.remaining_ms(now, delay)).flatten());
        if !self.waiting.is_empty() {
            self.show_waiting();
        }
    }

    pub(super) fn schedule_collapse(&mut self) {
        self.collapse_pending = true;
        let delay = self.cfg.current.island.collapse_delay_ms;
        self.collapse_due = Self::now_ms().saturating_add(u64::from(delay));
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_COLLAPSE, delay.max(1), None);
        }
    }

    /// The area that counts as "on the island" right now.
    /// Opens the closed island on the tab a popup points at, or the first.
    pub(super) fn open_from_pointer(&mut self, now: u64) {
        self.pick_first_tab();
        let ids: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        self.active = tab_on_open(self.popups.current(now), &ids, self.active);
        self.expand();
    }

    fn hot_zone(&self) -> RectI {
        if self.size == SizeClass::Expanded { hover_zone(self.target_rect, self.monitor.rect.top) } else { self.target_rect }
    }

    pub(super) fn owns_pointer_sequence(&self) -> bool {
        self.dragging.is_some() || self.pressed_in || self.touch.is_some()
    }

    pub(super) fn cursor_inside(&self) -> bool {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt).is_ok() && self.hot_zone().contains(pt.x, pt.y) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_recovery_is_slow_and_does_not_turn_into_fast_hidden_or_paused_polling() {
        assert_eq!(poll_interval(true, false, FollowMode::Fixed, 1, true), Some(POLL_MS));
        assert_eq!(poll_interval(false, false, FollowMode::Follow, 2, true), Some(POLL_MS));
        assert_eq!(poll_interval(false, false, FollowMode::Follow, 1, true), Some(TOP_CHECK_MS as u32));
        assert_eq!(poll_interval(false, false, FollowMode::Fixed, 2, true), Some(TOP_CHECK_MS as u32));
        assert_eq!(poll_interval(false, false, FollowMode::Fixed, 2, false), None);
        assert_eq!(poll_interval(false, true, FollowMode::Follow, 2, true), None);
    }

    #[test]
    fn the_transparent_animation_frame_and_native_title_drag_pass_through() {
        let panel = RectI { left: -580, top: -300, right: -380, bottom: -266 };
        let on_panel = (-470, -288);
        assert!(should_take_pointer(panel, on_panel, true, false));
        assert!(!should_take_pointer(panel, on_panel, true, true));
        assert!(!should_take_pointer(panel, on_panel, false, false));
        assert!(!should_take_pointer(panel, (-600, -288), true, false));
        assert!(!should_take_pointer(panel, (-470, -260), true, false));
    }
}

// A non-input desktop has no physical cursor. Only its owned HWND may sample
// a synthetic coordinate for one synchronous, otherwise unmodified poll.
#[cfg(test)]
thread_local! { pub(super) static QA_POLL_SAMPLE: std::cell::Cell<Option<(isize,i32,i32)>> = const { std::cell::Cell::new(None) }; }
