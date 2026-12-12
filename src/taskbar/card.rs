//! Click-through dock feedback. Window outlines follow confirmed native state only.

use std::collections::HashMap;
use std::sync::Once;
use windows::Foundation::{
    TimeSpan,
    Numerics::{Vector2, Vector3},
};
use windows::UI::{
    Color,
    Composition::{CompositionColorBrush, CompositionRoundedRectangleGeometry, ContainerVisual, ShapeVisual, Desktop::DesktopWindowTarget},
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::System::{LibraryLoader::GetModuleHandleW, SystemInformation::GetTickCount64, WinRT::Composition::ICompositorDesktopInterop};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Interface, Result, w};

mod casino;
mod deck;
mod glide;
mod grow;

use super::{Host, bar::BarHit, geometry::Side, tasks::Group, winwatch};
use crate::{
    config::{Rgba, WindowEffect},
    layout::RectI,
    render::device::RenderDevice,
};

/// An app's colour dark enough to read on a white card.
fn darker(c: Rgba) -> Rgba {
    let d = |v: u8| (v as f32 * 0.78).round() as u8;
    Rgba(d(c.0), d(c.1), d(c.2), 255)
}

pub(super) const TIMER: usize = 17;
/// The steps of a casino focus: the ace drawn out of the opening fan, then
/// its flight and the window growing out of it.
pub(super) const TIMER_THROW: usize = 21;
const WAIT_MS: u64 = 2_000;
const LAUNCH_MS: u64 = 5_000;
const CLOSE_MS: u64 = 1_350;
const OPEN_MS: u32 = 320;
const CLOSE_MOTION_MS: u32 = 280;
const WINDOW_INK: Color = Color { A: 230, R: 79, G: 80, B: 83 };
const HINT_MS: u32 = 850;
/// Decks that may play at once, one per icon.
const MAX_DECKS: usize = 4;
const CLASS: windows::core::PCWSTR = w!("DeskmateDockCard");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Launch,
    Focus(isize),
    Minimize(isize),
    Close,
}

#[derive(Default)]
pub(super) struct Feedback {
    outline: Option<Outline>,
    /// The light that flies between an icon and its window.
    glide: Option<glide::Glide>,
    /// The ace thrown between an icon and its window.
    casino: Option<casino::Casino>,
    decks: Vec<deck::Deck>,
    /// Clicks still waiting for Windows' answer, at most one per app.
    pending: Vec<Request>,
    /// A window brought forward only once the ace has been thrown onto it.
    throw: Option<Throw>,
    /// A minimised window coming back out of the ace, the card's place
    /// (screen px) and until when (tick ms): Windows animates it from there.
    min_rect: Option<(isize, RectI, u64)>,
    /// Where each app's window last was, to throw the ace to while it
    /// starts again.
    last_frames: HashMap<String, RectI>,
}

/// A casino focus: the cards are dealt at the click, the ace is thrown
/// once they rest and turns face up on the window's place, and the window
/// grows out of it as it widens and fades.
struct Throw {
    h: isize,
    bar: HWND,
    anchor: RectI,
    key: String,
    /// The window in front at the click: another coming in front means the
    /// user has moved on.
    front: Option<isize>,
    /// Set once the ace is on its way.
    flight: Option<Flight>,
}

struct Flight {
    /// Where the ace lands: the window's place, or the one it comes back to.
    frame: RectI,
    /// When it was thrown (tick ms).
    at: u64,
    revealed: bool,
    /// Whether the window has been asked to come.
    grown: bool,
    /// The window's picture growing out of the card, since when, and when
    /// the window itself was brought in front where it ended.
    growth: Option<(grow::Growth, u64, Option<u64>)>,
}

/// When the ace is drawn out of the fan and thrown, while the fan still
/// opens: the dealer's quick hand, and the window soon after.
const THROW_AT_MS: u64 = 300;
/// How often a thrown ace's show is moved on.
const FLIGHT_TICK_MS: u32 = 15;
/// How long a restored window asks for the card's place to grow out of.
const MIN_RECT_MS: u64 = 1_000;
/// How long the window's picture stays once the window has been asked in
/// front: until the window is there, and at most this.
const SWAP_MS: u64 = 600;

/// Whether window `now` in front, while a show for `target` plays (begun
/// with `then` in front), means the user went elsewhere. Our own windows
/// and the target's own don't count.
fn moved_on(now: isize, target: isize, then: Option<isize>, ours_or_target: bool) -> bool {
    now != target && Some(now) != then && !ours_or_target
}

/// What of a thrown ace's show is due `since` ms after it left: its reveal,
/// and the window growing out of it.
fn throw_due(since: f32, pace: f32) -> (bool, bool) {
    (since >= casino::FLY_MS * pace, since >= casino::GROW_AT * pace)
}

struct Request {
    action: Action,
    anchor: RectI,
    bar: HWND,
    key: String,
    previous: Vec<isize>,
    previous_front: Option<isize>,
    closing: Vec<isize>,
    frame: Option<RectI>,
    cutoff: u64,
    /// When the click came (tick ms).
    started: u64,
    /// Whether the ace already waits where a starting app's window is
    /// likely to come, and since when it was thrown there.
    landed: bool,
    landed_at: u64,
}

enum Resolution {
    Waiting,
    Confirmed(Option<RectI>, bool),
    Unconfirmed,
}

impl Host {
    pub(super) fn start_card(&mut self, bar: usize, group: &Group, action: Action, closing: Vec<isize>) {
        // A newer click on the same app replaces its older one; clicks on
        // other apps keep waiting for their own answer and animation.
        self.card.pending.retain(|p| p.key != group.key);
        let Some(b) = self.bars.get(bar) else { return };
        let Some(index) = self.bar_groups(bar).iter().position(|g| g.key == group.key) else { return };
        let Some(anchor) = b.part_on_screen(BarHit::Task(index)).or_else(|| b.part_on_screen(BarHit::More)) else { return };
        let frame = match action {
            Action::Minimize(h) => frame_of(h),
            Action::Close => closing.iter().find_map(|h| frame_of(*h)),
            _ => None,
        };
        let now = unsafe { GetTickCount64() };
        let hwnd = b.hwnd;
        let request = Request {
            action,
            anchor,
            bar: hwnd,
            key: group.key.clone(),
            previous: group.windows.clone(),
            closing,
            frame,
            previous_front: winwatch::foreground(),
            started: now,
            landed: false,
            landed_at: 0,
            cutoff: now
                + match action {
                    Action::Close => CLOSE_MS,
                    Action::Launch => LAUNCH_MS,
                    _ => WAIT_MS,
                },
        };
        // While an app starts, which can take seconds, the cards show the
        // click was taken; a window that is already there needs none.
        if self.motion && action == Action::Launch {
            self.play_deck(bar, anchor, true);
        }
        // No outline on the icon while waiting: the press and the deck show
        // the click, and an outline that stayed until the app answered
        // looked stuck.
        if unsafe { SetTimer(Some(hwnd), TIMER, 40, None) } != 0 {
            self.card.pending.push(request);
        }
    }

    pub(super) fn close_pending(&self, windows: &[isize]) -> bool {
        self.card.pending.iter().any(|p| p.action == Action::Close && windows.iter().any(|h| p.closing.contains(h)))
    }

    pub(super) fn cancel_card(&mut self) {
        self.finish_throw();
        for p in self.card.pending.drain(..) {
            unsafe {
                let _ = KillTimer(Some(p.bar), TIMER);
            }
        }
        if let Some(outline) = &self.card.outline {
            outline.hide();
        }
        if let Some(glide) = &self.card.glide {
            glide.hide();
        }
        if let Some(casino) = &self.card.casino {
            casino.hide();
        }
        for deck in &mut self.card.decks {
            deck.hide();
        }
    }

