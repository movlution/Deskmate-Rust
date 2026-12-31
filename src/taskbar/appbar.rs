//! Negotiate real appbar coordinates with Explorer instead of treating the
//! position we asked for as the position the shell reserved.

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::Shell::{ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA, SHAppBarMessage};

use super::geometry::Side;
use crate::events::WM_APP_APPBAR;
use crate::layout::RectI;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SyncMode {
    IfChanged,
    Requery,
    Recommit,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Reservation {
    requested: Option<RectI>,
    offered: Option<RectI>,
    held: Option<RectI>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Register,
    Query,
    Commit,
    Remove,
}

impl Reservation {
    pub(super) fn held(&self) -> Option<RectI> {
        self.held
    }

    fn reconcile(&mut self, side: Side, screen: RectI, want: Option<RectI>, mode: SyncMode, mut send: impl FnMut(Command, RectI) -> Option<RectI>) -> bool {
        let Some(want) = want else {
            if self.held.is_some() {
                send(Command::Remove, RectI::default());
            }
            *self = Self::default();
            return true;
        };
        if mode == SyncMode::IfChanged && self.requested == Some(want) && self.held.is_some() {
            return true;
        }
        if self.held.is_none() && send(Command::Register, want).is_none() {
            // Retain the existing fallback only for a failed registration.
            return true;
        }
        let offer = send(Command::Query, want).and_then(|q| fit_offer(want, q, screen, side));
        let Some(offer) = offer else {
            send(Command::Remove, RectI::default());
            *self = Self::default();
            return false;
        };
        if mode != SyncMode::Recommit && self.offered == Some(offer) && self.held.is_some() {
            // ABM_SETPOS broadcasts ABN_POSCHANGED, possibly while we are
            // still inside the shell call. Re-query but don't echo the same
            // offer; remember both it and what the shell actually committed.
            self.requested = Some(want);
            return true;
        }
        let held = send(Command::Commit, offer)
            .or_else(|| {
                if mode != SyncMode::Recommit || self.held.is_none() {
                    return None;
                }
                send(Command::Register, want)?;
                let retry_offer = send(Command::Query, want).and_then(|q| fit_offer(want, q, screen, side))?;
                return send(Command::Commit, retry_offer);
            })
            .filter(|&r| inside(r, screen) && thickness(r, side) >= thickness(want, side));
        if held.is_none() {
            send(Command::Remove, RectI::default());
            *self = Self::default();
            return false;
        }
        *self = Self { requested: Some(want), offered: Some(offer), held };
        true
    }
}

fn thickness(r: RectI, side: Side) -> i32 {
    if side.is_vertical() { r.width() } else { r.height() }
}

fn inside(r: RectI, screen: RectI) -> bool {
    r.width() > 0 && r.height() > 0 && r.left >= screen.left && r.top >= screen.top && r.right <= screen.right && r.bottom <= screen.bottom
}

/// Windows moves the outside edge beyond competing bars. Restore the
/// requested cross thickness from that edge, retaining the negotiated span.
pub(super) fn fit_offer(want: RectI, q: RectI, screen: RectI, side: Side) -> Option<RectI> {
    let t = thickness(want, side);
    let r = match side {
        Side::Bottom => RectI { top: q.bottom.saturating_sub(t), ..q },
        Side::Top => RectI { bottom: q.top.saturating_add(t), ..q },
        Side::Left => RectI { right: q.left.saturating_add(t), ..q },
        Side::Right => RectI { left: q.right.saturating_sub(t), ..q },
    };
    (t > 0 && inside(r, screen)).then_some(r)
}

/// Workarea fallback must protect the whole depth claimed by an inset
/// reservation, rather than mistake the space in front of it for free room.
pub(super) fn protected_area(held: RectI, screen: RectI, side: Side) -> RectI {
    match side {
        Side::Bottom => RectI { bottom: screen.bottom, ..held },
        Side::Top => RectI { top: screen.top, ..held },
        Side::Left => RectI { left: screen.left, ..held },
        Side::Right => RectI { right: screen.right, ..held },
    }
}

pub fn edge_of(side: Side) -> u32 {
    match side {
        Side::Bottom => ABE_BOTTOM,
        Side::Top => ABE_TOP,
        Side::Left => ABE_LEFT,
        Side::Right => ABE_RIGHT,
    }
}

fn data(hwnd: HWND, side: Side, strip: RectI) -> APPBARDATA {
    APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: WM_APP_APPBAR,
        uEdge: edge_of(side),
        rc: RECT { left: strip.left, top: strip.top, right: strip.right, bottom: strip.bottom },
        lParam: LPARAM(0),
    }
}

/// False means a registered appbar failed to give a usable reservation;
/// the host should release Explorer instead of forcing a conflicting strip.
pub(super) fn apply(hwnd: HWND, side: Side, screen: RectI, bar: &mut Reservation, want: Option<RectI>, mode: SyncMode) -> bool {
    bar.reconcile(side, screen, want, mode, |cmd, rect| {
        let mut data = data(hwnd, side, rect);
        let message = match cmd {
            Command::Register => ABM_NEW,
            Command::Query => ABM_QUERYPOS,
            Command::Commit => ABM_SETPOS,
            Command::Remove => ABM_REMOVE,
        };
        unsafe { (SHAppBarMessage(message, &mut data) != 0).then_some(RectI { left: data.rc.left, top: data.rc.top, right: data.rc.right, bottom: data.rc.bottom }) }
    })
}

