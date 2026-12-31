//! One Todo panel, handed between Notch and a dedicated native application window.
use super::*;
use crate::window::notes::{Window, Event, Input, open_generation};
use super::notes_window::{dock_action, DockAction};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindow, IsWindowVisible, ShowWindow, SW_MINIMIZE};

impl App {
    pub(super) fn todo_window_open(&self) -> bool {
        self.todo_window.as_ref().is_some_and(Window::is_open)
    }
    pub(super) fn is_detached(&self, id: PanelId) -> bool {
        (id == PanelId::Notes && self.notes_window_open()) || (id == PanelId::Todo && self.todo_window_open())
    }
    pub(super) fn focus_todo_window(&mut self)->bool { self.focus_todo_window_impl(true) }

    fn focus_todo_window_impl(&mut self,direct:bool)->bool {
        let Some(w)=self.todo_window.as_ref().filter(|w|w.is_open()) else{return false};
        if direct && let Some(g)=open_generation(w.hwnd){taskbar::cancel_detached_open(w.hwnd,g);}
        w.show();
        if let Some(g) = open_generation(w.hwnd) { taskbar::detached_sample(w.hwnd,g); }
        taskbar::redraw_notes();
        true
    }
    pub(super) fn activate_dock_todo(&mut self, display: &str, source: isize) {
        let state = if let Some(w) = self.todo_window.as_ref().filter(|w| w.is_open()) {
            let hwnd=w.hwnd;
            if !crate::window::notes::todo_owns(hwnd) || !unsafe { IsWindow(Some(hwnd)) }.as_bool() { return; }
            let minimized=unsafe { IsIconic(hwnd) }.as_bool();
            let active=!minimized && unsafe { IsWindowVisible(hwnd).as_bool() }
                && (unsafe { GetForegroundWindow() }==hwnd || taskbar::todo_dock_keyboard_origin(source,hwnd));
            Some((minimized,active))
        } else { None };
        match dock_action(state) {
            DockAction::Open => self.open_todo_from(Some(display),Some(source)),
            DockAction::Restore => {
                let accepted=self.todo_window.as_ref().is_some_and(|w| open_generation(w.hwnd).is_some_and(|g|
                    taskbar::detached_dock_motion(w.hwnd,g,source,taskbar::DetachedDockMotion::Restore)));
                if !accepted { self.focus_todo_window_impl(false); }
            }
            DockAction::Focus => { self.focus_todo_window(); }
            DockAction::Minimize => {
                if let Some(w)=self.todo_window.as_ref() {
                    let hwnd=w.hwnd;
                    if let Some(g)=open_generation(hwnd) { taskbar::detached_dock_motion(hwnd,g,source,taskbar::DetachedDockMotion::Minimize); }
                    let _=unsafe { ShowWindow(hwnd,SW_MINIMIZE) };
                    if let Some(g)=open_generation(hwnd) { taskbar::detached_sample(hwnd,g); }
                }
            }
        }
    }
    pub(super) fn open_todo_window(&mut self, requested: Option<&str>) {
        self.open_todo_from(requested,None);
    }
    fn open_todo_from(&mut self, requested: Option<&str>, source: Option<isize>) {
        let notch_idx = self.panels.iter().position(|p| p.id() == PanelId::Todo);
        if notch_idx.is_none() && self.desktop_todo.is_none() {
            self.desktop_todo = Some(crate::todo::panel::TodoPanel::new());
        }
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
        if let Some(idx) = notch_idx
            && self.size == SizeClass::Expanded
            && (self.active == idx || self.shown_tab() == idx)
        {
            self.collapse();
        }
        let hwnd = self.todo_window.as_ref().unwrap().hwnd;
        let (cfg, tx, dev) = (&self.cfg.current, &self.tx, &self.dev);
        let first_paint = {
            let mut ctx = Ctx { cfg, tx, hwnd, dev };
            let panel = if let Some(idx) = notch_idx {
                self.panels[idx].as_mut()
            } else {
                self.desktop_todo.as_mut().unwrap()
            };
            panel.on_open(&mut ctx);
            self.todo_window.as_mut().unwrap().prepare(&monitor);
            self.todo_window.as_mut().unwrap().paint(&ctx, &self.text, cfg.active_theme(), panel)
        };
        if let Err(e) = first_paint {
            log::debug(&format!("Todo first paint failed: {e}"));
            self.close_todo_window();
            self.show_action_error(tr("Couldn't open the Todo window.").into());
        } else {
            let w=self.todo_window.as_ref().unwrap();
            taskbar::detached_prepare_motion(w.hwnd);
            w.show();
            if let Some(g)=open_generation(w.hwnd) {
                taskbar::detached_sample(w.hwnd,g);
                if let Some(bar)=source {
                    taskbar::detached_dock_motion(w.hwnd,g,bar,taskbar::DetachedDockMotion::Launched);
                }
            }
            taskbar::redraw_notes();
        }
    }
    pub(super) fn close_todo_window(&mut self) {
        let Some(w) = self.todo_window.as_mut().filter(|w| w.is_open()) else { return };
        let hwnd = w.hwnd;
        w.hide();
        let (cfg, tx, dev) = (&self.cfg.current, &self.tx, &self.dev);
        let mut ctx = Ctx { cfg, tx, hwnd, dev };
        if let Some(panel) = productivity::shared_panel(&mut self.panels, PanelId::Todo, &mut self.desktop_todo) {
            panel.on_close(&mut ctx);
        }
        taskbar::redraw_notes();
        self.sync_desktop_productivity(false);
    }
    pub(super) fn redraw_todo_window(&mut self, model_changed: bool) {
        let Some(w) = self.todo_window.as_mut().filter(|w| w.is_open()) else { return };
        let hwnd = w.hwnd;
        if model_changed { w.invalidate_input(); }
        let (cfg, tx, dev, text) = (&self.cfg.current, &self.tx, &self.dev, &self.text);
        let ctx = Ctx { cfg, tx, hwnd, dev };
        let panel = productivity::shared_panel(&mut self.panels, PanelId::Todo, &mut self.desktop_todo);
        let Some(panel) = panel else { return };
        if let Err(e) = self.todo_window.as_mut().unwrap().paint(&ctx, text, cfg.active_theme(), panel) {
            self.todo_window.as_mut().unwrap().invalidate_input();
            log::debug(&format!("Todo paint failed: {e}"));
        }
    }
    pub(super) fn on_todo_window(&mut self, event: Event) {
        if !self.todo_window.as_ref().is_some_and(|w| w.accepts(event)) { return; }
        let hwnd=self.todo_window.as_ref().unwrap().hwnd;
        if event.input == Input::Close {
            let g=open_generation(hwnd);
            if let Some(g)=g { taskbar::detached_sample(hwnd,g); }
            self.close_todo_window();
            if let Some(g)=g.filter(|_| !unsafe { IsWindowVisible(hwnd) }.as_bool()) {
                taskbar::detached_closed(hwnd,g);
            }
            return;
        }
        if matches!(event.input, Input::Observe | Input::Layout) {
            if let Some(g)=open_generation(hwnd) { taskbar::detached_sample(hwnd,g); }
            taskbar::redraw_notes();
            if event.input == Input::Observe { return; }
        }
        let changed = {
            let (cfg, tx, dev) = (&self.cfg.current, &self.tx, &self.dev);
            let mut ctx = Ctx { cfg, tx, hwnd, dev };
            let panel = productivity::shared_panel(&mut self.panels, PanelId::Todo, &mut self.desktop_todo);
            let Some(panel) = panel else { return };
            self.todo_window.as_mut().unwrap().input(event.input, panel, &mut ctx)
        };
        if changed {
            self.redraw_todo_window(false);
            self.sync_desktop_productivity(false);
        }
    }
}
