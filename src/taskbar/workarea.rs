//! The part of each screen Windows gives maximised windows.
//!
//! Windows' taskbar, hidden while ours runs, can go on holding its strip:
//! switching it to auto-hide should free it, but Windows ignores that for a
//! bar on the side. So the strip is taken back here, and given back with
//! Windows' bar.
//!
//! Explorer puts its own value back whenever it hears of a change, and so
//! would argue with us for ever, every maximised window shaking along. So
//! nothing is announced: the windows already maximised or snapped are moved
//! here instead. Explorer still sets its value for reasons of its own (an
//! app bar came, a screen changed); `Guard` bounds the answers to that.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_SETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use super::reflow::Screen;

use super::geometry::Side;
use crate::layout::RectI;
use crate::monitors::MonitorInfo;
use crate::{log, monitors};

/// The side of `screen` a taskbar at `tray` lies along; `None` when it
/// isn't on this screen (or has slid off it).
fn side_of(tray: RectI, screen: RectI) -> Option<Side> {
    let inside = tray.left >= screen.left && tray.top >= screen.top && tray.right <= screen.right && tray.bottom <= screen.bottom;
    if !inside || tray.width() <= 0 || tray.height() <= 0 {
        return None;
    }
    let across = tray.width() >= tray.height();
    match () {
        _ if across && tray.bottom == screen.bottom => Some(Side::Bottom),
        _ if across && tray.top == screen.top => Some(Side::Top),
        _ if !across && tray.left == screen.left => Some(Side::Left),
        _ if !across && tray.right == screen.right => Some(Side::Right),
        _ => None,
    }
}

/// `work` with the strip a bar at `strip` held freed. `None` when that
/// strip isn't what limits it.
pub fn reclaimed(work: RectI, screen: RectI, strip: RectI) -> Option<RectI> {
    let new = match side_of(strip, screen)? {
        Side::Left if work.left == strip.right => RectI { left: screen.left, ..work },
        Side::Right if work.right == strip.left => RectI { right: screen.right, ..work },
        Side::Top if work.top == strip.bottom => RectI { top: screen.top, ..work },
        Side::Bottom if work.bottom == strip.top => RectI { bottom: screen.bottom, ..work },
        _ => return None,
    };
    (new != work).then_some(new)
}

/// `work` with the strip of a bar at `strip` taken out of it. `None` when
/// it already is, or the bar isn't on this screen.
pub fn taken(work: RectI, screen: RectI, strip: RectI) -> Option<RectI> {
    let new = match side_of(strip, screen)? {
        Side::Left => RectI { left: work.left.max(strip.right), ..work },
        Side::Right => RectI { right: work.right.min(strip.left), ..work },
        Side::Top => RectI { top: work.top.max(strip.bottom), ..work },
        Side::Bottom => RectI { bottom: work.bottom.min(strip.top), ..work },
    };
    (new != work).then_some(new)
}

/// `work` once the bars at `gone` hold nothing any more and those at `here`
/// hold their strips. Space other apps' bars hold stays theirs.
#[cfg(test)]
pub fn settled(work: RectI, screen: RectI, gone: &[RectI], here: &[RectI]) -> RectI {
    settled_keeping(work, screen, gone, here, &[])
}

/// As `settled`, but never freeing what our app bars at `ours` hold:
/// Windows keeps that strip out of the work area for them.
pub fn settled_keeping(work: RectI, screen: RectI, gone: &[RectI], here: &[RectI], ours: &[RectI]) -> RectI {
    // Reclaim only our acknowledged old depth, then clamp to any new
    // reservation. Rejecting the whole intermediate rect leaves an old
    // larger fallback stuck when a registered dock shrinks.
    let protect = |w: RectI| ours.iter().fold(w, |w, o| taken(w, screen, *o).unwrap_or(w));
    let freed = gone.iter().fold(work, |w, g| reclaimed(w, screen, *g).map(protect).unwrap_or(w));
    here.iter().fold(freed, |w, h| taken(w, screen, *h).unwrap_or(w))
}

