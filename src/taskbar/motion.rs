//! Little motions of the dock's icons: a click bounces one, an app asking
//! for attention wiggles, a new badge drops onto it like a coin, and a
//! freshly pinned app pops in with a gleam. Each is a short run of redraws,
//! none with Windows' animation effects off.

use std::f32::consts::TAU;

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
}

impl Kind {
    fn length_ms(self) -> u64 {
        match self {
            Kind::Bounce => 380,
            Kind::Wiggle => 640,
            Kind::Badge => 520,
            Kind::Pin => 460,
            Kind::Gulp => 440,
        }
    }
}

/// How an icon is drawn at one moment of its motions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub scale: f32,
    /// Turned this many degrees about its middle.
    pub turn: f32,
    /// The badge this far above its place (DIP), and its size.
    pub badge_lift: f32,
    pub badge_scale: f32,
    /// A white gleam over the icon's square (0..1).
    pub gleam: f32,
}

impl Pose {
    pub const REST: Pose = Pose { scale: 1.0, turn: 0.0, badge_lift: 0.0, badge_scale: 1.0, gleam: 0.0 };

    /// Two motions at once.
    pub fn with(self, o: Pose) -> Pose {
        Pose {
            scale: self.scale * o.scale,
            turn: self.turn + o.turn,
            badge_lift: self.badge_lift + o.badge_lift,
            badge_scale: self.badge_scale * o.badge_scale,
            gleam: self.gleam.max(o.gleam),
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
            // The icon gives a little where the badge lands.
            scale: along(&[(0.0, 1.0), (0.42, 1.0), (0.52, 0.93), (0.7, 1.0), (1.0, 1.0)], t),
            ..rest
        },
        Kind::Pin => Pose { scale: along(&[(0.0, 0.6), (0.45, 1.18), (0.75, 0.97), (1.0, 1.0)], t), gleam: along(&[(0.0, 0.0), (0.3, 1.0), (1.0, 0.0)], t), ..rest },
        Kind::Gulp => Pose { scale: along(&[(0.0, 1.0), (0.14, 1.2), (0.36, 0.86), (0.62, 1.06), (1.0, 1.0)], t), gleam: along(&[(0.0, 0.0), (0.12, 0.7), (1.0, 0.0)], t), ..rest },
    })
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
        for kind in [Kind::Bounce, Kind::Wiggle, Kind::Badge, Kind::Pin, Kind::Gulp] {
            let last = pose(kind, kind.length_ms() - 1).unwrap();
            assert!((last.scale - 1.0).abs() < 0.02 && last.turn.abs() < 0.5 && last.badge_lift.abs() < 0.2 && last.gleam < 0.05, "{kind:?}: {last:?}");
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
