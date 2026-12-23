//! One Todo panel, handed between Notch and a dedicated native application window.
use super::*;
use crate::window::notes::{Window, Event, Input};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindow, IsWindowVisible, ShowWindow, SW_MINIMIZE};

impl App {
    pub(super) fn todo_window_open(&self) -> bool {
        self.todo_window.as_ref().is_some_and(Window::is_open)
    }
    pub(super) fn is_detached(&self, id: PanelId) -> bool {
        (id == PanelId::Notes && self.notes_window_open()) || (id == PanelId::Todo && self.todo_window_open())
    }
    pub(super) fn focus_todo_window(&mut self) -> bool {
        let Some(w) = self.todo_window.as_ref().filter(|w| w.is_open()) else { return false };
        w.show();
        taskbar::redraw_notes();
        true
    }
    pub(super) fn activate_dock_todo(&mut self, display: &str, source: isize) {
        if let Some(w) = self.todo_window.as_ref().filter(|w| w.is_open()) {
            let hwnd = w.hwnd;
            if !crate::window::notes::todo_owns(hwnd) || !unsafe { IsWindow(Some(hwnd)) }.as_bool() { return; }
            let active = unsafe { !IsIconic(hwnd).as_bool() && IsWindowVisible(hwnd).as_bool() }
                && (unsafe { GetForegroundWindow() } == hwnd || taskbar::todo_dock_keyboard_origin(source, hwnd));
            if active {
                let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
                taskbar::redraw_notes();
                return;
            }
            self.focus_todo_window();
        } else {
            self.open_todo_window(Some(display));
        }
    }
    pub(super) fn open_todo_window(&mut self, requested: Option<&str>) {
        let Some(idx) = self.panels.iter().position(|p| p.id() == PanelId::Todo) else { return; };
        if self.focus_todo_window() { return; }
        let displays = monitors::enumerate();
        let monitor = requested.and_then(|id| displays.iter().find(|m| m.id == id))
            .or_else(|| displays.iter().find(|m| m.id == self.monitor.id))
            .or_else(|| displays.iter().find(|m| m.primary)).or_else(|| displays.first())
            .unwrap_or(&self.monitor).clone();
        if self.todo_window.is_none() {
            match Window::create_todo(&self.dev, &monitor, self.tx.clone()) {
                Ok(w) => self.todo_window = Some(w),
                Err(e) => {
                    log::debug(&format!("Todo window creation failed: {e}"));
                    self.show_action_error(tr("Couldn't open the Todo window.").into());
                    return;
                }
            }
        }
        // The same panel owns all drafts and the protected snapshot; never
        // render or accept compact input while the native surface owns it.
        if self.size == SizeClass::Expanded && (self.active == idx || self.shown_tab() == idx) { self.collapse(); }
        let w = self.todo_window.as_mut().unwrap();
        w.prepare(&monitor);
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd: w.hwnd, dev: &self.dev };
        self.panels[idx].on_open(&mut ctx);
        if let Err(e) = w.paint(&ctx, &self.text, self.cfg.current.active_theme(), self.panels[idx].as_mut()) {
            log::debug(&format!("Todo first paint failed: {e}"));
            self.close_todo_window();
            self.show_action_error(tr("Couldn't open the Todo window.").into());
        } else {
            // Native DWM is the one owner of the Todo window transition.
            self.todo_window.as_ref().unwrap().show();
            taskbar::redraw_notes();
        }
    }
    pub(super) fn close_todo_window(&mut self) {
        let Some(w) = self.todo_window.as_mut().filter(|w| w.is_open()) else { return };
        let hwnd = w.hwnd;
        w.hide();
        if let Some(panel) = self.panels.iter_mut().find(|p| p.id() == PanelId::Todo) {
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
            panel.on_close(&mut ctx);
        }
        taskbar::redraw_notes();
    }
    pub(super) fn redraw_todo_window(&mut self, model_changed: bool) {
        let Some(w) = self.todo_window.as_mut().filter(|w| w.is_open()) else { return };
        let Some(panel) = self.panels.iter_mut().find(|p| p.id() == PanelId::Todo) else { return };
        if model_changed { w.invalidate_input(); }
        let ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd: w.hwnd, dev: &self.dev };
        if let Err(e) = w.paint(&ctx, &self.text, self.cfg.current.active_theme(), panel.as_mut()) {
            w.invalidate_input();
            log::debug(&format!("Todo paint failed: {e}"));
        }
    }
    pub(super) fn on_todo_window(&mut self, event: Event) {
        if !self.todo_window.as_ref().is_some_and(|w| w.accepts(event)) { return; }
        if event.input == Input::Close { self.close_todo_window(); return; }
        if matches!(event.input, Input::Observe | Input::Layout) {
            taskbar::redraw_notes();
            if event.input == Input::Observe { return; }
        }
        let w = self.todo_window.as_mut().unwrap();
        let Some(panel) = self.panels.iter_mut().find(|p| p.id() == PanelId::Todo) else { return };
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd: w.hwnd, dev: &self.dev };
        if w.input(event.input, panel.as_mut(), &mut ctx) { self.redraw_todo_window(false); }
    }
}
