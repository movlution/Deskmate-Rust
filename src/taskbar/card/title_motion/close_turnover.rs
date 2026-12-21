//! Local confirmed-close Turnover. This is just a surrogate shell and
//! card over the original frame; no user window texture or dock anchor.

use windows::Foundation::Numerics::Vector2;
use windows::UI::Composition::{CompositionRoundedRectangleGeometry, Compositor, ContainerVisual, ShapeVisual};
use windows::core::Result;

use super::{GOLD, H, Keys, Pose, Rect, W, around, card_scale, color, lerp, samples, smooth, v2};
use crate::config::Rgba;

pub(super) const CLOSE_MS: f32 = 520.0;
const FOLD_MS: f32 = 147.0;
const TURN_AT: f32 = 145.0;
const TURN_END: f32 = 276.0;
pub(super) const EDGE_MS: f32 = (TURN_AT + TURN_END) * 0.5;
const FACE_SWAP_MS: f32 = 0.8;
const LOWER_AT: f32 = 288.0;
const FADE_AT: f32 = 335.0;
const SHELL_INK: Rgba = Rgba(40, 51, 71, 255);
const HEADER_INK: Rgba = Rgba(69, 85, 106, 255);

pub(super) fn pose(frame: Rect, dpi: f32, t: f32) -> Pose {
    let (x, y) = frame.centre();
    let drop = smooth(LOWER_AT, CLOSE_MS, t);
    let lower = (23.0 * dpi).min(frame.w.min(frame.h) * 0.105);
    let flip = smooth(TURN_AT, TURN_END, t);
    let lean = if t > TURN_AT && t < TURN_END { (std::f32::consts::PI * flip).sin() * 13.0 } else { 0.0 };
    Pose {
        centre: (x, y + lower * drop),
        scale: card_scale(frame, dpi),
        stretch: (lerp(1.0, 51.0 / 58.0, drop), lerp(1.0, 67.0 / 79.0, drop)),
        angle: lean - 2.0 * drop,
        flip,
        opacity: smooth(43.0, 133.0, t) * (1.0 - smooth(FADE_AT, CLOSE_MS, t)),
    }
}

pub(super) fn front_keys() -> [(f32, f32); 4] {
    [(0.0, 1.0), (EDGE_MS, 1.0), (EDGE_MS + FACE_SWAP_MS, 0.0), (CLOSE_MS, 0.0)]
}

pub(super) fn path(frame: Rect, dpi: f32) -> Vec<(f32, Pose)> {
    let mut times: Vec<_> =
        samples::<40>(CLOSE_MS).into_iter().chain([43.0, 133.0, TURN_AT, EDGE_MS - 3.0, EDGE_MS, EDGE_MS + FACE_SWAP_MS, EDGE_MS + 3.0, TURN_END, LOWER_AT, FADE_AT]).collect();
    times.sort_unstable_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 0.05);
    times.into_iter().map(|t| (t, pose(frame, dpi, t))).collect()
}

#[derive(Clone, Copy)]
struct Fold {
    frame: Rect,
    header: Rect,
    round: f32,
    shell: f32,
    title_strip: f32,
}

fn fold(frame: Rect, dpi: f32, t: f32) -> Fold {
    let scale = card_scale(frame, dpi);
    let u = smooth(0.0, FOLD_MS, t);
    let r = Rect::mix(frame, around(frame.centre(), W * scale, H * scale), u);
    let short = r.w.min(r.h);
    let inset = (2.0 * dpi).min(short * 0.10);
    let alpha = 1.0 - smooth(49.0, 164.0, t);
    let header = Rect { x: r.x + inset, y: r.y + inset, w: r.w - inset * 2.0, h: (23.0 * dpi).min(r.h * 0.18) };
    let round = (8.0 * dpi).min(short * 0.21);
    let title_strip = alpha * (1.0 - smooth(48.0, 124.0, t)) * smooth(42.0 * dpi, 74.0 * dpi, r.w);
    Fold { frame: r, header, round, shell: alpha, title_strip }
}

pub(super) struct Shell {
    layer: ShapeVisual,
    title: ShapeVisual,
    frame: CompositionRoundedRectangleGeometry,
    header: CompositionRoundedRectangleGeometry,
}

impl Shell {
    pub(super) fn new(c: &Compositor, root: &ContainerVisual) -> Result<Self> {
        let layer = c.CreateShapeVisual()?;
        let frame = c.CreateRoundedRectangleGeometry()?;
        let pane = c.CreateSpriteShapeWithGeometry(&frame)?;
        pane.SetFillBrush(&c.CreateColorBrushWithColor(color(SHELL_INK, 255))?)?;
        pane.SetStrokeBrush(&c.CreateColorBrushWithColor(color(GOLD, 201))?)?;
        pane.SetStrokeThickness(1.2)?;
        layer.Shapes()?.Append(&pane)?;
        root.Children()?.InsertAtTop(&layer)?;

        let title = c.CreateShapeVisual()?;
        let header = c.CreateRoundedRectangleGeometry()?;
        let strip = c.CreateSpriteShapeWithGeometry(&header)?;
        strip.SetFillBrush(&c.CreateColorBrushWithColor(color(HEADER_INK, 220))?)?;
        title.Shapes()?.Append(&strip)?;
        root.Children()?.InsertAtTop(&title)?;
        let shell = Self { layer, title, frame, header };
        shell.set_visible(false)?;
        Ok(shell)
    }

