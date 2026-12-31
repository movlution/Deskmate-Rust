//! Carries out the docks' hiding (see `hide`): reads the windows on each
//! screen, slides docks in and out, and watches the pointer while one is
//! out over a window.



use windows::Win32::Foundation::POINT;

use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, IsWindowVisible, KillTimer, SetTimer};


use super::hide::{Cover, Hiding, Place, Seen, cover_of};
use super::Host;
use crate::layout::RectI;
use crate::{log, monitors, window::foreground};

/// The pointer has rested against a tucked dock's edge.
pub(super) const TIMER_EDGE: usize = 3;
/// Looks whether the pointer has left a dock that is out over a window.
pub(super) const TIMER_AWAY: usize = 4;
/// Safety deadline so a tucking slide never leaves the strip click-through.
pub(super) const TIMER_TUCK: usize = 11;
pub(super) const TIMER_REVEAL: usize = 23;
/// How long the pointer must push before the dock comes (a pointer only
/// passing along the edge doesn't call it).
const EDGE_MS: u32 = 60;
const AWAY_MS: u32 = 180;
const TUCK_TIMEOUT_MS: u32 = 400;

fn pointer_in(r: RectI) -> bool {
    let mut p = POINT::default();
    let ok = unsafe { GetCursorPos(&mut p) }.is_ok();
    ok && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

impl Host {
    /// One native snapshot for all docks, independent of delayed task-list discovery.
    pub(super) fn refresh_hiding(&mut self) {
        let samples=foreground::scan_windows();
        let screens_changed = self.note_screens(samples.iter().filter(|s| !monitors::is_desktop(&s.app.class))
            .map(|s|(s.hwnd.0 as isize,s.monitor_id.clone())).collect());
        for i in 0..self.bars.len(){
            let Some(dock)=self.bars[i].dock() else{continue};
            let screen=self.bars[i].monitor.rect;
            let here:Vec<Seen>=foreground::screen_windows(&samples,screen).into_iter().map(|s|Seen{
                rect:s.app.rect,maximised:s.app.zoomed,snapped:s.snapped,framed:s.app.framed,
                game_popup:s.app.game_popup,class:s.app.class
            }).collect();
            let cover=cover_of(&here,screen,dock,self.cfg.hiding());
            let next=self.bars[i].hiding.set_cover(cover,self.in_use(i));
            self.apply_hiding(i,next);
        }
        // Update task grouping only after the fullscreen cover is applied.
        if screens_changed && self.apart() { self.redraw_all(); }
    }
    /// Where the windows on screen are now. Minimised ones stay with the
    /// screen they were last on.
    fn note_screens(&mut self, now: Vec<(isize, String)>) -> bool {
        let mut next = self.screens.clone();
        next.extend(now);
        next.retain(|h, _| self.tasks.window(*h).is_some());
        if next != self.screens {
            self.screens = next;
            true
        } else { false }
    }

    /// The pointer is on dock `i` or still at the edge that called it, or a
    /// menu of it is open.
    fn in_use(&self, i: usize) -> bool {
        let b = &self.bars[i];
        (b.hiding.place() == Place::Out && pointer_in(b.hover_zone()))
            || (b.hiding.watching() && pointer_in(b.strip()))
            || (b.keyboard.is_some() && super::access::focused(b.hwnd))
            || self.press.as_ref().is_some_and(|p| p.bar() == i)
            || self.flyout.as_ref().is_some_and(|f| f.bar == i)
            || self.peek.as_ref().is_some_and(|p| p.bar == i)
    }

    fn apply_hiding(&mut self, i: usize, next: Hiding) {
        let was = std::mem::replace(&mut self.bars[i].hiding, next);
        // Tucking can hide a semantic launcher without a subsequent draw.
        // Retire only local restore art; the native action was already sent.
        if next.place()!=Place::Out {self.validate_local_reveal();}
        if next.place() != Place::Tucked && std::mem::take(&mut self.bars[i].edge_touched) {
            unsafe {
                let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_EDGE);
            }
        }
        if was.place() == next.place() {
            if next.place()==Place::Gone && unsafe{IsWindowVisible(self.bars[i].hwnd)}.as_bool(){
                if let Err(e)=self.bars[i].enforce_fullscreen_hidden(){log::debug(&format!("fullscreen hide retry: {e}"));}
            }

            self.sync_away_timer(i, was);
            return;
        }
        let done = if next.place() == Place::Out {
            unsafe {
                let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_TUCK);
            }
            // Drawn before it slides in: it may be out of date.
            self.bars[i].open_up();
            if self.draw_bar(i) {
                let timeout = (1800.0 * self.cfg.speed.pace()).ceil() as u32;
                let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
                match self.bars[i].slide_in(self.motion, now.saturating_add(timeout as u64)) {
                    Ok(()) if self.motion => {
                        let hwnd = self.bars[i].hwnd;
                        unsafe { SetTimer(Some(hwnd), TIMER_REVEAL, timeout, None) };
                        Ok(())
                    }
                    Ok(()) => Ok(()),
                    Err(e) => {
                        let _ = self.bars[i].restore_hidden(was);
                        Err(e)
                    }
                }
            } else {
                self.bars[i].restore_hidden(was)
            }
        } else {
            let _ = unsafe { KillTimer(Some(self.bars[i].hwnd), TIMER_REVEAL) };
            if next.place()==Place::Gone {
                self.suppress_dock_popups_for_fullscreen(i);
            } else {
                self.armed.cancel(self.bars[i].hwnd);
                self.middle.cancel(self.bars[i].hwnd);
                self.tip.hide();
                self.close_peek();
                self.set_hover(i,None);
                if self.flyout.as_ref().is_some_and(|f|f.bar==i){self.close_flyout();}
            }
            let ms = ((TUCK_TIMEOUT_MS as f32 * self.cfg.speed.pace()).ceil() as u32).max(100);
            let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
            let r = self.bars[i].put_away(was.place(), self.motion, now.saturating_add(ms as u64), &self.dev, &self.text, &self.theme);
            unsafe {
                if self.bars[i].is_tucking() {
                    SetTimer(Some(self.bars[i].hwnd), TIMER_TUCK, ms, None);
                } else {
                    let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_TUCK);
                }
            }
            r
        };
        self.sync_away_timer(i, was);
        match done {
            Ok(()) => {
                self.place_tray();
                if next.place() == Place::Out && was.place() == Place::Gone {
                    self.verify_kept_space();
                }
            }
            Err(e) => {
                self.place_tray();
                log::debug(&format!("taskbar hide failed: {e}"));
            }
        }
    }

    fn sync_away_timer(&self, i: usize, was: Hiding) {
        let bar = &self.bars[i];
        if was.watching() != bar.hiding.watching() {
            unsafe {
                if bar.hiding.watching() {
                    SetTimer(Some(bar.hwnd), TIMER_AWAY, AWAY_MS, None);
                } else {
                    let _ = KillTimer(Some(bar.hwnd), TIMER_AWAY);
                }
            }
        }
    }

    pub(super) fn on_reveal_timer(&mut self, i: usize) {
        let bar = &mut self.bars[i];
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        let _ = unsafe { KillTimer(Some(bar.hwnd), TIMER_REVEAL) };
        let Some(remaining) = bar.reveal_wait_ms(now) else { return };
        if remaining != 0 {
            // A queued WM_TIMER from an older reveal may outlive KillTimer.
            unsafe { SetTimer(Some(bar.hwnd), TIMER_REVEAL, remaining.min(u32::MAX as u64) as u32, None) };
            return;
        }
        match bar.finish_reveal_without_notification() {
            Ok(()) => {
                self.redraw(i);
                self.resume_reveal_hover(i);
            }
            Err(e) => log::debug(&format!("taskbar reveal settle failed: {e}")),
        }
    }

    /// The pointer touched the window of a tucked dock. The time runs from
    /// the first touch: a hand is never quite still, and starting again with
    /// every move would keep the dock away for as long as it pushes.
    pub(super) fn on_edge_touch(&mut self, i: usize) {
        let mut p = POINT::default();
        if unsafe { GetCursorPos(&mut p) }.is_ok() {
            self.on_edge_point(i, p.x, p.y);
        }
    }

    pub(super) fn on_edge_point(&mut self, i: usize, x: i32, y: i32) {
        let b = &mut self.bars[i];
        if b.hiding.place() != Place::Tucked || !b.strip().contains(x, y) {
            return;
        }
        if b.is_tucking() {
            self.call_out(i);
        } else if !b.edge_touched {
            b.edge_touched = unsafe { SetTimer(Some(b.hwnd), TIMER_EDGE, EDGE_MS, None) } != 0;
        }
    }

    /// Still pushing after a moment: the dock comes.
    pub(super) fn on_edge_timer(&mut self, i: usize) {
        unsafe {
            let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_EDGE);
        }
        self.bars[i].edge_touched = false;
        if self.bars[i].hiding.place() == Place::Tucked && pointer_in(self.bars[i].wake_strip()) {
            self.call_out(i);
        }
    }

    /// Ensures a tuck slide never leaves the strip click-through if the
    /// compositor animation notification was missed or superseded.
    pub(super) fn on_tuck_timer(&mut self, i: usize) {
        unsafe {
            let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_TUCK);
        }
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        let Some(remaining) = self.bars[i].tuck_wait_ms(now) else { return };
        if remaining != 0 {
            unsafe { SetTimer(Some(self.bars[i].hwnd), TIMER_TUCK, remaining.min(u32::MAX as u64) as u32, None) };
            return;
        }
        if let Err(e) = self.bars[i].finish_tuck() {
            log::debug(&format!("taskbar tuck settle failed: {e}"));
        }
        self.wake_if_at_edge(i);
    }

    pub(super) fn wake_if_at_edge(&mut self, i: usize) {
        if self.bars[i].hiding.place() == Place::Tucked && pointer_in(self.bars[i].strip()) {
            self.call_out(i);
        }
    }

    /// Brings a tucked dock out over the window.
    pub(super) fn call_out(&mut self, i: usize) {
        if self.bars[i].hiding.place()==Place::Tucked {
            let screen=self.bars[i].monitor.rect;
            if foreground::screen_state(&foreground::app_windows(screen),screen).0 {
                let next=self.bars[i].hiding.set_cover(Cover::Fullscreen,false);
                self.apply_hiding(i,next);
                return;
            }
        }

        let next = self.bars[i].hiding.call();
        self.apply_hiding(i, next);
    }

    /// Only reveal a dock whose current visible app rail really contains this window.
    pub(super) fn show_task_attention(&mut self, hwnd: isize) {
        if self.tasks.active() == Some(hwnd) { return; }
        for i in 0..self.bars.len() {
            if self.bar_groups(i).iter().take(self.bars[i].shown_tasks()).any(|g| g.windows.contains(&hwnd)) {
                let next = self.bars[i].hiding.flash();
                self.apply_hiding(i, next);
            }
        }
    }

    pub(super) fn on_away_timer(&mut self, i: usize) {
        let next = self.bars[i].hiding.look(self.in_use(i));
        self.apply_hiding(i, next);
    }
}