    pub(super) fn card_tick(&mut self, hwnd: HWND) {
        let front = winwatch::foreground();
        let now = unsafe { GetTickCount64() };
        self.land_for_launches(hwnd, now);
        let mut answered = Vec::new();
        let mut i = 0;
        while i < self.card.pending.len() {
            let p = &self.card.pending[i];
            let result = if p.bar == hwnd { self.resolve(p, front, now) } else { Resolution::Waiting };
            if matches!(result, Resolution::Waiting) {
                i += 1;
            } else {
                answered.push((self.card.pending.remove(i), result));
            }
        }
        if !self.card.pending.iter().any(|p| p.bar == hwnd) {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER);
            }
        }
        let Some(bar) = self.bar_index(hwnd) else { return };
        for (p, result) in answered {
            if self.motion && matches!(result, Resolution::Confirmed(None, false)) {
                self.play_deck(bar, p.anchor, false);
            }
            // An ace waiting for a window that didn't come goes.
            if p.landed
                && !matches!(result, Resolution::Confirmed(Some(_), true))
                && let Some(c) = &self.card.casino
            {
                c.hide();
            }
            match result {
                Resolution::Confirmed(Some(frame), opening) if self.motion => match self.cfg.window_effect {
                    WindowEffect::Casino => {
                        // A landed ace widens into the window just as it comes.
                        let part = if p.landed { casino::Part::Grow } else { casino::Part::Whole };
                        self.play_casino(frame, p.anchor, &p.key, bar, opening, part);
                    }
                    WindowEffect::Glide => self.play_glide(frame, &p, bar, opening),
                    WindowEffect::Off => {}
                },
                Resolution::Confirmed(_, opening) => self.play_card(p.anchor, p.anchor, bar, opening, Cue::Confirmed),
                Resolution::Unconfirmed => self.play_card(p.anchor, p.anchor, bar, false, Cue::Unconfirmed),
                Resolution::Waiting => {}
            }
        }
    }

    /// Throws the ace of each app still starting on dock `hwnd`, once its
    /// fan opens, to where its window is likely to come, to wait there face
    /// up: the window then grows out of it when it comes, however long the
    /// app takes.
    fn land_for_launches(&mut self, hwnd: HWND, now: u64) {
        if !self.motion || self.cfg.window_effect != WindowEffect::Casino {
            return;
        }
        let Some(bar) = self.bar_index(hwnd) else { return };
        let due: Vec<(String, RectI)> = self
            .card
            .pending
            .iter()
            .filter(|p| p.bar == hwnd && p.action == Action::Launch && !p.landed && now >= p.started + THROW_AT_MS)
            .map(|p| (p.key.clone(), p.anchor))
            .collect();
        for (key, anchor) in due {
            let frame = self.likely_frame(&key, bar);
            let landed = self.play_casino(frame, anchor, &key, bar, true, casino::Part::Land);
            // Only one ace waits at a time: an earlier one is gone now.
            for p in &mut self.card.pending {
                p.landed = landed && p.key == key;
                if p.landed {
                    p.landed_at = now;
                }
            }
        }
    }

    /// Where `key`'s window is likely to come: where it last was, or in
    /// the middle of dock `bar`'s screen.
    fn likely_frame(&self, key: &str, bar: usize) -> RectI {
        if let Some(r) = self.card.last_frames.get(key) {
            return *r;
        }
        let m = self.bars[bar].monitor.rect;
        let (w, h) = (m.width() as f32, m.height() as f32);
        RectI { left: m.left + (w * 0.2) as i32, top: m.top + (h * 0.15) as i32, right: m.right - (w * 0.2) as i32, bottom: m.bottom - (h * 0.2) as i32 }
    }

    /// What Windows has done about click `p` so far.
    fn resolve(&self, p: &Request, front: Option<isize>, now: u64) -> Resolution {
        let result = match p.action {
            Action::Focus(h) if front.is_some_and(|f| f == h || owned_by(f, h)) && !winwatch::is_minimized(h) => Resolution::Confirmed(frame_of(h), true),
            Action::Minimize(h) if winwatch::is_minimized(h) => Resolution::Confirmed(p.frame, false),
            Action::Close if !p.closing.is_empty() && p.closing.iter().all(|h| !visible(*h)) => Resolution::Confirmed(p.frame, false),
            // A window that comes while its ace is still on the way waits
            // for it to land and turn, so it grows out of the card.
            Action::Launch if p.landed && (now.saturating_sub(p.landed_at) as f32) < casino::GROW_AT * super::pace() => Resolution::Waiting,
            Action::Launch => {
                let group = self.tasks.groups().iter().find(|g| g.key == p.key);
                match group.and_then(|g| g.windows.iter().copied().find(|h| (Some(*h) == front && front != p.previous_front) || !p.previous.contains(h))) {
                    Some(h) => Resolution::Confirmed(frame_of(h), true),
                    None => Resolution::Waiting,
                }
            }
            _ => Resolution::Waiting,
        };
        if matches!(result, Resolution::Waiting) && now >= p.cutoff { Resolution::Unconfirmed } else { result }
    }

    /// Deals (`opening`) or gathers the cards at `anchor`, at once. A deck
    /// still playing on that icon turns round from where it is; other
    /// icons' decks play on beside it.
    fn play_deck(&mut self, bar: usize, anchor: RectI, opening: bool) {
        let now = unsafe { GetTickCount64() };
        let decks = &mut self.card.decks;
        let slot = decks.iter().position(|d| d.busy_on(anchor, now)).or_else(|| decks.iter().position(|d| !d.busy(now)));
        let slot = match slot {
            Some(i) => i,
            None if decks.len() < MAX_DECKS => match deck::Deck::new(&self.dev) {
                Ok(deck) => {
                    decks.push(deck);
                    decks.len() - 1
                }
                Err(e) => {
                    crate::log::debug(&format!("dock deck creation failed: {e}"));
                    return;
                }
            },
            // All busy: the one nearest its end makes way.
            None => (0..decks.len()).min_by_key(|&i| decks[i].until()).unwrap_or(0),
        };
        let b = &self.bars[bar];
        if let Err(e) = decks[slot].play(&self.dev, &self.text, &self.theme, anchor, b.monitor.rect, b.monitor.scale, deck::card_size(self.cfg.height_set()), b.side, opening, now)
        {
            crate::log::debug(&format!("dock deck rendering failed: {e}"));
        }
    }

    /// The screens a window effect from dock `bar` onto `frame` spans.
    fn effect_screens(&self, frame: RectI, bar: usize) -> RectI {
        let b = &self.bars[bar];
        let centre = ((frame.left + frame.right) / 2, (frame.top + frame.bottom) / 2);
        let screen = self.bars.iter().map(|bar| bar.monitor.rect).find(|r| r.contains(centre.0, centre.1)).unwrap_or(b.monitor.rect);
        let dock = b.monitor.rect;
        RectI { left: screen.left.min(dock.left), top: screen.top.min(dock.top), right: screen.right.max(dock.right), bottom: screen.bottom.max(dock.bottom) }
    }

    /// The ace off the icon (or off its dealt fan, which is gathered) onto
    /// `frame` (`opening`), or back into the icon, which swallows it.
    fn play_casino(&mut self, frame: RectI, anchor: RectI, key: &str, bar: usize, opening: bool, part: casino::Part) -> bool {
        if self.bars[bar].hiding.place() != super::hide::Place::Out {
            return false;
        }
        if self.card.casino.is_none() {
            match casino::Casino::new(&self.dev) {
                Ok(c) => self.card.casino = Some(c),
                Err(e) => {
                    crate::log::debug(&format!("dock casino creation failed: {e}"));
                    return false;
                }
            }
        }
        let screens = self.effect_screens(frame, bar);
        let size = deck::card_size(self.cfg.height_set());
        let b = &self.bars[bar];
        let (scale, side, pace) = (b.monitor.scale, b.side, super::pace());
        let now = unsafe { GetTickCount64() };
        // Dealt while the app started: the ace comes off the fan, and the
        // other cards go home.
        if part != casino::Part::Land {
            self.card.last_frames.insert(key.to_string(), frame);
        }
        // There is one ace: any other show takes the waiting one away.
        if matches!(part, casino::Part::Whole | casino::Part::Throw) {
            self.card.pending.iter_mut().for_each(|p| p.landed = false);
        }
        let fan = opening && !matches!(part, casino::Part::Reveal | casino::Part::Grow) && self.card.decks.iter().any(|d| d.busy_on(anchor, now));
        let from = fan.then(|| {
            let icon = (((anchor.left + anchor.right) / 2) as f32, ((anchor.top + anchor.bottom) / 2) as f32);
            let (x, y) = casino::fan_top(icon, side, scale * size);
            (x as i32, y as i32)
        });
        if fan {
            self.play_deck(bar, anchor, false);
        }
        let ink = self.icons.accent(key).map(darker).unwrap_or(Rgba(157, 25, 51, 255));
        let played = self.card.casino.as_mut().map(|c| c.play(&self.dev, &self.text, &self.theme, frame, anchor, from, screens, scale, size, side, ink, opening, part, pace));
        if let Some(Err(e)) = played {
            crate::log::debug(&format!("dock casino failed: {e}"));
            return false;
        }
        if !opening {
            self.move_icon_later(bar, Some(key.to_string()), super::motion::Kind::Gulp, (casino::HOME_MS * pace) as u64);
        }
        true
    }

    /// The light out of the icon onto `frame` (`opening`), or back into it,
    /// in the app's own colour; the icon swallows it at the end.
    fn play_glide(&mut self, frame: RectI, p: &Request, bar: usize, opening: bool) {
        let b = &self.bars[bar];
        if b.hiding.place() != super::hide::Place::Out {
            return;
        }
        if self.card.glide.is_none() {
            match glide::Glide::new(&self.dev) {
                Ok(g) => self.card.glide = Some(g),
                Err(e) => {
                    crate::log::debug(&format!("dock glide creation failed: {e}"));
                    return self.play_card(frame, p.anchor, bar, opening, Cue::Window);
                }
            }
        }
        let screens = self.effect_screens(frame, bar);
        let b = &self.bars[bar];
        let accent = self.icons.accent(&p.key).unwrap_or(self.theme.accent);
        let (scale, side, pace) = (b.monitor.scale, b.side, super::pace());
        let played = self.card.glide.as_mut().map(|g| g.play(&self.dev, frame, p.anchor, screens, scale, side, accent, opening, pace));
        if let Some(Err(e)) = played {
            crate::log::debug(&format!("dock glide failed: {e}"));
            return;
        }
        if !opening {
            self.move_icon_later(bar, Some(p.key.clone()), super::motion::Kind::Gulp, (glide::SUCK_MS * pace) as u64);
        }
    }

    fn play_card(&mut self, frame: RectI, anchor: RectI, bar: usize, opening: bool, cue: Cue) {
        let b = &self.bars[bar];
        if !allows_cue(b.hiding.place() == super::hide::Place::Out, cue) {
            return;
        }
        if self.card.outline.is_none() {
            match Outline::new(&self.dev) {
                Ok(outline) => self.card.outline = Some(outline),
                Err(e) => {
                    crate::log::debug(&format!("dock card creation failed: {e}"));
                    return;
                }
            }
        }
        let monitor = if cue == Cue::Window {
            let center = ((frame.left + frame.right) / 2, (frame.top + frame.bottom) / 2);
            self.bars.iter().map(|bar| &bar.monitor).find(|mon| mon.rect.contains(center.0, center.1)).unwrap_or(&b.monitor)
        } else {
            &b.monitor
        };
        let (frame, monitor, cue) = if cue == Cue::Window {
            let clipped = viewport(frame, monitor.rect, monitor.scale);
            if clipped.width() <= 0 || clipped.height() <= 0 { (anchor, &b.monitor, Cue::Confirmed) } else { (frame, monitor, cue) }
        } else {
            (frame, monitor, cue)
        };
        if let Some(card) = &mut self.card.outline {
            if let Err(e) = card.play(&self.dev, frame, anchor, monitor.rect, monitor.scale, self.theme.accent, opening, cue) {
                crate::log::debug(&format!("dock card rendering failed: {e}"));
            }
        }
    }

    pub(super) fn focus_with_card(&mut self, h: isize) {
        // Clicked again while its show plays: the window comes now.
        if self.card.throw.as_ref().is_some_and(|t| t.h == h) {
            return self.finish_throw();
        }
        // The latest click wins: an earlier throw no longer brings its window.
        self.drop_throw();
        if self.motion && self.cfg.window_effect == WindowEffect::Casino && self.deal_for(h) {
            return;
        }
        self.card_for_window(h, Action::Focus(h), Vec::new());
        winwatch::activate(h);
    }

    /// Deals the cards on `h`'s icon and holds its window back until the
    /// ace has been thrown, as in the casino's picture; false when there is
    /// no icon in view to deal from.
    fn deal_for(&mut self, h: isize) -> bool {
        let Some((bar, anchor, key)) = self.icon_of(h) else { return false };
        let hwnd = self.bars[bar].hwnd;
        if unsafe { SetTimer(Some(hwnd), TIMER_THROW, THROW_AT_MS as u32, None) } == 0 {
            return false;
        }
        self.card.pending.retain(|p| p.key != key);
        self.play_deck(bar, anchor, true);
        self.card.throw = Some(Throw { h, bar: hwnd, anchor, key, front: winwatch::foreground(), flight: None });
        true
    }

    /// The next step of a casino focus: throw the ace out of the opening fan,
    /// turn it face up when it lands, then let the window grow out of it:
    /// a minimised one by Windows' own animation from the card's place, any
    /// other as its picture, until the window itself comes where it ends.
    pub(super) fn throw_tick(&mut self, hwnd: HWND) {
        let now = unsafe { GetTickCount64() };
        let Some(mut t) = self.card.throw.take().filter(|t| t.bar == hwnd) else {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_THROW);
            }
            return;
        };
        let bar = self.bar_index(hwnd);
        let pace = super::pace();
        let Some(f) = &mut t.flight else {
            // Out of the opening fan: throw.
            let thrown = bar.and_then(|bar| target_of(t.h).filter(|frame| self.play_casino(*frame, t.anchor, &t.key, bar, true, casino::Part::Throw)));
            match thrown {
                Some(frame) if unsafe { SetTimer(Some(hwnd), TIMER_THROW, FLIGHT_TICK_MS, None) } != 0 => {
                    t.flight = Some(Flight { frame, at: now, revealed: false, grown: false, growth: None });
                    self.card.throw = Some(t);
                }
                _ => {
                    // Nothing to throw onto: the cards go home and the window comes.
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_THROW);
                    }
                    if let Some(bar) = bar {
                        self.play_deck(bar, t.anchor, false);
                    }
                    winwatch::activate(t.h);
                }
            }
            return;
        };
        let since = now.saturating_sub(f.at) as f32;
        let (reveal, grow) = throw_due(since, pace);
        if reveal && !f.revealed {
            f.revealed = true;
            if let Some(bar) = bar {
                self.play_casino(f.frame, t.anchor, &t.key, bar, true, casino::Part::Reveal);
            }
        }
        let mut done = false;
        if grow && !f.grown {
            f.grown = true;
            let landing = self.card.casino.as_ref().and_then(|c| c.landing());
            if winwatch::is_minimized(t.h) {
                if let Some((card, _)) = landing {
                    self.card.min_rect = Some((t.h, card, now + MIN_RECT_MS));
                }
                winwatch::activate(t.h);
                done = true;
            } else {
                match landing.and_then(|(card, above)| frame_of(t.h).and_then(|frame| grow::Growth::start(t.h, card, frame, above))) {
                    Some(g) => f.growth = Some((g, now, None)),
                    None => {
                        winwatch::activate(t.h);
                        done = true;
                    }
                }
            }
        }
        if let Some((g, from, asked)) = &mut f.growth {
            let ms = now.saturating_sub(*from) as f32 / pace;
            g.step(ms);
            match asked {
                None if ms >= casino::GROW_MS => {
                    winwatch::activate(t.h);
                    *asked = Some(now);
                }
                Some(at) => {
                    let front = winwatch::foreground().is_some_and(|w| w == t.h || owned_by(w, t.h));
                    done = (front && now >= *at + 50) || now >= *at + SWAP_MS;
                }
                None => {}
            }
        }
        // Whatever happens, the show ends.
        if !done && since >= (casino::GROW_AT + casino::GROW_MS) * pace + 2_000.0 {
            if !f.growth.as_ref().is_some_and(|g| g.2.is_some()) {
                winwatch::activate(t.h);
            }
            done = true;
        }
        if done {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_THROW);
            }
        } else {
            self.card.throw = Some(t);
        }
    }

    /// Where minimised window `h` comes back from, when it comes out of the
    /// ace (asked by Windows for its animation): once, and only shortly.
    pub(super) fn card_min_rect(&mut self, h: isize) -> Option<RectI> {
        let now = unsafe { GetTickCount64() };
        let (w, r, until) = self.card.min_rect?;
        if now > until {
            self.card.min_rect = None;
            return None;
        }
        (w == h).then(|| {
            self.card.min_rect = None;
            r
        })
    }

    /// Forgets a casino focus that has not finished; an ace still waiting
    /// face down goes with it. Its window doesn't come.
    fn drop_throw(&mut self) -> Option<Throw> {
        let t = self.card.throw.take()?;
        unsafe {
            let _ = KillTimer(Some(t.bar), TIMER_THROW);
        }
        if t.flight.is_some()
            && let Some(c) = &self.card.casino
        {
            c.hide();
        }
        Some(t)
    }

    /// Ends a casino focus at once and brings its window, unless that has
    /// been done: the show must never keep a window away.
    fn finish_throw(&mut self) {
        let Some(t) = self.drop_throw() else { return };
        let asked = t.flight.as_ref().is_some_and(|f| f.growth.as_ref().is_some_and(|g| g.2.is_some()));
        if !asked {
            winwatch::activate(t.h);
        }
    }

    /// Another window came in front while a casino focus plays: the user
    /// has moved on, and the show ends without bringing its window.
    pub(super) fn throw_front_changed(&mut self, front: Option<isize>) {
        let Some(t) = &self.card.throw else { return };
        let asked = t.flight.as_ref().is_some_and(|f| f.growth.as_ref().is_some_and(|g| g.2.is_some()));
        if let Some(f) = front
            && !asked
            && moved_on(f, t.h, t.front, self.is_ours(f) || owned_by(f, t.h))
        {
            self.drop_throw();
        }
    }

    /// The dock showing `h`'s icon, where the icon is, and its app's key.
    fn icon_of(&self, h: isize) -> Option<(usize, RectI, String)> {
        let group = &self.tasks.groups()[self.tasks.group_of(h)?];
        let (bar, index) = self
            .bars
            .iter()
            .enumerate()
            .filter(|(_, b)| b.hiding.place() == super::hide::Place::Out)
            .find_map(|(i, _)| self.bar_groups(i).iter().position(|g| g.key == group.key).map(|n| (i, n)))?;
        let b = &self.bars[bar];
        let anchor = b.part_on_screen(BarHit::Task(index)).or_else(|| b.part_on_screen(BarHit::More))?;
        Some((bar, anchor, group.key.clone()))
    }

    pub(super) fn minimize_with_card(&mut self, h: isize) {
        self.card_for_window(h, Action::Minimize(h), Vec::new());
        winwatch::minimize(h);
    }

    pub(super) fn card_for_window(&mut self, h: isize, action: Action, closing: Vec<isize>) {
        let Some(group) = self.tasks.group_of(h).map(|i| self.tasks.groups()[i].clone()) else { return };
        let bar = self.bars.iter().enumerate().find(|(i, b)| b.hiding.place() == super::hide::Place::Out && self.bar_groups(*i).iter().any(|g| g.key == group.key)).map(|(i, _)| i);
        if let Some(i) = bar {
            self.start_card(i, &group, action, closing);
        }
    }
}

