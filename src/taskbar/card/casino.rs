//! The casino: an ace is thrown from the dock icon onto the window that
//! opens, turns face up there, and becomes a thin gold frame that locks onto
//! the window, its corners glinting, and is gone. When the window closes or
//! is minimised it folds into the card again, which turns face down and is
//! drawn back into the icon; the icon swallows it and gold coins spring out.
//!
//! As in `glide`, Windows animates the window itself and this plays over
//! it on a click-through overlay, all in compositor key frames; nothing
//! tints the window.

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::UI::Composition::{
    CompositionColorBrush, CompositionDrawingSurface, CompositionRoundedRectangleGeometry, CompositionSpriteShape, ContainerVisual, Desktop::DesktopWindowTarget, ShapeVisual,
    SpriteVisual,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GWLP_USERDATA, HWND_TOPMOST, KillTimer, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
};
use windows::core::{Interface, Result};

use super::deck::{H, W, paint_ace, paint_back};
use super::glide::{CALM_MS, Keys, Rect, bounds, color, inward, out_cubic, spring, v2};
use super::{Side, make_overlay};
use crate::{
    config::{Rgba, Theme},
    layout::RectI,
    render::device::RenderDevice,
    ui::painter::{TextCache, draw_on},
};

/// Gold, for the frame, the glints and the coins.
const GOLD: Rgba = Rgba(233, 196, 106, 255);
const PALE_GOLD: Rgba = Rgba(255, 246, 213, 255);
const COIN_RIM: Rgba = Rgba(184, 134, 43, 255);
/// The ace on the window is this many times a dock card.
/// The ace's size on the window, in card DIPs per DIP: big enough to read
/// its corners and pip, whatever the dock's size.
const SHOW: f32 = 3.0;
/// At most these parts of the window's height and width are the ace's.
const SHOW_TALL: f32 = 0.55;
const SHOW_WIDE: f32 = 0.4;

/// The open (ms): thrown, turned face up, then the frame.
pub(super) const FLY_MS: f32 = 220.0;
const REVEAL_MS: f32 = FLY_MS + 100.0;
/// When the turned ace starts to widen and fade into its window, which
/// grows out of it, with the gold frame round it.
pub(super) const GROW_AT: f32 = REVEAL_MS;
/// How long the window takes to grow out of the card.
pub(super) const GROW_MS: f32 = 240.0;
const OPEN_MS: f32 = GROW_AT + 560.0;
/// The close: folded into the card, turned, drawn home by `HOME_MS`.
const FOLD_MS: f32 = 160.0;
const TURN_FROM: f32 = 200.0;
const TURN_TO: f32 = 300.0;
pub(super) const HOME_MS: f32 = 540.0;
const CLOSE_MS: f32 = 1150.0;
const COINS: usize = 11;
/// Key frames this far apart (ms) for the card and the coins.
const STEP_MS: f32 = 10.0;

/// The card at one moment: its middle, turn, size and which side shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pose {
    pub x: f32,
    pub y: f32,
    pub turn: f32,
    pub scale: f32,
    /// Half turns about its long axis; even shows the back.
    pub flip: f32,
    pub opacity: f32,
}

impl Pose {
    /// How wide it looks while it turns over.
    fn width(self) -> f32 {
        (self.flip * std::f32::consts::PI).cos().abs().max(0.02)
    }

    pub(super) fn face_up(self) -> bool {
        (self.flip * std::f32::consts::PI).cos() < 0.0
    }
}

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn in_cubic(t: f32) -> f32 {
    t.clamp(0.0, 1.0).powi(3)
}

fn bezier(a: (f32, f32), c: (f32, f32), b: (f32, f32), t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    (u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0, u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1)
}

/// The middle of the dealt fan's top card (see `deck`), `k` = DIPs to px
/// times the card size.
pub(super) fn fan_top(icon: (f32, f32), side: Side, k: f32) -> (f32, f32) {
    let (ix, iy) = inward(side);
    (icon.0 + ix * 61.0 * k, icon.1 + iy * 61.0 * k)
}

/// Pixels per card DIP of the ace on a `win_w` × `win_h` px window: `SHOW`
/// times `dpi`, smaller on a small window, never smaller than the dealt
/// card (`k`), in quarter steps so its pictures can be kept.
pub(super) fn show_scale(dpi: f32, k: f32, win_w: f32, win_h: f32) -> f32 {
    let fit = (win_h * SHOW_TALL / H).min(win_w * SHOW_WIDE / W);
    let s = (SHOW * dpi).min(fit).max(k);
    (s * 4.0).floor().max(1.0) / 4.0
}

