//! "Glide and gather": a thin line of light in the app's own colour that
//! flies out of its dock icon onto the window that opens and lands with a
//! spring and a soft ripple; and, when the window closes or is minimised,
//! is drawn back into the icon, faster and brighter, ending in a few sparks.
//! Nothing tints or shines over the window itself: done many times a day,
//! that tires.
//!
//! Windows animates the window itself; this plays over it, on a
//! click-through overlay, timed to land as Windows' own animation ends.
//! Everything is key frames on the compositor: no work per frame here.

use windows::Foundation::{Numerics::Vector2, TimeSpan};
use windows::UI::{
    Color,
    Composition::{
        CompositionColorBrush, CompositionEasingFunction, CompositionObject, CompositionRoundedRectangleGeometry, CompositionSpriteShape, Compositor, ContainerVisual,
        Desktop::DesktopWindowTarget, ShapeVisual,
    },
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GWLP_USERDATA, HWND_TOPMOST, IsWindowVisible, KillTimer, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
};
use windows::core::{HSTRING, Interface, Result};

use super::{Side, make_overlay};
use crate::{config::Rgba, layout::RectI, render::device::RenderDevice};

/// The open: the flight (ms) and everything after it.
const FLY_MS: f32 = 440.0;
const OPEN_MS: f32 = 560.0;
/// Only a duplicate live flight of the same external launch is coalesced;
/// the next app, another pin of the same app, or confirmed detached gesture
/// must not lose its independently acknowledged cue.
pub(super) const CALM_MS: u64 = 400;

#[derive(PartialEq, Eq)]
struct Origin {
    key: String,
    cell: RectI,
    frame: RectI,
}
fn keep_previous(elapsed: u64, visible: bool, previous: Option<&Origin>, next: Option<&Origin>) -> bool {
    visible && elapsed < CALM_MS && previous.is_some() && previous == next
}
/// The close: drawn into the icon by `SUCK_MS`, sparks until `GATHER_MS`.
pub(super) const SUCK_MS: f32 = 320.0;
const GATHER_MS: f32 = 860.0;
/// Spring of the flight: lands (first reaches the window) in about 135 ms,
/// as Windows' own opening does, overshoots a little and settles.
const ZETA: f32 = 0.62;
const OMEGA: f32 = 20.0;
const SPARKS: usize = 12;
/// Spring samples: dense enough that straight lines between them read as
/// the curve.
const STEPS: usize = 28;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub(super) fn of(r: RectI, origin: RectI) -> Rect {
        Rect { x: (r.left - origin.left) as f32, y: (r.top - origin.top) as f32, w: r.width() as f32, h: r.height() as f32 }
    }

    pub(super) fn centre(self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    pub(super) fn mix(a: Rect, b: Rect, t: f32) -> Rect {
        let m = |p: f32, q: f32| p + (q - p) * t;
        Rect { x: m(a.x, b.x), y: m(a.y, b.y), w: m(a.w, b.w), h: m(a.h, b.h) }
    }

    fn grow(self, by: f32) -> Rect {
        Rect { x: self.x - by, y: self.y - by, w: self.w + 2.0 * by, h: self.h + 2.0 * by }
    }
}

/// A damped spring from 0 to 1 at `t` seconds.
pub(super) fn spring(t: f32, zeta: f32, omega: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    let wd = omega * (1.0 - zeta * zeta).sqrt();
    1.0 - (-zeta * omega * t).exp() * ((wd * t).cos() + (zeta * omega / wd) * (wd * t).sin())
}

pub(super) fn out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

fn out_quart(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4)
}

/// The way from the dock edge into the screen.
pub(super) fn inward(side: Side) -> (f32, f32) {
    match side {
        Side::Bottom => (0.0, -1.0),
        Side::Top => (0.0, 1.0),
        Side::Left => (1.0, 0.0),
        Side::Right => (-1.0, 0.0),
    }
}

/// The icon's square inside its dock cell: where the light starts and ends.
pub(super) fn icon_square(cell: Rect) -> Rect {
    let s = cell.w.min(cell.h) * 0.62;
    let (cx, cy) = cell.centre();
    Rect { x: cx - s / 2.0, y: cy - s / 2.0, w: s, h: s }
}

