//! Observes confirmed native title-bar actions; never sends a window command.
//! WinEvents only queue bounded observations, and window identity, state and
//! the last real frame are kept separately from icons' visibility.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::SystemInformation::{GetTickCount, GetTickCount64};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, GA_ROOTOWNER, GetAncestor, GetForegroundWindow, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsZoomed, OBJID_WINDOW, PostMessageW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

use super::{Host, hide::Place, winwatch};
use crate::{config::WindowEffect, events::WM_APP_DOCK_WINDOW, layout::RectI, monitors};

pub(super) const TIMER: usize = 25;
// Only armed while there are actual native state observations. Keep the
// two-sample confirmation, but acknowledge a minimized HWND earlier.
const TICK_MS: u32 = 20;
const SETTLE_MS: u64 = 320;
const STALE_MS: u64 = 15_000;
const REOPEN_FRAME_MS: u64 = 120_000;
// Short HIDE→DESTROY handoff is normal; an earlier hide/minimize is not a caption close.
const CLOSE_CONTEXT_MS: u64 = 2_000;
const MAX_TRACKED: usize = 48;

fn now() -> u64 {
    unsafe { GetTickCount64() }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Identity {
    thread: u32,
    process: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum State {
    Normal,
    Maximized,
    Minimized,
    Fullscreen,
    Hidden,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Frame {
    pub rect: RectI,
    pub screen: RectI,
    pub scale: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Sample {
    pub identity: Identity,
    pub state: State,
    pub frame: Option<Frame>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Anchor {
    pub bar: isize,
    pub rect: RectI,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Minimize,
    Restore,
    Resize,
    Close,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Cue {
    kind: Kind,
    from: Frame,
    to: Option<Frame>,
    anchor: Option<Anchor>,
}

/// Observing a native restore is bookkeeping, not a new animation request.
/// In particular Alt+Tab/Windows taskbar already moved the source window.
fn external_observation_draws(kind:Kind)->bool {kind != Kind::Restore}

/// Raw normal placement is kept in Windows' own coordinate space. Never
/// calculate a visible frame from a minimized HWND's off-screen rectangle.
#[derive(Clone,Copy,Debug,PartialEq)]
pub(super) struct PlacementStamp { normal:RectI, work:RectI, maximized:bool }

fn placement_of(window:isize,state:State) -> Option<PlacementStamp> {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowPlacement,WINDOWPLACEMENT,WPF_RESTORETOMAXIMIZED};
    let hwnd=h(window);
    let mut p=WINDOWPLACEMENT{length:size_of::<WINDOWPLACEMENT>() as u32,..Default::default()};
    unsafe{GetWindowPlacement(hwnd,&mut p)}.ok()?;
    let n=p.rcNormalPosition;
    let normal=RectI{left:n.left,top:n.top,right:n.right,bottom:n.bottom};
    if normal.width()<=0 || normal.height()<=0 {return None;}
    let work=monitors::physical_workarea(unsafe{MonitorFromWindow(hwnd,MONITOR_DEFAULTTONEAREST)})?;
    let maximized=match state{State::Normal=>false,State::Maximized=>true,State::Minimized=>(p.flags.0&WPF_RESTORETOMAXIMIZED.0)!=0,_=>return None};
    Some(PlacementStamp{normal,work,maximized})
}

#[derive(Clone, Copy)]
struct Record {
    sample: Sample,
    last_frame: Option<Frame>,
    anchor: Option<Anchor>,
    hidden_since: Option<u64>,
    minimized_since: Option<u64>,
    // Explicit docking owns the return for this native iconic cycle.
    // Remains claimed after a visual timeout/cancel: never replay a late cue.
    restore_claimed: bool,
    placement: Option<PlacementStamp>,
    seen: u64,
}

impl Record {
    fn new(sample: Sample, anchor: Option<Anchor>, now: u64) -> Self {
        let eligible = matches!(sample.state, State::Normal | State::Maximized);
        Self { sample, last_frame: eligible.then_some(sample.frame).flatten(), anchor, hidden_since: None, minimized_since: None, restore_claimed: false, placement:None, seen: now }
    }

    fn update(&mut self, next: Sample, anchor: Option<Anchor>, now: u64) -> Option<Cue> {
        if next.identity != self.sample.identity {
            *self = Self::new(next, anchor, now);
            return None;
        }
        let from = self.last_frame;
        let kind = match (self.sample.state, next.state) {
            (State::Normal | State::Maximized, State::Minimized) => Some(Kind::Minimize),
            (State::Minimized, State::Normal | State::Maximized) if !self.restore_claimed => Some(Kind::Restore),
            (State::Normal, State::Maximized) | (State::Maximized, State::Normal) => Some(Kind::Resize),
            _ => None,
        };
        let previous_anchor = self.anchor;
        let was = self.sample.state;
        self.sample = next;
        self.last_frame = match next.state {
            State::Fullscreen => None,
            State::Normal | State::Maximized => next.frame.or(from),
            State::Minimized | State::Hidden => from,
        };
        if next.state == State::Hidden {
            if was != State::Hidden {
                self.hidden_since = matches!(was, State::Normal | State::Maximized).then_some(now);
            }
        } else {
            self.hidden_since = None;
        }
        self.minimized_since = match (was, next.state) {
            (State::Normal | State::Maximized, State::Minimized) => Some(now),
            (State::Minimized, State::Minimized) => self.minimized_since,
            _ => None,
        };
        if next.state != State::Minimized { self.restore_claimed=false; }
        if matches!(next.state,State::Hidden|State::Fullscreen) {self.placement=None;}
        self.anchor = anchor.or(previous_anchor);
        self.seen = now;
        match kind {
            Some(Kind::Minimize) => Some(Cue { kind: Kind::Minimize, from: from?, to: None, anchor: previous_anchor }),
            Some(Kind::Restore) => Some(Cue { kind: Kind::Restore, from: next.frame?, to: None, anchor }),
            Some(Kind::Resize) if from?.rect != next.frame?.rect => Some(Cue { kind: Kind::Resize, from: from?, to: next.frame, anchor: None }),
            _ => None,
        }
    }

    fn trusted_reopen(self, live: Sample, output: (RectI, f32), now: u64) -> Option<Frame> {
        if live.identity != self.sample.identity || live.state != State::Minimized {
            return None;
        }
        let frame = match self.sample.state {
            State::Minimized if self.minimized_since.is_some_and(|at| now.saturating_sub(at) <= REOPEN_FRAME_MS) => self.last_frame?,
            // A quick dock click can beat the settle timer even though Windows
            // already confirms the very same HWND is iconic. Its recent real
            // visible rect is the only prediction allowed in this gap.
            State::Normal | State::Maximized if now.saturating_sub(self.seen) <= STALE_MS => self.sample.frame?,
            _ => return None,
        };
        let bounds = frame.rect;
        let s = output.0;
        (frame.screen == s && (frame.scale - output.1).abs() < 0.001 && bounds.left >= s.left && bounds.top >= s.top && bounds.right <= s.right && bounds.bottom <= s.bottom)
            .then_some(frame)
    }

    fn destroyed(self, now: u64, active: bool, still_exists: bool) -> Option<Cue> {
        let from_live_caption = match self.sample.state {
            State::Normal | State::Maximized => true,
            State::Hidden => self.hidden_since.is_some_and(|since| now.saturating_sub(since) <= CLOSE_CONTEXT_MS),
            State::Fullscreen | State::Minimized => false,
        };
        if still_exists || !from_live_caption || (!active && now.saturating_sub(self.seen) > CLOSE_CONTEXT_MS) {
            return None;
        }
        Some(Cue { kind: Kind::Close, from: self.last_frame?, to: None, anchor: self.anchor })
    }
}

fn h(raw: isize) -> HWND {
    HWND(raw as *mut _)
}

pub(super) fn root_foreground() -> Option<isize> {
    let root = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOTOWNER) };
    (!root.is_invalid()).then_some(root.0 as isize)
}

/// Ignore our own transient dock or Settings window during a user gesture.
pub(super) fn external_foreground() -> Option<isize> {
    root_foreground().filter(|w| identity(h(*w)).is_some_and(|id| id.process != std::process::id()))
}

/// Don't cover a modal dialog that Windows brought forward for the app.
pub(super) fn owned_foreground(window: isize) -> bool {
    let foreground = unsafe { GetForegroundWindow() };
    !foreground.is_invalid() && foreground.0 as isize != window && unsafe { GetAncestor(foreground, GA_ROOTOWNER) } == h(window)
}

/// Capture/revalidate the native minimized placement independently of
/// observer history once the actual pre-minimize geometry was accepted.
pub(super) fn minimized_placement(window:isize,expected:Identity,frame:Frame)->Option<PlacementStamp>{
    let live=snapshot(window)?;
    if live.identity!=expected||live.state!=State::Minimized{return None;}
    let (screen,scale)=current_output(window)?;
    if screen!=frame.screen||(scale-frame.scale).abs()>=0.001{return None;}
    placement_of(window,State::Minimized)
}

pub(super) fn current_output(window: isize) -> Option<(RectI, f32)> {
    let monitor = monitors::info_for(unsafe { MonitorFromWindow(h(window), MONITOR_DEFAULTTONEAREST) })?;
    Some((monitor.rect, monitor.scale))
}

fn identity(hwnd: HWND) -> Option<Identity> {
    let mut process = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
    (thread != 0 && process != 0).then_some(Identity { thread, process })
}

// Exact HWND identity for immediate native actions, independent of any
// usable visible geometry or DWM thumbnail surface.
pub(super) fn window_identity(window:isize)->Option<Identity>{identity(h(window))}

pub(super) fn same_identity(window: isize, expected: Identity) -> bool {
    identity(h(window)) == Some(expected)
}

pub(super) fn snapshot(window: isize) -> Option<Sample> {
    let hwnd = h(window);
    let id = identity(hwnd)?;
    if unsafe { GetAncestor(hwnd, GA_ROOTOWNER) } != hwnd {
        return None;
    }
    // A maximized window can retain WS_MAXIMIZE when iconic.
    let sample = |state, frame| Sample { identity: id, state, frame };
    if unsafe { IsIconic(hwnd) }.as_bool() {
        return Some(sample(State::Minimized, None));
    }
    let facts = winwatch::facts(hwnd);
    if !facts.visible || facts.cloaked {
        return Some(sample(State::Hidden, None));
    }
    let hmonitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let monitor = monitors::info_for(hmonitor)?;
    let mut bounds = RECT::default();
    if unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut bounds).cast(), size_of::<RECT>() as u32) }.is_err() {
        unsafe { GetWindowRect(hwnd, &mut bounds) }.ok()?;
    }
    let rect = RectI { left: bounds.left, top: bounds.top, right: bounds.right, bottom: bounds.bottom };
    if rect.width() < 48 || rect.height() < 48 || !rect.overlaps(&monitor.rect) {
        return None;
    }
    let (framed, game_popup) = crate::window::foreground::frame_flags(hwnd);
    let zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
    let mut native = RECT::default();
    let outer = unsafe { GetWindowRect(hwnd, &mut native) }.ok().map(|_| RectI {left:native.left,top:native.top,right:native.right,bottom:native.bottom});
    let state = if monitors::client_presents_fullscreen(rect, outer, crate::window::foreground::physical_client_bounds(hwnd), monitor.rect, monitors::physical_workarea(hmonitor), &facts.class, zoomed, framed, game_popup) {
        State::Fullscreen
    } else if zoomed {
        State::Maximized
    } else {
        State::Normal
    };
    Some(sample(state, Some(Frame { rect, screen: monitor.rect, scale: monitor.scale })))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Signal {
    Geometry,
    Minimize,
    Destroy,
}

impl Signal {
    pub(super) fn from_event(event: u32) -> Option<Self> {
        match event {
            EVENT_OBJECT_LOCATIONCHANGE | EVENT_SYSTEM_MINIMIZEEND => Some(Self::Geometry),
            EVENT_SYSTEM_MINIMIZESTART => Some(Self::Minimize),
            EVENT_OBJECT_DESTROY => Some(Self::Destroy),
            _ => None,
        }
    }
}

thread_local! {
    static TARGET: Cell<isize> = const { Cell::new(0) };
    static FOCUS: Cell<isize> = const { Cell::new(0) };
    static TRACKED: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
}

unsafe extern "system" fn on_event(_hook: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, child: i32, _thread: u32, at: u32) {
    let raw = hwnd.0 as isize;
    let Some(signal) = Signal::from_event(event) else { return };
    if raw == 0 || object != OBJID_WINDOW.0 || child != 0 || unsafe { GetTickCount() }.wrapping_sub(at) > 2_000 {
        return;
    }
    let relevant = match signal {
        Signal::Destroy => TRACKED.with_borrow(|t| t.contains(&raw)),
        Signal::Geometry if event == EVENT_OBJECT_LOCATIONCHANGE => FOCUS.get() == raw,
        _ => TRACKED.with_borrow(|t| t.contains(&raw)),
    };
    let receiver = TARGET.get();
    if relevant && receiver != 0 {
        let _ = unsafe { PostMessageW(Some(h(receiver)), WM_APP_DOCK_WINDOW, WPARAM(raw as usize), LPARAM(event as isize)) };
    }
}

struct Hook(isize);

impl Hook {
    fn new(first: u32, last: u32, pid: u32) -> Self {
        let hook = unsafe { SetWinEventHook(first, last, None, Some(on_event), pid, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) };
        Self(hook.0 as isize)
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        if self.0 != 0 {
            let _ = unsafe { UnhookWinEvent(HWINEVENTHOOK(self.0 as *mut _)) };
        }
    }
}

struct Hooks {
    _destroy: Hook,
    _minimize: Hook,
    location: Option<(u32, Hook)>,
}

impl Hooks {
    fn start(target: isize) -> Self {
        TARGET.set(target);
        Self { _destroy: Hook::new(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY, 0), _minimize: Hook::new(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, 0), location: None }
    }

    fn focus(&mut self, hwnd: Option<isize>) {
        FOCUS.set(hwnd.unwrap_or_default());
        let pid = hwnd.and_then(|w| identity(h(w))).map(|id| id.process);
        if self.location.as_ref().map(|(p, _)| *p) != pid {
            self.location = pid.map(|p| (p, Hook::new(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, p)));
        }
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        TARGET.set(0);
        FOCUS.set(0);
        TRACKED.with_borrow_mut(HashSet::clear);
    }
}

pub(super) enum MinimizeOrigin {
    Observed,
    DockClick(Option<Anchor>, Option<String>),
}

impl MinimizeOrigin {
    fn anchor(&self, current: Option<Anchor>, recorded: Option<Anchor>) -> Option<Anchor> {
        match self {
            Self::Observed => current.or(recorded),
            // An unavailable explicit cell should not become a different app,
            // overflow button, or mirrored dock after the window minimizes.
            Self::DockClick(source,_) => *source,
        }
    }
}

struct Pending {
    signal: Signal,
    start: u64,
    last: Option<Sample>,
    minimize: MinimizeOrigin,
}

use crate::window::notes::{self as detached, DetachedApp};

// The two built-in apps deliberately remain outside TRACKED and the
// external Shell task list. Their per-presentation histories are independent.
struct DetachedRecord {
    window: isize,
    generation: u64,
    record: Record,
    minimize: Option<Option<Anchor>>,
    restore: Option<Anchor>,
}
impl DetachedRecord {
    fn matches(&self, w: isize, generation: u64) -> bool { self.window == w && self.generation == generation }
}

#[derive(Default)]
pub(super) struct Observer {
    target: isize,
    hooks: Option<Hooks>,
    detached: HashMap<DetachedApp, DetachedRecord>,
    detached_marks: Option<[super::bar::NotesMark; 2]>,
    active: Option<isize>,
    records: HashMap<isize, Record>,
    pending: HashMap<isize, Pending>,
}

impl Observer {
    fn stop(&mut self) {
        if self.target != 0 {
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::KillTimer(Some(h(self.target)), TIMER) };
        }
        *self = Self::default();
    }

    fn watch(&mut self, target: Option<isize>) {
        if target.unwrap_or_default() == self.target {
            return;
        }
        self.stop();
        if let Some(w) = target {
            self.target = w;
            self.hooks = Some(Hooks::start(w));
        }
    }

    fn focus(&mut self, active: Option<isize>, now: u64) -> Option<isize> {
        if active == self.active {
            return None;
        }
        self.hooks.as_mut()?.focus(active);
        if let Some(previous) = self.active.and_then(|h| self.records.get_mut(&h)) {
            previous.seen = now;
        }
        self.active = active;
        self.prune(now);
        active
    }

    fn prune(&mut self, now: u64) {
        self.records.retain(|w, r| {
            Some(*w) == self.active
                || now.saturating_sub(r.seen) <= STALE_MS
                || self.pending.contains_key(w)
                || r.minimized_since.is_some_and(|since| now.saturating_sub(since) <= REOPEN_FRAME_MS)
        });
        if self.records.len() >= MAX_TRACKED {
            if let Some(old) = self.records.iter().filter(|(w, _)| Some(**w) != self.active).min_by_key(|(_, r)| r.seen).map(|(w, _)| *w) {
                self.records.remove(&old);
                self.pending.remove(&old);
            }
        }
        TRACKED.with_borrow_mut(|set| {
            set.clear();
            set.extend(self.records.keys().copied());
        });
    }

    fn record(&mut self, window: isize, sample: Sample, anchor: Option<Anchor>, now: u64) -> Option<Cue> {
        let visible=matches!(sample.state,State::Normal|State::Maximized);
        let placement=visible.then(||placement_of(window,sample.state)).flatten();
        if let Some(r) = self.records.get_mut(&window) {
            let cue=r.update(sample, anchor, now);
            if visible {r.placement=placement;}
            return cue;
        }
        self.prune(now);
        let mut record=Record::new(sample,anchor,now);
        record.placement=placement;
        self.records.insert(window, record);
        TRACKED.with_borrow_mut(|t| {
            t.insert(window);
        });
        None
    }

    fn signal(&mut self, window: isize, signal: Signal, now: u64) {
        if self.hooks.is_none() || !self.records.contains_key(&window) {
            return;
        }
        if self.pending.is_empty() && unsafe { windows::Win32::UI::WindowsAndMessaging::SetTimer(Some(h(self.target)), TIMER, TICK_MS, None) } == 0 {
            return;
        }
        self.pending
            .entry(window)
            .and_modify(|p| {
                if signal > p.signal {
                    *p = Pending { signal, start: now, last: None, minimize: MinimizeOrigin::Observed };
                }
            })
            .or_insert(Pending { signal, start: now, last: None, minimize: MinimizeOrigin::Observed });
    }
}