/// A point to bend a throw through: off to one side, into the screen.
fn bend(a: (f32, f32), b: (f32, f32), side: Side, across: f32, lift: f32) -> (f32, f32) {
    let (ix, iy) = inward(side);
    let mid = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    (mid.0 + ix * lift - iy * across, mid.1 + iy * lift + ix * across)
}

/// The ace from `from` (face up when it comes off the fan) to the window's
/// middle, where it turns face up with a little pop.
/// `small` is the dealt card's size as a part of the ace's on the window.
/// It widens `grow` times as it fades into the window.
pub(super) fn deal(from: (f32, f32), centre: (f32, f32), side: Side, face_up: bool, k: f32, small: f32, grow: f32) -> Vec<(f32, Pose)> {
    let bent = bend(from, centre, side, -120.0 * k, 140.0 * k);
    let start = if face_up { 1.0 } else { 0.0 };
    let n = (OPEN_MS / STEP_MS) as usize;
    (0..=n)
        .map(|i| {
            let ms = i as f32 * STEP_MS;
            let pose = if ms < FLY_MS {
                let e = out_cubic(ms / FLY_MS);
                let (x, y) = bezier(from, bent, centre, e);
                // Lands face down, whichever side it left with.
                Pose { x, y, turn: 360.0 * e, scale: small + (1.0 - small) * e, flip: start + (2.0 - start) * e, opacity: 1.0 }
            } else {
                let r = ((ms - FLY_MS) / (REVEAL_MS - FLY_MS)).clamp(0.0, 1.0);
                let pop = 1.0 + 0.12 * (std::f32::consts::PI * r).sin();
                let g = ((ms - GROW_AT) / GROW_MS).clamp(0.0, 1.0);
                Pose {
                    x: centre.0,
                    y: centre.1,
                    turn: 0.0,
                    scale: pop * (1.0 + (grow - 1.0) * out_cubic(g)),
                    flip: 2.0 + smooth(0.0, 1.0, r),
                    opacity: 1.0 - smooth(GROW_AT, GROW_AT + GROW_MS * 0.7, ms),
                }
            };
            (ms, pose)
        })
        .collect()
}

/// The ace on the closing window: face up, turned face down, then drawn
/// faster and faster into the icon, spinning back.
pub(super) fn take_back(centre: (f32, f32), icon: (f32, f32), side: Side, k: f32, small: f32) -> Vec<(f32, Pose)> {
    let bent = bend(centre, icon, side, 140.0 * k, 40.0 * k);
    let n = (HOME_MS / STEP_MS) as usize + 2;
    (0..=n)
        .map(|i| {
            let ms = i as f32 * STEP_MS;
            let mut pose =
                Pose { x: centre.0, y: centre.1, turn: 0.0, scale: 1.0, flip: 1.0 + smooth(TURN_FROM, TURN_TO, ms), opacity: smooth(FOLD_MS - 20.0, FOLD_MS + 30.0, ms) };
            if ms >= TURN_TO {
                let v = in_cubic((ms - TURN_TO) / (HOME_MS - TURN_TO));
                let (x, y) = bezier(centre, bent, icon, v);
                pose = Pose { x, y, turn: -300.0 * v, scale: 1.0 + (0.45 * small - 1.0) * v, flip: 2.0, opacity: 1.0 - smooth(0.96, 1.0, v) };
            }
            (ms, pose)
        })
        .collect()
}

/// Where a window growing out of `card` is `ms` after it started: on a
/// soft spring, which the gold frame and the window share.
pub(super) fn grown(card: Rect, window: Rect, ms: f32) -> Rect {
    Rect::mix(card, window, spring(ms.max(0.0) / 1000.0, 0.8, 19.0))
}

/// The gold frame on opening: from the turned card out to the window.
pub(super) fn frame_out(card: Rect, window: Rect) -> Vec<(f32, Rect)> {
    let mut keys = vec![(0.0, card), (GROW_AT, card)];
    keys.extend((1..=40).map(|i| (GROW_AT + 10.0 * i as f32, grown(card, window, 10.0 * i as f32))));
    keys.push((OPEN_MS, window));
    keys
}

