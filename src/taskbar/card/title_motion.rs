//! Casino confirmation for native open, minimize, maximize/restore and close.
//! Windows already made the change. These compositor-only cues never replay
//! a captured window, alter its hit targets, or keep it open for the effect.

use std::cell::RefCell;
use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicU64, Ordering},
};
use windows::Foundation::{AsyncStatus, Numerics::Vector3, TypedEventHandler};
use windows::UI::Composition::{
    CompositionBatchTypes, CompositionRoundedRectangleGeometry, CompositionScopedBatch, CompositionSpriteShape, ContainerVisual, Desktop::DesktopWindowTarget, ShapeVisual,
    SpriteVisual,
};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GWLP_USERDATA, HWND_TOPMOST, KillTimer, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
};
use windows::core::{HSTRING, Interface, Result};

use super::{
    Side,
    deck::{H, W, card_surface, arcade_brush, PRINT_GOLD},
    glide::{Keys, Rect, bounds, color, inward, out_cubic, v2},
    make_overlay,
};
use crate::{
    config::{Rgba, Theme},
    layout::{RectF, RectI},
    render::device::RenderDevice,
    ui::painter::TextCache,
};

#[cfg(test)]
use crate::ui::painter::Painter;
#[cfg(test)]
use super::deck::{paint_ace,paint_back};

mod close_turnover;
mod local_open;
mod window_morph;
mod three_card;

/// Actual local renderer envelope, also used by native viewport receipts.
pub(super) fn snap_local_view(dock:RectI,screen:RectI,side:Side,dpi:f32,opening:bool)->Option<RectI>{
    three_card::local_layout(dock,screen,side,dpi,opening).map(|(view,_)|view)
}
use close_turnover::CLOSE_MS;
use window_morph::{ANCHOR_MS, Direction, MORPH_MS, OPEN_DEAL_MS, OPEN_MS, PRELUDE_FADE_MS, PRELUDE_MS, Silhouette, Turnover};
#[cfg(test)]
use window_morph::{PRELUDE_DEAL_MS, PRELUDE_MORPH_MS};

const GOLD: Rgba = PRINT_GOLD;
const SHADOW: Rgba = Rgba(104, 70, 23, 255);
const PALE: Rgba = Rgba(255, 246, 213, 255);
#[cfg(test)]
const HEART: Rgba = Rgba(119, 47, 67, 255);
const COIN_GOLD: Rgba = Rgba(240, 199, 94, 255);
const COIN_RIM: Rgba = Rgba(184, 134, 43, 255);
const COIN_RADIUS: f32 = 6.7;
const COIN_CENTRE: f32 = 10.0;
const COIN_CLEAR: f32 = 8.8;
const COINS: usize = 6;
const SPARKS: usize = 4;
const MIN_MS: f32 = 900.0;
const HOME_MS: f32 = 520.0;

/// Deadline only discards a missing/late completion; never fires an impact.
pub(super) fn landing_timeout(pace: f32) -> u64 {
    (HOME_MS * pace).ceil() as u64 + 150
}
const RESIZE_MS: f32 = 450.0;
const SETTLE_MS: f32 = 300.0;
const PRELUDE_COMMIT_ALLOWANCE_MS: u64 = 82;
const STALE_PLATE_MS: u32 = 1160;

fn handoff_fade_ms(pace:f32)->u32 { super::visual_ms(PRELUDE_FADE_MS,pace) }
const PREPARING: u8 = 0;
const ANIMATED: u8 = 1;
const CANCELLED: u8 = 2;

#[derive(Clone, Copy)]
pub(super) enum Motion {
    // Windows animates the original window; this is only a local acknowledgment.
    Minimize { dock: RectI, side: Side },
    // Historical private geometry fixture only; production warm restore
    // cannot even construct a source-frame motion.
    #[cfg(test)]
    Open { to: RectI, dock: RectI, side: Side },
    Resize { from: RectI, to: RectI },
    Close { from: RectI },
}

impl Motion {
    fn total(self) -> f32 {
        match self {
            Self::Minimize { .. } => three_card::MIN_SETTLE_MS,
            #[cfg(test)]
            Self::Open { .. } => three_card::OPEN_MS,
            Self::Resize { .. } => RESIZE_MS,
            Self::Close { .. } => CLOSE_MS,
        }
    }

    fn viewport(self, screens: RectI, dpi: f32) -> RectI {
        let (from, to, pad) = match self {
            Self::Minimize { dock, side } => return snap_local_view(dock,screens,side,dpi,false).unwrap_or_default(),
            #[cfg(test)]
            Self::Open { to, dock, .. } => (to, dock, (53.0 * dpi).ceil() as i32),
            Self::Resize { from, to } => (from, to, 0),
            // The local discard is clipped to the original frame.
            Self::Close { from } => (from, from, 0),
        };
        bounds(from, to, screens, pad)
    }
}

fn at(a: f32, b: f32, t: f32) -> f32 {
    ((t - a) / (b - a)).clamp(0.0, 1.0)
}

fn smooth(a: f32, b: f32, t: f32) -> f32 {
    let u = at(a, b, t);
    u * u * (3.0 - 2.0 * u)
}

fn lerp(a: f32, b: f32, u: f32) -> f32 {
    a + (b - a) * u
}

fn samples<const N: usize>(total: f32) -> [f32; N] {
    std::array::from_fn(|i| total * i as f32 / (N - 1) as f32)
}

fn around((x, y): (f32, f32), w: f32, h: f32) -> Rect {
    Rect { x: x - w * 0.5, y: y - h * 0.5, w, h }
}

fn card_scale(frame: Rect, dpi: f32) -> f32 {
    (3.0 * dpi).min(0.43 * frame.w / W).min(0.50 * frame.h / H)
}

fn dock_card_scale(cell: Rect, scale: f32) -> f32 {
    (cell.w.min(cell.h) * 0.49 / H).min(scale * 0.7)
}

fn min_pose(frame: Rect, cell: Rect, side: Side, dpi: f32, t: f32) -> Pose {
    let s = card_scale(frame, dpi);
    if t <= MORPH_MS {
        return Direction::Collapse.card(frame, s, dpi, t);
    }
    let (x, y) = frame.centre();
    let (end_x, end_y) = cell.centre();
    let (ix, iy) = inward(side);
    let b = (45.0 * dpi).min((end_x - x).hypot(end_y - y) * 0.16);
    // Give the last few pixels a clean pull into the icon instead of
    // easing to a near-stop just before the impact.
    let tail = at(HOME_MS - 68.0, HOME_MS, t);
    let u = smooth(MORPH_MS, HOME_MS, t) - 0.064 * tail * (1.0 - tail);
    let wind = if (HOME_MS - 115.0..HOME_MS - 39.0).contains(&t) { (std::f32::consts::PI * at(HOME_MS - 115.0, HOME_MS - 39.0, t)).sin().powi(2) } else { 0.0 };
    let anticipate = (7.0 * dpi).min(cell.w.min(cell.h) * 0.18) * wind;
    let pinch = smooth(HOME_MS - 47.0, HOME_MS - 7.0, t);
    let across = 1.0 + 0.34 * pinch;
    let inward = 1.0 - 0.69 * pinch;
    let stretch = if ix == 0.0 { (across, inward) } else { (inward, across) };
    let arc = 4.0 * u * (1.0 - u) * b;
    let end_scale = dock_card_scale(cell, s);
    Pose {
        centre: (lerp(x, end_x, u) + (ix - iy) * arc + ix * anticipate, lerp(y, end_y, u) + (iy + ix) * arc + iy * anticipate),
        scale: lerp(s, end_scale, u),
        stretch,
        angle: -18.0 * (std::f32::consts::PI * u).sin() + 11.0 * wind,
        flip: 0.0,
        opacity: 1.0 - smooth(HOME_MS - 18.0, HOME_MS, t),
    }
}

fn open_pose(frame: Rect, cell: Rect, side: Side, dpi: f32, t: f32) -> Pose {
    deal_pose(frame, cell, side, dpi, t, Direction::Expand)
}

fn deal_pose(frame: Rect, cell: Rect, side: Side, dpi: f32, t: f32, direction: Direction) -> Pose {
    let s = card_scale(frame, dpi);
    let deposit = direction.start();
    if t >= deposit {
        return direction.card(frame, s, dpi, t);
    }
    let staged = direction.staged();
    let start = cell.centre();
    let end = frame.centre();
    let (ix, iy) = inward(side);
    let u = smooth(if staged { ANCHOR_MS } else { 0.0 }, deposit, t);
    let span = (37.0 * dpi).min((end.0 - start.0).hypot(end.1 - start.1) * 0.13);
    let bend = 4.0 * u * (1.0 - u) * span;
    Pose {
        centre: (lerp(start.0, end.0, u) + (ix + iy) * bend, lerp(start.1, end.1, u) + (iy - ix) * bend),
        scale: lerp(dock_card_scale(cell, s), s, u),
        stretch: (1.0, 1.0),
        angle: 14.0 * (std::f32::consts::PI * u).sin(),
        flip: 0.0,
        opacity: if staged { 1.0 } else { smooth(0.0, 37.0, t) },
    }
}

fn open_path(frame: Rect, cell: Rect, side: Side, dpi: f32) -> Vec<(f32, Pose)> {
    samples::<16>(OPEN_DEAL_MS)
        .into_iter()
        .chain(samples::<19>(MORPH_MS).into_iter().skip(1).map(|t| t + OPEN_DEAL_MS))
        .map(|t| (t, open_pose(frame, cell, side, dpi, t)))
        .collect()
}

// Chip Slam: time in ms, distances in dock-relative pixels. Each coin has
// constant downward acceleration on two arcs. The second starts at the
// inner lip of the dock, not atop a neighboring launcher.
#[derive(Clone, Copy)]
struct SlamCoin {
    delay: f32,
    flight: f32,
    lift: f32,
    lane: f32,
    rebound: f32,
    roll: f32,
}

const SLAM: [SlamCoin; COINS] = [
    SlamCoin { delay: 0.0, flight: 209.0, lift: 38.0, lane: -56.0, rebound: 9.0, roll: 0.32 },
    SlamCoin { delay: 13.0, flight: 231.0, lift: 57.0, lane: -35.0, rebound: 12.0, roll: 1.31 },
    SlamCoin { delay: 18.0, flight: 251.0, lift: 74.0, lane: -13.0, rebound: 9.0, roll: 2.14 },
    SlamCoin { delay: 8.0, flight: 235.0, lift: 61.0, lane: 17.0, rebound: 11.0, roll: 3.19 },
    SlamCoin { delay: 21.0, flight: 216.0, lift: 47.0, lane: 38.0, rebound: 8.0, roll: 4.03 },
    SlamCoin { delay: 11.0, flight: 197.0, lift: 34.0, lane: 55.0, rebound: 10.0, roll: 5.01 },
];
const REBOUND_MS: f32 = 96.0;

