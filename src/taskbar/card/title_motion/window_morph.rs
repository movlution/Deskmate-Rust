//! A content-free silhouette shared by both directions of the card morph.
//! This owns pixels only: no capture, app surface, or native window calls.

use windows::Foundation::Numerics::{Matrix4x4, Vector3};
use windows::UI::Composition::{CompositionColorBrush, CompositionRoundedRectangleGeometry, Compositor, ContainerVisual, ShapeVisual, SpriteVisual};
use windows::core::{HSTRING, Result};

use super::{H, Keys, PALE, Pose, Rect, W, around, at, card_scale, color, dock_card_scale, lerp, samples, smooth, v2};
use crate::config::{Rgba, Theme};

pub(super) const MORPH_MS: f32 = 210.0;
pub(super) const OPEN_DEAL_MS: f32 = 225.0;
pub(super) const OPEN_MS: f32 = OPEN_DEAL_MS + MORPH_MS;
pub(super) const PRELUDE_DEAL_MS: f32 = 135.0;
pub(super) const PRELUDE_MORPH_MS: f32 = 77.0;
pub(super) const PRELUDE_MS: f32 = PRELUDE_DEAL_MS + PRELUDE_MORPH_MS;
pub(super) const PRELUDE_FADE_MS: f32 = 108.0;
const PREPARED_OPACITY: f32 = 1.0;

#[derive(Clone, Copy, Debug)]
pub(super) enum Direction {
    Collapse,
    Expand,
    Prepare,
    PrepareSquare,
}

impl Direction {
    pub(super) fn staged(self) -> bool {
        matches!(self, Self::Prepare | Self::PrepareSquare)
    }

    pub(super) fn start(self) -> f32 {
        match self {
            Self::Collapse => 0.0,
            Self::Expand => OPEN_DEAL_MS,
            Self::Prepare | Self::PrepareSquare => PRELUDE_DEAL_MS,
        }
    }

    pub(super) fn duration(self) -> f32 {
        match self {
            Self::Collapse | Self::Expand => MORPH_MS,
            Self::Prepare | Self::PrepareSquare => PRELUDE_MORPH_MS,
        }
    }

    fn fold_at(self, t: f32) -> f32 {
        let u = at(self.start(), self.start() + self.duration(), t);
        match self {
            Self::Collapse => u,
            Self::Expand | Self::Prepare | Self::PrepareSquare => 1.0 - u,
        }
    }

    /// Card and shell use the same eased bounds during their crossfade.
    pub(super) fn sample(self, window: Rect, card_scale: f32, dpi: f32, t: f32) -> Sample {
        let u = self.fold_at(t);
        let card = around(window.centre(), W * card_scale, H * card_scale);
        let q = if self.staged() {
            smooth(0.0, 1.0, u)
        } else if u < 0.5 {
            8.0 * u.powi(4)
        } else {
            1.0 - 8.0 * (1.0 - u).powi(4)
        };
        // Preserve exact native endpoints, including signed monitor origins.
        let bounds = if u <= 0.0 {
            window
        } else if u >= 1.0 {
            card
        } else {
            Rect::mix(window, card, q)
        };
        let card_opacity = if self.staged() { smooth(0.50, 0.93, u) } else { smooth(0.74, 1.0, u) };
        let shell = match self {
            Self::Collapse => (1.0 - card_opacity) * 0.97,
            Self::Expand if t >= self.start() => (1.0 - card_opacity) * smooth(0.0, 0.36, u) * 0.90,
            Self::Prepare | Self::PrepareSquare if t >= self.start() => PREPARED_OPACITY * (1.0 - card_opacity),
            Self::Expand | Self::Prepare | Self::PrepareSquare => 0.0,
        };
        let details = shell * (1.0 - smooth(0.38, 0.79, u));
        let corner = if matches!(self, Self::PrepareSquare) { 0.0 } else { 8.0 * dpi };
        let round = lerp(corner, 5.0 * card_scale, q).min(bounds.w.min(bounds.h) * 0.20);
        Sample {
            bounds,
            round,
            card_opacity,
            shell,
            details,
            #[cfg(test)]
            opaque_matte: self.staged(),
        }
    }

