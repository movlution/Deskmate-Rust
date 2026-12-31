//! The bars' window messages, routed to the methods that act on them.

use super::*;
use windows::Win32::UI::WindowsAndMessaging::{WM_CANCELMODE, WM_KEYDOWN, WM_KILLFOCUS, WM_MBUTTONDOWN, WM_SYSKEYDOWN};

/// Remember the target, not just the release position. A refresh/reorder
/// between down and up must never open or close the new occupant of that slot.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    Dock(BarHit),
    App(String, Option<String>),
    Tray(tray::parse::TrayId),
    Window(isize, bool),
    Menu(menus::MenuCmd),
    Calendar(cal_flyout::CalFlyoutAction),
}
#[derive(Default)]
pub(super) struct Armed(Option<(isize, Target)>);

impl Armed {
    fn begin(&mut self, hwnd: HWND, target: Option<Target>) {
        self.0 = target.map(|t| (hwnd.0 as isize, t));
    }
    fn release(&mut self, hwnd: HWND, target: Option<Target>) -> bool {
        let held = self.0.take();
        matches!((held, target), (Some((owner, a)), Some(b)) if owner == hwnd.0 as isize && a == b)
    }
    pub(super) fn cancel(&mut self, hwnd: HWND) {
        if self.0.as_ref().is_some_and(|(owner, _)| *owner == hwnd.0 as isize) {
            self.0 = None;
        }
    }
}


