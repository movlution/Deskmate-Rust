//! Keeping the dock's app buttons current: pins, the windows that are
//! open, the shell hook's news, and looking again after a change.

use super::*;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

impl Host {
    /// Feeds the pins to the task list. The first time, they're imported
    /// from Windows' own taskbar and saved to the config.
    pub(super) fn load_pins(&mut self) {
        let entries = match &self.cfg.pinned {
            Some(list) => list.clone(),
            None => {
                let list = pins::import_windows_pins();
                log::debug(&format!("taskbar: imported {} pins from Windows", list.len()));
                if let Err(e) = crate::settings::edit::save_key("taskbar", "pinned", &crate::settings::edit::toml_array(&list)) {
                    log::debug(&format!("taskbar: {e}"));
                }
                self.cfg.pinned = Some(list.clone());
                list
            }
        };
        self.tasks.set_pins(entries.iter().map(|e| pins::keys_for(e)).collect());
    }

    /// Window events go to the first bar; moves them when it changes.
    pub(super) fn watch_tasks(&mut self) {
        let first = self.bars.first().map(|b| b.hwnd.0 as isize);
        if first == self.watching {
            return;
        }
        if let Some(old) = self.watching.take() {
            winwatch::stop(HWND(old as *mut _));
            SHELL_MSG.set(0);
        }
        if let Some(f) = first {
            SHELL_MSG.set(winwatch::start(HWND(f as *mut _)));
            self.watching = first;
        }
        self.watch_numbers();
    }

    /// Win+1 to 9 and Win alone are reported to the first bar too.
    pub(super) fn watch_numbers(&mut self) {
        let Some(b) = self.bars.first().filter(|_| self.takeover.is_some()) else { return };
        match &self.number_keys {
            Some(k) => k.report_to(b.hwnd),
            None => self.number_keys = numkeys::NumberKeys::start(b.hwnd).map_err(|e| log::debug(&format!("taskbar: {e}"))).ok(),
        }
        numkeys::set_start_key(self.cfg.start_menu);
        numkeys::set_show_desktop_key(desktop::is_active());
    }

    /// Runs `f` on the task list and redraws when a button changed (a title
    /// alone changes nothing on the dock).
    pub(super) fn update_tasks(&mut self, f: impl FnOnce(&mut TaskList) -> bool) {
        let (groups, active) = (self.tasks.groups().to_vec(), self.tasks.active());
        if f(&mut self.tasks) && (self.tasks.groups() != groups.as_slice() || self.tasks.active() != active) {
            self.redraw_tasks();
        }
    }

    fn redraw_tasks(&mut self) {
        log::debug(&format!("taskbar: {} buttons", self.tasks.groups().len()));
        self.redraw_all();
        self.refresh_flyout();
        self.refresh_peek();
        self.refresh_hiding();
    }

    pub(super) fn on_shell(&mut self, code: usize, lp: isize) {
        match tasks::shell_event(code, lp) {
            Some(ShellEvent::Created(w)) => {
                self.on_window(w);
                self.look_again();
            }
            Some(ShellEvent::Redraw(w)) => self.on_window(w),
            Some(ShellEvent::Destroyed(w)) => {
                // Shell removal can come on hide (or before a save prompt
                // resolves). A still-live window is just a visibility update.
                if unsafe { IsWindow(Some(HWND(w as *mut _))) }.as_bool() {
                    self.on_window(w);
                } else {
                    self.native_window_changed(w, window_motion::Signal::Destroy);
                    self.update_tasks(|t| t.remove(w));
                }
            }
            // Our own dock, menus and flyouts coming forward change nothing.
            Some(ShellEvent::Activated(Some(h))) if self.is_ours(h) => {}
            Some(ShellEvent::Activated(w)) => {
                // A window can gain focus before Windows reported it created.
                let inserted = w.filter(|h| self.tasks.window(*h).is_none()).and_then(|h| winwatch::task(HWND(h as *mut _))).is_some_and(|task| self.tasks.upsert(task));
                if let Some(activated) = w
                    && self.tasks.window(activated).is_some()
                {
                    for task in self.tasks.handles().filter_map(|h| self.tasks.window(h)).filter(|t| winwatch::is_whatsapp_main(t)) {
                        winwatch::normalize_whatsapp_order(task, activated);
                    }
                }
                self.open_foreground_changed();
                self.native_motion_focus();
                let active_changed = self.tasks.set_active(w);
                let badges_changed = self.saw_active();
                if inserted || active_changed {
                    self.redraw_tasks();
                } else {
                    if badges_changed { self.redraw_all(); }
                    // A shell activation can be a presentation transition on
                    // the same HWND with identical task-group identity.
                    self.refresh_hiding();
                }
                self.look_again();
            }
            Some(ShellEvent::Flash(w)) => {
                // Flash can precede creation; normal task eligibility still applies.
                if self.tasks.window(w).is_none() { self.on_window(w); }
                let mut began = false;
                self.update_tasks(|t| { began = t.flash(w); began });
                if began { self.show_task_attention(w); }
            }
            None => {}
        }
    }

