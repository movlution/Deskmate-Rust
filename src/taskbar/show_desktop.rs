//! Show Desktop coordination: makes Deskmate's Desktop Launcher the default
//! Show Desktop target when active, minimizing visible user windows and keeping
//! Explorer's wallpaper/icons beneath the launcher until toggled back.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_LWIN;
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow, IsWindowVisible, SW_MINIMIZE, SW_RESTORE, ShowWindowAsync};

use super::desktop;
use crate::platform::win_facts::{self, send_keys};

/// Upper bound waiting for async `SW_MINIMIZE` across multiple heavy windows
/// (browsers/Electron) before classifying any still-visible window as stubborn.
const MAX_SETTLE_MS: u64 = 2000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TogglePlan {
    Minimize(Vec<isize>),
    RevealLauncher,
    Restore { windows: Vec<isize>, focus: Option<isize> },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ShowDesktopState {
    minimized: Vec<isize>,
    unminimizable: Vec<isize>,
    previous_fg: Option<isize>,
    opened_at_ms: u64,
    settled: bool,
}

impl ShowDesktopState {
    pub(super) fn is_active(&self) -> bool {
        !self.minimized.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.minimized.clear();
        self.unminimizable.clear();
        self.previous_fg = None;
        self.opened_at_ms = 0;
        self.settled = false;
    }

    pub(super) fn reconcile_live(&mut self, now_ms: u64) {
        if self.minimized.is_empty() && self.unminimizable.is_empty() {
            return;
        }
        self.reconcile_with(
            |h| unsafe {
                let hwnd = HWND(h as *mut _);
                IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool()
            },
            |h| unsafe { IsWindow(Some(HWND(h as *mut _))).as_bool() },
            now_ms,
        );
    }

    pub(super) fn reconcile_with(&mut self, still_visible: impl Fn(isize) -> bool, alive: impl Fn(isize) -> bool, now_ms: u64) {
        self.minimized.retain(|&h| alive(h));
        self.unminimizable.retain(|&h| alive(h));
        if self.minimized.is_empty() || self.settled {
            return;
        }
        if !self.minimized.iter().any(|&h| still_visible(h)) {
            self.settled = true;
            return;
        }
        if now_ms.saturating_sub(self.opened_at_ms) >= MAX_SETTLE_MS {
            let mut stayed = Vec::new();
            let mut kept = Vec::with_capacity(self.minimized.len());
            for h in self.minimized.drain(..) {
                if still_visible(h) {
                    stayed.push(h);
                } else {
                    kept.push(h);
                }
            }
            self.minimized = kept;
            self.unminimizable.extend(stayed);
            if self.minimized.is_empty() {
                self.previous_fg = None;
            }
            self.settled = true;
        }
    }

    pub(super) fn plan_toggle(&self, visible_tasks: &[isize], launcher_folded: bool) -> TogglePlan {
        let actionable: Vec<isize> = visible_tasks
            .iter()
            .copied()
            .filter(|h| !self.unminimizable.contains(h) && (self.settled || !self.minimized.contains(h)))
            .collect();
        if !actionable.is_empty() {
            TogglePlan::Minimize(actionable)
        } else if launcher_folded || self.minimized.is_empty() {
            TogglePlan::RevealLauncher
        } else {
            let mut windows = self.minimized.clone();
            windows.reverse();
            TogglePlan::Restore { windows, focus: self.previous_fg }
        }
    }

    pub(super) fn begin_minimize(&mut self, minimized: Vec<isize>, previous_fg: Option<isize>, now_ms: u64) {
        self.minimized = minimized;
        self.unminimizable.clear();
        self.previous_fg = previous_fg.filter(|h| self.minimized.contains(h));
        self.opened_at_ms = now_ms;
        self.settled = false;
    }

    pub(super) fn on_foreground_change_with(
        &mut self,
        front: Option<isize>,
        front_root: Option<isize>,
        is_dock_chrome: bool,
        is_launcher: bool,
        is_shell_desktop: bool,
        is_visible_task: bool,
        iconic: bool,
        now_ms: u64,
        still_visible: impl Fn(isize) -> bool,
        alive: impl Fn(isize) -> bool,
    ) {
        if self.minimized.is_empty() {
            return;
        }
        self.reconcile_with(still_visible, alive, now_ms);
        if self.minimized.is_empty() || is_dock_chrome || is_launcher || is_shell_desktop || !is_visible_task || iconic {
            return;
        }
        let matches_tracked = |list: &[isize]| front.is_some_and(|h| list.contains(&h)) || front_root.is_some_and(|r| list.contains(&r));
        if matches_tracked(&self.unminimizable) || (!self.settled && matches_tracked(&self.minimized)) {
            return;
        }
        self.clear();
    }

    pub(super) fn on_foreground_change(
        &mut self,
        front: Option<isize>,
        front_root: Option<isize>,
        is_dock_chrome: bool,
        is_launcher: bool,
        is_shell_desktop: bool,
        is_visible_task: bool,
        iconic: bool,
        now_ms: u64,
    ) {
        self.on_foreground_change_with(
            front,
            front_root,
            is_dock_chrome,
            is_launcher,
            is_shell_desktop,
            is_visible_task,
            iconic,
            now_ms,
            |h| unsafe {
                let hwnd = HWND(h as *mut _);
                IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool()
            },
            |h| unsafe { IsWindow(Some(HWND(h as *mut _))).as_bool() },
        );
    }

    /// Toggles Show Desktop via the Desktop Launcher when active, or falls back
    /// to Windows' native `Win+D` when the launcher is off.
    pub(super) fn toggle(&mut self) {
        if !desktop::is_active() {
            self.clear();
            send_keys(&[VK_LWIN.0, u16::from(b'D')]);
            return;
        }
        let now = unsafe { GetTickCount64() };
        self.reconcile_live(now);
        let visible: Vec<isize> = win_facts::visible_app_windows().into_iter().map(|h| h.0 as isize).collect();
        match self.plan_toggle(&visible, desktop::is_folded()) {
            TogglePlan::Minimize(candidates) => {
                let prev_fg = win_facts::foreground_root_hwnd().map(|h| h.0 as isize);
                let mut minimized = Vec::with_capacity(candidates.len());
                for h in candidates {
                    if unsafe { ShowWindowAsync(HWND(h as *mut _), SW_MINIMIZE) }.as_bool() {
                        minimized.push(h);
                    }
                }
                if minimized.is_empty() {
                    self.clear();
                } else {
                    self.begin_minimize(minimized, prev_fg, now);
                }
                desktop::reveal_for_show_desktop();
            }
            TogglePlan::RevealLauncher => {
                desktop::reveal_for_show_desktop();
            }
            TogglePlan::Restore { windows, focus } => {
                self.clear();
                desktop::sink_for_restore();
                let focus_target = focus
                    .filter(|&h| unsafe { IsWindow(Some(HWND(h as *mut _))).as_bool() })
                    .or_else(|| windows.iter().rev().copied().find(|&h| unsafe { IsWindow(Some(HWND(h as *mut _))).as_bool() }));
                for &h in windows.iter().filter(|&&h| Some(h) != focus_target) {
                    let hwnd = HWND(h as *mut _);
                    unsafe {
                        if IsWindow(Some(hwnd)).as_bool() && IsIconic(hwnd).as_bool() {
                            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                        }
                    }
                }
                if let Some(target) = focus_target {
                    win_facts::focus_window(HWND(target as *mut _));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_desktop_toggles_minimize_reveal_and_restore() {
        let mut s = ShowDesktopState::default();
        assert_eq!(s.plan_toggle(&[10, 20], false), TogglePlan::Minimize(vec![10, 20]));

        s.begin_minimize(vec![10, 20], Some(10), 1_000);
        assert!(s.is_active());

        // Folding the launcher reveals it first instead of restoring apps behind a folded pill.
        assert_eq!(s.plan_toggle(&[], true), TogglePlan::RevealLauncher);

        // Rapid double-tap Win+D while async SW_MINIMIZE is still settling still restores cleanly.
        assert_eq!(s.plan_toggle(&[20], false), TogglePlan::Restore { windows: vec![20, 10], focus: Some(10) });

        // Once settled with all apps minimized, second Show Desktop restores bottom-to-top and focuses previous foreground.
        s.reconcile_with(|_| false, |_| true, 1_100);
        assert_eq!(s.plan_toggle(&[], false), TogglePlan::Restore { windows: vec![20, 10], focus: Some(10) });

        // If the user opened another app manually while in Show Desktop mode, toggling minimizes that app instead.
        assert_eq!(s.plan_toggle(&[30], false), TogglePlan::Minimize(vec![30]));
    }

    #[test]
    fn slow_minimize_cascade_and_stubborn_windows_do_not_drop_restore_list() {
        let mut s = ShowDesktopState::default();
        s.begin_minimize(vec![10, 20, 99], Some(10), 1_000);

        // Owned popup (front=201, root=20) after 800ms while window 20 is still minimizing must NOT wipe restore list.
        s.on_foreground_change_with(Some(201), Some(20), false, false, false, true, false, 1_800, |h| h == 20, |_| true);
        assert!(s.is_active());

        // Focusing Desktop Launcher keeps the restore session alive.
        s.on_foreground_change_with(Some(500), Some(500), false, true, false, false, false, 1_900, |h| h == 20, |_| true);
        assert!(s.is_active());

        // Past MAX_SETTLE_MS, stubborn window 99 moves to unminimizable while 10 and 20 remain restorable.
        s.reconcile_with(|h| h == 99, |_| true, 1_000 + MAX_SETTLE_MS);
        assert_eq!(s.plan_toggle(&[99], false), TogglePlan::Restore { windows: vec![20, 10], focus: Some(10) });

        // Activating a real window after settle clears the restore list.
        s.on_foreground_change_with(Some(20), Some(20), false, false, false, true, false, 3_500, |_| false, |_| true);
        assert!(!s.is_active());
    }
}