impl Host {
    pub(super) fn on_message(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let held = held_down(msg);
        if matches!(msg, WM_CAPTURECHANGED | WM_MOUSELEAVE | WM_CANCELMODE | WM_KILLFOCUS) {
            self.armed.cancel(hwnd);
            self.middle.cancel(hwnd);
        }
        let primary_down = matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK);
        if primary_down { self.tray_view.new_primary_press(); }
        let primary_up = msg == WM_LBUTTONUP;
        let (px, py) = point(lp);
        use crate::window::cursor::{self, Target as Pointer};
        if let Some(f) = self.flyout.as_mut().filter(|f| f.flyout.hwnd == hwnd) {
            if msg == WM_MOUSEMOVE {
                let (x, y) = f.flyout.to_dip(px, py);
                let target = if let Some(q) = &f.quick {
                    use super::quick::QuickAction;
                    match q.hit_at(x,y).map(|h| &h.action) {
                        Some(QuickAction::Slider(..) | QuickAction::MixerSlider(..)) => Pointer::Slider,
                        other => Pointer::button(other.is_some()),
                    }
                } else if let Some(start) = &f.start {
                    match start.hit_at(x,y).map(|h| &h.action) {
                        Some(start::StartAction::Focus) => Pointer::Text,
                        Some(start::StartAction::Dismiss) | None => Pointer::Arrow,
                        _ => Pointer::Button,
                    }
                } else if let Some(cal) = &f.cal {
                    Pointer::button(cal.hit_at(x,y).is_some())
                } else {
                    Pointer::button(f.hit(x,y).is_some())
                };
                cursor::hover(hwnd, target);
            }
            if let Some(down) = held {
                let (x, y) = f.flyout.to_dip(px, py);
                if f.quick.is_some() {
                    // Quick paints its own bounded hit/press state on the very
                    // first frame; never add a second generic plate.
                } else if let Some(start) = &f.start {
                    if down {
                        let face = start.hit_at(x, y).and_then(|h| h.hover.or_else(|| {
                            matches!(h.action, start::StartAction::Open(_) | start::StartAction::Do(_)).then_some(h.rect.inset(2.0))
                        }));
                        f.flyout.show_hover(face, &self.theme);
                    }
                    f.flyout.press(down, self.motion);
                } else {
                    let (target, face) = if let Some(cal) = &f.cal {
                        cal.hit_at(x, y).map(|h| (Some(Target::Calendar(h.action.clone())), h.hover)).unwrap_or_default()
                    } else if let Some((row, r)) = f.hit(x, y) {
                        let (k, close) = match row { flyout::RowHit::Open(k) => (k,false), flyout::RowHit::Close(k) => (k,true) };
                        let id = match &f.flyout.kind {
                            flyout::FlyoutKind::Menu(_) => f.items.get(k).map(|it| Target::Menu(it.cmd.clone())),
                            flyout::FlyoutKind::TrayOverflow => f.tray.get(k).map(|it| Target::Tray(it.id)),
                            _ => f.rows.get(k).map(|w| Target::Window(*w,close)),
                        };
                        (id,Some(r))
                    } else { (None,None) };
                    if down { f.flyout.show_hover(face, &self.theme); }
                    f.flyout.press(down,self.motion);
                    if primary_down { self.armed.begin(hwnd,target); }
                    else if primary_up && !self.armed.release(hwnd,target) { return Some(LRESULT(0)); }
                }
            }
            return self.on_flyout(msg, wp, lp);
        }
        if let Some(p) = self.peek.as_mut().filter(|p| p.hwnd == hwnd) {
            if msg == WM_MOUSEMOVE { cursor::hover(hwnd, Pointer::button(p.hit(px, py).is_some())); }
            if let Some(down) = held {
                let hit = p.hit(px,py);
                if down { p.hover = hit; p.show_hover(&self.theme); }
                p.press(down, self.motion);
                if primary_down || primary_up || matches!(msg, WM_MBUTTONDOWN | WM_MBUTTONUP) {
                    let armed = if matches!(msg, WM_MBUTTONDOWN | WM_MBUTTONUP) { &mut self.middle } else { &mut self.armed };
                    let target = hit.and_then(|h| {
                        let (k, close) = match h { peek::PeekHit::Open(k) => (k,false), peek::PeekHit::Close(k) => (k,true) };
                        p.windows.get(k).map(|w| Target::Window(*w,close))
                    });
                    if down { armed.begin(hwnd,target); }
                    else if !armed.release(hwnd,target) { return Some(LRESULT(0)); }
                }
            }
            return self.on_peek(msg, lp);
        }
        let i = self.bar_index(hwnd)?;
        // A tucked/gone strip is still an explicit reveal trigger, not a
        // button. Don't consume its up or accidentally acknowledge a task.
        if let Some(down) = held.filter(|_| self.bars[i].hiding.place() == Place::Out) {
            let hit = self.bars[i].hit(px,py);
            if down { self.set_hover(i,hit); }
            self.bars[i].press(down, self.motion);
            if primary_down || primary_up || matches!(msg, WM_MBUTTONDOWN | WM_MBUTTONUP) {
                let target = hit.and_then(|h| match h {
                    BarHit::Tray(k) => self.tray_view.shown.get(k).map(|t| Target::Tray(t.id)),
                    BarHit::Task(k) => {
                        let (key,pin) = self.bars[i].identity_of(k)?;
                        let groups = self.bar_groups(i);
                        let live = groups.get(k)?;
                        (live.key == key && self.pin_entry(live).as_deref() == pin).then(|| Target::App(key.to_owned(),pin.map(str::to_owned)))
                    }
                    control => Some(Target::Dock(control)),
                });
                let armed = if matches!(msg, WM_MBUTTONDOWN | WM_MBUTTONUP) { &mut self.middle } else { &mut self.armed };
                if down { armed.begin(hwnd,target); }
                else if !armed.release(hwnd,target) {
                    if primary_up { self.end_press(); }
                    self.close_peek();
                    return Some(LRESULT(0));
                }
            }
        }
        if msg != 0 && msg == SHELL_MSG.get() {
            if wp.0 as u32 == HSHELL_GETMINRECT {
                return Some(self.min_rect(lp.0));
            }
            self.on_shell(wp.0, lp.0);
            return Some(LRESULT(0));
        }
        if is_appbar_fullscreen(msg, wp) {
            crate::window::foreground::request_recheck();
            self.refresh_hiding();
            return Some(LRESULT(0));
        }
        if is_appbar_position(msg, wp) {
            self.schedule_appbar_position();
            return Some(LRESULT(0));
        }
        if is_explorer_news(msg, wp) {
            self.check_explorer();
            if msg == WM_SETTINGCHANGE {
                self.schedule_appbar_position();
            }
            return Some(LRESULT(0));
        }
        // A click leaves the previews to what it opens; `WM_LBUTTONUP` handles
        // multi-window dock clicks before closing its own preview.
        if matches!(msg, WM_MBUTTONUP | WM_RBUTTONUP) {
            self.close_peek();
        }
        match msg {
            WM_SETTINGCHANGE => {
                self.motion = crate::window::motion::enabled();
                if !self.motion {
                    self.cancel_card();
                    self.cancel_dock_motion_for_accessibility();
                }
                self.sync_popup_motion();
                self.sync_native_motion();
                self.refresh_system_backdrop();
            }
            WM_TIMER if wp.0 == peekbar::TIMER_PEEK => self.on_peek_timer(i),
            WM_TIMER if wp.0 == peekbar::TIMER_AIM => self.on_aim_timer(i),
            WM_TIMER if wp.0 == card::TIMER => self.card_tick(hwnd),
            WM_TIMER if wp.0 == card::TIMER_OPEN => self.open_motion_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_LENS => self.on_lens_timer(i),
            WM_TIMER if wp.0 == TIMER_MOTION => self.on_motion_timer(i),
            WM_APP_NUMBER => self.on_number(wp.0, lp.0 != 0),
            WM_APP_START => self.on_start_key(wp.0, lp.0 as usize),
            WM_APP_SHOW_DESKTOP => self.toggle_show_desktop(),
            WM_KILLFOCUS => self.clear_dock_keyboard(hwnd),
            WM_KEYDOWN if self.dock_keyboard_key(i, wp, lp) => {}
            WM_SYSKEYDOWN if access::local_f10(wp, lp) && self.dock_keyboard_key(i, wp, lp) => {}
            // The end of a drag isn't a click.
            WM_LBUTTONUP if self.end_press() => self.close_peek(),
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                self.end_press();
            }
            WM_TIMER if wp.0 == TIMER_LOOK => self.on_look_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_START_KEY => self.on_start_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_EXPLORER => self.on_explorer_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_TAKEOVER => self.on_takeover_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_PAINT_HEALTH => self.on_paint_health(hwnd),
            WM_TIMER if wp.0 == TIMER_DOCK_POINTER => self.on_dock_pointer(hwnd),
            WM_TIMER if wp.0 == TIMER_APPBAR_POSITION => self.on_appbar_position(hwnd),
            WM_TIMER if wp.0 == TIMER_DEAD => self.on_dead_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_REFLOW => {
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_REFLOW) };
                self.finish_work_transition();
            }
            WM_TIMER if wp.0 == TIMER_SPACE => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SPACE);
                }
                self.keep_space();
            }
            WM_TIMER if wp.0 == tuck::TIMER_EDGE => self.on_edge_timer(i),
            WM_TIMER if wp.0 == tuck::TIMER_TUCK => self.on_tuck_timer(i),
            WM_TIMER if wp.0 == tuck::TIMER_REVEAL => self.on_reveal_timer(i),
            WM_TIMER if wp.0 == tuck::TIMER_AWAY => self.on_away_timer(i),
            WM_MOUSEMOVE if self.bars[i].hiding.place() != Place::Out => self.on_edge_touch(i),
            WM_LBUTTONUP if self.bars[i].hiding.place() == Place::Tucked => self.call_out(i),
            // Clicks and wheel on a tucked or gone dock aren't input on its buttons.
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_MBUTTONUP | WM_RBUTTONUP | WM_MOUSEWHEEL if self.bars[i].hiding.place() != Place::Out => {}
            WM_LBUTTONDOWN => {
                let (x, y) = point(lp);
                self.quick_was_open = self.bars[i].hit(x, y) == Some(BarHit::Battery) && self.cfg.battery == BatteryOpens::Windows && windows_quick::is_open();
                self.on_press(i, x, y);
            }
            WM_MOUSEMOVE => {
                let (x, y) = point(lp);
                let hit = self.bars[i].hit(x, y);
                crate::window::cursor::hover(hwnd, crate::window::cursor::Target::button(hit.is_some()));
                let on_launcher = matches!(hit, Some(BarHit::Start | BarHit::Notes | BarHit::Todo | BarHit::Task(_)));
                self.move_lens(i, on_launcher.then_some(if self.side.is_vertical() { y } else { x }));
                if wp.0 & MK_LBUTTON.0 as usize == 0 {
                    self.press = None;
                } else if self.on_drag(i, x, y) {
                    return Some(LRESULT(0));
                }
                self.set_hover(i, self.bars[i].hit(x, y));
            }
            WM_MOUSELEAVE => self.on_bar_left(i),
            WM_MOUSEHOVER => self.on_bar_hover(i),
            WM_LBUTTONDBLCLK => {
                let (x, y) = point(lp);
                if let Some(BarHit::Tray(k)) = self.bars[i].hit(x, y) {
                    self.click_tray(k, msg);
                }
            }
            WM_LBUTTONUP => {
                self.tip.hide();
                let (x, y) = point(lp);
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
                let hit = self.bars[i].hit(x, y);
                if let Some(hit) = hit {
                    self.activate_dock_hit(i, hit, shift, self.quick_was_open);
                } else {
                    self.close_peek();
                }
            }
            WM_MBUTTONUP => {
                let (x, y) = point(lp);
                match self.bars[i].hit(x, y) {
                    Some(BarHit::Task(g)) => {
                        if let Some(group) = self.bar_groups(i).get(g).cloned() {
                            self.launch_group(i, &group);
                        }
                    }
                    Some(BarHit::Volume) => self.toggle_mute(),
                    _ => {}
                }
            }
            WM_MOUSEWHEEL => {
                let (sx, sy) = point(lp);
                let mut pt = POINT { x: sx, y: sy };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                if self.bars[i].hit(pt.x, pt.y) == Some(BarHit::Volume) {
                    self.step_volume((wp.0 >> 16) as i16 as i32);
                } else if self.cfg.wheel_volume {
                    turn_volume((wp.0 >> 16) as i16);
                }
            }
            WM_RBUTTONUP => {
                self.tip.hide();
                let (x, y) = point(lp);
                let hit = self.bars[i].hit(x, y);
                self.context_dock_hit(i, hit, Some((x, y)));
            }
            WM_TIMER if wp.0 == TIMER_CLOCK => self.tick(),
            WM_TIMER if wp.0 == TIMER_FADE => self.on_fade_timer(hwnd),
            WM_APP_ANIM_DONE => self.on_anim_done(hwnd.0 as isize, wp.0),
            WM_APP_TASKS => self.on_window(wp.0 as isize),
            WM_APP_DOCK_WINDOW => {
                if let Some(signal) = window_motion::Signal::from_event(lp.0 as u32) {
                    self.native_window_changed(wp.0 as isize, signal);
                }
            }
            WM_TIMER if wp.0 == window_motion::TIMER => self.on_native_motion_timer(hwnd),
            WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE => self.refresh_battery(),

            _ => return None,
        }
        Some(LRESULT(0))
    }

    /// Shared pointer/keyboard activation. An explicit key uses the same
    /// current cell and click semantics, without moving the mouse.
    pub(super) fn activate_dock_hit(&mut self, i: usize, hit: BarHit, shift: bool, quick_was_open: bool) {
        if !matches!(hit, BarHit::Task(_)) || shift {
            self.close_peek();
        }
        if matches!(hit, BarHit::Task(_) | BarHit::Notes | BarHit::Todo | BarHit::Start) {
            self.bounce(i, hit);
        }
        match hit {
            BarHit::Tray(k) => self.click_tray(k, WM_LBUTTONUP),
            BarHit::Chevron => self.toggle_overflow(i),
            BarHit::Task(g) => {
                let anchor = self.bars[i].part_on_screen(hit);
                self.click_task(i, g, anchor, shift);
            }
            BarHit::Notes => {
                self.tip.hide();
                if let Some(bar) = self.bars.get(i).filter(|bar| bar.hiding.place() == Place::Out && bar.part_on_screen(BarHit::Notes).is_some()) {
                    self.tx.send(AppEvent::ActivateDockNotes { display: bar.monitor.id.clone(), source: bar.hwnd.0 as isize });
                }
            }
            BarHit::Todo => {
                self.tip.hide();
                if let Some(bar) = self.bars.get(i).filter(|bar| bar.hiding.place() == Place::Out && bar.part_on_screen(BarHit::Todo).is_some()) {
                    self.tx.send(AppEvent::ActivateDockTodo { display: bar.monitor.id.clone(), source: bar.hwnd.0 as isize });
                }
            }
            BarHit::More => self.more_menu(i),
            BarHit::Battery if self.cfg.battery == BatteryOpens::Windows => windows_quick::toggle(quick_was_open),
            BarHit::Battery if self.cfg.battery == BatteryOpens::Island => self.tx.send(AppEvent::OpenControls),
            BarHit::Wifi | BarHit::Volume | BarHit::Battery => self.toggle_quick_settings(i, hit),
            BarHit::Clock => self.toggle_calendar(i),
            BarHit::Start if self.cfg.start_menu => self.toggle_start(i),
            BarHit::Desktop => self.toggle_show_desktop(),
            _ => click(hit),
        }
    }

    pub(super) fn context_dock_hit(&mut self, i: usize, hit: Option<BarHit>, pointer: Option<(i32, i32)>) {
        self.tip.hide();
        self.close_peek();
        match hit {
            Some(BarHit::Wifi) => self.wifi_menu(i),
            Some(BarHit::Volume) => self.volume_menu(i),
            Some(BarHit::Battery) => self.battery_menu(i),
            Some(BarHit::Clock) => self.clock_menu(i),
            hit => match right_menu(hit) {
                RightMenu::WinX if self.cfg.start_menu => self.start_menu(i),
                RightMenu::WinX => send_keys(&WIN_X),
                RightMenu::Task(g) => self.task_menu(i, g),
                RightMenu::Tray(k) => self.click_tray(k, WM_RBUTTONUP),
                RightMenu::Nothing => {}
                RightMenu::Dock => {
                    let at = pointer.or_else(|| {
                        let b = &self.bars[i];
                        let r = b.part_on_screen(hit?)?;
                        Some((r.left + r.width() / 2 - b.rect.left, r.top + r.height() / 2 - b.rect.top))
                    });
                    if let Some((x, y)) = at {
                        self.dock_menu(i, x, y);
                    }
                }
            },
        }
    }
}