    pub(super) fn card(self, window: Rect, scale: f32, dpi: f32, t: f32) -> Pose {
        let sample = self.sample(window, scale, dpi, t);
        Pose { centre: sample.bounds.centre(), scale, stretch: (sample.bounds.w / (W * scale), sample.bounds.h / (H * scale)), angle: 0.0, flip: 0.0, opacity: sample.card_opacity }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub(super) bounds: Rect,
    pub(super) round: f32,
    pub(super) card_opacity: f32,
    pub(super) shell: f32,
    details: f32,
    #[cfg(test)]
    opaque_matte: bool,
}

impl Sample {
    fn chrome(self, dpi: f32) -> [Rect; 4] {
        let r = self.bounds;
        let gap = (12.0 * dpi).min(r.w.min(r.h) * 0.065);
        let h = (32.0 * dpi).min(r.h * 0.20).min(r.w * 0.25);
        let inset = 1.35 * dpi.min(0.16 * r.w.min(r.h));
        let bar = Rect { x: r.x + inset, y: r.y + inset, w: r.w - inset * 2.0, h };
        let rail = Rect { x: r.x + gap, y: r.y + h + gap * 1.8, w: r.w * 0.22, h: (r.h - h - gap * 3.3).max(0.5) };
        let top_rule = Rect { x: r.x + r.w * 0.33, y: rail.y + gap * 0.3, w: r.w * 0.46, h: (6.0 * dpi).min(r.h * 0.06) };
        let line = Rect { x: top_rule.x, y: top_rule.y + r.h * 0.11, w: r.w * 0.31, h: (5.0 * dpi).min(r.h * 0.05) };
        [bar, rail, top_rule, line]
    }
}

#[derive(Clone, Copy)]
struct Ink {
    body: Rgba,
    header: Rgba,
    detail: Rgba,
}

fn ink(theme: &Theme, opaque_matte: bool) -> Ink {
    let Rgba(r, g, b, _) = theme.tint;
    let mut inks = if u32::from(r) * 3 + u32::from(g) * 6 + u32::from(b) > 1440 {
        Ink { body: Rgba(219, 224, 214, 219), header: Rgba(251, 246, 232, 212), detail: Rgba(133, 155, 143, 123) }
    } else {
        Ink { body: Rgba(47, 66, 62, 223), header: Rgba(101, 122, 110, 195), detail: Rgba(144, 165, 150, 120) }
    };
    // The app may already be restoring beneath this plate. The matte is
    // opaque only in staged warm restore, not in cold open or minimize.
    if opaque_matte {
        inks.body.3 = 255;
    }
    inks
}

pub(super) struct Silhouette {
    shell: ShapeVisual,
    frame: CompositionRoundedRectangleGeometry,
    brush: CompositionColorBrush,
    chrome: ShapeVisual,
    panes: [CompositionRoundedRectangleGeometry; 4],
    header: CompositionColorBrush,
    detail: CompositionColorBrush,
}

impl Silhouette {
    pub(super) fn new(c: &Compositor, root: &windows::UI::Composition::ContainerVisual) -> Result<Self> {
        let kids = root.Children()?;
        let shell = c.CreateShapeVisual()?;
        let brush = c.CreateColorBrush()?;
        let frame = c.CreateRoundedRectangleGeometry()?;
        let edge = c.CreateSpriteShapeWithGeometry(&frame)?;
        edge.SetFillBrush(&brush)?;
        edge.SetStrokeBrush(&c.CreateColorBrushWithColor(color(PALE, 220))?)?;
        edge.SetStrokeThickness(1.45)?;
        shell.Shapes()?.Append(&edge)?;
        kids.InsertAtTop(&shell)?;

        let chrome = c.CreateShapeVisual()?;
        let collection = chrome.Shapes()?;
        let header = c.CreateColorBrush()?;
        let detail = c.CreateColorBrush()?;
        let mut panes = Vec::with_capacity(4);
        for i in 0..4 {
            let r = c.CreateRoundedRectangleGeometry()?;
            let pane = c.CreateSpriteShapeWithGeometry(&r)?;
            pane.SetFillBrush(if i == 0 { &header } else { &detail })?;
            collection.Append(&pane)?;
            panes.push(r);
        }
        kids.InsertAtTop(&chrome)?;
        Ok(Self { shell, frame, brush, chrome, panes: panes.try_into().unwrap_or_else(|_| unreachable!("four neutral panes")), header, detail })
    }

