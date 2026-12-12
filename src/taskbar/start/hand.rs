//! The casino's hand of cards at the top of the Start menu: a set of apps
//! (the recent ones, the dock's pins, or every app) held as a fan and dealt
//! from a deck in the corner. Here are the pure parts: which apps, where each
//! card stands, and how far dealing has come at a moment. `draw.rs` draws it.

use super::*;
use crate::taskbar::pins::{self, PinTarget};

/// The hand's height in the list, and a card's size (DIP).
pub(super) const HAND_H: f32 = 206.0;
pub(super) const CARD_W: f32 = 66.0;
pub(super) const CARD_H: f32 = 92.0;
/// The row of sets at the top of the hand.
pub(super) const CHIPS_H: f32 = 28.0;
/// Where a card at rest has its top, and how far below its middle the fan
/// turns about.
const FAN_TOP: f32 = 58.0;
const PIVOT: f32 = 214.0;
/// The angle between two cards, how many show fully on each side of the
/// middle, and how far a picked card stands out.
const STEP_DEG: f32 = 9.0;
const SHOWN: f32 = 3.0;
const LIFT: f32 = 14.0;
/// The deck in the corner: its cards' size and where it stands.
pub(super) const DECK_W: f32 = 46.0;
pub(super) const DECK_H: f32 = 64.0;
const DECK_TOP: f32 = CHIPS_H + 8.0;
/// Dealing: each card's flight and the gap between two; gathering the old
/// set back the same; turning the fan.
const DEAL_MS: f32 = 380.0;
const DEAL_GAP_MS: f32 = 55.0;
const BACK_MS: f32 = 240.0;
const BACK_GAP_MS: f32 = 25.0;
pub(super) const TURN_MS: f32 = 220.0;
/// Cards dealt at most in one go; further ones of a long set come in at once.
const DEALT: usize = 8;

/// Which apps the hand holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HandSet {
    #[default]
    Recent,
    Pinned,
    All,
}

impl HandSet {
    pub(super) const EVERY: [HandSet; 3] = [HandSet::Recent, HandSet::Pinned, HandSet::All];

    pub(super) fn label(self) -> &'static str {
        match self {
            HandSet::Recent => k!("Recent"),
            HandSet::Pinned => k!("Pinned"),
            HandSet::All => k!("All apps"),
        }
    }

    pub(super) fn next(self) -> HandSet {
        match self {
            HandSet::Recent => HandSet::Pinned,
            HandSet::Pinned => HandSet::All,
            HandSet::All => HandSet::Recent,
        }
    }
}

/// The dock's pins as apps: by their app id where the list knows it, else
/// by the program or shortcut they name.
pub(super) fn pinned_apps(entries: &[String], apps: &[AppItem]) -> Vec<Found> {
    entries
        .iter()
        .filter_map(|e| match pins::pin_target(e) {
            PinTarget::App(id) if !id.is_empty() => Some(apps.iter().find(|a| a.id.eq_ignore_ascii_case(&id)).map(app_found).unwrap_or_else(|| {
                let name = id.rsplit(['!', '\\']).next().unwrap_or(&id).to_string();
                Found { name, detail: "App".into(), target: Target::App(id) }
            })),
            PinTarget::Path(path) if !path.is_empty() => {
                let file = split_path(&path).0;
                let name = file.rsplit_once('.').map_or(file, |(stem, _)| stem).to_string();
                Some(Found { name, detail: "App".into(), target: Target::File(path) })
            }
            _ => None,
        })
        .collect()
}

/// The apps of `set`, and whether Recent was empty and the pins stand in.
pub(super) fn hand_apps(set: HandSet, recent: Vec<Found>, pinned: &[String], apps: &[AppItem]) -> (Vec<Found>, bool) {
    match set {
        HandSet::Recent if !recent.is_empty() => (recent, false),
        HandSet::Recent => (pinned_apps(pinned, apps), true),
        HandSet::Pinned => (pinned_apps(pinned, apps), false),
        HandSet::All => (apps.iter().map(app_found).collect(), false),
    }
}