fn visible(h: isize) -> bool {
    unsafe { IsWindowVisible(HWND(h as *mut _)).as_bool() }
}

fn owned_by(foreground: isize, owner: isize) -> bool {
    unsafe { GetAncestor(HWND(foreground as *mut _), GA_ROOTOWNER).0 as isize == owner }
}

/// Where `h` is, or, while minimised, where it comes back to.
fn target_of(h: isize) -> Option<RectI> {
    if !winwatch::is_minimized(h) {
        return frame_of(h);
    }
    let hwnd = HWND(h as *mut _);
    let mut place = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(hwnd, &mut place).ok()? };
    let normal = place.rcNormalPosition;
    // The normal place is in work-area terms; it comes back maximised
    // when it went down so.
    let mon = unsafe { MonitorFromRect(&normal, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let info = unsafe { GetMonitorInfoW(mon, &mut info).as_bool() }.then_some(info)?;
    let r = restored_rect(normal, info.rcWork, info.rcMonitor, place.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0);
    (r.width() >= 48 && r.height() >= 48).then_some(r)
}

/// The screen rectangle a minimised window comes back to, from its normal
/// place in work-area terms.
fn restored_rect(normal: RECT, work: RECT, monitor: RECT, maximised: bool) -> RectI {
    if maximised {
        return RectI { left: work.left, top: work.top, right: work.right, bottom: work.bottom };
    }
    let (dx, dy) = (work.left - monitor.left, work.top - monitor.top);
    RectI { left: normal.left + dx, top: normal.top + dy, right: normal.right + dx, bottom: normal.bottom + dy }
}

fn frame_of(h: isize) -> Option<RectI> {
    if !visible(h) || winwatch::is_minimized(h) {
        return None;
    }
    let mut r = RECT::default();
    unsafe {
        DwmGetWindowAttribute(HWND(h as *mut _), DWMWA_EXTENDED_FRAME_BOUNDS, (&mut r as *mut RECT).cast(), size_of::<RECT>() as u32).ok()?;
    }
    let r = RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
    (r.width() >= 48 && r.height() >= 48).then_some(r)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cue {
    Confirmed,
    Unconfirmed,
    Window,
}

fn allows_cue(dock_visible: bool, cue: Cue) -> bool {
    dock_visible || cue == Cue::Window
}

struct Outline {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    frame: ShapeVisual,
    geometry: CompositionRoundedRectangleGeometry,
    color: CompositionColorBrush,
    corners: ShapeVisual,
    segments: Vec<CompositionRoundedRectangleGeometry>,
    cross: ShapeVisual,
    timer: usize,
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER => unsafe {
            if wp.0 == GetWindowLongPtrW(hwnd, GWLP_USERDATA) as usize {
                let _ = KillTimer(Some(hwnd), wp.0);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

pub(in crate::taskbar) fn make_overlay(dev: &RenderDevice) -> Result<(HWND, DesktopWindowTarget, ContainerVisual)> {
    let hwnd = overlay_window()?;
    let built = (|| {
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, true)? };
        let root = c.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        Ok((hwnd, target, root))
    })();
    if built.is_err() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    built
}

/// A hidden, click-through, never-activated window above the others, with
/// no animations of its own.
fn overlay_window() -> Result<HWND> {
    static CLASS_ONCE: Once = Once::new();
    let instance = unsafe { GetModuleHandleW(None)? };
    CLASS_ONCE.call_once(|| unsafe {
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            ..Default::default()
        });
    });
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            w!("Deskmate dock card"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )?
    };
    unsafe {
        if let Err(e) = SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA) {
            let _ = DestroyWindow(hwnd);
            return Err(e);
        }
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, (&on as *const BOOL).cast(), size_of::<BOOL>() as u32);
    }
    Ok(hwnd)
}

