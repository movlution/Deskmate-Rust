//! Whether the island should be hidden, slim or normal, and hover dwell.
//! Pure logic; the Win32 side lives in `app.rs`.

use crate::config::{Dodge, Idle, IslandCfg};
use crate::layout::{RectI, SizeClass};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Presence {
    /// Not shown at all (fullscreen app, with `hide_in_fullscreen`).
    Hidden,
    /// A thin line at the top edge (a maximized window is under the island).
    Slim,
    Normal,
}

/// Decides how the island shows given what is on its monitor.
pub fn presence(fullscreen: bool, maximized: bool, cfg: &IslandCfg) -> Presence {
    if fullscreen && cfg.hide_in_fullscreen {
        return Presence::Hidden;
    }
    if (fullscreen || maximized) && cfg.dodge == Dodge::Slim {
        return Presence::Slim;
    }
    Presence::Normal
}

/// The size the island takes while closed; `live` is whether something
/// (music) is going on, and `music_line` keeps the thin line through it.
pub fn rest_size(presence: Presence, live: bool, idle: Idle, music_line: bool) -> SizeClass {
    match (presence, live, idle) {
        (Presence::Slim, _, _) | (_, false, Idle::Line) => SizeClass::Slim,
        (_, true, _) if music_line => SizeClass::Slim,
        (_, false, Idle::Clock) => SizeClass::Idle,
        _ => SizeClass::Collapsed,
    }
}

/// Tracks how long the pointer has rested on the closed island.
#[derive(Default)]
pub struct HoverDwell {
    since: Option<u64>,
    fired: bool,
    /// Set after the island closes: the pointer must leave before it can
    /// open again (otherwise a pointer resting on the closed island would
    /// reopen it straight away, over and over).
    blocked: bool,
}

impl HoverDwell {
    /// Feed the pointer state at `now_ms`; returns true once per stay, when
    /// the pointer has been inside for at least `delay_ms`.
    pub fn update(&mut self, inside: bool, now_ms: u64, delay_ms: u32) -> bool {
        if !inside {
            *self = Self::default();
            return false;
        }
        if self.blocked {
            return false;
        }
        let since = *self.since.get_or_insert(now_ms);
        if !self.fired && now_ms - since >= delay_ms as u64 {
            self.fired = true;
            return true;
        }
        false
    }

    pub fn closed_at(&mut self, pointer_in_rest_target: bool) {
        *self = Self::default();
        self.blocked = pointer_in_rest_target;
    }

    pub fn block_until_leave(&mut self) {
        self.blocked = true;
    }

    /// Milliseconds remaining until dwell fires while the pointer is waiting inside.
    pub fn remaining_ms(&self, now_ms: u64, delay_ms: u32) -> Option<u32> {
        let since = self.since?;
        if self.blocked || self.fired {
            return None;
        }
        Some((delay_ms as u64).saturating_sub(now_ms.saturating_sub(since)) as u32)
    }
}