/// Where a maximised or snapped window at `r` goes when the work area
/// turns from `old` into `new`: its edges that lay on the old one's follow
/// (a maximised window's lie a frame's width outside it). `None` when none
/// do.
pub fn followed(r: RectI, old: RectI, new: RectI) -> Option<RectI> {
    let edge = |at: i32, was: i32, now: i32| if (at - was).abs() <= FRAME_PX { at + now - was } else { at };
    let moved = RectI {
        left: edge(r.left, old.left, new.left),
        top: edge(r.top, old.top, new.top),
        right: edge(r.right, old.right, new.right),
        bottom: edge(r.bottom, old.bottom, new.bottom),
    };
    (moved != r).then_some(moved)
}

/// The most a window's frame hangs over the work area (physical px).
const FRAME_PX: i32 = 24;

/// Lets a change through at most `GUARD_MAX` times in `GUARD_MS`.
#[derive(Default, Debug)]
pub struct Guard {
    since: u64,
    count: u32,
    failures: u32,
    shell_wait_until: u64,
    pending: Vec<Screen>,
    started: Option<std::time::Instant>,
}

const GUARD_MS: u64 = 10_000;
const GUARD_MAX: u32 = 6;

impl Guard {
    /// A newly accepted appbar rectangle can arrive before rcWork updates.
    /// Give Explorer one short grace period, not a new delay on every
    /// unchanged ABN_POSCHANGED callback. Auto-hide removes room immediately.
    pub(super) fn wait_for_shell(&mut self, new_receipt: bool, stays: bool, now: u64) -> u64 {
        if !stays { self.shell_wait_until = 0; }
        else if new_receipt { self.shell_wait_until = now.saturating_add(120); }
        self.shell_wait_until.saturating_sub(now)
    }
    /// Before asking the shell to acquire, resize, or release a reservation.
    pub(super) fn begin_transition(&mut self, monitors: &[RectI]) {
        self.finish_transition();
        self.failures = 0;
        self.pending = monitors.iter().filter_map(|&r| Screen::capture(r)).collect();
        self.started = Some(std::time::Instant::now());
    }

    /// Keep an outstanding snapshot briefly if Explorer posts rcWork later.
    pub(super) fn finish_transition(&mut self) -> bool {
        if self.started.is_none_or(|t| t.elapsed() > std::time::Duration::from_millis(600)) {
            if self.pending.iter().any(Screen::awaiting_geometry) {
                log::debug("taskbar: work-area resize did not visibly settle before timeout; leaving window alone");
            }
            self.pending.clear();
        } else {
            self.pending.retain_mut(|s| !s.settle());
        }
        !self.pending.is_empty()
    }

    /// How long until it lets a change through again (0: now).
    pub fn opens_in(&self, now: u64) -> u64 {
        if self.count < GUARD_MAX { 0 } else { (self.since + GUARD_MS).saturating_sub(now) }
    }

    pub fn pass(&mut self, now: u64) -> bool {
        if now.saturating_sub(self.since) >= GUARD_MS {
            self.since = now;
            self.count = 0;
            self.failures = 0;
        }
        self.count += 1;
        self.count <= GUARD_MAX
    }
}

/// True when any strip in `here` still intrudes into its screen's work area.
pub(super) fn needs_room(observed: &[(RectI, RectI)], here: &[RectI]) -> bool {
    observed.iter().any(|&(screen, work)| here.iter().any(|&strip| taken(work, screen, strip).is_some()))
}

pub(super) fn any_missing_room(here: &[RectI]) -> bool {
    !here.is_empty() && needs_room(&screens(), here)
}

fn rect_i(r: RECT) -> RectI {
    RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

/// Every screen: its whole rect and work area.
fn screens() -> Vec<(RectI, RectI)> {
    let of = |m: &MonitorInfo| {
        let r = RECT { left: m.rect.left, top: m.rect.top, right: m.rect.right, bottom: m.rect.bottom };
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let ok = unsafe { GetMonitorInfoW(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST), &mut mi) }.as_bool();
        ok.then(|| (rect_i(mi.rcMonitor), rect_i(mi.rcWork)))
    };
    monitors::enumerate().iter().filter_map(of).collect()
}