    pub(super) fn set_visible(&self, visible: bool) -> Result<()> {
        self.layer.SetIsVisible(visible)?;
        self.title.SetIsVisible(visible)
    }

    pub(super) fn play(&self, k: &Keys, frame: Rect, view: Vector2, dpi: f32) -> Result<()> {
        self.layer.SetSize(view)?;
        self.title.SetSize(view)?;
        let mut times: Vec<_> = samples::<18>(164.0).into_iter().chain([FOLD_MS, CLOSE_MS]).collect();
        times.sort_unstable_by(f32::total_cmp);
        let path: Vec<_> = times.into_iter().map(|t| (t, fold(frame, dpi, t))).collect();
        let dims = |pick: fn(Fold) -> Rect| path.iter().map(|(t, p)| (*t, pick(*p))).collect::<Vec<_>>();
        let fade = |pick: fn(Fold) -> f32| path.iter().map(|(t, p)| (*t, pick(*p))).collect::<Vec<_>>();
        k.rect(&self.frame, &dims(|p| p.frame))?;
        k.rect(&self.header, &dims(|p| p.header))?;
        k.vec2(&self.frame, "CornerRadius", &path.iter().map(|(t, p)| (*t, v2(p.round, p.round))).collect::<Vec<_>>())?;
        k.vec2(&self.header, "CornerRadius", &path.iter().map(|(t, p)| (*t, v2(p.round * 0.6, p.round * 0.6))).collect::<Vec<_>>())?;
        k.scalar(&self.layer, "Opacity", &fade(|p| p.shell))?;
        k.scalar(&self.title, "Opacity", &fade(|p| p.title_strip))
    }
}

#[cfg(test)]
pub(super) fn paint_shell(p: &mut crate::ui::painter::Painter, frame: Rect, dpi: f32, t: f32) {
    use crate::layout::RectF;
    let f = fold(frame, dpi, t);
    let r = |a: Rect| RectF { x: a.x, y: a.y, w: a.w, h: a.h };
    let alpha = |Rgba(r, g, b, _), opacity: f32| Rgba(r, g, b, (255.0 * opacity).round() as u8);
    if f.shell > 0.0 {
        p.round_rect(r(f.frame), f.round, alpha(SHELL_INK, f.shell));
        p.round_rect_stroke(r(f.frame), f.round, 1.2, alpha(GOLD, f.shell * (201.0 / 255.0)));
    }
    if f.title_strip > 0.0 {
        p.round_rect(r(f.header), f.round * 0.6, alpha(HEADER_INK, f.title_strip * (220.0 / 255.0)));
    }
}

#[cfg(test)]
pub(super) fn back_fixture(t: f32) -> f32 {
    super::at(EDGE_MS, EDGE_MS + FACE_SWAP_MS, t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turnover_face_swaps_only_at_the_explicit_edge_key() {
        let r = Rect { x: -1778.0, y: -388.0, w: 690.0, h: 510.0 };
        let at_edge = pose(r, 1.25, EDGE_MS);
        assert_eq!(at_edge.flip, 0.5);
        assert!(at_edge.face_width().abs() < 0.0001);
        assert!(pose(r, 1.25, EDGE_MS - 3.0).face_width() > 0.0);
        assert!(pose(r, 1.25, EDGE_MS + 3.0).face_width() < 0.0);
        assert_eq!(pose(r, 1.25, EDGE_MS - 3.0).centre, r.centre());
        assert_eq!(pose(r, 1.25, EDGE_MS + 3.0).centre, r.centre());
        assert_eq!(front_keys()[1], (EDGE_MS, 1.0));
        assert_eq!(back_fixture(EDGE_MS), 0.0);
        assert_eq!(back_fixture(EDGE_MS + FACE_SWAP_MS), 1.0);
        assert!(pose(r, 1.25, EDGE_MS + FACE_SWAP_MS).face_width().abs() < 0.035);
        let p = path(r, 1.25);
        assert!(p.iter().any(|(t, _)| *t == EDGE_MS));
        assert!(p.iter().any(|(t, _)| *t == EDGE_MS + FACE_SWAP_MS));
        assert!(p.windows(2).all(|q| q[0].0 < q[1].0));
    }

    #[test]
    fn turnover_lowers_vertically_after_rotation_and_fades_inside_source() {
        let r = Rect { x: -480.0, y: -270.0, w: 41.0, h: 26.0 };
        let mid = pose(r, 4.0, 417.0);
        let centre = r.centre();
        assert_eq!(mid.centre.0, centre.0);
        assert!(mid.centre.1 > centre.1);
        assert_eq!(pose(r, 4.0, LOWER_AT).centre, centre);
        assert_eq!(pose(r, 4.0, FADE_AT).opacity, 1.0);
        assert_eq!(pose(r, 4.0, CLOSE_MS).opacity, 0.0);
        assert!(mid.opacity > 0.0 && mid.opacity < 1.0);
        assert_eq!(fold(r, 4.0, 0.0).frame, r);
        assert_eq!(fold(r, 4.0, 164.0).shell, 0.0);
        assert!(mid.stretch.0 < 1.0 && mid.stretch.1 < mid.stretch.0);
    }
}
