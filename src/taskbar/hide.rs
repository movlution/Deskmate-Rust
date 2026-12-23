//! Tucking the dock away: into its edge while a maximised window (or one
//! snapped under it) has the screen, and altogether for a fullscreen app.
//! Pushing the pointer against the edge brings a tucked dock back; it goes
//! again once the pointer has left it.
//!
//! Window events drive it. The only timer runs while a dock is out over a
//! window, to notice the pointer leaving.

use crate::config::BarHide;
use crate::layout::RectI;
use crate::monitors::{is_desktop, presents_fullscreen};

use super::geometry::Side;

/// What has a dock's screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Cover {
    /// Nothing that minds the dock.
    #[default]
    Clear,
    /// A window wants the dock's space.
    Window,
    /// A fullscreen app or game.
    Fullscreen,
}

/// Where the dock is.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Place {
    #[default]
    Out,
    /// Inside its edge, listening for the pointer there.
    Tucked,
    /// Not on screen at all.
    Gone,
}

/// A window on the dock's screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub rect: RectI,
    pub maximised: bool,
    /// Snapped to a side or corner.
    pub snapped: bool,
    /// Has a resizable border or a title bar, even one it draws itself.
    pub framed: bool,
    pub game_popup: bool,
    pub class: String,
}

impl Seen {
    pub(super) fn presents_on(&self, screen: RectI) -> bool {
        presents_fullscreen(self.rect, screen, &self.class, self.maximised, self.framed, self.game_popup)
    }
}

/// What covers a screen showing `windows` (front one first) whose dock
/// lies on `dock`.
pub fn cover_of(windows: &[Seen], screen: RectI, dock: RectI, mode: BarHide) -> Cover {
    let fills = |w: &Seen| w.presents_on(screen);
    // What is behind the desktop can't be seen.
    let windows = windows.split(|w| is_desktop(&w.class)).next().unwrap_or_default();
    if windows.first().is_some_and(fills) {
        return Cover::Fullscreen;
    }
    let touches = |r: RectI| r.left < dock.right && r.right > dock.left && r.top < dock.bottom && r.bottom > dock.top;
    let wants_room = |w: &Seen| w.maximised || fills(w) || (w.snapped && touches(w.rect));
    match mode {
        BarHide::Always => Cover::Window,
        BarHide::Maximized if windows.iter().any(wants_room) => Cover::Window,
        BarHide::Maximized | BarHide::Off => Cover::Clear,
    }
}

/// How many looks in a row must find the pointer away before the dock goes.
const AWAY_LOOKS: u32 = 2;

/// One dock's hiding.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Hiding {
    cover: Cover,
    /// Brought out over the window by the pointer.
    called: bool,
    away: u32,
    attention: u32,
}

impl Hiding {
    pub fn place(&self) -> Place {
        match self.cover {
            Cover::Clear => Place::Out,
            Cover::Window if self.called => Place::Out,
            Cover::Window => Place::Tucked,
            Cover::Fullscreen => Place::Gone,
        }
    }

    /// Whether the dock is out over a window, and so must notice the
    /// pointer leaving.
    pub fn watching(&self) -> bool {
        self.cover == Cover::Window && self.called
    }

    /// The windows changed. A dock in use (`busy`: the pointer is on it, or
    /// a menu of it is open) isn't pulled away from under the pointer.
    pub fn set_cover(self, cover: Cover, busy: bool) -> Hiding {
        if cover == self.cover {
            return self;
        }
        Hiding { cover, called: cover == Cover::Window && busy, away: 0, attention: 0 }
    }

    /// The pointer pushed against the edge.
    pub fn call(self) -> Hiding {
        Hiding { called: self.cover == Cover::Window, away: 0, ..self }
    }

    /// Show a background app asking for attention for about five seconds. Never cover a game.
    pub fn flash(self) -> Self {
        if self.cover != Cover::Window { return self; }
        Self { called: true, away: 0, attention: 28, ..self } // 28 × 180 ms.
    }

    /// A look at the pointer while the dock is out over a window.
    pub fn look(self, busy: bool) -> Hiding {
        let away = if busy || self.attention > 0 { 0 } else { self.away.saturating_add(1) };
        Hiding { away, attention: self.attention.saturating_sub(1), called: self.called && away < AWAY_LOOKS, ..self }
    }
}

/// The area that counts as "on the dock" while it is out: the dock itself
/// plus any gap between it and the screen edge (so moving from the edge onto
/// a floating island dock never drops it).
pub fn hover_zone(dock: RectI, screen: RectI, side: Side) -> RectI {
    match side {
        Side::Left => RectI { left: screen.left.min(dock.left), ..dock },
        Side::Right => RectI { right: screen.right.max(dock.right), ..dock },
        Side::Top => RectI { top: screen.top.min(dock.top), ..dock },
        Side::Bottom => RectI { bottom: screen.bottom.max(dock.bottom), ..dock },
    }
}

