//! Click-through dock feedback. Window outlines follow confirmed native state only.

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
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::System::{LibraryLoader::GetModuleHandleW, SystemInformation::GetTickCount64, WinRT::Composition::ICompositorDesktopInterop};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Interface, Result, w};

#[cfg(test)]
mod casino;
mod deck;
mod glide;
#[cfg(test)]
mod grow;
mod open_motion;
mod title_motion;
pub(super) const TIMER_OPEN: usize = open_motion::TIMER;

use super::{
    Host,
    bar::BarHit,
    geometry::Side,
    tasks::Group,
    window_motion::{Anchor, MinimizeOrigin},
    winwatch,
};
use crate::{
    config::{Rgba, WindowEffect},
    layout::RectI,
    render::device::RenderDevice,
};

pub(super) const TIMER: usize = 17;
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
    glide_impact: Option<(HWND, String)>,
    native: Option<title_motion::TitleMotion>,
    native_during_open: Option<title_motion::TitleMotion>,
    local_open: Option<title_motion::TitleMotion>,
    open: Option<open_motion::Pending>,
    decks: Vec<deck::Deck>,
    /// Clicks still waiting for Windows' answer, at most one per app.
    pending: Vec<Request>,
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
}

enum Resolution {
    Waiting,
    Confirmed(Option<RectI>, bool),
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfirmationLane {
    Primary,
    WarmTarget,
    BelowWarm,
}

fn confirmation_lane(warm_window: Option<isize>, window: isize) -> ConfirmationLane {
    match warm_window {
        Some(target) if target == window => ConfirmationLane::WarmTarget,
        Some(_) => ConfirmationLane::BelowWarm,
        None => ConfirmationLane::Primary,
    }
}

impl Host {
    pub(super) fn start_card(&mut self, bar: usize, group: &Group, action: Action, closing: Vec<isize>) {
        self.start_card_at(bar, group, action, closing, None);
    }

    fn start_card_at(&mut self, bar: usize, group: &Group, action: Action, closing: Vec<isize>, exact: Option<RectI>) {
        if self.cfg.window_effect == WindowEffect::Casino {
            match action {
                Action::Minimize(w) => self.note_native_minimize_request(w, MinimizeOrigin::Observed),
                Action::Close => {
                    self.cancel_open_motion();
                    closing.iter().for_each(|w| self.note_native_close_request(*w));
                }
                _ => {}
            }
        }
        // A newer click on the same app replaces its older one; clicks on
        // other apps keep waiting for their own answer and animation.
        self.card.pending.retain(|p| p.key != group.key);
        let Some(b) = self.bars.get(bar) else { return };
        let Some(index) = self.bar_groups(bar).iter().position(|g| g.key == group.key) else { return };
        let Some(anchor) = exact.or_else(|| b.part_on_screen(BarHit::Task(index)).or_else(|| b.part_on_screen(BarHit::More))) else { return };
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
        self.release_open_motion();
        self.hide_title_motion();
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
        self.cancel_glide_impact();
        for deck in &mut self.card.decks {
            deck.hide();
        }
    }

    pub(super) fn card_tick(&mut self, hwnd: HWND) {
        let front = winwatch::foreground();
        let now = unsafe { GetTickCount64() };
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
            if self.cfg.window_effect == WindowEffect::Casino && matches!(p.action, Action::Minimize(_) | Action::Close) {
                // Native state owns Casino feedback, including when motion
                // is disabled. The old request only prevents duplicate clicks.
                continue;
            }
            if self.motion && matches!(result, Resolution::Confirmed(None, false)) {
                self.play_deck(bar, p.anchor, false);
            }
            match result {
                Resolution::Confirmed(Some(frame), opening) if self.motion => match self.cfg.window_effect {
                    // Casino uses only the confirmed native observer.
                    WindowEffect::Casino => {}
                    WindowEffect::Glide => self.play_glide(frame, &p, bar, opening),
                    WindowEffect::Off => {}
                },
                Resolution::Confirmed(_, opening) => self.play_card(p.anchor, p.anchor, bar, opening, Cue::Confirmed),
                Resolution::Unconfirmed => self.play_card(p.anchor, p.anchor, bar, false, Cue::Unconfirmed),
                Resolution::Waiting => {}
            }
        }
    }

