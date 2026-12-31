//! Standing in for Windows' taskbar: hosting the tray, holding the dock's
//! strip as an app bar, and keeping Explorer's own bar hidden.

use super::*;

impl Host {
    /// Starts receiving tray icons, then asks running apps to add theirs
    /// again (as when Explorer restarts).
    pub(super) fn start_tray(&mut self) {
        match tray::host::TrayHost::start(self.tx.clone()) {
            Ok(t) => {
                self.tray = Some(t);
                self.place_tray();
                unsafe {
                    let _ = PostMessageW(Some(HWND_BROADCAST), CREATED_MSG.with(|m| *m), WPARAM(0), LPARAM(0));
                }
                if let Some(t) = &self.tray {
                    t.adopt_missing_later();
                }
            }
            Err(e) => log::debug(&format!("taskbar: no tray icons: {e}")),
        }
    }

    /// Our tray window mirrors Deskmate's shell state and primary reserved strip.
    pub(super) fn place_tray(&self) {
        let Some(t) = &self.tray else { return };
        let primary_idx = self.bars.iter().position(|b| b.monitor.primary).unwrap_or(0);
        let Some(primary) = self.bars.get(primary_idx) else { return };
        let active = self.takeover.is_some();
        let keeps_room = self.cfg.keeps_room();
        let autohide = self.cfg.hiding() != crate::config::BarHide::Off;
        let primary_strip = primary.effective_strip(&self.cfg);
        let visible = active && keeps_room && primary.hiding.place() == Place::Out;
        let frame = if active { primary_strip } else { primary.rect };
        let bars = self
            .bars
            .iter()
            .map(|b| tray::host::ShellBar {
                hwnd: b.hwnd.0 as isize,
                screen: b.monitor.rect,
                strip: b.effective_strip(&self.cfg),
                edge: appbar::edge_of(b.side),
            })
            .collect();
        t.update_shell_state(tray::host::ShellState { active, keeps_room, autohide, visible, frame, bars, primary: primary_idx });
    }

    pub(super) fn on_tray_changed(&mut self) {
        let was = self.mic_button();
        let looked = self.tray_view.look();
        self.refresh_tray();
        self.refresh_overflow();
        if self.mic_button() != was {
            // On every screen's dock.
            return self.redraw_all();
        }
        // Apps change tooltips and send the same icon often: draw only
        // what looks different.
        if self.tray_view.look() == looked {
            return;
        }
        if let Some(i) = self.tray_bar() {
            self.redraw(i);
        }
    }

    /// Looks for the tray icons of an app End task ended, a few times.
    pub(super) fn sweep_tray_soon(&mut self, hwnd: HWND) {
        self.dead_looks = DEAD_LOOKS;
        unsafe {
            SetTimer(Some(hwnd), TIMER_DEAD, DEAD_MS, None);
        }
    }

