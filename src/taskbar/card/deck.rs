//! Three miniature cards that fan out from, and return to, a dock app icon.

use windows::Foundation::{
    TimeSpan,
    Numerics::{Vector2, Vector3},
};
use windows::UI::Composition::{CompositionDrawingSurface, ContainerVisual, SpriteVisual, Desktop::DesktopWindowTarget};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GWLP_USERDATA, HWND_TOPMOST, KillTimer, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
};
use windows::core::{HSTRING, Result};

use crate::{
    config::{Rgba, Theme},
    layout::{RectF, RectI},
    render::device::RenderDevice,
    ui::painter::{Align, Painter, TextCache, TextStyle, draw_on},
};
use super::{Side, make_overlay};

pub(super) const W: f32 = 34.0;
pub(super) const H: f32 = 46.0;
/// The dock thickness the cards' sizes above are made for (DIP).
const MADE_FOR: f32 = 48.0;

/// How much bigger or smaller the cards are drawn on a dock `thick` DIPs
/// thick: in step with it, within reason.
pub(super) fn card_size(thick: f32) -> f32 {
    (thick / MADE_FOR).clamp(0.5, 1.5)
}
const DEAL_MS: u32 = 720;
const GATHER_MS: u32 = 440;
/// The part of a deal after which the cards rest in their fan.
const FANNED_AT: f32 = 0.80;
/// When a dealt fan has come to rest.
pub(super) const FANNED_MS: f32 = DEAL_MS as f32 * FANNED_AT;
/// Half turns a card makes on its way into the fan, as a dealer's flourish:
/// odd, so it lands face up. A gather turns each card once.
const DEAL_TURNS: usize = 3;
/// When each card starts turning (the middle first) and how long its turns
/// take, as parts of the deal.
const DEAL_FROM: [f32; 3] = [0.20, 0.15, 0.10];
const DEAL_SPIN: f32 = 0.40;
/// Where a card is at the start of an animation that takes over: wherever
/// the one before left it.
const FROM_HERE: &str = "this.StartingValue";

#[derive(Clone, Copy)]
struct Pose {
    x: f32,
    y: f32,
    turn: f32,
    scale: f32,
    face: f32,
    opacity: f32,
}