impl Outline {
    fn new(dev: &RenderDevice) -> Result<Self> {
        let (hwnd, target, root) = make_overlay(dev)?;
        let c = &dev.compositor;
        let built = (|| {
            let frame = c.CreateShapeVisual()?;
            let geometry = c.CreateRoundedRectangleGeometry()?;
            let stroke = c.CreateSpriteShapeWithGeometry(&geometry)?;
            let color = c.CreateColorBrush()?;
            stroke.SetStrokeBrush(&color)?;
            stroke.SetStrokeThickness(3.0)?;
            frame.Shapes()?.Append(&stroke)?;
            root.Children()?.InsertAtTop(&frame)?;

            let corners = c.CreateShapeVisual()?;
            let ink = c.CreateColorBrushWithColor(WINDOW_INK)?;
            let mut segments = Vec::with_capacity(8);
            for _ in 0..8 {
                let segment = c.CreateRoundedRectangleGeometry()?;
                let shape = c.CreateSpriteShapeWithGeometry(&segment)?;
                shape.SetFillBrush(&ink)?;
                corners.Shapes()?.Append(&shape)?;
                segments.push(segment);
            }
            root.Children()?.InsertAtTop(&corners)?;

            let cross = c.CreateShapeVisual()?;
            let error_brush = c.CreateColorBrushWithColor(Color { A: 255, R: 255, G: 120, B: 122 })?;
            for angle in [-45.0, 45.0] {
                let line = c.CreateRoundedRectangleGeometry()?;
                line.SetSize(Vector2 { x: 14.0, y: 2.5 })?;
                line.SetOffset(Vector2 { x: 2.0, y: 8.0 })?;
                line.SetCornerRadius(Vector2 { x: 1.0, y: 1.0 })?;
                let shape = c.CreateSpriteShapeWithGeometry(&line)?;
                shape.SetFillBrush(&error_brush)?;
                shape.SetCenterPoint(Vector2 { x: 9.0, y: 9.0 })?;
                shape.SetRotationAngleInDegrees(angle)?;
                cross.Shapes()?.Append(&shape)?;
            }
            root.Children()?.InsertAtTop(&cross)?;
            Ok(Self { hwnd, _target: target, root, frame, geometry, color, corners, segments, cross, timer: 0 })
        })();
        if built.is_err() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        built
    }