/// The flight out of the icon, as (ms, rect): a spring, lifted off the dock
/// in the middle so it is thrown rather than slid.
pub(super) fn flight(icon: Rect, window: Rect, side: Side, lift: f32) -> Vec<(f32, Rect)> {
    let (ix, iy) = inward(side);
    (0..=STEPS)
        .map(|i| {
            let ms = FLY_MS * i as f32 / STEPS as f32;
            let p = spring(ms / 1000.0, ZETA, OMEGA);
            let arc = lift * (std::f32::consts::PI * p.clamp(0.0, 1.0)).sin();
            let r = Rect::mix(icon, window, p);
            (ms, Rect { x: r.x + ix * arc, y: r.y + iy * arc, ..r })
        })
        .collect()
}

/// The pull back into the icon, as (ms, rect, fill): faster and faster,
/// narrower in the middle, and denser as it goes; clear while it is still
/// over the window.
pub(super) fn gather(window: Rect, icon: Rect) -> Vec<(f32, Rect, f32)> {
    let steps = STEPS / 2;
    (0..=steps)
        .map(|i| {
            let u = i as f32 / steps as f32;
            let q = u * u * u;
            let pinch = 1.0 - 0.28 * (std::f32::consts::PI * q).sin();
            let r = Rect::mix(window, icon, q);
            let w = r.w * pinch;
            (SUCK_MS * u, Rect { x: r.x + (r.w - w) / 2.0, w, ..r }, 0.65 * q)
        })
        .collect()
}

/// Where each spark flies to from `centre`: a fan into the screen, the
/// outer ones lower, every third one further.
pub(super) fn spark_ends(centre: (f32, f32), side: Side, reach: f32) -> Vec<(f32, f32)> {
    let (ix, iy) = inward(side);
    let base = iy.atan2(ix);
    (0..SPARKS)
        .map(|i| {
            let spread = (i as f32 - (SPARKS as f32 - 1.0) / 2.0) * (std::f32::consts::PI * 1.1 / (SPARKS as f32 - 1.0));
            let a = base + spread + if i % 2 == 1 { 0.08 } else { -0.08 };
            let d = reach * if i % 3 == 0 { 1.0 } else { 0.74 };
            (centre.0 + a.cos() * d, centre.1 + a.sin() * d)
        })
        .collect()
}

/// A lighter, glowing version of an app's colour, for light on any
/// background: never darker than about two thirds.
pub(super) fn glow_of(c: Rgba) -> Rgba {
    let lift = |v: u8| (v as f32 + (255.0 - v as f32) * 0.45).round() as u8;
    Rgba(lift(c.0), lift(c.1), lift(c.2), 255)
}

/// The overlay's place: the window and the icon, with room for the ripple
/// and sparks, on the screens they are on.
pub(super) fn bounds(frame: RectI, cell: RectI, screens: RectI, pad: i32) -> RectI {
    let r =
        RectI { left: frame.left.min(cell.left) - pad, top: frame.top.min(cell.top) - pad, right: frame.right.max(cell.right) + pad, bottom: frame.bottom.max(cell.bottom) + pad };
    RectI { left: r.left.max(screens.left), top: r.top.max(screens.top), right: r.right.min(screens.right), bottom: r.bottom.min(screens.bottom) }
}

pub(super) fn color(c: Rgba, a: u8) -> Color {
    Color { A: a, R: c.0, G: c.1, B: c.2 }
}

pub(super) fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

/// Starts key frames on one property; times in ms of `total`.
pub(super) struct Keys<'a> {
    pub c: &'a Compositor,
    pub linear: CompositionEasingFunction,
    /// The length at the usual pace (ms); key times are given in it.
    pub total: f32,
    pub pace: f32,
    /// The part played (ms): all of it is `(0, total)`; a show in two steps
    /// plays one part, then the next.
    pub part: (f32, f32),
}

