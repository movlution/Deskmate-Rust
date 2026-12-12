//! The island window's messages: input, timers, power and display changes,
//! routed to the methods that act on them.

use super::*;

impl App {
    fn track_leave(&mut self) {
        if self.tracking_leave {
            return;
        }
        let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd(), dwHoverTime: 0 };
        self.tracking_leave = unsafe { TrackMouseEvent(&mut tme).is_ok() };
    }

    fn hover_colour(&self) -> Rgba {
        let t = self.cfg.current.active_theme().text;
        Rgba(t.0, t.1, t.2, TAB_HOVER_ALPHA)
    }

    /// Answers a press on the part under (`x`, `y`) at once: its light
    /// darkens and gives way until it is let go (`release_part`). Parts that
    /// are dragged or take text show their own state instead.
    fn press_part(&mut self, x: f32, y: f32) {
        let Some(h) = hit_test(&self.hits, x, y).filter(|h| !h.drag) else { return };
        if !matches!(h.action, Action::SelectTab(_) | Action::Update) {
            let (r, s) = (h.rect, self.monitor.scale);
            let px = RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s };
            let _ = self.visual.set_highlight(Some(px), press_radius(r) * s, self.hover_colour());
            self.press_lit = Some(r);
        }
        if let Err(e) = self.visual.press(true, windows_animates()) {
            log::debug(&format!("island press failed: {e}"));
        }
    }

    /// Lets go of a held part; one lit only for the press fades out.
    pub(super) fn release_part(&mut self) {
        if let Err(e) = self.visual.press(false, windows_animates()) {
            log::debug(&format!("island release failed: {e}"));
        }
        if self.press_lit.take().is_some() {
            let _ = self.visual.set_highlight(None, 0.0, Rgba(0, 0, 0, 0));
        }
    }

    fn update_hover_highlight(&mut self, lparam: LPARAM) {
        if !can_interact_with_panel(self.size, self.content_shown) {
            return;
        }
        let (x, y) = self.dip_from_lparam(lparam);
        // Held down, it stays lit while the pointer stays on it.
        match self.press_lit {
            Some(r) if r.contains(x, y) => return,
            Some(_) => self.release_part(),
            None => {}
        }
        let s = self.monitor.scale;
        let col = self.hover_colour();
        let hit = hit_test(&self.hits, x, y).and_then(|h| match h.action {
            Action::SelectTab(_) => Some((h.rect, TAB_HOVER_RADIUS)),
            Action::Update => Some((h.rect, h.rect.h / 2.0)),
            _ => None,
        });
        let px = hit.map(|(r, _)| RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s });
        let rad = hit.map_or(0.0, |(_, r)| r * s);
        let _ = self.visual.set_highlight(px, rad, col);
    }

    /// Returns `Some` when the message was fully handled.
    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_APP_EVENT => {
                while let Ok(e) = self.rx.try_recv() {
                    self.on_event(e);
                }
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE => {
                // Transparency effects switched on/off: glass or dense tint.
                self.set_island_theme();
                if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize {
                    self.look_at_wallpaper(true);
                }
                None
            }
            WM_APP_SHOW => {
                self.set_paused(false);
                if wparam.0 == 1 {
                    self.open_settings();
                }
                Some(LRESULT(0))
            }
            WM_APP_ANIM_DONE => {
                if self.visual.is_current_anim(wparam.0) {
                    self.finish_shrink(true);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CONTENT => {
                self.kill_content_swap();
                if self.size != SizeClass::Expanded && !self.size.is_popup() {
                    self.finish_shrink(false);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SWITCH => {
                self.on_switch();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_DWELL => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_DWELL);
                }
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                if can_interact_with_panel(self.size, self.content_shown) {
                    self.redraw();
                    if !self.cursor_inside() && !self.collapse_pending && !held_open(self.held_until, Self::now_ms()) {
                        self.schedule_collapse();
                    }
                }
                None
            }
            WM_APP_FOREGROUND => {
                // Once more in a moment: some change after they have said so.
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SETTLE, SETTLE_MS, None);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                if !can_interact_with_panel(self.size, self.content_shown) {
                    let notification = self.size == SizeClass::Popup && matches!(self.popups.peek(), Some(PopupKind::Notification { .. }));
                    if press_opens(self.cfg.current.island.open_on, self.size, notification) {
                        self.open_from_pointer(unsafe { GetTickCount64() });
                        return Some(LRESULT(0));
                    }
                    // A notification's popup opens its app when clicked.
                    if self.size == SizeClass::Popup {
                        let (x, y) = self.dip_from_lparam(lparam);
                        self.press_part(x, y);
                    }
                    return Some(LRESULT(0));
                }
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some(h) = hit_test(&self.hits, x, y).filter(|h| h.drag).cloned() {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.dragging = Some((h.rect, h.action.clone()));
                    self.drag_to(x, false);
                }
                self.press = hit_test(&self.hits, x, y).and_then(|h| drag_out(&h.action)).map(|a| (x, y, a));
                // Not into a tab that is leaving, or not shown yet.
                if self.dragging.is_none() && self.switch.is_none() && self.with_active(|p, ctx| p.on_press(x, y, ctx)) {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.pressed_in = true;
                    self.redraw();
                }
                if self.dragging.is_none() && !self.pressed_in && self.switch.is_none() {
                    self.press_part(x, y);
                }
                self.touch = None;
                // A finger may swipe or scroll: it doesn't drag items out.
                if self.size == SizeClass::Expanded && self.dragging.is_none() && !self.pressed_in && touch::from_finger() {
                    self.press = None;
                    self.touch = Some(TouchDrag::new(x, y, y < TAB_ROW_HEIGHT));
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                }
                Some(LRESULT(0))
            }
            WM_CLIPBOARDUPDATE => {
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_CLIP, CLIP_SETTLE_MS, None);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_FLAP => {
                // `idle_clock` stops it once the clock has turned over.
                if self.size == SizeClass::Idle && self.content_shown {
                    self.redraw();
                } else {
                    self.flap = None;
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd()), TIMER_FLAP);
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_IDLE => {
                // The next minute (redrawing sets the timer again).
                if self.size == SizeClass::Idle && should_redraw_surface(self.content_shown, self.rest_changed()) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SETTLE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SETTLE);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_DAILY => {
                self.route_to_panels(&AppEvent::DailyWallpaper);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CLIP => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_CLIP);
                }
                self.route_to_panels(&AppEvent::ClipboardChanged);
                Some(LRESULT(0))
            }
            WM_CHAR if can_interact_with_panel(self.size, self.content_shown) => {
                let c = joined(&mut self.half_char, wparam.0 as u16);
                if c.is_some_and(|c| self.with_active(|p, ctx| p.on_char(c, ctx))) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_APP_PREVIEW => {
                if let (Some(p), Some(s)) = (&mut self.preview, Signal::from_id(wparam.0)) {
                    p.on_signal(s, lparam, &self.dev, self.cfg.current.active_theme());
                }
                Some(LRESULT(0))
            }
            WM_APP_PICKER => {
                if let Some(s) = picker::Signal::from_id(wparam.0) {
                    self.on_picker(s, lparam);
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // Alt+F4 while typing in the island.
                self.collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_KEYS => {
                self.update_hotkeys();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SHOT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SHOT);
                }
                self.take_shot(self.shot_whole);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_PREVIEW => {
                if let Some(p) = &mut self.preview {
                    p.on_timer();
                }
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                match Job::from_id(wparam.0) {
                    Some(Job::Search) if self.picker.is_none() => self.toggle_search(),
                    Some(Job::Screenshot) => self.take_shot(false),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN if can_interact_with_panel(self.size, self.content_shown) => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                if matches!(key, VK_PRIOR | VK_NEXT) && unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 {
                    let step = if key == VK_PRIOR { -1 } else { 1 };
                    let to = step_tab(self.shown_tab(), self.panels.len(), step);
                    self.select_tab(self.panels[to].id());
                    return Some(LRESULT(0));
                }
                if self.switch.is_none() && self.with_active(|p, ctx| p.on_key(key, ctx)) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // Alt let go after Alt+Space: no menu to go into.
            WM_SYSKEYUP | WM_SYSCHAR if self.size == SizeClass::Expanded => Some(LRESULT(0)),
            // Sideways (a tilted wheel, two fingers on a touchpad) goes from tab
            // to tab anywhere on the island: right is the next one.
            WM_MOUSEHWHEEL if self.size == SizeClass::Expanded => {
                self.turn_tabs(((wparam.0 >> 16) & 0xFFFF) as i16 as i32);
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL if self.size == SizeClass::Expanded => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                // The wheel tells where on the screen, everything else where in the window.
                let (sx, sy) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
                let s = self.monitor.scale;
                let (x, y) = ((sx - self.target_rect.left) as f32 / s, (sy - self.target_rect.top) as f32 / s);
                // Over the tabs it goes from tab to tab: down is the next one.
                if y < TAB_ROW_HEIGHT {
                    self.turn_tabs(-delta);
                    return Some(LRESULT(0));
                }
                if self.switch.is_some() || !self.content_shown {
                    return Some(LRESULT(0));
                }
                self.panels[self.active].on_hover(x, y);
                if self.panels[self.active].on_wheel(delta) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.touch.is_some() => {
                // A finger still down keeps the island open.
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                let (x, y) = self.dip_from_lparam(lparam);
                let notches = self.touch.as_mut().map_or(0, |t| t.move_to(x, y));
                if notches != 0 && y >= TAB_ROW_HEIGHT {
                    self.panels[self.active].on_hover(x, y);
                    if self.panels[self.active].on_wheel(notches) {
                        self.redraw();
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.press.is_some() => {
                if !can_interact_with_panel(self.size, self.content_shown) {
                    self.press = None;
                    return Some(LRESULT(0));
                }
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some((_, _, a)) = self.press.take_if(|(px, py, _)| (x - *px).hypot(y - *py) >= DRAG_START_DIP) {
                    self.panel_action(&a);
                }
                Some(LRESULT(0))
            }
            // Taken away (another window came up): no button-up follows.
            WM_CAPTURECHANGED => {
                self.release_part();
                self.dragging = None;
                self.press = None;
                self.pressed_in = false;
                self.dragging = None;
                self.press = None;
                // A finger kept the island open; with it gone, close as a
                // pointer that left would.
                if self.touch.take().is_some() && !self.cursor_inside() {
                    self.schedule_collapse();
                }
                None
            }
            WM_MOUSEMOVE if self.pressed_in => {
                if !can_interact_with_panel(self.size, self.content_shown) {
                    self.cancel_pointer_interaction();
                    return Some(LRESULT(0));
                }
                let (x, y) = self.dip_from_lparam(lparam);
                self.panels[self.active].on_press_move(x, y);
                self.redraw();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.dragging.is_some() => {
                if !can_interact_with_panel(self.size, self.content_shown) {
                    self.cancel_pointer_interaction();
                    return Some(LRESULT(0));
                }
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_to(x, false);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if self.size == SizeClass::Popup {
                    let (ix, iy) = self.island_px(lparam);
                    if ix < 0 || iy < 0 || ix >= self.target_rect.width() || iy >= self.target_rect.height() {
                        overlay::set_click_through(self.hwnd(), true);
                    }
                }
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.track_leave();
                self.update_hover_highlight(lparam);
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_leave = false;
                self.release_part();
                self.clear_hover_highlight();
                self.schedule_collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_COLLAPSE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.collapse_pending = false;
                if !self.cursor_inside() && !held_open(self.held_until, Self::now_ms()) && !self.panels[self.active].holds_open() {
                    self.collapse();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POLL => {
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POPUP => {
                self.show_current_popup();
                Some(LRESULT(0))
            }
            WM_INPUT => {
                if let Some(on) = sources::caps_lock_from_raw_input(lparam) {
                    self.on_event(AppEvent::CapsLock(on));
                }
                // DefWindowProc must still run for WM_INPUT cleanup.
                None
            }
            WM_POWERBROADCAST => {
                if let Some(b) = sources::brightness_from_broadcast(wparam, lparam) {
                    if self.brightness_primed {
                        self.on_event(AppEvent::Brightness(b));
                    }
                    self.brightness_primed = true;
                }
                Some(LRESULT(1))
            }
            WM_LBUTTONUP => {
                self.release_part();
                if let Some(t) = self.touch.take() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let (x, y) = self.dip_from_lparam(lparam);
                    let lift = t.lift(x, y);
                    match lift {
                        Lift::Tap => {}
                        Lift::NextTab => self.turn_tabs(WHEEL_NOTCH),
                        Lift::PreviousTab => self.turn_tabs(-WHEEL_NOTCH),
                        Lift::Close => self.collapse(),
                        Lift::Nothing => {}
                    }
                    // The finger held the close back; lifted off the island,
                    // it closes as a pointer that left would.
                    if !matches!(lift, Lift::Close) && !self.cursor_inside() {
                        self.schedule_collapse();
                    }
                    if t.moved() {
                        self.press = None;
                        return Some(LRESULT(0));
                    }
                }
                if self.dragging.is_some() {
                    // Finished before letting go: that runs WM_CAPTURECHANGED
                    // at once, which drops the drag.
                    let (x, _) = self.dip_from_lparam(lparam);
                    self.drag_to(x, true);
                    self.dragging = None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return Some(LRESULT(0));
                }
                self.press = None;
                if std::mem::take(&mut self.pressed_in) {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return Some(LRESULT(0));
                }
                let (x, y) = self.island_px(lparam);
                self.on_click(x, y);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TICK => {
                if can_interact_with_panel(self.size, self.content_shown) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_APP_TRAY => {
                let mouse = (lparam.0 as u32) & 0xFFFF;
                if mouse == WM_RBUTTONUP || mouse == WM_LBUTTONUP {
                    self.show_app_menu();
                }
                Some(LRESULT(0))
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.picker = None;
                self.refresh_monitor();
                self.on_foreground();
                taskbar::on_displays_changed();
                Some(LRESULT(0))
            }
            m if m == self.taskbar_created && m != 0 => {
                self.tray.readd();
                popup::osd::watch();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

/// The corners of a part lit while held: round like a tab, and never more
/// than half its height (DIP).
fn press_radius(r: RectF) -> f32 {
    TAB_HOVER_RADIUS.min(r.h / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_part_is_rounded_like_a_tab_but_never_more_than_it_is_tall() {
        assert_eq!(press_radius(RectF { x: 0.0, y: 0.0, w: 200.0, h: 40.0 }), TAB_HOVER_RADIUS);
        assert_eq!(press_radius(RectF { x: 0.0, y: 0.0, w: 20.0, h: 6.0 }), 3.0);
    }
}
