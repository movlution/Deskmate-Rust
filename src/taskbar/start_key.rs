//! The lone Windows key: opening our Start menu only when nothing else
//! reacted to it (see CLAUDE.md, "The Start menu").

use super::*;

const START_TOGGLE_COOLDOWN_MS: u64 = 180;

/// Is this still the human Win tap the hook withheld from Windows?
fn current_win_tap(p: PendingStart, now_seq: usize, now_ext_seq: usize, now_fg: Option<isize>) -> bool {
    p.seq == now_seq && p.ext_seq == now_ext_seq && p.fg == now_fg
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum StartRoute { Ignore, Windows, Dock }

/// When our custom Start menu is enabled (`custom == true`), NEVER yield back
/// to Windows Start (never self-inject `VK_LWIN`).
fn key_route(current: bool, custom: bool, place: Option<Place>) -> StartRoute {
    if !current {
        StartRoute::Ignore
    } else if custom {
        if place.is_some_and(allows_start_surface) {
            StartRoute::Dock
        } else {
            StartRoute::Ignore
        }
    } else {
        StartRoute::Windows
    }
}

pub(super) fn allows_start_surface(place: Place) -> bool { place != Place::Gone }

fn should_accept_start_seq(seq: usize, last_handled: usize) -> bool {
    seq != 0 && seq != last_handled
}

fn should_toggle_start(now_ms: u64, last_toggle_ms: u64) -> bool {
    last_toggle_ms == 0 || now_ms.saturating_sub(last_toggle_ms) >= START_TOGGLE_COOLDOWN_MS
}

impl Host {
    /// Opens or closes our Start menu on a validated lone Windows key tap,
    /// settling briefly first so any external launcher or shortcut bound to
    /// `Win` (such as Raycast) can inject keys or take the foreground.
    pub(super) fn on_start_key(&mut self, seq: usize, ext_seq: usize) {
        if !should_accept_start_seq(seq, self.last_handled_start_seq) {
            return;
        }
        let p = PendingStart { seq, ext_seq, fg: numkeys::fg_at_down() };
        if !current_win_tap(p, numkeys::start_seq(), numkeys::external_seq(), winwatch::foreground()) {
            return;
        }
        let now = buttons::now_ms();
        if !should_toggle_start(now, self.last_start_toggle_ms) {
            self.last_handled_start_seq = seq;
            self.cancel_pending_start();
            return;
        }
        if self.flyout.as_ref().is_some_and(|f| f.start.is_some()) {
            self.last_handled_start_seq = seq;
            self.last_start_toggle_ms = now;
            self.cancel_pending_start();
            return self.close_flyout();
        }
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if !flyout::should_reopen(last, &flyout::FlyoutKind::Start, now) {
            self.cancel_pending_start();
            return;
        }
        // Wait briefly in case another app claims Win via async injection or focus.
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
        if !should_accept_start_seq(p.seq, self.last_handled_start_seq) {
            return;
        }
        if self.flyout.as_ref().is_some_and(|f| f.start.is_some()) {
            return;
        }
        let now = buttons::now_ms();
        if !should_toggle_start(now, self.last_start_toggle_ms) {
            return;
        }
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if !flyout::should_reopen(last, &flyout::FlyoutKind::Start, now) {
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
        self.last_handled_start_seq = p.seq;
        self.last_start_toggle_ms = now;
        if self.bars[i].hiding.place() != Place::Out {
            self.call_out(i);
        }
        self.toggle_start(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_start_sequences_are_ignored() {
        assert!(!should_accept_start_seq(0, 0));
        assert!(!should_accept_start_seq(5, 5));
        assert!(should_accept_start_seq(6, 5));
    }

    #[test]
    fn start_toggle_cooldown_absorbs_rapid_spam() {
        assert!(should_toggle_start(1_000, 0));
        assert!(!should_toggle_start(1_050, 1_000));
        assert!(!should_toggle_start(1_179, 1_000));
        assert!(should_toggle_start(1_180, 1_000));
    }

    #[test]
    fn custom_start_menu_never_yields_back_to_windows_start() {
        for place in [Place::Out, Place::Tucked, Place::Gone] {
            assert_eq!(key_route(false, true, Some(place)), StartRoute::Ignore);
            assert_eq!(key_route(false, false, Some(place)), StartRoute::Ignore);
        }
        assert_eq!(key_route(true, true, Some(Place::Gone)), StartRoute::Ignore);
        assert_eq!(key_route(true, true, None), StartRoute::Ignore);
        assert_eq!(key_route(true, true, Some(Place::Out)), StartRoute::Dock);
        assert_eq!(key_route(true, true, Some(Place::Tucked)), StartRoute::Dock);
        assert_eq!(key_route(true, false, Some(Place::Out)), StartRoute::Windows);
        assert!(!allows_start_surface(Place::Gone), "a hidden Dock click must never open either menu");
    }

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
