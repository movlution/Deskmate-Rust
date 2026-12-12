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

    /// Our tray window stands where the primary monitor's bar is.
    pub(super) fn place_tray(&self) {
        let primary = self.bars.iter().find(|b| b.monitor.primary).or(self.bars.first());
        if let (Some(t), Some(b)) = (&self.tray, primary) {
            t.set_frame(b.rect);
        }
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
        if self.mode != Mode::Real {
            return;
        }
        let stays = self.cfg.keeps_room();
        // Windows keeps a staying dock's strip itself; only if it refuses
        // do we set the work area for that dock (issue #11's flicker).
        for b in &mut self.bars {
            b.appbar = appbar::apply(b.hwnd, b.side, b.appbar, stays.then_some(b.area));
        }
        let ours: Vec<RectI> = self.bars.iter().filter_map(|b| b.appbar).collect();
        let here: Vec<RectI> = self.bars.iter().filter(|b| stays && b.appbar.is_none()).map(|b| b.area).collect();
        let mut gone = explorer::hidden_tray_rects();
        gone.append(&mut self.held);
        let now = buttons::now_ms();
        let held_back = workarea::keep(&gone, &here, &ours, &mut self.work_guard, now);
        self.held = here;
        if held_back && let Some(b) = self.bars.first() {
            let wait = self.work_guard.opens_in(now).max(1).min(u32::MAX as u64) as u32;
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_SPACE, wait, None);
            }
        }
    }

    /// Hides Explorer's taskbar again when it restarted (it then made a new
    /// one), and keeps the space it held free.
    pub(super) fn check_explorer(&mut self) {
        let now = explorer::explorer_main_tray().map(|t| t.0 as isize);
        if now.is_some() && now != self.explorer {
            log::debug("taskbar: Explorer restarted");
            self.explorer = now;
            self.explorer_looks = EXPLORER_LOOKS;
            // The app bars it kept went with the old one.
            for b in &mut self.bars {
                if b.appbar.take().is_some() {
                    appbar::remove(b.hwnd);
                }
            }
            // The marker on disk still says what to put back.
            if self.mode == Mode::Real {
                let hidden = explorer::hide().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok();
                self.keeper = hidden.and_then(|_| explorer::Keeper::start());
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
        }
        self.keep_space();
    }

    /// A restarted Explorer shows its taskbar at some point while starting.
    pub(super) fn on_explorer_timer(&mut self, hwnd: HWND) {
        self.explorer_looks = self.explorer_looks.saturating_sub(1);
        if self.explorer_looks == 0 {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_EXPLORER);
            }
        }
        if self.mode == Mode::Real {
            explorer::rehide();
        }
        if let Some(t) = &self.tray {
            t.ensure_first();
        }
        self.bars.iter().for_each(Bar::raise_strip);
        self.keep_space();
    }
}