/// The work areas to change, (from, to).
fn changes(gone: &[RectI], here: &[RectI], ours: &[RectI]) -> Vec<(RectI, RectI)> {
    let one = |(screen, work): (RectI, RectI)| (work, settled_keeping(work, screen, gone, here, ours));
    screens().into_iter().map(one).filter(|(old, new)| old != new).collect()
}

/// While our dock runs: the bars at `gone` (Windows' hidden ones, and
/// places our docks had) hold nothing, and our docks at `here` their strips;
/// what our app bars at `ours` hold, Windows keeps for them.
pub(super) enum Keep { Done, Deferred(u64), Failed }

pub(super) fn keep(gone: &[RectI], here: &[RectI], ours: &[RectI], held: &mut Vec<RectI>, guard: &mut Guard, now: u64) -> Keep {
    let observed = screens();
    reconcile(&observed, gone, here, ours, held, guard, now, change)
}

// Record fallback ownership *per acknowledged screen*, not only after a
// whole multi-monitor pass succeeds. A later edit or Quit may precede
// another screen's retry. Never claim an independent coincident reservation.
fn reconcile(
    observed: &[(RectI, RectI)], gone: &[RectI], here: &[RectI], ours: &[RectI],
    held: &mut Vec<RectI>, guard: &mut Guard, now: u64, mut apply: impl FnMut(RectI, RectI) -> bool,
) -> Keep {
    let mut pending = Vec::new();
    for &(screen, old) in observed {
        let new = settled_keeping(old, screen, gone, here, ours);
        if new != old { pending.push((screen, old, new)); }
        else {
            // No write: retain only a previously owned, still-effective strip.
            held.retain(|r| side_of(*r, screen).is_none() || (here.contains(r) && reclaimed(old, screen, *r).is_some()));
        }
    }
    if pending.is_empty() { guard.failures = 0; return Keep::Done; }
    if !guard.pass(now) { return Keep::Deferred(guard.opens_in(now)); }
    let mut ok = true;
    for (screen, old, new) in pending {
        if !apply(old, new) { ok = false; continue; }
        // A successful SPI call on ONE axis proves no ownership of a
        // coincident external reservation on the other. Preserve a strip
        // already held, or record one whose own boundary actually changed.
        let next: Vec<_> = here.iter().copied().filter(|r| {
            let boundary_changed = match side_of(*r, screen) {
                Some(Side::Left) => old.left != new.left, Some(Side::Right) => old.right != new.right,
                Some(Side::Top) => old.top != new.top, Some(Side::Bottom) => old.bottom != new.bottom,
                None => false,
            };
            (boundary_changed || held.contains(r)) && reclaimed(new, screen, *r).is_some()
        }).collect();
        held.retain(|r| side_of(*r, screen).is_none());
        held.extend(next);
    }
    if ok {
        guard.failures = 0;
        Keep::Done
    } else {
        guard.failures = guard.failures.saturating_add(1);
        if guard.failures <= 3 { Keep::Deferred(250 * u64::from(guard.failures)) } else { Keep::Failed }
    }
}

/// Our docks at `gone` leave; Windows' taskbars at `here` are back.
pub fn give_back(gone: &[RectI], here: &[RectI]) {
    for (old, new) in changes(gone, here, &[]) { change(old, new); }
}

