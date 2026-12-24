//! Little motions of the dock's icons: a click bounces one, an app asking
//! for attention wiggles, a new badge drops onto it like a coin, and a
//! freshly pinned app pops in with a gleam. The casino's icons turn like
//! cards instead, catch a glint of gold, and are dealt in and taken out.
//! Each is a short run of redraws, none with Windows' animation effects off.

use std::f32::consts::TAU;

/// Only an impact that has not yet occurred is canceled with its flight.
pub(super) fn is_obsolete_gulp(who: Option<&str>, kind: Kind, scheduled: u64, dock_app: &str, now: u64) -> bool {
    who == Some(dock_app) && kind == Kind::Gulp && scheduled > now
}

impl super::Host {
    /// Rolls back both queued and running interactions when Windows disables
    /// motion. Keep a visible flyout or tooltip usable, but finish its pop.
    pub(super) fn cancel_dock_motion_for_accessibility(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::KillTimer;

        for bar in &mut self.bars {
            bar.stop_motions();
            bar.lens = super::lens::Lens::default(); bar.lens_tick=None;
            unsafe {
                let _ = KillTimer(Some(bar.hwnd), super::TIMER_MOTION);
                let _ = KillTimer(Some(bar.hwnd), super::TIMER_LENS);
            }
        }
        self.drop_faded();
        self.tip.snap();
        if let Some(p)=&mut self.peek {p.snap_motion();}
        if let Some(f) = &mut self.flyout {
            f.flyout.snap_shown();
            if let Some(start) = &mut f.start {
                start.snap_motion();
                self.draw_start();
            }
        }
    }
}

/// One frame (ms).
pub const FRAME_MS: u32 = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Clicked: gives, grows past its size, settles.
    Bounce,
    /// Asking for attention: a few turns either way, dying down.
    Wiggle,
    /// A new or higher badge: it falls onto the icon and hops once.
    Badge,
    /// Just pinned: pops up from small, with a gleam over it.
    Pin,
    /// Its window was drawn back into it: it swells, gives, and lights up.
    Gulp,
    /// Clicked, in the casino: turns over like a card and back.
    Flip,
    /// Asking for attention, in the casino: a glint of gold runs over it twice.
    Glint,
    /// Just pinned, in the casino: dealt in face down from above, turned up.
    Deal,
    /// Just unpinned, in the casino: turned face down and taken away.
    Leave,
}

impl Kind {
    fn length_ms(self) -> u64 {
        match self {
            Kind::Bounce => 380,
            Kind::Wiggle => 640,
            Kind::Badge => 520,
            Kind::Pin => 460,
            Kind::Gulp => 440,
            Kind::Flip => 460,
            Kind::Glint => 1300,
            Kind::Deal => 720,
            Kind::Leave => 640,
        }
    }
}

/// How an icon is drawn at one moment of its motions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub scale: f32,
    /// Local additive landing impulse; separate from hover/flip magnification.
    pub ripple: f32,
    /// Turned this many degrees about its middle.
    pub turn: f32,
    /// The badge this far above its place (DIP), and its size.
    pub badge_lift: f32,
    pub badge_scale: f32,
    /// A white gleam over the icon's square (0..1).
    pub gleam: f32,
    /// Turned about its upright middle line (degrees): from 90 to 270 its
    /// back shows, a card's.
    pub flip: f32,
    /// Where a glint running over it is (0..1), if one is.
    pub sweep: Option<f32>,
    /// How far a falling badge has spun (0..1).
    pub badge_spin: f32,
    /// This far into the screen and along the dock from its place (DIP).
    pub lift: f32,
    pub shift: f32,
    /// How much of it shows (0..1).
    pub fade: f32,
}

impl Pose {
    pub const REST: Pose = Pose { scale: 1.0, ripple: 0.0, turn: 0.0, badge_lift: 0.0, badge_scale: 1.0, gleam: 0.0, flip: 0.0, sweep: None, badge_spin: 1.0, lift: 0.0, shift: 0.0, fade: 1.0 };

    /// Whether its back shows.
    pub fn face_down(&self) -> bool {
        self.flip.to_radians().cos() < 0.0
    }

    /// How wide it is drawn, turned (`flip`): never quite nothing.
    pub fn width(&self) -> f32 {
        self.flip.to_radians().cos().abs().max(0.02)
    }