impl Keys<'_> {
    pub(super) fn duration(&self) -> TimeSpan {
        TimeSpan { duration: ((self.part.1 - self.part.0) * self.pace * 10_000.0) as i64 }
    }

    pub(super) fn at(&self, ms: f32) -> f32 {
        ((ms - self.part.0) / (self.part.1 - self.part.0)).clamp(0.0, 1.0)
    }

    /// `keys` cut to the part played: the last key before it starts it,
    /// the first after it ends it.
    pub(super) fn clip<T: Copy>(&self, keys: &[(f32, T)]) -> Vec<(f32, T)> {
        clip(keys, self.part)
    }

    pub(super) fn scalar(&self, on: &impl Interface, prop: &str, keys: &[(f32, f32)]) -> Result<()> {
        let a = self.c.CreateScalarKeyFrameAnimation()?;
        a.SetDuration(self.duration())?;
        for (ms, v) in self.clip(keys) {
            a.InsertKeyFrameWithEasingFunction(self.at(ms), v, &self.linear)?;
        }
        on.cast::<CompositionObject>()?.StartAnimation(&HSTRING::from(prop), &a)
    }

    pub(super) fn vec2(&self, on: &impl Interface, prop: &str, keys: &[(f32, Vector2)]) -> Result<()> {
        let a = self.c.CreateVector2KeyFrameAnimation()?;
        a.SetDuration(self.duration())?;
        for (ms, v) in self.clip(keys) {
            a.InsertKeyFrameWithEasingFunction(self.at(ms), v, &self.linear)?;
        }
        on.cast::<CompositionObject>()?.StartAnimation(&HSTRING::from(prop), &a)
    }

    /// A rounded rectangle along `keys`.
    pub(super) fn rect(&self, geo: &CompositionRoundedRectangleGeometry, keys: &[(f32, Rect)]) -> Result<()> {
        self.vec2(geo, "Offset", &keys.iter().map(|(t, r)| (*t, v2(r.x, r.y))).collect::<Vec<_>>())?;
        self.vec2(geo, "Size", &keys.iter().map(|(t, r)| (*t, v2(r.w.max(1.0), r.h.max(1.0)))).collect::<Vec<_>>())
    }
}

