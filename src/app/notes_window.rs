//! Single-model handoff between the compact Notch and the native Notes window.
use super::*;
use crate::window::notes::{Event, Input, Window, open_generation};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindow, IsWindowVisible, SW_MINIMIZE, ShowWindow};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DockAction {
    Open,
    Restore,
    Focus,
    Minimize,
}

/// State is sampled at dispatch, not remembered from a previous click.
/// A minimized editor is still open and owns the only Notes panel.
pub(super) fn dock_action(state: Option<(bool, bool)>) -> DockAction {
    match state {
        None => DockAction::Open,
        Some((true, _)) => DockAction::Restore,
        Some((false, true)) => DockAction::Minimize,
        Some((false, false)) => DockAction::Focus,
    }
}

impl App {
    pub(super) fn activate_dock_notes(&mut self, display: &str, source: isize) {
        let state = if let Some(window) = self.notes_window.as_ref().filter(|w| w.is_open()) {
            let hwnd = window.hwnd;
            if !crate::window::notes::owns(hwnd) || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                return;
            }
            let minimized = unsafe { IsIconic(hwnd) }.as_bool();
            let foreground =
                !minimized && unsafe { IsWindowVisible(hwnd).as_bool() } && (unsafe { GetForegroundWindow() } == hwnd || taskbar::notes_dock_keyboard_origin(source, hwnd));
            Some((minimized, foreground))
        } else {
            None
        };
        match dock_action(state) {
            DockAction::Open => self.open_notes_from(Some(display), Some(source)),
            DockAction::Restore => {
                let accepted = self.notes_window.as_ref().is_some_and(|w| open_generation(w.hwnd).is_some_and(|g|
                    taskbar::detached_dock_motion(w.hwnd, g, source, taskbar::DetachedDockMotion::Restore)
                ));
                if !accepted { self.focus_notes_window_impl(false); }
            }
            // Focusing an already visible editor is not a launch or a restore.
            DockAction::Focus => { self.focus_notes_window(); }
            DockAction::Minimize => {
                if let Some(window) = self.notes_window.as_ref() {
                    // Native state only: do not hide/close the editor,
                    // replace the panel, or start another saver.
                    let hwnd = window.hwnd;
                    if let Some(g) = open_generation(hwnd) {
                        taskbar::detached_dock_motion(hwnd, g, source, taskbar::DetachedDockMotion::Minimize);
                    }
                    let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
                    if let Some(g) = open_generation(hwnd) { taskbar::detached_sample(hwnd, g); }
                }
            }
        }
    }

    pub(super) fn notes_window_open(&self) -> bool {
        self.notes_window.as_ref().is_some_and(Window::is_open)
    }

    pub(super) fn focus_notes_window(&self) -> bool { self.focus_notes_window_impl(true) }

    fn focus_notes_window_impl(&self,direct:bool)->bool {
        let Some(window)=self.notes_window.as_ref().filter(|w|w.is_open()) else{return false};
        if direct && let Some(g)=open_generation(window.hwnd){taskbar::cancel_detached_open(window.hwnd,g);}
        window.show();
        if let Some(g) = open_generation(window.hwnd) { taskbar::detached_sample(window.hwnd, g); }
        true
    }

    pub(super) fn open_notes_window(&mut self, requested: Option<&str>) {
        self.open_notes_from(requested, None);
    }

    fn open_notes_from(&mut self, requested: Option<&str>, source: Option<isize>) {
        let notch_index = self.panels.iter().position(|panel| panel.id() == PanelId::Notes);
        if notch_index.is_none() && self.desktop_notes.is_none() {
            self.desktop_notes = Some(crate::notes::panel::NotesPanel::new());
        }
        if self.focus_notes_window() {
            return;
        }
        let displays = monitors::enumerate();
        let monitor = requested
            .and_then(|id| displays.iter().find(|m| m.id == id))
            .or_else(|| displays.iter().find(|m| m.id == self.monitor.id))
            .or_else(|| displays.iter().find(|m| m.primary))
            .or_else(|| displays.first())
            .unwrap_or(&self.monitor)
            .clone();
        if self.notes_window.is_none() {
            match Window::create(&self.dev, &monitor, self.tx.clone()) {
                Ok(window) => self.notes_window = Some(window),
                Err(e) => {
                    log::debug(&format!("Notes window creation failed: {e}"));
                    self.show_action_error(tr("Couldn't open the Notes window.").into());
                    return;
                }
            }
        }
        if let Some(index) = notch_index
            && self.size == SizeClass::Expanded
            && (self.active == index || self.shown_tab() == index)
        {
            // Remove compact input and cached hit geometry before the full
            // surface can draw; the outgoing bitmap is only a transition.
            self.collapse_with_notes_handoff(true);
        }

        let hwnd = self.notes_window.as_ref().unwrap().hwnd;
        let (cfg, tx, dev, text) = (&self.cfg.current, &self.tx, &self.dev, &self.text);
        let result = {
            let mut ctx = Ctx { cfg, tx, hwnd, dev };
            let panel = if let Some(index) = notch_index {
                self.panels[index].as_mut()
            } else {
                self.desktop_notes.as_mut().unwrap()
            };
            panel.on_open(&mut ctx);
            let window = self.notes_window.as_mut().unwrap();
            window.prepare(&monitor);
            window.paint(&ctx, text, cfg.active_theme(), panel)
        };
        if let Err(e) = result {
            log::debug(&format!("Notes window first frame failed: {e}"));
            self.close_notes_window();
            self.show_action_error(tr("Couldn't open the Notes window.").into());
        } else {
            let window = self.notes_window.as_ref().unwrap();
            // Apply the per-window policy before the first visible frame.
            taskbar::detached_prepare_motion(window.hwnd);
            window.show();
            if let Some(g) = open_generation(window.hwnd) {
                taskbar::detached_sample(window.hwnd, g);
                if let Some(bar) = source {
                    taskbar::detached_dock_motion(window.hwnd, g, bar, taskbar::DetachedDockMotion::Launched);
                }
            }
            taskbar::redraw_notes();
        }
    }

    pub(super) fn close_notes_window(&mut self) {
        let Some(window) = self.notes_window.as_mut().filter(|w| w.is_open()) else { return };
        window.hide();
        taskbar::redraw_notes();
        if let Some(panel) = productivity::shared_panel(&mut self.panels, PanelId::Notes, &mut self.desktop_notes) {
            panel.notes_handoff();
        }
        self.sync_desktop_productivity(false);
    }

    pub(super) fn redraw_notes_window(&mut self, model_changed: bool) {
        let Some(window) = self.notes_window.as_mut().filter(|w| w.is_open()) else { return };
        let hwnd = window.hwnd;
        if model_changed {
            // A storage completion or config/layout refresh might replace
            // an index-based hit underneath a button already pressed.
            window.invalidate_input();
        }
        let (cfg, tx, dev, text) = (&self.cfg.current, &self.tx, &self.dev, &self.text);
        let ctx = Ctx { cfg, tx, hwnd, dev };
        let panel = productivity::shared_panel(&mut self.panels, PanelId::Notes, &mut self.desktop_notes);
        let Some(panel) = panel else { return };
        if let Err(e) = self.notes_window.as_mut().unwrap().paint(&ctx, text, cfg.active_theme(), panel) {
            self.notes_window.as_mut().unwrap().invalidate_input();
            log::debug(&format!("Notes window draw failed: {e}"));
        }
    }

    pub(super) fn on_notes_window(&mut self, event: Event) {
        if !self.notes_window.as_ref().is_some_and(|w| w.accepts(event)) {
            return;
        }
        let hwnd = self.notes_window.as_ref().unwrap().hwnd;
        if event.input == Input::Close {
            // Only an explicit user close may get a close card. Configuration
            // retirement, failed first paint, or an already-iconic editor must not.
            let g = open_generation(hwnd);
            if let Some(g) = g { taskbar::detached_sample(hwnd, g); }
            self.close_notes_window();
            if let Some(g) = g.filter(|_| !unsafe { IsWindowVisible(hwnd) }.as_bool()) {
                taskbar::detached_closed(hwnd, g);
            }
            return;
        }
        if matches!(event.input, Input::Observe | Input::Layout) {
            if let Some(g) = open_generation(hwnd) { taskbar::detached_sample(hwnd, g); }
            if event.input == Input::Observe { return; }
        }
        let changed = {
            let (cfg, tx, dev) = (&self.cfg.current, &self.tx, &self.dev);
            let mut ctx = Ctx { cfg, tx, hwnd, dev };
            let panel = productivity::shared_panel(&mut self.panels, PanelId::Notes, &mut self.desktop_notes);
            let Some(panel) = panel else { return };
            self.notes_window.as_mut().unwrap().input(event.input, panel, &mut ctx)
        };
        if changed {
            self.redraw_notes_window(false);
            self.sync_desktop_productivity(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_click_uses_native_minimize_restore_focus_and_first_open() {
        assert_eq!(dock_action(None), DockAction::Open);
        assert_eq!(dock_action(Some((false, true))), DockAction::Minimize);
        assert_eq!(dock_action(Some((true, false))), DockAction::Restore);
        assert_eq!(dock_action(Some((false, false))), DockAction::Focus);
        assert_eq!(dock_action(Some((true, true))), DockAction::Restore);
    }
}