/// Where a card is: its middle, how far it leans (degrees), how much of it
/// shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pose {
    pub cx: f32,
    pub cy: f32,
    pub angle: f32,
    pub alpha: f32,
}

/// The card the fan turns about for a hand of `n` with `focus` picked: the
/// middle of a short hand, else the picked card as far as the ends allow.
pub(super) fn fan_centre(focus: usize, n: usize) -> f32 {
    let side = SHOWN as usize;
    if n <= 2 * side + 1 { n.saturating_sub(1) as f32 / 2.0 } else { focus.clamp(side, n - 1 - side) as f32 }
}

/// Card `i` at rest in a fan about card `centre` (it may be between two),
/// in a hand `w` wide; standing out when `up`. Cards far from the middle fade.
pub(super) fn fan_pose(i: usize, centre: f32, w: f32, up: bool) -> Pose {
    let d = i as f32 - centre;
    let angle = d * STEP_DEG;
    let r = PIVOT + if up { LIFT } else { 0.0 };
    let (sin, cos) = angle.to_radians().sin_cos();
    let pivot_y = FAN_TOP + CARD_H / 2.0 + PIVOT;
    Pose { cx: w / 2.0 + r * sin, cy: pivot_y - r * cos, angle, alpha: (SHOWN + 1.0 - d.abs()).clamp(0.0, 1.0) }
}

/// The deck's top card in a hand `w` wide: cards come from there and go back.
pub(super) fn deck_pose(w: f32) -> Pose {
    Pose { cx: w - 12.0 - DECK_W / 2.0, cy: DECK_TOP + DECK_H / 2.0, angle: 4.0, alpha: 0.0 }
}

pub(super) fn deck_rect(w: f32) -> RectF {
    RectF { x: w - 12.0 - DECK_W, y: DECK_TOP, w: DECK_W, h: DECK_H }
}

fn out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// `a` moved `k` of the way to `b`.
pub(super) fn between(a: Pose, b: Pose, k: f32) -> Pose {
    let mix = |x: f32, y: f32| x + (y - x) * k;
    Pose { cx: mix(a.cx, b.cx), cy: mix(a.cy, b.cy), angle: mix(a.angle, b.angle), alpha: mix(a.alpha, b.alpha) }
}

/// How long gathering `m` cards back takes (ms).
pub(super) fn back_ms(m: usize) -> f32 {
    if m == 0 { 0.0 } else { (m.min(DEALT) - 1) as f32 * BACK_GAP_MS + BACK_MS }
}

/// How far card `j` of `m` going back has come after `ms`: the last goes first.
pub(super) fn back_progress(j: usize, m: usize, ms: f32) -> f32 {
    let order = m.min(DEALT).saturating_sub(1).saturating_sub(j.min(DEALT - 1));
    out_cubic((ms - order as f32 * BACK_GAP_MS) / BACK_MS)
}

/// How long dealing `n` cards takes (ms).
pub(super) fn deal_ms(n: usize) -> f32 {
    if n == 0 { 0.0 } else { (n.min(DEALT) - 1) as f32 * DEAL_GAP_MS + DEAL_MS }
}

/// How far card `i` has come from the deck `ms` after dealing began: one
/// after another, the first first.
pub(super) fn deal_progress(i: usize, ms: f32) -> f32 {
    out_cubic((ms - i.min(DEALT - 1) as f32 * DEAL_GAP_MS) / DEAL_MS)
}

