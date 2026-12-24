//! Click-through dock feedback. Native minimize remains the single window motion owner.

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

/// Shared visual duration, rounded up so native hide never cuts short a
/// compositor's last fractional millisecond. Safety/OS deadlines are not
/// animation time and should not call this.
fn visual_ms(base: f32, pace: f32) -> u32 {
    let pace = if pace.is_finite() { pace.clamp(0.25,2.0) } else { 1.0 };
    let ms=base * pace;
    // 0.6 cannot be represented exactly as f32; avoid turning an
    // integral 432ms preset into 433ms solely through floating error.
    let nearest=ms.round();
    (if (ms-nearest).abs()<0.001 { nearest } else { ms.ceil() }).max(1.0) as u32
}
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
    native_owner: Option<isize>,
    parallel_owner: Option<isize>,
    local_open: Option<title_motion::TitleMotion>,
    // A short local acknowledgement only; never a deferred native action.
    local_reveal: Option<open_motion::LocalReveal>,
    // Track each owner, not a shared Boolean: closing Todo cannot hide
    // a Notes card and neither can cancel an unrelated external window cue.
    detached_lanes: std::collections::HashMap<isize, HWND>,
    detached_glide: Option<isize>,
    restore_receipts: Vec<open_motion::RestoreReceipt>,
    decks: Vec<deck::Deck>,
    /// Clicks still waiting for Windows' answer, at most one per app.
    pending: Vec<Request>,
}