/// The gold frame on closing: folding the window into the card.
pub(super) fn frame_in(window: Rect, card: Rect) -> Vec<(f32, Rect)> {
    (0..=8).map(|i| (FOLD_MS * i as f32 / 8.0, Rect::mix(window, card, in_cubic(i as f32 / 8.0)))).collect()
}

/// Where coin `i` is `s` seconds after it springs out of `icon`: thrown
/// into the screen and to the sides, falling back under gravity, and how
/// wide it looks as it spins.
pub(super) fn coin(i: usize, icon: (f32, f32), side: Side, k: f32, s: f32) -> ((f32, f32), f32) {
    let (ix, iy) = inward(side);
    let spread = (i as f32 - (COINS as f32 - 1.0) / 2.0) / ((COINS as f32 - 1.0) / 2.0);
    let across = spread * 170.0 * k * s;
    let up = (300.0 + (i % 3) as f32 * 60.0) * k * s - 0.5 * 1100.0 * k * s * s;
    let spin = (s * 22.0 + i as f32).cos().abs().max(0.15);
    ((icon.0 + ix * up - iy * across, icon.1 + iy * up + ix * across), spin)
}

/// What of an opening is played: all of it, or (for a window that is
/// brought forward only for the show) the throw, which then waits face
/// down on the window, and the reveal once the window is there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Part {
    Whole,
    Throw,
    Reveal,
    /// For an app that is starting: the throw and the reveal, after which
    /// the ace waits face up where the window is likely to come…
    Land,
    /// …and, once it has come, widens and fades into it from there.
    Grow,
}

/// How long a thrown ace waits face down for its window at most.
pub(super) const WAIT_MS: f32 = 1_500.0;
/// How long a landed ace waits for a starting app's window at most.
pub(super) const LAND_WAIT_MS: f32 = 5_000.0;

pub(super) struct Casino {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    frame: ShapeVisual,
    frame_shape: CompositionRoundedRectangleGeometry,
    card: ContainerVisual,
    front: SpriteVisual,
    back: SpriteVisual,
    /// Drawn for this scale and ink.
    faces: Option<(f32, Rgba, CompositionDrawingSurface, CompositionDrawingSurface)>,
    glints: ShapeVisual,
    glint_shapes: Vec<CompositionSpriteShape>,
    coins: ShapeVisual,
    coin_shapes: Vec<CompositionSpriteShape>,
    timer: usize,
    last: u64,
    /// Where the turned ace lies on the screen, and our window's handle.
    landing: Option<(RectI, isize)>,
}

impl Casino {
    /// Where the ace last landed (screen px), for the window to grow out
    /// of it, and the window that shows it.
    pub(super) fn landing(&self) -> Option<(RectI, isize)> {
        self.landing
    }

    pub(super) fn new(dev: &RenderDevice) -> Result<Self> {
        let (hwnd, target, root) = make_overlay(dev)?;
        let c = &dev.compositor;
        let built = (|| {
            let kids = root.Children()?;
            let frame = c.CreateShapeVisual()?;
            let frame_shape = c.CreateRoundedRectangleGeometry()?;
            for (width, a) in [(10.0, 30u8), (5.0, 80), (2.0, 255)] {
                let stroke = c.CreateSpriteShapeWithGeometry(&frame_shape)?;
                stroke.SetStrokeBrush(&c.CreateColorBrushWithColor(color(GOLD, a))?)?;
                stroke.SetStrokeThickness(width)?;
                frame.Shapes()?.Append(&stroke)?;
            }
            kids.InsertAtTop(&frame)?;

            let glints = c.CreateShapeVisual()?;
            let mut glint_shapes = Vec::new();
            for _ in 0..4 {
                let dot = c.CreateEllipseGeometry()?;
                dot.SetRadius(v2(5.0, 5.0))?;
                let s = c.CreateSpriteShapeWithGeometry(&dot)?;
                s.SetFillBrush(&c.CreateColorBrushWithColor(color(PALE_GOLD, 255))?)?;
                s.SetStrokeBrush(&c.CreateColorBrushWithColor(color(GOLD, 120))?)?;
                s.SetStrokeThickness(4.0)?;
                glints.Shapes()?.Append(&s)?;
                glint_shapes.push(s);
            }
            kids.InsertAtTop(&glints)?;

            let card = c.CreateContainerVisual()?;
            let back = c.CreateSpriteVisual()?;
            let front = c.CreateSpriteVisual()?;
            card.Children()?.InsertAtTop(&back)?;
            card.Children()?.InsertAtTop(&front)?;
            kids.InsertAtTop(&card)?;

            let coins = c.CreateShapeVisual()?;
            let mut coin_shapes = Vec::new();
            let face: CompositionColorBrush = c.CreateColorBrushWithColor(color(Rgba(240, 199, 94, 255), 255))?;
            let rim = c.CreateColorBrushWithColor(color(COIN_RIM, 255))?;
            for _ in 0..COINS {
                let dot = c.CreateEllipseGeometry()?;
                dot.SetRadius(v2(6.0, 6.0))?;
                let s = c.CreateSpriteShapeWithGeometry(&dot)?;
                s.SetFillBrush(&face)?;
                s.SetStrokeBrush(&rim)?;
                s.SetStrokeThickness(1.5)?;
                coins.Shapes()?.Append(&s)?;
                coin_shapes.push(s);
            }
            kids.InsertAtTop(&coins)?;
            Ok(Self { hwnd, _target: target, root, frame, frame_shape, card, front, back, faces: None, glints, glint_shapes, coins, coin_shapes, timer: 0, last: 0, landing: None })
        })();
        if built.is_err() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        built
    }