impl Host {
    pub(super) fn detached_custom_motion_enabled(&self, app: DetachedApp) -> bool {
        let entry = match app { DetachedApp::Notes => self.notes_entry, DetachedApp::Todo => self.todo_entry };
        entry && !self.bars.is_empty() && self.motion && self.cfg.window_effect != WindowEffect::Off && crate::window::motion::enabled()
    }

    pub(super) fn sync_notes_motion(&self) {
        for app in [DetachedApp::Notes, DetachedApp::Todo] {
            detached::sync_custom_motion_with_native(app,self.detached_custom_motion_enabled(app),self.cfg.window_effect==WindowEffect::Casino);
        }
    }

    pub(super) fn sync_native_motion(&mut self) {
        let target = if self.motion && self.cfg.window_effect == WindowEffect::Casino { self.bars.first().map(|b| b.hwnd.0 as isize) } else { None };
        let starting = target.is_some_and(|t| t != self.native_motion.target);
        self.native_motion.watch(target);
        if target.is_some() {
            self.native_motion_focus();
            if starting {
                // Seed already-open tasks once, without touching titles or
                // resampling every dock repaint. New tasks seed on arrival.
                let windows: Vec<_> = self.tasks.handles().take(MAX_TRACKED).collect();
                for window in windows {
                    self.seed_native_window(window);
                }
            }
        } else {
            self.release_open_motion();
            self.hide_title_motion();
        }
        self.sync_notes_motion();
    }