struct Request {
    action: Action,
    anchor: RectI,
    bar: HWND,
    key: String,
    pin: Option<String>,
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

// A moved/removed cell cannot authorize even local feedback. Small lens
// motion is allowed only within the same semantic cell, then draw at its
// current rectangle, never at the stale clicked coordinates.
fn minimize_settle_anchor(clicked:RectI,current:RectI,screen:RectI)->Option<RectI> {
    let centre=|r:RectI|(r.left+r.width()/2,r.top+r.height()/2);
    let a=centre(clicked);let b=centre(current);
    (clicked.width()>=3&&clicked.height()>=3&&current.width()>=3&&current.height()>=3
        &&current.contains(a.0,a.1)&&clicked.contains(b.0,b.1)
        &&current.left>=screen.left&&current.top>=screen.top
        &&current.right<=screen.right&&current.bottom<=screen.bottom).then_some(current)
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
            if matches!(action,Action::Minimize(_) | Action::Close)
                && let Some(b)=self.bars.get(bar) {
                let owner=deck::Owner::External{bar:b.hwnd.0 as isize,key:group.key.clone(),pin:self.pin_entry(group)};
                self.retire_open_deck(&owner);
            }
            match action {
                Action::Minimize(w) => {self.cancel_owned_open(w);self.note_native_minimize_request(w, MinimizeOrigin::Observed);},
                Action::Close => {
                    closing.iter().for_each(|w| {self.cancel_owned_open(*w);self.note_native_close_request(*w);});
                }
                _ => {}
            }
        }
        // A newer click on the same app replaces its older one; clicks on
        // other apps keep waiting for their own answer and animation.
        let pin = self.pin_entry(group);
        self.card.pending.retain(|p| p.key != group.key || p.pin != pin);
        let Some(b) = self.bars.get(bar) else { return };
        let Some(index) = self.bar_groups(bar).iter().position(|g| g.same_slot(group)) else { return };
        let actual = b.part_on_screen(BarHit::Task(index));
        if actual.is_some() && b.identity_of(index) != Some((group.key.as_str(), pin.as_deref())) { return; }
        let anchor = match exact {
            Some(clicked) => actual.and_then(|cell| open_motion::click_origin(Some(clicked), cell, b.monitor.rect)),
            None => actual.or_else(|| b.part_on_screen(BarHit::More)),
        };
        let Some(anchor) = anchor else { return };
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
            pin,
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
        self.hide_feedback();
    }

    fn hide_feedback(&mut self) {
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
        self.card.detached_glide=None;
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
                let group = self.tasks.groups().iter().find(|g| g.key == p.key && self.pin_entry(g) == p.pin);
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
        self.play_deck_owned(bar,anchor,opening,None);
    }

    /// One cold-launch cue per current semantic owner. Never borrow the
    /// preceding icon's animation even if a redraw reused its old pixels.
    fn play_deck_owned(&mut self, bar: usize, anchor: RectI, opening: bool, owner:Option<deck::Owner>) -> bool {
        if !self.motion || !crate::window::motion::enabled() || self.effect_suppressed(anchor) { return false; }
        let now = unsafe { GetTickCount64() };
        let pace=self.cfg.speed.pace();
        let decks = &mut self.card.decks;
        if let Some(owner)=owner.as_ref() {
            for d in &mut *decks {
                if (d.owner()==Some(owner) && !d.busy_on(anchor,Some(owner),now)) || d.obsolete_at(anchor,owner,now) { d.hide(); }
            }
        }
        let slot = decks.iter().position(|d| d.busy_on(anchor, owner.as_ref(), now)).or_else(|| decks.iter().position(|d| !d.busy(now)));
        let slot = match slot {
            Some(i) => i,
            None if decks.len() < MAX_DECKS => match deck::Deck::new(&self.dev) {
                Ok(deck) => {
                    decks.push(deck);
                    decks.len() - 1
                }
                Err(e) => {
                    crate::log::debug(&format!("dock deck creation failed: {e}"));
                    return false;
                }
            },
            // All busy: the one nearest its end makes way.
            None => (0..decks.len()).min_by_key(|&i| decks[i].until()).unwrap_or(0),
        };
        let b = &self.bars[bar];
        decks[slot].set_arcade(self.arcade_theme);
        if let Err(e) = decks[slot].play(&self.dev, &self.text, &self.theme, anchor, b.monitor.rect, b.monitor.scale, deck::card_size(self.cfg.height_set()), b.side, opening, now, owner, pace)
        {
            decks[slot].hide();
            crate::log::debug(&format!("dock deck rendering failed: {e}"));
            return false;
        }
        decks[slot].busy(now) && unsafe { IsWindowVisible(decks[slot].hwnd()) }.as_bool()
    }

    fn retire_open_deck(&mut self, owner:&deck::Owner) {
        for deck in &mut self.card.decks {
            if deck.owner()==Some(owner) { deck.hide(); }
        }
    }

    #[cfg(test)]
    pub(super) fn fixture_open_decks(&self)->Vec<(HWND, RectI, Option<(isize,u64)>,u32,u64,RectI)> {
        let now=unsafe{GetTickCount64()};
        self.card.decks.iter().filter_map(|d|d.visible_open(now)).collect()
    }

    #[cfg(test)]
    pub(super) fn fixture_morphs(&self)->Vec<(HWND,RectI,Option<RectI>,bool,u32,u64)> {
        [&self.card.native,&self.card.native_during_open,&self.card.local_open].into_iter().flatten()
            .filter_map(|v|v.fixture_morph().map(|(anchor,frame,opening,groups,remaining)|(v.overlay_hwnd(),anchor,frame,opening,groups,remaining))).collect()
    }

    #[cfg(test)]
    pub(super) fn fixture_pending_restore_window(&self)->Option<isize> {
        None // Snap Reveal never stages a native restore or proxy.
    }

    #[cfg(test)]
    pub(super) fn fixture_local_open_active(&self)->bool {
        self.card.local_open.as_ref().is_some_and(|v|unsafe{IsWindowVisible(v.overlay_hwnd())}.as_bool())
    }

    #[cfg(test)]
    pub(super) fn fixture_notes_lane(&self)->Option<HWND> {
        self.card.detached_lanes.get(&(crate::window::notes::DetachedApp::Notes.owned_hwnd().0 as isize)).copied()
    }
    #[cfg(test)]
    pub(super) fn fixture_notes_glide(&self)->Option<HWND> {
        self.fixture_detached_glide(crate::window::notes::DetachedApp::Notes.owned_hwnd().0 as isize)
    }
    #[cfg(test)]
    fn fixture_detached_glide(&self,w:isize)->Option<HWND> {
        self.card.glide.as_ref().filter(|_| self.card.detached_glide==Some(w)).map(glide::Glide::hwnd)
    }
    pub(super) fn retire_detached_effects(&mut self,w:isize) {
        self.retire_detached_flight(w);
        for deck in &mut self.card.decks {
            if deck.owner().and_then(deck::Owner::detached).is_some_and(|(window,_)|window==w) { deck.hide(); }
        }
        self.cancel_owned_open(w);
    }
    pub(super) fn retire_window_flight(&mut self,w:isize) {
        if self.card.native_owner==Some(w) {
            self.card.native_owner=None;
            if let Some(v)=&self.card.native {v.hide();let layer=v.overlay_hwnd();self.card.detached_lanes.retain(|_,h|*h!=layer);}
        }
        if self.card.parallel_owner==Some(w) {
            self.card.parallel_owner=None;
            if let Some(v)=&self.card.native_during_open {v.hide();let layer=v.overlay_hwnd();self.card.detached_lanes.retain(|_,h|*h!=layer);}
        }
    }
    pub(super) fn retire_detached_flight(&mut self,w:isize) {
        self.retire_window_flight(w);
        if self.card.detached_glide==Some(w) {
            self.card.detached_glide=None;
            if let Some(glide)=&self.card.glide { glide.hide(); }
        }
        if let Some(owned) = self.card.detached_lanes.remove(&w) {
            // Warm restore art deliberately lives outside this detached
            // observer lane, so its own successful native restoration
            // cannot erase the acknowledgment as an incidental side effect.
            for native in [self.card.native.as_ref(),self.card.native_during_open.as_ref()].into_iter().flatten() {
                if native.overlay_hwnd()==owned { native.hide(); }
            }
        }
    }

    pub(super) fn hide_title_motion(&mut self) {
        if !self.motion || !crate::window::motion::enabled() { self.hide_feedback(); }
        if self.cfg.window_effect != WindowEffect::Glide || !self.motion || !crate::window::motion::enabled() {
            if self.card.detached_glide.take().is_some() && let Some(glide)=&self.card.glide { glide.hide(); }
        }
        self.card.detached_lanes.clear();
        self.card.native_owner=None;self.card.parallel_owner=None;
        self.card.local_reveal=None;
        for deck in &mut self.card.decks {
            if deck.owner().is_some() { deck.hide(); }
        }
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
        // A native/keyboard restore never produces a second visual. The
        // independent warm local acknowledgment, if any, remains intact.
        if kind == Kind::Restore { self.retire_window_flight(window); return; }
        // A confirmed new minimize/resize/close supersedes the matching
        // window's previous click ack; never retire a sibling application's.
        self.cancel_owned_open(window);
        self.validate_local_reveal();
        let lane=confirmation_lane(self.card.local_reveal.as_ref().map(|p|p.window),window);
        if crate::window::notes::detached_app(HWND(window as *mut _)).is_some() {
            self.retire_detached_effects(window);
        } else if kind==Kind::Minimize && let Some(a)=anchor
            && let Some(group)=self.tasks.group_of(window).map(|i| &self.tasks.groups()[i]) {
            // A confirmed minimize with an exact existing launcher replaces
            // the matching cold cue, never a guessed/recycled app's deck.
            let owner=deck::Owner::External{bar:a.bar,key:group.key.clone(),pin:self.pin_entry(group)};
            self.retire_open_deck(&owner);
        }
        let mut render_output = None;
        let action = match kind {
            Kind::Resize => {
                let Some(to) = to else { return };
                Motion::Resize { from, to }
            }
            Kind::Restore => return,
            Kind::Minimize => {
                let Some(anchor)=anchor else {return};
                let Some(i)=self.bar_index(HWND(anchor.bar as *mut _)) else {return};
                let bar=&self.bars[i];
                if bar.hiding.place()!=super::hide::Place::Out {return;}
                // Check the precise semantic cell at playback, not More or
                // an old sibling with the same executable.
                let current=if let Some(app)=crate::window::notes::detached_app(HWND(window as *mut _)) {
                    bar.part_on_screen(super::bar::detached_hit(app))
                } else {
                    self.tasks.group_of(window).and_then(|g|{
                        let group=&self.tasks.groups()[g];
                        let pin=self.pin_entry(group);
                        let n=self.bar_groups(i).iter().position(|s|s.same_slot(group))?;
                        if bar.identity_of(n)!=Some((group.key.as_str(),pin.as_deref())){return None;}
                        bar.part_on_screen(BarHit::Task(n))
                    })
                };
                let Some(current)=current.filter(|r|r.overlaps(&anchor.rect)) else{return;};
                let Some(sample)=super::window_motion::snapshot(window) else {return};
                match kind {
                    Kind::Minimize if sample.state==super::window_motion::State::Minimized => {
                        screens=union(screens,bar.monitor.rect);
                        // Windows moves the actual source HWND. Only the
                        // tiny, confirmed launcher settle uses custom art.
                        let Some(dock)=minimize_settle_anchor(anchor.rect,current,bar.monitor.rect)else{return;};
                        render_output=Some((bar.monitor.rect,bar.monitor.scale));
                        Motion::Minimize{dock,side:bar.side}
                    }
                    _=>return
                }
            }
            // Closing never flies toward a launcher and never changes the
            // state of another window grouped under the same icon.
            Kind::Close => Motion::Close { from },
        };
        if self.effect_suppressed(screens) { return; }
        let (screens,scale)=render_output.unwrap_or((screens,scale));
        // Keep at most one unrelated confirmed cue below a playing warm
        // card layer. Both are transparent supplements to native state.
        let (slot, owner_slot, upper) = if lane == ConfirmationLane::BelowWarm {
            let Some(warm) = &self.card.local_open else { return };
            (&mut self.card.native_during_open, &mut self.card.parallel_owner, Some(warm.overlay_hwnd()))
        } else {
            if let Some(other) = &self.card.native_during_open { other.hide(); }
            self.card.parallel_owner=None;
            (&mut self.card.native, &mut self.card.native_owner, None)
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
            native.set_arcade(self.arcade_theme);
            self.card.detached_lanes.retain(|_,layer| *layer != native.overlay_hwnd());
            let result = if let Some(upper) = upper {
                native.play_ranked(&self.dev, &self.text, &self.theme, action, screens, scale, self.cfg.speed.pace(), Some(upper))
            } else {
                native.play(&self.dev, &self.text, &self.theme, action, screens, scale, self.cfg.speed.pace())
            };
            *owner_slot=(result.is_ok() && unsafe { IsWindowVisible(native.overlay_hwnd()) }.as_bool()).then_some(window);
            if result.is_ok() && crate::window::notes::detached_app(HWND(window as *mut _)).is_some()
                && unsafe { IsWindowVisible(native.overlay_hwnd()) }.as_bool() { self.card.detached_lanes.insert(window,native.overlay_hwnd()); }
            #[cfg(test)]
            if result.is_ok() && unsafe { IsWindowVisible(native.overlay_hwnd()) }.as_bool() {
                let (label, rect) = match action { Motion::Minimize{dock,..} => ("minimize",dock), Motion::Open{dock,..} => ("restore",dock), Motion::Close{from} => ("close",from), Motion::Resize{from,..} => ("resize",from) };
                super::notes_dock_fixture::record(label,window,rect);
            }
            if let Err(e) = result {
                native.hide();
                crate::log::debug(&format!("native window effect failed: {e}"));
            }
            // Local minimize feedback has no legacy coins, flight or ripple.
        }
    }

    fn effect_suppressed(&self, extent: RectI) -> bool {
        self.bars.iter().any(|b| suppress_effect(b.hiding.place(), b.monitor.rect, extent))
    }

    pub(super) fn suppress_effects_on(&mut self, owner: HWND, screen: RectI) {
        self.suppress_open_on(screen);
        self.card.pending.retain(|p| p.bar != owner);
        let _ = unsafe { KillTimer(Some(owner), TIMER) };
        // Owned decorative HWNDs only. Inspect actual geometry because
        // one window-sized effect can span a source and a destination screen.
        let intersects = |hwnd| {
            let mut r = RECT::default();
            (unsafe { IsWindowVisible(hwnd).as_bool() && GetWindowRect(hwnd, &mut r).is_ok() })
                && (RectI { left:r.left, top:r.top, right:r.right, bottom:r.bottom }).overlaps(&screen)
        };
        if let Some(v) = &self.card.outline && intersects(v.hwnd) { v.hide(); }
        if let Some(g) = &self.card.glide && intersects(g.hwnd()) {
            g.hide();
            self.card.detached_glide = None;
            self.cancel_glide_impact();
        }
        for d in &mut self.card.decks {
            if intersects(d.hwnd()) { d.hide(); }
        }
        for native in [&self.card.native, &self.card.native_during_open, &self.card.local_open].into_iter().flatten() {
            let layer = native.overlay_hwnd();
            if intersects(layer) {
                native.hide();
                self.card.detached_lanes.retain(|_,h| *h != layer);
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
        // A shell ACK may arrive after the pin list changed. Never send the
        // outline to a different launcher merely because it shares this EXE.
        let b = &self.bars[bar];
        let exact = b.slot_for(&p.key, p.anchor)
            .is_some_and(|n| b.identity_of(n) == Some((p.key.as_str(), p.pin.as_deref())));
        let overflow = b.part_on_screen(BarHit::More) == Some(p.anchor)
            && self.bar_groups(bar).iter().skip(b.shown_tasks())
                .any(|g| g.key == p.key && self.pin_entry(g) == p.pin);
        if exact || overflow {
            self.glide_between(frame,p.anchor,Some(&p.key),None,bar,opening);
        }
    }

    pub(in crate::taskbar) fn owned_glide(&mut self,w:isize, bar:usize, anchor:RectI, frame:Option<RectI>,opening:bool) {
        if self.cfg.window_effect != WindowEffect::Glide || !self.motion || !crate::window::motion::enabled()
            || !crate::window::notes::owns_custom_motion(HWND(w as *mut _)) { return }
        // The detached editor is already presented when its opening is
        // confirmed. A full-sized outline flying towards it looks like a
        // second Notes window. Confirm at the launcher instead. The return
        // flight may still use the disappearing frame after minimize.
        if opening {
            self.glide_between(anchor,anchor,None,Some(w),bar,true);
        } else if let Some(frame) = frame.or_else(||frame_of(w)) {
            self.retire_detached_flight(w);
            self.glide_between(frame,anchor,None,Some(w),bar,false);
        }
        #[cfg(test)]
        if self.fixture_detached_glide(w).is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd) }.as_bool()) {
            super::notes_dock_fixture::record(if opening { "glide-open" } else { "glide-minimize" },w,anchor);
        }
    }

    fn glide_between(&mut self, frame:RectI, anchor:RectI, key:Option<&str>, detached:Option<isize>, bar:usize, opening:bool) {
        if !self.motion || !crate::window::motion::enabled() { return; }
        if self.effect_suppressed(self.effect_screens(frame, bar)) { return; }
        let b = &self.bars[bar];
        if b.hiding.place() != super::hide::Place::Out {
            return;
        }
        if self.card.glide.is_none() {
            match glide::Glide::new(&self.dev) {
                Ok(g) => self.card.glide = Some(g),
                Err(e) => {
                    crate::log::debug(&format!("dock glide creation failed: {e}"));
                    // Owned Notes already changes its running/active marker;
                    // do not manufacture a second visual on renderer failure.
                    if key.is_none() { return; }
                    return self.play_card(frame, anchor, bar, opening, Cue::Window);
                }
            }
        }
        let screens = self.effect_screens(frame, bar);
        let b = &self.bars[bar];
        let accent = key.and_then(|k| self.icons.accent(k)).unwrap_or(self.theme.accent);
        let (scale, side, pace) = (b.monitor.scale, b.side, self.cfg.speed.pace());
        let Some(g) = &mut self.card.glide else { return };
        let played = g.play_for(&self.dev,frame,anchor,screens,scale,side,accent,opening,pace,key);
        if matches!(played, Ok(glide::Played::KeptPrevious)) {
            return;
        }
        self.card.detached_glide = if matches!(played, Ok(glide::Played::Shown)) { detached } else { None };
        self.cancel_glide_impact();
        match played {
            Err(e) => crate::log::debug(&format!("dock glide failed: {e}")),
            Ok(glide::Played::Shown) if !opening && key.is_some() => {
                let key = key.unwrap();
                let b = &self.bars[bar];
                if let Some(cell) = b.slot_for(key, anchor).and_then(|n| b.click_motion_cell(BarHit::Task(n))) {
                    self.card.glide_impact = Some((b.hwnd, key.to_owned()));
                    let at = unsafe { GetTickCount64() } + (glide::SUCK_MS * pace) as u64;
                    self.bars[bar].start_cell_motion(cell, super::motion::Kind::Gulp, at);
                    self.arm_icon_motion(bar);
                }
            }
            _ => {}
        }
    }

    fn play_card(&mut self, frame: RectI, anchor: RectI, bar: usize, opening: bool, cue: Cue) {
        if !self.motion || !crate::window::motion::enabled() { return; }
        if self.effect_suppressed(self.effect_screens(frame, bar)) { return; }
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
            if let Err(e) = card.play(&self.dev, frame, anchor, monitor.rect, monitor.scale, self.theme.accent, opening, cue, self.cfg.speed.pace()) {
                crate::log::debug(&format!("dock card rendering failed: {e}"));
            }
        }
    }

    pub(super) fn focus_with_card(&mut self, h: isize, source: usize, click: Option<RectI>) {
        if self.cfg.window_effect == WindowEffect::Casino {
            self.focus_with_casino(h, source, click);
        } else {
            if winwatch::is_minimized(h)
                && let Some(group) = self.tasks.group_of(h).map(|n| self.tasks.groups()[n].clone()) {
                self.start_card_at(source, &group, Action::Focus(h), Vec::new(), click);
            }
            winwatch::activate(h);
        }
    }

    pub(super) fn minimize_with_card(&mut self, h: isize, source: usize, clicked: Option<RectI>) {
        self.cancel_owned_open(h);
        if !winwatch::is_minimized(h){self.retire_restore_receipt(h);}
        let clicked_dock = self.tasks.group_of(h).and_then(|g| {
            let group = &self.tasks.groups()[g];
            let bar = self.bars.get(source).filter(|b| b.hiding.place() == super::hide::Place::Out)?;
            let i = self.bar_groups(source).iter().position(|g| g.same_slot(group))?;
            let pin = self.pin_entry(group);
            if bar.identity_of(i) != Some((group.key.as_str(),pin.as_deref())) { return None; }
            let actual = bar.part_on_screen(BarHit::Task(i))?;
            let rect = open_motion::click_origin(clicked, actual, bar.monitor.rect)?;
            Some((group.clone(), Anchor { bar: bar.hwnd.0 as isize, rect }, bar.identity_of(i)?.1.map(str::to_owned)))
        });
        if self.cfg.window_effect == WindowEffect::Casino {
            if let Some((group,a,pin))=clicked_dock.as_ref() {
                self.retire_open_deck(&deck::Owner::External{bar:a.bar,key:group.key.clone(),pin:pin.clone()});
            }
            let (anchor,pin) = clicked_dock.map_or((None,None),|(_,anchor,pin)|(Some(anchor),pin));
            self.note_native_minimize_request(h, MinimizeOrigin::DockClick(anchor,pin));
        } else if let Some((group, anchor,_)) = clicked_dock {
            self.start_card_at(source, &group, Action::Minimize(h), Vec::new(), Some(anchor.rect));
        }
        // Confirmation affects only the cue. Windows always gets the click.
        winwatch::minimize(h);
    }

    pub(super) fn card_for_window(&mut self, h: isize, action: Action, closing: Vec<isize>) {
        let Some(group) = self.tasks.group_of(h).map(|i| self.tasks.groups()[i].clone()) else { return };
        let bar = self.bars.iter().enumerate().find(|(i, b)| b.hiding.place() == super::hide::Place::Out && self.bar_groups(*i).iter().any(|g| g.same_slot(&group))).map(|(i, _)| i);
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

fn suppress_effect(place: super::hide::Place, screen: RectI, extent: RectI) -> bool {
    place == super::hide::Place::Gone && extent.overlaps(&screen)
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
    fn play(&mut self, dev: &RenderDevice, frame: RectI, anchor: RectI, mon: RectI, dpi: f32, ink: Rgba, opening: bool, cue: Cue, pace:f32) -> Result<()> {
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
        let ms = outline_ms(cue,opening,pace);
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
            if SetTimer(Some(self.hwnd), self.timer, ms.saturating_add(20), None) != 0 {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, self.timer as isize);
                if let Err(e)=SetWindowPos(self.hwnd, Some(HWND_TOPMOST), bounds.left, bounds.top, bounds.width(), bounds.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW) {
                    self.hide();
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}

fn outline_ms(cue:Cue,opening:bool,pace:f32)->u32 {
    let base=match cue {
        Cue::Window if opening => OPEN_MS,
        Cue::Window => CLOSE_MOTION_MS,
        Cue::Unconfirmed => HINT_MS,
        Cue::Confirmed => 180,
    };
    visual_ms(base as f32,pace)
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
    fn outline_and_decorative_durations_follow_the_same_setting() {
        use crate::config::BarSpeed;
        let p=[BarSpeed::Calm,BarSpeed::Normal,BarSpeed::Quick].map(BarSpeed::pace);
        assert_eq!(p.map(|p|outline_ms(Cue::Window,true,p)),[480,320,192]);
        assert_eq!(p.map(|p|outline_ms(Cue::Window,false,p)),[420,280,168]);
        assert_eq!(p.map(|p|outline_ms(Cue::Confirmed,true,p)),[270,180,108]);
        assert_eq!(p.map(|p|outline_ms(Cue::Unconfirmed,false,p)),[1275,850,510]);
    }

    #[test]
    fn effects_yield_to_presentation_pixels_but_not_the_neighbor_monitor() {
        use crate::taskbar::hide::Place;
        let a = RectI { left:0, top:0, right:1920, bottom:1080 };
        let b = RectI { left:1920, top:0, right:3840, bottom:1080 };
        let path = RectI { left:1800, top:10, right:2100, bottom:120 };
        assert!(!suppress_effect(Place::Gone, b, a));
        assert!(suppress_effect(Place::Gone, b, path));
        assert!(!suppress_effect(Place::Out, b, path));
        assert!(!suppress_effect(Place::Tucked, b, path));
    }

    #[test]
    #[ignore = "Owned synthetic Windows app and dock on an isolated, non-input test desktop only"]
    fn owned_casino_return_drives_only_its_actual_dock_cell() {
        use crate::taskbar::{bar::{Bar,BarScene,TaskCell},window_motion::{snapshot,State}};
        use crate::{config::{TaskbarCfg,Theme},monitors::MonitorInfo,ui::painter::TextCache};
        use std::ffi::c_void;
        #[link(name="user32")]
        unsafe extern "system" {
            fn GetThreadDesktop(tid:u32)->*mut c_void;
            fn GetUserObjectInformationW(h:*mut c_void,k:i32,p:*mut c_void,n:u32,used:*mut u32)->i32;
            fn OpenInputDesktop(f:u32,inherit:i32,access:u32)->*mut c_void;
            fn CloseDesktop(h:*mut c_void)->i32;
        }
        let name=|h:*mut c_void| { let mut n=0; let mut s=[0u16;128];
            assert!(!h.is_null() && unsafe{GetUserObjectInformationW(h,2,s.as_mut_ptr().cast(),256,&mut n)}!=0);
            String::from_utf16_lossy(&s[..s.iter().position(|c|*c==0).unwrap()]) };
        let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").unwrap();
        assert!(expected.starts_with("DotDeskmateQa-Notes-"));
        assert_eq!(name(unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())}), expected);
        let input=unsafe{OpenInputDesktop(0,0,1)};assert_ne!(name(input),expected);unsafe{CloseDesktop(input);}
        let _queue=crate::ui_thread().unwrap();let dev=RenderDevice::new().unwrap();let text=TextCache::default();let theme=Theme::default();
        let frame=RectI{left:65,top:55,right:440,bottom:270};
        let screen=RectI{left:15,top:13,right:1015,bottom:583};
        let app=unsafe{CreateWindowExW(WINDOW_EX_STYLE(0),w!("STATIC"),w!("Synthetic card arrival"),
            WS_OVERLAPPEDWINDOW,frame.left,frame.top,frame.width(),frame.height(),None,None,None,None)}.unwrap();
        let hwnd=app.0 as isize;
        unsafe{let _=ShowWindow(app,SW_SHOWNOACTIVATE);}
        assert!(snapshot(hwnd).is_some_and(|s|s.state!=State::Minimized));
        winwatch::minimize(hwnd);
        let pump=||unsafe{let mut msg=MSG::default();while PeekMessageW(&mut msg,None,0,0,PM_REMOVE).as_bool(){
            let _=TranslateMessage(&msg);DispatchMessageW(&msg);}};
        for _ in 0..30 {pump(); if winwatch::is_minimized(hwnd){break}std::thread::sleep(std::time::Duration::from_millis(8));}
        let sample=snapshot(hwnd).unwrap();assert_eq!(sample.state,State::Minimized);
        let mut real=title_motion::TitleMotion::new(&dev).unwrap();
        for (side,dpi,pace) in [(Side::Bottom,1.0,1.0),(Side::Left,1.25,1.35)] {
            let mon=MonitorInfo{id:"synthetic".into(),rect:screen,scale:dpi,primary:true};
            let mut b=Bar::new(&dev,&mon,&TaskbarCfg::default(),side).unwrap();b.set_theme(&theme).unwrap();
            let scene=BarScene{clock:None,accent:theme.accent,hover:None,start_open:false,notes:None,notes_icon:None,todo:None,todo_icon:None,mic:None,wifi:None,volume:None,battery:None,
                tasks:(0..5).map(|n|TaskCell{key:if n==1||n==2{"twins".into()}else{format!("other{n}")},pin_entry:Some(format!("pin{n}")),
                icon:None,badge:None,running:true,grouped:false,active:false,flashing:false}).collect(),tray:vec![],chevron:None,desktop:false,desktop_line:false};
            assert!(b.draw(&dev,&text,&theme,scene)); b.finish_reveal_without_notification().unwrap();
            let slots:Vec<_>=(0..5).map(|n|b.part_on_screen(BarHit::Task(n)).unwrap()).collect();
            assert_eq!(b.slot_for("twins",slots[2]),Some(2));assert_eq!(b.slot_for("twins",slots[4]),None);
            let action=title_motion::Motion::Minimize{dock:slots[2],side};
            let now=||unsafe{GetTickCount64()};
            real.play(&dev,&text,&theme,action,screen,dpi,0.0).unwrap();
            assert!(!unsafe{IsWindowVisible(real.overlay_hwnd())}.as_bool());
            real.play(&dev,&text,&theme,action,screen,dpi,pace).unwrap();
            assert!(real.fixture_morph().is_some_and(|(a,f,opening,n,left)|a==slots[2]&&f.is_none()&&!opening&&n==3&&left<=(530.0*pace).ceil() as u64+30));
            let mut overlay=RECT::default();
            unsafe{GetWindowRect(real.overlay_hwnd(),&mut overlay).unwrap();}
            let expected_view=title_motion::snap_local_view(slots[2],screen,side,dpi,false).unwrap();
            assert_eq!(RectI{left:overlay.left,top:overlay.top,right:overlay.right,bottom:overlay.bottom},expected_view);
            assert!(snapshot(hwnd).is_some_and(|s|s.state==State::Minimized));
            assert!(!b.wave_active());
            let start=now();
            while now()-start < (1200.0*pace) as u64 && unsafe{IsWindowVisible(real.overlay_hwnd())}.as_bool() {
                pump();
                assert!(!b.tick_wave(now()) && !b.wave_active());
                assert_eq!(slots,(0..5).map(|n|b.part_on_screen(BarHit::Task(n)).unwrap()).collect::<Vec<_>>());
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
            assert!(!unsafe{IsWindowVisible(real.overlay_hwnd())}.as_bool());
            println!("owned {side:?} dpi={dpi} pace={pace}: local three-card settle at exact cell; native state and slots unchanged");
        }
        // No Explorer takeover, shell enumeration, clipboard, audio, user
        // config or global hooks. Drive the same dock click, debounce, native
        // playback and motion timers, with one owned application HWND.
        let _ = unsafe { ShowWindow(app,SW_RESTORE) };
        for _ in 0..30 {pump();if snapshot(hwnd).is_some_and(|s| s.state==State::Normal){break}std::thread::sleep(std::time::Duration::from_millis(8));}
        let key="twins";
        let side=Side::Bottom;
        let mon=MonitorInfo{id:"synthetic".into(),rect:screen,scale:1.0,primary:true};
        let cfg=TaskbarCfg{window_effect:WindowEffect::Casino,pinned:Some((0..5).map(|n|format!("pin{n}")).collect()),..Default::default()};
        let mut b=Bar::new(&dev,&mon,&cfg,side).unwrap();b.set_theme(&theme).unwrap();
        let scene=BarScene{clock:None,accent:theme.accent,hover:None,start_open:false,notes:None,notes_icon:None,todo:None,todo_icon:None,mic:None,wifi:None,volume:None,battery:None,
            tasks:(0..5).map(|n|TaskCell{key:if n==1||n==2{key.into()}else{format!("other{n}")},pin_entry:Some(format!("pin{n}")),icon:None,badge:None,
            running:true,grouped:false,active:false,flashing:false}).collect(),tray:vec![],chevron:None,desktop:false,desktop_line:false};
        assert!(b.draw(&dev,&text,&theme,scene));b.finish_reveal_without_notification().unwrap();
        let slot=b.part_on_screen(BarHit::Task(2)).unwrap();let bar=b.hwnd;
        let (tx,_rx)=crate::events::EventSender::new(bar);
        let mut host=Host{
            mode:crate::taskbar::Mode::Preview,side,cfg,theme_profile:crate::config::Config::default().theme_profile_id().to_owned(),arcade_theme:true,arcade_start:false,notes_entry:false,todo_entry:false,notes_icon:None,todo_icon:None,theme:theme.clone(),dev:dev.clone(),tx,text:TextCache::default(),
            bars:vec![b],takeover:None,pending_takeover:None,explorer:None,explorer_looks:0,appbar_timer:None,next_layer_check:0,blur_available:false,dead_looks:0,
            work_guard:Default::default(),held:vec![],hover:None,motion:true,mic:None,audio:None,volume:None,output_name:None,wheel_vol:0,net_watch:None,
            net_status:Default::default(),battery:None,quick_was_open:false,quick_brightness:None,power:vec![],tasks:crate::taskbar::tasks::TaskList::new(),front:Some(hwnd),
            watching:None,icons:Default::default(),card:Default::default(),native_motion:crate::taskbar::window_motion::Observer::owned_fixture(bar),
            flyout:None,last_close:None,fading:vec![],tray:None,tray_view:Default::default(),tip:Default::default(),peek:None,aim:None,aim_wait:None,badges:Default::default(),
            screens:Default::default(),press:None,armed:Default::default(),middle:Default::default(),over:Default::default(),number_keys:None,pending_start:None,catalog:Default::default()
        };
        // Match the five painted slots with real grouping and pin config.
        // Slot 1 has the same group key via its executable; slot 2 via its
        // AppUserModelID, so the synthetic window belongs only to slot 2.
        host.tasks.set_pins((0..5).map(|n|crate::taskbar::tasks::PinKeys{
            aumid:(n==2).then(||key.into()),
            exe:Some(if n==1{key.into()}else if n==2{"synthetic.exe".into()}else{format!("other{n}")}),
        }).collect());
        host.tasks.upsert(crate::taskbar::tasks::TaskWindow{hwnd,title:"owned".into(),aumid:Some(key.into()),exe:"synthetic.exe".into()});
        assert_eq!(host.tasks.group_of(hwnd),Some(2));
        for (n,g) in host.bar_groups(0).iter().enumerate(){
            let pin=host.pin_entry(g);
            assert_eq!(host.bars[0].identity_of(n),Some((g.key.as_str(),pin.as_deref())));
        }
        let wrong=host.bars[0].part_on_screen(BarHit::Task(1)).unwrap();
        assert_eq!(host.bars[0].slot_for(key,wrong),Some(1));
        assert_eq!(host.bars[0].slot_for(key,slot),Some(2));
        // Wrong twin must still perform the requested native minimize but
        // must not produce a cue at that other launcher's anchor.
        assert!(snapshot(hwnd).is_some_and(|s|s.state==State::Normal&&s.frame.is_some()));
        host.minimize_with_card(hwnd,0,Some(wrong));
        let rejected_at=unsafe{GetTickCount64()};
        while unsafe{GetTickCount64()}-rejected_at<600 {
            pump();host.on_native_motion_timer(bar);host.on_motion_timer(0);
            assert!(host.fixture_morphs().is_empty());
            assert!(!host.bars[0].wave_active(),"wrong twin must not receive a landing");
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        assert!(winwatch::is_minimized(hwnd));
        unsafe{let _=ShowWindow(app,SW_RESTORE);}
        for _ in 0..30 {pump();if snapshot(hwnd).is_some_and(|s|s.state==State::Normal){break}std::thread::sleep(std::time::Duration::from_millis(8));}
        assert!(snapshot(hwnd).is_some_and(|s|s.state==State::Normal&&s.frame.is_some()));
        host.minimize_with_card(hwnd,0,Some(slot));
        let now=||unsafe{GetTickCount64()};let start=now();
        let app2=unsafe{CreateWindowExW(WINDOW_EX_STYLE(0),w!("STATIC"),w!("Owned return two"),WS_OVERLAPPEDWINDOW,115,90,320,210,None,None,None,None)}.unwrap();
        let hwnd2=app2.0 as isize;unsafe{let _=ShowWindow(app2,SW_SHOWNOACTIVATE);}
        host.tasks.upsert(crate::taskbar::tasks::TaskWindow{hwnd:hwnd2,title:"two".into(),aumid:Some(key.into()),exe:"synthetic.exe".into()});
        assert_eq!(host.tasks.group_of(hwnd2),Some(2));
        let mut first=None;let mut second=false;let mut second_after=None;
        while now()-start<2600 {
            pump();host.on_native_motion_timer(bar);host.on_motion_timer(0);
            assert!(!host.bars[0].wave_active(),"no legacy coin/slam wave for three-card gather");
            if let Some(m)=host.fixture_morphs().into_iter().find(|(_,a,_,opening,n,_)|*a==slot&& !*opening && *n==3) {
                assert_eq!(m.1,slot);assert!(m.2.is_none(),"native minimize cue must remain dock-local");
                first.get_or_insert(now()-start);
                if !second {
                    host.minimize_with_card(hwnd2,0,Some(slot));second=true;
                } else if winwatch::is_minimized(hwnd2) {second_after.get_or_insert(now()-start);}
            }
            if second_after.is_some() && host.fixture_morphs().is_empty(){break}
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        assert!(winwatch::is_minimized(hwnd)&&winwatch::is_minimized(hwnd2)&&first.is_some()&&second_after.is_some());
        assert!(!host.bars[0].wave_active());
        assert!(host.fixture_morphs().is_empty());
        println!("owned Dock click -> real Win32 minimize -> local three-card settle, first={first:?} second={second_after:?}");
        unsafe{DestroyWindow(app2).unwrap();DestroyWindow(app).unwrap();}
    }

    #[test]
    fn local_minimize_settle_uses_current_semantic_cell_not_stale_overlap() {
        let screen=RectI{left:0,top:0,right:1000,bottom:600};
        let click=RectI{left:300,top:540,right:340,bottom:580};
        let nudged=RectI{left:304,top:538,right:346,bottom:582};
        assert_eq!(minimize_settle_anchor(click,click,screen),Some(click));
        assert_eq!(minimize_settle_anchor(click,nudged,screen),Some(nudged));
        let moved=RectI{left:335,right:375,..click};
        assert!(moved.overlaps(&click));
        assert_eq!(minimize_settle_anchor(click,moved,screen),None);
        let too_wide=RectI{left:0,right:330,..click};
        assert!(too_wide.overlaps(&click));
        assert_eq!(minimize_settle_anchor(click,too_wide,screen),None);
        let offscreen=RectI{left:0,top:570,right:40,bottom:610};
        let edge=RectI{top:560,bottom:600,..offscreen};
        assert_eq!(minimize_settle_anchor(edge,offscreen,screen),None);
    }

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

    // The old Ace Growth fixture sampled the entire active-screen DC. It
    // has been replaced by isolated exact-source live-projection fixtures.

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
            card.play(&dev, bracket, anchor, monitor.rect, monitor.scale, Rgba(96, 204, 255, 255), opening, Cue::Window, 1.0).expect("play animated card");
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
            mini.play(&dev, &TextCache::default(), &theme, a, monitor.rect, monitor.scale, 1.0, Side::Bottom, opening, 0, None, 1.0).expect("show the deck");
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
