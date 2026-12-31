//! The flyouts of the tray buttons: Quick Settings and the calendar.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_RETURN, VK_SHIFT, VK_SPACE};
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, SetTimer, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_TIMER,
};
use super::buttons::{OpenFlyout, TIMER_CALENDAR, TIMER_QUICK_REFRESH, now_ms};
use super::bar::BarHit;
use super::cal_flyout::{self, CalCommand, CalState};
use super::flyout::{self, Flyout, FlyoutKind};
use super::netwatch::NetIcon;
use super::quick::{QuickAction, QuickSeed, QuickState};
use super::{Host, NOTES, WM_MOUSELEAVE, point};
use crate::platform::clock;
use crate::events::AppEvent;
use crate::log;
use crate::panels::PanelId;

const CALENDAR_TICK_MS: u32 = 1000;
pub(super) const TIMER_QUICK_PENDING: usize = 31;

/// Repeat is useful for navigation, but holding a key must not repeatedly
/// toggle a speaker or page. Bit 30 is the key's previous down state.
fn quick_key_press(key: u16, flags: isize) -> bool {
    flags & (1 << 30) == 0 || ![VK_RETURN.0, VK_SPACE.0].contains(&key)
}

/// An old or replaced flyout must not release another surface's capture.
pub(super) fn release_quick_capture(hwnd: HWND) {
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
}