/// The area that counts as "on the island" while it is open: its window
/// plus the strip above it up to the monitor's top edge (where the slim line
/// and the screen edge are), so resting there doesn't close it.
pub fn hover_zone(window: RectI, monitor_top: i32) -> RectI {
    RectI { top: monitor_top.min(window.top), ..window }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(hide: bool, dodge: Dodge) -> IslandCfg {
        IslandCfg { hide_in_fullscreen: hide, dodge, ..IslandCfg::default() }
    }

    #[test]
    fn fullscreen_hides_when_enabled() {
        assert_eq!(presence(true, false, &cfg(true, Dodge::Slim)), Presence::Hidden);
    }

    #[test]
    fn returning_after_auto_close_needs_only_one_entry_but_dismiss_inside_must_leave() {
        let mut d = HoverDwell::default();
        assert!(d.update(true, 0, 0));
        d.closed_at(false);
        assert!(!d.update(true, 10, 100));
        assert!(d.update(true, 110, 100));
        d.closed_at(true);
        assert!(!d.update(true, 500, 100));
        assert!(!d.update(false, 510, 100));
        assert!(!d.update(true, 520, 100));
        assert!(d.update(true, 620, 100));
    }
    #[test]
    fn fullscreen_without_hide_falls_back_to_dodge() {
        assert_eq!(presence(true, false, &cfg(false, Dodge::Slim)), Presence::Slim);
        assert_eq!(presence(true, false, &cfg(false, Dodge::Off)), Presence::Normal);
    }

    #[test]
    fn with_nothing_going_on_the_empty_pill_goes() {
        assert_eq!(rest_size(Presence::Normal, false, Idle::Clock, false), SizeClass::Idle);
        assert_eq!(rest_size(Presence::Normal, false, Idle::Line, false), SizeClass::Slim);
        assert_eq!(rest_size(Presence::Normal, false, Idle::Pill, false), SizeClass::Collapsed);
        assert_eq!(rest_size(Presence::Normal, true, Idle::Line, false), SizeClass::Collapsed);
        assert_eq!(rest_size(Presence::Slim, true, Idle::Clock, false), SizeClass::Slim);
    }

    #[test]
    fn music_can_keep_the_thin_line() {
        assert_eq!(rest_size(Presence::Normal, true, Idle::Line, true), SizeClass::Slim);
        assert_eq!(rest_size(Presence::Normal, true, Idle::Clock, true), SizeClass::Slim);
        // Without music the idle choice still decides.
        assert_eq!(rest_size(Presence::Normal, false, Idle::Clock, true), SizeClass::Idle);
        assert_eq!(rest_size(Presence::Normal, true, Idle::Line, false), SizeClass::Collapsed);
    }

    #[test]
    fn maximized_goes_slim_unless_dodge_off() {
        assert_eq!(presence(false, true, &cfg(true, Dodge::Slim)), Presence::Slim);
        assert_eq!(presence(false, true, &cfg(true, Dodge::Off)), Presence::Normal);
        assert_eq!(presence(false, false, &cfg(true, Dodge::Slim)), Presence::Normal);
    }

    #[test]
    fn dwell_fires_once_after_delay_and_resets_on_leave() {
        let mut d = HoverDwell::default();
        assert!(!d.update(true, 1000, 250));
        assert!(!d.update(true, 1200, 250));
        assert!(d.update(true, 1250, 250));
        assert!(!d.update(true, 1400, 250), "fires once per stay");
        assert!(!d.update(false, 1500, 250));
        assert!(!d.update(true, 1600, 250));
        assert!(d.update(true, 1850, 250));
    }

    #[test]
    fn blocked_dwell_needs_a_leave_before_firing_again() {
        let mut d = HoverDwell::default();
        d.block_until_leave();
        assert!(!d.update(true, 0, 0));
        assert!(!d.update(true, 1000, 250), "still blocked while the pointer never left");
        assert!(!d.update(false, 1100, 250));
        assert!(!d.update(true, 1200, 250));
        assert!(d.update(true, 1450, 250));
    }

    #[test]
    fn hover_zone_reaches_the_monitor_top() {
        let w = RectI { left: 600, top: 10, right: 1300, bottom: 335 };
        let z = hover_zone(w, 0);
        assert_eq!(z, RectI { left: 600, top: 0, right: 1300, bottom: 335 });
        assert!(z.contains(900, 3), "pointer on the slim line counts as inside the open island");
    }

    #[test]
    fn zero_delay_fires_immediately() {
        let mut d = HoverDwell::default();
        assert!(d.update(true, 5, 0));
    }

    #[test]
    fn remaining_ms_tracks_exact_wait_while_dwelling_and_clears_otherwise() {
        let mut d = HoverDwell::default();
        assert_eq!(d.remaining_ms(1000, 250), None);
        assert!(!d.update(true, 1000, 250));
        assert_eq!(d.remaining_ms(1000, 250), Some(250));
        assert_eq!(d.remaining_ms(1180, 250), Some(70));
        assert!(d.update(true, 1250, 250));
        assert_eq!(d.remaining_ms(1300, 250), None);
        d.block_until_leave();
        assert!(!d.update(true, 1400, 250));
        assert_eq!(d.remaining_ms(1400, 250), None);
    }
}