fn vec2(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

fn vec3(x: f32, y: f32, z: f32) -> Vector3 {
    Vector3 { x, y, z }
}

fn direction(side: Side, lift: f32, fan: f32) -> (f32, f32) {
    match side {
        Side::Bottom => (fan, -lift),
        Side::Top => (fan, lift),
        Side::Left => (lift, fan),
        Side::Right => (-lift, fan),
    }
}

/// When card `card` is edge-on, half way through each of its turns.
fn turns(open: bool, card: usize) -> Vec<f32> {
    if open {
        let step = DEAL_SPIN / DEAL_TURNS as f32;
        (0..DEAL_TURNS).map(|k| DEAL_FROM[card] + (k as f32 + 0.5) * step).collect()
    } else {
        vec![[0.41, 0.50, 0.59][card]]
    }
}

/// Whether a card shows its face after `turned` half turns.
fn face_up(open: bool, turned: usize) -> bool {
    (turned % 2 == 1) == open
}

fn mix(a: Pose, b: Pose, t: f32) -> Pose {
    let m = |x: f32, y: f32| x + (y - x) * t;
    Pose { x: m(a.x, b.x), y: m(a.y, b.y), turn: m(a.turn, b.turn), scale: m(a.scale, b.scale), face: m(a.face, b.face), opacity: m(a.opacity, b.opacity) }
}

fn keyframes(open: bool, card: usize) -> Vec<(f32, Pose)> {
    let wing = [-1.0, 1.0, 0.0][card];
    let stack = Pose { x: (card as f32 - 1.0) * 1.3, y: 21.0 + card as f32 * 1.5, turn: (card as f32 - 1.0) * 2.5, scale: 0.70, face: 1.0, opacity: 1.0 };
    let fan = Pose { x: 32.0 * wing, y: if card == 2 { 61.0 } else { 51.0 }, turn: wing * 24.0, scale: 1.0, face: 1.0, opacity: 1.0 };
    if open {
        // Off the stack, each card spins over and over on its way out, a
        // little higher in the middle of its flight, and settles face up.
        let from = DEAL_FROM[card];
        let step = DEAL_SPIN / DEAL_TURNS as f32;
        let along = |p: f32, face: f32| {
            let lift = 9.0 * (p * std::f32::consts::PI).sin();
            Pose { y: mix(stack, fan, p).y + lift, face, ..mix(stack, fan, p) }
        };
        let mut k = vec![(0.0, Pose { y: stack.y - 5.0, opacity: 0.0, ..stack }), (0.08, stack), (from, along(0.0, 1.0))];
        for turn in 0..DEAL_TURNS {
            let edge = (turn as f32 + 0.5) / DEAL_TURNS as f32;
            k.push((from + (turn as f32 + 0.5) * step, along(edge, 0.055)));
            k.push((from + (turn as f32 + 1.0) * step, along((turn as f32 + 1.0) / DEAL_TURNS as f32, 1.0)));
        }
        // The last turn ends on the fan: pop past it a little, then rest.
        k.pop();
        k.push((from + DEAL_SPIN, Pose { y: fan.y + 4.0, turn: fan.turn * 1.12, scale: 1.04, ..fan }));
        k.push((FANNED_AT, fan));
        k.push((1.0, Pose { y: fan.y + 5.0, scale: 0.96, opacity: 0.0, ..fan }));
        k
    } else {
        let flip = turns(false, card)[0];
        let edge = Pose { x: fan.x * 0.54, y: 42.0, turn: fan.turn * 0.65, scale: 0.93, face: 0.055, opacity: 1.0 };
        vec![
            (0.0, Pose { opacity: 0.0, ..fan }),
            (0.12, fan),
            (flip - 0.15, fan),
            (flip, edge),
            (flip + 0.15, stack),
            (0.81, stack),
            (1.0, Pose { y: 5.0, scale: 0.52, opacity: 0.0, ..stack }),
        ]
    }
}

fn viewport(anchor: RectI, mon: RectI, dpi: f32) -> RectI {
    let x = (anchor.left + anchor.right) / 2;
    let y = (anchor.top + anchor.bottom) / 2;
    let extent = (108.0 * dpi).ceil() as i32;
    RectI { left: (x - extent).max(mon.left), top: (y - extent).max(mon.top), right: (x + extent).min(mon.right), bottom: (y + extent).min(mon.bottom) }
}

const SUITS: [(&str, Rgba); 3] = [("♠", Rgba(29, 35, 49, 255)), ("♥", Rgba(157, 25, 51, 255)), ("♦", Rgba(157, 25, 51, 255))];

fn paint(p: &mut Painter, suit: usize, x: f32, y: f32) {
    let (glyph, ink) = SUITS[suit];
    let face = RectF { x: x + 1.4, y: y + 1.4, w: W - 2.8, h: H - 4.4 };
    p.round_rect(RectF { y: face.y + 2.8, ..face }, 6.0, Rgba(0, 0, 0, 100));
    p.round_rect(face, 6.0, Rgba(251, 247, 237, 255));
    p.round_rect_stroke(face, 6.0, 1.2, Rgba(191, 176, 151, 255));
    p.round_rect_stroke(face.inset(2.4), 4.2, 0.7, Rgba(224, 212, 192, 255));
    let rank = TextStyle { size: 8.0, weight: 700, color: ink, align: Align::Center, ..TextStyle::default() };
    p.text("A", RectF { x: x + 4.0, y: y + 3.5, w: 8.0, h: 10.0 }, &rank);
    p.text("A", RectF { x: x + W - 12.0, y: y + H - 16.0, w: 8.0, h: 10.0 }, &rank);
    let pip = TextStyle { size: 21.0, weight: 600, color: ink, align: Align::Center, ..TextStyle::default() };
    p.text(glyph, RectF { x: x + 5.0, y: y + 7.0, w: W - 10.0, h: 31.0 }, &pip);
}

/// The ace a casino deal turns over on a window: its suit in `ink`.
pub(super) fn paint_ace(p: &mut Painter, ink: Rgba) {
    let face = RectF { x: 1.4, y: 1.4, w: W - 2.8, h: H - 4.4 };
    p.round_rect(RectF { y: face.y + 2.8, ..face }, 6.0, Rgba(0, 0, 0, 100));
    p.round_rect(face, 6.0, Rgba(251, 247, 237, 255));
    p.round_rect_stroke(face, 6.0, 1.2, Rgba(201, 170, 96, 255));
    p.round_rect_stroke(face.inset(2.4), 4.2, 0.7, Rgba(224, 212, 192, 255));
    let rank = TextStyle { size: 8.0, weight: 700, color: ink, align: Align::Center, ..TextStyle::default() };
    p.text("A", RectF { x: 3.5, y: 3.0, w: 8.0, h: 9.0 }, &rank);
    p.text("A", RectF { x: W - 11.5, y: H - 20.5, w: 8.0, h: 9.0 }, &rank);
    // A small suit under each corner's rank, as on a real card.
    let suit = TextStyle { size: 5.5, color: ink, align: Align::Center, ..TextStyle::default() };
    p.text("\u{2665}", RectF { x: 3.5, y: 10.5, w: 8.0, h: 6.0 }, &suit);
    p.text("\u{2665}", RectF { x: W - 11.5, y: H - 13.0, w: 8.0, h: 6.0 }, &suit);
    let pip = TextStyle { size: 21.0, weight: 600, color: ink, align: Align::Center, ..TextStyle::default() };
    p.text("\u{2665}", RectF { x: 5.0, y: 7.0, w: W - 10.0, h: 31.0 }, &pip);
}

pub(super) fn paint_back(p: &mut Painter) {
    let back = RectF { x: 1.4, y: 1.4, w: W - 2.8, h: H - 4.4 };
    p.round_rect(RectF { y: back.y + 2.8, ..back }, 6.0, Rgba(0, 0, 0, 100));
    p.round_rect(back, 6.0, Rgba(53, 74, 99, 255));
    p.round_rect_stroke(back, 6.0, 1.2, Rgba(130, 149, 163, 255));
    p.round_rect_stroke(back.inset(3.2), 3.2, 0.8, Rgba(110, 132, 153, 255));
    let motif = TextStyle { size: 18.0, color: Rgba(145, 164, 182, 255), align: Align::Center, ..TextStyle::default() };
    p.text("\u{25c7}", RectF { x: 4.0, y: 7.0, w: W - 8.0, h: H - 17.0 }, &motif);
}

struct Card {
    group: ContainerVisual,
    front: SpriteVisual,
    back: SpriteVisual,
}

struct Textures {
    dpi: f32,
    fronts: [CompositionDrawingSurface; 3],
    back: CompositionDrawingSurface,
}

pub(super) struct Deck {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    cards: [Card; 3],
    timer: usize,
    textures: Option<Textures>,
    anchor: RectI,
    /// When its cards are gone (tick ms).
    until: u64,
}

impl Deck {
    pub(super) fn new(dev: &RenderDevice) -> Result<Self> {
        let (hwnd, target, root) = make_overlay(dev)?;
        let made = (|| {
            let c = &dev.compositor;
            let make_card = || -> Result<Card> {
                let group = c.CreateContainerVisual()?;
                let front = c.CreateSpriteVisual()?;
                let back = c.CreateSpriteVisual()?;
                group.Children()?.InsertAtTop(&back)?;
                group.Children()?.InsertAtTop(&front)?;
                root.Children()?.InsertAtTop(&group)?;
                Ok(Card { group, front, back })
            };
            let cards = [make_card()?, make_card()?, make_card()?];
            Ok(Self { hwnd, _target: target, root, cards, timer: 0, textures: None, anchor: RectI::default(), until: 0 })
        })();
        if made.is_err() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        made
    }

    /// Whether its cards are still on screen at `now`.
    pub(super) fn busy(&self, now: u64) -> bool {
        self.until > now
    }

    pub(super) fn until(&self) -> u64 {
        self.until
    }

    /// Whether it is still playing on the icon at `anchor`.
    pub(super) fn busy_on(&self, anchor: RectI, now: u64) -> bool {
        self.busy(now) && self.anchor == anchor
    }

    pub(super) fn hide(&mut self) {
        self.until = 0;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), self.timer);
            let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn play(
        &mut self,
        dev: &RenderDevice,
        text: &TextCache,
        theme: &Theme,
        anchor: RectI,
        monitor: RectI,
        dpi: f32,
        size: f32,
        side: Side,
        opening: bool,
        now: u64,
    ) -> Result<()> {
        // Everything about the cards, their paths too, grows with the dock.
        let dpi = dpi * size;
        // Still playing on this icon, the cards turn round from where they
        // are, at once: nothing waits, and nothing jumps back to the start.
        let carry = self.busy_on(anchor, now);
        if carry {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), self.timer);
            }
        } else {
            self.hide();
        }
        let view = viewport(anchor, monitor, dpi);
        if view.width() < 1 || view.height() < 1 {
            return Ok(());
        }
        let (w, h) = ((W * dpi).ceil(), (H * dpi).ceil());
        if self.textures.as_ref().is_none_or(|textures| textures.dpi != dpi) {
            let fronts = [dev.create_surface(w, h)?, dev.create_surface(w, h)?, dev.create_surface(w, h)?];
            for (i, surface) in fronts.iter().enumerate() {
                draw_on(surface, &dev.dwrite, text, theme, dpi, |p| paint(p, i, 0.0, 0.0))?;
            }
            let back = dev.create_surface(w, h)?;
            draw_on(&back, &dev.dwrite, text, theme, dpi, paint_back)?;
            self.textures = Some(Textures { dpi, fronts, back });
        }
        let textures = self.textures.as_ref().unwrap();

        self.root.SetSize(vec2(view.width() as f32, view.height() as f32))?;
        let cx = ((anchor.left + anchor.right) as f32 * 0.5 - view.left as f32).clamp(w * 0.5, (view.width() as f32 - w * 0.5).max(w * 0.5));
        let cy = ((anchor.top + anchor.bottom) as f32 * 0.5 - view.top as f32).clamp(h * 0.5, (view.height() as f32 - h * 0.5).max(h * 0.5));
        let c = &dev.compositor;
        let ms = if opening { DEAL_MS } else { GATHER_MS };
        let duration = TimeSpan { duration: i64::from(ms) * 10_000 };
        let here = HSTRING::from(FROM_HERE);
        let ease = c.CreateCubicBezierEasingFunction(vec2(0.22, 0.73), vec2(0.29, 1.0))?;

        let opacity = HSTRING::from("Opacity");
        let offset = HSTRING::from("Offset");
        let rotation = HSTRING::from("RotationAngleInDegrees");
        let scaling = HSTRING::from("Scale");

        for (i, card) in self.cards.iter().enumerate() {
            let group = &card.group;
            if !carry {
                for property in [&opacity, &offset, &rotation, &scaling] {
                    group.StopAnimation(property)?;
                }
                group.SetOpacity(0.0)?;
            }
            group.SetSize(vec2(w, h))?;
            group.SetCenterPoint(vec3(w * 0.5, h * 0.5, 0.0))?;
            let edges = turns(opening, i);
            for (visual, surface, is_front) in [(&card.front, &textures.fronts[i], true), (&card.back, &textures.back, false)] {
                visual.SetBrush(&c.CreateSurfaceBrushWithSurface(surface)?)?;
                visual.SetSize(vec2(w, h))?;
                // Shown after `turned` half turns, or not.
                let side = |turned: usize| if face_up(opening, turned) == is_front { 1.0 } else { 0.0 };
                let show_side = c.CreateScalarKeyFrameAnimation()?;
                show_side.SetDuration(duration)?;
                if carry {
                    // The side showing now stays up until this card turns.
                    show_side.InsertExpressionKeyFrame(0.0, &here)?;
                    show_side.InsertExpressionKeyFrame(edges[0] - 0.003, &here)?;
                } else {
                    visual.StopAnimation(&opacity)?;
                    visual.SetOpacity(side(0))?;
                    show_side.InsertKeyFrame(0.0, side(0))?;
                    show_side.InsertKeyFrame(edges[0] - 0.003, side(0))?;
                }
                // Each time the card is edge-on, the other side comes up.
                for (k, edge) in edges.iter().enumerate() {
                    show_side.InsertKeyFrame(edge + 0.003, side(k + 1))?;
                    if let Some(next) = edges.get(k + 1) {
                        show_side.InsertKeyFrame(next - 0.003, side(k + 1))?;
                    }
                }
                show_side.InsertKeyFrame(1.0, side(edges.len()))?;
                visual.StartAnimation(&opacity, &show_side)?;
            }
            let alpha = c.CreateScalarKeyFrameAnimation()?;
            let slide = c.CreateVector3KeyFrameAnimation()?;
            let tilt = c.CreateScalarKeyFrameAnimation()?;
            let scale = c.CreateVector3KeyFrameAnimation()?;
            alpha.SetDuration(duration)?;
            slide.SetDuration(duration)?;
            tilt.SetDuration(duration)?;
            scale.SetDuration(duration)?;
            for (t, pose) in keyframes(opening, i) {
                if carry && t == 0.0 {
                    for a in [&alpha, &tilt] {
                        a.InsertExpressionKeyFrame(0.0, &here)?;
                    }
                    for a in [&slide, &scale] {
                        a.InsertExpressionKeyFrame(0.0, &here)?;
                    }
                    continue;
                }
                let (dx, dy) = direction(side, pose.y * dpi, pose.x * dpi);
                alpha.InsertKeyFrameWithEasingFunction(t, pose.opacity, &ease)?;
                slide.InsertKeyFrameWithEasingFunction(t, vec3(cx + dx - w * 0.5, cy + dy - h * 0.5, 0.0), &ease)?;
                tilt.InsertKeyFrameWithEasingFunction(t, pose.turn, &ease)?;
                scale.InsertKeyFrameWithEasingFunction(t, vec3(pose.scale * pose.face, pose.scale, 1.0), &ease)?;
            }
            group.StartAnimation(&opacity, &alpha)?;
            group.StartAnimation(&offset, &slide)?;
            group.StartAnimation(&rotation, &tilt)?;
            group.StartAnimation(&scaling, &scale)?;
        }

        unsafe {
            self.timer = self.timer.wrapping_add(1).max(1);
            if SetTimer(Some(self.hwnd), self.timer, ms + 30, None) != 0 {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, self.timer as isize);
                self.anchor = anchor;
                self.until = now + u64::from(ms) + 30;
                SetWindowPos(self.hwnd, Some(HWND_TOPMOST), view.left, view.top, view.width(), view.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for Deck {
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
    fn dealt_cards_spin_into_a_fan_face_up_and_gather_with_one_turn() {
        for i in 0..3 {
            let opened = keyframes(true, i);
            let closed = keyframes(false, i);
            assert!(opened.windows(2).all(|s| s[0].0 < s[1].0), "{i}: {:?}", opened.iter().map(|k| k.0).collect::<Vec<_>>());
            assert!(closed.windows(2).all(|s| s[0].0 < s[1].0));
            // Edge-on exactly when the side shown changes.
            for open in [true, false] {
                let frames = keyframes(open, i);
                for t in turns(open, i) {
                    assert!(frames.iter().any(|(at, pose)| *at == t && pose.face < 0.06), "{open} {i} {t}");
                }
            }
            assert_eq!(turns(true, i).len(), DEAL_TURNS);
            assert!(face_up(true, DEAL_TURNS) && !face_up(true, 0));
            assert!(face_up(false, 0) && !face_up(false, 1));
            // The fan a deal rests in is the one a gather starts from.
            let rest = opened.iter().find(|k| k.0 == FANNED_AT).unwrap().1;
            assert_eq!((rest.x, rest.y, rest.turn), (closed[1].1.x, closed[1].1.y, closed[1].1.turn));
            assert!(closed[6].1.y < closed[1].1.y);
            assert_eq!(opened.last().unwrap().1.opacity, 0.0);
            assert_eq!(closed[6].1.opacity, 0.0);
        }
        // The middle card turns first on the way out, last on the way back.
        assert!(turns(true, 2)[0] < turns(true, 1)[0] && turns(true, 1)[0] < turns(true, 0)[0]);
        assert!(turns(false, 0)[0] < turns(false, 1)[0] && turns(false, 1)[0] < turns(false, 2)[0]);
    }

    #[test]
    #[ignore = "renders sample cards without any shell app image"]
    fn picture_dock_suit_cards() {
        crate::ui::painter::shot::take("dock-suit-cards", 136, 68, |p| {
            for i in 0..SUITS.len() {
                paint(p, i, 7.0 + i as f32 * 44.0, 10.0);
            }
        });
    }

    #[test]
    fn cards_follow_the_dock_thickness_within_reason() {
        assert_eq!(card_size(48.0), 1.0);
        assert_eq!(card_size(32.0), 32.0 / 48.0);
        assert_eq!(card_size(72.0), 1.5);
        assert_eq!(card_size(10.0), 0.5);
    }

    #[test]
    fn lift_moves_inward_for_each_edge() {
        assert_eq!(direction(Side::Bottom, 51.0, 20.0), (20.0, -51.0));
        assert_eq!(direction(Side::Top, 51.0, 20.0), (20.0, 51.0));
        assert_eq!(direction(Side::Left, 51.0, 20.0), (51.0, 20.0));
        assert_eq!(direction(Side::Right, 51.0, 20.0), (-51.0, 20.0));
    }
}