/// Detach before destroying or re-registering after Explorer restart.
pub(super) fn remove(hwnd: HWND, bar: &mut Reservation) {
    apply(hwnd, Side::Bottom, RectI::default(), bar, None, SyncMode::IfChanged);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: RectI = RectI { left: -1920, top: -30, right: 0, bottom: 1050 };
    const STRIP: RectI = RectI { top: 990, ..SCREEN };

    #[test]
    fn secondary_monitor_keeps_the_shell_adjusted_same_edge_strip() {
        let offered = RectI { bottom: 1008, left: -1850, ..STRIP };
        let placed = RectI { top: 948, ..offered };
        let mut bar = Reservation::default();
        let mut ops = Vec::new();
        assert!(bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::IfChanged, |cmd, r| {
            ops.push((cmd, r));
            Some(if cmd == Command::Query { offered } else { r })
        }));
        assert_eq!(ops, [(Command::Register, STRIP), (Command::Query, STRIP), (Command::Commit, placed)]);
        assert_eq!(bar.held(), Some(placed));
        assert_eq!(protected_area(placed, SCREEN, Side::Bottom), RectI { bottom: SCREEN.bottom, ..placed });
    }

    #[test]
    fn notification_requeries_but_does_not_echo_the_shell_commit() {
        let mut bar = Reservation::default();
        let held = RectI { left: STRIP.left + 3, ..STRIP };
        assert!(bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::IfChanged, |cmd, r| Some(if cmd == Command::Commit { held } else { r })));
        assert!(bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::IfChanged, |_, _| panic!("unchanged request should be cached")));
        let mut ops = Vec::new();
        assert!(bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::Requery, |cmd, r| {
            ops.push(cmd);
            Some(r)
        }));
        assert_eq!(ops, [Command::Query]);
        assert_eq!(bar.held(), Some(held));
        let shifted = RectI { top: 900, bottom: 960, ..STRIP };
        assert!(bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::Requery, |cmd, r| Some(if cmd == Command::Query { shifted } else { r })));
        assert_eq!(bar.held(), Some(shifted));
    }

    #[test]
    fn recommit_resends_commit_on_unchanged_offer_and_reregisters_if_dropped() {
        let mut bar = Reservation::default();
        assert!(bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::IfChanged, |_, r| Some(r)));
        let mut ops = Vec::new();
        assert!(bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::Recommit, |cmd, r| {
            ops.push(cmd);
            Some(r)
        }));
        assert_eq!(ops, [Command::Query, Command::Commit]);

        let mut ops2 = Vec::new();
        let mut unregistered = true;
        assert!(bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::Recommit, |cmd, r| {
            ops2.push(cmd);
            match cmd {
                Command::Commit if unregistered => {
                    unregistered = false;
                    None
                }
                _ => Some(r),
            }
        }));
        assert_eq!(ops2, [Command::Query, Command::Commit, Command::Register, Command::Query, Command::Commit]);
    }

    #[test]
    fn registration_refusal_keeps_the_legacy_fallback_but_invalid_negotiation_removes_it() {
        let mut bar = Reservation::default();
        assert!(bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::IfChanged, |cmd, _| {
            assert_eq!(cmd, Command::Register);
            None
        }));
        assert_eq!(bar.held(), None);
        let outside = RectI { bottom: SCREEN.top + 5, top: SCREEN.top, ..STRIP };
        let mut ops = Vec::new();
        assert!(!bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::Requery, |cmd, r| {
            ops.push(cmd);
            Some(if cmd == Command::Query { outside } else { r })
        }));
        assert_eq!(ops, [Command::Register, Command::Query, Command::Remove]);
        assert_eq!(bar.held(), None);
    }

    #[test]
    fn withholding_room_releases_held_strip_once_and_all_edges_preserve_thickness() {
        let mut bar = Reservation::default();
        assert!(bar.reconcile(Side::Bottom, SCREEN, Some(STRIP), SyncMode::IfChanged, |_, r| Some(r)));
        assert!(bar.reconcile(Side::Bottom, SCREEN, None, SyncMode::IfChanged, |cmd, r| {
            assert_eq!(cmd, Command::Remove);
            Some(r)
        }));
        assert!(bar.reconcile(Side::Bottom, SCREEN, None, SyncMode::IfChanged, |_, _| panic!("already removed")));
        for side in [Side::Bottom, Side::Top, Side::Left, Side::Right] {
            let wanted = super::super::geometry::bar_rect(SCREEN, 1.25, 40.0, side);
            let shifted = RectI { left: -1900, top: -10, right: -20, bottom: 1030 };
            let r = fit_offer(wanted, shifted, SCREEN, side).unwrap();
            assert_eq!(thickness(r, side), 50);
            assert!(inside(r, SCREEN));
        }
    }
}
