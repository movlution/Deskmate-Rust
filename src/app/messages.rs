//! The island window's messages: input, timers, power and display changes,
//! routed to the methods that act on them.

use super::*;
use windows::Win32::UI::WindowsAndMessaging::{HTTRANSPARENT, WM_IME_CHAR, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KILLFOCUS, WM_NCHITTEST};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_SPACE};

// B01: an up event is not proof that this control was pressed.
fn same_click(pressed: Option<&Action>, released: Option<&Action>) -> bool {
    pressed.is_some() && pressed == released
}

fn next_keyboard_action(current: Option<usize>, total: usize, backward: bool) -> Option<usize> {
    if total == 0 {
        return None;
    }
    Some(match (current, backward) {
        (Some(i), true) if i > 0 => i - 1,
        (_, true) => total - 1,
        (Some(i), false) => (i + 1) % total,
        (None, false) => 0,
    })
}

// B07: a scheduled pointer-leave cannot interrupt capture or keyboard edits.
fn may_collapse(inside: bool, held: bool, busy: bool) -> bool {
    !inside && !held && !busy
}

impl App {
    fn focus_notch(&mut self) {
        if !can_open_tab(self.paused, self.presence) {
            return;
        }
        if self.notch_keys.has_keyboard() {
            self.collapse();
            return;
        }
        if self.size != SizeClass::Expanded {
            self.pick_first_tab();
            self.expand();
        }
        if self.size == SizeClass::Expanded {
            self.notch_keys.focus(self.hwnd());
            self.key_focus = Some(Action::SelectTab(self.panels[self.shown_tab()].id()));
            self.redraw();
        }
    }

    fn move_notch_focus(&mut self, backward: bool) {
        let candidates: Vec<_> = self.hits.iter().filter(|h| !h.drag || self.panels[self.active].slider_value(&h.action).is_some()).map(|h| &h.action).collect();
        if candidates.is_empty() {
            return;
        }
        let current = self.key_focus.as_ref().and_then(|focus| candidates.iter().position(|candidate| *candidate == focus));
        let next = next_keyboard_action(current, candidates.len(), backward);
        self.key_focus = next.map(|i| candidates[i].clone());
        self.redraw();
    }