    pub(super) fn hide(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), self.timer);
            let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// Deals onto window `frame` from `from` (screen px; `fan` when it comes
    /// off a dealt fan, face up), or takes the card back into dock cell
    /// `cell`. `size` is the dock's card size.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn play(
        &mut self,
        dev: &RenderDevice,
        text: &TextCache,
        theme: &Theme,
        frame: RectI,
        cell: RectI,
        from: Option<(i32, i32)>,
        screens: RectI,
        dpi: f32,
        size: f32,
        side: Side,
        ink: Rgba,
        opening: bool,
        part: Part,
        pace: f32,
    ) -> Result<()> {
        // The reveal goes on from the throw, on the same picture. A throw
        // follows a deal, which has paced it already.
        // The ace's place and size while it waits for a starting app.
        let waiting = if part == Part::Grow { self.landing.zip(self.faces.as_ref().map(|f| f.0)) } else { None };
        if part == Part::Grow && waiting.is_none() {
            return Ok(());
        }
        if !matches!(part, Part::Reveal | Part::Grow) {
            let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
            let calm = opening && part == Part::Whole && now.saturating_sub(self.last) < CALM_MS;
            self.last = now;
            if calm {
                return Ok(());
            }
            self.hide();
        }
        let around = waiting.map_or(frame, |((r, _), _)| RectI {
            left: frame.left.min(r.left),
            top: frame.top.min(r.top),
            right: frame.right.max(r.right),
            bottom: frame.bottom.max(r.bottom),
        });
        let view = bounds(around, cell, screens, (110.0 * dpi).ceil() as i32);
        if view.width() <= 0 || view.height() <= 0 {
            return Ok(());
        }
        let c = &dev.compositor;
        let k = dpi * size;
        self.root.SetSize(v2(view.width() as f32, view.height() as f32))?;
        for v in [&self.frame, &self.glints, &self.coins] {
            v.SetSize(v2(view.width() as f32, view.height() as f32))?;
        }
        let window = Rect::of(frame, view);
        let centre = waiting.map_or(window.centre(), |((r, _), _)| Rect::of(r, view).centre());
        let icon = Rect::of(cell, view).centre();
        let start = from.map(|(x, y)| ((x - view.left) as f32, (y - view.top) as f32));

        // The card's two sides, drawn at the size it shows on the window so
        // its detail stays sharp, and again only for a new size or ink.
        let shown = waiting.map_or_else(|| show_scale(dpi, k, window.w, window.h), |(_, s)| s);
        let (w, h) = ((W * shown).ceil(), (H * shown).ceil());
        if self.faces.as_ref().is_none_or(|(s, i, _, _)| *s != shown || *i != ink) {
            let front = dev.create_surface(w, h)?;
            draw_on(&front, &dev.dwrite, text, theme, shown, |p| paint_ace(p, ink))?;
            let back = dev.create_surface(w, h)?;
            draw_on(&back, &dev.dwrite, text, theme, shown, paint_back)?;
            self.front.SetBrush(&c.CreateSurfaceBrushWithSurface(&front)?)?;
            self.back.SetBrush(&c.CreateSurfaceBrushWithSurface(&back)?)?;
            self.faces = Some((shown, ink, front, back));
        }
        let small = k / shown;
        for v in [&self.front, &self.back] {
            v.SetSize(v2(w, h))?;
        }
        self.card.SetSize(v2(w, h))?;
        self.card.SetCenterPoint(Vector3 { x: w / 2.0, y: h / 2.0, z: 0.0 })?;

        // The ace widens into the window, not past half its size.
        let grow = ((window.w / w).min(window.h / h) * 0.5).clamp(1.15, 2.5);
        self.landing = Some((
            RectI {
                left: view.left + (centre.0 - w / 2.0) as i32,
                top: view.top + (centre.1 - h / 2.0) as i32,
                right: view.left + (centre.0 + w / 2.0) as i32,
                bottom: view.top + (centre.1 + h / 2.0) as i32,
            },
            self.hwnd.0 as isize,
        ));
        let total = if opening { OPEN_MS } else { CLOSE_MS };
        let span = match part {
            Part::Whole => (0.0, total),
            Part::Throw => (0.0, FLY_MS),
            Part::Reveal => (FLY_MS, total),
            Part::Land => (0.0, GROW_AT - 1.0),
            Part::Grow => (GROW_AT - 1.0, total),
        };
        let keys = Keys { c, linear: c.CreateLinearEasingFunction()?.cast()?, total, pace, part: span };
        let path = if opening { deal(start.unwrap_or(icon), centre, side, start.is_some(), k, small, grow) } else { take_back(centre, icon, side, k, small) };
        self.card_along(&keys, &path, (w, h))?;

        let big = Rect { x: centre.0 - w / 2.0, y: centre.1 - h / 2.0, w, h };
        let (round_win, round_card) = (8.0 * dpi, 6.0 * shown);
        if opening {
            keys.rect(&self.frame_shape, &frame_out(big, window))?;
            keys.vec2(
                &self.frame_shape,
                "CornerRadius",
                &[(0.0, v2(round_card, round_card)), (GROW_AT, v2(round_card, round_card)), (GROW_AT + GROW_MS * 0.6, v2(round_win, round_win))],
            )?;
            keys.scalar(&self.frame, "Opacity", &[(0.0, 0.0), (GROW_AT - 1.0, 0.0), (GROW_AT, 1.0), (GROW_AT + 260.0, 1.0), (GROW_AT + 520.0, 0.0), (total, 0.0)])?;
            // Its corners glint as it locks on, one after another.
            let corners = [(window.x, window.y), (window.x + window.w, window.y), (window.x + window.w, window.y + window.h), (window.x, window.y + window.h)];
            for (i, (shape, at)) in self.glint_shapes.iter().zip(corners).enumerate() {
                let from = GROW_AT + 200.0 + 30.0 * i as f32;
                shape.SetOffset(v2(at.0, at.1))?;
                let s = |u: f32| (0.4 + 1.6 * (std::f32::consts::PI * u).sin()) * dpi;
                let mut grow: Vec<(f32, Vector2)> = vec![(0.0, v2(0.0, 0.0)), (from, v2(0.0, 0.0))];
                grow.extend((0..=6).map(|j| (from + 50.0 * j as f32, v2(s(j as f32 / 6.0), s(j as f32 / 6.0)))));
                grow.push((total, v2(0.0, 0.0)));
                keys.vec2(shape, "Scale", &grow)?;
                keys.scalar(shape, "RotationAngleInDegrees", &[(0.0, 0.0), (from, 0.0), (from + 300.0, 45.0), (total, 45.0)])?;
            }
            keys.scalar(&self.glints, "Opacity", &[(0.0, 0.0), (GROW_AT + 199.0, 0.0), (GROW_AT + 200.0, 1.0), (GROW_AT + 460.0, 0.6), (GROW_AT + 600.0, 0.0), (total, 0.0)])?;
            keys.scalar(&self.coins, "Opacity", &[(0.0, 0.0), (total, 0.0)])?;
        } else {
            keys.rect(&self.frame_shape, &frame_in(window, big))?;
            keys.vec2(&self.frame_shape, "CornerRadius", &[(0.0, v2(round_win, round_win)), (FOLD_MS, v2(round_card, round_card)), (total, v2(round_card, round_card))])?;
            keys.scalar(&self.frame, "Opacity", &[(0.0, 0.35), (FOLD_MS - 20.0, 1.0), (FOLD_MS + 40.0, 0.0), (total, 0.0)])?;
            keys.scalar(&self.glints, "Opacity", &[(0.0, 0.0), (total, 0.0)])?;
            // Coins out of the icon as it swallows the card.
            let n = ((total - HOME_MS) / 15.0) as usize;
            for (i, shape) in self.coin_shapes.iter().enumerate() {
                let mut at: Vec<(f32, Vector2)> = vec![(0.0, v2(icon.0, icon.1)), (HOME_MS, v2(icon.0, icon.1))];
                let mut wide: Vec<(f32, Vector2)> = vec![(0.0, v2(k, k)), (HOME_MS, v2(k, k))];
                for j in 1..=n {
                    let s = j as f32 * 0.015;
                    let ((x, y), spin) = coin(i, icon, side, k, s);
                    let shrink = 1.0 - 0.3 * (s / 0.6).min(1.0);
                    at.push((HOME_MS + j as f32 * 15.0, v2(x, y)));
                    wide.push((HOME_MS + j as f32 * 15.0, v2(spin * k * shrink, k * shrink)));
                }
                keys.vec2(shape, "Offset", &at)?;
                keys.vec2(shape, "Scale", &wide)?;
            }
            keys.scalar(&self.coins, "Opacity", &[(0.0, 0.0), (HOME_MS - 1.0, 0.0), (HOME_MS, 1.0), (HOME_MS + 350.0, 1.0), (total, 0.0)])?;
        }

        // A thrown ace stays on until its reveal, or for so long at most.
        let ms = match part {
            Part::Throw => (FLY_MS * pace + WAIT_MS) as u32,
            Part::Land => (span.1 * pace + LAND_WAIT_MS) as u32,
            _ => ((span.1 - span.0) * pace) as u32,
        };
        unsafe {
            let _ = KillTimer(Some(self.hwnd), self.timer);
            self.timer = self.timer.wrapping_add(1).max(1);
            if SetTimer(Some(self.hwnd), self.timer, ms + 30, None) != 0 {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, self.timer as isize);
                SetWindowPos(self.hwnd, Some(HWND_TOPMOST), view.left, view.top, view.width(), view.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
            }
        }
        Ok(())
    }

    /// The card along `path`: where, how turned and sized, which side up.
    fn card_along(&self, keys: &Keys, path: &[(f32, Pose)], (w, h): (f32, f32)) -> Result<()> {
        let mut last = path.last().map(|p| p.1);
        if let Some(l) = &mut last {
            l.opacity = 0.0;
        }
        let tail = last.map(|l| (keys.total, l));
        let all: Vec<(f32, Pose)> = keys.clip(&path.iter().copied().chain(tail).collect::<Vec<_>>());
        let at = |f: &dyn Fn(Pose) -> f32| all.iter().map(|(t, p)| (*t, f(*p))).collect::<Vec<_>>();
        keys.scalar(&self.card, "Opacity", &at(&|p| p.opacity))?;
        keys.scalar(&self.card, "RotationAngleInDegrees", &at(&|p| p.turn))?;
        let offset = keys.c.CreateVector3KeyFrameAnimation()?;
        let scale = keys.c.CreateVector3KeyFrameAnimation()?;
        offset.SetDuration(keys.duration())?;
        scale.SetDuration(keys.duration())?;
        for (t, p) in &all {
            let u = keys.at(*t);
            offset.InsertKeyFrameWithEasingFunction(u, Vector3 { x: p.x - w / 2.0, y: p.y - h / 2.0, z: 0.0 }, &keys.linear)?;
            scale.InsertKeyFrameWithEasingFunction(u, Vector3 { x: p.scale * p.width(), y: p.scale, z: 1.0 }, &keys.linear)?;
        }
        self.card.StartAnimation(&windows::core::HSTRING::from("Offset"), &offset)?;
        self.card.StartAnimation(&windows::core::HSTRING::from("Scale"), &scale)?;
        keys.scalar(&self.front, "Opacity", &at(&|p| if p.face_up() { 1.0 } else { 0.0 }))?;
        keys.scalar(&self.back, "Opacity", &at(&|p| if p.face_up() { 0.0 } else { 1.0 }))
    }
}

