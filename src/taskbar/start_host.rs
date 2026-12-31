//! The dock's own Start menu in its flyout: opening it from the button or the
//! Windows key, its input, and the answers of its search.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_LWIN, VK_RWIN};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, KillTimer, SetTimer, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_CONTEXTMENU, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};
use super::buttons::{OpenFlyout, now_ms};
use super::bar::BarHit;
use super::flyout::{self, Flyout, FlyoutKind};
use super::pins;
use super::power;
use super::start::{self, Keyed, StartAction, StartMenu};
use super::start_context::{self, Choice as StartContextChoice};
use super::{Host, WM_MOUSELEAVE, point};
use crate::log;
use crate::net;
use crate::platform::shell::open_target as open;
use crate::platform::win_facts::send_keys;
use crate::search;

/// Redraws the Start menu while the casino's cards turn over or their row
/// slides; it runs only then.
pub(super) const TIMER_FLIP: usize = 16;
const FLIP_FRAME_MS: u32 = 15;

/// Windows' own Start menu, when ours can't open.
/// What the Windows key does to the open menu, as its own window sees it.
#[derive(Debug, PartialEq)]
enum WinKey {
    /// Down: keep Windows' Start shut when it comes up.
    Mask,
    /// Up, alone: close ours.
    Close,
    Nothing,
}

/// The key `vk` went down or `up` in the menu's window. A backstop for the
/// dock's keyboard hook: another app's hook (a launcher, remote desktop)
/// can keep the key from it, but not from the window that has the keyboard.
fn win_key(vk: u16, up: bool, held: &mut bool) -> WinKey {
    let win = vk == VK_LWIN.0 || vk == VK_RWIN.0;
    match (win, up) {
        (true, false) if *held => WinKey::Nothing,
        (true, false) => {
            *held = true;
            WinKey::Mask
        }
        (true, true) if std::mem::take(held) => WinKey::Close,
        // Our own mask key is no other key.
        (false, false) if vk != 0xE8 => {
            *held = false;
            WinKey::Nothing
        }
        _ => WinKey::Nothing,
    }
}

/// Classifies whether a window-procedure message carries a Start-flyout `Win` key event.
fn flyout_win_msg(msg: u32, vk: u16) -> Option<bool> {
    let win = vk == VK_LWIN.0 || vk == VK_RWIN.0;
    match msg {
        WM_KEYDOWN => Some(false),
        WM_KEYUP => Some(true),
        WM_SYSKEYDOWN if win => Some(false),
        WM_SYSKEYUP if win => Some(true),
        _ => None,
    }
}

pub(super) fn windows_start() {
    send_keys(&[VK_LWIN.0]);
}