#[derive(Clone, Copy)]
struct SlamPose {
    centre: (f32, f32),
    scale: (f32, f32),
    angle: f32,
    opacity: f32,
}

fn coin_pose(i: usize, cell: Rect, side: Side, limits: Rect, t: f32) -> SlamPose {
    let c = SLAM[i];
    let (cx, cy) = cell.centre();
    let (ix, iy) = inward(side);
    let cross = if ix == 0.0 { cell.h } else { cell.w };
    let k = (cell.w.min(cell.h) / 42.0).clamp(0.55, 4.0);
    let lip = cross * 0.5 + COIN_CLEAR * k + 1.0;
    let since = (t - HOME_MS - c.delay).max(0.0);
    let u = at(0.0, c.flight, since);
    let bounce = at(c.flight, c.flight + REBOUND_MS, since);
    let arc = |p: f32| 4.0 * p * (1.0 - p);
    let height = lip * u + k * (c.lift * arc(u) + c.rebound * arc(bounce));
    let lateral = c.lane * k * (0.25 * u + 0.75 * out_cubic(u) + 0.11 * bounce);
    let weight = [0.92, 1.08, 1.12, 1.05, 0.96, 0.91][i];
    let scale = k * weight * lerp(0.73, 1.0, out_cubic(at(0.0, 63.0, since))) * lerp(1.0, 0.78, bounce);
    let spin = (c.roll + since * (0.019 + i as f32 * 0.0024)).cos().abs();
    let edge = 0.24 + 0.76 * spin;
    let centre = if since == 0.0 { (cx, cy) } else { fit_dock_effect((cx + ix * height - iy * lateral, cy + iy * height + ix * lateral), limits, COIN_CLEAR * scale) };
    SlamPose {
        centre,
        scale: (scale * edge, scale),
        angle: -40.0 + 16.0 * i as f32 + 26.0 * (since * 0.013 + i as f32).sin(),
        opacity: smooth(0.0, 24.0, since) * (1.0 - smooth(c.flight + 54.0, c.flight + REBOUND_MS, since)),
    }
}

fn min_path(frame: Rect, cell: Rect, side: Side, dpi: f32) -> Vec<(f32, Pose)> {
    // Pin the squash and actual docking to exact compositor key times.
    let flight = samples::<22>(HOME_MS - MORPH_MS).into_iter().skip(1).map(|t| t + MORPH_MS);
    let mut path: Vec<_> = samples::<19>(MORPH_MS)
        .into_iter()
        .chain(flight)
        .chain([HOME_MS - 115.0, HOME_MS - 77.0, HOME_MS - 47.0, HOME_MS - 23.0, HOME_MS - 7.0, MIN_MS])
        .map(|t| (t, min_pose(frame, cell, side, dpi, t)))
        .collect();
    path.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    path
}

fn fit_dock_effect((x, y): (f32, f32), limits: Rect, pad: f32) -> (f32, f32) {
    let clamp = |v: f32, start: f32, span: f32| {
        let pad = pad.min(span * 0.5);
        v.clamp(start + pad, start + (span - pad))
    };
    (clamp(x, limits.x, limits.w), clamp(y, limits.y, limits.h))
}

fn icon_pulse(cell: Rect, side: Side, t: f32) -> (Rect, f32) {
    let (x, y) = cell.centre();
    let (ix, iy) = inward(side);
    let s = cell.w.min(cell.h);
    let centre = (x + 0.16 * s * ix, y + 0.16 * s * iy);
    let u = out_cubic(at(HOME_MS, HOME_MS + 124.0, t));
    let span = s * lerp(0.36, 0.85, u);
    let depth = s * lerp(0.17, 0.50, u);
    let a = smooth(HOME_MS, HOME_MS + 19.0, t) * (1.0 - smooth(HOME_MS + 38.0, HOME_MS + 137.0, t));
    (if ix == 0.0 { around(centre, span, depth) } else { around(centre, depth, span) }, a)
}

fn icon_flash(cell: Rect, side: Side, t: f32) -> (Rect, f32) {
    let (x, y) = cell.centre();
    let (ix, iy) = inward(side);
    let s = cell.w.min(cell.h);
    let centre = (x + 0.12 * s * ix, y + 0.12 * s * iy);
    let d = s * lerp(0.11, 0.29, out_cubic(at(HOME_MS, HOME_MS + 38.0, t)));
    let a = smooth(HOME_MS, HOME_MS + 14.0, t) * (1.0 - smooth(HOME_MS + 18.0, HOME_MS + 67.0, t));
    (around(centre, d, d), a)
}

fn spark_pose(i: usize, cell: Rect, side: Side, limits: Rect, t: f32) -> (CoinPose, f32) {
    let (ix, iy) = inward(side);
    let (sin, cos) = [-64.0_f32, -22.0, 26.0, 60.0][i].to_radians().sin_cos();
    let (dx, dy) = (ix * cos - iy * sin, iy * cos + ix * sin);
    let (cx, cy) = cell.centre();
    let s = cell.w.min(cell.h);
    let u = at(HOME_MS, HOME_MS + 139.0, t);
    let drift = s * (0.14 + [0.54, 0.76, 0.69, 0.57][i] * out_cubic(u));
    let k = (s / 42.0).clamp(0.55, 4.0);
    let scale = (k * lerp(1.05, 0.32, u), k * lerp(1.0, 0.45, u));
    let centre = fit_dock_effect((cx + s * 0.14 * ix + dx * drift, cy + s * 0.14 * iy + dy * drift), limits, 4.8 * scale.0);
    (CoinPose { centre, scale }, dy.atan2(dx).to_degrees())
}

fn spark_opacity(t: f32) -> f32 {
    smooth(HOME_MS, HOME_MS + 22.0, t) * (1.0 - smooth(HOME_MS + 36.0, HOME_MS + 139.0, t))
}

#[derive(Clone, Copy)]
struct CoinPose {
    centre: (f32, f32),
    scale: (f32, f32),
}

// A minimize flight may span two displays; its coins belong to the
// destination display rather than the bounding box of that flight.
fn coin_view(dock: RectI, view: RectI) -> Rect {
    let rect = RECT { left: dock.left, top: dock.top, right: dock.right, bottom: dock.bottom };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mon = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
    let local = if unsafe { GetMonitorInfoW(mon, &mut info) }.as_bool() {
        let r = info.rcMonitor;
        Rect::of(RectI { left: r.left.max(view.left), top: r.top.max(view.top), right: r.right.min(view.right), bottom: r.bottom.min(view.bottom) }, view)
    } else {
        Rect::of(view, view)
    };
    if valid(local) { local } else { Rect::of(view, view) }
}

fn resize_outline(from: Rect, to: Rect, t: f32) -> Rect {
    Rect::mix(from, to, out_cubic(t / SETTLE_MS))
}

#[derive(Clone, Copy)]
struct Pose {
    centre: (f32, f32),
    scale: f32,
    stretch: (f32, f32),
    angle: f32,
    flip: f32,
    opacity: f32,
}

impl Pose {
    fn face_width(self) -> f32 {
        (std::f32::consts::PI * self.flip).cos()
    }
}

#[cfg(test)]
fn paint_title_ace(p: &mut Painter) {
    paint_ace(p, HEART);
}

#[cfg(test)]
fn paint_title_back(p: &mut Painter) {
    paint_back(p);
}

struct Textures {
    // Keep the drawing surfaces alive for as long as the sprites use them.
    _front: windows::UI::Composition::CompositionDrawingSurface,
    _back: windows::UI::Composition::CompositionDrawingSurface,
}

/// Readiness acknowledges a compositor commit and completed animation
/// tracks; neither event claims physical monitor scanout.
pub(super) struct ReopenToken {
    signal: Arc<AtomicU8>,
    commit: Box<dyn Fn() -> Result<AsyncStatus>>,
    wait_ms: u64,
    expires_at: u64,
    pace: f32,
}

impl ReopenToken {
    pub(super) fn ready(&self) -> bool {
        self.live() && self.signal.load(Ordering::Acquire) == ANIMATED && (self.commit)().is_ok_and(|s| s == AsyncStatus::Completed)
    }

    pub(super) fn failed(&self) -> bool {
        !self.live() || self.signal.load(Ordering::Acquire) == CANCELLED || !matches!((self.commit)(), Ok(AsyncStatus::Started | AsyncStatus::Completed))
    }

    fn live(&self) -> bool {
        (unsafe { GetTickCount64() }) < self.expires_at
    }

    pub(super) fn timeout_ms(&self) -> u64 {
        self.wait_ms
    }
}

/// Owned by a single presented minimize lane. Replacing/hiding that lane
/// drops the marker; a late completion cannot wake a new landing.
struct LandingBatch {
    stamp: Arc<AtomicU64>,
    batch: CompositionScopedBatch,
    subscription: i64,
}

impl Drop for LandingBatch {
    fn drop(&mut self) {
        let _ = self.batch.RemoveCompleted(self.subscription);
    }
}

struct PreparedPlate {
    signal: Arc<AtomicU8>,
    batch: CompositionScopedBatch,
    subscription: i64,
    frame: RectI,
}

impl Drop for PreparedPlate {
    fn drop(&mut self) {
        self.signal.store(CANCELLED, Ordering::Release);
        let _ = self.batch.RemoveCompleted(self.subscription);
    }
}

fn within_handoff(frame: RectI, actual: RectI) -> bool {
    // An opaque plate is safe only over its exact confirmed destination.
    // If Windows moved, resized or snapped the app, get out of its way.
    frame == actual && actual.width() > 0 && actual.height() > 0
}

fn prepare_direction(frame: RectI) -> Direction {
    let rect = RECT { left: frame.left, top: frame.top, right: frame.right, bottom: frame.bottom };
    let mon = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(mon, &mut info) }.as_bool() {
        let r = info.rcWork;
        if frame == (RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom }) {
            return Direction::PrepareSquare;
        }
    }
    Direction::Prepare
}

pub(super) struct TitleMotion {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    corners: ShapeVisual,
    arms: [CompositionRoundedRectangleGeometry; 8],
    glint: SpriteVisual,
    dock_flash: ShapeVisual,
    dock_rim: CompositionRoundedRectangleGeometry,
    dock_glint: ShapeVisual,
    dock_glint_shape: CompositionSpriteShape,
    spark_flash: ShapeVisual,
    sparks: [CompositionSpriteShape; SPARKS],
    coin_flash: ContainerVisual,
    coins: [ShapeVisual; COINS],
    silhouette: Silhouette,
    three: three_card::Morph,
    #[cfg(test)]
    morph_snapshot: RefCell<Option<(RectI,Option<RectI>,bool,u64)>>,
    close_shell: close_turnover::Shell,
    turnover: Turnover,
    card: ContainerVisual,
    front: SpriteVisual,
    back: SpriteVisual,
    textures: Option<Textures>,
    arcade: bool,
    prepared: RefCell<Option<PreparedPlate>>,
    landing: RefCell<Option<LandingBatch>>,
    timer: usize,
}

