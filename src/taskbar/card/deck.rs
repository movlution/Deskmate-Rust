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

const W: f32 = 34.0;
const H: f32 = 46.0;
const DEAL_MS: u32 = 800;
const GATHER_MS: u32 = 580;
/// The part of a deal after which the cards rest in their fan.
const FANNED_AT: f32 = 0.77;
/// How long a dealt deck stays under the next one fading in over it.
const HAND_OVER_MS: u64 = 90;

/// When the next deck on the same icon begins, after one that began at
/// `start` and ends at `until`: a dealt fan hands over to a gather as soon as
/// it rests, as the gather starts from that very fan; anything else waits
/// for the end, so no deck cuts another short.
fn next_start(opening: bool, start: u64, until: u64, next_opening: bool, now: u64) -> u64 {
    if opening && !next_opening { (start + (DEAL_MS as f32 * FANNED_AT) as u64).clamp(now, until) } else { until.max(now) }
}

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

fn reveal(open: bool, card: usize) -> f32 {
    if open { [0.47, 0.38, 0.29][card] } else { [0.41, 0.50, 0.59][card] }
}

fn keyframes(open: bool, card: usize) -> [(f32, Pose); 7] {
    let wing = [-1.0, 1.0, 0.0][card];
    let stack = Pose { x: (card as f32 - 1.0) * 1.3, y: 21.0 + card as f32 * 1.5, turn: (card as f32 - 1.0) * 2.5, scale: 0.70, face: 1.0, opacity: 1.0 };
    let fan = Pose { x: 32.0 * wing, y: if card == 2 { 61.0 } else { 51.0 }, turn: wing * 24.0, scale: 1.0, face: 1.0, opacity: 1.0 };
    let flip = reveal(open, card);
    let edge = Pose { x: fan.x * 0.54, y: 42.0, turn: fan.turn * 0.65, scale: 0.93, face: 0.055, opacity: 1.0 };
    if open {
        [
            (0.0, Pose { y: stack.y - 5.0, opacity: 0.0, ..stack }),
            (0.09, stack),
            (flip - 0.12, stack),
            (flip, edge),
            (flip + 0.15, Pose { y: fan.y + 4.0, turn: fan.turn * 1.12, ..fan }),
            (FANNED_AT, fan),
            (1.0, Pose { y: fan.y + 5.0, scale: 0.96, opacity: 0.0, ..fan }),
        ]
    } else {
        [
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

fn paint_back(p: &mut Painter) {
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
    opening: bool,
    /// When its cards start moving and when they are gone (tick ms).
    start: u64,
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
            Ok(Self { hwnd, _target: target, root, cards, timer: 0, textures: None, anchor: RectI::default(), opening: false, start: 0, until: 0 })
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

    /// Makes way for a deck `next_opening` on the same icon; returns when
    /// that may begin. A fan handing over goes once the next has faded in.
    pub(super) fn hand_over(&mut self, next_opening: bool, now: u64) -> u64 {
        let at = next_start(self.opening, self.start, self.until, next_opening, now);
        let gone = at + HAND_OVER_MS;
        if gone < self.until {
            self.until = gone;
            unsafe {
                SetTimer(Some(self.hwnd), self.timer, (gone - now) as u32, None);
            }
        }
        at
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
        side: Side,
        opening: bool,
        now: u64,
        delay_ms: u32,
    ) -> Result<()> {
        self.hide();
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
        // Waiting for the deck before it on this icon, the cards stay unseen.
        let delay = TimeSpan { duration: i64::from(delay_ms) * 10_000 };
        let ease = c.CreateCubicBezierEasingFunction(vec2(0.22, 0.73), vec2(0.29, 1.0))?;

        let opacity = HSTRING::from("Opacity");
        let offset = HSTRING::from("Offset");
        let rotation = HSTRING::from("RotationAngleInDegrees");
        let scaling = HSTRING::from("Scale");

        for (i, card) in self.cards.iter().enumerate() {
            let group = &card.group;
            for property in [&opacity, &offset, &rotation, &scaling] {
                group.StopAnimation(property)?;
            }
            group.SetSize(vec2(w, h))?;
            group.SetCenterPoint(vec3(w * 0.5, h * 0.5, 0.0))?;
            group.SetOpacity(0.0)?;
            let flip = reveal(opening, i);
            for (visual, surface, is_front) in [(&card.front, &textures.fronts[i], true), (&card.back, &textures.back, false)] {
                visual.StopAnimation(&opacity)?;
                visual.SetBrush(&c.CreateSurfaceBrushWithSurface(surface)?)?;
                visual.SetSize(vec2(w, h))?;
                let (before, after) = if opening == is_front { (0.0, 1.0) } else { (1.0, 0.0) };
                visual.SetOpacity(before)?;
                let show_side = c.CreateScalarKeyFrameAnimation()?;
                show_side.SetDuration(duration)?;
                show_side.SetDelayTime(delay)?;
                show_side.InsertKeyFrame(0.0, before)?;
                show_side.InsertKeyFrame(flip - 0.003, before)?;
                show_side.InsertKeyFrame(flip + 0.003, after)?;
                show_side.InsertKeyFrame(1.0, after)?;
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
            for a in [&alpha, &tilt] {
                a.SetDelayTime(delay)?;
            }
            for a in [&slide, &scale] {
                a.SetDelayTime(delay)?;
            }
            for (t, pose) in keyframes(opening, i) {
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
            if SetTimer(Some(self.hwnd), self.timer, delay_ms + ms + 30, None) != 0 {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, self.timer as isize);
                (self.anchor, self.opening) = (anchor, opening);
                self.start = now + u64::from(delay_ms);
                self.until = self.start + u64::from(ms) + 30;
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
    fn three_cards_fan_out_then_return_in_reverse_order() {
        for i in 0..3 {
            let opened = keyframes(true, i);
            let closed = keyframes(false, i);
            assert!(opened.windows(2).all(|s| s[0].0 < s[1].0));
            assert!(closed.windows(2).all(|s| s[0].0 < s[1].0));
            assert_eq!(opened[5].1.x, closed[1].1.x);
            assert_eq!(opened[3].0, reveal(true, i));
            assert_eq!(closed[3].0, reveal(false, i));
            assert!(opened[3].1.face < 0.06 && closed[3].1.face < 0.06);
            assert!(closed[6].1.y < closed[1].1.y);
            assert_eq!(opened[6].1.opacity, 0.0);
            assert_eq!(closed[6].1.opacity, 0.0);
        }
        assert!(reveal(true, 2) < reveal(true, 1) && reveal(true, 1) < reveal(true, 0));
        assert!(reveal(false, 0) < reveal(false, 1) && reveal(false, 1) < reveal(false, 2));
    }

    #[test]
    fn a_gather_takes_over_a_dealt_fan_and_nothing_else_is_cut_short() {
        let (start, until) = (1_000, 1_000 + DEAL_MS as u64 + 30);
        let fanned = start + (DEAL_MS as f32 * FANNED_AT) as u64;
        // Closed while dealing: the gather waits for the fan, then starts at once.
        assert_eq!(next_start(true, start, until, false, 1_100), fanned);
        assert_eq!(next_start(true, start, until, false, fanned + 50), fanned + 50);
        // Opened again: the next deal waits for this one to end.
        assert_eq!(next_start(true, start, until, true, 1_100), until);
        assert_eq!(next_start(false, start, until, true, 1_100), until);
        assert_eq!(next_start(false, start, until, false, until + 5), until + 5);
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
    fn lift_moves_inward_for_each_edge() {
        assert_eq!(direction(Side::Bottom, 51.0, 20.0), (20.0, -51.0));
        assert_eq!(direction(Side::Top, 51.0, 20.0), (20.0, 51.0));
        assert_eq!(direction(Side::Left, 51.0, 20.0), (51.0, 20.0));
        assert_eq!(direction(Side::Right, 51.0, 20.0), (-51.0, 20.0));
    }
}