impl Host {
    /// Opens the Quick Settings flyout anchored to `part` (Wi-Fi, Volume, Battery).
    pub(super) fn toggle_quick_settings(&mut self, i: usize, part: BarHit) {
        let kind = FlyoutKind::QuickSettings;
        if self.flyout.as_ref().is_some_and(|f| f.flyout.kind == kind) {
            self.close_flyout();
            self.last_close = None;
            return;
        }
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if !flyout::should_reopen(last, &kind, now_ms()) {
            return;
        }
        let Some(anchor) = self.bars[i].quick_on_screen().or_else(|| self.bars[i].part_on_screen(part)) else { return };
        self.tip.hide();
        let (wifi, wifi_name) = match &self.net_status.icon {
            NetIcon::Wifi(_) => (Some(true), Some(self.net_status.label.clone())),
            NetIcon::Airplane => (Some(false), None),
            _ => (None, None),
        };
        let seed = QuickSeed { volume: self.volume, mic_muted: self.mic, wifi, wifi_name, battery: self.battery, brightness: self.quick_brightness };
        let mut quick = QuickState::open(self.tx.clone(), seed);
        let size = quick.size_dip();
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &self.bars[i].monitor, self.side, size) {
            Ok(f) => {
                if let Err(e) = f.draw(&self.dev, &self.text, &self.theme, |p| quick.draw(p)) {
                    log::debug(&format!("taskbar quick initial draw failed: {e}"));
                    self.tx.send(AppEvent::OpenControls);
                    return;
                }
                let hwnd = f.hwnd;
                let open = OpenFlyout { quick: Some(quick), ..OpenFlyout::plain(f, i, anchor) };
                self.replace_flyout(open);
                if let Some(f) = self.flyout.as_mut() {
                    f.flyout.show();
                    // Let the compositor present the panel before querying devices.
                    if unsafe { SetTimer(Some(hwnd), TIMER_QUICK_REFRESH, 1, None) } == 0
                        && let Some(q) = f.quick.as_mut()
                    {
                        q.start_refresh();
                    }
                }
            }
            Err(e) => {
                log::debug(&format!("taskbar quick settings failed: {e}"));
                self.tx.send(AppEvent::OpenControls);
            }
        }
    }

    /// Opens the Calendar & Clock flyout anchored to the dock's clock.
    pub(super) fn toggle_calendar(&mut self, i: usize) {
        let kind = FlyoutKind::Calendar;
        if self.flyout.as_ref().is_some_and(|f| f.flyout.kind == kind) {
            self.close_flyout();
            return;
        }
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if !flyout::should_reopen(last, &kind, now_ms()) {
            return;
        }
        let Some(anchor) = self.bars[i].part_on_screen(BarHit::Clock) else { return };
        self.tip.hide();
        self.tx.send(AppEvent::RefreshNotifications);
        let notes = NOTES.with_borrow(|n| n.clone());
        let mut cal = CalState::open(notes);
        let size = (cal_flyout::WIDTH, cal_flyout::HEIGHT);
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &self.bars[i].monitor, self.side, size) {
            Ok(f) => {
                let _ = f.draw(&self.dev, &self.text, &self.theme, |p| cal.draw(p));
                unsafe {
                    SetTimer(Some(f.hwnd), TIMER_CALENDAR, CALENDAR_TICK_MS, None);
                }
                f.show();
                let open = OpenFlyout { cal: Some(cal), ..OpenFlyout::plain(f, i, anchor) };
                self.replace_flyout(open);
            }
            Err(e) => log::debug(&format!("taskbar calendar flyout failed: {e}")),
        }
    }

    pub(super) fn draw_quick(&mut self) {
        let Some(f) = self.flyout.as_mut() else { return };
        let Some(q) = f.quick.as_mut() else { return };
        // Only an outstanding command owns a deadline. The accepted worker
        // response disarms it; a missing response never leaves a frozen cue.
        let delay = q.pending_delay(now_ms());
        crate::window::cursor::working(f.flyout.hwnd, delay.is_some());
        unsafe {
            let _ = KillTimer(Some(f.flyout.hwnd), TIMER_QUICK_PENDING);
            if let Some(ms) = delay { SetTimer(Some(f.flyout.hwnd), TIMER_QUICK_PENDING, ms.max(1), None); }
        }
        if let Err(e) = f.flyout.draw(&self.dev, &self.text, &self.theme, |p| q.draw(p)) {
            q.hits.clear();
            q.cancel_drag();
            release_quick_capture(f.flyout.hwnd);
            log::debug(&format!("taskbar quick settings draw failed: {e}"));
        }
    }

    pub(super) fn draw_calendar(&mut self) {
        let Some(f) = self.flyout.as_mut() else { return };
        let Some(c) = f.cal.as_mut() else { return };
        let focus = &f.focus;
        crate::window::cursor::working(f.flyout.hwnd, c.working());
        if let Err(e) = f.flyout.draw(&self.dev, &self.text, &self.theme, |p| {
            c.draw(p);
            if let Some(super::messages::Target::Calendar(a)) = focus
                && let Some(h) = c.hits.iter().find(|h| &h.action == a) {
                super::access::outline(p,h.hover.unwrap_or(h.rect));
            }
        }) {
            log::debug(&format!("taskbar calendar draw failed: {e}"));
        }
    }

    pub(super) fn on_quick_flyout(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_TIMER if wp.0 == TIMER_QUICK_PENDING => self.draw_quick(),
            WM_TIMER if wp.0 == TIMER_QUICK_REFRESH => {
                let f = self.flyout.as_mut()?;
                unsafe {
                    let _ = KillTimer(Some(f.flyout.hwnd), TIMER_QUICK_REFRESH);
                }
                f.quick.as_mut()?.start_refresh();
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let f = self.flyout.as_mut()?;
                let hwnd = f.flyout.hwnd;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                let q = f.quick.as_mut()?;
                let action = q.press_at(x, y);
                let actionable = action.is_some();
                let start = match action {
                    Some(QuickAction::Slider(slider, track)) => {
                        q.dragging = Some((slider, track));
                        true
                    }
                    Some(QuickAction::MixerSlider(id, track)) => q.begin_mixer_drag(id, track),
                    _ => false,
                };
                if start {
                    let captured = unsafe {
                        SetCapture(hwnd);
                        GetCapture() == hwnd
                    };
                    let dock_vol = if captured {
                        q.drag_to(x, false)
                    } else {
                        q.cancel_drag();
                        None
                    };
                    self.draw_quick();
                    if let Some(v) = dock_vol {
                        self.apply_dock_volume(v);
                    }
                } else if actionable {
                    self.draw_quick();
                }
            }
            WM_MOUSEMOVE => {
                let (px, py) = point(lp);
                let (redraw, dock_vol) = {
                    let f = self.flyout.as_mut()?;
                    let (x, y) = f.flyout.to_dip(px, py);
                    if !f.tracking {
                        let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: f.flyout.hwnd, dwHoverTime: 0 };
                        unsafe {
                            let _ = TrackMouseEvent(&mut t);
                        }
                        f.tracking = true;
                    }
                    let q = f.quick.as_mut()?;
                    if q.has_drag() { (true, q.drag_to(x, false)) } else { (q.move_pointer(Some((x, y))), None) }
                };
                if redraw {
                    self.draw_quick();
                    if let Some(v) = dock_vol {
                        self.apply_dock_volume(v);
                    }
                }
            }
            WM_MOUSELEAVE => {
                let f = self.flyout.as_mut()?;
                f.tracking = false;
                if f.quick.as_mut()?.move_pointer(None) {
                    self.draw_quick();
                }
            }
            WM_CANCELMODE | WM_CAPTURECHANGED | windows::Win32::UI::WindowsAndMessaging::WM_KILLFOCUS => {
                let f = self.flyout.as_mut()?;
                f.quick.as_mut()?.cancel_drag();
                if msg == WM_CANCELMODE {
                    release_quick_capture(f.flyout.hwnd);
                }
                self.draw_quick();
            }
            WM_LBUTTONUP => {
                let (was_drag, dock_vol) = {
                    let f = self.flyout.as_mut()?;
                    let (px, py) = point(lp);
                    let (x, _y) = f.flyout.to_dip(px, py);
                    let q = f.quick.as_mut()?;
                    if q.has_drag() {
                        let v = q.drag_to(x, true);
                        q.cancel_drag();
                        release_quick_capture(f.flyout.hwnd);
                        (true, v)
                    } else {
                        (false, None)
                    }
                };
                if was_drag {
                    self.draw_quick();
                    if let Some(v) = dock_vol {
                        self.apply_dock_volume(v);
                    }
                    return Some(LRESULT(0));
                }
                let (redraw, dock_vol, action) = {
                    let f = self.flyout.as_mut()?;
                    let (px, py) = point(lp);
                    let (x, y) = f.flyout.to_dip(px, py);
                    let q = f.quick.as_mut()?;
                    let held = q.held_rect().is_some();
                    let Some(act) = q.release_at(x, y) else {
                        if held { self.draw_quick(); }
                        return Some(LRESULT(0));
                    };
                    let (r, dv) = q.click(&act);
                    (r || held, dv, act)
                };
                if matches!(action, QuickAction::Settings | QuickAction::MoreSettings | QuickAction::Help) {
                    self.close_flyout();
                    return Some(LRESULT(0));
                }
                if redraw {
                    self.draw_quick();
                }
                if let Some(v) = dock_vol {
                    self.apply_dock_volume(v);
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as i32;
                let (redraw, dock_vol) = {
                    let f = self.flyout.as_mut()?;
                    let (sx, sy) = point(lp);
                    let mut pt = POINT { x: sx, y: sy };
                    unsafe {
                        let _ = ScreenToClient(f.flyout.hwnd, &mut pt);
                    }
                    let (x, y) = f.flyout.to_dip(pt.x, pt.y);
                    f.quick.as_mut()?.on_wheel_at(x, y, delta)
                };
                if redraw {
                    self.draw_quick();
                }
                if let Some(v) = dock_vol {
                    self.apply_dock_volume(v);
                }
            }
            WM_KEYDOWN => {
                // Only our active flyout receives these messages. Keep the
                // existing generic Escape/focus-loss dismissal in Flyout.
                let key = wp.0 as u16;
                if !quick_key_press(key, lp.0) {
                    return Some(LRESULT(0));
                }
                let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 };
                let (redraw, dock_vol) = self.flyout.as_mut()?.quick.as_mut()?.on_key(key, shift)?;
                if redraw {
                    self.draw_quick();
                }
                if let Some(volume) = dock_vol {
                    self.apply_dock_volume(volume);
                }
            }
            WM_CLOSE => self.close_flyout(),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    pub(super) fn on_cal_flyout(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_TIMER if wp.0 == TIMER_CALENDAR => self.draw_calendar(),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let redraw = {
                    let f = self.flyout.as_mut()?;
                    let (px, py) = point(lp);
                    let (x, y) = f.flyout.to_dip(px, py);
                    let pressed = f.cal.as_mut()?.press(x, y);
                    let had_focus = f.focus.take().is_some();
                    pressed || had_focus
                };
                if redraw {
                    self.draw_calendar();
                }
            }
            WM_CANCELMODE | WM_CAPTURECHANGED => {
                if self.flyout.as_mut()?.cal.as_mut()?.cancel_press() {
                    self.draw_calendar();
                }
            }
            WM_KEYDOWN if wp.0 as u16 == windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB.0 => {
                let f = self.flyout.as_mut()?;
                let choices: Vec<_> = f.cal.as_ref()?.hits.iter().map(|h| super::messages::Target::Calendar(h.action.clone())).collect();
                f.navigate(&choices, unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 });
                self.draw_calendar();
            }
            WM_MOUSEMOVE => {
                let f = self.flyout.as_mut()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                if !f.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: f.flyout.hwnd, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut t);
                    }
                    f.tracking = true;
                }
                let hover = f.cal.as_ref()?.hit_at(x, y).and_then(|h| h.hover);
                f.flyout.show_hover(hover, &self.theme);
            }
            WM_MOUSELEAVE => {
                let redraw = {
                    let f = self.flyout.as_mut()?;
                    f.tracking = false;
                    f.flyout.show_hover(None, &self.theme);
                    f.cal.as_mut()?.cancel_press()
                };
                if redraw {
                    self.draw_calendar();
                }
            }
            WM_LBUTTONUP | WM_KEYDOWN => {
                let (shift, ctrl) = if msg == WM_LBUTTONUP {
                    crate::platform::win_facts::click_modifiers(wp.0)
                } else {
                    (
                        unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 },
                        unsafe { GetKeyState(i32::from(VK_CONTROL.0)) < 0 },
                    )
                };
                let (cmd, redraw) = {
                    let f = self.flyout.as_mut()?;
                    let (px, py) = point(lp);
                    let (x, y) = f.flyout.to_dip(px, py);
                    let c = f.cal.as_mut()?;
                    let choice = if msg == WM_LBUTTONUP {
                        let had_press = c.has_press();
                        let released = c.release(x, y);
                        if released.is_none() {
                            if had_press {
                                self.draw_calendar();
                            }
                            return Some(LRESULT(0));
                        }
                        released
                    } else {
                        if ![VK_RETURN.0, VK_SPACE.0].contains(&(wp.0 as u16)) { return None; }
                        if !quick_key_press(wp.0 as u16, lp.0) { return Some(LRESULT(0)); }
                        f.focus.as_ref().and_then(|target| match target {
                            super::messages::Target::Calendar(a) if c.hits.iter().any(|h| &h.action == a) => Some(a.clone()),
                            _ => None,
                        })
                    };
                    let Some(act) = choice else {
                        return Some(LRESULT(0));
                    };
                    let (r, cmd) = c.click_with_modifiers(&act, shift, ctrl);
                    (cmd, r)
                };
                match cmd {
                    CalCommand::OpenCalendarTab { days, picked } => {
                        self.close_flyout();
                        if days.is_empty() && picked == clock::today() {
                            self.tx.send(AppEvent::OpenTab(PanelId::Calendar));
                        } else {
                            self.tx.send(AppEvent::OpenCalendarWithMarks { days, picked });
                        }
                        return Some(LRESULT(0));
                    }
                    CalCommand::OpenNotif(item) => {
                        if redraw {
                            self.draw_calendar();
                        }
                        crate::notifications::activate::open(item, self.tx.clone());
                        return Some(LRESULT(0));
                    }
                    CalCommand::DismissNotif(id) => self.tx.send(AppEvent::DismissNotif(id)),
                    CalCommand::None => {}
                }
                if redraw {
                    self.draw_calendar();
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as i32;
                let redraw = {
                    let f = self.flyout.as_mut()?;
                    let (sx, sy) = point(lp);
                    let mut pt = POINT { x: sx, y: sy };
                    unsafe {
                        let _ = ScreenToClient(f.flyout.hwnd, &mut pt);
                    }
                    let (x, y) = f.flyout.to_dip(pt.x, pt.y);
                    f.cal.as_mut()?.on_wheel(x, y, delta)
                };
                if redraw {
                    self.draw_calendar();
                }
            }
            WM_CLOSE => self.close_flyout(),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

#[cfg(test)]
mod quick_input_tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_RIGHT, VK_TAB};

    #[test]
    fn dock_keyboard_repeats_navigation_but_not_activation() {
        let repeat = 1 << 30;
        for activate in [VK_SPACE.0, VK_RETURN.0] {
            assert!(quick_key_press(activate, 1));
            assert!(!quick_key_press(activate, repeat | 1));
        }
        for navigate in [VK_RIGHT.0, VK_TAB.0] {
            assert!(quick_key_press(navigate, repeat | 1));
        }
    }
}
