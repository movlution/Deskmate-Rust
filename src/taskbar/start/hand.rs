//! The casino's hand of cards at the top of the Start menu: a set of apps
//! (the recent ones, the dock's pins, or every app) laid out as a row of
//! upright cards that slides to keep the picked one in view. A new set turns
//! the cards over in a wave. Here are the pure parts: which apps, where each
//! card stands, and how far turning has come at a moment. `draw.rs` draws it.

use super::*;
use crate::taskbar::pins::{self, PinTarget};

/// The hand's height in the list, and a card's size (DIP).
pub(super) const HAND_H: f32 = 168.0;
pub(super) const CARD_W: f32 = 64.0;
pub(super) const CARD_H: f32 = 90.0;
/// The row of sets at the top of the hand.
pub(super) const TABS_H: f32 = 30.0;
/// Where the row of cards begins, and how far the picked card stands up.
const ROW_TOP: f32 = TABS_H + 8.0;
pub(super) const LIFT: f32 = 8.0;
/// One card and the gap to the next.
const STEP: f32 = 72.0;
const GAP: f32 = STEP - CARD_W;
/// The line under the row that names the picked card.
pub(super) const CAPTION_Y: f32 = ROW_TOP + LIFT + CARD_H + 10.0;
pub(super) const CAPTION_H: f32 = 18.0;
/// Turning over: each card's turn and the gap between two; sliding the row.
const FLIP_MS: f32 = 110.0;
const FLIP_GAP_MS: f32 = 28.0;
pub(super) const SLIDE_MS: f32 = 200.0;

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

pub(super) fn hand_count(set: HandSet, recent: usize, pins: &[String], apps: &[AppItem]) -> usize {
    match set {
        HandSet::Recent => recent,
        HandSet::Pinned => pinned_apps(pins, apps).len(),
        HandSet::All => apps.len(),
    }
}

/// How many whole cards fit in a hand `w` wide.
pub(super) fn seen(w: f32) -> usize {
    (((w + GAP) / STEP).floor() as usize).max(1)
}

/// The first whole card of a row of `n` that keeps `focus` near the middle
/// and never slides past either end.
pub(super) fn first_shown(focus: usize, n: usize, w: f32) -> usize {
    let seen = seen(w);
    focus.saturating_sub(seen / 2).min(n.saturating_sub(seen))
}

/// Card `i` of a row whose first whole card is `first` (it may be between
/// two while sliding), in a hand `w` wide; standing up when `up`.
pub(super) fn card_rect(i: usize, first: f32, w: f32, up: bool) -> RectF {
    let seen = seen(w) as f32;
    let x0 = (w - (seen * STEP - GAP)) / 2.0;
    let y = ROW_TOP + if up { 0.0 } else { LIFT };
    RectF { x: x0 + (i as f32 - first) * STEP, y, w: CARD_W, h: CARD_H }
}

fn in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// How long `shown` cards take to turn, one after another (ms).
pub(super) fn flip_ms(shown: usize) -> f32 {
    if shown == 0 { 0.0 } else { (shown - 1) as f32 * FLIP_GAP_MS + FLIP_MS }
}

/// How far the card at place `k` of the row (0 at the left) has turned
/// `ms` after its wave began: 0 edge on, 1 done.
pub(super) fn flip_progress(k: usize, ms: f32) -> f32 {
    in_out((ms - k as f32 * FLIP_GAP_MS) / FLIP_MS)
}

/// Turn a real face-down card through its edge, without artificial scaling
/// of its layout or hit target. The near-edge hairline remains visible.
pub(super) fn arcade_width(turn: f32) -> f32 {
    (std::f32::consts::PI * turn.clamp(0.0, 1.0)).cos().abs().max(0.035)
}

/// One spring-free reveal tick; color disappears entirely at rest.
pub(super) fn arcade_reveal(turn: f32) -> f32 {
    if (0.55..0.97).contains(&turn) {
        (std::f32::consts::PI * ((turn - 0.55)/0.42)).sin().max(0.0)
    } else { 0.0 }
}