    /// Reuse only recent, actual visible geometry with the same native
    /// normal placement, restore-to-maximized flag, monitor work area / DPI
    /// and HWND identity. A rejected prediction never delays native restore.
    pub(super) fn trusted_minimized_frame(&self,w:isize)->Option<(Identity,Frame)> {
        let live=snapshot(w)?;
        let r=if let Some(app)=detached::detached_app(h(w)) {
            let generation=detached::open_generation(h(w))?;
            &self.native_motion.detached.get(&app).filter(|o|o.matches(w,generation))?.record
        } else { self.native_motion.records.get(&w)? };
        if r.placement?!=placement_of(w,State::Minimized)? {return None;}
        Some((live.identity,r.trusted_reopen(live,current_output(w)?,now())?))
    }

    /// Explicit docking claims this native iconic cycle before dispatch. A
    /// late MINIMIZEEND observation updates history but cannot start a second
    /// morph, including after the explicit observer was cancelled.
    pub(super) fn claim_explicit_restore(&mut self, w:isize, sample:Sample) {
        if sample.state != State::Minimized { return; }
        let at=now();
        if let Some(app)=detached::detached_app(h(w)) {
            let Some(generation)=detached::open_generation(h(w)) else { return };
            let book=&mut self.native_motion.detached;
            if !book.get(&app).is_some_and(|r|r.matches(w,generation)) {
                book.insert(app,DetachedRecord{window:w,generation,record:Record::new(sample,None,at),minimize:None,restore:None});
            }
            if let Some(owned)=book.get_mut(&app) {
                let _=owned.record.update(sample,None,at);
                owned.record.restore_claimed=true;
                owned.minimize=None;
                owned.restore=None;
            }
        } else if self.native_motion.hooks.is_some() && self.tasks.window(w).is_some() {
            let _=self.native_motion.record(w,sample,None,at);
            if let Some(r)=self.native_motion.records.get_mut(&w) {r.restore_claimed=true;}
            self.native_motion.pending.remove(&w);
            self.native_window_changed(w,Signal::Geometry);
        }
    }