    fn hide(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), self.timer);
            let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn play(&mut self, dev: &RenderDevice, frame: RectI, anchor: RectI, mon: RectI, dpi: f32, ink: Rgba, opening: bool, cue: Cue) -> Result<()> {
        self.hide();
        let bounds = viewport(frame, mon, dpi);
        if bounds.width() <= 0 || bounds.height() <= 0 {
            return Ok(());
        }
        let size = Vector2 { x: bounds.width() as f32, y: bounds.height() as f32 };
        self.root.SetSize(size)?;
        self.frame.SetSize(size)?;
        self.cross.SetSize(size)?;
        let w0 = frame.width() as f32;
        let h0 = frame.height() as f32;
        let origin = Vector3 { x: (frame.left - bounds.left) as f32, y: (frame.top - bounds.top) as f32, z: 0.0 };
        self.frame.SetOpacity(match cue {
            Cue::Window => 0.0,
            _ => 1.0,
        })?;
        self.frame.SetOffset(origin)?;
        self.geometry.SetOffset(Vector2 { x: 2.0 * dpi, y: 2.0 * dpi })?;
        self.geometry.SetSize(Vector2 { x: (w0 - 4.0 * dpi).max(1.0), y: (h0 - 4.0 * dpi).max(1.0) })?;
        let radius = 9.0 * dpi;
        self.geometry.SetCornerRadius(Vector2 { x: radius, y: radius })?;
        let Rgba(r, g, b, _) = ink;
        let color = if cue == Cue::Unconfirmed { Color { A: 255, R: 255, G: 120, B: 122 } } else { Color { A: 255, R: r, G: g, B: b } };
        self.color.SetColor(color)?;
        self.cross.SetOpacity(if cue == Cue::Unconfirmed { 1.0 } else { 0.0 })?;
        self.cross.SetOffset(Vector3 { x: origin.x + w0 - 17.0, y: origin.y, z: 0.0 })?;
        let ms = match cue {
            Cue::Window if opening => OPEN_MS,
            Cue::Window => CLOSE_MOTION_MS,
            Cue::Unconfirmed => HINT_MS,
            Cue::Confirmed => 180,
        };
        let opacity = HSTRING::from("Opacity");
        let scale_key = HSTRING::from("Scale");
        let offset = HSTRING::from("Offset");
        for property in [&opacity, &scale_key, &offset] {
            self.corners.StopAnimation(property)?;
        }
        self.corners.SetOpacity(0.0)?;
        if cue == Cue::Window {
            self.corners.SetSize(size)?;
            self.corners.SetCenterPoint(Vector3 { x: w0 / 2.0, y: h0 / 2.0, z: 0.0 })?;
            let width = 3.0 * dpi;
            let leg = (26.0 * dpi).min(w0.min(h0) * 0.24);
            let inset = 3.0 * dpi;
            let radius = width * 0.5;
            for (i, pair) in self.segments.chunks_exact(2).enumerate() {
                let right = i % 2 != 0;
                let bottom = i >= 2;
                let x = if right { w0 - inset - width } else { inset };
                let y = if bottom { h0 - inset - width } else { inset };
                for (segment, position, size) in [
                    (&pair[0], Vector2 { x: if right { x + width - leg } else { x }, y }, Vector2 { x: leg, y: width }),
                    (&pair[1], Vector2 { x, y: if bottom { y + width - leg } else { y } }, Vector2 { x: width, y: leg }),
                ] {
                    segment.SetOffset(position)?;
                    segment.SetSize(size)?;
                    segment.SetCornerRadius(Vector2 { x: radius, y: radius })?;
                }
            }
            let c = &dev.compositor;
            let dur = TimeSpan { duration: i64::from(ms) * 10_000 };
            let ease = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.38, y: 0.0 }, Vector2 { x: 0.24, y: 1.0 })?;
            let fade = c.CreateScalarKeyFrameAnimation()?;
            fade.SetDuration(dur)?;
            fade.InsertKeyFrame(0.0, 0.0)?;
            fade.InsertKeyFrameWithEasingFunction(0.32, 0.94, &ease)?;
            fade.InsertKeyFrameWithEasingFunction(1.0, 0.0, &ease)?;

            let scale = c.CreateVector3KeyFrameAnimation()?;
            scale.SetDuration(dur)?;
            let pose = |s| Vector3 { x: s, y: s, z: 1.0 };
            let (from, to) = if opening { (0.94, 1.0) } else { (1.0, 0.92) };
            scale.InsertKeyFrame(0.0, pose(from))?;
            scale.InsertKeyFrameWithEasingFunction(1.0, pose(to), &ease)?;

            let slide = c.CreateVector3KeyFrameAnimation()?;
            slide.SetDuration(dur)?;
            let target = shift_toward(frame, anchor, dpi);
            let displaced = Vector3 { x: origin.x + target.0, y: origin.y + target.1, z: 0.0 };
            let (from, to) = if opening { (displaced, origin) } else { (origin, displaced) };
            slide.InsertKeyFrame(0.0, from)?;
            slide.InsertKeyFrameWithEasingFunction(1.0, to, &ease)?;
            self.corners.StartAnimation(&opacity, &fade)?;
            self.corners.StartAnimation(&scale_key, &scale)?;
            self.corners.StartAnimation(&offset, &slide)?;
        }
        unsafe {
            self.timer = self.timer.wrapping_add(1).max(1);
            if SetTimer(Some(self.hwnd), self.timer, ms + 20, None) != 0 {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, self.timer as isize);
                SetWindowPos(self.hwnd, Some(HWND_TOPMOST), bounds.left, bounds.top, bounds.width(), bounds.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
            }
        }
        Ok(())
    }
}