    pub(super) fn set_visible(&self, visible: bool, size: windows::Foundation::Numerics::Vector2) -> Result<()> {
        if visible {
            self.shell.SetSize(size)?;
            self.chrome.SetSize(size)?;
        }
        self.shell.SetIsVisible(visible)?;
        self.chrome.SetIsVisible(visible)
    }

    pub(super) fn play(&self, k: &Keys, direction: Direction, frame: Rect, scale: f32, dpi: f32, theme: &Theme) -> Result<()> {
        let colors = ink(theme, direction.staged());
        for (brush, c) in [(&self.brush, colors.body), (&self.header, colors.header), (&self.detail, colors.detail)] {
            brush.SetColor(color(c, c.3))?;
        }
        let start = direction.start();
        let mut times: Vec<_> = samples::<19>(direction.duration()).into_iter().map(|t| t + start).collect();
        if start > 0.0 {
            times.insert(0, 0.0);
        }
        if start + direction.duration() < k.total {
            times.push(k.total);
        }
        let path: Vec<_> = times.into_iter().map(|t| (t, direction.sample(frame, scale, dpi, t))).collect();
        k.rect(&self.frame, &path.iter().map(|(t, p)| (*t, p.bounds)).collect::<Vec<_>>())?;
        k.vec2(&self.frame, "CornerRadius", &path.iter().map(|(t, p)| (*t, v2(p.round, p.round))).collect::<Vec<_>>())?;
        k.scalar(&self.shell, "Opacity", &path.iter().map(|(t, p)| (*t, p.shell)).collect::<Vec<_>>())?;
        for (i, g) in self.panes.iter().enumerate() {
            let r = if i < 2 { 4.0 } else { 2.0 } * dpi;
            g.SetCornerRadius(v2(r, r))?;
            k.rect(g, &path.iter().map(|(t, p)| (*t, p.chrome(dpi)[i])).collect::<Vec<_>>())?;
        }
        k.scalar(&self.chrome, "Opacity", &path.iter().map(|(t, p)| (*t, p.details)).collect::<Vec<_>>())
    }