    pub(super) fn note_detached_restore_source(&mut self, w: isize, generation: u64, anchor: Option<Anchor>) {
        let Some(app) = detached::detached_app(h(w)) else { return };
        if let Some(owned) = self.native_motion.detached.get_mut(&app).filter(|o| o.matches(w, generation)) {
            owned.restore = anchor;
        }
    }

    pub(super) fn owned_detached_minimize_intent(&mut self, w: isize, generation: u64, anchor: Option<Anchor>) {
        self.sample_owned_detached(w, generation);
        let Some(app) = detached::detached_app(h(w)) else { return };
        if let Some(owned) = self.native_motion.detached.get_mut(&app).filter(|o| o.matches(w, generation)) {
            owned.minimize = Some(anchor);
        }
    }

    pub(super) fn sample_owned_detached(&mut self, w: isize, generation: u64) {
        if detached::open_generation(h(w)) != Some(generation) { return }
        let Some(app) = detached::detached_app(h(w)) else { return };
        let hit = super::bar::detached_hit(app);
        let marks = [super::bar::NotesMark::sample(), super::bar::NotesMark::sample_todo()];
        if self.native_motion.detached_marks != Some(marks) {
            self.native_motion.detached_marks = Some(marks);
            self.redraw_all();
        }
        let Some(sample) = snapshot(w) else { return };
        if matches!(sample.state,State::Normal|State::Maximized){self.retire_restore_receipt(w);}
        let anchor = sample.frame.and_then(|f| self.title_motion_anchor(w, f.rect));
        let at=now();
        let visible=matches!(sample.state,State::Normal|State::Maximized);
        let placement=visible.then(||placement_of(w,sample.state)).flatten();
        let book=&mut self.native_motion.detached;
        let Some(owned)=book.get_mut(&app).filter(|o|o.matches(w,generation)) else {
            let mut record=Record::new(sample,anchor,at);
            record.placement=placement;
            book.insert(app,DetachedRecord{window:w,generation,record,minimize:None,restore:None});
            return;
        };
        let was = owned.record.sample.state;
        if sample.state != State::Minimized { owned.minimize = None; }
        if sample.state == State::Minimized { owned.restore = None; }
        let cue = owned.record.update(sample, anchor, at);
        if visible {owned.record.placement=placement;}
        if !detached::owns_custom_motion(h(w)) {
            owned.minimize = None;
            owned.restore = None;
            self.retire_detached_effects(w);
            return;
        }
        let restored = was == State::Minimized && matches!(sample.state, State::Normal | State::Maximized);
        let restore = if restored { owned.restore.take() } else { None };
        let intent = if cue.as_ref().is_some_and(|c| c.kind == Kind::Minimize) { owned.minimize.take() }
            else { owned.minimize = None; None };
        if restored {
            if !self.owns_open_observation(w) { self.retire_detached_flight(w); }
            if let Some(a) = restore
                && let Some(i)=self.bars.iter().position(|b| b.hwnd.0 as isize==a.bar && b.hiding.place()==Place::Out && b.part_on_screen(hit)==Some(a.rect)) {
                self.owned_glide(w,i,a.rect,sample.frame.map(|f|f.rect),true);
            }
        }
        let Some(cue) = cue else { return };
        // Detached direct Notch/native restore has no clicked Dock anchor.
        // The real native transition remains available; never invent a cue.
        if cue.kind == Kind::Restore { return; }
        let anchor = if cue.kind == Kind::Minimize {
            match intent {
                Some(requested) => requested.and_then(|a| {
                    let bar = self.bars.iter().find(|b| b.hwnd.0 as isize == a.bar && b.hiding.place() == Place::Out)?;
                    let rect = bar.part_on_screen(hit)?;
                    (rect == a.rect).then_some(a)
                }),
                None => self.title_motion_anchor(w, cue.from.rect),
            }
        } else { None };
        if cue.kind == Kind::Resize { self.cancel_owned_open(w); }
        if cue.kind == Kind::Minimize && self.cfg.window_effect == WindowEffect::Glide
            && let Some(a) = anchor && let Some(i)=self.bar_index(h(a.bar)) {
            self.owned_glide(w,i,a.rect,Some(cue.from.rect),false);
            return;
        }
        let screen = cue.to.map_or(cue.from.screen, |f| union(cue.from.screen, f.screen));
        self.play_confirmed_title_motion(w, cue.kind, cue.from.rect, cue.to.map(|f| f.rect), screen, cue.to.map_or(cue.from.scale, |f| f.scale), anchor);
    }

