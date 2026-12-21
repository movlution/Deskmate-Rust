//! Short source-only Casino acknowledgement for an authorized dock open
//! that has no prepared native destination. Never invents window bounds.

use super::{H, Pose, Rect, lerp, samples, smooth};
use crate::{layout::RectI, taskbar::geometry::Side};
use super::super::glide::{bounds, inward};

pub(super) const LOCAL_MS: f32 = 244.0;
const RISE_AT: f32 = 25.0;
const RISE_END: f32 = 139.0;
const EDGE_FROM: f32 = 86.0;
const EDGE_TO: f32 = 108.0;
const SWAP_FROM: f32 = 95.0;
const SWAP_TO: f32 = 100.0;
const FACE_END: f32 = 147.0;
const FADE_FROM: f32 = 177.0;

pub(super) fn viewport(dock: RectI, screen: RectI, dpi: f32) -> RectI {
    let pad = (45.0 * dpi).max(dock.width().min(dock.height()) as f32 * 0.91).ceil() as i32;
    bounds(dock, dock, screen, pad)
}

pub(super) fn pose(cell: Rect, side: Side, t: f32) -> Pose {
    let (x, y) = cell.centre();
    let (ix, iy) = inward(side);
    let d = cell.w.min(cell.h);
    let rise = smooth(RISE_AT, RISE_END, t);
    let turn = 1.0 - 0.5 * smooth(44.0, EDGE_FROM, t) - 0.5 * smooth(EDGE_TO, FACE_END, t);
    let tip = if t > 44.0 && t < FACE_END { 9.0 * (std::f32::consts::PI * turn).sin() } else { 0.0 };
    Pose {
        centre: (x + ix * rise * d * 0.55, y + iy * rise * d * 0.55),
        scale: d * lerp(0.46, 0.83, rise) / H,
        stretch: (1.0, 1.0),
        angle: tip,
        flip: turn,
        opacity: 1.0 - smooth(FADE_FROM, LOCAL_MS, t),
    }
}

pub(super) fn front_keys() -> [(f32, f32); 4] {
    [(0.0, 0.0), (SWAP_FROM, 0.0), (SWAP_TO, 1.0), (LOCAL_MS, 1.0)]
}

pub(super) fn path(cell: Rect, side: Side) -> Vec<(f32, Pose)> {
    let mut times: Vec<_> = samples::<21>(LOCAL_MS).into_iter().chain([RISE_AT, 44.0, EDGE_FROM, SWAP_FROM, SWAP_TO, EDGE_TO, RISE_END, FACE_END, FADE_FROM]).collect();
    times.sort_unstable_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    times.into_iter().map(|t| (t, pose(cell, side, t))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn already_launched_apps_get_a_visible_source_only_turn_without_a_window() {
        let cell = Rect { x: -870.0, y: 510.0, w: 44.0, h: 42.0 };
        for side in [Side::Bottom, Side::Top, Side::Left, Side::Right] {
            let path = path(cell, side);
            let (cx, cy) = cell.centre();
            let (ix, iy) = inward(side);
            let first = path[0].1;
            let face = pose(cell, side, FACE_END);
            assert_eq!(path[0].0, 0.0);
            assert_eq!(first.centre, (cx, cy));
            assert_eq!(first.opacity, 1.0);
            assert_eq!(first.flip, 1.0);
            assert_eq!(face.opacity, 1.0);
            assert_eq!(face.flip, 0.0);
            assert!(face.scale > first.scale);
            assert_eq!(path.last().unwrap().0, LOCAL_MS);
            assert_eq!(path.last().unwrap().1.opacity, 0.0);
            for (_, p) in &path {
                let x = p.centre.0 - cx;
                let y = p.centre.1 - cy;
                assert!((x * iy - y * ix).abs() <= 0.001);
                assert!((-0.001..=0.56 * cell.w.min(cell.h)).contains(&(x * ix + y * iy)));
            }
            for (t, _) in &front_keys()[1..3] {
                assert_eq!(pose(cell, side, *t).flip, 0.5);
            }
        }
    }

    #[test]
    fn local_cue_never_expands_its_viewport_to_a_window_or_another_monitor() {
        let screen = RectI { left: -1920, top: 0, right: 0, bottom: 1080 };
        let corner = RectI { left: -49, top: 1034, right: -2, bottom: 1078 };
        let clip = viewport(corner, screen, 1.5);
        assert_eq!(clip.right, screen.right);
        assert_eq!(clip.bottom, screen.bottom);
        assert!(clip.width() < 180 && clip.height() < 180);
    }
}