    // A confirmed native reveal is just a dissolve. Geometry and card
    // tracks are not re-registered, so a second expansion cannot appear.
    pub(super) fn finish(&self, k: &Keys) -> Result<()> {
        let fade = prepared_fade(k.total);
        k.scalar(&self.shell, "Opacity", &fade)?;
        k.scalar(&self.chrome, "Opacity", &fade)
    }
}

// At 1x the back lifts for ~55 ms, spends a display-frame opportunity on
// its thin edge, then gives the Ace room to read before the matte grows.
// PRELUDE_MS stays at 212 ms; the native readiness and reveal don't move.
pub(super) const ANCHOR_MS: f32 = 23.0;
const LIFT_MS: f32 = 81.0;
const TURN_FROM_MS: f32 = 46.0;
const EDGE_FROM_MS: f32 = 78.0;
const EDGE_TO_MS: f32 = 98.0;
const FACE_MS: f32 = 118.0;
const SWAP_FROM_MS: f32 = 86.0;
const SWAP_TO_MS: f32 = 90.0;
const EDGE_DEGREES: f32 = 88.0;

#[derive(Clone, Copy)]
struct Turn {
    body: Pose,
    front: f32,
    back_yaw: f32,
    front_yaw: f32,
}

fn turnover_at(frame: Rect, cell: Rect, dpi: f32, d: Direction, t: f32) -> Turn {
    let scale = card_scale(frame, dpi);
    let body = if t < PRELUDE_DEAL_MS {
        let q = smooth(ANCHOR_MS, LIFT_MS, t);
        let (x, y) = cell.centre();
        let (tx, ty) = frame.centre();
        Pose { centre: (lerp(x, tx, q), lerp(y, ty, q)), scale: lerp(dock_card_scale(cell, scale), scale, q), stretch: (1.0, 1.0), angle: 0.0, flip: 0.0, opacity: 1.0 }
    } else {
        d.card(frame, scale, dpi, t)
    };
    Turn {
        body,
        front: at(SWAP_FROM_MS, SWAP_TO_MS, t),
        back_yaw: EDGE_DEGREES * smooth(TURN_FROM_MS, EDGE_FROM_MS, t),
        front_yaw: -EDGE_DEGREES * (1.0 - smooth(EDGE_TO_MS, FACE_MS, t)),
    }
}

fn turnover_path(frame: Rect, cell: Rect, dpi: f32, d: Direction) -> Vec<(f32, Turn)> {
    let mut times: Vec<_> = [0.0, ANCHOR_MS, TURN_FROM_MS, EDGE_FROM_MS, SWAP_FROM_MS, SWAP_TO_MS, EDGE_TO_MS, FACE_MS]
        .into_iter()
        .chain(samples::<15>(LIFT_MS - ANCHOR_MS).map(|ms| ms + ANCHOR_MS))
        .chain(samples::<19>(PRELUDE_MORPH_MS).map(|ms| ms + PRELUDE_DEAL_MS))
        .collect();
    times.sort_unstable_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    times.into_iter().map(|t| (t, turnover_at(frame, cell, dpi, d, t))).collect()
}

fn turnover_projection(w: f32, h: f32) -> Matrix4x4 {
    // The two surfaces yaw around their own centre. Project them about the
    // same centre before positioning the group, so depth cannot tug the
    // clicked dock anchor or move the final matte on a signed monitor.
    let (x, y) = (w * 0.5, h * 0.5);
    Matrix4x4::translation(-x, -y, 0.0) * Matrix4x4::perspective_projection(w * 2.95) * Matrix4x4::translation(x, y, 0.0)
}

pub(super) struct Turnover {
    group: ContainerVisual,
    front: SpriteVisual,
    back: SpriteVisual,
}

impl Turnover {
    pub(super) fn new(c: &Compositor, root: &ContainerVisual) -> Result<Self> {
        let group = c.CreateContainerVisual()?;
        group.SetIsVisible(false)?;
        let front = c.CreateSpriteVisual()?;
        let back = c.CreateSpriteVisual()?;
        let y = Vector3 { x: 0.0, y: 1.0, z: 0.0 };
        front.SetRotationAxis(y)?;
        back.SetRotationAxis(y)?;
        let children = group.Children()?;
        children.InsertAtTop(&back)?;
        children.InsertAtTop(&front)?;
        root.Children()?.InsertAtTop(&group)?;
        Ok(Self { group, front, back })
    }