impl Drop for Casino {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thrown_ace_is_big_on_a_big_window_and_fits_a_small_one() {
        // A 1600 × 1000 window at 150 %: the full size.
        assert_eq!(show_scale(1.5, 1.0, 1600.0, 1000.0), SHOW * 1.5);
        // A small window: the ace fits inside it.
        let s = show_scale(1.0, 0.7, 300.0, 200.0);
        assert!(H * s <= 200.0 * SHOW_TALL && W * s <= 300.0 * SHOW_WIDE);
        // Never smaller than the card dealt at the icon.
        assert_eq!(show_scale(1.0, 1.0, 60.0, 60.0), 1.0);
    }

    #[test]
    fn the_ace_is_thrown_lands_face_down_and_turns_face_up_with_a_pop() {
        let path = deal((600.0, 1000.0), (600.0, 400.0), Side::Bottom, false, 1.0, 0.3, 1.5);
        assert!(!path[0].1.face_up());
        let landed = path.iter().find(|(t, _)| *t >= FLY_MS).unwrap().1;
        assert_eq!((landed.x, landed.y), (600.0, 400.0));
        assert!(!landed.face_up());
        let shown = path.iter().find(|(t, _)| *t >= REVEAL_MS - 10.0).unwrap().1;
        assert!(shown.face_up());
        let peak = path.iter().map(|(_, p)| p.scale).fold(0.0, f32::max);
        assert!(peak > 1.08);
        // It curves: off the straight line half way.
        let mid = path.iter().find(|(t, _)| *t >= FLY_MS / 4.0).unwrap().1;
        assert!(mid.x < 590.0);
        assert!(path.last().unwrap().1.opacity < 0.01);
    }