    pub(super) fn close_owned_detached(&mut self, w: isize, generation: u64) {
        // hide() retires this epoch; never act on either new app presentation.
        let Some(app) = detached::detached_app(h(w)) else { return };
        if detached::open_generation(h(w)).is_some() { return }
        if !self.native_motion.detached.get(&app).is_some_and(|o| o.matches(w, generation)) { return }
        let owned = self.native_motion.detached.remove(&app).unwrap();
        self.cancel_owned_open(w);
        self.retire_detached_effects(w);
        if detached::owns_custom_motion(h(w))
            && matches!(owned.record.sample.state, State::Normal | State::Maximized)
            && let Some(f) = owned.record.last_frame {
            self.play_confirmed_title_motion(w, Kind::Close, f.rect, None, f.screen, f.scale, None);
        }
    }

    pub(super) fn reset_native_motion(&mut self) {
        self.native_motion.stop();
    }

    pub(super) fn native_motion_focus(&mut self) {
        let active = root_foreground().filter(|w| self.tasks.window(*w).is_some() && !self.is_ours(*w));
        if let Some(w) = self.native_motion.focus(active, now()) {
            if self.native_motion.records.contains_key(&w) {
                // A minimize-start/restore may already be queued. Do not
                // consume a transition just because focus got there first.
                self.native_window_changed(w, Signal::Geometry);
            } else {
                self.seed_native_window(w);
            }
        }
    }

