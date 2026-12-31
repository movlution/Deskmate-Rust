//! Lifecycle and event routing between `App`, the full Deskmate Task Manager
//! window, and its global `Ctrl+Shift+Esc` hook.

use super::*;
use crate::taskmgr::hotkey::TaskMgrKey;
use crate::taskmgr::window::{Event, Input, TaskMgrWindow};

impl App {
    pub(super) fn open_taskmgr_window(&mut self) {
        if self.taskmgr_window.as_ref().is_some_and(|w| w.is_open()) {
            if self.taskmgr_window.as_ref().unwrap().is_foreground_visible() {
                return;
            }
            let now = Self::now_ms();
            if now.saturating_sub(self.last_taskmgr_show_ms) < 150 {
                return;
            }
            self.last_taskmgr_show_ms = now;
            self.taskmgr_window.as_ref().unwrap().show();
            return;
        }
        if self.taskmgr_window.is_none() {
            let displays = monitors::enumerate();
            let monitor = displays
                .iter()
                .find(|m| m.id == self.monitor.id)
                .or_else(|| displays.iter().find(|m| m.primary))
                .or_else(|| displays.first())
                .unwrap_or(&self.monitor)
                .clone();
            match TaskMgrWindow::create(&self.dev, &monitor, self.tx.clone()) {
                Ok(w) => self.taskmgr_window = Some(w),
                Err(e) => {
                    log::debug(&format!("Task Manager window creation failed: {e}"));
                    self.show_action_error(tr("Couldn't open Task Manager.").into());
                    return;
                }
            }
        }
        if self.size == SizeClass::Expanded && self.panels[self.shown_tab()].id() == PanelId::TaskMgr {
            self.collapse();
        }
        self.last_taskmgr_show_ms = Self::now_ms();
        let w = self.taskmgr_window.as_mut().unwrap();
        w.open(&self.cfg.current, self.tx.clone());
        if let Err(e) = w.paint(&self.dev, &self.text, self.cfg.current.active_theme()) {
            log::debug(&format!("Task Manager first paint failed: {e}"));
        }
        w.show();
    }

    pub(super) fn close_taskmgr_window(&mut self) {
        if let Some(w) = self.taskmgr_window.as_mut().filter(|w| w.is_open()) {
            w.hide();
            self.last_taskmgr_show_ms = 0;
            crate::taskmgr::hotkey::reset_post_cooldown();
        }
    }

    pub(super) fn redraw_taskmgr_window(&mut self) {
        if let Some(w) = self.taskmgr_window.as_mut().filter(|w| w.is_open())
            && let Err(e) = w.paint(&self.dev, &self.text, self.cfg.current.active_theme())
        {
            log::debug(&format!("Task Manager paint failed: {e}"));
        }
    }

    pub(super) fn on_taskmgr_window(&mut self, event: Event) {
        if !self.taskmgr_window.as_ref().is_some_and(|w| w.accepts(event)) {
            return;
        }
        if event.input == Input::Close {
            self.close_taskmgr_window();
            return;
        }
        let w = self.taskmgr_window.as_mut().unwrap();
        if w.handle_input(event.input) {
            self.redraw_taskmgr_window();
        }
    }

    pub(super) fn on_taskmgr_event(&mut self, e: &AppEvent) {
        let Some(w) = self.taskmgr_window.as_mut().filter(|w| w.is_open()) else { return };
        if w.ui.on_event(e, &self.dev) {
            self.redraw_taskmgr_window();
        }
    }

    pub(super) fn sync_taskmgr_hotkey(&mut self) {
        let want = self.cfg.current.taskmgr.replace_windows && !self.paused && self.cfg.has_confirmed_text();
        if want {
            if self.taskmgr_key.is_none() {
                self.taskmgr_key = TaskMgrKey::start(self.hwnd()).inspect_err(|e| log::debug(&format!("taskmgr hotkey failed: {e}"))).ok();
            }
        } else {
            self.taskmgr_key = None;
        }
    }

    pub(super) fn sync_taskmgr_config(&mut self) {
        if let Some(w) = self.taskmgr_window.as_mut().filter(|w| w.is_open()) {
            w.ui.apply_config(&self.cfg.current);
            w.set_always_on_top(self.cfg.current.taskmgr.always_on_top);
            self.redraw_taskmgr_window();
        }
        self.sync_taskmgr_hotkey();
    }

    pub(super) fn save_taskmgr_setting(&mut self, key: &'static str, value: &str) {
        if let Err(e) = crate::settings::edit::save_key("taskmgr", key, value) {
            log::debug(&format!("taskmgr setting save failed: {e}"));
        } else {
            self.reload_config();
        }
    }
}
