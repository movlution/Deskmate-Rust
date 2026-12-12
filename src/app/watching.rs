//! What the closed island watches: the pointer near it, the window in
//! front, fullscreen apps and the screen, and when it hides or pauses.

use super::*;

impl App {
    pub(super) fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.collapse();
        }
        self.apply_visibility();
        self.refresh_rest();
    }

    /// Shows/hides the window for pause and fullscreen, and runs the poll only
    /// while the island is visible.
    pub(super) fn apply_visibility(&mut self) {
        let show = !self.paused && self.presence != Presence::Hidden;
        self.update_volume_keys();
        let _ = self.visual.set_visible(show);
        unsafe {
            let _ = ShowWindow(self.hwnd(), if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        self.set_polling(show);
        for p in self.panels.iter_mut() {
            p.on_visibility(show);
        }
    }

    fn set_polling(&mut self, on: bool) {
        if on == self.polling {
            return;
        }
        self.polling = on;
        unsafe {
            if on {
                SetTimer(Some(self.hwnd()), TIMER_POLL, POLL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POLL);
            }
        }
        if !on {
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
        self.kill_content_swap();
        self.finish_switch();
        self.content_shown = true;
        self.clear_hover_highlight();
        if let Err(e) = self.resize_content().and_then(|_| self.place(self.size, false)) {
            log::debug(&format!("place failed: {e}"));
        }
        self.redraw();
        let _ = self.visual.set_content_opacity(1.0);
        self.update_bars();
    }

    /// Dragged files go to the tabs there are.
    pub(super) fn tell_tabs(&self) {
        let has = |id| self.panels.iter().any(|p| p.id() == id);
        crate::shelf::drop::set_tabs(has(PanelId::Shelf), has(PanelId::Tools));
    }

    /// Foreground hooks run only when something depends on them.
    pub(super) fn update_foreground_watch(&self) {
        let i = &self.cfg.current.island;
        if i.hide_in_fullscreen || i.dodge != Dodge::Off || taskbar::enabled() {
            foreground::start(self.hwnd());
        } else {
            foreground::stop();
        }
    }

    pub(super) fn compute_presence(&self) -> Presence {
        let cfg = &self.cfg.current.island;
        let screen = self.monitor.rect;
        let (fullscreen, maximized) = foreground::screen_state(&foreground::app_windows(screen), screen);
        presence(fullscreen, maximized, cfg)
    }

    pub(super) fn on_foreground(&mut self) {
        let new = self.compute_presence();
        // Another window in front may be an always-on-top one, or be under
        // one stuck there.
        foreground::unstick_over_front();
        if new != Presence::Hidden && !self.paused {
            self.raise();
        }
        if new == self.presence {
            return;
        }
        let was_hidden = self.presence == Presence::Hidden;
        self.presence = new;
        if new == Presence::Hidden {
            self.collapse();
        } else if self.size != SizeClass::Expanded && !self.size.is_popup() {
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
        if new == Presence::Hidden || self.size != SizeClass::Collapsed {
            let _ = self.visual.set_bars(None);
        }
        self.apply_visibility();
    }

    /// Cursor poll: hover dwell opens the island; follows the cursor across
    /// monitors while closed; collapses if the cursor left without a leave event.
    pub(super) fn on_poll(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        taskbar::on_cursor(pt.x, pt.y);
        let tick = unsafe { GetTickCount64() };
        if tick >= self.next_top_check {
            self.next_top_check = tick + TOP_CHECK_MS;
            self.keep_on_top();
        }
        if self.dragging.is_some() || self.pressed_in || self.picker.is_some() {
            return;
        }
        let inside = self.hot_zone().contains(pt.x, pt.y);
        let now = unsafe { GetTickCount64() };
        let delay = self.cfg.current.island.hover_delay_ms;
        if self.size == SizeClass::Expanded {
            self.dwell.update(inside, now, delay);
            if inside {
                self.held_until = None;
            }
            if !inside && !self.collapse_pending && !held_open(self.held_until, now) && !self.panels[self.active].holds_open() {
                self.schedule_collapse();
            }
            return;
        }
        let notif_popup = self.size == SizeClass::Popup && matches!(self.popups.peek(), Some(PopupKind::Notification { .. }));
        // Opened by a click, the island takes clicks on itself only, so the
        // windows around it still get theirs.
        let by_click = self.cfg.current.island.open_on == OpenOn::Click;
        if notif_popup || by_click {
            overlay::set_click_through(self.hwnd(), !self.target_rect.contains(pt.x, pt.y));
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
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        if follow && self.monitor_count > 1 && !inside {
            if let Some(m) = monitors::cursor_monitor() {
                if m.id != self.monitor.id {
                    self.refresh_monitor();
                    self.on_foreground();
                }
            }
        }
    }

    pub(super) fn schedule_collapse(&mut self) {
        self.collapse_pending = true;
        let delay = self.cfg.current.island.collapse_delay_ms;
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_COLLAPSE, delay, None);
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

    pub(super) fn cursor_inside(&self) -> bool {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt).is_ok() && self.hot_zone().contains(pt.x, pt.y) }
    }
}