    /// Two motions at once.
    pub fn with(self, o: Pose) -> Pose {
        Pose {
            scale: self.scale * o.scale,
            ripple: self.ripple + o.ripple,
            turn: self.turn + o.turn,
            badge_lift: self.badge_lift + o.badge_lift,
            badge_scale: self.badge_scale * o.badge_scale,
            gleam: self.gleam.max(o.gleam),
            flip: self.flip + o.flip,
            sweep: self.sweep.or(o.sweep),
            badge_spin: self.badge_spin.min(o.badge_spin),
            lift: self.lift + o.lift,
            shift: self.shift + o.shift,
            fade: self.fade * o.fade,
        }
    }
}

/// Starts and ends gently.
fn smooth(u: f32) -> f32 {
    let u = u.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

/// A value along `keys` (part of the motion, value) at `t`.
fn along(keys: &[(f32, f32)], t: f32) -> f32 {
    let i = keys.windows(2).position(|k| t < k[1].0).unwrap_or(keys.len() - 2);
    let ((t0, a), (t1, b)) = (keys[i], keys[i + 1]);
    a + (b - a) * smooth((t - t0) / (t1 - t0))
}

/// The pose `elapsed` ms into `kind`; `None` once it is over.
pub fn pose(kind: Kind, elapsed: u64) -> Option<Pose> {
    let length = kind.length_ms();
    if elapsed >= length {
        return None;
    }
    let t = elapsed as f32 / length as f32;
    let rest = Pose::REST;
    Some(match kind {
        Kind::Bounce => Pose { scale: along(&[(0.0, 1.0), (0.18, 0.86), (0.5, 1.14), (0.78, 0.97), (1.0, 1.0)], t), ..rest },
        Kind::Wiggle => Pose { turn: 13.0 * (1.0 - t) * (t * 3.0 * TAU).sin(), scale: 1.0 + 0.06 * (1.0 - t), ..rest },
        Kind::Badge => Pose {
            // Falls from above, lands at 45%, hops once and lands again.
            badge_lift: along(&[(0.0, 16.0), (0.45, 0.0), (0.66, 4.0), (0.86, 0.0), (1.0, 0.0)], t),
            badge_scale: along(&[(0.0, 1.35), (0.45, 1.0), (0.55, 0.85), (0.7, 1.05), (1.0, 1.0)], t),
            // A coin spins as it falls (used by the casino).
            badge_spin: along(&[(0.0, 0.0), (0.45, 1.0), (1.0, 1.0)], t),
            // The icon gives a little where the badge lands.
            scale: along(&[(0.0, 1.0), (0.42, 1.0), (0.52, 0.93), (0.7, 1.0), (1.0, 1.0)], t),
            ..rest
        },
        Kind::Pin => Pose { scale: along(&[(0.0, 0.6), (0.45, 1.18), (0.75, 0.97), (1.0, 1.0)], t), gleam: along(&[(0.0, 0.0), (0.3, 1.0), (1.0, 0.0)], t), ..rest },
        Kind::Gulp => Pose { scale: along(&[(0.0, 1.0), (0.14, 1.2), (0.36, 0.86), (0.62, 1.06), (1.0, 1.0)], t), gleam: along(&[(0.0, 0.0), (0.12, 0.7), (1.0, 0.0)], t), ..rest },
        Kind::Flip => Pose {
            // Press → readable back → face reveal → small overshoot. Keep
            // the icon's normal position, native window action and duration.
            flip: along(&[(0.0, 0.0), (0.13, 0.0), (0.38, 180.0), (0.51, 180.0), (0.79, 360.0), (1.0, 360.0)], t),
            scale: along(&[(0.0, 1.0), (0.13, 0.86), (0.38, 1.02), (0.62, 0.98), (0.8, 1.11), (0.91, 0.98), (1.0, 1.0)], t),
            turn: along(&[(0.0, 0.0), (0.38, -3.0), (0.62, 2.0), (0.8, -1.8), (1.0, 0.0)], t),
            ..rest
        },
        Kind::Glint => {
            let pass = |a: f32, b: f32| ((a..b).contains(&t)).then(|| (t - a) / (b - a));
            Pose { sweep: pass(0.05, 0.5).or_else(|| pass(0.55, 1.0)), ..rest }
        }
        Kind::Deal => Pose {
            // Dealt face down into the slot, then flipped face up. A
            // deliberate lean rather than the old disorienting 200° spin.
            lift: along(&[(0.0, 46.0), (0.6, 0.0), (1.0, 0.0)], t),
            shift: along(&[(0.0, 30.0), (0.6, 0.0), (1.0, 0.0)], t),
            turn: along(&[(0.0, -24.0), (0.42, -8.0), (0.6, 0.0), (0.82, 3.0), (1.0, 0.0)], t),
            flip: along(&[(0.0, 180.0), (0.62, 180.0), (0.95, 360.0), (1.0, 360.0)], t),
            scale: along(&[(0.0, 1.16), (0.48, 1.0), (0.6, 0.94), (0.84, 1.10), (1.0, 1.0)], t),
            ..rest
        },
        Kind::Leave => Pose {
            flip: along(&[(0.0, 0.0), (0.35, 180.0), (1.0, 180.0)], t),
            lift: along(&[(0.0, 0.0), (0.35, 0.0), (1.0, 56.0)], t),
            turn: along(&[(0.0, 0.0), (0.35, 0.0), (1.0, 28.0)], t),
            fade: along(&[(0.0, 1.0), (0.55, 1.0), (1.0, 0.0)], t),
            ..rest
        },
    })
}

/// A one-shot visual owns its pace at dispatch. Future receipt times remain
/// in real milliseconds; no animation is sampled before its intended start.
#[derive(Clone, Copy, Debug)]
pub(super) struct Timing { pub at:u64, pace:f32 }
impl Timing {
    pub fn new(at:u64,pace:f32)->Self {Self{at,pace:if pace.is_finite(){pace.max(0.1)}else{1.0}}}
    pub fn pose(self,kind:Kind,now:u64)->Option<Pose>{
        let elapsed=now.checked_sub(self.at)?;
        pose(kind,(elapsed as f64 / f64::from(self.pace)).floor() as u64)
    }
    pub fn active(self,kind:Kind,now:u64)->bool{
        now<self.at||self.pose(kind,now).is_some()
    }
}
/// What the dock shows of one app, to tell what changed between two scenes.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub key: String,
    pub badge: u32,
    pub flashing: bool,
}