    pub(super) fn seed_native_window(&mut self, w: isize) {
        if self.native_motion.hooks.is_none() || self.native_motion.records.contains_key(&w) || self.tasks.window(w).is_none() {
            return;
        }
        if let Some(sample) = snapshot(w) {
            let anchor = sample.frame.and_then(|f| self.title_motion_anchor(w, f.rect));
            self.native_motion.record(w, sample, anchor, now());
        }
    }

    pub(super) fn note_native_minimize_request(&mut self, w: isize, origin: MinimizeOrigin) {
        if self.native_motion.hooks.is_none() || self.tasks.window(w).is_none() {
            return;
        }
        // Read real geometry before posting an explicit dock minimize;
        // on a quick repeat click the observing WinEvent can be pending.
        if let Some(sample) = snapshot(w).filter(|s| matches!(s.state, State::Normal | State::Maximized) && s.frame.is_some()) {
            let anchor = sample.frame.and_then(|f| self.title_motion_anchor(w, f.rect));
            self.native_motion.record(w, sample, anchor, now());
        }
        self.native_window_changed(w, Signal::Minimize);
        if let Some(pending) = self.native_motion.pending.get_mut(&w)
            && pending.signal == Signal::Minimize
        {
            pending.minimize = origin;
        }
    }

    pub(super) fn note_native_close_request(&mut self, w: isize) {
        self.seed_native_window(w);
        if let Some(r) = self.native_motion.records.get_mut(&w) {
            r.seen = now();
        }
    }

    pub(super) fn native_window_changed(&mut self, w: isize, signal: Signal) {
        if signal==Signal::Destroy {self.cancel_owned_open(w);}
        self.native_motion.signal(w, signal, now());
    }

    pub(super) fn on_native_motion_timer(&mut self, hwnd: HWND) {
        if self.native_motion.target != hwnd.0 as isize {
            return;
        }
        let at = now();
        let work = std::mem::take(&mut self.native_motion.pending);
        for (w, mut p) in work {
            let ended = at.saturating_sub(p.start) >= SETTLE_MS;
            if p.signal == Signal::Destroy {
                let alive = unsafe { IsWindow(Some(h(w))) }.as_bool();
                if alive && !ended && identity(h(w)).is_some_and(|id| self.native_motion.records.get(&w).is_some_and(|r| r.sample.identity == id)) {
                    self.native_motion.pending.insert(w, p);
                } else if !alive {
                    TRACKED.with_borrow_mut(|set| {
                        set.remove(&w);
                    });
                    if let Some(cue) = self.native_motion.records.remove(&w).and_then(|r| r.destroyed(at, self.native_motion.active == Some(w), alive)) {
                        self.play_confirmed_title_motion(w, cue.kind, cue.from.rect, cue.to.map(|f| f.rect), cue.from.screen, cue.from.scale, cue.anchor);
                    }
                }
                continue;
            }
            let snap = snapshot(w);
            let stable = snap.is_some() && snap == p.last;
            let changes_state = snap.zip(self.native_motion.records.get(&w)).is_some_and(|(s, r)| s.state != r.sample.state);
            let wait_for_minimize = p.signal == Signal::Minimize && snap.is_none_or(|s| s.state != State::Minimized);
            if !ended && (wait_for_minimize || (changes_state && !stable) || snap.is_none()) {
                p.last = snap;
                self.native_motion.pending.insert(w, p);
                continue;
            }
            if let Some(sample) = snap {
                if matches!(sample.state,State::Normal|State::Maximized){self.retire_restore_receipt(w);}
                let anchor = sample.frame.and_then(|f| self.title_motion_anchor(w, f.rect));
                if let Some(cue) = self.native_motion.record(w, sample, anchor, at) {
                    if !external_observation_draws(cue.kind) {
                        // No second flying outline over a real, already
                        // restored HWND. A pending explicit Dock gesture
                        // keeps its independently validated handoff lane.
                        if !self.owns_open_observation(w){self.retire_window_flight(w);}
                        continue;
                    }
                    let anchor = if cue.kind == Kind::Minimize {
                        match &p.minimize {
                            MinimizeOrigin::Observed => p.minimize.anchor(self.title_motion_anchor(w, cue.from.rect), cue.anchor),
                            MinimizeOrigin::DockClick(source,pin) => source.filter(|src| {
                                let Some(bar) = self.bars.iter().find(|b| b.hwnd.0 as isize == src.bar) else { return false };
                                let Some(group) = self.tasks.group_of(w) else { return false };
                                let Some(i) = bar.slot_for(&self.tasks.groups()[group].key,src.rect) else { return false };
                                bar.identity_of(i).is_some_and(|(_,p)|p==pin.as_deref())
                            }),
                        }
                    } else { None };
                    let screen = cue.to.map_or(cue.from.screen, |f| union(cue.from.screen, f.screen));
                    let scale = cue.to.map_or(cue.from.scale, |f| f.scale);
                    self.play_confirmed_title_motion(w, cue.kind, cue.from.rect, cue.to.map(|f| f.rect), screen, scale, anchor);
                }
            }
        }
        if self.native_motion.pending.is_empty() {
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::KillTimer(Some(hwnd), TIMER) };
        }
    }

    pub(super) fn title_motion_anchor(&self, window: isize, frame: RectI) -> Option<Anchor> {
        if let Some(app) = detached::detached_app(h(window)) {
            detached::open_generation(h(window))?;
            let centre = (frame.left + frame.width() / 2, frame.top + frame.height() / 2);
            let hit=super::bar::detached_hit(app);
            let mut anchors=self.bars.iter().filter(|b| b.hiding.place()==Place::Out)
                .filter_map(|b| Some((b.monitor.rect.contains(centre.0,centre.1), Anchor{bar:b.hwnd.0 as isize, rect:b.part_on_screen(hit)?})));
            return anchors.clone().find(|(same,_)|*same).or_else(||anchors.next()).map(|(_,a)|a);
        }
        let group = &self.tasks.groups()[self.tasks.group_of(window)?];
        let centre = (frame.left + frame.width() / 2, frame.top + frame.height() / 2);
        let mut same = None;
        let mut fallback = None;
        for (i, bar) in self.bars.iter().enumerate().filter(|(_, b)| b.hiding.place() == Place::Out) {
            let Some(index) = self.bar_groups(i).iter().position(|g| g.same_slot(group)) else { continue };
            let pin=self.pin_entry(group);
            if bar.identity_of(index)!=Some((group.key.as_str(),pin.as_deref())) {continue;}
            let Some(rect) = bar.part_on_screen(super::bar::BarHit::Task(index)) else { continue };
            let anchor = Anchor { bar: bar.hwnd.0 as isize, rect };
            if bar.monitor.rect.contains(centre.0, centre.1) {
                same = Some(anchor);
                break;
            }
            fallback.get_or_insert(anchor);
        }
        same.or(fallback)
    }
}