/// Use SPI only for a verified fallback delta. Capture windows *before* SPI:
/// Windows may itself have moved them by the time the call returns.
fn change(old: RectI, new: RectI) -> bool {
    let Some(mut before) = Screen::capture(old) else { return false; };
    if !before.matches_work(old) { return false; }
    let mut r = RECT { left: new.left, top: new.top, right: new.right, bottom: new.bottom };
    let quietly = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    match unsafe { SystemParametersInfoW(SPI_SETWORKAREA, 0, Some((&mut r as *mut RECT).cast()), quietly) } {
        Ok(()) => { before.settle(); before.matches_work(new) }
        Err(e) => { log::debug(&format!("taskbar: work area not set: {e}")); false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: RectI = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };
    const LEFT: RectI = RectI { left: 0, top: 0, right: 60, bottom: 1080 };
    const BOTTOM: RectI = RectI { left: 0, top: 1020, right: 1920, bottom: 1080 };

    #[test]
    fn receipt_grace_is_bounded_and_release_is_immediate() {
        let mut guard = Guard::default();
        assert_eq!(guard.wait_for_shell(true, true, 10), 120);
        assert_eq!(guard.wait_for_shell(false, true, 30), 100);
        assert_eq!(guard.wait_for_shell(false, true, 130), 0);
        assert_eq!(guard.wait_for_shell(true, true, 140), 120);
        assert_eq!(guard.wait_for_shell(false, false, 141), 0);
    }

    #[test]
    fn fallback_shrinks_then_moves_and_releases_without_stale_space() {
        let small = RectI { top: 1046, ..BOTTOM };
        let mut held = vec![BOTTOM];
        let mut guard = Guard::default();
        let work60 = RectI { bottom: 1020, ..SCREEN };
        let work34 = RectI { bottom: 1046, ..SCREEN };
        let left = RectI { left: LEFT.right, ..SCREEN };
        let prior = held.clone();
        assert!(matches!(reconcile(&[(SCREEN, work60)], &prior, &[small], &[small], &mut held, &mut guard, 100,
            |old, new| { assert_eq!((old, new), (work60, work34)); true }), Keep::Done));
        assert_eq!(held, vec![small]);
        let prior = held.clone();
        assert!(matches!(reconcile(&[(SCREEN, work34)], &prior, &[LEFT], &[LEFT], &mut held, &mut guard, 110,
            |old, new| { assert_eq!((old, new), (work34, left)); true }), Keep::Done));
        assert_eq!(held, vec![LEFT]);
        let prior = held.clone();
        assert!(matches!(reconcile(&[(SCREEN, left)], &prior, &[], &[], &mut held, &mut guard, 120,
            |old, new| { assert_eq!((old, new), (left, SCREEN)); true }), Keep::Done));
        assert!(held.is_empty());
    }

    #[test]
    fn appbar_receipt_without_effective_work_area_requires_fallback() {
        let mut held = Vec::new();
        let mut guard = Guard::default();
        let work = RectI { bottom: BOTTOM.top, ..SCREEN };
        assert!(matches!(reconcile(&[(SCREEN, SCREEN)], &[], &[BOTTOM], &[BOTTOM], &mut held, &mut guard, 100,
            |old, new| { assert_eq!((old, new), (SCREEN, work)); true }), Keep::Done));
        assert_eq!(held, vec![BOTTOM]);
        assert!(matches!(reconcile(&[(SCREEN, work)], &[], &[BOTTOM], &[BOTTOM], &mut held, &mut guard, 101,
            |_, _| panic!("confirmed work area must not be rewritten")), Keep::Done));
        assert_eq!(held, vec![BOTTOM]);
        let prior = held.clone();
        assert!(matches!(reconcile(&[(SCREEN, work)], &prior, &[], &[], &mut held, &mut guard, 102,
            |old, new| { assert_eq!((old, new), (work, SCREEN)); true }), Keep::Done));
        assert!(held.is_empty());
        let external = RectI { bottom: 965, ..SCREEN };
        assert!(matches!(reconcile(&[(SCREEN, external)], &[], &[BOTTOM], &[BOTTOM], &mut held, &mut guard, 103,
            |_, _| panic!("independent reservation must remain")), Keep::Done));
        assert!(held.is_empty());
    }

    #[test]
    fn space_our_app_bar_holds_is_never_freed() {
        // Windows' hidden bar held the same bottom strip our dock holds now.
        let work = RectI { bottom: 1020, ..SCREEN };
        assert_eq!(settled_keeping(work, SCREEN, &[BOTTOM], &[], &[BOTTOM]), work);
        // Another strip of Windows' is freed as ever.
        let both = RectI { left: 60, bottom: 1020, ..SCREEN };
        assert_eq!(settled_keeping(both, SCREEN, &[LEFT], &[], &[BOTTOM]), work);
    }

    #[test]
    fn a_hidden_taskbar_gives_its_strip_to_maximised_windows() {
        assert_eq!(settled(RectI { left: 60, ..SCREEN }, SCREEN, &[LEFT], &[]), SCREEN);
        assert_eq!(settled(RectI { bottom: 1020, ..SCREEN }, SCREEN, &[BOTTOM], &[]), SCREEN);
        // Already free: nothing to do.
        assert_eq!(settled(SCREEN, SCREEN, &[LEFT], &[]), SCREEN);
    }

    #[test]
    fn a_dock_that_stays_keeps_only_its_own_strip() {
        let dock = RectI { right: 45, ..LEFT };
        let held = RectI { left: 45, ..SCREEN };
        assert_eq!(settled(RectI { left: 60, ..SCREEN }, SCREEN, &[LEFT], &[dock]), held);
        assert_eq!(settled(held, SCREEN, &[LEFT, dock], &[dock]), held);
        // It starts hiding: the strip goes to the windows.
        assert_eq!(settled(held, SCREEN, &[LEFT, dock], &[]), SCREEN);
        // Ours at the bottom, Windows' on the left: only the left is freed.
        let bottom = RectI { top: 1035, ..SCREEN };
        assert_eq!(settled(RectI { left: 60, ..SCREEN }, SCREEN, &[LEFT], &[bottom]), RectI { bottom: 1035, ..SCREEN });
    }

    #[test]
    fn partial_multimonitor_fallback_keeps_only_acknowledged_geometry_on_rapid_release() {
        let b = RectI { left: 1920, right: 3840, ..SCREEN };
        let small_a = RectI { top: 1048, ..BOTTOM };
        let small_b = RectI { left: b.left, right: b.right, ..small_a };
        let large_a = RectI { top: 1008, ..small_a };
        let large_b = RectI { top: 1008, ..small_b };
        let mut held = vec![small_a, small_b];
        let mut guard = Guard::default();
        let prior = held.clone();
        let monitors = [(SCREEN, RectI { bottom: 1048, ..SCREEN }), (b, RectI { bottom: 1048, ..b })];
        let outcome = reconcile(&monitors, &prior, &[large_a, large_b], &[], &mut held, &mut guard, 100, |old, _| old.left == SCREEN.left);
        assert!(matches!(outcome, Keep::Deferred(_)));
        assert!(held.contains(&large_a) && held.contains(&small_b) && held.len() == 2);
        // A switched to 72px, B refused and still owns 32px. A change to
        // auto-hide (or the same receipts passed to Quit) releases BOTH.
        let prior = held.clone();
        let observed = [(SCREEN, RectI { bottom: 1008, ..SCREEN }), monitors[1]];
        let mut restored = Vec::new();
        assert!(matches!(reconcile(&observed, &prior, &[], &[], &mut held, &mut guard, 110,
            |_, target| { restored.push(target); true }), Keep::Done));
        assert_eq!(restored, vec![SCREEN, b]);
        assert!(held.is_empty());
        // Another app already held 32px: no write, no fallback receipt.
        assert!(matches!(reconcile(&monitors, &[], &[small_a, small_b], &[], &mut held, &mut guard, 120,
            |_, _| panic!("coincident reservations need no SPI")), Keep::Done));
        assert!(held.is_empty());
        // Successful horizontal SPI did not create the existing bottom32.
        let both = RectI { left: 60, bottom: 1048, ..SCREEN };
        let released = RectI { left: 0, ..both };
        assert!(matches!(reconcile(&[(SCREEN, both)], &[LEFT], &[small_a], &[], &mut held, &mut guard, 130,
            |from, to| { assert_eq!((from, to), (both, released)); true }), Keep::Done));
        assert!(held.is_empty(), "an unrelated axis change claimed another app's bottom edge");
    }

    #[test]
    fn another_apps_bar_keeps_its_space() {
        // Something else holds 100 px there, past Windows' own bar.
        let work = RectI { left: 160, ..SCREEN };
        assert_eq!(settled(work, SCREEN, &[LEFT], &[]), work);
        // A bar that slid off the screen (real auto-hide) holds nothing, and
        // one on another screen nothing here.
        assert_eq!(settled(SCREEN, SCREEN, &[], &[RectI { left: -58, right: 2, ..LEFT }]), SCREEN);
        assert_eq!(settled(SCREEN, SCREEN, &[], &[RectI { left: 1920, right: 1980, ..LEFT }]), SCREEN);
    }

    #[test]
    fn windows_taskbar_gets_its_strip_back_and_only_once() {
        let dock = RectI { right: 45, ..LEFT };
        let work = RectI { left: 60, ..SCREEN };
        assert_eq!(settled(SCREEN, SCREEN, &[], &[LEFT]), work);
        assert_eq!(settled(RectI { left: 45, ..SCREEN }, SCREEN, &[dock], &[LEFT]), work);
        assert_eq!(settled(work, SCREEN, &[dock], &[LEFT]), work);
    }

    #[test]
    fn maximised_and_snapped_windows_follow_the_work_area() {
        let old = RectI { left: 60, ..SCREEN };
        // Maximised: its frame hangs 9 px over each side.
        let max = RectI { left: 51, top: -9, right: 1929, bottom: 1089 };
        assert_eq!(followed(max, old, SCREEN), Some(RectI { left: -9, ..max }));
        // Snapped left grows; snapped right stays.
        let left = RectI { left: 53, top: 0, right: 990, bottom: 1087 };
        assert_eq!(followed(left, old, SCREEN), Some(RectI { left: -7, ..left }));
        assert_eq!(followed(RectI { left: 990, ..max }, old, SCREEN), None);
    }

    #[test]
    fn it_stops_arguing_with_windows_and_tries_again_later() {
        let mut g = Guard::default();
        assert_eq!((0..8).filter(|i| g.pass(20_000 + i)).count(), 6);
        assert!(g.pass(20_000 + GUARD_MS));
    }

    #[test]
    fn a_change_held_back_is_tried_again_once_the_guard_opens() {
        let mut g = Guard::default();
        (0..6).for_each(|i| assert!(g.pass(20_000 + i)));
        assert!(!g.pass(20_100));
        let wait = g.opens_in(20_100);
        assert_eq!(wait, GUARD_MS - 100);
        assert!(g.pass(20_100 + wait));
    }

    #[test]
    fn transient_failures_recover_after_guard_window_and_missing_room_is_detected() {
        let mut held = Vec::new();
        let mut guard = Guard::default();
        for n in 0..4 {
            assert!(!matches!(reconcile(&[(SCREEN, SCREEN)], &[], &[BOTTOM], &[], &mut held, &mut guard, 1_000 + n, |_, _| false), Keep::Done));
        }
        assert!(matches!(reconcile(&[(SCREEN, SCREEN)], &[], &[BOTTOM], &[], &mut held, &mut guard, 1_010, |_, _| false), Keep::Failed));
        assert!(matches!(reconcile(&[(SCREEN, SCREEN)], &[], &[BOTTOM], &[], &mut held, &mut guard, 1_000 + GUARD_MS, |_, _| false), Keep::Deferred(_)));
        assert!(needs_room(&[(SCREEN, SCREEN)], &[BOTTOM]));
        assert!(!needs_room(&[(SCREEN, RectI { bottom: 1020, ..SCREEN })], &[BOTTOM]));
    }
}