    #[test]
    fn off_a_fan_the_ace_starts_face_up() {
        assert!(deal((0.0, 0.0), (100.0, 100.0), Side::Bottom, true, 1.0, 0.3, 1.5)[0].1.face_up());
    }

    #[test]
    fn the_ace_turns_face_down_and_goes_home_faster_and_faster() {
        let path = take_back((600.0, 400.0), (600.0, 1000.0), Side::Bottom, 1.0, 0.3);
        let before = path.iter().find(|(t, _)| *t >= FOLD_MS + 40.0).unwrap().1;
        assert!(before.face_up() && before.opacity > 0.9);
        let turned = path.iter().find(|(t, _)| *t >= TURN_TO).unwrap().1;
        assert!(!turned.face_up());
        let home = path.iter().find(|(t, _)| *t >= HOME_MS).unwrap().1;
        assert!((home.x - 600.0).abs() < 1.0 && (home.y - 1000.0).abs() < 1.0 && home.scale < 0.5);
        let flight: Vec<f32> = path.iter().filter(|(t, _)| *t >= TURN_TO && *t <= HOME_MS).map(|(_, p)| p.y).collect();
        let steps: Vec<f32> = flight.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(steps.windows(2).all(|s| s[1] >= s[0] - 0.5), "{steps:?}");
    }