impl TitleMotion {
    pub(super) fn new(dev: &RenderDevice) -> Result<Self> {
        let (hwnd, target, root) = make_overlay(dev)?;
        let c = &dev.compositor;
        let built = (|| {
            let children = root.Children()?;
            let corners = c.CreateShapeVisual()?;
            let gold = c.CreateColorBrushWithColor(color(GOLD, 255))?;
            let edge = c.CreateColorBrushWithColor(color(SHADOW, 220))?;
            let mut arms = Vec::with_capacity(8);
            let shapes = corners.Shapes()?;
            for _ in 0..8 {
                let g = c.CreateRoundedRectangleGeometry()?;
                let s = c.CreateSpriteShapeWithGeometry(&g)?;
                s.SetFillBrush(&gold)?;
                s.SetStrokeBrush(&edge)?;
                s.SetStrokeThickness(0.9)?;
                shapes.Append(&s)?;
                arms.push(g);
            }
            let arms: [_; 8] = arms.try_into().unwrap_or_else(|_| unreachable!("eight corner arms"));
            children.InsertAtTop(&corners)?;

            let glint = c.CreateSpriteVisual()?;
            glint.SetBrush(&c.CreateColorBrushWithColor(color(PALE, 255))?)?;
            glint.SetRotationAngleInDegrees(45.0)?;
            children.InsertAtTop(&glint)?;

            let dock_flash = c.CreateShapeVisual()?;
            let dock_rim = c.CreateRoundedRectangleGeometry()?;
            let dock_shapes = dock_flash.Shapes()?;
            let outline = c.CreateSpriteShapeWithGeometry(&dock_rim)?;
            outline.SetStrokeBrush(&edge)?;
            outline.SetStrokeThickness(3.3)?;
            dock_shapes.Append(&outline)?;
            let rim = c.CreateSpriteShapeWithGeometry(&dock_rim)?;
            let flash_gold = c.CreateColorBrushWithColor(color(PALE, 255))?;
            rim.SetStrokeBrush(&flash_gold)?;
            rim.SetStrokeThickness(1.65)?;
            dock_shapes.Append(&rim)?;
            children.InsertAtTop(&dock_flash)?;

            let dock_glint = c.CreateShapeVisual()?;
            let square = c.CreateRoundedRectangleGeometry()?;
            square.SetSize(v2(2.0, 2.0))?;
            square.SetOffset(v2(-1.0, -1.0))?;
            let dock_glint_shape = c.CreateSpriteShapeWithGeometry(&square)?;
            dock_glint_shape.SetFillBrush(&flash_gold)?;
            dock_glint_shape.SetRotationAngleInDegrees(45.0)?;
            dock_glint.Shapes()?.Append(&dock_glint_shape)?;
            children.InsertAtTop(&dock_glint)?;

            let spark_flash = c.CreateShapeVisual()?;
            let spark_shapes = spark_flash.Shapes()?;
            let mut sparks = Vec::with_capacity(SPARKS);
            for _ in 0..SPARKS {
                let streak = c.CreateRoundedRectangleGeometry()?;
                streak.SetSize(v2(8.0, 1.6))?;
                streak.SetOffset(v2(-4.0, -0.8))?;
                streak.SetCornerRadius(v2(0.8, 0.8))?;
                let shape = c.CreateSpriteShapeWithGeometry(&streak)?;
                shape.SetFillBrush(&flash_gold)?;
                shape.SetStrokeBrush(&edge)?;
                shape.SetStrokeThickness(0.6)?;
                spark_shapes.Append(&shape)?;
                sparks.push(shape);
            }
            let sparks = sparks.try_into().unwrap_or_else(|_| unreachable!("fixed four sparks"));
            children.InsertAtTop(&spark_flash)?;

            // Separate fixed-size vector coins preserve individual spins
            // and fades, with no frame-by-frame painting or drawing surfaces.
            let coin_flash = c.CreateContainerVisual()?;
            let coin_children = coin_flash.Children()?;
            let mint = c.CreateColorBrushWithColor(color(COIN_GOLD, 255))?;
            let bronze = c.CreateColorBrushWithColor(color(COIN_RIM, 255))?;
            let mut coins = Vec::with_capacity(COINS);
            for _ in 0..COINS {
                let visual = c.CreateShapeVisual()?;
                let z = COIN_CENTRE;
                visual.SetSize(v2(z * 2.0, z * 2.0))?;
                visual.SetCenterPoint(Vector3 { x: z, y: z, z: 0.0 })?;
                let shapes = visual.Shapes()?;
                let disk = |x: f32, y: f32, r: f32| -> Result<_> {
                    let ell = c.CreateEllipseGeometry()?;
                    ell.SetCenter(v2(x, y))?;
                    ell.SetRadius(v2(r, r))?;
                    c.CreateSpriteShapeWithGeometry(&ell)
                };
                let edge_disk = disk(z + 1.35, z + 0.65, COIN_RADIUS)?;
                edge_disk.SetFillBrush(&edge)?;
                edge_disk.SetStrokeBrush(&bronze)?;
                edge_disk.SetStrokeThickness(1.15)?;
                shapes.Append(&edge_disk)?;

                let face = disk(z, z, COIN_RADIUS - 0.25)?;
                face.SetFillBrush(&mint)?;
                face.SetStrokeBrush(&bronze)?;
                face.SetStrokeThickness(1.1)?;
                shapes.Append(&face)?;

                let stamp = disk(z, z, COIN_RADIUS * 0.67)?;
                stamp.SetStrokeBrush(&flash_gold)?;
                stamp.SetStrokeThickness(0.75)?;
                shapes.Append(&stamp)?;

                let gem = c.CreateRoundedRectangleGeometry()?;
                gem.SetSize(v2(3.05, 3.05))?;
                gem.SetOffset(v2(z - 1.525, z - 1.525))?;
                let emblem = c.CreateSpriteShapeWithGeometry(&gem)?;
                emblem.SetCenterPoint(v2(z, z))?;
                emblem.SetRotationAngleInDegrees(45.0)?;
                emblem.SetFillBrush(&flash_gold)?;
                emblem.SetStrokeBrush(&bronze)?;
                emblem.SetStrokeThickness(0.7)?;
                shapes.Append(&emblem)?;

                let glimmer = disk(z - 2.1, z - 4.3, 0.82)?;
                glimmer.SetFillBrush(&flash_gold)?;
                shapes.Append(&glimmer)?;
                coin_children.InsertAtTop(&visual)?;
                coins.push(visual);
            }
            let coins = coins.try_into().unwrap_or_else(|_| unreachable!("fixed six coins"));
            children.InsertAtTop(&coin_flash)?;

            let silhouette = Silhouette::new(c, &root)?;
            let close_shell = close_turnover::Shell::new(c, &root)?;
            let card = c.CreateContainerVisual()?;
            let back = c.CreateSpriteVisual()?;
            let front = c.CreateSpriteVisual()?;
            let faces = card.Children()?;
            faces.InsertAtTop(&back)?;
            faces.InsertAtTop(&front)?;
            children.InsertAtTop(&card)?;
            let turnover = Turnover::new(c, &root)?;
            let three=three_card::Morph::new(c,&root)?;
            Ok(Self {
                hwnd,
                _target: target,
                root,
                corners,
                arms,
                glint,
                dock_flash,
                dock_rim,
                dock_glint,
                dock_glint_shape,
                spark_flash,
                sparks,
                coin_flash,
                coins,
                silhouette,
                three,
                #[cfg(test)]
                morph_snapshot: RefCell::new(None),
                close_shell,
                turnover,
                card,
                front,
                back,
                textures: None,
                arcade: true,
                prepared: RefCell::new(None),
                landing: RefCell::new(None),
                timer: 0,
            })
        })();
        if built.is_err() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        built
    }

    pub(super) fn landing(&self) -> Option<std::sync::Weak<AtomicU64>> {
        self.landing.borrow().as_ref().map(|l| Arc::downgrade(&l.stamp))
    }

    pub(super) fn set_arcade(&mut self,arcade:bool) {
        if self.arcade!=arcade {
            self.hide();
            self.textures=None;
            self.three.set_arcade(arcade);
            self.arcade=arcade;
        }
    }