/// The motions a change from `before` to `after` calls for.
pub fn news(before: &[Seen], after: &[Seen]) -> Vec<(String, Kind)> {
    let mut out = Vec::new();
    for a in after {
        let Some(b) = before.iter().find(|b| b.key == a.key) else { continue };
        if a.badge > b.badge {
            out.push((a.key.clone(), Kind::Badge));
        }
        if a.flashing && !b.flashing {
            out.push((a.key.clone(), Kind::Wiggle));
        }
    }
    out
}

/// The number on a badge: 0 for none, `u32::MAX` for one that isn't a count.
pub fn badge_count(label: Option<&str>) -> u32 {
    label.map_or(0, |l| l.trim_end_matches('+').parse().unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_shots_capture_pace_and_future_receipts_are_inert() {
        for pace in [0.6,1.0,1.5] {
            let timing=Timing::new(1000,pace);
            assert!(timing.active(Kind::Gulp,999));
            assert!(timing.pose(Kind::Gulp,999).is_none());
            assert_eq!(timing.pose(Kind::Gulp,1000),Some(Pose::REST));
            let end=(440.0*pace).ceil() as u64;
            assert!(timing.active(Kind::Gulp,1000+end-1));
            assert!(!timing.active(Kind::Gulp,1000+end+1));
            let ghost=Timing::new(1000,pace);
            assert!(ghost.pose(Kind::Leave,1000).is_some());
            assert!(!ghost.active(Kind::Leave,1000+(640.0*pace).ceil() as u64+1));
        }
    }

    #[test]
    fn replaced_glide_cancels_only_its_future_icon_impact() {
        assert!(is_obsolete_gulp(Some("first"), Kind::Gulp, 320, "first", 120));
        assert!(!is_obsolete_gulp(Some("first"), Kind::Gulp, 320, "first", 321));
        assert!(!is_obsolete_gulp(Some("second"), Kind::Gulp, 320, "first", 120));
        assert!(!is_obsolete_gulp(Some("first"), Kind::Bounce, 320, "first", 120));
    }

    fn extremes(kind: Kind, f: impl Fn(Pose) -> f32) -> (f32, f32) {
        let all: Vec<f32> = (0..kind.length_ms()).filter_map(|ms| pose(kind, ms)).map(f).collect();
        (all.iter().copied().fold(f32::MAX, f32::min), all.iter().copied().fold(f32::MIN, f32::max))
    }

    #[test]
    fn a_clicked_icon_gives_grows_past_its_size_and_settles() {
        assert_eq!(pose(Kind::Bounce, 0), Some(Pose::REST));
        let (low, high) = extremes(Kind::Bounce, |p| p.scale);
        assert!((0.85..0.9).contains(&low) && (1.1..1.15).contains(&high), "{low} {high}");
        assert_eq!(pose(Kind::Bounce, 380), None);
    }

    #[test]
    fn every_motion_ends_where_the_icon_rests() {
        for kind in [Kind::Bounce, Kind::Wiggle, Kind::Badge, Kind::Pin, Kind::Gulp, Kind::Flip, Kind::Glint, Kind::Deal] {
            let last = pose(kind, kind.length_ms() - 1).unwrap();
            let rest = (last.scale - 1.0).abs() < 0.02 && last.turn.abs() < 0.5 && last.badge_lift.abs() < 0.2 && last.gleam < 0.05;
            let upright = !last.face_down() && last.width() > 0.99 && last.lift.abs() < 0.2 && last.shift.abs() < 0.2;
            assert!(rest && upright && last.fade == 1.0 && (last.badge_spin - 1.0).abs() < 1e-3, "{kind:?}: {last:?}");
            assert_eq!(pose(kind, kind.length_ms()), None);
        }
    }

    #[test]
    fn an_icon_swallowing_its_window_swells_gives_and_lights_up() {
        assert_eq!(pose(Kind::Gulp, 0), Some(Pose::REST));
        let (low, high) = extremes(Kind::Gulp, |p| p.scale);
        assert!(low < 0.9 && high > 1.15, "{low} {high}");
        assert!(extremes(Kind::Gulp, |p| p.gleam).1 > 0.6);
    }

    #[test]
    fn a_wiggle_turns_both_ways_and_a_badge_falls_from_above() {
        let (left, right) = extremes(Kind::Wiggle, |p| p.turn);
        assert!(left < -8.0 && right > 8.0, "{left} {right}");
        assert_eq!(pose(Kind::Badge, 0).unwrap().badge_lift, 16.0);
        let (_, gleam) = extremes(Kind::Pin, |p| p.gleam);
        assert!(gleam > 0.95);
    }

    #[test]
    fn a_clicked_card_turns_face_down_and_up_again() {
        let faces: Vec<bool> = (0..460).step_by(10).map(|ms| pose(Kind::Flip, ms).unwrap().face_down()).collect();
        let downs = faces.windows(2).filter(|w| !w[0] && w[1]).count();
        assert_eq!(downs, 1, "turns down once");
        assert!(!faces[0] && !faces[faces.len() - 1]);
    }

    #[test]
    fn a_glint_runs_over_twice_and_a_dealt_card_lands_face_up() {
        let starts = (0..1300).filter_map(|ms| pose(Kind::Glint, ms)).map(|p| p.sweep).collect::<Vec<_>>();
        let passes = starts.windows(2).filter(|w| w[0].is_none() && w[1].is_some()).count() + usize::from(starts[0].is_some());
        assert_eq!(passes, 2);
        let first = pose(Kind::Deal, 0).unwrap();
        assert!(first.face_down() && first.lift > 40.0 && first.shift > 20.0);
        let gone = pose(Kind::Leave, 639).unwrap();
        assert!(gone.face_down() && gone.lift > 50.0 && gone.fade < 0.05);
    }

    #[test]
    fn a_new_badge_or_a_new_call_for_attention_moves_its_icon() {
        let seen = |key: &str, badge, flashing| Seen { key: key.into(), badge, flashing };
        let before = [seen("mail", 2, false), seen("chat", 0, false), seen("term", 0, true)];
        let after = [seen("chat", 1, true), seen("mail", 2, false), seen("term", 0, true), seen("new", 5, true)];
        assert_eq!(news(&before, &after), [("chat".into(), Kind::Badge), ("chat".into(), Kind::Wiggle)]);
        // Fewer unread, or one just read: nothing.
        assert!(news(&after, &before).is_empty());
        assert_eq!((badge_count(None), badge_count(Some("3")), badge_count(Some("99+"))), (0, 3, 99));
    }
}