    #[test]
    fn the_frame_springs_out_to_the_window_and_folds_back() {
        let card = Rect { x: 560.0, y: 340.0, w: 68.0, h: 92.0 };
        let win = Rect { x: 200.0, y: 100.0, w: 800.0, h: 600.0 };
        let out = frame_out(card, win);
        assert_eq!(out[0].1, card);
        assert_eq!(out.last().unwrap().1, win);
        assert!(out.iter().any(|(_, r)| r.w > win.w + 4.0), "overshoots");
        let back = frame_in(win, card);
        assert_eq!((back[0].1, back.last().unwrap().1), (win, card));
    }

    #[test]
    fn coins_fly_into_the_screen_and_fall_back() {
        let icon = (600.0, 1000.0);
        let (top, _) = coin(5, icon, Side::Bottom, 1.0, 0.38);
        let (late, _) = coin(5, icon, Side::Bottom, 1.0, 0.6);
        assert!(top.1 < icon.1 - 60.0 && late.1 > top.1, "rises, then falls: {top:?} {late:?}");
        let (left, _) = coin(0, icon, Side::Bottom, 1.0, 0.2);
        let (right, _) = coin(COINS - 1, icon, Side::Bottom, 1.0, 0.2);
        assert!(left.0 < icon.0 && right.0 > icon.0);
        let (from_left, _) = coin(5, icon, Side::Left, 1.0, 0.1);
        assert!(from_left.0 > icon.0);
        assert_eq!(fan_top(icon, Side::Bottom, 1.0), (600.0, 939.0));
    }
}