/// The fan's middle `ms` into turning from `from` to `to`.
pub(super) fn turned(from: f32, to: f32, ms: f32) -> f32 {
    from + (to - from) * out_cubic(ms / TURN_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, id: &str) -> AppItem {
        AppItem { name: name.into(), id: id.into() }
    }

    #[test]
    fn the_pins_are_named_as_the_apps_list_names_them() {
        let apps = [app("Mail", "microsoft.windowscommunicationsapps_8wekyb3d8bbwe!microsoft.windowslive.mail")];
        let pins = [
            "shell:AppsFolder\\Microsoft.WindowsCommunicationsApps_8wekyb3d8bbwe!microsoft.windowslive.mail".to_string(),
            "shell:AppsFolder\\Some.Package_x!App".to_string(),
            "C:\\Tools\\Paint Shop.lnk".to_string(),
            String::new(),
        ];
        let names: Vec<String> = pinned_apps(&pins, &apps).into_iter().map(|f| f.name).collect();
        assert_eq!(names, ["Mail", "App", "Paint Shop"]);
    }

    #[test]
    fn an_empty_recent_hand_deals_the_pins_instead() {
        let pins = ["C:\\a.exe".to_string()];
        let (cards, fell) = hand_apps(HandSet::Recent, Vec::new(), &pins, &[]);
        assert!(fell);
        assert_eq!(cards[0].name, "a");
        let all = [app("B", "b"), app("C", "c")];
        assert_eq!(hand_apps(HandSet::All, Vec::new(), &pins, &all).0.len(), 2);
        assert!(!hand_apps(HandSet::Pinned, Vec::new(), &pins, &all).1);
    }

    #[test]
    fn a_short_hand_is_fanned_about_its_middle_and_a_long_one_about_the_pick() {
        assert_eq!(fan_centre(0, 5), 2.0);
        assert_eq!(fan_centre(6, 7), 3.0);
        assert_eq!(fan_centre(0, 40), 3.0);
        assert_eq!(fan_centre(20, 40), 20.0);
        assert_eq!(fan_centre(39, 40), 36.0);
        assert_eq!(fan_centre(0, 0), 0.0);
    }

    #[test]
    fn the_fan_is_symmetric_and_its_outer_cards_fade() {
        let (l, m, r) = (fan_pose(0, 3.0, 360.0, false), fan_pose(3, 3.0, 360.0, false), fan_pose(6, 3.0, 360.0, false));
        assert!((m.cx - 180.0).abs() < 0.01 && m.angle == 0.0 && m.alpha == 1.0);
        assert!((l.cx + r.cx - 360.0).abs() < 0.01 && (l.cy - r.cy).abs() < 0.01 && l.angle == -r.angle);
        assert!(l.cy > m.cy, "the ends hang lower");
        assert_eq!(fan_pose(8, 3.0, 360.0, false).alpha, 0.0);
        assert!(fan_pose(3, 3.0, 360.0, true).cy < m.cy, "a picked card stands out");
    }

    #[test]
    fn every_card_of_the_fan_stays_inside_the_hand_and_below_the_sets() {
        let w = 360.0;
        for i in 0..7 {
            let p = fan_pose(i, 3.0, w, i == 3);
            let half = (CARD_W.powi(2) + CARD_H.powi(2)).sqrt() / 2.0;
            assert!(p.cx - half > 0.0 && p.cx + half < w, "card {i} across");
            assert!(p.cy - half > CHIPS_H - 6.0 && p.cy + half < HAND_H, "card {i} down");
        }
    }

    #[test]
    fn cards_are_dealt_one_after_another_and_gathered_last_first() {
        assert_eq!(deal_progress(0, 0.0), 0.0);
        assert!(deal_progress(0, 100.0) > 0.0 && deal_progress(1, 50.0) == 0.0);
        assert_eq!(deal_progress(4, deal_ms(5)), 1.0);
        assert!(back_progress(4, 5, 10.0) > 0.0 && back_progress(0, 5, 10.0) == 0.0);
        assert_eq!(back_progress(0, 5, back_ms(5)), 1.0);
        assert_eq!((deal_ms(0), back_ms(0)), (0.0, 0.0));
        // A long set doesn't take longer to deal than a full hand.
        assert_eq!(deal_ms(300), deal_ms(DEALT));
    }

    #[test]
    fn the_fan_turns_to_its_new_middle() {
        assert_eq!(turned(3.0, 5.0, 0.0), 3.0);
        assert_eq!(turned(3.0, 5.0, TURN_MS), 5.0);
        let half = turned(3.0, 5.0, TURN_MS / 2.0);
        assert!(half > 4.0 && half < 5.0);
    }
}
