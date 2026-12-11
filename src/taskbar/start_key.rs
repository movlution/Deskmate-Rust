//! The lone Windows key: opening our Start menu only when nothing else
//! reacted to it (see CLAUDE.md, "The Start menu").

use super::*;

/// Only opens our Start menu when it is on, no newer Win press arrived,
/// no other app sent an input meanwhile, and the front window stayed put.
fn should_open_start_key(start_menu: bool, p: PendingStart, now_seq: usize, now_ext_seq: usize, now_fg: Option<isize>) -> bool {
    start_menu && p.seq == now_seq && p.ext_seq == now_ext_seq && p.fg == now_fg
}

impl Host {
    /// The Windows key alone: waits briefly in case another app claims it,
    /// then opens our Start menu on the screen of the pointer.
    pub(super) fn on_start_key(&mut self, seq: usize, ext_seq: usize) {
        if !self.cfg.start_menu {
            // Switched off since the key was pressed.
            return start_host::windows_start();
        }
        if self.flyout.as_ref().is_some_and(|f| f.start.is_some()) {
            self.cancel_pending_start();
            return self.close_flyout();
        }
        let p = PendingStart { seq, ext_seq, fg: numkeys::fg_at_down() };
        if !should_open_start_key(self.cfg.start_menu, p, numkeys::start_seq(), numkeys::external_seq(), winwatch::foreground()) {
            return;
        }
        let Some(b) = self.bars.first() else { return start_host::windows_start() };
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
        if !should_open_start_key(self.cfg.start_menu, p, numkeys::start_seq(), numkeys::external_seq(), winwatch::foreground()) {
            return;
        }
        let Some(i) = self.bar_at_pointer().or_else(|| self.tray_bar()) else { return start_host::windows_start() };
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
    fn start_menu_only_opens_when_nothing_else_reacted_to_the_windows_key() {
        let p = PendingStart { seq: 3, ext_seq: 7, fg: Some(100) };
        assert!(should_open_start_key(true, p, 3, 7, Some(100)));
        assert!(!should_open_start_key(false, p, 3, 7, Some(100)));
        assert!(!should_open_start_key(true, p, 4, 7, Some(100)), "newer Win press");
        assert!(!should_open_start_key(true, p, 3, 8, Some(100)), "external shortcut input");
        assert!(!should_open_start_key(true, p, 3, 7, Some(200)), "another window took the front");
        assert!(!should_open_start_key(true, p, 3, 7, None), "foreground window closed");
    }
}