fn clip<T: Copy>(keys: &[(f32, T)], (from, to): (f32, f32)) -> Vec<(f32, T)> {
    let mut out: Vec<(f32, T)> = keys.iter().rev().find(|k| k.0 <= from).map(|k| (from, k.1)).into_iter().collect();
    out.extend(keys.iter().copied().filter(|k| k.0 > from && k.0 < to));
    out.extend(keys.iter().find(|k| k.0 >= to).map(|k| (to, k.1)));
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Played {
    /// A throttled open does not replace the existing flight or its impact.
    KeptPrevious,
    /// Previous flight canceled; the new one couldn't display.
    NotShown,
    Shown,
}

pub(super) struct Glide {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    shape: CompositionRoundedRectangleGeometry,
    fill: ShapeVisual,
    fill_brush: CompositionColorBrush,
    edge: ShapeVisual,
    /// The edge and two wider, fainter strokes round it: its glow.
    edge_brushes: [CompositionColorBrush; 3],
    ripple: ShapeVisual,
    ripple_shape: CompositionRoundedRectangleGeometry,
    ripple_brush: CompositionColorBrush,
    sparks: ShapeVisual,
    spark_shapes: Vec<(CompositionSpriteShape, CompositionColorBrush)>,
    timer: usize,
    /// When the last one started (tick ms).
    last: u64,
    last_origin: Option<Origin>,
}

impl Glide {
    pub(super) fn new(dev: &RenderDevice) -> Result<Self> {
        let (hwnd, target, root) = make_overlay(dev)?;
        let c = &dev.compositor;
        let built = (|| {
            let kids = root.Children()?;
            let shape = c.CreateRoundedRectangleGeometry()?;

            let ripple = c.CreateShapeVisual()?;
            let ripple_shape = c.CreateRoundedRectangleGeometry()?;
            let ripple_brush = c.CreateColorBrush()?;
            let ring = c.CreateSpriteShapeWithGeometry(&ripple_shape)?;
            ring.SetStrokeBrush(&ripple_brush)?;
            ring.SetStrokeThickness(2.0)?;
            ripple.Shapes()?.Append(&ring)?;
            kids.InsertAtTop(&ripple)?;

            let fill = c.CreateShapeVisual()?;
            let fill_brush = c.CreateColorBrush()?;
            let body = c.CreateSpriteShapeWithGeometry(&shape)?;
            body.SetFillBrush(&fill_brush)?;
            fill.Shapes()?.Append(&body)?;
            kids.InsertAtTop(&fill)?;

            let edge = c.CreateShapeVisual()?;
            let edge_brushes = [c.CreateColorBrush()?, c.CreateColorBrush()?, c.CreateColorBrush()?];
            for (brush, width) in edge_brushes.iter().zip([12.0, 6.0, 2.0]) {
                let stroke = c.CreateSpriteShapeWithGeometry(&shape)?;
                stroke.SetStrokeBrush(brush)?;
                stroke.SetStrokeThickness(width)?;
                edge.Shapes()?.Append(&stroke)?;
            }
            kids.InsertAtTop(&edge)?;

            let sparks = c.CreateShapeVisual()?;
            let mut spark_shapes = Vec::new();
            for _ in 0..SPARKS {
                let dot = c.CreateEllipseGeometry()?;
                dot.SetRadius(v2(4.0, 4.0))?;
                let brush = c.CreateColorBrush()?;
                let s = c.CreateSpriteShapeWithGeometry(&dot)?;
                s.SetFillBrush(&brush)?;
                sparks.Shapes()?.Append(&s)?;
                spark_shapes.push((s, brush));
            }
            kids.InsertAtTop(&sparks)?;

            Ok(Self { hwnd, _target: target, root, shape, fill, fill_brush, edge, edge_brushes, ripple, ripple_shape, ripple_brush, sparks, spark_shapes, timer: 0, last: 0, last_origin: None })
        })();
        if built.is_err() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        built
    }

    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub(super) fn hide(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), self.timer);
            let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// Plays from dock cell `cell` onto window `frame` (`opening`), or back.
    /// `screens` holds both; `pace` stretches it as the dock's speed does.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn play(&mut self, dev: &RenderDevice, frame: RectI, cell: RectI, screens: RectI, dpi: f32, side: Side, accent: Rgba, opening: bool, pace: f32) -> Result<Played> {
        self.play_for(dev,frame,cell,screens,dpi,side,accent,opening,pace,Some("fixture"))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn play_for(&mut self, dev: &RenderDevice, frame: RectI, cell: RectI, screens: RectI, dpi: f32, side: Side, accent: Rgba, opening: bool, pace: f32, external_key: Option<&str>) -> Result<Played> {
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        let origin = if opening { external_key.map(|k|Origin{key:k.to_owned(),cell,frame}) } else { None };
        let calm = keep_previous(now.saturating_sub(self.last),unsafe { IsWindowVisible(self.hwnd) }.as_bool(),self.last_origin.as_ref(),origin.as_ref());
        self.last = now;
        if calm {
            return Ok(Played::KeptPrevious);
        }
        self.last_origin = origin;
        self.hide();
        let view = bounds(frame, cell, screens, (96.0 * dpi).ceil() as i32);
        if view.width() <= 0 || view.height() <= 0 {
            return Ok(Played::NotShown);
        }
        let c = &dev.compositor;
        let size = v2(view.width() as f32, view.height() as f32);
        self.root.SetSize(size)?;
        for v in [&self.fill, &self.edge, &self.ripple, &self.sparks] {
            v.SetSize(size)?;
        }
        let window = Rect::of(frame, view);
        let icon = icon_square(Rect::of(cell, view));
        let glow = glow_of(accent);
        self.fill_brush.SetColor(color(glow, 255))?;
        // Opening, only the line itself; drawn in, its glow too.
        let glows = if opening { [0u8, 0, 200] } else { [36, 90, 255] };
        for (brush, a) in self.edge_brushes.iter().zip(glows) {
            brush.SetColor(color(glow, a))?;
        }
        self.ripple_brush.SetColor(color(glow, 255))?;
        for (i, (_, brush)) in self.spark_shapes.iter().enumerate() {
            brush.SetColor(if i % 4 == 0 { color(Rgba(255, 255, 255, 255), 255) } else { color(glow, 255) })?;
        }
        let total = if opening { OPEN_MS } else { GATHER_MS };
        let k = Keys { c, linear: c.CreateLinearEasingFunction()?.cast()?, total, pace, part: (0.0, total) };
        let radius = |r: f32| v2(r, r);
        let (win_r, icon_r) = (8.0 * dpi, icon.w * 0.28);

        if opening {
            let path = flight(icon, window, side, 70.0 * dpi);
            k.rect(&self.shape, &path)?;
            k.vec2(&self.shape, "CornerRadius", &[(0.0, radius(icon_r)), (170.0, radius(win_r)), (total, radius(win_r))])?;
            k.scalar(&self.fill, "Opacity", &[(0.0, 0.0), (total, 0.0)])?;
            k.scalar(&self.edge, "Opacity", &[(0.0, 0.0), (40.0, 1.0), (170.0, 1.0), (380.0, 0.0), (total, 0.0)])?;
            // A soft ripple out of its edge: the "click" of arriving.
            let ripple: Vec<(f32, Rect)> = (0..=8).map(|i| (170.0 + 45.0 * i as f32, window.grow(18.0 * dpi * out_cubic(i as f32 / 8.0)))).collect();
            let ripple = [vec![(0.0, window)], ripple].concat();
            k.rect(&self.ripple_shape, &ripple)?;
            k.vec2(&self.ripple_shape, "CornerRadius", &[(0.0, radius(win_r)), (170.0, radius(win_r)), (530.0, radius(win_r + 18.0 * dpi))])?;
            k.scalar(&self.ripple, "Opacity", &[(0.0, 0.0), (169.0, 0.0), (170.0, 0.4), (530.0, 0.0), (total, 0.0)])?;
            k.scalar(&self.sparks, "Opacity", &[(0.0, 0.0), (total, 0.0)])?;
        } else {
            let path = gather(window, icon);
            k.rect(&self.shape, &path.iter().map(|(t, r, _)| (*t, *r)).collect::<Vec<_>>())?;
            k.vec2(&self.shape, "CornerRadius", &[(0.0, radius(win_r)), (SUCK_MS, radius(icon_r)), (total, radius(icon_r))])?;
            let mut fill: Vec<(f32, f32)> = path.iter().map(|(t, _, f)| (*t, *f)).collect();
            fill.extend([(SUCK_MS + 20.0, 0.0), (total, 0.0)]);
            k.scalar(&self.fill, "Opacity", &fill)?;
            // Faint while still on the window, bright as it reaches the icon.
            k.scalar(&self.edge, "Opacity", &[(0.0, 0.0), (SUCK_MS * 0.5, 0.3), (SUCK_MS, 1.0), (SUCK_MS + 20.0, 0.0), (total, 0.0)])?;
            k.scalar(&self.ripple, "Opacity", &[(0.0, 0.0), (total, 0.0)])?;
            // Sparks out of the icon as it swallows the light.
            let centre = icon.centre();
            let ends = spark_ends(centre, side, 78.0 * dpi);
            for ((shape, _), end) in self.spark_shapes.iter().zip(ends) {
                let at = |u: f32| {
                    let e = out_quart(u);
                    v2(centre.0 + (end.0 - centre.0) * e, centre.1 + (end.1 - centre.1) * e)
                };
                let mut keys = vec![(0.0, at(0.0)), (SUCK_MS, at(0.0))];
                keys.extend((1..=8).map(|i| (SUCK_MS + (total - SUCK_MS) * i as f32 / 8.0, at(i as f32 / 8.0))));
                k.vec2(shape, "Offset", &keys)?;
                k.vec2(shape, "Scale", &[(0.0, v2(1.2 * dpi, 1.2 * dpi)), (SUCK_MS, v2(1.2 * dpi, 1.2 * dpi)), (total, v2(0.3 * dpi, 0.3 * dpi))])?;
            }
            k.scalar(&self.sparks, "Opacity", &[(0.0, 0.0), (SUCK_MS - 1.0, 0.0), (SUCK_MS, 1.0), (SUCK_MS + 240.0, 1.0), (total, 0.0)])?;
        }
        let ms = super::visual_ms(total,pace);
        unsafe {
            self.timer = self.timer.wrapping_add(1).max(1);
            if SetTimer(Some(self.hwnd), self.timer, ms + 30, None) != 0 {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, self.timer as isize);
                if let Err(e)=SetWindowPos(self.hwnd, Some(HWND_TOPMOST), view.left, view.top, view.width(), view.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW) {
                    self.hide();
                    return Err(e);
                }
                return Ok(Played::Shown);
            }
        }
        Ok(Played::NotShown)
    }
}