    /// What Windows has done about click `p` so far.
    fn resolve(&self, p: &Request, front: Option<isize>, now: u64) -> Resolution {
        let result = match p.action {
            Action::Focus(h) if front.is_some_and(|f| f == h || owned_by(f, h)) && !winwatch::is_minimized(h) => Resolution::Confirmed(frame_of(h), true),
            Action::Minimize(h) if winwatch::is_minimized(h) => Resolution::Confirmed(p.frame, false),
            Action::Close if !p.closing.is_empty() && p.closing.iter().all(|h| !unsafe { IsWindow(Some(HWND(*h as *mut _))) }.as_bool()) => Resolution::Confirmed(p.frame, false),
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

    pub(super) fn hide_title_motion(&mut self) {
        if let Some(native) = &self.card.native {
            native.hide();
        }
        if let Some(local) = &self.card.local_open {
            local.hide();
        }
        if let Some(parallel) = &self.card.native_during_open {
            parallel.hide();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn play_confirmed_title_motion(
        &mut self,
        window: isize,
        kind: super::window_motion::Kind,
        from: RectI,
        to: Option<RectI>,
        mut screens: RectI,
        scale: f32,
        anchor: Option<super::window_motion::Anchor>,
    ) {
        use super::window_motion::{Kind, union};
        use title_motion::Motion;

        if self.cfg.window_effect != WindowEffect::Casino || !self.motion || !crate::window::motion::enabled() {
            return;
        }
        let lane = confirmation_lane(self.card.open.as_ref().map(|p| p.window), window);
        if lane == ConfirmationLane::WarmTarget {
            // A late minimize event for the app being reopened must not
            // make a second card or invalidate that app's prepared reveal.
            return;
        }
        let action = match kind {
            Kind::Resize => {
                let Some(to) = to else { return };
                Motion::Resize { from, to }
            }
            Kind::Minimize => {
                let Some(anchor) = anchor else { return };
                let Some(bar) =
                    self.bars.iter().find(|b| b.hwnd.0 as isize == anchor.bar && b.hiding.place() == super::hide::Place::Out && b.current_dock().overlaps(&anchor.rect))
                else {
                    return;
                };
                screens = union(screens, bar.monitor.rect);
                Motion::Minimize { from, dock: anchor.rect, side: bar.side }
            }
            // Closing never flies toward a launcher and never changes the
            // state of another window grouped under the same icon.
            Kind::Close => Motion::Close { from },
        };
        // Keep at most one unrelated visual while the warm reopen owns
        // its slot. Place the independent cue behind that prepared plate,
        // never replay a queued effect after its real transition is stale.
        let (slot, upper) = if lane == ConfirmationLane::BelowWarm {
            let Some(warm) = &self.card.native else { return };
            (&mut self.card.native_during_open, Some(warm.overlay_hwnd()))
        } else {
            if let Some(other) = &self.card.native_during_open {
                other.hide();
            }
            (&mut self.card.native, None)
        };
        if slot.is_none() {
            match title_motion::TitleMotion::new(&self.dev) {
                Ok(native) => *slot = Some(native),
                Err(e) => {
                    crate::log::debug(&format!("native window effect unavailable: {e}"));
                    return;
                }
            }
        }
        if let Some(native) = slot {
            let result = if let Some(upper) = upper {
                native.play_ranked(&self.dev, &self.text, &self.theme, action, screens, scale, super::pace(), Some(upper))
            } else {
                native.play(&self.dev, &self.text, &self.theme, action, screens, scale, super::pace())
            };
            if let Err(e) = result {
                native.hide();
                crate::log::debug(&format!("native window effect failed: {e}"));
            }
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

    fn cancel_glide_impact(&mut self) {
        if let Some((hwnd, key)) = self.card.glide_impact.take()
            && let Some(bar) = self.bar_index(hwnd)
        {
            self.bars[bar].cancel_pending_gulp(&key, unsafe { GetTickCount64() });
        }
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
        let Some(g) = &mut self.card.glide else { return };
        let played = g.play(&self.dev, frame, p.anchor, screens, scale, side, accent, opening, pace);
        if matches!(played, Ok(glide::Played::KeptPrevious)) {
            return;
        }
        self.cancel_glide_impact();
        match played {
            Err(e) => crate::log::debug(&format!("dock glide failed: {e}")),
            Ok(glide::Played::Shown) if !opening => {
                self.card.glide_impact = Some((self.bars[bar].hwnd, p.key.clone()));
                self.move_icon_later(bar, Some(p.key.clone()), super::motion::Kind::Gulp, (glide::SUCK_MS * pace) as u64);
            }
            _ => {}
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

    pub(super) fn focus_with_card(&mut self, h: isize, source: usize, click: Option<RectI>) {
        if self.cfg.window_effect == WindowEffect::Casino {
            self.focus_with_casino(h, source, click);
        } else {
            self.card_for_window(h, Action::Focus(h), Vec::new());
            winwatch::activate(h);
        }
    }

    pub(super) fn minimize_with_card(&mut self, h: isize, source: usize, clicked: Option<RectI>) {
        self.cancel_open_motion();
        let clicked_dock = self.tasks.group_of(h).and_then(|g| {
            let group = &self.tasks.groups()[g];
            let bar = self.bars.get(source).filter(|b| b.hiding.place() == super::hide::Place::Out)?;
            let i = self.bar_groups(source).iter().position(|g| g.key == group.key)?;
            let actual = bar.part_on_screen(BarHit::Task(i))?;
            let rect = open_motion::click_origin(clicked, actual, bar.monitor.rect)?;
            Some((group.clone(), Anchor { bar: bar.hwnd.0 as isize, rect }))
        });
        if self.cfg.window_effect == WindowEffect::Casino {
            self.note_native_minimize_request(h, MinimizeOrigin::DockClick(clicked_dock.map(|(_, anchor)| anchor)));
        } else if let Some((group, anchor)) = clicked_dock {
            self.start_card_at(source, &group, Action::Minimize(h), Vec::new(), Some(anchor.rect));
        }
        // Confirmation affects only the cue. Windows always gets the click.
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
    fn confirmed_unrelated_window_uses_a_separate_visual_below_warm_reopen() {
        assert_eq!(confirmation_lane(None, 81), ConfirmationLane::Primary);
        assert_eq!(confirmation_lane(Some(41), 41), ConfirmationLane::WarmTarget);
        assert_eq!(confirmation_lane(Some(41), 81), ConfirmationLane::BelowWarm);
    }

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
