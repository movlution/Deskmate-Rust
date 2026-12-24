//! The lone Windows key: opening our Start menu only when nothing else
//! reacted to it (see CLAUDE.md, "The Start menu").

use super::*;

/// Is this still the human Win tap the hook withheld from Windows?
fn current_win_tap(p: PendingStart, now_seq: usize, now_ext_seq: usize, now_fg: Option<isize>) -> bool {
    p.seq == now_seq && p.ext_seq == now_ext_seq && p.fg == now_fg
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum StartRoute { Ignore, Windows, Dock }

/// Only the validated lone-key path can give a masked tap back to Windows.
fn key_route(current: bool, custom: bool, place: Option<Place>) -> StartRoute {
    if !current { StartRoute::Ignore }
    else if custom && place.is_some_and(allows_start_surface) { StartRoute::Dock }
    else { StartRoute::Windows }
}

pub(super) fn allows_start_surface(place: Place) -> bool { place != Place::Gone }

impl Host {
    /// The Windows key alone: waits briefly in case another app claims it,
    /// then opens our Start menu on the screen of the pointer.
    pub(super) fn on_start_key(&mut self, seq: usize, ext_seq: usize) {
        let p = PendingStart { seq, ext_seq, fg: numkeys::fg_at_down() };
        if !current_win_tap(p, numkeys::start_seq(), numkeys::external_seq(), winwatch::foreground()) { return; }
        if self.flyout.as_ref().is_some_and(|f| f.start.is_some()) {
            self.cancel_pending_start();
            return self.close_flyout();
        }
        // No unvalidated native fallback on a stale queued key or disappearing host.
        let Some(b) = self.bars.first() else { return };
        self.pending_start = Some(p);
        unsafe {
            SetTimer(Some(b.hwnd), TIMER_START_KEY, START_SETTLE_MS, None);
        }
    }

    pub(super) fn cancel_pending_start(&mut self) {
        if self.pending_start.take().is_some()
            && let Some(b) = self.bars.first()
        {
            unsafe {
                let _ = KillTimer(Some(b.hwnd), TIMER_START_KEY);
            }
        }
    }

    pub(super) fn on_start_timer(&mut self, hwnd: HWND) {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_START_KEY);
        }
        let Some(p) = self.pending_start.take() else { return };
        if self.flyout.as_ref().is_some_and(|f| f.start.is_some()) {
            return;
        }
        self.refresh_hiding();
        let target = self.bar_at_pointer().or_else(|| self.tray_bar());
        let current = current_win_tap(p, numkeys::start_seq(), numkeys::external_seq(), winwatch::foreground());
        match key_route(current, self.cfg.start_menu, target.map(|i| self.bars[i].hiding.place())) {
            StartRoute::Ignore => return,
            StartRoute::Windows => return start_host::windows_start(),
            StartRoute::Dock => {}
        }
        let Some(i) = target else { return };
        if self.bars[i].hiding.place() != Place::Out {
            self.call_out(i);
        }
        self.toggle_start(i);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_current_lone_win_tap_yields_to_windows_on_the_presentation_monitor() {
        for place in [Place::Out, Place::Tucked, Place::Gone] {
            assert_eq!(key_route(false, true, Some(place)), StartRoute::Ignore);
            assert_eq!(key_route(false, false, Some(place)), StartRoute::Ignore);
        }
        assert_eq!(key_route(true, true, Some(Place::Gone)), StartRoute::Windows);
        assert_eq!(key_route(true, true, Some(Place::Out)), StartRoute::Dock);
        assert_eq!(key_route(true, true, Some(Place::Tucked)), StartRoute::Dock);
        assert_eq!(key_route(true, false, Some(Place::Out)), StartRoute::Windows);
        assert!(!allows_start_surface(Place::Gone), "a hidden Dock click must never open either menu");
    }
    use super::*;

    #[test]
    fn start_menu_only_opens_when_nothing_else_reacted_to_the_windows_key() {
        let p = PendingStart { seq: 3, ext_seq: 7, fg: Some(100) };
        assert!(current_win_tap(p, 3, 7, Some(100)));
        assert!(!current_win_tap(p, 4, 7, Some(100)), "newer Win press");
        assert!(!current_win_tap(p, 3, 8, Some(100)), "external shortcut input");
        assert!(!current_win_tap(p, 3, 7, Some(200)), "another window took the front");
        assert!(!current_win_tap(p, 3, 7, None), "foreground window closed");
    }
}