#[cfg(test)]
pub(super) fn fixture_identity(process:u32,thread:u32)->Identity {Identity{process,thread}}

#[cfg(test)]
pub(super) fn fixture_quick_reopen(visible: Sample, live: Sample, output: (RectI, f32)) -> Option<Frame> {
    Record::new(visible, None, 2).trusted_reopen(live, output, 3)
}

pub(super) fn union(a: RectI, b: RectI) -> RectI {
    RectI { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) }
}

#[cfg(test)]
impl Observer {
    /// Exercise the explicit dock route without installing any process-wide
    /// OS hook or watching a single other application's window.
    pub(super) fn owned_fixture(target: HWND) -> Self {
        Self { target:target.0 as isize, hooks:Some(Hooks{_destroy:Hook(0),_minimize:Hook(0),location:None}), ..Default::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: RectI = RectI { left: -1600, top: 0, right: 0, bottom: 960 };
    const WORK: RectI = RectI { bottom: 920, ..SCREEN };
    const NORMAL: RectI = RectI { left: -1420, top: 18, right: -390, bottom: 812 };
    const ID: Identity = Identity { thread: 3, process: 7 };

    fn sample(state: State, rect: Option<RectI>) -> Sample {
        Sample { identity: ID, state, frame: rect.map(|rect| Frame { rect, screen: SCREEN, scale: 1.25 }) }
    }

    #[test]
    fn native_window_moves_do_not_animate_but_maximize_and_restore_do_once() {
        let normal = sample(State::Normal, Some(NORMAL));
        let max = sample(State::Maximized, Some(WORK));
        let mut r = Record::new(normal, None, 1);
        assert!(r.update(sample(State::Normal, Some(RectI { top: 0, ..NORMAL })), None, 2).is_none());
        let cue = r.update(max, None, 3).unwrap();
        assert_eq!((cue.kind, cue.to.unwrap().rect), (Kind::Resize, WORK));
        assert!(r.update(max, None, 4).is_none());
        assert_eq!(r.update(normal, None, 5).unwrap().from.rect, WORK);
        let full = sample(State::Fullscreen, Some(SCREEN));
        assert!(r.update(full, None, 6).is_none());
        assert!(r.update(normal, None, 7).is_none());
    }

    #[test]
    fn dock_minimize_keeps_the_clicked_mirrored_launcher_without_retargeting() {
        let source = Anchor { bar: 23, rect: RectI { left: 91, top: 986, right: 130, bottom: 1024 } };
        let other = Anchor { bar: 9, rect: RectI { left: -1410, top: 885, right: -1364, bottom: 930 } };
        assert_eq!(MinimizeOrigin::DockClick(Some(source),Some("original.lnk".into())).anchor(Some(other), Some(other)), Some(source));
        assert_eq!(MinimizeOrigin::DockClick(None,None).anchor(Some(other), Some(other)), None);
        assert_eq!(MinimizeOrigin::Observed.anchor(Some(other), Some(source)), Some(other));
        assert_eq!(MinimizeOrigin::Observed.anchor(None, Some(source)), Some(source));
    }

    #[test]
    fn minimize_retains_last_frame_and_native_restore_uses_the_actual_destination_once() {
        // Native restoration still updates identity/frame and clears the
        // old minimize lane, but only an explicit Dock click may animate
        // the actual content growing. Never replay after native activation.
        assert!(!external_observation_draws(Kind::Restore));
        for kind in [Kind::Minimize,Kind::Resize,Kind::Close] {assert!(external_observation_draws(kind));}
        let max = sample(State::Maximized, Some(WORK));
        let mut r = Record::new(max, None, 10);
        let min = sample(State::Minimized, None);
        let cue = r.update(min, None, 11).unwrap();
        assert_eq!((cue.kind, cue.from.rect), (Kind::Minimize, WORK));
        assert!(r.update(min, None, 12).is_none());
        assert_eq!(r.update(max,None,13).map(|c|(c.kind,c.from.rect)),Some((Kind::Restore,WORK)));
        assert!(r.update(max,None,14).is_none());
        r.update(min,None,15);
        r.restore_claimed=true;
        assert!(r.update(max,None,16).is_none(),"explicit restore already owns this iconic cycle");
        r.update(min,None,17);
        assert_eq!(r.update(max,None,18).map(|c|c.kind),Some(Kind::Restore));
    }

    #[test]
    fn only_unchanged_recent_normal_or_maximized_geometry_can_stage_reopen() {
        let min = sample(State::Minimized, None);
        for (state, rect) in [(State::Normal, NORMAL), (State::Maximized, WORK)] {
            let mut r = Record::new(sample(state, Some(rect)), None, 10);
            r.update(min, None, 20);
            assert_eq!(r.trusted_reopen(min, (SCREEN, 1.25), 30).unwrap().rect, rect);
            assert!(r.trusted_reopen(min, (SCREEN, 1.5), 30).is_none());
            assert!(r.trusted_reopen(min, (WORK, 1.25), 30).is_none());
            assert!(r.trusted_reopen(min, (SCREEN, 1.25), 21 + REOPEN_FRAME_MS).is_none());
            let changed = Sample { identity: Identity { thread: 44, ..ID }, ..min };
            assert!(r.trusted_reopen(changed, (SCREEN, 1.25), 30).is_none());
        }
        let mut theater = Record::new(sample(State::Fullscreen, Some(SCREEN)), None, 15);
        theater.update(min, None, 20);
        assert!(theater.trusted_reopen(min, (SCREEN, 1.25), 30).is_none());
        assert!(Record::new(min, None, 20).trusted_reopen(min, (SCREEN, 1.25), 30).is_none());
    }

    #[test]
    fn first_quick_reopen_can_precede_the_minimize_observer_without_guessing_bounds() {
        let min = sample(State::Minimized, None);
        for (state, rect) in [(State::Normal, NORMAL), (State::Maximized, WORK)] {
            let visible = sample(state, Some(rect));
            let pending_start = Record::new(visible, None, 10);
            assert_eq!(pending_start.trusted_reopen(min, (SCREEN, 1.25), 11).unwrap().rect, rect);
            assert!(pending_start.trusted_reopen(visible, (SCREEN, 1.25), 11).is_none());
            assert!(pending_start.trusted_reopen(min, (SCREEN, 1.25), 11 + STALE_MS).is_none());
            assert!(pending_start.trusted_reopen(min, (SCREEN, 1.5), 11).is_none());
            let unrelated = Sample { identity: Identity { process: 8, ..ID }, ..min };
            assert!(pending_start.trusted_reopen(unrelated, (SCREEN, 1.25), 11).is_none());
        }
        for st in [State::Hidden, State::Fullscreen, State::Minimized] {
            assert!(Record::new(sample(st, Some(NORMAL)), None, 10).trusted_reopen(min, (SCREEN, 1.25), 11).is_none());
        }
        let offscreen = sample(State::Normal, Some(RectI { left: -1601, ..NORMAL }));
        assert!(Record::new(offscreen, None, 10).trusted_reopen(min, (SCREEN, 1.25), 11).is_none());
    }

    #[test]
    fn save_prompt_tray_hide_and_stale_identity_do_not_masquerade_as_close() {
        let normal = sample(State::Normal, Some(NORMAL));
        let mut r = Record::new(normal, None, 10);
        assert!(r.destroyed(11, true, true).is_none());
        assert!(r.update(sample(State::Hidden, None), None, 12).is_none());
        assert!(r.destroyed(13, true, true).is_none());
        assert_eq!(r.destroyed(14, true, false).unwrap().from.rect, NORMAL);
        assert!(r.destroyed(CLOSE_CONTEXT_MS + 13, false, false).is_none());
        let mut minimized = Record::new(normal, None, 1);
        assert!(minimized.update(sample(State::Minimized, None), None, 2).is_some());
        assert!(minimized.destroyed(3, true, false).is_none());
        assert!(minimized.update(sample(State::Hidden, None), None, 4).is_none());
        assert!(minimized.destroyed(5, true, false).is_none());

        let fullscreen = sample(State::Fullscreen, Some(SCREEN));
        let mut theater = Record::new(fullscreen, None, 1);
        assert!(theater.update(sample(State::Hidden, None), None, 2).is_none());
        assert!(theater.destroyed(3, true, false).is_none());
        let reused = Sample { identity: Identity { process: 8, ..ID }, ..sample(State::Maximized, Some(WORK)) };
        assert!(r.update(reused, None, 20).is_none());
    }
}