impl Drop for Outline {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn viewport(frame: RectI, mon: RectI, dpi: f32) -> RectI {
    let pad = (36.0 * dpi).ceil() as i32;
    RectI { left: (frame.left - pad).max(mon.left), top: (frame.top - pad).max(mon.top), right: (frame.right + pad).min(mon.right), bottom: (frame.bottom + pad).min(mon.bottom) }
}

fn shift_toward(frame: RectI, anchor: RectI, dpi: f32) -> (f32, f32) {
    let delta = |a, b, c, d| ((a - c) + (b - d)) as f32 * 0.14;
    let limit = 28.0 * dpi;
    (delta(anchor.left, anchor.right, frame.left, frame.right).clamp(-limit, limit), delta(anchor.top, anchor.bottom, frame.top, frame.bottom).clamp(-limit, limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "draws a non-activating card over its own test-only surface"]
    fn live_casino_deals_and_takes_back() {
        use crate::config::{Backdrop, Theme};
        use crate::taskbar::flyout::{Flyout, FlyoutKind};
        use crate::ui::painter::TextCache;
        use std::time::{Duration, Instant};

        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let monitor = crate::monitors::cursor_monitor().unwrap();
        let x = (monitor.rect.left + monitor.rect.right) / 2;
        let y = (monitor.rect.top + monitor.rect.bottom) / 2;
        let anchor = RectI { left: x, top: y, right: x + 32, bottom: y + 24 };
        let theme = Theme { backdrop: Backdrop::Solid, tint: Rgba(22, 25, 31, 255), ..Theme::default() };
        let background = Flyout::open(&dev, &theme, FlyoutKind::QuickSettings, anchor, &monitor, Side::Bottom, (620.0, 420.0)).unwrap();
        background.draw(&dev, &TextCache::default(), &theme, |_| {}).unwrap();
        unsafe {
            SetWindowPos(background.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
        }
        let mut raw = RECT::default();
        unsafe {
            GetWindowRect(background.hwnd, &mut raw).unwrap();
        }
        // Only our own fixture is ever read back.
        let owned = RectI { left: raw.left + 22, top: raw.top + 22, right: raw.right - 22, bottom: raw.bottom - 22 };
        let frame = RectI { left: owned.left + 120, top: owned.top + 40, right: owned.right - 120, bottom: owned.bottom - 150 };
        let cx = (owned.left + owned.right) / 2;
        let cell = RectI { left: cx - 20, top: owned.bottom - 70, right: cx + 20, bottom: owned.bottom - 30 };
        let pump = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                unsafe {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        pump(500);
        let before = crate::tools::capture::grab(owned).unwrap().px;
        let shots = std::env::var("NP_SHOTS").ok();
        let mut casino = casino::Casino::new(&dev).expect("create the casino window");
        for (opening, times) in [(true, [120u64, 230, 150, 150, 150]), (false, [120, 150, 150, 150, 150])] {
            casino
                .play(
                    &dev,
                    &TextCache::default(),
                    &theme,
                    frame,
                    cell,
                    None,
                    monitor.rect,
                    monitor.scale,
                    1.0,
                    Side::Bottom,
                    Rgba(24, 143, 70, 255),
                    opening,
                    casino::Part::Whole,
                    1.0,
                )
                .expect("play the casino");
            pump(0);
            let mut changed_most = 0;
            let mut at = 0;
            for (n, wait) in times.into_iter().enumerate() {
                pump(wait);
                at += wait;
                let shot = crate::tools::capture::grab(owned).unwrap().px;
                let changed = before.chunks_exact(4).zip(shot.chunks_exact(4)).filter(|(a, b)| a[..3] != b[..3]).count();
                println!("opening={opening} at {at} ms: changed {changed}");
                changed_most = changed_most.max(changed);
                if let Some(dir) = &shots {
                    let name = format!("{dir}/casino-{}-{n}-{}x{}.raw", if opening { "open" } else { "close" }, owned.width(), owned.height());
                    let mut px = shot.clone();
                    px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                    std::fs::write(name, px).unwrap();
                }
            }
            assert!(changed_most > 1000, "the casino drew too little: {changed_most}");
            pump(700);
        }
        // In two steps: the thrown ace waits face down for its window, then turns;
        // for a starting app it waits face up, and grows into the window where
        // it came, not quite where it was expected.
        let came = RectI { left: frame.left + 60, top: frame.top + 20, right: frame.right + 40, bottom: frame.bottom + 30 };
        for (part, wait, name, at) in [
            (casino::Part::Throw, 700u64, "hold", frame),
            (casino::Part::Reveal, 140, "reveal", frame),
            (casino::Part::Land, 1_200, "landed", frame),
            (casino::Part::Grow, 200, "grow", came),
        ] {
            casino
                .play(&dev, &TextCache::default(), &theme, at, cell, None, monitor.rect, monitor.scale, 1.0, Side::Bottom, Rgba(24, 143, 70, 255), true, part, 1.0)
                .expect("play a part of the casino");
            pump(wait);
            let shot = crate::tools::capture::grab(owned).unwrap().px;
            let changed = before.chunks_exact(4).zip(shot.chunks_exact(4)).filter(|(a, b)| a[..3] != b[..3]).count();
            println!("{name}: changed {changed}");
            assert!(changed > 500, "the {name} showed too little: {changed}");
            if let Some(dir) = &shots {
                let mut px = shot.clone();
                px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                std::fs::write(format!("{dir}/casino-{name}-{}x{}.raw", owned.width(), owned.height()), px).unwrap();
            }
        }
        pump(900);
    }

    #[test]
    #[ignore = "draws a non-activating card and a picture of its own window over its own test-only surface"]
    fn live_window_grows_out_of_the_ace() {
        use crate::config::{Backdrop, Theme};
        use crate::taskbar::flyout::{Flyout, FlyoutKind};
        use crate::ui::painter::TextCache;
        use std::time::{Duration, Instant};

        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let monitor = crate::monitors::cursor_monitor().unwrap();
        let x = (monitor.rect.left + monitor.rect.right) / 2;
        let y = (monitor.rect.top + monitor.rect.bottom) / 2;
        let anchor = RectI { left: x, top: y, right: x + 32, bottom: y + 24 };
        let pump = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                unsafe {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        // The "app": a light window of our own, covered by a dark one.
        let light = Theme { backdrop: Backdrop::Solid, tint: Rgba(214, 226, 240, 255), ..Theme::default() };
        let app = Flyout::open(&dev, &light, FlyoutKind::QuickSettings, anchor, &monitor, Side::Bottom, (420.0, 300.0)).unwrap();
        app.draw(&dev, &TextCache::default(), &light, |_| {}).unwrap();
        let dark = Theme { backdrop: Backdrop::Solid, tint: Rgba(22, 25, 31, 255), ..Theme::default() };
        let cover = Flyout::open(&dev, &dark, FlyoutKind::QuickSettings, anchor, &monitor, Side::Bottom, (620.0, 420.0)).unwrap();
        cover.draw(&dev, &TextCache::default(), &dark, |_| {}).unwrap();
        unsafe {
            SetWindowPos(app.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
            SetWindowPos(cover.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
        }
        pump(400);
        let mut raw = RECT::default();
        unsafe {
            GetWindowRect(cover.hwnd, &mut raw).unwrap();
        }
        let owned = RectI { left: raw.left + 22, top: raw.top + 22, right: raw.right - 22, bottom: raw.bottom - 22 };
        let frame = frame_of(app.hwnd.0 as isize).expect("the app window has a frame");
        let cx = (owned.left + owned.right) / 2;
        let cell = RectI { left: cx - 20, top: owned.bottom - 70, right: cx + 20, bottom: owned.bottom - 30 };
        let theme = dark;
        let mut casino = casino::Casino::new(&dev).unwrap();
        casino
            .play(&dev, &TextCache::default(), &theme, frame, cell, None, monitor.rect, monitor.scale, 1.0, Side::Bottom, Rgba(24, 143, 70, 255), true, casino::Part::Throw, 1.0)
            .unwrap();
        pump(320);
        casino
            .play(&dev, &TextCache::default(), &theme, frame, cell, None, monitor.rect, monitor.scale, 1.0, Side::Bottom, Rgba(24, 143, 70, 255), true, casino::Part::Reveal, 1.0)
            .unwrap();
        pump(casino::GROW_AT as u64 - casino::FLY_MS as u64);
        let (card, above) = casino.landing().expect("the ace landed");
        let growth = grow::Growth::start(app.hwnd.0 as isize, card, frame, above).expect("a picture of our window");
        let start = Instant::now();
        let shots = std::env::var("NP_SHOTS").ok();
        let mut light_px = Vec::new();
        for (n, at) in [40u64, 110, 180, 300].into_iter().enumerate() {
            while start.elapsed() < Duration::from_millis(at) {
                growth.step(start.elapsed().as_millis() as f32);
                pump(12);
            }
            let shot = crate::tools::capture::grab(owned).unwrap().px;
            light_px.push(shot.chunks_exact(4).filter(|p| p[0] > 180 && p[1] > 180 && p[2] > 180).count());
            if let Some(dir) = &shots {
                let mut px = shot.clone();
                px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                std::fs::write(format!("{dir}/grow-{n}-{}x{}.raw", owned.width(), owned.height()), px).unwrap();
            }
        }
        println!("light pixels as it grows: {light_px:?}");
        assert!(light_px[3] > light_px[0] * 3, "the window's picture grows: {light_px:?}");
    }

    #[test]
    #[ignore = "draws a non-activating card over its own test-only surface"]
    fn live_glide_flies_out_and_is_drawn_back() {
        use crate::config::{Backdrop, Theme};
        use crate::taskbar::flyout::{Flyout, FlyoutKind};
        use crate::ui::painter::TextCache;
        use std::time::{Duration, Instant};

        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let monitor = crate::monitors::cursor_monitor().unwrap();
        let x = (monitor.rect.left + monitor.rect.right) / 2;
        let y = (monitor.rect.top + monitor.rect.bottom) / 2;
        let anchor = RectI { left: x, top: y, right: x + 32, bottom: y + 24 };
        let theme = Theme { backdrop: Backdrop::Solid, tint: Rgba(22, 25, 31, 255), ..Theme::default() };
        let background = Flyout::open(&dev, &theme, FlyoutKind::QuickSettings, anchor, &monitor, Side::Bottom, (620.0, 420.0)).unwrap();
        background.draw(&dev, &TextCache::default(), &theme, |_| {}).unwrap();
        unsafe {
            SetWindowPos(background.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
        }
        let mut raw = RECT::default();
        unsafe {
            GetWindowRect(background.hwnd, &mut raw).unwrap();
        }
        // Only our own fixture is ever read back.
        let owned = RectI { left: raw.left + 22, top: raw.top + 22, right: raw.right - 22, bottom: raw.bottom - 22 };
        let frame = RectI { left: owned.left + 120, top: owned.top + 40, right: owned.right - 120, bottom: owned.bottom - 150 };
        let cx = (owned.left + owned.right) / 2;
        let cell = RectI { left: cx - 20, top: owned.bottom - 70, right: cx + 20, bottom: owned.bottom - 30 };
        let pump = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                unsafe {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        pump(500);
        let before = crate::tools::capture::grab(owned).unwrap().px;
        let shots = std::env::var("NP_SHOTS").ok();
        let mut glide = glide::Glide::new(&dev).expect("create the glide window");
        for (opening, times) in [(true, [60u64, 60, 60, 120, 200]), (false, [100, 100, 100, 120, 200])] {
            glide.play(&dev, frame, cell, monitor.rect, monitor.scale, Side::Bottom, Rgba(31, 184, 90, 255), opening, 1.0).expect("play the glide");
            let mut changed_most = 0;
            let mut at = 0;
            for (n, wait) in times.into_iter().enumerate() {
                pump(wait);
                at += wait;
                assert_ne!(winwatch::foreground(), Some(glide_hwnd(&glide)), "glide must not take focus");
                let shot = crate::tools::capture::grab(owned).unwrap().px;
                let changed = before.chunks_exact(4).zip(shot.chunks_exact(4)).filter(|(a, b)| a[..3] != b[..3]).count();
                println!("opening={opening} at {at} ms: changed {changed}");
                changed_most = changed_most.max(changed);
                if let Some(dir) = &shots {
                    let name = format!("{dir}/glide-{}-{n}-{}x{}.raw", if opening { "open" } else { "close" }, owned.width(), owned.height());
                    let mut px = shot.clone();
                    px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                    std::fs::write(name, px).unwrap();
                }
            }
            assert!(changed_most > 2000, "the glide drew too little: {changed_most}");
            pump(500);
            assert!(!unsafe { IsWindowVisible(HWND(glide_hwnd(&glide) as *mut _)).as_bool() }, "glide must hide after playing");
        }
    }

    fn glide_hwnd(g: &glide::Glide) -> isize {
        g.hwnd().0 as isize
    }

    #[test]
    #[ignore = "draws a non-activating card over its own test-only surface"]
    fn live_card_renders_and_cleans_up() {
        use crate::config::{Backdrop, Theme};
        use crate::taskbar::{
            flyout::{Flyout, FlyoutKind},
            geometry::Side,
        };
        use crate::ui::painter::TextCache;
        use std::time::{Duration, Instant};

        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let monitor = crate::monitors::cursor_monitor().unwrap();
        let x = (monitor.rect.left + monitor.rect.right) / 2;
        let y = (monitor.rect.top + monitor.rect.bottom) / 2;
        let anchor = RectI { left: x, top: y, right: x + 32, bottom: y + 24 };
        let theme = Theme { backdrop: Backdrop::Solid, tint: Rgba(22, 25, 31, 255), ..Theme::default() };
        let background = Flyout::open(&dev, &theme, FlyoutKind::QuickSettings, anchor, &monitor, Side::Bottom, (520.0, 300.0)).unwrap();
        background.draw(&dev, &TextCache::default(), &theme, |_| {}).unwrap();
        unsafe {
            SetWindowPos(background.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
        }
        let mut raw = RECT::default();
        unsafe {
            GetWindowRect(background.hwnd, &mut raw).unwrap();
        }
        let owned = RectI { left: raw.left + 22, top: raw.top + 22, right: raw.right - 22, bottom: raw.bottom - 22 };
        let bracket = RectI { left: owned.left + 70, top: owned.top + 46, right: owned.right - 70, bottom: owned.bottom - 46 };
        let pump = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                unsafe {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        pump(500);
        let before = crate::tools::capture::grab(owned).unwrap().px;
        println!("Windows client animations enabled: {}", crate::window::motion::enabled());
        let mut card = Outline::new(&dev).expect("create card compositor window");
        for opening in [true, false] {
            card.play(&dev, bracket, anchor, monitor.rect, monitor.scale, Rgba(96, 204, 255, 255), opening, Cue::Window).expect("play animated card");
            pump(132);
            assert_ne!(winwatch::foreground(), Some(card.hwnd.0 as isize), "card must not take focus");
            assert!(unsafe { IsWindowVisible(card.hwnd).as_bool() }, "card window must be visible");
            let during = crate::tools::capture::grab(owned).unwrap().px;
            let changed = before.chunks_exact(4).zip(during.chunks_exact(4)).filter(|(a, b)| a[..3] != b[..3]).count();
            println!("Opening={opening}; changed fixture pixels={changed}");
            assert!(changed > 100, "window corners did not produce visible pixels");
            let brightest = before.chunks_exact(4).zip(during.chunks_exact(4)).filter(|(a, b)| a[..3] != b[..3]).flat_map(|(_, b)| b[..3].iter().copied()).max().unwrap();
            assert!(brightest <= 85, "window motion must not brighten the frame: {brightest}");
            let center = (owned.width() as usize * (owned.height() as usize / 2) + owned.width() as usize / 2) * 4;
            assert_eq!(before[center..center + 3], during[center..center + 3], "no tint over content");
            pump(650);
            assert!(!unsafe { IsWindowVisible(card.hwnd).as_bool() }, "card must hide after animation");
        }
        let a = RectI { left: bracket.left + 92, top: bracket.bottom - 18, right: bracket.left + 124, bottom: bracket.bottom + 6 };
        let mut mini = deck::Deck::new(&dev).expect("create the miniature card deck");
        for opening in [true, false] {
            mini.play(&dev, &TextCache::default(), &theme, a, monitor.rect, monitor.scale, 1.0, Side::Bottom, opening, 0).expect("show the deck");
            if opening {
                pump(105);
                let early = crate::tools::capture::grab(owned).unwrap().px;
                let (backs, fronts) = early.chunks_exact(4).zip(before.chunks_exact(4)).filter(|(a, b)| a[..3] != b[..3]).fold((0, 0), |(backs, fronts), (p, _)| {
                    (backs + usize::from(p[0] > p[2].saturating_add(10) && p[1] >= 40), fronts + usize::from(p[2] >= 180 && p[1] >= 165 && p[0] >= 140))
                });
                assert!(backs > 150 && fronts == 0, "early deck must show backs only: {backs}, {fronts}");
                pump(365);
            } else {
                pump(165);
            }
            assert_ne!(winwatch::foreground(), Some(mini.hwnd().0 as isize), "deck must not take focus");
            assert!(unsafe { IsWindowVisible(mini.hwnd()).as_bool() }, "miniature deck must be visible");
            let during = crate::tools::capture::grab(owned).unwrap().px;
            let changed = before.chunks_exact(4).zip(during.chunks_exact(4)).filter(|(a, b)| a[..3] != b[..3]).count();
            println!("Deck opening={opening}; visible fixture pixels={changed}");
            assert!(changed > 650, "miniature cards were not drawn");
            let fronts = during.chunks_exact(4).zip(before.chunks_exact(4)).filter(|(p, b)| p[..3] != b[..3] && p[2] >= 180 && p[1] >= 165 && p[0] >= 140).count();
            assert!(fronts > 250, "aces must be visible during the fan: {fronts}");
            pump(620);
            assert!(!unsafe { IsWindowVisible(mini.hwnd()).as_bool() }, "deck must hide after animation");
        }
    }

    #[test]
    fn only_another_window_in_front_ends_a_show_without_its_window() {
        // The window that was in front at the click stays there meanwhile.
        assert!(!moved_on(1, 9, Some(1), false));
        // Ours, or the target (or its own dialog), coming in front is no move.
        assert!(!moved_on(9, 9, Some(1), true));
        assert!(!moved_on(5, 9, Some(1), true));
        // Something else: the user went there.
        assert!(moved_on(5, 9, Some(1), false));
    }

    #[test]
    fn a_thrown_ace_turns_on_landing_and_the_window_grows_out_of_it_after() {
        assert_eq!(throw_due(casino::FLY_MS - 10.0, 1.0), (false, false));
        assert_eq!(throw_due(casino::FLY_MS, 1.0), (true, false));
        assert_eq!(throw_due(casino::GROW_AT, 1.0), (true, true));
        // A slower dock waits longer for both.
        assert_eq!(throw_due(casino::GROW_AT * 2.0 - 1.0, 2.0), (true, false));
    }

    #[test]
    fn a_minimised_window_is_aimed_at_where_it_comes_back() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        // Work area below a dock at the top: normal places are 40 px higher.
        let (work, monitor) = (r(0, 40, 1920, 1080), r(0, 0, 1920, 1080));
        let back = restored_rect(r(100, 100, 900, 700), work, monitor, false);
        assert_eq!((back.left, back.top, back.right, back.bottom), (100, 140, 900, 740));
        let full = restored_rect(r(100, 100, 900, 700), work, monitor, true);
        assert_eq!((full.left, full.top, full.right, full.bottom), (0, 40, 1920, 1080));
    }

    #[test]
    fn confirmed_window_feedback_outlives_a_tucked_dock() {
        assert!(allows_cue(false, Cue::Window));
        assert!(!allows_cue(false, Cue::Confirmed));
        assert!(allows_cue(true, Cue::Confirmed));
    }

    #[test]
    fn the_card_drifts_toward_the_dock_without_leaving_its_monitor_viewport() {
        let mon = RectI { left: -1920, top: 0, right: 0, bottom: 1080 };
        let frame = RectI { left: -1905, top: 10, right: -25, bottom: 980 };
        let icon = RectI { left: -420, top: 1010, right: -380, bottom: 1050 };
        assert_eq!(shift_toward(frame, icon, 1.0), (28.0, 28.0));
        assert_eq!(viewport(frame, mon, 1.0), RectI { left: -1920, top: 0, right: 0, bottom: 1016 });
    }
}