impl Drop for Glide {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_same_live_external_launch_may_keep_the_previous_glide() {
        let cell=super::RectI { left:10,top:20,right:50,bottom:60 };
        let frame=super::RectI { left:100,top:100,right:600,bottom:500 };
        let origin=super::Origin{key:"same-app".into(),cell,frame};
        let different_pin=super::Origin{key:"same-app".into(),cell:super::RectI{left:60,right:100,..cell},frame};
        let different_app=super::Origin{key:"other-app".into(),cell,frame};
        let other_window=super::Origin{key:"same-app".into(),cell,frame:super::RectI{left:120,right:620,..frame}};
        let previous=Some(&origin);
        assert!(super::keep_previous(super::CALM_MS-1,true,previous,previous));
        assert!(!super::keep_previous(super::CALM_MS,true,previous,previous));
        assert!(!super::keep_previous(0,false,previous,previous));
        for next in [Some(&different_pin),Some(&different_app),Some(&other_window),None] {
            assert!(!super::keep_previous(0,true,previous,next));
        }
        assert!(!super::keep_previous(0,true,None,None)); // owned Notes/Todo
    }
    use super::*;

    const ICON: Rect = Rect { x: 600.0, y: 1040.0, w: 30.0, h: 30.0 };
    const WIN: Rect = Rect { x: 300.0, y: 100.0, w: 800.0, h: 600.0 };