    fn track_leave(&mut self) {
        if self.tracking_leave {
            return;
        }
        let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd(), dwHoverTime: 0 };
        self.tracking_leave = unsafe { TrackMouseEvent(&mut tme).is_ok() };
    }

    /// Draw the small mark in physical coordinates, independently of the
    /// rectangle used for targeting and the held-pointer lifetime.
    fn show_notch_mark(&mut self, mark: Option<NotchMark>) {
        let s = self.monitor.scale;
        let (px, radius, ink) = mark.map_or((None, 0.0, Rgba(0, 0, 0, 0)), |mark| {
            let r = mark.rect;
            let rect = RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s };
            (Some(rect), mark.radius * s, mark.ink(&self.cfg.current.notch_content_theme()))
        });
        let _ = self.visual.set_notch_highlight(px, radius, ink, windows_animates());
    }

    /// Answers a press on the part under (`x`, `y`) at once: its light
    /// darkens and gives way until it is let go (`release_part`). Parts that
    /// are dragged or take text show their own state instead.
    fn press_part(&mut self, x: f32, y: f32) {
        self.clear_notch_ack();
        let Some(h) = hit_test(&self.hits, x, y).filter(|h| feedback_button(h)) else { return };
        // Touch and fast entry do not necessarily send WM_MOUSEMOVE first.
        let mark = notch_pressed_mark(&self.hits, h);
        self.press_lit = Some(h.rect);
        self.show_notch_mark(Some(mark));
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
            self.show_notch_mark(None);
        }
    }

    pub(super) fn clear_notch_ack(&mut self) {
        if self.ack_hit.take().is_some() { let _ = self.visual.clear_notch_ack(); }
    }

    pub(super) fn replace_notch_hits(&mut self, next: Vec<HitRegion>) {
        if self.ack_hit.is_some_and(|i| !ack_still_matches(&self.hits, &next, i)) { self.clear_notch_ack(); }
        self.hits = next;
    }

    pub(super) fn acknowledge_notch_action(&mut self, a: &Action, at:Option<usize>) {
        // Pointer provides the specific original hit (two buttons can have the same intent).
        let i=match at {Some(i)=>i,None=>match self.hits.iter().position(|h| &h.action==a) {Some(i)=>i,None=>return}};
        let Some(h)=self.hits.get(i).filter(|h| &h.action==a && feedback_button(h)) else {return};
        let Some(r) = acknowledgement_mark(&self.hits, h) else {return};
        let s = self.monitor.scale;
        let r = RectF {x:r.x*s, y:r.y*s, w:r.w*s, h:r.h*s};
        let c = self.cfg.current.notch_content_theme().accent_ink();
        let ink = Rgba(c.0,c.1,c.2,0xe8);
        if self.visual.notch_ack(r, ink, windows_animates()).is_ok() { self.ack_hit = Some(i); }
    }

    fn update_hover_highlight(&mut self, lparam: LPARAM) {
        if !can_interact_with_panel(self.size, self.content_shown) && !self.is_interactive_notification_popup() {
            return;
        }
        let (x, y) = self.dip_from_lparam(lparam);
        use crate::window::cursor::{self, Target};
        cursor::hover(self.hwnd(), match hit_test(&self.hits, x, y) {
            Some(h) if h.drag => Target::Slider,
            Some(h) if is_edit_target(&h.action) => Target::Text,
            Some(h) if feedback_button(h) => Target::Button,
            _ => Target::Arrow,
        });
        // Held down, it stays lit while the pointer stays on it.
        match self.press_lit {
            Some(r) if r.contains(x, y) => return,
            Some(_) => self.release_part(),
            None => {}
        }
        let mark = notch_hover_mark(&self.hits, x, y);
        self.show_notch_mark(mark);
    }

    fn arm_event_continuation(&mut self) {
        // WM_TIMER is lower priority than queued hardware input; keeping the
        // wake latch claimed prevents producers posting another WM_APP_EVENT.
        self.event_retry_armed = unsafe { SetTimer(Some(self.hwnd()), TIMER_EVENT_RETRY, 10, None) } != 0;
        if !self.event_retry_armed {
            self.tx.begin_drain();
            self.tx.wake_ui();
        }
    }

    pub(super) fn cancel_click_open(&mut self) {
        if self.pending_click_open.take().is_some() {
            unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_CLICK_OPEN_RETRY); }
        }
    }

    fn retry_click_open(&mut self) {
        let Some((deadline, tries)) = self.pending_click_open else { return };
        if Self::now_ms() > deadline || tries == 0 || self.paused || self.presence == Presence::Hidden
            || self.picker.is_some() || self.size == SizeClass::Expanded
            || self.cfg.current.island.open_on != OpenOn::Click {
            self.cancel_click_open();
            return;
        }
        let notif = self.size == SizeClass::Popup && matches!(self.popups.peek(), Some(PopupKind::Notification { .. }));
        if notif { self.cancel_click_open(); return; }
        self.pending_click_open = Some((deadline, tries - 1));
        self.open_from_pointer(Self::now_ms());
        if self.size == SizeClass::Expanded { self.cancel_click_open(); }
    }

    /// Returns `Some` when the message was fully handled.
    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            overlay::PRESENT => {
                if !self.startup_presented {
                    // Initialization may have pumped native messages for a
                    // while. Revalidate while the HWND is still unpublished.
                    if self.cfg.current.island.hide_in_fullscreen && !self.paused { self.on_foreground(); }
                    self.startup_presented = true;
                    self.present_visibility();
                    self.sync_notch_access();
                    // A nested native loop during initialization may have consumed
                    // a queued wake before our handler existed. Drain after attach.
                    self.tx.urgent_delivered();
                    self.tx.claim_wake();
                    self.arm_event_continuation();
                    self.sync_raw_keyboard();
                    if crate::platform::keyhook::is_active() {
                        crate::platform::keyhook::rearm();
                        unsafe {
                            SetTimer(Some(self.hwnd()), TIMER_KEYHOOK_SETTLE, KEYHOOK_SETTLE_MS, None);
                        }
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_KEYHOOK_SETTLE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_KEYHOOK_SETTLE);
                }
                if !self.paused && crate::platform::keyhook::is_active() {
                    crate::platform::keyhook::rearm();
                }
                Some(LRESULT(0))
            }
            crate::window::notch_access::ACT => {
                self.notch_access_action();
                Some(LRESULT(0))
            }
            WM_NCHITTEST if !self.owns_pointer_sequence() => {
                // A drag can reach the transparent part between two cursor
                // polls. Screen coordinates are signed on secondary monitors.
                let x = i32::from(lparam.0 as i16);
                let y = i32::from((lparam.0 >> 16) as i16);
                if !self.target_rect.contains(x, y) {
                    if !self.rest_region.bounded() { overlay::set_click_through(self.hwnd(), true); }
                    Some(LRESULT(HTTRANSPARENT as isize))
                } else {
                    None
                }
            }
            WM_APP_EVENT | WM_TIMER if msg == WM_APP_EVENT || wparam.0 == TIMER_EVENT_RETRY => {
                let urgent = msg == WM_APP_EVENT && wparam.0 == 1;
                if urgent { self.tx.urgent_delivered(); }
                if msg == WM_APP_EVENT && self.event_retry_armed && !urgent { return Some(LRESULT(0)); }
                if msg == WM_TIMER || urgent {
                    let _ = unsafe { KillTimer(Some(self.hwnd()), TIMER_EVENT_RETRY) };
                    self.event_retry_armed = false;
                }
                self.tx.claim_wake();
                self.batch_paint = Some(false);
                let began = std::time::Instant::now();
                let may_have_more = crate::events::drain_turn(
                    || {
                        let Some(event) = self.deferred_event.take().or_else(|| self.rx.try_recv().ok()) else { return false };
                        self.on_event(event);
                        true
                    },
                    || began.elapsed() >= std::time::Duration::from_millis(4),
                );
                if self.batch_paint.take() == Some(true) && should_redraw_surface(self.content_shown, self.rest_changed()) {
                    self.redraw();
                }
                if may_have_more {
                    self.arm_event_continuation();
                } else {
                    self.tx.begin_drain();
                    // Close the empty→unclaimed race: a producer may have queued
                    // its event just before the latch was released.
                    if let Ok(event) = self.rx.try_recv() {
                        self.deferred_event = Some(event);
                        if self.tx.claim_wake() { self.arm_event_continuation(); }
                    }
                }
                Some(LRESULT(0))
            }
            windows::Win32::UI::WindowsAndMessaging::WM_DWMCOLORIZATIONCOLORCHANGED => {
                self.refresh_windows_accent();
                None
            }
            WM_SETTINGCHANGE => {
                crate::window::cursor::sync(&self.cfg.current, self.paused);
                self.refresh_windows_accent();
                // Transparency effects switched on/off: glass or dense tint.
                self.set_island_theme();
                self.sync_preview_visual_theme();
                if !windows_animates() {
                    let _ = self.visual.finish_notch_decorations();
                    self.popups.discard_celebrations();
                    self.finish_switch();
                    if !self.shape_at_rest && !self.paused && self.place(self.size, false).is_ok() {
                        self.finish_shrink(true);
                    }
                    if self.content_shown {
                        let _ = self.visual.set_content_opacity(1.0);
                    }
                    self.redraw();
                    self.update_bars();
                }
                if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize {
                    self.look_at_wallpaper(true);
                }
                None
            }
            WM_APP_SHOW => {
                self.set_paused(false);
                match wparam.0 {
                    1 => self.open_settings(),
                    2 => self.open_taskmgr_window(),
                    code if code == crate::window::notes::DetachedApp::Notes.show_code() => {
                        self.open_notes_window(None);
                        if let Some(window) = &self.notes_window { window.focus_from_start(); }
                    }
                    code if code == crate::window::notes::DetachedApp::Todo.show_code() => {
                        self.open_todo_window(None);
                        if let Some(window) = &self.todo_window { window.focus_from_start(); }
                    }
                    _ => {}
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
                self.on_content_swap();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CONFIG_RETRY => {
                self.retry_config();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SWITCH => {
                self.on_switch();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CLICK_OPEN_RETRY => {
                self.retry_click_open();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_DWELL => {
                self.arm_dwell(None);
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
                foreground::received();
                // Once more in a moment: some change after they have said so.
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SETTLE, SETTLE_MS, None);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                self.cancel_click_open();
                // A previous release might have landed in another window.
                self.opening_press = false;
                self.click_press = None;
                self.key_focus = None;
                self.editor_focus = None;
                if !can_interact_with_panel(self.size, self.content_shown) {
                    let notification = self.size == SizeClass::Popup && matches!(self.popups.peek(), Some(PopupKind::Notification { .. }));
                    if press_opens(self.cfg.current.island.open_on, self.size, notification) {
                        self.open_from_pointer(unsafe { GetTickCount64() });
                        self.opening_press = true;
                        // A transient native region rejection must not consume a
                        // genuine click. Retry only its semantic open intent,
                        // not raw input, with a short bounded lifetime.
                        if self.size != SizeClass::Expanded && !self.paused && self.presence != Presence::Hidden && self.picker.is_none() {
                            if unsafe { SetTimer(Some(self.hwnd()), TIMER_CLICK_OPEN_RETRY, 16, None) } != 0 {
                                self.pending_click_open = Some((Self::now_ms().saturating_add(120), 3));
                            }
                        }
                        return Some(LRESULT(0));
                    }
                    // A notification's popup opens its app when clicked.
                    if self.size == SizeClass::Popup {
                        let (x, y) = self.dip_from_lparam(lparam);
                        self.click_press = hit_test(&self.hits, x, y).map(|h| h.action.clone());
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
                let (pressed_editor, dismissed) = if self.dragging.is_none() && self.switch.is_none() {
                    self.with_active(|p, ctx| {
                        let was_open = p.has_transient_input();
                        let pressed = p.on_press(x, y, ctx);
                        (pressed, was_open && !p.has_transient_input())
                    })
                } else {
                    (false, false)
                };
                if pressed_editor {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.pressed_in = true;
                    self.editor_focus = hit_test(&self.hits, x, y).filter(|h| self.is_notch_field(&h.action)).map(|h| h.action.clone());
                    self.redraw();
                } else if dismissed {
                    self.redraw();
                }
                if self.dragging.is_none() && !self.pressed_in {
                    self.click_press = hit_test(&self.hits, x, y).map(|h| h.action.clone());
                    if self.switch.is_none() {
                        self.press_part(x, y);
                    }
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
            WM_TIMER if wparam.0 == TIMER_FRAMES => {
                self.on_frames_timer();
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
            WM_IME_STARTCOMPOSITION | WM_IME_ENDCOMPOSITION if can_interact_with_panel(self.size, self.content_shown) && matches!(self.panels[self.active].id(), PanelId::Notes | PanelId::Todo) => {
                if self.with_active(|p, _| p.on_text_composition(msg == WM_IME_STARTCOMPOSITION)) {
                    self.redraw();
                }
                None
            }
            WM_KILLFOCUS if can_interact_with_panel(self.size, self.content_shown) => {
                if self.with_active(|p, _| {
                    let dismissed = p.dismiss_transient_input();
                    p.on_text_composition(false) || dismissed
                }) {
                    self.redraw();
                }
                None
            }
            WM_CHAR | WM_IME_CHAR if can_interact_with_panel(self.size, self.content_shown) && (msg == WM_CHAR || self.panels[self.active].id() == PanelId::Notes) => {
                let input = crate::panels::TextInput {
                    physical: msg == WM_CHAR && ((lparam.0 >> 16) & 0xff) != 0,
                    repeat: lparam.0 & (1 << 30) != 0,
                    shift: unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0,
                };
                let suppress_escape = std::mem::take(&mut self.suppress_escape_collapse);
                let c = joined(&mut self.half_char, wparam.0 as u16);
                if let Some(ch) = c
                    && self.notch_keys.has_keyboard()
                {
                    // Handle text-producing navigation keys here, not in both
                    // KEYDOWN and CHAR. Enter that focuses a field must not
                    // submit that field or insert a stray newline as well.
                    if ch == '\t' {
                        if self.with_active(|p, _| p.dismiss_transient_input()) {
                            self.redraw();
                        }
                        self.move_notch_focus(input.shift);
                        return Some(LRESULT(0));
                    }
                    if ch == '\u{1b}' && !self.panels[self.active].holds_open() {
                        if !suppress_escape {
                            self.collapse();
                        }
                        return Some(LRESULT(0));
                    }
                    if let Some(action) = self.key_focus.clone() {
                        if matches!(ch, '\r' | ' ') && lparam.0 & (1 << 30) == 0 && self.hits.iter().any(|h| h.action == action && !h.drag) {
                            let ctrl = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0;
                            self.activate_access_action_with_modifiers(&action, input.shift, ctrl);
                        }
                        return Some(LRESULT(0));
                    }
                }
                if c.is_some_and(|c| self.with_active(|p, ctx| p.on_text_input(c, input, ctx))) {
                    self.redraw();
                    if matches!(self.panels[self.active].id(), PanelId::Todo | PanelId::Notes | PanelId::Calendar) {
                        self.sync_desktop_productivity(false);
                    }
                }
                Some(LRESULT(0))
            }
            crate::events::WM_APP_TASKMGR => {
                if self.cfg.current.taskmgr.replace_windows && !self.paused {
                    self.open_taskmgr_window();
                }
                Some(LRESULT(0))
            }
            crate::events::WM_APP_ALT_TAB => {
                self.switcher.input(wparam, lparam, &self.dev, &self.cfg.current);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_ALT_TAB => {
                self.switcher.frame(&self.dev, &self.cfg.current);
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
                if let Some(whole) = self.shot_whole.take() { self.take_shot(whole); }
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
                    Some(Job::Search) if self.picker.is_none() => {
                        self.key_focus = None;
                        self.toggle_search();
                    }
                    Some(Job::Notch) if self.picker.is_none() => self.focus_notch(),
                    Some(Job::Screenshot) => self.take_shot(false),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN if can_interact_with_panel(self.size, self.content_shown) => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
                let ctrl = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0;
                if self.notch_keys.has_keyboard()
                    && let Some(action) = self.key_focus.clone()
                {
                    if self.hits.iter().any(|hit| hit.drag && hit.action == action)
                        && let Some(value) = self.panels[self.active].slider_value(&action)
                        && let Some(value) = super::access::new_slider_value(value, key)
                    {
                        self.panel_action(&drag_action(&action, value, true));
                        return Some(LRESULT(0));
                    }
                    if ctrl && matches!(key, VK_SPACE | VK_RETURN) && lparam.0 & (1 << 30) == 0 && self.hits.iter().any(|h| h.action == action && !h.drag) {
                        self.activate_access_action_with_modifiers(&action, shift, ctrl);
                        return Some(LRESULT(0));
                    }
                }
                if matches!(key, VK_PRIOR | VK_NEXT) && ctrl {
                    let step = if key == VK_PRIOR { -1 } else { 1 };
                    let to = step_tab(self.shown_tab(), self.panels.len(), step);
                    let id = self.panels[to].id();
                    self.select_tab(id);
                    if self.notch_keys.has_keyboard() {
                        self.key_focus = Some(Action::SelectTab(id));
                    }
                    return Some(LRESULT(0));
                }
                if self.switch.is_none() && self.with_active(|p, ctx| p.on_key_with_modifiers(key, shift, ctrl, ctx)) {
                    if key == VK_ESCAPE {
                        self.suppress_escape_collapse = true;
                    }
                    self.redraw();
                    if matches!(self.panels[self.active].id(), PanelId::Todo | PanelId::Notes | PanelId::Calendar) {
                        self.sync_desktop_productivity(false);
                    }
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
                    self.click_press = None;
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
                self.click_press = None;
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
                        self.resume_notification_popup();
                        self.release_part();
                        self.clear_hover_highlight();
                        return Some(LRESULT(0));
                    }
                    if self.is_interactive_notification_popup() {
                        self.pause_notification_popup();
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
                if !self.owns_pointer_sequence() {
                    self.click_press = None;
                }
                self.resume_notification_popup();
                self.release_part();
                self.clear_hover_highlight();
                self.schedule_collapse();
                Some(LRESULT(0))
            }
            WM_RBUTTONUP if self.is_interactive_notification_popup() => {
                let (ix, iy) = self.island_px(lparam);
                if ix >= 0 && iy >= 0 && ix < self.target_rect.width() && iy < self.target_rect.height() {
                    self.dismiss_notification_popup();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_COLLAPSE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                if !self.collapse_pending { return Some(LRESULT(0)); }
                let now = Self::now_ms();
                if now < self.collapse_due {
                    let remaining = self.collapse_due.saturating_sub(now).clamp(1, u64::from(u32::MAX)) as u32;
                    unsafe { SetTimer(Some(self.hwnd()), TIMER_COLLAPSE, remaining, None); }
                    return Some(LRESULT(0));
                }
                self.collapse_pending = false;
                let held = held_open(self.held_until, Self::now_ms()) || self.panels[self.active].holds_open() || self.notch_keys.has_keyboard();
                let busy = self.owns_pointer_sequence() || self.picker.is_some();
                if may_collapse(self.cursor_inside(), held, busy) {
                    self.collapse();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POLL => {
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POPUP => {
                if self.presence == Presence::Hidden {
                    let _ = unsafe { KillTimer(Some(self.hwnd()), TIMER_POPUP) };
                } else { self.show_current_popup(); }
                Some(LRESULT(0))
            }
            crate::events::WM_APP_CAPS_LOCK => {
                if self.cfg.current.popups.caps_lock {
                    self.on_event(AppEvent::CapsLock(wparam.0 != 0));
                }
                Some(LRESULT(0))
            }
            WM_INPUT => {
                if let Some(ev) = sources::raw_keyboard_input(lparam) {
                    let msg_time = unsafe { windows::Win32::UI::WindowsAndMessaging::GetMessageTime() } as u32;
                    crate::platform::keyhook::note_raw_keyboard(Self::now_ms(), msg_time, ev.vkey, ev.up);
                    if self.cfg.current.popups.caps_lock
                        && let Some(on) = ev.caps_lock_on
                    {
                        self.on_event(AppEvent::CapsLock(on));
                    }
                }
                // DefWindowProc must still run for WM_INPUT cleanup.
                None
            }
            windows::Win32::UI::WindowsAndMessaging::WM_WTSSESSION_CHANGE => {
                let (cancel_switcher, rearm_and_resume) = session_change_actions(wparam.0 as u32);
                if cancel_switcher {
                    self.switcher.cancel();
                }
                if rearm_and_resume {
                    crate::platform::keyhook::rearm();
                    crate::taskbar::on_session_resume();
                }
                Some(LRESULT(0))
            }
            WM_POWERBROADCAST => {
                let (cancel_switcher, rearm_and_resume) = power_broadcast_actions(wparam.0 as u32);
                if cancel_switcher {
                    self.switcher.cancel();
                }
                if rearm_and_resume {
                    crate::platform::keyhook::rearm();
                    crate::taskbar::on_session_resume();
                }
                if let Some(b) = sources::brightness_from_broadcast(wparam, lparam) {
                    if self.brightness_primed {
                        self.on_event(AppEvent::Brightness(b));
                    }
                    self.brightness_primed = true;
                }
                Some(LRESULT(1))
            }
            WM_LBUTTONUP => {
                let pressed = self.click_press.take();
                if std::mem::take(&mut self.opening_press) {
                    // The matching down opened the island, not a control in it.
                    return Some(LRESULT(0));
                }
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
                let (dx, dy) = self.dip_from_lparam(lparam);
                if same_click(pressed.as_ref(), hit_test(&self.hits, dx, dy).map(|h| &h.action)) {
                    let (shift, ctrl) = crate::platform::win_facts::click_modifiers(wparam.0);
                    self.on_click_with_modifiers(x, y, shift, ctrl);
                }
                if !touch::from_finger() { self.update_hover_highlight(lparam); }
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
                self.switcher.cancel();
                taskbar::desktop::sync(&self.cfg.current, self.paused || self.taskbar_released, &self.dev, &self.tx);
                self.sync_desktop_productivity(true);
                self.picker = None;
                self.refresh_monitor();
                self.on_foreground();
                taskbar::on_displays_changed();
                Some(LRESULT(0))
            }
            m if m == self.taskbar_created && m != 0 => {
                self.tray.readd();
                popup::osd::watch();
                crate::platform::keyhook::rearm();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

fn session_change_actions(event: u32) -> (bool, bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
        WTS_SESSION_LOGOFF, WTS_SESSION_LOGON, WTS_SESSION_UNLOCK,
    };
    let cancel = matches!(
        event,
        WTS_SESSION_LOCK
            | WTS_SESSION_UNLOCK
            | WTS_SESSION_LOGON
            | WTS_SESSION_LOGOFF
            | WTS_CONSOLE_CONNECT
            | WTS_CONSOLE_DISCONNECT
            | WTS_REMOTE_CONNECT
            | WTS_REMOTE_DISCONNECT
    );
    let resume = matches!(event, WTS_SESSION_UNLOCK | WTS_SESSION_LOGON | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT);
    (cancel, resume)
}

fn power_broadcast_actions(event: u32) -> (bool, bool) {
    use windows::Win32::UI::WindowsAndMessaging::{PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND};
    let cancel = matches!(event, PBT_APMSUSPEND | PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND);
    let resume = matches!(event, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND);
    (cancel, resume)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct NotchMark {
    pub(super) rect: RectF,
    pub(super) radius: f32,
    tile: bool,
}

impl NotchMark {
    fn fill(rect: RectF, radius: f32) -> Self {
        Self { rect, radius, tile: false }
    }

    pub(super) fn ink(self, theme: &crate::config::Theme) -> Rgba {
        let c = if self.tile { theme.accent_ink() } else { theme.text };
        Rgba(c.0, c.1, c.2, if self.tile { 0xDC } else { TAB_HOVER_ALPHA })
    }
}

fn is_quick_controls_tile(hits: &[HitRegion], hit: &HitRegion) -> bool {
    use crate::controls::tiles::CtlAction;
    matches!(hit.action, Action::Ctl(CtlAction::Toggle(_) | CtlAction::More(_))) && !hits.iter().any(|target| matches!(target.action, Action::Ctl(CtlAction::Back)))
}

/// The whole button or split half remains clickable. Its visual feedback
/// is one small, contained mark, not another filled backplate.
fn quick_controls_mark(hits: &[HitRegion], hit: &HitRegion) -> Option<NotchMark> {
    if !is_quick_controls_tile(hits, hit) {
        return None;
    }
    let r = hit.rect;
    let w = (r.w - 8.0).clamp(0.0, 18.0);
    Some(NotchMark { rect: RectF { x: r.x + (r.w - w) / 2.0, y: r.y + r.h - 8.0, w, h: 2.0 }, radius: 1.0, tile: true })
}

pub(super) fn is_edit_target(a: &Action) -> bool {
    matches!(a, Action::Assistant(crate::ai::panel::Command::Field(_)) | Action::Note(crate::notes::panel::NoteAction::FocusEdit)
        | Action::Todo(crate::todo::panel::TodoAction::Write | crate::todo::panel::TodoAction::Search | crate::todo::panel::TodoAction::FocusEdit)
        | Action::Clip(crate::clipboard::panel::ClipAction::FocusSearch)
        | Action::Search(SearchAction::Focus) | Action::Cal(crate::calendar::panel::CalAction::Write)
        | Action::Widget(crate::widgets::panel::WidgetAction::EditPlace | crate::widgets::panel::WidgetAction::SetTimer))
}

fn feedback_button(h: &HitRegion) -> bool {
    !h.drag && !is_edit_target(&h.action)
        && !matches!(&h.action, Action::Note(crate::notes::panel::NoteAction::SlashPopup))
}

fn ack_still_matches(old: &[HitRegion], new: &[HitRegion], i: usize) -> bool {
    matches!((old.get(i),new.get(i)), (Some(a),Some(b)) if a == b)
}

fn acknowledgement_mark(hits: &[HitRegion], h: &HitRegion) -> Option<RectF> {
    if !feedback_button(h) { return None; }
    if let Some(mark)=quick_controls_mark(hits,h) { return Some(mark.rect); }
    let r=h.rect;
    if r.w < 8.0 || r.h < 6.0 { return None; }
    let w=(r.w*0.50).clamp(6.0,32.0).min(r.w-4.0);
    let height=if r.h>=24.0 {2.5} else {2.0};
    Some(RectF{x:r.x+(r.w-w)*0.5,y:r.y+r.h-height-2.0,w,h:height})
}

pub(super) fn notch_hover_mark(hits: &[HitRegion], x: f32, y: f32) -> Option<NotchMark> {
    let h = hit_test(hits, x, y)?;
    match h.action {
        Action::SelectTab(_) => Some(NotchMark::fill(h.rect, TAB_HOVER_RADIUS)),
        Action::Update => Some(NotchMark::fill(h.rect, h.rect.h / 2.0)),
        Action::Ctl(_) if feedback_button(h) => quick_controls_mark(hits, h).or_else(|| Some(NotchMark::fill(h.rect, 7.0))),
        _ if feedback_button(h) => {
            // A whole preview card shouldn't flood with tint. Use its local
            // underline instead; ordinary small buttons get a quiet surface.
            if h.rect.h > 52.0 {
                acknowledgement_mark(hits,h).map(|rect| NotchMark{rect,radius:1.0,tile:true})
            } else { Some(NotchMark::fill(h.rect.inset(1.0),press_radius(h.rect))) }
        }
        _ => None,
    }
}

pub(super) fn notch_pressed_mark(hits: &[HitRegion], h: &HitRegion) -> NotchMark {
    quick_controls_mark(hits, h).unwrap_or_else(|| NotchMark::fill(h.rect, press_radius(h.rect)))
}

pub(super) fn notch_focus_face(hits: &[HitRegion], hit: &HitRegion) -> RectF {
    hit.rect.inset(if is_quick_controls_tile(hits, hit) { 2.0 } else { 1.0 })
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
    fn b01_only_same_target_release_activates() {
        let pin = Action::Clip(crate::clipboard::panel::ClipAction::Pin(1, true));
        let remove = Action::Clip(crate::clipboard::panel::ClipAction::Delete(1));
        assert!(!same_click(Some(&pin), Some(&remove)));
        assert!(!same_click(None, Some(&remove)));
        assert!(!same_click(Some(&remove), None));
        assert!(same_click(Some(&remove), Some(&remove)));
    }

    #[test]
    fn b06_explicit_focus_wraps_in_both_directions() {
        assert_eq!(next_keyboard_action(None, 0, false), None);
        assert_eq!(next_keyboard_action(None, 3, false), Some(0));
        assert_eq!(next_keyboard_action(Some(0), 3, true), Some(2));
        assert_eq!(next_keyboard_action(Some(2), 3, false), Some(0));
    }

    #[test]
    fn b07_pending_collapse_never_interrupts_a_gesture_or_keyboard_hold() {
        assert!(may_collapse(false, false, false));
        assert!(!may_collapse(false, false, true));
        assert!(!may_collapse(false, true, false));
        assert!(!may_collapse(true, false, false));
    }

    #[test]
    fn button_feedback_is_local_while_fields_drags_and_empty_space_stay_quiet() {
        use crate::notes::panel::NoteAction;
        let hit=|action,drag| HitRegion{action,drag,rect:RectF{x:10.0,y:20.0,w:90.0,h:28.0}};
        let button=hit(Action::Ai(0),false);
        let field=hit(Action::Note(NoteAction::FocusEdit),false);
        let drag=hit(Action::VolumeBar,true);
        let inert=hit(Action::Note(NoteAction::SlashPopup),false);
        for h in [field,drag,inert] {
            assert!(acknowledgement_mark(std::slice::from_ref(&h),&h).is_none());
            assert!(notch_hover_mark(std::slice::from_ref(&h),20.0,25.0).is_none());
        }
        let before=vec![button.clone()];
        let cue=acknowledgement_mark(&before,&button).unwrap();
        assert!(cue.w <= 32.0 && cue.h <= 3.0);
        assert!(button.rect.contains(cue.x,cue.y) && button.rect.contains(cue.x+cue.w-0.1,cue.y+cue.h-0.1));
        assert!(notch_hover_mark(&before,20.0,25.0).is_some());
        assert!(notch_hover_mark(&before,9.0,20.0).is_none());
        assert!(ack_still_matches(&before,&before,0));
        assert!(!ack_still_matches(&before,&[hit(Action::Ai(1),false)],0));
        let mut moved=button.clone();moved.rect.x+=1.0;
        assert!(!ack_still_matches(&before,&[moved],0));
        assert!(is_open_full_note(&Action::Note(NoteAction::OpenFull)));
        assert!(!is_open_full_note(&Action::Note(NoteAction::FocusEdit)));
    }

    #[test]
    fn a_held_part_is_rounded_like_a_tab_but_never_more_than_it_is_tall() {
        assert_eq!(press_radius(RectF { x: 0.0, y: 0.0, w: 200.0, h: 40.0 }), TAB_HOVER_RADIUS);
        assert_eq!(press_radius(RectF { x: 0.0, y: 0.0, w: 20.0, h: 6.0 }), 3.0);
    }

    #[test]
    fn session_and_power_transitions_rearm_hooks_on_desktop_entry() {
        use windows::Win32::UI::WindowsAndMessaging::{
            PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT,
            WTS_REMOTE_CONNECT, WTS_SESSION_LOCK, WTS_SESSION_LOGOFF, WTS_SESSION_LOGON, WTS_SESSION_UNLOCK,
        };
        for ev in [WTS_SESSION_UNLOCK, WTS_SESSION_LOGON, WTS_CONSOLE_CONNECT, WTS_REMOTE_CONNECT] {
            assert_eq!(session_change_actions(ev), (true, true));
        }
        for ev in [WTS_SESSION_LOCK, WTS_SESSION_LOGOFF, WTS_CONSOLE_DISCONNECT] {
            assert_eq!(session_change_actions(ev), (true, false));
        }
        assert_eq!(session_change_actions(0), (false, false));

        assert_eq!(power_broadcast_actions(PBT_APMRESUMEAUTOMATIC), (true, true));
        assert_eq!(power_broadcast_actions(PBT_APMRESUMESUSPEND), (true, true));
        assert_eq!(power_broadcast_actions(PBT_APMSUSPEND), (true, false));
    }
}