/// The strip of a tucked dock's window (physical px): `t` thick, against the
/// screen's edge. At the bottom it is the whole edge, as with Windows' own
/// taskbar; at the others it is only as long as the dock, as windows have
/// their close button and tabs in the corners there.
pub fn strip_rect(dock: RectI, screen: RectI, t: i32, side: Side) -> RectI {
    match side {
        Side::Left => RectI { left: screen.left, right: screen.left + t, ..dock },
        Side::Right => RectI { left: screen.right - t, right: screen.right, ..dock },
        Side::Top => RectI { top: screen.top, bottom: screen.top + t, ..dock },
        Side::Bottom => RectI { top: screen.bottom - t, ..screen },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: RectI = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };
    const DOCK: RectI = RectI { left: 0, top: 310, right: 50, bottom: 770 };

    fn win(rect: RectI, maximised: bool, snapped: bool) -> Seen {
        Seen { rect, maximised, snapped, framed: true, game_popup: false, class: "App".into() }
    }

    fn cover(windows: &[Seen], mode: BarHide) -> Cover {
        cover_of(windows, SCREEN, DOCK, mode)
    }

    #[test]
    fn a_maximised_window_covers_the_dock_even_behind_a_small_one() {
        // Maximised windows hang a few pixels over the screen.
        let max = win(RectI { left: -8, top: -8, right: 1928, bottom: 1088 }, true, false);
        let small = win(RectI { left: 400, top: 200, right: 900, bottom: 600 }, false, false);
        assert_eq!(cover(&[small.clone()], BarHide::Maximized), Cover::Clear);
        assert_eq!(cover(&[small, max.clone()], BarHide::Maximized), Cover::Window);
        assert_eq!(cover(&[max], BarHide::Off), Cover::Clear);
    }

    #[test]
    fn a_borderless_game_maximised_to_exactly_the_screen_removes_the_dock_in_every_mode() {
        // No frame at all: it is the whole screen, as a game is.
        let game = Seen { framed: false, game_popup: true, class: "UnrealWindow".into(), ..win(SCREEN, true, false) };
        for mode in [BarHide::Off, BarHide::Maximized, BarHide::Always] {
            assert_eq!(cover(&[game.clone()], mode), Cover::Fullscreen, "{mode:?}");
        }
    }

    #[test]
    fn an_app_drawing_its_own_title_bar_maximised_over_a_tucked_dock_only_wants_room() {
        // VS Code and the like keep a resizable frame but hang nothing over
        // the edges: exactly the screen once the dock tucks. Counting that as
        // fullscreen sent the dock away and back, over and over.
        let code = win(SCREEN, true, false);
        assert_eq!(cover(&[code.clone()], BarHide::Maximized), Cover::Window);
        assert_eq!(cover(&[code], BarHide::Off), Cover::Clear);
    }

    #[test]
    fn restored_caption_and_custom_maximize_do_not_send_the_dock_away() {
        let editor = win(RectI { left: -8, top: 0, right: 1928, bottom: 1088 }, false, false);
        let ordinary = Seen { framed: false, ..win(SCREEN, true, false) };
        for w in [editor.clone(), ordinary.clone()] {
            assert_eq!(cover(&[w], BarHide::Off), Cover::Clear);
        }
        assert_eq!(cover(&[editor], BarHide::Maximized), Cover::Clear);
        assert_eq!(cover(&[ordinary], BarHide::Maximized), Cover::Window);
        let visible = RectI { left: 1, right: 1918, bottom: 1078, ..SCREEN };
        assert_eq!(cover(&[Seen { framed: false, ..win(visible, false, false) }], BarHide::Maximized), Cover::Clear);
    }

    #[test]
    fn a_window_snapped_over_the_dock_covers_it_and_one_beside_it_does_not() {
        let left = win(RectI { left: 0, top: 0, right: 960, bottom: 1080 }, false, true);
        let right = win(RectI { left: 960, top: 0, right: 1920, bottom: 1080 }, false, true);
        assert_eq!(cover(&[left], BarHide::Maximized), Cover::Window);
        assert_eq!(cover(&[right], BarHide::Maximized), Cover::Clear);
    }

    #[test]
    fn a_fullscreen_app_in_front_removes_the_dock_in_every_mode() {
        let full = Seen { framed: false, ..win(SCREEN, false, false) };
        let small = win(RectI { left: 400, top: 200, right: 900, bottom: 600 }, false, false);
        for mode in [BarHide::Off, BarHide::Maximized, BarHide::Always] {
            assert_eq!(cover(&[full.clone(), small.clone()], mode), Cover::Fullscreen);
        }
        // With another window in front of it, the person is using that one.
        assert_eq!(cover(&[small.clone(), full.clone()], BarHide::Off), Cover::Clear);
        assert_eq!(cover(&[small, full], BarHide::Maximized), Cover::Window);
    }

    #[test]
    fn always_covers_an_empty_screen() {
        assert_eq!(cover(&[], BarHide::Always), Cover::Window);
        assert_eq!(cover(&[], BarHide::Maximized), Cover::Clear);
    }

    #[test]
    fn a_covered_dock_tucks_comes_when_called_and_goes_once_left() {
        let h = Hiding::default();
        assert_eq!(h.place(), Place::Out);
        let h = h.set_cover(Cover::Window, false);
        assert_eq!((h.place(), h.watching()), (Place::Tucked, false));
        let h = h.call();
        assert_eq!((h.place(), h.watching()), (Place::Out, true));
        // One look away, back on it, then away for good.
        let h = h.look(false).look(true).look(false);
        assert_eq!(h.place(), Place::Out);
        let h = h.look(false);
        assert_eq!((h.place(), h.watching()), (Place::Tucked, false));
        // The window goes: the dock is simply out.
        let h = h.call().set_cover(Cover::Clear, false);
        assert_eq!((h.place(), h.watching()), (Place::Out, false));
    }

    #[test]
    fn a_dock_in_use_stays_until_it_is_left_and_window_events_do_not_hurry_it() {
        let h = Hiding::default().set_cover(Cover::Window, true);
        assert_eq!((h.place(), h.watching()), (Place::Out, true));
        // The same window moving again changes nothing.
        assert_eq!(h.set_cover(Cover::Window, false), h);
    }

    #[test]
    fn nothing_behind_the_lifted_desktop_hides_the_dock() {
        let desktop = Seen { class: "WorkerW".into(), ..win(SCREEN, false, false) };
        let game = Seen { framed: false, ..win(SCREEN, false, false) };
        assert_eq!(cover(&[desktop.clone(), game.clone()], BarHide::Maximized), Cover::Clear);
        assert_eq!(cover(&[game, desktop], BarHide::Maximized), Cover::Fullscreen);
    }

    #[test]
    fn attention_reveals_temporarily_without_interrupting_a_game() {
        let hidden = Hiding::default().set_cover(Cover::Window, false);
        let notified = hidden.flash();
        assert_eq!(notified.place(), Place::Out);
        let held = (0..28).fold(notified, |h, _| h.look(false));
        assert_eq!(held.place(), Place::Out);
        assert_eq!((0..AWAY_LOOKS).fold(held, |h, _| h.look(false)).place(), Place::Tucked);
        assert_eq!((0..40).fold(notified, |h, _| h.look(true)).place(), Place::Out);
        let game = notified.set_cover(Cover::Fullscreen, false).flash();
        assert_eq!(game.place(), Place::Gone);
        assert_eq!(game.set_cover(Cover::Window, false).place(), Place::Tucked);
        assert!(!Hiding::default().flash().watching());
    }

    #[test]
    fn a_fullscreen_app_cannot_be_interrupted() {
        let h = Hiding::default().set_cover(Cover::Fullscreen, true);
        assert_eq!((h.place(), h.call().place()), (Place::Gone, Place::Gone));
        // Back to a maximised window: tucked, not out.
        assert_eq!(h.set_cover(Cover::Window, false).place(), Place::Tucked);
    }

    #[test]
    fn the_strip_lies_on_the_screen_edge_beside_the_dock() {
        assert_eq!(strip_rect(DOCK, SCREEN, 2, Side::Left), RectI { right: 2, ..DOCK });
        // An island dock floats off the edge; its strip doesn't.
        let right = RectI { left: 1860, top: 310, right: 1910, bottom: 770 };
        assert_eq!(strip_rect(right, SCREEN, 2, Side::Right), RectI { left: 1918, right: 1920, ..right });
        let bottom = RectI { left: 700, top: 1030, right: 1200, bottom: 1080 };
        assert_eq!(strip_rect(bottom, SCREEN, 2, Side::Bottom), RectI { top: 1078, ..SCREEN });
        let top = RectI { left: 700, top: 0, right: 1200, bottom: 50 };
        assert_eq!(strip_rect(top, SCREEN, 2, Side::Top), RectI { bottom: 2, ..top });
    }

    #[test]
    fn hover_zone_bridges_an_island_docks_gap_to_the_edge() {
        let bottom = RectI { left: 700, top: 1020, right: 1200, bottom: 1070 };
        let zone = hover_zone(bottom, SCREEN, Side::Bottom);
        assert_eq!(zone, RectI { bottom: 1080, ..bottom });
        assert!(zone.contains(900, 1075), "crossing the gap stays in use");
        let right = RectI { left: 1860, top: 310, right: 1910, bottom: 770 };
        assert_eq!(hover_zone(right, SCREEN, Side::Right), RectI { right: 1920, ..right });
    }
}