    pub(super) fn on_dead_timer(&mut self, hwnd: HWND) {
        self.dead_looks = self.dead_looks.saturating_sub(1);
        if self.dead_looks == 0 {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DEAD);
            }
        }
        self.sweep_tray();
    }

    /// Maximised windows get the space Windows' hidden taskbar held, except
    /// the strip of a dock that stays. One that hides leaves them all of it.
    pub(super) fn keep_space(&mut self) {
        self.negotiate_space(false);
    }

    pub(super) fn schedule_appbar_position(&mut self) {
        if self.takeover.is_none() || self.appbar_timer.is_some() {
            return;
        }
        if let Some(hwnd) = self.bars.first().map(|b| b.hwnd) {
            if unsafe { SetTimer(Some(hwnd), TIMER_APPBAR_POSITION, 40, None) } == 0 {
                log::debug("taskbar: appbar renegotiation timer unavailable");
            } else {
                self.appbar_timer = Some(hwnd);
            }
        }
    }

    pub(super) fn on_appbar_position(&mut self, hwnd: HWND) {
        let _ = unsafe { KillTimer(Some(hwnd), TIMER_APPBAR_POSITION) };
        if self.appbar_timer == Some(hwnd) {
            self.appbar_timer = None;
            self.negotiate_space(true);
        }
    }

    pub(super) fn finish_work_transition(&mut self) {
        if self.work_guard.finish_transition() && let Some(b) = self.bars.first() {
            unsafe { SetTimer(Some(b.hwnd), TIMER_REFLOW, 75, None); }
        }
    }

    pub(super) fn negotiate_space(&mut self, shell_changed: bool) {
        let mode = if shell_changed { appbar::SyncMode::Requery } else { appbar::SyncMode::IfChanged };
        self.negotiate_space_mode(mode);
    }

    pub(super) fn recommit_space(&mut self) {
        self.negotiate_space_mode(appbar::SyncMode::Recommit);
    }

    pub(super) fn verify_kept_space(&mut self) {
        if self.takeover.is_none() || !self.cfg.keeps_room() || self.appbar_timer.is_some() {
            return;
        }
        let now = buttons::now_ms();
        if now < self.next_space_verify {
            return;
        }
        let here: Vec<RectI> = self.bars.iter().map(|b| b.effective_strip(&self.cfg)).collect();
        if workarea::any_missing_room(&here) {
            self.next_space_verify = now.saturating_add(SPACE_VERIFY_COOLDOWN_MS);
            self.recommit_space();
        }
    }

    fn negotiate_space_mode(&mut self, mode: appbar::SyncMode) {
        if self.takeover.is_none() {
            return;
        }
        let stays = self.cfg.keeps_room();
        // Publish our intended shell state before ABM_SETPOS broadcasts WM_SETTINGCHANGE.
        self.place_tray();
        // Windows keeps a staying dock's strip itself; only if it refuses
        // do we set the work area for that dock (issue #11's flicker).
        let mut moved = Vec::new();
        for (i, b) in self.bars.iter_mut().enumerate() {
            let held = b.appbar.held();
            let want = stays.then(|| b.reservation_area(&self.cfg));
            if !appbar::apply(b.hwnd, b.side, b.monitor.rect, &mut b.appbar, want, mode) {
                log::debug("taskbar: no usable appbar space; restoring Explorer");
                shutdown();
                return;
            }
            if b.appbar.held() != held {
                moved.push(i);
            }
        }
        self.place_tray();
        let ours: Vec<RectI> = self.bars.iter().filter_map(|b| b.appbar.held().map(|r| appbar::protected_area(r, b.monitor.rect, b.side))).collect();
        // ABM_SETPOS acknowledges a shell reservation, not the actual
        // per-monitor rcWork. Hidden Explorer or a tray proxy can leave rcWork
        // unchanged. Enforce only the missing depth via the existing guarded
        // fallback, preserving any larger independent reservation.
        let here: Vec<RectI> = self.bars.iter().filter(|_| stays).map(|b| b.effective_strip(&self.cfg)).collect();
        let mut gone = explorer::hidden_tray_rects();
        gone.extend_from_slice(&self.held);
        let now = buttons::now_ms();
        let grace = self.work_guard.wait_for_shell(!moved.is_empty(), stays, now);
        let result = if grace > 0 {
            workarea::Keep::Deferred(grace)
        } else {
            workarea::keep(&gone, &here, &ours, &mut self.held, &mut self.work_guard, now)
        };
        self.finish_work_transition();
        for i in moved {
            self.redraw(i);
        }
        match result {
            workarea::Keep::Deferred(delay) => {
                if let Some(b) = self.bars.first() {
                    let wait = delay.clamp(1, u32::MAX as u64) as u32;
                    unsafe {
                        SetTimer(Some(b.hwnd), TIMER_SPACE, wait, None);
                    }
                }
            }
            workarea::Keep::Failed => {
                log::debug("taskbar: work area fallback failed after retries; leaving Windows' area intact");
            }
            workarea::Keep::Done => {}
        }
    }

    /// Checks whether the watchdog is alive and whether Explorer restarted.
    /// Calls `keep_space()` only on restart so rapid foreground changes don't
    /// thrash `SHAppBarMessage` or `SPI_SETWORKAREA`.
    pub(super) fn check_explorer_restarted(&mut self) {
        if self.takeover.as_mut().is_some_and(|guard| !guard.running()) {
            log::debug("taskbar: watchdog ended unexpectedly; restoring Explorer");
            shutdown();
            return;
        }
        let now = explorer::explorer_main_tray();
        if let Some(main) = now
            && Some(main.0 as isize) != self.explorer
        {
            log::debug("taskbar: Explorer restarted");
            // Never arm the re-hide timer unless the new Explorer was
            // acquired under our existing recovery record and live watchdog.
            if let Some(takeover) = &mut self.takeover
                && let Err(e) = takeover.hide(main)
            {
                log::debug(&format!("taskbar: can't take over the restarted Explorer: {e}"));
                self.explorer = None;
                shutdown();
                return;
            }
            self.explorer = Some(main.0 as isize);
            self.explorer_looks = EXPLORER_LOOKS;
            // The app bars it kept went with the old one.
            for b in &mut self.bars {
                appbar::remove(b.hwnd, &mut b.appbar);
            }
            if let Some(t) = &self.tray {
                t.ensure_first();
                t.adopt_missing_later();
            }
            if let Some(b) = self.bars.first() {
                unsafe {
                    SetTimer(Some(b.hwnd), TIMER_EXPLORER, EXPLORER_MS, None);
                }
            }
            self.keep_space();
        }
    }

    /// Hides Explorer's taskbar again when it restarted (it then made a new
    /// one), and keeps the space it held free.
    pub(super) fn check_explorer(&mut self) {
        self.check_explorer_restarted();
        self.keep_space();
    }

    /// Re-hide only the Explorer we successfully took over, not a replacement
    /// one whose recovery requirements haven't been checked.
    pub(super) fn rehide_explorer(&mut self) {
        let actual = explorer::explorer_main_tray().map(|h| h.0 as isize);
        if let Some(takeover) = &mut self.takeover
            && actual.is_some()
            && actual == self.explorer
            && takeover.running()
        {
            takeover.rehide();
        }
    }

    /// A restarted Explorer shows its taskbar at some point while starting.
    pub(super) fn on_explorer_timer(&mut self, hwnd: HWND) {
        self.explorer_looks = self.explorer_looks.saturating_sub(1);
        if self.explorer_looks == 0 {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_EXPLORER);
            }
        }
        self.check_explorer();
        self.rehide_explorer();
        if let Some(t) = &self.tray {
            t.ensure_first();
        }
        self.bars.iter().for_each(Bar::raise_strip);
        self.keep_space();
    }
}