    /// Re-reads one window: it gains, keeps or loses its button.
    pub(super) fn on_window(&mut self, w: isize) {
        if self.dismiss_windows_start_if_active(HWND(w as *mut _)) {
            return;
        }
        if desktop::is_active() && crate::platform::explorer::is_desktop_class(&winwatch::class_of(HWND(w as *mut _))) {
            desktop::ensure_above_shell_desktop();
        }
        if self.show_desktop.is_active() {
            self.show_desktop.reconcile_live(buttons::now_ms());
        }
        let task = winwatch::task(HWND(w as *mut _));
        let iconic = task.is_none() && winwatch::is_minimized(w);
        let just_arrived = task.is_some() && self.tasks.window(w).is_none();
        self.update_tasks(|t| match task {
            Some(tw) => t.upsert(tw),
            None if iconic => false,
            None => t.remove(w),
        });
        if just_arrived {
            self.seed_native_window(w);
        }
        // Style/geometry can change independently of task button identity.
        // A presentation on another monitor may not own global foreground;
        // while hidden, a non-task owner-associated surface can also exit.
        if winwatch::foreground() == Some(w) || self.tasks.window(w).is_some()
            || self.bars.iter().any(|b| b.hiding.place() == Place::Gone) {
            self.refresh_hiding();
        }
    }

    /// Some apps (Discord, when opened from the tray) show a window first and
    /// ask for its button a moment later, which nobody is told about.
    pub(super) fn look_again(&self) {
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_LOOK, LOOK_MS, None);
            }
        }
    }

    pub(super) fn on_look_timer(&mut self, hwnd: HWND) {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_LOOK);
        }
        let (come, gone) = self.tasks.differences(&winwatch::task_handles());
        for w in come.into_iter().chain(gone) {
            self.on_window(w);
        }
        self.refresh_hiding();
    }

    /// The window follows a dock that finished shrinking.
    pub(super) fn on_anim_done(&mut self, key: isize, seq: usize) {
        let Some(i) = self.bars.iter().position(|b| b.hwnd.0 as isize == key) else { return };
        let revealed = self.bars[i].finish_reveal(seq);
        if revealed {
            let _ = unsafe { KillTimer(Some(self.bars[i].hwnd), tuck::TIMER_REVEAL) };
            self.resume_reveal_hover(i);
        }
        if !self.bars[i].visual.is_current_anim(seq) {
            if revealed {
                self.redraw(i);
            }
            return;
        }
        let was_tucking = self.bars[i].is_tucking();
        match self.bars[i].finish_shrink() {
            Ok(moved) => {
                if moved || revealed {
                    self.redraw(i);
                }
            }
            Err(e) => log::debug(&format!("taskbar resize failed: {e}")),
        }
        if was_tucking && !self.bars[i].is_tucking() {
            unsafe {
                let _ = KillTimer(Some(self.bars[i].hwnd), tuck::TIMER_TUCK);
            }
            self.wake_if_at_edge(i);
        }
    }
}