    pub(super) fn hide(&self) {
        drop(self.landing.borrow_mut().take());
        drop(self.prepared.borrow_mut().take());
        let _ = self.turnover.hide();
        self.three.hide();
        #[cfg(test)]
        self.morph_snapshot.borrow_mut().take();
        unsafe {
            if self.timer != 0 {
                let _ = KillTimer(Some(self.hwnd), self.timer);
            }
            let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub(super) fn overlay_hwnd(&self) -> HWND {
        self.hwnd
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn play(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme, action: Motion, screens: RectI, dpi: f32, pace: f32) -> Result<()> {
        self.play_ranked(dev, text, theme, action, screens, dpi, pace, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn play_ranked(
        &mut self,
        dev: &RenderDevice,
        text: &TextCache,
        theme: &Theme,
        action: Motion,
        screens: RectI,
        dpi: f32,
        pace: f32,
        upper: Option<HWND>,
    ) -> Result<()> {
        self.hide();
        match action {
            #[cfg(test)]
            Motion::Open{dock,side,..} => return self.play_morph(dev,text,theme,dock,side,screens,dpi,pace,true,upper),
            Motion::Minimize{dock,side} => return self.play_morph(dev,text,theme,dock,side,screens,dpi,pace,false,upper),
            _ => {}
        }
        // The caller observes the accessibility policy; a zero pace still
        // cannot show a transition even if supplied accidentally.
        if !pace.is_finite() || pace <= 0.0 {
            return Ok(());
        }
        let pace = pace.clamp(0.25, 2.0);
        let dpi = if dpi.is_finite() { dpi.clamp(0.75, 5.0) } else { 1.0 };
        let view = action.viewport(screens, dpi);
        if view.width() <= 0 || view.height() <= 0 {
            return Ok(());
        }
        let size = v2(view.width() as f32, view.height() as f32);
        self.root.SetSize(size)?;
        self.corners.SetSize(size)?;
        self.dock_flash.SetSize(size)?;
        self.dock_glint.SetSize(size)?;
        self.spark_flash.SetSize(size)?;
        self.coin_flash.SetSize(size)?;

        let c = &dev.compositor;
        let total = action.total();
        let k = Keys { c, linear: c.CreateLinearEasingFunction()?.cast()?, total, pace, part: (0.0, total) };
        self.card.SetIsVisible(!matches!(action, Motion::Resize { .. }))?;
        self.glint.SetIsVisible(matches!(action, Motion::Resize { .. }))?;
        self.corners.SetIsVisible(matches!(action, Motion::Resize { .. }))?;
        self.silhouette.set_visible(false, size)?;
        self.close_shell.set_visible(matches!(action, Motion::Close { .. }))?;
        self.dock_flash.SetIsVisible(false)?;
        self.dock_glint.SetIsVisible(false)?;
        self.spark_flash.SetIsVisible(false)?;
        self.coin_flash.SetIsVisible(false)?;
        match action {
            Motion::Resize { from, to } => {
                let (from, to) = (Rect::of(from, view), Rect::of(to, view));
                if !valid(from) || !valid(to) || from == to {
                    return Ok(());
                }
                self.outline(
                    &k,
                    dpi,
                    from.w.min(to.w).min(from.h).min(to.h),
                    &samples::<19>(SETTLE_MS).map(|t| (t, resize_outline(from, to, t))),
                    &[(0.0, 0.28), (65.0, 1.0), (300.0, 1.0), (total, 0.0)],
                )?;
                self.resize_glint(&k, to, dpi)?;
            }
            Motion::Minimize{..} => unreachable!("three-card route above"),
            #[cfg(test)]
            Motion::Open{..} => unreachable!("three-card route above"),
            Motion::Close { from } => {
                let frame = Rect::of(from, view);
                if !valid(frame) {
                    return Ok(());
                }
                let tex = self.prepare_card(dev, text, theme, dpi)?;
                self.close_shell.play(&k, frame, size, dpi)?;
                self.card_with_turn(&k, tex, &close_turnover::path(frame, dpi), Some(&close_turnover::front_keys()))?;
            }
        }
        self.timer = self.timer.wrapping_add(1).max(1);
        unsafe {
            if SetTimer(Some(self.hwnd), self.timer, (total * pace).ceil() as u32 + 30, None) != 0 {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, self.timer as isize);
                let shown = SetWindowPos(self.hwnd, Some(upper.unwrap_or(HWND_TOPMOST)), view.left, view.top, view.width(), view.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW);
                if shown.is_err() {
                    self.hide();
                }
                shown?;
                // Three-card gather owns its quiet rim; no legacy wave.
            }
        }
        Ok(())
    }

    /// Snap Reveal and reverse gather. No source frame enters this path.
    #[allow(clippy::too_many_arguments)]
    fn play_morph(&mut self,dev:&RenderDevice,text:&TextCache,theme:&Theme,dock:RectI,side:Side,screens:RectI,dpi:f32,pace:f32,opening:bool,upper:Option<HWND>)->Result<()> {
        self.hide();
        if !pace.is_finite()||pace<=0.0||!crate::window::motion::enabled(){return Ok(());}
        let pace=pace.clamp(0.25,1.5);
        let dpi=if dpi.is_finite(){dpi.clamp(0.75,5.0)}else{1.0};
        let Some((view,unit))=three_card::local_layout(dock,screens,side,dpi,opening)else{return Ok(())};
        let cell=Rect::of(dock,view);
        if !valid(cell){return Ok(());}
        let size=v2(view.width() as f32,view.height() as f32);
        self.root.SetSize(size)?;
        self.card.SetIsVisible(false)?;
        self.corners.SetIsVisible(false)?;
        self.close_shell.set_visible(false)?;
        self.silhouette.set_visible(false,size)?;
        self.glint.SetIsVisible(false)?;
        self.dock_flash.SetIsVisible(false)?;
        self.dock_glint.SetIsVisible(false)?;
        self.spark_flash.SetIsVisible(false)?;
        self.coin_flash.SetIsVisible(false)?;
        let c=&dev.compositor;
        let total=if opening{three_card::OPEN_MS}else{three_card::MIN_SETTLE_MS};
        let k=Keys{c,linear:c.CreateLinearEasingFunction()?.cast()?,total,pace,part:(0.0,total)};
        self.three.play(&k,dev,text,theme,cell,side,dpi,unit,opening,Rect{x:0.0,y:0.0,w:size.x,h:size.y})?;
        #[cfg(test)]
        let at=unsafe{GetTickCount64()};
        let duration=super::visual_ms(total,pace)+30;
        if !self.arm_overlay(duration){self.hide();return Ok(());}
        let shown=unsafe{SetWindowPos(self.hwnd,Some(upper.unwrap_or(HWND_TOPMOST)),view.left,view.top,view.width(),view.height(),SWP_NOACTIVATE|SWP_SHOWWINDOW)};
        if shown.is_err(){self.hide();}
        shown?;
        #[cfg(test)]
        self.morph_snapshot.replace(Some((dock,None,opening,at.saturating_add(u64::from(duration)))));
        let _=c.RequestCommitAsync();
        Ok(())
    }

    /// Native restore already owns the window. Only the local deck animates.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn play_local_open(&mut self,dev:&RenderDevice,text:&TextCache,theme:&Theme,dock:RectI,screen:RectI,side:Side,dpi:f32,pace:f32)->Result<()> {
        self.play_morph(dev,text,theme,dock,side,screen,dpi,pace,true,None)
    }

    #[cfg(test)]
    pub(super) fn fixture_morph(&self)->Option<(RectI,Option<RectI>,bool,u32,u64)> {
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        let (anchor,frame,opening,until)=(*self.morph_snapshot.borrow())?;
        let now=unsafe{GetTickCount64()};
        if until<=now||!unsafe{IsWindowVisible(self.hwnd)}.as_bool(){return None;}
        Some((anchor,frame,opening,self.three.count()?,until-now))
    }

    /// Legacy geometry fixture only. Production never prepares a matte
    /// or waits for a rendering callback before a native restore.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_reopen(
        &mut self,
        dev: &RenderDevice,
        text: &TextCache,
        theme: &Theme,
        opening: Motion,
        screens: RectI,
        dpi: f32,
        pace: f32,
    ) -> Result<Option<ReopenToken>> {
        self.hide();
        let Motion::Open { to, dock, .. } = opening else { return Ok(None) };
        if !pace.is_finite() || pace <= 0.0 {
            return Ok(None);
        }
        let pace = pace.clamp(0.25, 1.5);
        let dpi = if dpi.is_finite() { dpi.clamp(0.75, 5.0) } else { 1.0 };
        let view = opening.viewport(screens, dpi);
        let frame = Rect::of(to, view);
        let cell = Rect::of(dock, view);
        if view.width() <= 0 || view.height() <= 0 || !valid(frame) || !valid(cell) || !view.contains(dock.left + dock.width() / 2, dock.top + dock.height() / 2) {
            return Ok(None);
        }

        let c = &dev.compositor;
        let k = Keys { c, linear: c.CreateLinearEasingFunction()?.cast()?, total: PRELUDE_MS, pace, part: (0.0, PRELUDE_MS) };
        let size = v2(view.width() as f32, view.height() as f32);
        self.root.SetSize(size)?;
        self.card.SetIsVisible(false)?;
        self.corners.SetIsVisible(false)?;
        self.close_shell.set_visible(false)?;
        self.glint.SetIsVisible(false)?;
        self.dock_flash.SetIsVisible(false)?;
        self.dock_glint.SetIsVisible(false)?;
        self.spark_flash.SetIsVisible(false)?;
        self.coin_flash.SetIsVisible(false)?;
        self.silhouette.set_visible(true, size)?;
        let tex = self.prepare_card(dev, text, theme, dpi)?;

        let signal = Arc::new(AtomicU8::new(PREPARING));
        let completed = Arc::clone(&signal);
        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        let subscription = match batch.Completed(&TypedEventHandler::new(move |_, _| {
            let _ = completed.compare_exchange(PREPARING, ANIMATED, Ordering::AcqRel, Ordering::Acquire);
            Ok(())
        })) {
            Ok(subscription) => subscription,
            Err(error) => {
                let _ = batch.End();
                return Err(error);
            }
        };
        let prepared = PreparedPlate { signal: Arc::clone(&signal), batch, subscription, frame: to };
        let direction = prepare_direction(to);
        let play = (|| {
            self.silhouette.play(&k, direction, frame, card_scale(frame, dpi), dpi, theme)?;
            self.turnover.play(&k, tex, (&self.front, &self.back), direction, frame, cell, dpi)
        })();
        let closed = prepared.batch.End();
        play?;
        closed?;

        if !self.arm_overlay(STALE_PLATE_MS) {
            return Ok(None);
        }
        let shown = unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), view.left, view.top, view.width(), view.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW) };
        if let Err(error) = shown {
            self.hide();
            return Err(error);
        }
        let commit = match c.RequestCommitAsync() {
            Ok(commit) => commit,
            Err(error) => {
                self.hide();
                return Err(error);
            }
        };
        drop(self.prepared.replace(Some(prepared)));
        Ok(Some(ReopenToken {
            signal,
            commit: Box::new(move || commit.Status()),
            wait_ms: (PRELUDE_MS * pace).ceil() as u64 + PRELUDE_COMMIT_ALLOWANCE_MS,
            expires_at: (unsafe { GetTickCount64() }).saturating_add(u64::from(STALE_PLATE_MS)),
            pace,
        }))
    }

    #[cfg(test)]
    pub(super) fn cancel_reopen(&mut self, token: &ReopenToken) {
        let active = self.prepared.borrow().as_ref().is_some_and(|p| Arc::ptr_eq(&p.signal, &token.signal));
        if active {
            self.hide();
        }
    }

    /// Finish only the exact prepared request. The real window is already
    /// visible; don't restart the card flight or stretch a second time.
    #[cfg(test)]
    pub(super) fn finish_reopen(&mut self, dev: &RenderDevice, token: &ReopenToken, actual: RectI) -> Result<()> {
        let geometry_matches = self.prepared.borrow().as_ref().filter(|p| Arc::ptr_eq(&p.signal, &token.signal)).map(|p| within_handoff(p.frame, actual));
        let Some(geometry_matches) = geometry_matches else { return Ok(()) };
        if !geometry_matches || !token.ready() {
            self.hide();
            return Ok(());
        }
        // Drop the callback before the fade. This does not hide the held
        // shape; its composition properties already have their final keys.
        drop(self.prepared.borrow_mut().take());
        let c = &dev.compositor;
        let fade = (|| {
            let k = Keys { c, linear: c.CreateLinearEasingFunction()?.cast()?, total: PRELUDE_FADE_MS, pace: token.pace, part: (0.0, PRELUDE_FADE_MS) };
            self.silhouette.finish(&k)
        })();
        if fade.is_err() || !self.arm_overlay(handoff_fade_ms(token.pace) + 30) {
            self.hide();
        }
        fade
    }

    fn arm_overlay(&mut self, milliseconds: u32) -> bool {
        unsafe {
            if self.timer != 0 {
                let _ = KillTimer(Some(self.hwnd), self.timer);
            }
            self.timer = self.timer.wrapping_add(1).max(1);
            if SetTimer(Some(self.hwnd), self.timer, milliseconds, None) == 0 {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                return false;
            }
            let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, self.timer as isize);
        }
        true
    }

    fn prepare_card(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme, dpi: f32) -> Result<(f32, f32, f32)> {
        let tex = (3.0 * dpi * 4.0).ceil() / 4.0;
        let (w, h) = ((W * tex).ceil(), (H * tex).ceil());
        if self.textures.is_none() {
            let front=card_surface(dev,text,theme,1,true,self.arcade)?;
            let back=card_surface(dev,text,theme,1,false,self.arcade)?;
            let c=&dev.compositor;
            self.front.SetBrush(&arcade_brush(c,&front)?)?;
            self.back.SetBrush(&arcade_brush(c,&back)?)?;
            self.textures=Some(Textures{_front:front,_back:back});
        }
        self.card.SetSize(v2(w, h))?;
        self.front.SetSize(v2(w, h))?;
        self.back.SetSize(v2(w, h))?;
        self.card.SetCenterPoint(Vector3 { x: w / 2.0, y: h / 2.0, z: 0.0 })?;
        Ok((w, h, tex))
    }

    fn outline(&self, k: &Keys, dpi: f32, shortest: f32, path: &[(f32, Rect)], fade: &[(f32, f32)]) -> Result<()> {
        // Fixed arm lengths keep the border equally legible during resize.
        // The gap remains even on a folded card or a small utility window.
        let (leg, thick) = arm_dimensions(dpi, shortest);
        for (i, g) in self.arms.iter().enumerate() {
            let (w, h) = if i % 2 == 0 { (leg, thick) } else { (thick, leg) };
            g.SetSize(v2(w, h))?;
            g.SetCornerRadius(v2(thick * 0.5, thick * 0.5))?;
            let mut offsets = Vec::with_capacity(path.len() + 1);
            for (t, r) in path {
                let (x, y) = arm_at(*r, i, w, h, dpi);
                offsets.push((*t, v2(x, y)));
            }
            if let Some((last, end)) = offsets.last().copied()
                && last < k.total
            {
                offsets.push((k.total, end));
            }
            k.vec2(g, "Offset", &offsets)?;
        }
        k.scalar(&self.corners, "Opacity", fade)
    }

    fn resize_glint(&self, k: &Keys, to: Rect, dpi: f32) -> Result<()> {
        let s = (8.0 * dpi).min(to.w.min(to.h) * 0.14).max(1.0);
        self.glint.SetSize(v2(s, s))?;
        self.glint.SetOffset(Vector3 { x: to.x + to.w - 1.5 * s, y: to.y + s * 0.38, z: 0.0 })?;
        self.glint.SetCenterPoint(Vector3 { x: s / 2.0, y: s / 2.0, z: 0.0 })?;
        k.scalar(&self.glint, "Opacity", &[(0.0, 0.0), (238.0, 0.0), (304.0, 0.88), (k.total, 0.0)])
    }

    fn dock_arrival(&self, k: &Keys, cell: Rect, side: Side, limits: Rect) -> Result<()> {
        // The ring stays anchored. The dock animates only icon artwork; the native running chip stays put.
        let times = [0.0, HOME_MS, HOME_MS + 15.0, HOME_MS + 24.0, HOME_MS + 44.0, HOME_MS + 70.0, HOME_MS + 108.0, HOME_MS + 139.0, HOME_MS + 162.0, k.total];
        let rim = times.map(|t| (t, icon_pulse(cell, side, t)));
        k.vec2(&self.dock_rim, "Offset", &rim.map(|(t, (r, _))| (t, v2(r.x, r.y))))?;
        k.vec2(&self.dock_rim, "Size", &rim.map(|(t, (r, _))| (t, v2(r.w, r.h))))?;
        let round = cell.w.min(cell.h) * 0.17;
        self.dock_rim.SetCornerRadius(v2(round, round))?;
        k.scalar(&self.dock_flash, "Opacity", &rim.map(|(t, (_, a))| (t, a)))?;

        let flash = times.map(|t| (t, icon_flash(cell, side, t)));
        let (glint_start, _) = flash[0].1;
        let (x, y) = glint_start.centre();
        self.dock_glint_shape.SetOffset(v2(x, y))?;
        k.vec2(&self.dock_glint_shape, "Scale", &flash.map(|(t, (r, _))| (t, v2(r.w / 2.0, r.h / 2.0))))?;
        k.scalar(&self.dock_glint, "Opacity", &flash.map(|(t, (_, a))| (t, a)))?;

        for (i, s) in self.sparks.iter().enumerate() {
            let path = times.map(|t| (t, spark_pose(i, cell, side, limits, t)));
            let (_, angle) = path[0].1;
            s.SetRotationAngleInDegrees(angle)?;
            k.vec2(s, "Offset", &path.map(|(t, (p, _))| (t, v2(p.centre.0, p.centre.1))))?;
            k.vec2(s, "Scale", &path.map(|(t, (p, _))| (t, v2(p.scale.0, p.scale.1))))?;
        }
        k.scalar(&self.spark_flash, "Opacity", &times.map(|t| (t, spark_opacity(t))))
    }

    fn coin_arrival(&self, k: &Keys, cell: Rect, side: Side, limits: Rect) -> Result<()> {
        for (i, visual) in self.coins.iter().enumerate() {
            let arc = SLAM[i];
            let launch = HOME_MS + arc.delay;
            let land = launch + arc.flight;
            let done = land + REBOUND_MS;
            let mut times: Vec<_> =
                samples::<24>(done - launch).into_iter().map(|t| t + launch).chain([0.0, HOME_MS, launch, launch + 24.0, land, land + REBOUND_MS * 0.5, done, k.total]).collect();
            times.sort_unstable_by(f32::total_cmp);
            times.dedup_by(|a, b| (*a - *b).abs() < 0.005);
            let pos = k.c.CreateVector3KeyFrameAnimation()?;
            let scale = k.c.CreateVector3KeyFrameAnimation()?;
            pos.SetDuration(k.duration())?;
            scale.SetDuration(k.duration())?;
            let mut opacity = Vec::with_capacity(times.len());
            let mut turns = Vec::with_capacity(times.len());
            for t in times {
                let p = coin_pose(i, cell, side, limits, t);
                let (x, y) = p.centre;
                let u = k.at(t);
                pos.InsertKeyFrameWithEasingFunction(u, Vector3 { x: x - COIN_CENTRE, y: y - COIN_CENTRE, z: 0.0 }, &k.linear)?;
                scale.InsertKeyFrameWithEasingFunction(u, Vector3 { x: p.scale.0, y: p.scale.1, z: 1.0 }, &k.linear)?;
                opacity.push((t, p.opacity));
                turns.push((t, p.angle));
            }
            visual.StartAnimation(&HSTRING::from("Offset"), &pos)?;
            visual.StartAnimation(&HSTRING::from("Scale"), &scale)?;
            k.scalar(visual, "Opacity", &opacity)?;
            k.scalar(visual, "RotationAngleInDegrees", &turns)?;
        }
        Ok(())
    }

    fn card_along(&self, k: &Keys, tex: (f32, f32, f32), path: &[(f32, Pose)]) -> Result<()> {
        self.card_with_turn(k, tex, path, None)
    }

    fn card_with_turn(&self, k: &Keys, (w, h, tex): (f32, f32, f32), path: &[(f32, Pose)], face_keys: Option<&[(f32, f32)]>) -> Result<()> {
        let pos = k.c.CreateVector3KeyFrameAnimation()?;
        let scale = k.c.CreateVector3KeyFrameAnimation()?;
        pos.SetDuration(k.duration())?;
        scale.SetDuration(k.duration())?;
        for (t, p) in path {
            let u = k.at(*t);
            let flat = p.face_width().abs().max(0.025);
            let zoom = p.scale / tex;
            pos.InsertKeyFrameWithEasingFunction(u, Vector3 { x: p.centre.0 - w / 2.0, y: p.centre.1 - h / 2.0, z: 0.0 }, &k.linear)?;
            scale.InsertKeyFrameWithEasingFunction(u, Vector3 { x: flat * zoom * p.stretch.0, y: zoom * p.stretch.1, z: 1.0 }, &k.linear)?;
        }
        self.card.StartAnimation(&HSTRING::from("Offset"), &pos)?;
        self.card.StartAnimation(&HSTRING::from("Scale"), &scale)?;
        let curve = |get: fn(Pose) -> f32| path.iter().map(|(t, p)| (*t, get(*p))).collect::<Vec<_>>();
        k.scalar(&self.card, "Opacity", &curve(|p| p.opacity))?;
        k.scalar(&self.card, "RotationAngleInDegrees", &curve(|p| p.angle))?;
        // Close pins the swap to the exact edge key. Other motions retain
        // their original face routing, including front-only Minimize.
        if let Some(faces) = face_keys {
            return self.card_faces(k, faces);
        }
        let mut faces = vec![(0.0, 1.0)];
        if let Some((t, _)) = path.iter().find(|(_, p)| p.face_width() < 0.0) {
            faces.push((t - 3.0, 1.0));
            faces.push((*t, 0.0));
        }
        faces.push((k.total, faces.last().map_or(1.0, |(_, a)| *a)));
        self.card_faces(k, &faces)
    }

    fn card_faces(&self, k: &Keys, faces: &[(f32, f32)]) -> Result<()> {
        k.scalar(&self.front, "Opacity", faces)?;
        k.scalar(&self.back, "Opacity", &faces.iter().map(|(t, a)| (*t, 1.0 - a)).collect::<Vec<_>>())
    }
}

