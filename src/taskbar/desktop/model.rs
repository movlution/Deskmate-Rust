//! Ranking and the same animated geometry for painting and picking.

/// Only the first catalog may deal. Navigation changes ink, never the paper.
pub(super) fn deal_on_load(loaded: bool, motion: bool, folded: bool, searching: bool) -> bool {
    !loaded && motion && !folded && !searching
}
pub(super) fn blend(elapsed_ms: f32) -> f32 {
    let t = (elapsed_ms / 150.).clamp(0., 1.);
    t * t * (3. - 2. * t)
}
pub(super) fn order(apps: &[(String, String)], pins: &[String], tab: usize, q: &str) -> Vec<usize> {
    let q = q.to_lowercase();
    let terms: &[&str] = match tab {
        1 => &["code", "visual studio", "terminal", "powershell", "notepad", "word", "excel", "calculator", "blender", "figma", "paint", "godot", "obsidian", "codex", "office"],
        2 => &[
            "spotify",
            "steam",
            "music",
            "video",
            "vlc",
            "youtube",
            "discord",
            "game",
            "media",
            "xbox",
            "netflix",
            "player",
            "photos",
            "film",
            "valorant",
            "riot client",
            "muse",
            "artcraft",
        ],
        _ => &["file explorer", "firefox", "chrome", "edge", "visual studio code", "terminal", "spotify", "notepad", "calculator", "codex", "settings"],
    };
    let mut rows = Vec::new();
    for (i, (name, id)) in apps.iter().enumerate() {
        let name = name.to_lowercase();
        if q.is_empty() && (name.starts_with("uninstall ") || name.starts_with("remove ")) {
            continue;
        }
        let score = if !q.is_empty() {
            let Some(pos) = name.find(&q) else { continue };
            pos
        } else if tab == 0
            && let Some(pos) = pins.iter().position(|pin| pin.eq_ignore_ascii_case(id))
        {
            pos
        } else if let Some(pos) = terms.iter().position(|s| name.contains(s)) {
            pins.len() + pos
        } else if tab == 0 {
            usize::MAX
        } else {
            continue;
        };
        rows.push((score, i));
    }
    rows.sort_unstable();
    rows.into_iter().map(|(_, i)| i).collect()
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Pose {
    pub x: f32,
    pub y: f32,
    pub angle: f32,
    pub w: f32,
    pub h: f32,
    pub back: bool,
}
impl Pose {
    pub fn hit(self, x: f32, y: f32) -> bool {
        if self.back {
            return false;
        }
        let (s, c) = self.angle.to_radians().sin_cos();
        let (x, y) = (x - self.x, y - self.y);
        (x * c + y * s).abs() < 83. * self.w && (y * c - x * s).abs() < 113. * self.h
    }
}
pub(super) fn pose(i: usize, count: usize, t: f32, lift: f32, tilt: f32, press: bool, hit: f32) -> Pose {
    let d = i as f32 - (count as f32 - 1.) / 2.;
    let u = ((t - i as f32 * 49.) / 505.).clamp(0., 1.);
    let rest = (1. - u).powi(3);
    let bump = (u * std::f32::consts::PI).sin();
    let pop = if press { 0.91 } else { 1. + 0.15 * (hit * 7.).sin() * (1. - hit).powi(2) };
    let h = (1. + lift * 0.075 - rest * 0.55) * pop;
    Pose {
        x: 720. + d * 184. * (1. - rest),
        y: 483. + d * d * 7. * (1. - lift) - 21. * lift + 355. * rest - 25. * bump,
        angle: d * 5. * (1. - lift) + lift * tilt - rest * 27.,
        w: h * ((u - 0.46).abs() * 3.2).clamp(0.025, 1.),
        h,
        back: u < 0.46,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pinned_first_search_and_categories() {
        let a = vec![("Terminal".into(), "A".into()), ("Spotify".into(), "B".into()), ("Other".into(), "C".into())];
        assert_eq!(order(&a, &["C".into()], 0, ""), [2, 0, 1]);
        assert_eq!(order(&a, &[], 1, ""), [0]);
        assert_eq!(order(&a, &[], 2, ""), [1]);
        assert_eq!(order(&a, &[], 2, "TER"), [0]);
        assert!(order(&a, &[], 0, "missing").is_empty());
    }
    #[test]
    fn face_and_hit_settle() {
        for i in 0..5 {
            let p = pose(i, 5, 720., 0., 0., false, 1.);
            assert!(!p.back && p.hit(p.x, p.y) && !p.hit(p.x + 95., p.y));
            let back = pose(i, 5, 0., 0., 0., false, 1.);
            assert!(back.back && !back.hit(back.x, back.y));
        }
    }
}
