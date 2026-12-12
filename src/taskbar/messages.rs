//! The bars' window messages, routed to the methods that act on them.

use super::*;

impl Host {
    pub(super) fn on_message(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let held = held_down(msg);
        if let Some(f) = self.flyout.as_mut().filter(|f| f.flyout.hwnd == hwnd) {
            if let Some(down) = held {
                f.flyout.press(down, self.motion);
            }
            return self.on_flyout(msg, wp, lp);
        }
        if let Some(p) = self.peek.as_mut().filter(|p| p.hwnd == hwnd) {
            if let Some(down) = held {
                p.press(down, self.motion);
            }
            return self.on_peek(msg, lp);
        }
        let i = self.bar_index(hwnd)?;
        // A tucked or gone dock shows no buttons to press.
        if let Some(down) = held.filter(|_| self.bars[i].hiding.place() == Place::Out) {
            self.bars[i].press(down, self.motion);
        }
        if msg != 0 && msg == SHELL_MSG.get() {
            if wp.0 as u32 == HSHELL_GETMINRECT {
                return Some(self.min_rect(lp.0));
            }
            self.on_shell(wp.0, lp.0);
            return Some(LRESULT(0));
        }
        if is_explorer_news(msg, wp) {
            self.check_explorer();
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
                    for bar in &mut self.bars {
                        unsafe {
                            let _ = KillTimer(Some(bar.hwnd), TIMER_LENS);
                        }
                        bar.lens = lens::Lens::default();
                    }
                    self.redraw_all();
                }
            }
            WM_TIMER if wp.0 == peekbar::TIMER_PEEK => self.on_peek_timer(i),
            WM_TIMER if wp.0 == peekbar::TIMER_AIM => self.on_aim_timer(i),
            WM_TIMER if wp.0 == card::TIMER => self.card_tick(hwnd),
            WM_TIMER if wp.0 == card::TIMER_THROW => self.throw_tick(hwnd),
            WM_TIMER if wp.0 == TIMER_LENS => self.on_lens_timer(i),
            WM_TIMER if wp.0 == TIMER_MOTION => self.on_motion_timer(i),
            WM_APP_NUMBER => self.on_number(wp.0, lp.0 != 0),
            WM_APP_START => self.on_start_key(wp.0, lp.0 as usize),
            // The end of a drag isn't a click.
            WM_LBUTTONUP if self.end_press() => self.close_peek(),
            WM_CAPTURECHANGED => {
                self.end_press();
            }
            WM_TIMER if wp.0 == TIMER_LOOK => self.on_look_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_START_KEY => self.on_start_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_EXPLORER => self.on_explorer_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_DEAD => self.on_dead_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_SPACE => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SPACE);
                }
                self.keep_space();
            }
            WM_TIMER if wp.0 == tuck::TIMER_EDGE => self.on_edge_timer(i),
            WM_TIMER if wp.0 == tuck::TIMER_TUCK => self.on_tuck_timer(i),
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
                let on_launcher = matches!(hit, Some(BarHit::Start | BarHit::Task(_)));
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
                if !matches!(hit, Some(BarHit::Task(_))) || shift {
                    self.close_peek();
                }
                if let Some(h @ (BarHit::Task(_) | BarHit::Start)) = hit {
                    self.bounce(i, h);
                }
                match hit {
                    Some(BarHit::Tray(k)) => self.click_tray(k, msg),
                    Some(BarHit::Chevron) => self.toggle_overflow(i),
                    Some(h @ BarHit::Task(g)) => {
                        let anchor = self.bars[i].part_on_screen(h);
                        self.click_task(i, g, anchor, shift);
                    }
                    Some(BarHit::More) => self.more_menu(i),
                    Some(BarHit::Battery) if self.cfg.battery == BatteryOpens::Windows => windows_quick::toggle(self.quick_was_open),
                    Some(BarHit::Battery) if self.cfg.battery == BatteryOpens::Island => self.tx.send(AppEvent::OpenControls),
                    Some(h @ (BarHit::Wifi | BarHit::Volume | BarHit::Battery)) => self.toggle_quick_settings(i, h),
                    Some(BarHit::Clock) => self.toggle_calendar(i),
                    Some(BarHit::Start) if self.cfg.start_menu => self.toggle_start(i),
                    Some(h) => click(h),
                    None => {}
                }
            }
            WM_MBUTTONUP => {
                let (x, y) = point(lp);
                match self.bars[i].hit(x, y) {
                    Some(BarHit::Task(g)) => {
                        if let Some(group) = self.bar_groups(i).get(g).cloned() {
                            self.launch_group(&group);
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
                match self.bars[i].hit(x, y) {
                    Some(BarHit::Wifi) => self.wifi_menu(i),
                    Some(BarHit::Volume) => self.volume_menu(i),
                    Some(BarHit::Battery) => self.battery_menu(i),
                    Some(BarHit::Clock) => self.clock_menu(i),
                    hit => match right_menu(hit) {
                        RightMenu::WinX if self.cfg.start_menu => self.start_menu(i),
                        RightMenu::WinX => send_keys(&WIN_X),
                        RightMenu::Task(g) => self.task_menu(i, g),
                        RightMenu::Tray(k) => self.click_tray(k, msg),
                        RightMenu::Nothing => {}
                        RightMenu::Dock => self.dock_menu(i, x, y),
                    },
                }
            }
            WM_TIMER if wp.0 == TIMER_CLOCK => self.tick(),
            WM_TIMER if wp.0 == TIMER_FADE => self.drop_faded(),
            WM_APP_ANIM_DONE => self.on_anim_done(hwnd.0 as isize, wp.0),
            WM_APP_TASKS => self.on_window(wp.0 as isize),
            WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE => self.refresh_battery(),

            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// What a message means for the part under the pointer: held down (`true`),
/// let go or left (`false`), or neither. The right button counts too: it
/// opens a menu, and that is an action on the part as well.
fn held_down(msg: u32) -> Option<bool> {
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN => Some(true),
        WM_LBUTTONUP | WM_RBUTTONUP | WM_CAPTURECHANGED | WM_MOUSELEAVE => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_is_held_from_either_button_down_until_it_is_let_go_or_left() {
        for msg in [WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_RBUTTONDOWN] {
            assert_eq!(held_down(msg), Some(true), "{msg:#x}");
        }
        for msg in [WM_LBUTTONUP, WM_RBUTTONUP, WM_CAPTURECHANGED, WM_MOUSELEAVE] {
            assert_eq!(held_down(msg), Some(false), "{msg:#x}");
        }
        assert_eq!(held_down(WM_MOUSEMOVE), None);
    }
}