/// What a message means for the part under the pointer: held down (`true`),
/// let go or left (`false`), or neither. The right button counts too: it
/// opens a menu, and that is an action on the part as well.
fn held_down(msg: u32) -> Option<bool> {
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_MBUTTONDOWN => Some(true),
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_CAPTURECHANGED | WM_MOUSELEAVE | WM_CANCELMODE | WM_KILLFOCUS => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_actions_match_owner_and_drawn_identity_not_release_row() {
        let hwnd = HWND(1usize as _);
        let other = HWND(2usize as _);
        let mut a = Armed::default();
        let pin = |path: &str| Some(Target::App("editor.exe".into(),Some(path.to_string())));
        a.begin(hwnd,pin("first.lnk"));
        assert!(!a.release(hwnd,pin("second.lnk")));
        assert!(!a.release(hwnd,pin("first.lnk")));
        a.begin(hwnd,pin("first.lnk"));
        assert!(!a.release(other,pin("first.lnk")));
        let clear = || Some(Target::Calendar(cal_flyout::CalFlyoutAction::ClearAllNotifs));
        a.begin(hwnd,Some(Target::Calendar(cal_flyout::CalFlyoutAction::DismissNotif(20))));
        assert!(!a.release(hwnd,clear()));
        a.begin(hwnd,clear()); a.cancel(hwnd);
        assert!(!a.release(hwnd,clear()));
        a.begin(hwnd,clear()); a.cancel(other); assert!(a.release(hwnd,clear()));
        a.begin(hwnd,Some(Target::Window(9,false))); assert!(!a.release(hwnd,Some(Target::Window(9,true))));
        let mut middle = Armed::default();
        middle.begin(hwnd,pin("a.lnk")); assert!(!middle.release(hwnd,Some(Target::Dock(BarHit::Volume))));
        middle.begin(hwnd,pin("a.lnk")); middle.cancel(hwnd); assert!(!middle.release(hwnd,pin("a.lnk")));
        a.begin(hwnd,pin("a.lnk")); middle.begin(hwnd,pin("b.lnk"));
        assert!(a.release(hwnd,pin("a.lnk"))); assert!(middle.release(hwnd,pin("b.lnk")));
    }

    #[test]
    fn a_part_is_held_from_either_button_down_until_it_is_let_go_or_left() {
        for msg in [WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_RBUTTONDOWN, WM_MBUTTONDOWN] {
            assert_eq!(held_down(msg), Some(true), "{msg:#x}");
        }
        for msg in [WM_LBUTTONUP, WM_RBUTTONUP, WM_MBUTTONUP, WM_CAPTURECHANGED, WM_MOUSELEAVE, WM_CANCELMODE, WM_KILLFOCUS] {
            assert_eq!(held_down(msg), Some(false), "{msg:#x}");
        }
        assert_eq!(held_down(WM_MOUSEMOVE), None);
    }
}