impl Host {
    /// Opens our own Start menu over dock `i`'s Start button, or closes it.
    /// Windows' own opens when ours can't.
    pub(super) fn toggle_start(&mut self, i: usize) {
        self.cancel_pending_start();
        if !super::start_key::allows_start_surface(self.bars[i].hiding.place()) { return; }
        let kind = FlyoutKind::Start;
        if self.flyout.as_ref().is_some_and(|f| f.flyout.kind == kind) {
            self.close_flyout();
            return;
        }
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if !flyout::should_reopen(last, &kind, now_ms()) {
            return;
        }
        let Some(anchor) = self.bars[i].part_on_screen(BarHit::Start).or_else(|| {
            if self.cfg.start_menu {
                let _ = self.draw_bar(i);
                self.bars[i].part_on_screen(BarHit::Start)
            } else {
                None
            }
        }) else {
            if !self.cfg.start_menu {
                windows_start();
            }
            return;
        };
        self.tip.hide();
        self.close_peek();
        let start_return = self.start_focus_return();
        let mon = self.bars[i].monitor.clone();
        self.catalog.on_open(&self.tx, mon.scale);
        let mut menu = StartMenu::new(start::height_for(mon.rect.height() as f32 / mon.scale, !self.side.is_vertical()));
        menu.casino = self.bars[i].style.casino;
        menu.set_arcade_impact(self.arcade_start);
        menu.set_motion(crate::window::motion::enabled(), self.cfg.speed.pace());
        menu.pins = self.cfg.pinned.clone().unwrap_or_default();
        menu.now = now_ms();
        menu.flip_in();
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &mon, self.side, menu.size()) {
            Ok(f) => {
                let cat = &mut self.catalog;
                let _ = f.draw(&self.dev, &self.text, &self.theme, |p| menu.draw(p, cat));
                crate::window::cursor::working(f.hwnd, cat.loading());
                let animating = menu.animating();
                let flyout_hwnd = f.hwnd;
                f.show();
                // What is typed from now on comes here.
                menu.field.focus(flyout_hwnd);
                self.replace_flyout(OpenFlyout { start: Some(menu), start_return, ..OpenFlyout::plain(f, i, anchor) });
                if animating {
                    unsafe {
                        SetTimer(Some(flyout_hwnd), TIMER_FLIP, FLIP_FRAME_MS, None);
                    }
                }
                self.redraw(i);
            }
            Err(e) => {
                log::debug(&format!("taskbar start menu failed: {e}"));
                if !self.cfg.start_menu {
                    windows_start();
                }
            }
        }
    }

    pub(super) fn draw_start(&mut self) {
        let Some(f) = self.flyout.as_mut() else { return };
        let Some(m) = f.start.as_mut() else { return };
        let cat = &mut self.catalog;
        m.now = now_ms();
        crate::window::cursor::working(f.flyout.hwnd, cat.loading());
        if let Err(e) = f.flyout.draw(&self.dev, &self.text, &self.theme, |p| m.draw(p, cat)) {
            log::debug(&format!("taskbar start menu draw failed: {e}"));
        }
        unsafe {
            if m.animating() {
                SetTimer(Some(f.flyout.hwnd), TIMER_FLIP, FLIP_FRAME_MS, None);
            } else {
                let _ = KillTimer(Some(f.flyout.hwnd), TIMER_FLIP);
            }
        }
    }

    /// Lights up what is under the pointer at (`px`, `py`), client px.
    fn hover_start(&mut self, px: i32, py: i32) {
        let Some(f) = self.flyout.as_mut() else { return };
        let Some(m) = f.start.as_mut() else { return };
        let (x, y) = f.flyout.to_dip(px, py);
        if !f.tracking {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: f.flyout.hwnd, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut t);
            }
            f.tracking = true;
        }
        f.flyout.show_hover(m.hit_at(x, y).and_then(|h| h.hover), &self.theme);
        let pressed = m.point_press(x, y);
        let card = m.point_hand(x, y);
        if m.point_power(x, y) || card || pressed {
            self.draw_start();
        }
    }

    /// The same where the pointer is now: what is under it changed.
    fn hover_start_again(&mut self, hwnd: HWND) {
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err() || !ScreenToClient(hwnd, &mut pt).as_bool() {
                return;
            }
        }
        self.hover_start(pt.x, pt.y);
    }

    /// Does what was clicked or chosen in the Start menu.
    fn run_start(&mut self, a: StartAction) {
        let hwnd = self.flyout.as_ref().map(|f| f.flyout.hwnd);
        match a {
            StartAction::Focus => {}
            StartAction::AllApps => {
                if let Some(m) = self.flyout.as_mut().and_then(|o| o.start.as_mut()) {
                    m.show_all_apps(&self.catalog);
                }
                self.draw_start();
                if let Some(h) = hwnd {
                    self.hover_start_again(h);
                }
            }
            StartAction::Open(f) => {
                // Opened while the menu still has the focus: what opens may
                // come to the front.
                if search::open(&f.target) {
                    self.catalog.opened(&f);
                    self.close_flyout();
                } else {
                    if let Some(m) = self.flyout.as_mut().and_then(|o| o.start.as_mut()) {
                        m.could_not_open(&f, &self.catalog);
                    }
                    self.draw_start();
                }
            }
            StartAction::Settings => {
                open("ms-settings:");
                self.close_flyout();
            }
            StartAction::Explorer => {
                open("explorer.exe");
                self.close_flyout();
            }
            StartAction::ClearRecent => {
                self.catalog.clear_recent();
                if let Some(m) = self.flyout.as_mut().and_then(|o| o.start.as_mut()) {
                    m.on_apps(&self.catalog);
                }
                self.draw_start();
                if let Some(h) = hwnd {
                    self.hover_start_again(h);
                }
            }
            StartAction::Hand(set) => {
                if let Some(m) = self.flyout.as_mut().and_then(|o| o.start.as_mut()) {
                    m.now = now_ms();
                    m.pick_set(set, &self.catalog);
                }
                self.draw_start();
                if let Some(h) = hwnd {
                    self.hover_start_again(h);
                }
            }
            StartAction::Slide(forward) => {
                if let Some(m) = self.flyout.as_mut().and_then(|o| o.start.as_mut())
                    && (m.slide_hand(forward, &self.catalog) || (m.casino && m.arcade_impact))
                {
                    // Also clear an Arcade press at the end of the hand;
                    // this static response is not a fictitious new slide.
                    self.draw_start();
                }
            }
            StartAction::Power | StartAction::Dismiss => {
                if let Some(m) = self.flyout.as_mut().and_then(|o| o.start.as_mut()) {
                    if a == StartAction::Power {
                        m.toggle_power();
                    } else {
                        m.dismiss();
                    }
                }
                self.draw_start();
                if let Some(h) = hwnd {
                    self.hover_start_again(h);
                }
            }
            StartAction::Do(p) => {
                self.close_flyout();
                // Sleep returns only on waking: not on this thread.
                net::spawn("power", move || power::run(p));
            }
        }
    }

    fn start_context_menu(&mut self, hwnd: HWND, pointer: Option<(i32, i32)>) -> Option<()> {
        let f = self.flyout.as_mut()?;
        let dip = pointer.map(|(x, y)| f.flyout.to_dip(x, y));
        let (app, hit) = f.start.as_mut()?.context_app(dip, &self.catalog)?;
        let search::Target::App(id) = &app.target else { return None };
        let scale = self.bars.get(f.bar)?.monitor.scale;
        let (x, y) = pointer.unwrap_or_else(|| (((hit.x + hit.w / 2.0) * scale).round() as i32, ((hit.y + hit.h) * scale).round() as i32));
        let mut at = POINT { x, y };
        if !unsafe { ClientToScreen(hwnd, &mut at) }.as_bool() {
            return None;
        }
        let entry = format!(r"shell:AppsFolder\{id}");
        let exe = (!id.contains('!')).then(|| pins::program_of_app(id)).flatten();
        let candidate = self.cfg.pinned.as_ref().and_then(|list| {
            list.iter().enumerate().find_map(|(i, pin)| {
                let keys = self.tasks.pin_keys(i)?;
                let identical = pin.eq_ignore_ascii_case(&entry) || keys.aumid.as_ref().is_some_and(|a| a.eq_ignore_ascii_case(id));
                let same_exe = keys.aumid.is_none() && exe.as_ref().zip(keys.exe.as_ref()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
                (identical || same_exe).then_some(i)
            })
        });
        match start_context::show(hwnd, at, id, candidate.is_some()) {
            StartContextChoice::Open => self.run_start(StartAction::Open(app)),
            StartContextChoice::DockPin => {
                let list = self.cfg.pinned.clone().unwrap_or_default();
                let new = candidate.map_or_else(|| pins::pinned_with(&list, &entry), |i| pins::pinned_without(&list, i));
                self.set_pinned(new);
                self.hover_start_again(hwnd);
            }
            StartContextChoice::Native => self.close_flyout(),
            StartContextChoice::Dismissed => self.hover_start_again(hwnd),
        }
        Some(())
    }

    pub(super) fn on_start_flyout(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let hwnd = self.flyout.as_ref()?.flyout.hwnd;
        let now = now_ms();
        self.flyout.as_mut()?.start.as_mut()?.now = now;
        if let Some(is_up) = flyout_win_msg(msg, wp.0 as u16) {
            let m = self.flyout.as_mut()?.start.as_mut()?;
            match win_key(wp.0 as u16, is_up, &mut m.win_held) {
                WinKey::Mask => {
                    // Only inject the mask backstop if `numkeys` is NOT already
                    // tracking this `Win` press (injecting `VK_NOTHING` mid-hold
                    // would break external single-tap launchers like Raycast).
                    if !super::numkeys::win_in_progress() {
                        super::numkeys::mask_start_sync();
                    }
                }
                WinKey::Close => {
                    self.last_handled_start_seq = super::numkeys::start_seq();
                    self.last_start_toggle_ms = now;
                    self.close_flyout();
                }
                WinKey::Nothing if is_up => return None,
                WinKey::Nothing => {}
            }
            if is_up || matches!(VIRTUAL_KEY(wp.0 as u16), VK_LWIN | VK_RWIN) {
                return Some(LRESULT(0));
            }
        }
        match msg {
            WM_TIMER if wp.0 == TIMER_FLIP => self.draw_start(),
            WM_MOUSEMOVE => {
                let (px, py) = point(lp);
                self.hover_start(px, py);
            }
            WM_MOUSELEAVE => {
                let f = self.flyout.as_mut()?;
                f.tracking = false;
                f.flyout.show_hover(None, &self.theme);
                let m = f.start.as_mut()?;
                let pressed = m.cancel_press();
                let card = m.point_hand(-1.0, -1.0);
                if m.point_power(-1.0, -1.0) || card || pressed {
                    self.draw_start();
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let f = self.flyout.as_mut()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                if f.start.as_mut()?.press(x, y) { self.draw_start(); }
            }
            WM_LBUTTONUP => {
                let f = self.flyout.as_mut()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                let m = f.start.as_mut()?;
                let pressed = m.pressed_at().is_some();
                let action = m.release(x, y);
                let needs_cleanup = pressed && matches!(&action, None | Some(StartAction::Focus));
                // Real activation happens first, without waiting for art.
                if let Some(a) = action { self.run_start(a); }
                if needs_cleanup { self.draw_start(); }
            }
            WM_CAPTURECHANGED | windows::Win32::UI::WindowsAndMessaging::WM_CANCELMODE | windows::Win32::UI::WindowsAndMessaging::WM_KILLFOCUS => {
                if self.flyout.as_mut()?.start.as_mut()?.cancel_press() { self.draw_start(); }
            }
            WM_RBUTTONUP => {
                if self.flyout.as_mut()?.start.as_mut()?.cancel_press() { self.draw_start(); }
                self.start_context_menu(hwnd, Some(point(lp)));
            }
            WM_CONTEXTMENU if lp.0 == -1 => {
                if self.flyout.as_mut()?.start.as_mut()?.cancel_press() { self.draw_start(); }
                self.start_context_menu(hwnd, None);
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as i32;
                let (sx, sy) = point(lp);
                let mut pt = POINT { x: sx, y: sy };
                if unsafe { ScreenToClient(hwnd, &mut pt) }.as_bool() {
                    let f = self.flyout.as_mut()?;
                    let (x, y) = f.flyout.to_dip(pt.x, pt.y);
                    let m = f.start.as_mut()?;
                    let cancelled = m.cancel_press();
                    if (m.wants_wheel(x, y) && m.on_wheel(delta, x, y, &self.catalog)) || cancelled {
                        self.draw_start();
                        self.hover_start_again(hwnd);
                    }
                }
            }
            WM_KEYDOWN if super::access::from_start(wp.0, lp) && self.focus_dock_from_start() => {}
            WM_KEYDOWN => match self.flyout.as_mut()?.start.as_mut()?.on_key(VIRTUAL_KEY(wp.0 as u16), &self.catalog) {
                Keyed::Ignored => return None,
                Keyed::Redraw => self.draw_start(),
                Keyed::Run(a) => self.run_start(a),
                Keyed::Close => self.close_flyout(),
            },
            WM_CHAR => {
                let c = char::from_u32(wp.0 as u32)?;
                if self.flyout.as_mut()?.start.as_mut()?.type_char(c, &self.catalog) {
                    self.draw_start();
                    self.hover_start_again(hwnd);
                }
            }
            WM_CLOSE => self.close_flyout(),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    /// News for the Start menu: the apps, their icons, files.
    pub(super) fn on_start_news(&mut self, news: search::News) {
        let menu = self.flyout.as_mut().and_then(|f| f.start.as_mut());
        let open = menu.is_some();
        let redraw = match news {
            search::News::Paste { .. } | search::News::PathChecked { .. } => false, // addressed to the Search tab only
            search::News::Files { asked, paths } => menu.is_some_and(|m| m.on_files(asked, paths, &self.catalog)),
            search::News::Apps(_) => {
                let changed = self.catalog.on_news(&self.dev, news);
                match self.flyout.as_mut().and_then(|f| f.start.as_mut()) {
                    Some(m) if changed => m.on_apps(&self.catalog),
                    Some(_) => {}
                    // Read ahead: nothing more is asked until it opens.
                    None => self.catalog.on_close(),
                }
                changed
            }
            // Asked for a menu since closed: asked again when it opens.
            search::News::Icon { .. } if !open => false,
            search::News::Icon { .. } => self.catalog.on_news(&self.dev, news),
        };
        if redraw && open {
            self.draw_start();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LWIN: u16 = VK_LWIN.0;

    #[test]
    fn the_windows_key_alone_in_the_menu_shuts_windows_start_and_closes_ours() {
        let mut held = false;
        assert_eq!(win_key(LWIN, false, &mut held), WinKey::Mask);
        assert_eq!(win_key(LWIN, false, &mut held), WinKey::Nothing, "a repeat masks once");
        assert_eq!(win_key(0xE8, false, &mut held), WinKey::Nothing, "our own mask key");
        assert_eq!(win_key(LWIN, true, &mut held), WinKey::Close);
        assert!(!held);
        assert_eq!(flyout_win_msg(WM_SYSKEYDOWN, VK_LWIN.0), Some(false));
        assert_eq!(flyout_win_msg(WM_SYSKEYUP, VK_RWIN.0), Some(true));
        assert_eq!(flyout_win_msg(WM_SYSKEYDOWN, u16::from(b'E')), None);
    }

    #[test]
    fn the_windows_key_with_another_key_does_not_close_the_menu() {
        let mut held = false;
        assert_eq!(win_key(LWIN, false, &mut held), WinKey::Mask);
        assert_eq!(win_key(u16::from(b'E'), false, &mut held), WinKey::Nothing);
        assert_eq!(win_key(LWIN, true, &mut held), WinKey::Nothing);
        assert_eq!(win_key(LWIN, true, &mut false), WinKey::Nothing, "a release seen without its press");
    }
}