/// The row's first card `ms` into sliding from `from` to `to`.
pub(super) fn slid(from: f32, to: f32, ms: f32) -> f32 {
    from + (to - from) * out_cubic(ms / SLIDE_MS)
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
        assert_eq!(hand_count(HandSet::Recent, 0, &pins, &[]), 0);
        assert_eq!(hand_count(HandSet::Pinned, 0, &pins, &[]), 1);
        assert_eq!(hand_count(HandSet::Recent, 2, &[], &[]), 2);
        assert_eq!(hand_count(HandSet::Pinned, 0, &[], &[]), 0);
        let all = [app("B", "b"), app("C", "c")];
        assert_eq!(hand_apps(HandSet::All, Vec::new(), &pins, &all).0.len(), 2);
        assert!(!hand_apps(HandSet::Pinned, Vec::new(), &pins, &all).1);
    }

    #[test]
    fn five_whole_cards_fit_and_the_row_keeps_the_pick_near_the_middle() {
        let w = 360.0;
        assert_eq!(seen(w), 5);
        assert_eq!(first_shown(0, 12, w), 0);
        assert_eq!(first_shown(2, 12, w), 0);
        assert_eq!(first_shown(6, 12, w), 4);
        assert_eq!(first_shown(11, 12, w), 7, "never past the end");
        assert_eq!(first_shown(3, 4, w), 0, "a short hand doesn't slide");
        assert_eq!(first_shown(0, 0, w), 0);
    }

    #[test]
    fn the_shown_cards_sit_inside_the_hand_with_room_for_the_name_below() {
        let w = 360.0;
        for i in 0..5 {
            let r = card_rect(i, 0.0, w, false);
            assert!(r.x >= 0.0 && r.x + r.w <= w, "card {i} across");
            assert!(r.y > TABS_H && r.y + r.h < CAPTION_Y, "card {i} down");
        }
        assert_eq!(card_rect(1, 0.0, w, false).x - card_rect(0, 0.0, w, false).x, STEP);
        assert!(card_rect(0, 0.0, w, true).y < card_rect(0, 0.0, w, false).y, "a picked card stands up");
        assert!(card_rect(5, 0.0, w, false).x >= w, "the sixth waits beyond the edge");
        const { assert!(CAPTION_Y + CAPTION_H <= HAND_H) };
    }

    #[test]
    fn cards_turn_one_after_another_and_quickly() {
        assert_eq!(flip_progress(0, 0.0), 0.0);
        assert!(flip_progress(0, 50.0) > 0.0 && flip_progress(2, 50.0) == 0.0);
        assert_eq!(flip_progress(4, flip_ms(5)), 1.0);
        assert_eq!(flip_ms(0), 0.0);
        assert!(flip_ms(5) <= 250.0, "a full row turns within a quarter second");
    }

    #[test]
    fn arcade_flip_exposes_both_faces_and_one_small_reveal_tick() {
        assert_eq!(arcade_width(0.0),1.0);
        assert_eq!(arcade_width(1.0),1.0);
        assert!(arcade_width(0.5) < 0.05);
        assert!((arcade_width(0.25)-arcade_width(0.75)).abs()<0.001);
        for k in 0..=100 {
            let t=k as f32/100.0;
            assert!((0.035..=1.0).contains(&arcade_width(t)));
            let tick=arcade_reveal(t);
            assert!((0.0..=1.0).contains(&tick));
            if t<=0.55 || t>=0.97 {assert_eq!(tick,0.0);}
        }
        assert!(arcade_reveal(0.76)>0.99);
    }

    #[test]
    fn the_row_slides_to_its_new_place() {
        assert_eq!(slid(0.0, 3.0, 0.0), 0.0);
        assert_eq!(slid(0.0, 3.0, SLIDE_MS), 3.0);
        let half = slid(0.0, 3.0, SLIDE_MS / 2.0);
        assert!(half > 1.5 && half < 3.0);
    }
}