    #[test]
    fn a_part_of_the_keys_starts_and_ends_on_its_own_edges() {
        let keys = [(0.0, 0.0), (100.0, 1.0), (200.0, 2.0), (300.0, 3.0)];
        assert_eq!(clip(&keys, (0.0, 300.0)), keys.to_vec());
        assert_eq!(clip(&keys, (150.0, 250.0)), vec![(150.0, 1.0), (200.0, 2.0), (250.0, 3.0)]);
        assert_eq!(clip(&keys, (100.0, 300.0)), vec![(100.0, 1.0), (200.0, 2.0), (300.0, 3.0)]);
    }

    #[test]
    fn the_spring_lands_quickly_overshoots_a_little_and_settles() {
        let first = (1..200).find(|ms| spring(*ms as f32 / 1000.0, ZETA, OMEGA) >= 1.0).unwrap();
        assert!((120..220).contains(&first), "lands at {first} ms");
        let peak = (0..400).map(|ms| spring(ms as f32 / 1000.0, ZETA, OMEGA)).fold(0.0, f32::max);
        assert!((1.02..1.12).contains(&peak), "peak {peak}");
        assert!((spring(FLY_MS / 1000.0, ZETA, OMEGA) - 1.0).abs() < 0.01);
    }

    #[test]
    fn the_light_flies_from_the_icon_onto_the_window_lifted_off_the_dock() {
        let path = flight(ICON, WIN, Side::Bottom, 70.0);
        assert_eq!(path[0].1, ICON);
        let last = path.last().unwrap().1;
        assert!((last.x - WIN.x).abs() < 3.0 && (last.w - WIN.w).abs() < 6.0, "{last:?}");
        // In the middle it is higher than a straight line would put it.
        let (ms, mid) = path[3];
        let straight = Rect::mix(ICON, WIN, spring(ms / 1000.0, ZETA, OMEGA));
        assert!(mid.y < straight.y);
        // From a dock on the left it is thrown to the right.
        let (_, side) = flight(ICON, WIN, Side::Left, 70.0)[3];
        assert!(side.x > straight.x && side.y == straight.y);
    }

    #[test]
    fn the_light_is_drawn_in_faster_and_faster_narrower_and_denser() {
        let path = gather(WIN, ICON);
        assert_eq!(path[0].1, WIN);
        assert_eq!(path.last().unwrap().1, ICON);
        let moved: Vec<f32> = path.windows(2).map(|w| (w[1].1.y - w[0].1.y).abs()).collect();
        assert!(moved.windows(2).all(|m| m[1] >= m[0]), "{moved:?}");
        let mid = path[path.len() / 2];
        let straight = Rect::mix(WIN, ICON, 0.125);
        assert!(mid.1.w < straight.w);
        assert!(path.windows(2).all(|w| w[1].2 >= w[0].2));
        assert_eq!(path.last().unwrap().0, SUCK_MS);
    }

    #[test]
    fn sparks_fan_into_the_screen() {
        let ends = spark_ends((100.0, 500.0), Side::Bottom, 78.0);
        assert_eq!(ends.len(), SPARKS);
        assert!(ends.iter().all(|e| e.1 < 500.0 + 20.0));
        assert!(ends.iter().filter(|e| e.1 < 500.0).count() >= SPARKS - 2);
        let left = spark_ends((100.0, 500.0), Side::Left, 78.0);
        assert!(left.iter().filter(|e| e.0 > 100.0).count() >= SPARKS - 2);
    }

    #[test]
    fn the_glow_is_the_apps_colour_lighter_and_room_is_left_round_both() {
        assert_eq!(glow_of(Rgba(0, 100, 200, 255)), Rgba(115, 170, 225, 255));
        assert_eq!(glow_of(Rgba(255, 255, 255, 255)), Rgba(255, 255, 255, 255));
        let screen = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };
        let frame = RectI { left: 400, top: 100, right: 1200, bottom: 700 };
        let cell = RectI { left: 900, top: 1040, right: 940, bottom: 1080 };
        assert_eq!(bounds(frame, cell, screen, 90), RectI { left: 310, top: 10, right: 1290, bottom: 1080 });
        let square = icon_square(Rect { x: 0.0, y: 0.0, w: 50.0, h: 40.0 });
        assert_eq!((square.w, square.centre()), (40.0 * 0.62, (25.0, 20.0)));
    }
}