    pub(super) fn hide(&self) -> Result<()> {
        self.group.SetIsVisible(false)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn play(
        &self,
        k: &Keys,
        (w, h, tex): (f32, f32, f32),
        (front, back): (&SpriteVisual, &SpriteVisual),
        d: Direction,
        frame: Rect,
        cell: Rect,
        dpi: f32,
    ) -> Result<()> {
        self.hide()?;
        let size = v2(w, h);
        let pivot = Vector3 { x: w * 0.5, y: h * 0.5, z: 0.0 };
        self.group.SetSize(size)?;
        self.group.SetCenterPoint(pivot)?;
        self.group.SetTransformMatrix(turnover_projection(w, h))?;
        for (dst, source) in [(&self.front, front), (&self.back, back)] {
            dst.SetSize(size)?;
            dst.SetCenterPoint(pivot)?;
            dst.SetBrush(&source.Brush()?)?;
        }
        let path = turnover_path(frame, cell, dpi, d);
        let pos = k.c.CreateVector3KeyFrameAnimation()?;
        let scale = k.c.CreateVector3KeyFrameAnimation()?;
        pos.SetDuration(k.duration())?;
        scale.SetDuration(k.duration())?;
        for (t, p) in &path {
            let u = k.at(*t);
            let a = p.body;
            let zoom = a.scale / tex;
            pos.InsertKeyFrameWithEasingFunction(u, Vector3 { x: a.centre.0 - pivot.x, y: a.centre.1 - pivot.y, z: 0.0 }, &k.linear)?;
            scale.InsertKeyFrameWithEasingFunction(u, Vector3 { x: zoom * a.stretch.0, y: zoom * a.stretch.1, z: 1.0 }, &k.linear)?;
        }
        self.group.StartAnimation(&HSTRING::from("Offset"), &pos)?;
        self.group.StartAnimation(&HSTRING::from("Scale"), &scale)?;
        let curve = |pick: fn(Turn) -> f32| path.iter().map(|(t, p)| (*t, pick(*p))).collect::<Vec<_>>();
        k.scalar(&self.group, "Opacity", &curve(|p| p.body.opacity))?;
        k.scalar(&self.back, "RotationAngleInDegrees", &curve(|p| p.back_yaw))?;
        k.scalar(&self.front, "RotationAngleInDegrees", &curve(|p| p.front_yaw))?;
        // Freeze both planes at 88° during the face exchange: only the
        // thin edge changes material, never two broad overlapping faces.
        k.scalar(&self.back, "Opacity", &curve(|p| 1.0 - p.front))?;
        k.scalar(&self.front, "Opacity", &curve(|p| p.front))?;
        self.group.SetIsVisible(true)
    }
}

#[cfg(test)]
fn pose_fixture(p: Turn) -> Pose {
    let flip = if p.front >= 0.5 { -p.front_yaw / 180.0 } else { 1.0 - p.back_yaw / 180.0 };
    Pose { flip, ..p.body }
}

#[cfg(test)]
pub(super) fn fixture_turnover_pose(frame: Rect, cell: Rect, dpi: f32, d: Direction, t: f32) -> Pose {
    pose_fixture(turnover_at(frame, cell, dpi, d, t))
}

#[cfg(test)]
pub(super) fn fixture_turnover_path(frame: Rect, cell: Rect, dpi: f32, d: Direction) -> Vec<(f32, Pose)> {
    turnover_path(frame, cell, dpi, d).into_iter().map(|(t, p)| (t, pose_fixture(p))).collect()
}

fn prepared_fade(total: f32) -> [(f32, f32); 3] {
    [(0.0, PREPARED_OPACITY), (38.0, 0.56 * PREPARED_OPACITY), (total, 0.0)]
}

#[cfg(test)]
pub(super) fn fixture_matte_alpha(sample: Sample, theme: &Theme) -> u8 {
    (f32::from(ink(theme, sample.opaque_matte).body.3) * sample.shell).round() as u8
}

#[cfg(test)]
pub(super) fn finished_fixture(mut sample: Sample, t: f32) -> Sample {
    let q = prepared_fade(PRELUDE_FADE_MS);
    let phase = if t < q[1].0 { (q[0], q[1]) } else { (q[1], q[2]) };
    let ((t0, a), (t1, b)) = phase;
    sample.shell = lerp(a, b, at(t0, t1, t));
    sample.details = sample.shell;
    sample
}

#[cfg(test)]
pub(super) fn paint_sample(p: &mut crate::ui::painter::Painter, theme: &Theme, sample: Sample, dpi: f32) {
    use crate::layout::RectF;

    if sample.shell <= 0.0 {
        return;
    }
    let r = |r: Rect| RectF { x: r.x, y: r.y, w: r.w, h: r.h };
    let fade = |Rgba(r, g, b, a): Rgba, by: f32| Rgba(r, g, b, (f32::from(a) * by).round() as u8);
    let colors = ink(theme, sample.opaque_matte);
    let rect = r(sample.bounds);
    p.round_rect(rect, sample.round, fade(colors.body, sample.shell));
    for (i, q) in sample.chrome(dpi).into_iter().enumerate() {
        let (round, tint) = if i == 0 { (4.0, colors.header) } else { (2.0, colors.detail) };
        p.round_rect(r(q), round * dpi, fade(tint, sample.details));
    }
    p.round_rect_stroke(rect, sample.round, 1.45, fade(PALE, sample.shell * 0.86));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::RectF;
    use crate::ui::painter::{Painter, shot};

    const FRAME: Rect = Rect { x: 126.0, y: 57.0, w: 348.0, h: 207.0 };
    const DOCK: Rect = Rect { x: 280.0, y: 305.0, w: 40.0, h: 40.0 };

    #[test]
    fn turnover_flips_only_at_a_nonzero_edge_and_holds_a_flat_ace() {
        let d = Direction::Prepare;
        let path = turnover_path(FRAME, DOCK, 1.0, d);
        let p = |ms| turnover_at(FRAME, DOCK, 1.0, d, ms);
        assert_eq!((path[0].0, path[1].0, path.last().unwrap().0), (0.0, ANCHOR_MS, PRELUDE_MS));
        assert!(path.windows(2).all(|pair| pair[0].0 < pair[1].0 && pair[0].1.front <= pair[1].1.front));
        for t in [0.0, ANCHOR_MS] {
            assert_eq!(p(t).body.centre, DOCK.centre());
            assert_eq!(p(t).body.opacity, 1.0);
            assert_eq!(p(t).back_yaw, 0.0);
            assert_eq!(p(t).front, 0.0);
        }
        for t in [SWAP_FROM_MS, (SWAP_FROM_MS + SWAP_TO_MS) * 0.5, SWAP_TO_MS] {
            let a = p(t);
            for yaw in [a.front_yaw, a.back_yaw] {
                let width = yaw.to_radians().cos().abs();
                assert!((0.02..0.05).contains(&width));
            }
            assert_eq!(a.body.opacity, 1.0);
        }
        let full_face = p(FACE_MS);
        assert_eq!(full_face.body.centre, FRAME.centre());
        assert_eq!(full_face.front, 1.0);
        assert_eq!(full_face.front_yaw, 0.0);
        assert_eq!(p(PRELUDE_DEAL_MS - 1.0).body.opacity, 1.0);
        const { assert!(PRELUDE_DEAL_MS - FACE_MS >= 16.0) };
        assert_eq!(p(PRELUDE_MS).body.opacity, 0.0);
        assert_eq!(PRELUDE_MS, 212.0);
    }

    #[test]
    fn turnover_projection_keeps_the_pivot_and_foreshortens_both_sides() {
        let (w, h) = (102.0, 138.0);
        let matrix = |yaw| Matrix4x4::translation(-w / 2.0, -h / 2.0, 0.0) * Matrix4x4::rotation_y(yaw) * Matrix4x4::translation(w / 2.0, h / 2.0, 0.0) * turnover_projection(w, h);
        let map = |m: Matrix4x4, x: f32, y: f32| {
            let z = x * m.m14 + y * m.m24 + m.m44;
            assert!(z > 0.8);
            ((x * m.m11 + y * m.m21 + m.m41) / z, (x * m.m12 + y * m.m22 + m.m42) / z)
        };
        let m = matrix(60.0);
        let (x, y) = map(m, w * 0.5, h * 0.5);
        assert!((x - w * 0.5).abs() < 0.001 && (y - h * 0.5).abs() < 0.001);
        let span = |m, x| map(m, x, h).1 - map(m, x, 0.0).1;
        assert!(span(m, 0.0) - span(m, w) > 20.0);
        let (back, front) = (matrix(EDGE_DEGREES), matrix(-EDGE_DEGREES));
        for q in [back, front] {
            let width = map(q, w, h * 0.5).0 - map(q, 0.0, h * 0.5).0;
            assert!((3.0..5.0).contains(&width));
        }
        assert!((span(back, 0.0) - span(front, w)).abs() < 0.001);
        assert_eq!(map(matrix(0.0), w, h), (w, h));
    }

    #[test]
    fn turnover_grows_into_the_same_bounds_and_preserves_the_prepared_matte() {
        let frame = Rect { x: -1734.0, y: -866.0, ..FRAME };
        let cell = Rect { x: -1566.0, y: -548.0, ..DOCK };
        for d in [Direction::Prepare, Direction::PrepareSquare] {
            let scale = card_scale(frame, 1.75);
            let last_deal = turnover_at(frame, cell, 1.75, d, PRELUDE_DEAL_MS - 0.01);
            let start = turnover_at(frame, cell, 1.75, d, PRELUDE_DEAL_MS);
            assert_eq!(last_deal.body.centre, start.body.centre);
            assert_eq!(last_deal.body.scale, start.body.scale);
            assert_eq!(last_deal.body.opacity, start.body.opacity);
            assert_eq!(d.sample(frame, scale, 1.75, PRELUDE_DEAL_MS).shell, 0.0);
            let mut w = 0.0;
            for t in samples::<44>(PRELUDE_MORPH_MS).map(|ms| ms + PRELUDE_DEAL_MS) {
                let p = turnover_at(frame, cell, 1.75, d, t);
                let shell = d.sample(frame, scale, 1.75, t);
                assert!(shell.bounds.w >= w && shell.bounds.w <= frame.w);
                assert!((W * p.body.scale * p.body.stretch.0 - shell.bounds.w).abs() < 0.001);
                assert!((p.body.opacity + shell.shell - 1.0).abs() < 0.001);
                w = shell.bounds.w;
            }
            let matte = d.sample(frame, scale, 1.75, PRELUDE_MS + 100.0);
            assert_eq!(matte.bounds, frame);
            assert_eq!(fixture_matte_alpha(matte, &Theme::default()), 255);
            assert_eq!(finished_fixture(matte, PRELUDE_FADE_MS).bounds, frame);
            assert_eq!(finished_fixture(matte, PRELUDE_FADE_MS).shell, 0.0);
        }
    }

    // CPU-side corroboration of the production pose, deck art, and matte;
    // this is deliberately not a capture of a live app or a DWM scanout.
    #[test]
    #[ignore = "exports synthetic WARP frames without launching the dock"]
    fn picture_casino_open_turnover() {
        let d = Direction::Prepare;
        let theme = Theme::default();
        let scale = card_scale(FRAME, 1.0);
        let render = |p: &mut Painter, t, fade: Option<f32>| {
            p.round_rect(RectF { x: 0.0, y: 0.0, w: 600.0, h: 365.0 }, 0.0, Rgba(23, 31, 43, 255));
            p.round_rect(RectF { x: 228.0, y: 305.0, w: 144.0, h: 40.0 }, 11.0, Rgba(16, 23, 34, 255));
            for (i, x) in [255.0, 300.0, 345.0].into_iter().enumerate() {
                p.round_rect(RectF { x: x - 10.0, y: 314.0, w: 20.0, h: 20.0 }, 4.0, [Rgba(111, 155, 178, 255), PALE, Rgba(127, 154, 145, 255)][i]);
            }
            let mut shell = d.sample(FRAME, scale, 1.0, t);
            if let Some(fade) = fade {
                // Generic synthetic app content enters only at hand-off.
                p.round_rect(RectF { x: FRAME.x, y: FRAME.y, w: FRAME.w, h: FRAME.h }, 8.0, Rgba(226, 232, 241, 255));
                p.round_rect(RectF { x: FRAME.x + 4.0, y: FRAME.y + 5.0, w: FRAME.w - 8.0, h: 26.0 }, 4.0, Rgba(248, 250, 252, 255));
                p.round_rect(RectF { x: FRAME.x + 72.0, y: FRAME.y + 54.0, w: FRAME.w - 98.0, h: FRAME.h - 76.0 }, 6.0, Rgba(155, 176, 207, 255));
                shell = finished_fixture(shell, fade);
            }
            paint_sample(p, &theme, shell, 1.0);
            let q = turnover_at(FRAME, DOCK, 1.0, d, t);
            let front = q.front >= 0.5;
            let width = (if front { q.front_yaw } else { q.back_yaw }).to_radians().cos();
            let s = q.body.scale;
            if q.body.opacity >= 0.5 {
                p.moved(q.body.centre.0, q.body.centre.1, |p| {
                    p.scaled(0.0, 0.0, s * q.body.stretch.0 * width, s * q.body.stretch.1, |p| {
                        p.moved(-W * 0.5, -H * 0.5, if front { super::super::paint_title_ace } else { super::super::paint_title_back });
                    })
                });
            }
        };
        for (name, t, fade) in [
            ("casino-open-turnover-01-dock", 0.0, None),
            ("casino-open-turnover-02-navy", 58.0, None),
            ("casino-open-turnover-03-edge", 88.0, None),
            ("casino-open-turnover-04-ace", FACE_MS, None),
            ("casino-open-turnover-05-expand", 168.0, None),
            ("casino-open-turnover-06-matte", PRELUDE_MS, None),
            ("casino-open-turnover-07-handoff", PRELUDE_MS, Some(PRELUDE_FADE_MS * 0.55)),
            ("casino-open-turnover-08-native", PRELUDE_MS, Some(PRELUDE_FADE_MS)),
        ] {
            shot::take(name, 600, 365, |p| render(p, t, fade));
        }
    }
}