impl Drop for TitleMotion {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn valid(r: Rect) -> bool {
    r.w >= 3.0 && r.h >= 3.0
}

fn arm_dimensions(dpi: f32, shortest: f32) -> (f32, f32) {
    let leg = (24.0 * dpi).min(shortest * 0.28).max(1.0);
    (leg, (1.85 * dpi).min(leg).max(1.0))
}

fn arm_at(r: Rect, i: usize, w: f32, h: f32, dpi: f32) -> (f32, f32) {
    let inset = (2.0 * dpi).min(r.w.min(r.h) * 0.12);
    let right = (i / 2) % 2 != 0;
    let bottom = i >= 4;
    let x = if right { r.x + r.w - inset - w } else { r.x + inset };
    let y = if bottom { r.y + r.h - inset - h } else { r.y + inset };
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_handoff_keeps_one_pace_after_restore_confirmation() {
        use crate::config::BarSpeed;
        let p=[BarSpeed::Calm,BarSpeed::Normal,BarSpeed::Quick].map(BarSpeed::pace);
        assert_eq!(p.map(handoff_fade_ms),[162,108,65]);
        // Slowest supported prelude + compositor allowance, real OS
        // confirmation and fade all fit under the stale-plate watchdog.
        assert!((PRELUDE_MS*p[0]).ceil() as u64+PRELUDE_COMMIT_ALLOWANCE_MS+360+u64::from(handoff_fade_ms(p[0]))+30<u64::from(STALE_PLATE_MS));
    }

    const NORMAL: Rect = Rect { x: 240.0, y: 120.0, w: 640.0, h: 360.0 };
    const WORK: Rect = Rect { x: 0.0, y: 0.0, w: 1192.0, h: 666.0 };

    #[test]
    fn maximize_and_restore_hit_the_exact_native_rect_without_overshoot() {
        for (from, to) in [(NORMAL, WORK), (WORK, NORMAL)] {
            assert_eq!(resize_outline(from, to, 0.0), from);
            assert_eq!(resize_outline(from, to, SETTLE_MS), to);
            assert_eq!(resize_outline(from, to, RESIZE_MS), to);
            let between = resize_outline(from, to, SETTLE_MS / 2.0);
            assert!(between.w > NORMAL.w && between.w < WORK.w);
            assert!(between.h > NORMAL.h && between.h < WORK.h);
        }
    }

    #[test]
    fn legacy_geometry_starts_visible_and_keeps_exact_bounds_without_a_matte() {
        let dock = around((480.0, 710.0), 42.0, 45.0);
        let d = Direction::Prepare;
        let scale = card_scale(NORMAL, 1.0);
        let frame = |t| d.sample(NORMAL, scale, 1.0, t);
        let path = window_morph::fixture_turnover_path(NORMAL, dock, 1.0, d);
        let (t, first) = path[0];
        assert_eq!(t, 0.0);
        assert_eq!(first.centre, dock.centre());
        assert_eq!(first.opacity, 1.0);
        assert_eq!(path[1].1.centre, dock.centre());
        assert_eq!(path[1].0, ANCHOR_MS);
        assert_eq!(frame(PRELUDE_DEAL_MS - 1.0).shell, 0.0);
        assert!(path.windows(2).all(|w| w[0].0 < w[1].0));
        let (_, last) = path.last().unwrap();
        assert_eq!(last.opacity, 0.0);
        let prepared = frame(PRELUDE_MS);
        let waiting = frame(PRELUDE_MS + 400.0);
        assert_eq!(prepared.bounds, NORMAL);
        assert_eq!(prepared.shell, 1.0);
        assert_eq!(window_morph::fixture_matte_alpha(prepared, &Theme::default()), 0);
        assert_eq!(Direction::PrepareSquare.sample(NORMAL, scale, 1.0, PRELUDE_MS).round, 0.0);
        assert_eq!(waiting.bounds, prepared.bounds);
        assert_eq!(waiting.shell, prepared.shell);
        let live = window_morph::finished_fixture(prepared, 0.0);
        let faded = window_morph::finished_fixture(prepared, PRELUDE_FADE_MS);
        assert_eq!(live.bounds, faded.bounds);
        assert_eq!(live.shell, prepared.shell);
        assert_eq!(faded.shell, 0.0);
    }

    #[test]
    fn staged_readiness_needs_commit_and_animation_and_rejects_stale_handoffs() {
        use std::cell::Cell;
        use std::rc::Rc;

        let phase = Arc::new(AtomicU8::new(PREPARING));
        let status = Rc::new(Cell::new(AsyncStatus::Started));
        let read = Rc::clone(&status);
        let token = ReopenToken { signal: Arc::clone(&phase), commit: Box::new(move || Ok(read.get())), wait_ms: 294, expires_at: u64::MAX, pace:1.0 };
        assert!(!token.ready() && !token.failed());
        status.set(AsyncStatus::Completed);
        assert!(!token.ready());
        status.set(AsyncStatus::Started);
        phase.store(ANIMATED, Ordering::Release);
        assert!(!token.ready());
        status.set(AsyncStatus::Completed);
        assert!(token.ready() && !token.failed());
        phase.store(CANCELLED, Ordering::Release);
        assert!(token.failed() && !token.ready());
        let expected = RectI { left: -1110, top: -120, right: -570, bottom: 510 };
        assert!(within_handoff(expected, expected));
        assert!(!within_handoff(expected, RectI { left: -1109, ..expected }));
        assert!(!within_handoff(expected, RectI { left: -850, ..expected }));
    }

    #[test]
    fn reciprocal_silhouette_matches_signed_window_and_card_edges_without_a_jump() {
        let frame = Rect { x: -1598.0, y: -189.0, w: 1184.0, h: 704.0 };
        let dpi = 1.75;
        let scale = card_scale(frame, dpi);
        let card = around(frame.centre(), W * scale, H * scale);
        let collapse = |t| Direction::Collapse.sample(frame, scale, dpi, t);
        let expand = |t| Direction::Expand.sample(frame, scale, dpi, t);
        assert_eq!(collapse(0.0).bounds, frame);
        assert_eq!(collapse(MORPH_MS).bounds, card);
        assert_eq!(expand(OPEN_DEAL_MS).bounds, card);
        assert_eq!(expand(OPEN_MS).bounds, frame);
        assert_eq!(expand(OPEN_MS).shell, 0.0);
        assert_eq!(expand(OPEN_DEAL_MS - 1.0).shell, 0.0);
        assert_eq!(collapse(MORPH_MS).card_opacity, 1.0);
        let mut previous = frame.w;
        for t in samples::<41>(MORPH_MS) {
            let inward = collapse(t);
            let outward = expand(OPEN_MS - t);
            assert!(inward.bounds.w <= previous + 0.001);
            previous = inward.bounds.w;
            assert!((inward.bounds.w - outward.bounds.w).abs() < 0.002);
            assert!((inward.bounds.h - outward.bounds.h).abs() < 0.002);
            assert!((inward.bounds.centre().0 - frame.centre().0).abs() < 0.002);
            assert!((inward.bounds.centre().1 - frame.centre().1).abs() < 0.002);
            let pose = Direction::Collapse.card(frame, scale, dpi, t);
            assert!((W * pose.scale * pose.stretch.0 - inward.bounds.w).abs() < 0.002);
            assert!((H * pose.scale * pose.stretch.1 - inward.bounds.h).abs() < 0.002);
        }
        let before = collapse(MORPH_MS * 0.76);
        let blend = collapse(MORPH_MS * 0.86);
        assert!(blend.card_opacity > before.card_opacity && blend.shell < before.shell);
    }

    #[test]
    fn reciprocal_card_uses_the_verified_dock_and_never_overshoots_window_centre() {
        for (side, dock) in [
            (Side::Bottom, around((550.0, 710.0), 45.0, 40.0)),
            (Side::Left, around((-67.0, 373.0), 48.0, 48.0)),
            (Side::Top, around((410.0, -120.0), 46.0, 38.0)),
            (Side::Right, around((1240.0, 298.0), 48.0, 48.0)),
        ] {
            let scale = card_scale(NORMAL, 1.25);
            let start = open_pose(NORMAL, dock, side, 1.25, 0.0);
            assert_eq!(start.centre, dock.centre());
            assert_eq!(start.scale, dock_card_scale(dock, scale));
            let clipped = open_pose(NORMAL, dock, side, 1.25, OPEN_DEAL_MS - 1.0);
            let transfer = open_pose(NORMAL, dock, side, 1.25, OPEN_DEAL_MS);
            assert_eq!(transfer.centre, NORMAL.centre());
            assert_eq!(transfer.angle, 0.0);
            assert_eq!(transfer.opacity, 1.0);
            assert!((clipped.centre.0 - transfer.centre.0).hypot(clipped.centre.1 - transfer.centre.1) < 0.2);
            assert_eq!(open_pose(NORMAL, dock, side, 1.25, OPEN_MS).opacity, 0.0);
            let shrinking = min_pose(NORMAL, dock, side, 1.25, MORPH_MS);
            let first_travel = min_pose(NORMAL, dock, side, 1.25, MORPH_MS + 1.0);
            assert_eq!(shrinking.centre, NORMAL.centre());
            assert_eq!(shrinking.opacity, 1.0);
            assert!((shrinking.centre.0 - first_travel.centre.0).hypot(shrinking.centre.1 - first_travel.centre.1) < 0.2);
            assert_eq!(min_pose(NORMAL, dock, side, 1.25, HOME_MS).centre, dock.centre());
        }
    }

    #[test]
    fn minimize_flies_face_up_to_the_real_dock_for_every_orientation() {
        for (side, x, y) in [(Side::Bottom, 640.0, 710.0), (Side::Top, 450.0, 0.0), (Side::Left, 0.0, 325.0), (Side::Right, 1280.0, 300.0)] {
            let dock = around((x, y), 50.0, 40.0);
            let a = min_pose(NORMAL, dock, side, 1.5, 140.0);
            let b = min_pose(NORMAL, dock, side, 1.5, 290.0);
            let c = min_pose(NORMAL, dock, side, 1.5, HOME_MS);
            assert_eq!(a.centre, NORMAL.centre());
            assert_eq!(c.centre, (x, y));
            assert!(a.scale > b.scale && b.scale > c.scale);
            assert!(b.face_width() > 0.0 && b.opacity > 0.95);
            assert_eq!(c.opacity, 0.0);
        }
    }

    #[test]
    fn minimize_coins_launch_only_after_the_ace_lands_and_stay_inside_the_dock_monitor() {
        let visible = [HOME_MS + 72.0, HOME_MS + 105.0, HOME_MS + 145.0, HOME_MS + 230.0];
        let screen = Rect { x: -1800.0, y: 100.0, w: 800.0, h: 600.0 };
        let (x, y) = (screen.x, screen.y);
        for (side, anchor) in [
            (Side::Bottom, (x + 24.0, y + screen.h - 24.0)),
            (Side::Top, (x + screen.w - 24.0, y + 24.0)),
            (Side::Left, (x + 24.0, y + 230.0)),
            (Side::Right, (x + screen.w - 24.0, y + 24.0)),
        ] {
            let dock = around(anchor, 86.0, 104.0);
            assert_eq!(min_pose(NORMAL, dock, side, 1.0, HOME_MS).opacity, 0.0);
            for (i, arc) in SLAM.iter().enumerate() {
                assert_eq!(coin_pose(i, dock, side, screen, HOME_MS - 1.0).opacity, 0.0);
                let launch = coin_pose(i, dock, side, screen, HOME_MS + arc.delay);
                assert_eq!(launch.centre, anchor);
                assert_eq!(launch.opacity, 0.0);
                assert_eq!(coin_pose(i, dock, side, screen, MIN_MS).opacity, 0.0);
                for t in visible {
                    let p = coin_pose(i, dock, side, screen, t);
                    let (px, py) = p.centre;
                    let (ix, iy) = inward(side);
                    let pad = COIN_CLEAR * p.scale.1;
                    assert!(p.opacity > 0.0 && (px - anchor.0) * ix + (py - anchor.1) * iy > 0.0);
                    assert!(px - pad >= screen.x - 0.001 && px + pad <= screen.x + screen.w + 0.001);
                    assert!(py - pad >= screen.y - 0.001 && py + pad <= screen.y + screen.h + 0.001);
                }
            }
        }
        let dock = around((x + 400.0, y + 567.0), 43.0, 48.0);
        let fan = std::array::from_fn::<_, COINS, _>(|i| coin_pose(i, dock, Side::Bottom, screen, HOME_MS + 124.0).centre.0);
        assert!(fan.windows(2).all(|pair| pair[1] - pair[0] > COIN_RADIUS));
    }

    #[test]
    fn each_minted_coin_has_a_high_apex_one_lower_rebound_and_clears_the_dock() {
        let screen = Rect { x: 0.0, y: 0.0, w: 600.0, h: 365.0 };
        let centre = (300.0, 325.0);
        let dock = around(centre, 40.0, 40.0);
        for (i, c) in SLAM.iter().enumerate() {
            let launch = HOME_MS + c.delay;
            let land = launch + c.flight;
            let settled = land + REBOUND_MS;
            let pose = |t| coin_pose(i, dock, Side::Bottom, screen, t);
            let rise = |t| centre.1 - pose(t).centre.1;
            let apex = launch + c.flight * 0.55;
            let rebound = land + REBOUND_MS * 0.50;
            assert!(pose(apex).opacity > 0.97);
            assert!(rise(apex) > rise(launch + c.flight * 0.2));
            assert!(rise(apex) > rise(launch + c.flight * 0.85));
            assert!(rise(apex) > rise(rebound) + 8.0);
            assert!(rise(rebound) > rise(land) + 5.0);
            assert!((rise(settled) - rise(land)).abs() < 0.001);
            assert_eq!(pose(settled).opacity, 0.0);
            assert_eq!(pose(MIN_MS).centre, pose(settled).centre);
            let orientations = samples::<20>(c.flight).map(|t| {
                let p = pose(launch + t);
                p.scale.0 / p.scale.1
            });
            assert!(orientations.into_iter().fold(1.0_f32, f32::min) < 0.48);
            assert!(orientations.into_iter().fold(0.0_f32, f32::max) > 0.94);
            // Check that the full disk clears the adjacent launcher row.
            for t in samples::<24>(c.flight + REBOUND_MS).map(|t| launch + t) {
                let p = pose(t);
                if (p.centre.0 - centre.0).abs() > 18.0 && p.opacity > 0.3 {
                    assert!(p.centre.1 + COIN_CLEAR * p.scale.1 < dock.y + 8.0);
                }
            }
        }
    }

    #[test]
    fn minimize_snaps_into_one_dock_impact_and_keeps_the_edge_clear() {
        let viewport = Rect { x: 0.0, y: 0.0, w: 600.0, h: 365.0 };
        for (side, centre) in [(Side::Bottom, (300.0, 325.0)), (Side::Top, (300.0, 31.0)), (Side::Right, (560.0, 180.0)), (Side::Left, (40.0, 180.0))] {
            let cell = around(centre, 40.0, 40.0);
            let path = min_path(NORMAL, cell, side, 1.0);
            let before = min_pose(NORMAL, cell, side, 1.0, HOME_MS - 47.0);
            let pinch = min_pose(NORMAL, cell, side, 1.0, HOME_MS - 13.0);
            let (_, landed) = path.iter().find(|(ms, _)| *ms == HOME_MS).unwrap();
            assert_eq!(before.stretch, (1.0, 1.0));
            assert!(pinch.opacity > 0.5);
            let (ix, iy) = inward(side);
            assert!(pinch.stretch.0 * ix.abs() + pinch.stretch.1 * iy.abs() < 0.46);
            assert_eq!(landed.centre, centre);
            assert_eq!(landed.opacity, 0.0);
            for t in [HOME_MS - 1.0, HOME_MS, HOME_MS + 180.0] {
                assert_eq!(icon_pulse(cell, side, t).1, 0.0);
                assert_eq!(icon_flash(cell, side, t).1, 0.0);
                assert_eq!(spark_opacity(t), 0.0);
            }
            let (ring, pulse) = icon_pulse(cell, side, HOME_MS + 27.0);
            assert!(pulse > 0.9 && icon_flash(cell, side, HOME_MS + 21.0).1 > 0.9);
            assert!(spark_opacity(HOME_MS + 35.0) > 0.95);
            for i in 0..SPARKS {
                let (p, _) = spark_pose(i, cell, side, viewport, HOME_MS + 48.0);
                let along = (p.centre.0 - centre.0) * ix + (p.centre.1 - centre.1) * iy;
                assert!(along > 12.0);
            }
            let (end, _) = icon_pulse(cell, side, HOME_MS + 150.0);
            assert!(end.w > ring.w);
            // The effect stays out of the outside-edge marker's band.
            let (x, y) = end.centre();
            let depth = if ix == 0.0 { end.h } else { end.w };
            let outer = depth / 2.0 + 1.65 - ((x - centre.0) * ix + (y - centre.1) * iy);
            assert!(outer < 0.27 * cell.w);
        }
    }

    #[test]
    fn close_turns_to_slate_and_fades_locally_even_in_a_tiny_window_at_high_dpi() {
        let tiny = Rect { x: -135.0, y: -480.0, w: 38.0, h: 29.0 };
        for frame in [NORMAL, tiny] {
            assert!(close_turnover::pose(frame, 4.0, 125.0).face_width() > 0.9);
            assert!(close_turnover::pose(frame, 4.0, 300.0).face_width() < -0.95);
            assert_eq!(close_turnover::pose(frame, 4.0, CLOSE_MS).opacity, 0.0);
            for t in samples::<41>(CLOSE_MS) {
                let p = close_turnover::pose(frame, 4.0, t);
                let pad = W.hypot(H) * p.scale * 0.5;
                assert!(p.centre.0 - pad >= frame.x && p.centre.0 + pad <= frame.x + frame.w);
                assert!(p.centre.1 - pad >= frame.y && p.centre.1 + pad <= frame.y + frame.h);
            }
        }
    }

    #[test]
    fn clipping_works_on_negative_monitor_origins_and_close_never_needs_the_dock() {
        let r = |left, top, right, bottom| RectI { left, top, right, bottom };
        let screen = r(-1920, -420, 0, 660);
        let normal = r(-1875, -389, -940, 400);
        let close = Motion::Close { from: normal };
        let resize = Motion::Resize { from: normal, to: r(-1920, -420, 0, 602) };
        let open = Motion::Open { to: normal, dock: r(-940, 612, -884, 655), side: Side::Bottom };
        let min = Motion::Minimize { dock: r(-940, 612, -884, 655), side: Side::Bottom };
        assert_eq!(close.viewport(screen, 1.5), normal);
        assert_eq!(resize.viewport(screen, 1.5), r(-1920, -420, 0, 602));
        assert_eq!(open.viewport(screen, 1.5), r(-1920, -420, -804, 660));
        let local=min.viewport(screen,1.5);
        assert!(local.left>=-1030&&local.right<=-794&&local.top>=522&&local.bottom<=660);
        assert!(local.left<=-940&&local.right>=-884&&local.top<=612&&local.bottom>=655);
        assert_eq!(min.total(),530.0);
        assert_eq!(super::super::visual_ms(min.total(),0.6),318);
        assert_eq!(super::super::visual_ms(min.total(),1.0),530);
        assert_eq!(super::super::visual_ms(min.total(),1.5),795);
        assert_eq!(open.total(),750.0);
        assert_eq!(super::super::visual_ms(open.total(),0.6),450);
        assert_eq!(super::super::visual_ms(open.total(),1.0),750);
        assert_eq!(super::super::visual_ms(open.total(),1.5),1125);
    }

    // The offscreen frames share the production poses, corners and card art.
    // Fixtures supply only a static desktop and generic app shapes.
    #[test]
    #[ignore = "exports synthetic Direct2D frames to NP_SHOTS without opening a window"]
    fn picture_casino_title_faces() {
        use crate::ui::painter::shot;
        shot::clear("casino-title-faces", 220, 138, |p| {
            p.scaled(0.0, 0.0, 3.0, 3.0, paint_title_ace);
            p.moved(118.0, 0.0, |p| p.scaled(0.0, 0.0, 3.0, 3.0, paint_title_back));
        });

        let r = |x, y, w, h| Rect { x, y, w, h };
        let frame = r(126.0, 57.0, 348.0, 207.0);
        let work = r(18.0, 14.0, 564.0, 280.0);
        let dock = r(280.0, 305.0, 40.0, 40.0);
        let landing_frames=std::env::var_os("DESKMATE_LANDING_FRAMES");
        let desktop_at = |p: &mut Painter, running: bool, since: f32| {
            p.round_rect(RectF { x: 0.0, y: 0.0, w: 600.0, h: 365.0 }, 0.0, Rgba(31, 54, 51, 255));
            if landing_frames.is_some() {
                crate::taskbar::bar::paint_card_arrival_sample(p,since);
                return;
            }
            p.round_rect(RectF { x: 228.0, y: 305.0, w: 144.0, h: 40.0 }, 11.0, Rgba(21, 36, 37, 255));
            for (cx, ink) in [(255.0, Rgba(129, 166, 170, 255)), (300.0, Rgba(230, 216, 180, 255)), (345.0, Rgba(127, 169, 142, 255))] {
                p.round_rect(RectF { x: cx - 10.0, y: 314.0, w: 20.0, h: 20.0 }, 4.0, ink);
            }
            if running {
                let chip = RectF { x: 297.0, y: 336.0, w: 6.0, h: 6.0 };
                p.round_rect_stroke(chip, 3.0, 1.0, GOLD);
            }
        };
        let desktop=|p:&mut Painter,running|desktop_at(p,running,-1.0);
        let sample_card = |p: &mut Painter, a: Pose| {
            let (x, y) = a.centre;
            let sx = a.scale * a.face_width().abs().max(0.025) * a.stretch.0;
            p.moved(x, y, |p| {
                p.rotated(0.0, 0.0, a.angle, |p| {
                    p.scaled(0.0, 0.0, sx, a.scale * a.stretch.1, |p| {
                        p.moved(-W / 2.0, -H / 2.0, if a.face_width() >= 0.0 { paint_title_ace } else { paint_title_back });
                    })
                })
            });
        };
        let neutral_theme = Theme::default();
        let scale = card_scale(frame, 1.0);
        let collapse = |p: &mut Painter, t| {
            desktop(p, true);
            let shape = Direction::Collapse.sample(frame, scale, 1.0, t);
            window_morph::paint_sample(p, &neutral_theme, shape, 1.0);
            let pose = min_pose(frame, dock, Side::Bottom, 1.0, t);
            if pose.opacity >= 0.5 {
                sample_card(p, pose);
            }
        };
        shot::take("casino-native-minimize-full-silhouette", 600, 365, |p| collapse(p, 0.0));
        shot::take("casino-native-minimize-shrink", 600, 365, |p| collapse(p, MORPH_MS * 0.49));
        shot::take("casino-native-minimize-card-size", 600, 365, |p| collapse(p, MORPH_MS));
        let expand = |p: &mut Painter, t| {
            desktop(p, true);
            // The real test fixture's window is already present underneath;
            // the morph never conceals, moves or waits on a native window.
            let shape = RectF { x: frame.x, y: frame.y, w: frame.w, h: frame.h };
            p.round_rect(shape, 7.0, Rgba(187, 200, 182, 255));
            p.round_rect(RectF { x: shape.x + 1.0, y: shape.y + 1.0, w: shape.w - 2.0, h: 24.0 }, 6.0, Rgba(228, 231, 221, 255));
            p.round_rect(RectF { x: shape.x + 66.0, y: shape.y + 54.0, w: shape.w - 132.0, h: shape.h - 84.0 }, 7.0, Rgba(144, 172, 153, 255));
            let shell = Direction::Expand.sample(frame, scale, 1.0, t);
            window_morph::paint_sample(p, &neutral_theme, shell, 1.0);
            let pose = open_pose(frame, dock, Side::Bottom, 1.0, t);
            if pose.opacity >= 0.5 {
                sample_card(p, pose);
            }
        };
        shot::take("casino-native-open-deal", 600, 365, |p| expand(p, 59.0));
        shot::take("casino-native-open-card-size", 600, 365, |p| expand(p, OPEN_DEAL_MS));
        shot::take("casino-native-open-expand", 600, 365, |p| expand(p, OPEN_DEAL_MS + MORPH_MS * 0.51));
        shot::take("casino-native-open-full-window", 600, 365, |p| expand(p, OPEN_MS));
        for (name, t) in
            [("casino-local-open-source", 0.0), ("casino-local-open-edge", 98.0), ("casino-local-open-ivory", 155.0), ("casino-local-open-settled", local_open::LOCAL_MS)]
        {
            shot::take(name, 600, 365, |p| {
                desktop(p, true);
                let pose = local_open::pose(dock, Side::Bottom, t);
                if pose.opacity >= 0.5 {
                    sample_card(p, pose);
                }
            });
        }
        let prepare = |p: &mut Painter, t| {
            desktop(p, true);
            let shell = Direction::Prepare.sample(frame, scale, 1.0, t);
            window_morph::paint_sample(p, &neutral_theme, shell, 1.0);
            let pose = window_morph::fixture_turnover_pose(frame, dock, 1.0, Direction::Prepare, t);
            if pose.opacity >= 0.5 {
                sample_card(p, pose);
            }
        };
        shot::take("casino-staged-reopen-first-visible", 600, 365, |p| prepare(p, 0.0));
        shot::take("casino-staged-reopen-grow", 600, 365, |p| prepare(p, PRELUDE_DEAL_MS + PRELUDE_MORPH_MS * 0.52));
        shot::take("casino-staged-reopen-hold", 600, 365, |p| prepare(p, PRELUDE_MS + 121.0));
        shot::take("casino-staged-reopen-native-handoff", 600, 365, |p| {
            expand(p, OPEN_MS);
            let shell = Direction::Prepare.sample(frame, scale, 1.0, PRELUDE_MS);
            window_morph::paint_sample(p, &neutral_theme, window_morph::finished_fixture(shell, PRELUDE_FADE_MS * 0.55), 1.0);
        });
        shot::take("casino-native-minimize", 600, 365, |p| {
            desktop(p, true);
            sample_card(p, min_pose(frame, dock, Side::Bottom, 1.0, 396.0));
        });
        shot::take("casino-native-minimize-squash", 600, 365, |p| {
            desktop(p, true);
            sample_card(p, min_pose(frame, dock, Side::Bottom, 1.0, HOME_MS - 13.0));
        });
        let impact = |p: &mut Painter, t: f32| {
            desktop_at(p, true,t-HOME_MS);
            let limits = r(0.0, 0.0, 600.0, 365.0);
            let alpha = |Rgba(r, g, b, _), a: f32| Rgba(r, g, b, (a * 255.0).round() as u8);
            let (ring, pulse) = icon_pulse(dock, Side::Bottom, t);
            let bounds = RectF { x: ring.x, y: ring.y, w: ring.w, h: ring.h };
            p.round_rect_stroke(bounds, 6.8, 3.3, alpha(SHADOW, pulse));
            p.round_rect_stroke(RectF { x: ring.x + 0.82, y: ring.y + 0.82, w: ring.w - 1.64, h: ring.h - 1.64 }, 6.8, 1.65, alpha(PALE, pulse));
            let (flash, a) = icon_flash(dock, Side::Bottom, t);
            let (x, y) = flash.centre();
            p.rotated(x, y, 45.0, |p| p.round_rect(RectF { x: flash.x, y: flash.y, w: flash.w, h: flash.h }, 0.0, alpha(PALE, a)));
            let a = spark_opacity(t);
            for i in 0..SPARKS {
                let (spark, angle) = spark_pose(i, dock, Side::Bottom, limits, t);
                let (x, y) = spark.centre;
                let (sx, sy) = spark.scale;
                p.rotated(x, y, angle, |p| {
                    let r = RectF { x: x - 4.0 * sx, y: y - 0.8 * sy, w: 8.0 * sx, h: 1.6 * sy };
                    p.round_rect(r, 0.75, alpha(PALE, a));
                });
            }
            for i in 0..COINS {
                let coin = coin_pose(i, dock, Side::Bottom, limits, t);
                let (x, y) = coin.centre;
                let (sx, sy) = coin.scale;
                let a = coin.opacity;
                p.rotated(x, y, coin.angle, |p| {
                    p.scaled(x, y, sx, sy, |p| {
                        p.circle(x + 1.35, y + 0.65, COIN_RADIUS + 0.48, alpha(COIN_RIM, a));
                        p.circle(x + 1.35, y + 0.65, COIN_RADIUS - 0.50, alpha(SHADOW, a));
                        p.circle(x, y, COIN_RADIUS + 0.28, alpha(COIN_RIM, a));
                        p.circle(x, y, COIN_RADIUS - 0.78, alpha(COIN_GOLD, a));
                        p.circle(x, y, COIN_RADIUS * 0.67 + 0.37, alpha(PALE, a));
                        p.circle(x, y, COIN_RADIUS * 0.67 - 0.37, alpha(COIN_GOLD, a));
                        p.rotated(x, y, 45.0, |p| {
                            p.round_rect(RectF { x: x - 1.6, y: y - 1.6, w: 3.2, h: 3.2 }, 0.25, alpha(PALE, a));
                            p.round_rect_stroke(RectF { x: x - 1.6, y: y - 1.6, w: 3.2, h: 3.2 }, 0.25, 0.7, alpha(COIN_RIM, a));
                        });
                        p.circle(x - 2.1, y - 4.3, 0.82, alpha(PALE, a));
                    })
                });
            }
        };
        if let Some(ref dir) = landing_frames {
            let dev=shot::device();
            for n in 0..33 {
                let t=(n as f32)*1000.0/30.0;
                let bytes=shot::drawn(&dev,(600,365),1.,(0,0),Rgba(31,54,51,255),|p|if t<HOME_MS { collapse(p,t) } else { impact(p,t) });
                std::fs::write(std::path::Path::new(dir).join(format!("frame-{n:02}.bgra")),bytes).unwrap();
            }
            for t in [0.0,24.,96.,148.,200.,414.] {
                let bytes=shot::drawn(&dev,(600,365),1.,(0,0),Rgba(31,54,51,255),|p|impact(p,HOME_MS+t));
                std::fs::write(std::path::Path::new(dir).join(format!("contact-{:03}.raw",t as i32)),bytes).unwrap();
            }
        }
        shot::take("casino-native-minimize-impact", 600, 365, |p| impact(p, HOME_MS + 27.0));
        shot::take("casino-native-minimize-landing", 600, 365, |p| impact(p, HOME_MS + 131.0));
        shot::take("casino-native-minimize-rebound", 600, 365, |p| impact(p, HOME_MS + 274.0));
        shot::take("casino-native-minimize-settled", 600, 365, |p| impact(p, MIN_MS));
        if let Some(dir) = std::env::var_os("NP_SHOTS") {
            // Composite the exact premultiplied WARP art at each pose's
            // alpha rather than drawing an opaque facsimile of the fade.
            let dev = shot::device();
            for (name, t) in [
                ("casino-native-close-start", 0.0),
                ("casino-native-close-ivory", 153.0),
                ("casino-native-close-edge", close_turnover::EDGE_MS),
                ("casino-native-close-navy", 277.0),
                ("casino-native-close", 310.0),
                ("casino-native-close-lower", 411.0),
                ("casino-native-close-settled", CLOSE_MS),
            ] {
                let mut pixels = shot::drawn(&dev, (1200, 730), 2.0, (0, 0), Rgba(38, 42, 46, 255), |p| {
                    desktop(p, false);
                    close_turnover::paint_shell(p, frame, 1.0, t);
                });
                let pose = close_turnover::pose(frame, 1.0, t);
                let back = close_turnover::back_fixture(t);
                let edge = pose.face_width().abs().max(0.025);
                for (a, paint) in [(1.0 - back, paint_title_ace as fn(&mut Painter)), (back, paint_title_back)] {
                    let a = a * pose.opacity;
                    if a < 0.001 {
                        continue;
                    }
                    let layer = shot::drawn(&dev, (1200, 730), 2.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
                        let (x, y) = pose.centre;
                        p.moved(x, y, |p| {
                            p.rotated(0.0, 0.0, pose.angle, |p| {
                                p.scaled(0.0, 0.0, pose.scale * pose.stretch.0 * edge, pose.scale * pose.stretch.1, |p| {
                                    p.moved(-W / 2.0, -H / 2.0, paint);
                                });
                            });
                        });
                    });
                    for (to, from) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(layer.as_chunks::<4>().0) {
                        let rest = 1.0 - a * f32::from(from[3]) / 255.0;
                        for i in 0..3 {
                            to[i] = (f32::from(from[i]) * a + f32::from(to[i]) * rest).round().min(255.0) as u8;
                        }
                    }
                }
                std::fs::write(std::path::Path::new(&dir).join(format!("{name}-1200x730.raw")), pixels).unwrap();
            }
        }
        for (name, from, to) in [("casino-native-maximize", frame, work), ("casino-native-restore", work, frame)] {
            shot::take(name, 600, 365, |p| {
                desktop(p, true);
                let r = resize_outline(from, to, SETTLE_MS);
                p.round_rect(RectF { x: r.x, y: r.y, w: r.w, h: r.h }, 7.0, Rgba(241, 239, 228, 255));
                p.round_rect(RectF { x: r.x + 5.0, y: r.y + 4.0, w: r.w - 10.0, h: 25.0 }, 6.0, Rgba(226, 228, 215, 255));
                p.round_rect(RectF { x: r.x + 18.0, y: r.y + 58.0, w: 84.0, h: r.h - 78.0 }, 4.0, Rgba(215, 222, 208, 255));
                p.round_rect(RectF { x: r.x + 120.0, y: r.y + 58.0, w: r.w - 138.0, h: r.h - 78.0 }, 4.0, Rgba(197, 216, 203, 255));
                let (leg, thick) = arm_dimensions(1.0, frame.w.min(frame.h));
                for i in 0..8 {
                    let (w, h) = if i % 2 == 0 { (leg, thick) } else { (thick, leg) };
                    let (x, y) = arm_at(r, i, w, h, 1.0);
                    p.round_rect(RectF { x, y, w, h }, thick / 2.0, GOLD);
                    p.round_rect_stroke(RectF { x: x - 0.45, y: y - 0.45, w: w + 0.9, h: h + 0.9 }, thick / 2.0, 0.9, SHADOW);
                }
            });
        }
    }
}
