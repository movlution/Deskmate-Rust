//! One dock window (one per monitor): a glass dock in the middle of its
//! side, drawn from a `BarScene`, and hit-tested for clicks. As a notch it
//! hangs flush from the edge with curved shoulders at both ends (the window
//! includes them; the buttons sit in the body between); as an island it is
//! a rounded pill floating off the edge; full width, a square strip along
//! the whole edge like Windows' taskbar.
//!
//! The dock is only as long as its contents. When that length changes it
//! springs to the new one the way the island does: growing moves the window
//! first and grows the glass from where it was; shrinking shrinks the glass
//! inside the window, which follows once the animation ends
//! (`finish_shrink`).

use std::sync::Once;

use std::f32::consts::FRAC_PI_2;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW, LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, RegisterClassExW, SWP_HIDEWINDOW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos, WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, Result, w};

use super::geometry::{self, Side};
use super::hide::{self, Hiding, Place};
use super::drop;
use super::layout::{BUTTON_W, Contents, DockParts, layout_dock};
use super::lens::Lens;
use super::motion::{self, Kind, Pose, Seen};
use super::netwatch::NetIcon;
use crate::config::{Backdrop, BarShape, Rgba, TaskbarCfg, Theme};
use crate::controls::tiles::{WIFI_BARS, battery_color, battery_glyph, volume_glyph};
use crate::layout::{RectF, RectI, whole_px_dip};
use crate::log;
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn};
use crate::monitors::MonitorInfo;
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::render::shoulder::Edge;
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};
use crate::window::overlay;

mod paint;
mod pop;

use paint::{Look, hover_for, paint, paint_lifted, union_rects};

pub const CLASS: PCWSTR = w!("DeskmateBar");

/// The dock's corner radius (DIP).
const DOCK_RADIUS: f32 = 14.0;
/// A notch dock's curved shoulders where it meets the screen edge (DIP).
const SHOULDER: f32 = 10.0;

/// How much of a tucked dock's window stays on the screen's edge (px).
const STRIP_PX: i32 = 2;
/// The Windows logo on the Start button (DIP).
const LOGO: f32 = 22.0;
const LOGO_GAP: f32 = 1.5;
/// What lies behind anything on the dock when it is hovered or in front
/// (DIP): this tall across the dock everywhere, so apps, tray, battery and
/// clock line up with the same room above and below; the least room left on
/// each side across the dock, and the least gap to the next one.
const HIGHLIGHT: f32 = 36.0;
const HIGHLIGHT_EDGE: f32 = 4.0;
const HIGHLIGHT_APART: f32 = 4.0;
const HIGHLIGHT_RADIUS: f32 = 7.0;
/// The battery's and clock's highlight: this far inside their cell (DIP).
const WIDE_INSET: f32 = 3.0;
const HOVER_ALPHA: u8 = 0x1A;
/// The glass's lit rim, on the side facing the middle of the screen.
const RIM: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0x1A);
const LINE_H: f32 = 17.0;
const TEXT_SIZE: f32 = 13.0;
const BATTERY_ICON: f32 = 18.0;
/// Between the battery's icon and its percentage.
const BATTERY_GAP: f32 = 3.0;
/// App icons (DIP).
pub const ICON: f32 = 28.0;
/// A tray icon (Windows' small icon size) and the "^" arrow.
pub const TRAY_ICON: f32 = 20.0;
const CHEVRON: f32 = 14.0;
/// The running pill (DIP): thickness, and its length for a running app and
/// for the one in front.
const PILL_THICK: f32 = 3.0;
const PILL_RUNNING: f32 = 5.0;
const PILL_GROUP: f32 = 12.0;
const PILL_GAP: f32 = 2.0;
const PILL_ACTIVE: f32 = 16.0;
/// Behind the app in front, and behind one asking for attention.
const ACTIVE_ALPHA: u8 = 0x1E;
const FLASH_ALPHA: u8 = 0x42;
/// An unread badge (DIP): its height, its text, and how far it hangs over
/// the icon's corner.
const BADGE_H: f32 = 13.0;
const BADGE_TEXT: f32 = 9.0;
const BADGE_OVER: f32 = 5.0;
/// The gleam over a freshly pinned app at its brightest.
const GLEAM_ALPHA: f32 = 96.0;
const BADGE_COLOR: Rgba = Rgba(0xE5, 0x39, 0x4B, 0xFF);
/// An icon grown less than this is drawn as it is.
/// Segoe Fluent Icons: "more" and a plain app, for one without an icon.
const GLYPH_MIC: char = '\u{E720}';
const GLYPH_MIC_OFF: char = '\u{EC54}';
const MIC_ICON: f32 = 18.0;
const MUTED: Rgba = Rgba(0xFF, 0x6B, 0x6B, 0xFF);
const GLYPH_MORE: char = '\u{E712}';
const GLYPH_APP: char = '\u{ECAA}';
const GLYPH_ETHERNET: char = '\u{E839}';
const GLYPH_AIRPLANE: char = '\u{E709}';
const GLYPH_GLOBE: char = '\u{E774}';
const STATUS_ICON: f32 = 18.0;

/// State captured with the scene, not polled while the lens or impact paints.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum NotesMark { Closed, Background, Active }

/// Built-in launcher mapping used by the same motion adapter as task cells.
pub(super) fn detached_hit(app: crate::window::notes::DetachedApp) -> BarHit {
    use crate::window::notes::DetachedApp;
    match app { DetachedApp::Notes=>BarHit::Notes, DetachedApp::Todo=>BarHit::Todo }
}

impl NotesMark {
    pub(super) fn sample_todo() -> Self {
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindowVisible};
        if !crate::window::notes::todo_running() { return Self::Closed; }
        let front = unsafe { GetForegroundWindow() };
        if crate::window::notes::todo_owns(front) && unsafe { IsWindowVisible(front).as_bool() && !IsIconic(front).as_bool() } { Self::Active } else { Self::Background }
    }
    pub(super) fn sample() -> Self {
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindowVisible};
        if !crate::window::notes::running() { return Self::Closed; }
        let front = unsafe { GetForegroundWindow() };
        // A minimized last window can remain foreground briefly. It is running, not active.
        if crate::window::notes::owns(front) && unsafe { IsWindowVisible(front).as_bool() && !IsIconic(front).as_bool() } {
            Self::Active
        } else { Self::Background }
    }
}

/// What a point on the dock is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarHit {
    Start,
    Notes,
    Todo,
    Task(usize),
    More,
    Tray(usize),
    Chevron,
    Mic,
    Wifi,
    Volume,
    Battery,
    Clock,
    /// The strip that shows the desktop.
    Desktop,
}

/// The network button, as the dock draws it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NetLook {
    pub icon: NetIcon,
    pub internet: bool,
}

/// The microphone, as its button shows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mic {
    pub muted: bool,
    /// An app is listening.
    pub in_use: bool,
}

/// Everything a dock shows, built by the host for each draw.
pub struct BarScene {
    /// (time, date), when the dock has a clock.
    pub clock: Option<(String, String)>,
    pub accent: Rgba,
    pub hover: Option<BarHit>,
    pub start_open: bool,
    /// The built-in Notes app button and its open state.
    pub(super) notes: Option<NotesMark>,
    pub(super) todo: Option<NotesMark>,
    pub notes_icon: Option<ID2D1Bitmap1>,
    pub todo_icon: Option<ID2D1Bitmap1>,
    /// `None` on a PC without one, or when its button is off.
    pub mic: Option<Mic>,
    /// Network / Wi-Fi button, when enabled.
    pub wifi: Option<NetLook>,
    /// Sound / volume button `(level, muted)`, when enabled and an audio output exists.
    pub volume: Option<(f32, bool)>,
    /// (percent, charging); `None` on a PC without a battery.
    pub battery: Option<(u8, bool)>,
    /// Every app, pinned ones first. Those that don't fit go under "more".
    pub tasks: Vec<TaskCell>,
    /// The tray icons kept on the dock (a missing picture leaves a gap).
    pub tray: Vec<Option<ID2D1Bitmap1>>,
    /// The "^" button when icons are kept off the dock: whether its
    /// flyout is open.
    pub chevron: Option<bool>,
    /// With the "Show desktop" strip at the end.
    pub desktop: bool,
    /// Its short line; without it the strip shows only under the pointer.
    pub desktop_line: bool,
}

/// One app's button.
pub struct TaskCell {
    /// Which app it is (its group's key).
    pub key: String,
    /// Original pin path / AppID distinguishes shortcuts that share a program.
    pub pin_entry: Option<String>,
    pub icon: Option<ID2D1Bitmap1>,
    /// Unread notifications, as its badge says it.
    pub badge: Option<String>,
    pub running: bool,
    pub grouped: bool,
    /// One of its windows is in front.
    pub active: bool,
    /// One of its windows asks for attention.
    pub flashing: bool,
}

/// Action animations resolve against the current rendered cell, not a
/// synthetic application key or a position that can be reused after a redraw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MotionCell {
    Start, Notes, Todo, Group(String), Exact { key: String, pin: Option<String> },
}

impl MotionCell {
    fn resolve(&self, parts: &DockParts, tasks: &[TaskCell]) -> Option<RectF> {
        let slot = match self {
            Self::Start => return Some(parts.start),
            Self::Notes => return parts.notes,
            Self::Todo => return parts.todo,
            Self::Group(key) => tasks.iter().position(|t| &t.key == key),
            Self::Exact { key, pin } => tasks.iter().position(|t| &t.key == key && &t.pin_entry == pin),
        }?;
        parts.tasks.get(slot).copied()
    }
}

/// What the dock shows of each app, to tell what changed.
pub fn seen(tasks: &[TaskCell]) -> Vec<Seen> {
    tasks.iter().map(|t| Seen { key: t.key.clone(), badge: motion::badge_count(t.badge.as_deref()), flashing: t.flashing }).collect()
}

/// What of the casino the dock shows (see `IconStyle`, `HoverLook`,
/// `RunningMarks`).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Style {
    /// Cards turned on a click, coins, gold, cards dealt and taken out.
    pub casino: bool,
    /// New original Arcade Ace artwork, not an alias for Casino behavior.
    pub arcade: bool,
    /// Icons under the pointer lifted and fanned out like cards.
    pub cards: bool,
    /// Chips under running apps.
    pub chips: bool,
}

impl Style {
    pub fn of(cfg: &TaskbarCfg) -> Style { Self::for_theme(cfg,false) }

    pub fn for_theme(cfg: &TaskbarCfg, balatro: bool) -> Style {
        use crate::config::{HoverLook, IconStyle, RunningMarks};
        let casino=cfg.icon_style == IconStyle::Casino;
        Style { casino, arcade: balatro && casino, cards: cfg.hover == HoverLook::Cards, chips: cfg.marks == RunningMarks::Chips }
    }
}

/// An unpinned app's card on its way out: where its button was (screen
/// px), its picture, and since when.
struct Ghost {
    at: RectI,
    icon: Option<ID2D1Bitmap1>,
    timing: motion::Timing,
}

/// Room beside the dock for cards dealt in and taken out (DIP).
const MOTION_ROOM: f32 = 64.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Reveal {
    #[default]
    Idle,
    Preparing,
    Sliding { token: usize, deadline: u64 },
}

impl Reveal {
    fn wait_ms(self, now: u64) -> Option<u64> {
        match self {
            Self::Sliding { deadline, .. } => Some(deadline.saturating_sub(now)),
            _ => None,
        }
    }

    fn finish(&mut self, token: usize) -> bool {
        if !matches!(*self, Self::Sliding { token: active, .. } if token == active) {
            return false;
        }
        *self = Self::Idle;
        true
    }
}

fn lift_ready(presented: bool, reveal: Reveal, resizing: bool, place: Place, busy: bool) -> bool {
    presented && reveal == Reveal::Idle && !resizing && place == Place::Out && busy
}

/// The paint surface itself carries a visible tint beneath the icons. Host
/// blur can be late or absent, so a frame never depends on it for a panel.
fn panel_underlay(tint: Rgba) -> Rgba {
    Rgba(tint.0, tint.1, tint.2, 0x48)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaintState {
    Visible,
    IntentionallyHidden,
    Missing,
}

#[derive(Default)]
struct PaintHealth {
    misses: u8,
}

impl PaintHealth {
    fn failed(&mut self, state: PaintState) -> bool {
        self.misses = if state == PaintState::Missing { self.misses.saturating_add(1) } else { 0 };
        self.misses >= 3
    }
}

pub struct Bar {
    pub hwnd: HWND,
    pub monitor: MonitorInfo,
    pub visual: IslandVisual,
    /// Every part, in window DIPs.
    pub parts: DockParts,
    pub hits: Vec<(RectF, BarHit)>,
    pub(super) keyboard: Option<super::access::Navigation>,
    /// The icons' growth under the pointer.
    pub lens: Lens,
    pub(super) lens_tick: Option<u64>,
    /// What was last drawn, to draw again as the icons grow.
    scene: Option<BarScene>,
    /// The strip the dock has along its edge (physical px).
    pub area: RectI,
    /// During a Settings scrub, only the painted bounds are provisional.
    pub(super) previewing: bool,
    /// The strip Windows holds for this dock as an app bar, if any.
    pub(super) appbar: super::appbar::Reservation,
    /// Where the window is (physical px); longer than `dock` while it shrinks.
    pub rect: RectI,
    /// Where the window was when its parts were laid out: `hits` count from
    /// there, also while the dock is tucked and the window only a strip.
    laid: RectI,
    /// Where the dock is (physical px); `None` until the first draw.
    dock: Option<RectI>,
    /// The same while it isn't swollen under the pointer.
    rest: Option<RectI>,
    /// A shrink is animating; the window follows when it ends.
    shrinking: bool,
    /// Where the window takes the pointer, when not all of it (see `clip`).
    clipped: Option<RectI>,
    /// Whether it makes way for windows (see `hide`).
    pub hiding: Hiding,
    /// Sliding into its edge; the window becomes a strip when it ends.
    tucking: bool,
    tuck_deadline: u64,
    /// Coming back out from tucked/hidden; the next lay_out jumps straight to the
    /// up-to-date dock size before sliding in.
    opening: bool,
    reveal: Reveal,
    resizing: bool,
    presented: bool,
    theme_ready: bool,
    paint_health: PaintHealth,
    host_blur: bool,
    /// The pointer is pushing against its edge; `TIMER_EDGE` runs.
    pub edge_touched: bool,
    pub side: Side,
    /// The icons while they grow under the pointer, made on first use;
    /// `None` also when it couldn't be, and then they stay in the dock.
    pop: Option<pop::Pop>,
    /// Thickness and gap from the screen edge (DIP).
    thick: f32,
    gap: f32,
    /// The edge a notch dock hangs from; `None` for an island.
    hang: Option<Edge>,
    /// The whole dock is laid out at one thickness and drawn this much larger
    /// or smaller, so all on it keeps its proportion to the dock.
    zoom: f32,
    /// Along the whole edge, square, with the apps in the middle.
    full: bool,
    align_top: bool,
    /// Icons in motion: Start (`None`) or an app, how, and since when (tick ms).
    motions: Vec<(MotionCell, Kind, motion::Timing)>,
    motion_pace: f32,
    wave: Option<super::ripple::Wave>,
    last_motion_frame: bool,
    /// Unpinned apps' cards leaving.
    ghosts: Vec<Ghost>,
    pub style: Style,
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

fn create_window(r: RectI) -> Result<(HWND, bool)> {
    register_class();
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED,
            CLASS,
            w!("Deskmate taskbar"),
            WS_POPUP,
            r.left,
            r.top,
            r.width(),
            r.height(),
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        if let Err(e) = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) {
            let _ = DestroyWindow(hwnd);
            return Err(e);
        }
        // Opt in to blur only on Windows 11. A refused backdrop leaves a tint,
        // not a missing panel beneath the icons.
        let blur = crate::platform::dwm::enable_host_backdrop(hwnd);
        Ok((hwnd, blur))
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if crate::window::cursor::handle(hwnd, msg, wp, lp) {
        return LRESULT(1);
    }
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if let Some(r) = super::route(hwnd, msg, wp, lp) {
        return r;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn size_of_rect(r: RectI) -> Vector2 {
    Vector2 { x: r.width() as f32, y: r.height() as f32 }
}

/// Where `inner` starts inside `outer` (physical px).
fn offset_in(inner: RectI, outer: RectI) -> Vector2 {
    Vector2 { x: (inner.left - outer.left) as f32, y: (inner.top - outer.top) as f32 }
}

fn contains(outer: RectI, inner: RectI) -> bool {
    inner.left >= outer.left && inner.top >= outer.top && inner.right <= outer.right && inner.bottom <= outer.bottom
}

const ZERO: Vector2 = Vector2 { x: 0.0, y: 0.0 };

/// How much taller than its set size the dock always is (DIP): as tall as
/// it grows under the pointer, whose room and corners look better, so it
/// no longer shrinks back once the pointer leaves.
fn rest_swell() -> f32 {
    Lens::full(0.0).swell()
}

/// How much more the dock grows under the pointer (DIP), fully in.
const BUMP: f32 = 4.0;

/// The dock's bump for `lens`, in step with its effect.
fn bump(lens: &Lens) -> f32 {
    BUMP * lens.swell() / Lens::full(0.0).swell()
}

/// A cached HWND rectangle is an acknowledgement from Windows, not a request.
fn record_applied<T, E>(cached: &mut T, next: T, operation: std::result::Result<(), E>) -> std::result::Result<(), E> {
    operation?;
    *cached = next;
    Ok(())
}

/// Whether the dock, gone down to `dock`, stays in its `window`: moving a
/// window and the glass's new place inside it reach the screen a frame
/// apart, and the dock jumped.
fn settles_in(window: RectI, dock: RectI, place: Place) -> bool {
    place == Place::Out && contains(window, dock)
}

/// `dock` in the window's own coordinates, for the window's region: the
/// pointer beside the dock goes to what is under it.
fn region_in(dock: RectI, window: RectI) -> RectI {
    RectI { left: dock.left - window.left, top: dock.top - window.top, right: dock.right - window.left, bottom: dock.bottom - window.top }
}

/// SetWindowRgn takes ownership only on success. On allocation/transfer
/// failure keep the old clip so the same request can retry on the next layout.
fn apply_region<H: Copy>(
    current: &mut Option<RectI>,
    target: Option<RectI>,
    make: impl FnOnce(RectI) -> Option<H>,
    set: impl FnOnce(Option<H>) -> bool,
    release: impl FnOnce(H),
) -> bool {
    if *current == target {
        return true;
    }
    let handle = match target {
        Some(r) => match make(r) {
            Some(h) => Some(h),
            None => return false, // Never mistake a failed allocation for a request to clear.
        },
        None => None,
    };
    if !set(handle) {
        if let Some(h) = handle {
            release(h);
        }
        return false;
    }
    *current = target;
    true
}

impl Bar {
    /// A dock on `side` of `mon`. It shows on its first draw.
    pub fn new(dev: &RenderDevice, mon: &MonitorInfo, cfg: &TaskbarCfg, side: Side) -> Result<Bar> {
        let zoom = cfg.dock_zoom();
        // The gap stays as set, however small the dock is drawn.
        let (thick, gap) = (cfg.height_dip(), cfg.gap_dip() / zoom);
        let notch = cfg.shape == BarShape::Notch;
        let hang = notch.then(|| edge_of(side));
        let area = geometry::reserve_rect(mon.rect, mon.scale * zoom, thick + rest_swell(), gap, side);
        let align_top = side.is_vertical() && cfg.vertical_align == crate::config::VerticalAlign::Top;
        let first = geometry::dock_rect(area, mon.scale * zoom, thick, gap, thick, side, align_top);
        let (hwnd, host_blur) = create_window(first)?;
        let visual = match IslandVisual::new(dev, hwnd) {
            Ok(v) => v,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
        let mut visual = visual;
        visual.set_pace(cfg.speed.pace());
        // From here, Drop destroys the window.
        let mut bar = Bar {
            hwnd,
            monitor: mon.clone(),
            visual,
            parts: DockParts::default(),
            hits: Vec::new(),
            lens: Lens::default(),
            lens_tick: None,
            scene: None,
            keyboard: None,
            area,
            previewing: false,
            appbar: super::appbar::Reservation::default(),
            rect: first,
            laid: first,
            dock: None,
            rest: None,
            shrinking: false,
            clipped: None,
            hiding: Hiding::default(),
            tucking: false,
            tuck_deadline: 0,
            opening: false,
            reveal: Reveal::Idle,
            resizing: false,
            presented: false,
            theme_ready: false,
            paint_health: PaintHealth::default(),
            host_blur,
            edge_touched: false,
            side,
            thick,
            gap,
            hang,
            zoom,
            full: cfg.shape == BarShape::Full,
            align_top,
            motions: Vec::new(),
            motion_pace: cfg.speed.pace(),
            wave: None,
            last_motion_frame: false,
            pop: None,
            ghosts: Vec::new(),
            style: Style::of(cfg),
        };
        bar.place(dev)?;
        drop::accept(hwnd);
        Ok(bar)
    }

    /// Pixels per DIP of the dock's contents: its screen's scale, made
    /// larger or smaller with the dock's thickness.
    pub fn scale(&self) -> f32 {
        self.monitor.scale * self.zoom
    }

    pub fn set_theme(&mut self, theme: &Theme) -> Result<()> {
        let mut fallback = theme.clone();
        if theme.backdrop == Backdrop::Glass {
            fallback.backdrop = Backdrop::Solid;
            fallback.tint = crate::render::glass_tint(theme.tint, false);
        }
        let applied = if theme.backdrop == Backdrop::Glass && !self.host_blur {
            self.visual.set_theme(&fallback)
        } else {
            self.visual.set_theme(theme).or_else(|_| self.visual.set_theme(&fallback))
        };
        self.theme_ready = applied.is_ok();
        if applied.is_err() {
            self.unpresent();
        }
        applied
    }

    /// Takes the dock's strip on its monitor's edge (again after a monitor
    /// change) and puts a drawn dock back in the middle of it.
    pub fn place(&mut self, dev: &RenderDevice) -> Result<()> {
        self.wave = None;
        let s = self.scale();
        self.area = geometry::reserve_rect(self.monitor.rect, s, self.thick + rest_swell(), self.gap, self.side);
        // One surface big enough for any size the dock can take.
        let more = (Lens::full(0.0).swell() * s).ceil();
        let (mw, mh) = if self.side.is_vertical() { (more, 0.0) } else { (0.0, more) };
        if self.dock.is_some() {
            self.unpresent();
        }
        self.visual.resize_content(dev, self.area.width() as f32 + mw, self.area.height() as f32 + mh)?;
        if self.dock.is_some() {
            self.lens = Lens::default(); self.lens_tick=None;
            let dock = self.dock_for(self.parts.len, rest_swell());
            self.rest = Some(dock);
            self.jump_to(dock)?;
        }
        Ok(())
    }

    /// A committed metric/shape setting, on the same native bar. Discard
    /// the old interaction geometry and any visual in flight before the
    /// next layout publishes its hits. A covered bar stays covered.
    pub fn reconfigure(&mut self, dev: &RenderDevice, cfg: &TaskbarCfg) -> Result<()> {
        self.previewing = false;
        self.zoom = cfg.dock_zoom();
        self.thick = cfg.height_dip();
        self.gap = cfg.gap_dip() / self.zoom;
        self.hang = (cfg.shape == BarShape::Notch).then(|| edge_of(self.side));
        self.full = cfg.shape == BarShape::Full;
        self.align_top = self.side.is_vertical() && cfg.vertical_align == crate::config::VerticalAlign::Top;
        self.lens = Lens::default(); self.lens_tick=None;
        self.motions.clear();
        self.ghosts.clear();
        self.edge_touched = false;
        self.hits.clear();
        self.reveal = Reveal::Idle;
        self.tucking = false;
        self.opening = true; // fresh layout jumps; do not spring from old pixels
        self.visual.dock_presence(self.hiding.place() == Place::Out, false)?;
        self.place(dev)
    }

    pub(super) fn reservation_area(&self, cfg: &TaskbarCfg) -> RectI {
        let zoom = cfg.dock_zoom();
        geometry::reserve_rect(self.monitor.rect, self.monitor.scale * zoom,
            cfg.height_dip() + rest_swell(), cfg.gap_dip() / zoom, self.side)
    }

    pub(super) fn effective_strip(&self, cfg: &TaskbarCfg) -> RectI {
        self.appbar
            .held()
            .filter(|r| contains(self.monitor.rect, *r))
            .map(|r| super::appbar::protected_area(r, self.monitor.rect, self.side))
            .unwrap_or_else(|| self.reservation_area(cfg))
    }

    /// Fast scrub path: reserve one maximum-size texture for the gesture,
    /// retain the visible HWND and redraw/replace its hit map in the same turn.
    /// Shell reservations continue to use the committed config.
    pub(super) fn preview_geometry(&mut self, dev: &RenderDevice, cfg: &TaskbarCfg, previewing: bool) -> Result<()> {
        self.previewing = previewing;
        self.zoom = cfg.dock_zoom();
        self.thick = cfg.height_dip();
        self.gap = cfg.gap_dip() / self.zoom;
        self.hang = (cfg.shape == BarShape::Notch).then(|| edge_of(self.side));
        self.full = cfg.shape == BarShape::Full;
        self.align_top = self.side.is_vertical() && cfg.vertical_align == crate::config::VerticalAlign::Top;
        self.lens = Lens::default(); self.lens_tick=None;
        self.motions.clear();
        self.ghosts.clear();
        self.wave = None;
        self.edge_touched = false;
        self.hits.clear();
        self.reveal = Reveal::Idle;
        self.tucking = false;
        self.opening = true;
        self.area = self.reservation_area(cfg);
        let mut largest = cfg.clone();
        largest.height = crate::config::DOCK_MAX;
        largest.gap = 24.0;
        let capacity = self.reservation_area(&largest);
        let more = (Lens::full(0.0).swell() * self.monitor.scale * largest.dock_zoom()).ceil();
        let (mw, mh) = if self.side.is_vertical() { (more, 0.0) } else { (0.0, more) };
        self.visual.ensure_content_capacity(dev, capacity.width() as f32 + mw, capacity.height() as f32 + mh)?;
        self.visual.dock_presence(self.hiding.place() == Place::Out, false)?;
        if self.dock.is_some() && self.hiding.place() != Place::Out {
            let dock = self.dock_for(self.parts.len, rest_swell());
            self.rest = Some(dock);
            self.jump_to(dock)?;
        }
        Ok(())
    }

    fn draw_area(&self) -> RectI {
        let screen = self.monitor.rect;
        if self.previewing {
            // Keep the shell-adjusted outside edge (other appbars), while
            // allowing the provisional thickness to move its inner edge.
            return self.appbar.held().and_then(|held| super::appbar::fit_offer(self.area, held, screen, self.side)).unwrap_or(self.area);
        }
        // Display hotplug can invalidate the former shell reservation
        // before there has been time to re-query it on the new output.
        self.appbar.held().filter(|r| contains(screen, *r)).unwrap_or(self.area)
    }

    /// Where a dock with contents `len` long goes, swollen by `swell` (DIP).
    fn dock_for(&self, len: f32, swell: f32) -> RectI {
        geometry::dock_rect(self.draw_area(), self.scale(), self.thick + swell, self.gap, self.dock_len(len), self.side, self.align_top)
    }

    fn radius_px(&self) -> f32 {
        if self.full { 0.0 } else { DOCK_RADIUS * self.scale() }
    }

    /// The notch's shoulder width at each end (DIP); 0 for an island.
    fn shoulder(&self) -> f32 {
        if self.hang.is_some() { whole_px_dip(SHOULDER, self.scale()) } else { 0.0 }
    }

    fn shoulder_px(&self) -> f32 {
        (self.shoulder() * self.scale()).round()
    }

    /// The dock's length (DIP) for contents `len` long: plus the shoulders.
    fn dock_len(&self, len: f32) -> f32 {
        len + 2.0 * self.shoulder()
    }

    /// Where the body (the buttons' strip) starts inside the dock (DIP).
    fn body_start(&self) -> (f32, f32) {
        if self.side.is_vertical() { (0.0, self.shoulder()) } else { (self.shoulder(), 0.0) }
    }

    /// Moves the window to the dock's place `r`: a strip along the screen's
    /// edge while the dock is tucked away, and unseen while it is gone.
    fn set_window(&mut self, r: RectI) -> Result<()> {
        let place = self.hiding.place();
        let r = if place == Place::Tucked { hide::strip_rect(r, self.monitor.rect, STRIP_PX, self.side) } else { r };
        overlay::set_click_through(self.hwnd, false);
        let show = if place == Place::Tucked || (place == Place::Out && self.presented) { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
        let upper = self.wave_overlay();
        record_applied(&mut self.rect, r, unsafe { SetWindowPos(self.hwnd, Some(upper.unwrap_or(HWND_TOPMOST)), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE | show) })?;
        if let Some(pop) = &self.pop {
            pop.raise(upper);
        }
        self.clip(None)
    }

    fn hide_pop(&mut self) {
        if let Some(pop) = &mut self.pop {
            pop.hide();
        }
    }

    pub(super) fn paint_state(&self) -> PaintState {
        if self.hiding.place() != Place::Out {
            PaintState::IntentionallyHidden
        } else if self.theme_ready && self.presented && unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.hwnd) }.as_bool() {
            PaintState::Visible
        } else {
            PaintState::Missing
        }
    }

    pub(super) fn ready_for_takeover(&self) -> bool {
        // All bars painted once before entering the host; a normally tucked
        // or fullscreen-hidden one need not show during takeover.
        self.theme_ready && self.dock.is_some() && self.paint_state() != PaintState::Missing
    }

    pub(super) fn retry_theme(&mut self, theme: &Theme) {
        if !self.theme_ready
            && let Err(e) = self.set_theme(theme)
        {
            log::debug(&format!("taskbar theme recovery failed: {e}"));
        }
    }

    pub(super) fn persistent_paint_failure(&mut self) -> bool {
        let state = self.paint_state();
        self.paint_health.failed(state)
    }

    fn unpresent(&mut self) {
        self.hide_pop();
        self.presented = false;
        let _ = self.visual.set_visible(false);
        if self.hiding.place() == Place::Out {
            let _ = unsafe { SetWindowPos(self.hwnd, None, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_HIDEWINDOW) };
        }
    }

    fn present(&mut self) -> Result<()> {
        if !self.presented && self.hiding.place() == Place::Out {
            self.visual.set_visible(true)?;
            let r = self.rect;
            unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW)? };
            self.presented = true;
        }
        Ok(())
    }

    /// Clips visible pixels and input to the dock. Remember only the region
    /// Windows actually accepted, in window-relative coordinates.
    fn clip(&mut self, dock: Option<RectI>) -> Result<()> {
        let target = dock.map(|d| region_in(d, self.rect));
        let hwnd = self.hwnd;
        let ok = apply_region(
            &mut self.clipped,
            target,
            |r| {
                let h = unsafe { CreateRectRgn(r.left, r.top, r.right, r.bottom) };
                (!h.is_invalid()).then_some(h)
            },
            |h| unsafe { SetWindowRgn(hwnd, h, true) != 0 },
            |h| unsafe { let _ = DeleteObject(h.into()); },
        );
        if ok { Ok(()) } else { Err(windows::Win32::Foundation::E_FAIL.into()) }
    }

    /// Puts the glass on `dock` at once, the window staying where it is when
    /// it has room (see `settles_in`).
    fn settle(&mut self, dock: RectI) -> Result<()> {
        if !settles_in(self.rect, dock, self.hiding.place()) {
            return self.jump_to(dock);
        }
        self.dock = None;
        self.shrinking = false;
        self.resizing = false;
        let (r, sh) = (self.radius_px(), self.shoulder_px());
        self.visual.set_shape(size_of_rect(dock), offset_in(dock, self.rect), r, self.hang, sh, false)?;
        self.clip(Some(dock))?;
        self.dock = Some(dock);
        Ok(())
    }

    /// A tucked dock's strip goes above other topmost windows again: one of
    /// them over it would take the pointer that calls the dock. A dock that
    /// is out is not raised here: it would go over the card deck just shown
    /// for the app being opened; `raise_if_covered` looks after it.
    pub fn raise_strip(&self) {
        if self.hiding.place() == Place::Tucked {
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    /// Back on top when an app's always-on-top window has come over it.
    pub fn raise_if_covered(&self) {
        if self.hiding.place() != Place::Gone && crate::window::foreground::covered(self.hwnd, self.rect) {
            let upper = self.wave_overlay();
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(upper.unwrap_or(HWND_TOPMOST)), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            if let Some(pop) = &self.pop {
                pop.raise(upper);
            }
        }
    }

    /// Where the dock is when out and the pointer elsewhere (physical px);
    /// `None` until drawn.
    pub fn dock(&self) -> Option<RectI> {
        self.rest
    }

    /// The actual visible dock rectangle (physical px).
    pub fn current_dock(&self) -> RectI {
        self.dock.unwrap_or(self.rect)
    }

    /// Where the pointer calls a tucked dock.
    pub fn strip(&self) -> RectI {
        hide::strip_rect(self.dock.unwrap_or(self.rect), self.monitor.rect, STRIP_PX, self.side)
    }

    /// Slightly wider strip checked after dwell so a tiny bounce off the
    /// screen edge doesn't drop the trigger.
    pub fn wake_strip(&self) -> RectI {
        hide::strip_rect(self.dock.unwrap_or(self.rect), self.monitor.rect, STRIP_PX * 3, self.side)
    }

    /// Dock plus any gap to the screen edge (for an island dock).
    pub fn hover_zone(&self) -> RectI {
        hide::hover_zone(self.current_dock(), self.monitor.rect, self.side)
    }

    pub fn tuck_wait_ms(&self, now: u64) -> Option<u64> {
        self.tucking.then(|| self.tuck_deadline.saturating_sub(now))
    }

    pub fn is_tucking(&self) -> bool {
        self.tucking
    }

    /// Keep timer-driven magnification at rest while the whole panel is appearing.
    /// Hover is resampled at handoff, even if the pointer never moved again.
    pub(super) fn can_zoom(&self) -> bool {
        self.presented && self.reveal == Reveal::Idle && !self.tucking && self.hiding.place() == Place::Out
    }

    /// Prepares to slide back out; the next `draw` jumps straight to the
    /// up-to-date dock size before `slide_in` reveals it.
    pub fn open_up(&mut self) {
        self.wave = None;
        if self.tucking && self.presented {
            overlay::set_click_through(self.hwnd, false);
        } else {
            self.unpresent();
        }
        self.tucking = false;
        self.lens = Lens::default(); self.lens_tick=None;
        self.opening = true;
        self.reveal = Reveal::Preparing;
    }

    pub fn slide_in(&mut self, motion: bool, deadline: u64) -> Result<()> {
        self.visual.dock_presence(true, motion)?;
        self.reveal = if motion { Reveal::Sliding { token: self.visual.animation_token(), deadline } } else { Reveal::Idle };
        Ok(())
    }

    /// A stale completion must not release a newer reveal. Resizing changes
    /// the general animation token, so keep this token independently.
    pub fn finish_reveal(&mut self, token: usize) -> bool {
        self.reveal.finish(token)
    }

    pub fn reveal_wait_ms(&self, now: u64) -> Option<u64> {
        self.reveal.wait_ms(now)
    }

    pub fn finish_reveal_without_notification(&mut self) -> Result<()> {
        self.visual.dock_presence(true, false)?;
        self.reveal = Reveal::Idle;
        Ok(())
    }

    pub fn restore_hidden(&mut self, hiding: Hiding) -> Result<()> {
        self.wave = None;
        self.unpresent();
        self.hiding = hiding;
        self.opening = false;
        self.reveal = Reveal::Idle;
        self.visual.dock_presence(false, false)?;
        self.set_window(self.current_dock())
    }

    /// Fullscreen is a native visibility boundary, not a compositor animation.
    /// Hide first, even when composition is unavailable, and leave no wake strip.
    pub(super) fn enforce_fullscreen_hidden(&mut self) -> Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, SW_HIDE, SWP_NOZORDER, ShowWindow};
        if self.hiding.place() != Place::Gone { return Ok(()); }
        self.wave = None;
        self.opening = false;
        self.reveal = Reveal::Idle;
        self.tucking = false;
        self.shrinking = false;
        self.resizing = false;
        self.presented = false;
        self.hide_pop();
        let native = unsafe { SetWindowPos(self.hwnd, None, 0, 0, 0, 0,
            SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_HIDEWINDOW) };
        if native.is_err() { let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) }; }
        let _ = self.visual.set_visible(false);
        let _ = self.visual.dock_presence(false, false);
        if unsafe { IsWindowVisible(self.hwnd) }.as_bool() { return native.and(Err(windows::core::Error::from_thread())); }
        Ok(())
    }

    /// Off to where `hiding` says, coming from `was`.
    pub fn put_away(&mut self, was: Place, motion: bool, deadline: u64, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<()> {
        self.wave = None;
        self.opening = false;
        self.reveal = Reveal::Idle;
        self.lens = Lens::default(); self.lens_tick=None;
        if self.hiding.place() == Place::Gone { return self.enforce_fullscreen_hidden(); }
        // Paint the icon pixels back into the clipped main surface before
        // removing the lifted layer and starting the grouped tuck slide.
        self.repaint(dev, text, theme);
        self.hide_pop();
        let slides = motion && self.presented && was == Place::Out && self.hiding.place() == Place::Tucked;
        self.tucking = slides;
        self.tuck_deadline = deadline;
        if slides {
            overlay::set_click_through(self.hwnd, true);
        }
        self.visual.dock_presence(false, slides)?;
        if !slides {
            self.unpresent();
        }
        match self.dock {
            Some(d) if !slides => self.set_window(d),
            _ => Ok(()),
        }
    }

    /// Puts the window and the glass on `dock` at once.
    fn jump_to(&mut self, dock: RectI) -> Result<()> {
        self.dock = None;
        self.shrinking = false;
        self.tucking = false;
        self.resizing = false;
        self.hide_pop();
        let (r, sh) = (self.radius_px(), self.shoulder_px());
        self.visual.set_shape(size_of_rect(dock), ZERO, r, self.hang, sh, false)?;
        self.set_window(dock)?;
        self.dock = Some(dock);
        Ok(())
    }

    /// Springs the dock to `dock` (see the module notes).
    fn spring_to(&mut self, dock: RectI) -> Result<()> {
        let Some(old) = self.dock else { return self.jump_to(dock) };
        if old == dock {
            return Ok(());
        }
        // A partial move/resize must never satisfy the next equal-target early return.
        // None forces jump_to to resynchronize the whole shape and HWND.
        self.dock = None;
        let (r, hang, sh) = (self.radius_px(), self.hang, self.shoulder_px());
        self.resizing = true;
        self.hide_pop();
        if contains(self.rect, dock) {
            self.shrinking = true;
            // Growing back inside a window kept larger: all of it again.
            self.clip(None)?;
            self.visual.set_shape(size_of_rect(dock), offset_in(dock, self.rect), r, hang, sh, true)?;
            self.dock = Some(dock);
            return Ok(());
        }
        // Growing: the glass starts where it was, inside the new window.
        self.shrinking = false;
        self.visual.set_shape(size_of_rect(old), offset_in(old, dock), r, hang, sh, false)?;
        self.set_window(dock)?;
        self.visual.set_shape(size_of_rect(dock), ZERO, r, hang, sh, true)?;
        self.dock = Some(dock);
        Ok(())
    }

    /// Finishes a tuck animation that didn't receive `WM_APP_ANIM_DONE` in time.
    pub fn finish_tuck(&mut self) -> Result<()> {
        if self.tucking {
            // Hide the group, never crop a still-visible card row to the wake strip.
            self.visual.dock_presence(false, false)?;
            self.unpresent();
            self.tucking = false;
            self.shrinking = false;
            match self.rest.or(self.dock) {
                Some(d) => self.jump_to(d)?,
                None => self.set_window(self.rect)?,
            }
        }
        Ok(())
    }

    /// After a shrink's animation: the window follows the dock. Returns
    /// whether it moved (and so needs a redraw).
    pub fn finish_shrink(&mut self) -> Result<bool> {
        if self.tucking {
            self.finish_tuck()?;
            return Ok(false);
        }
        let resized = std::mem::take(&mut self.resizing);
        if !std::mem::take(&mut self.shrinking) {
            return Ok(resized);
        }
        let Some(dock) = self.dock else { return Ok(false) };
        self.settle(dock)?;
        Ok(true)
    }

    pub fn draw(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme, scene: BarScene) -> bool {
        let hover = scene.hover;
        self.scene = Some(scene);
        if !self.lay_out() {
            self.unpresent();
            return false;
        }
        let painted = self.repaint(dev, text, theme);
        if painted {
            self.show_hover(hover, theme);
        }
        painted
    }

    /// The next frame of the effect under the pointer.
    pub fn draw_lens(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) {
        if self.lay_out() {
            self.repaint(dev, text, theme);
        } else {
            self.unpresent();
        }
    }

    /// One sizing policy for paint, input, and scheduling artwork for visible slots only.
    pub(super) fn layout_scene(&self, scene: &BarScene, task_count: usize) -> (DockParts, f32) {
        let s = self.scale();
        let vertical = self.side.is_vertical();
        let area = self.draw_area();
        let span = if vertical { area.height() } else { area.width() } as f32 / s - 2.0 * self.shoulder();
        let contents = Contents {
            notes: scene.notes.is_some(),
            todo: scene.todo.is_some(),
            tasks: task_count,
            tray: scene.tray.len(),
            chevron: scene.chevron.is_some(),
            mic: scene.mic.is_some(),
            wifi: scene.wifi.is_some(),
            sound: scene.volume.is_some(),
            battery: scene.battery.is_some(),
            clock: scene.clock.is_some(),
            desktop: scene.desktop,
        };
        let swell = rest_swell() + bump(&self.lens);
        let parts = layout_dock(self.thick + swell, span, vertical, contents, BUTTON_W);
        (if self.full { parts.stretched(span, vertical, self.align_top) } else { parts }, swell)
    }

    /// Puts the dock and its parts where the scene and the lens want them.
    fn lay_out(&mut self) -> bool {
        let Some(scene) = &self.scene else { return false };
        let s = self.scale();
        let vertical = self.side.is_vertical();
        let (parts, swell) = self.layout_scene(scene, scene.tasks.len());
        let dock = self.dock_for(parts.len, swell);
        let rest = self.dock_for(parts.len, rest_swell());
        self.rest = Some(rest);
        let swollen = !self.lens.at_rest() || self.dock.is_some_and(|d| across(d, vertical) != across(rest, vertical));
        let res = if std::mem::take(&mut self.opening) {
            self.jump_to(dock)
        } else if self.reveal != Reveal::Idle && self.dock != Some(dock) {
            // A task/tray update must not animate a second, smaller clip over the
            // freshly laid-out icon row during a grouped appearance.
            self.jump_to(dock)
        } else if swollen {
            self.swell_to(dock, parts.len)
        } else {
            self.spring_to(dock)
        };
        if let Err(e) = res {
            log::debug(&format!("taskbar resize failed: {e}"));
            // The pending hit rectangles do not correspond to a presented frame.
            self.hits.clear();
            return false;
        }
        // Into window coordinates: the window can be larger than the dock.
        let at = offset_in(dock, self.rect);
        self.laid = self.rect;
        let (dx, dy) = self.body_start();
        self.parts = parts.moved(at.x / s + dx, at.y / s + dy);
        self.hits = hits_of(&self.parts);
        true
    }

    /// Puts the dock on `dock` at once, in a window with room for all it
    /// may still swell; back to its own size once it has gone down.
    fn swell_to(&mut self, dock: RectI, len: f32) -> Result<()> {
        if self.lens.at_rest() {
            return self.settle(dock);
        }
        let window = self.dock_for(len, rest_swell() + BUMP);
        self.dock = None;
        self.shrinking = false;
        self.resizing = false;
        if !contains(self.rect, window) {
            self.hide_pop();
            self.set_window(window)?;
        } else if self.rect != window {
            self.clip(Some(window))?;
        } else {
            self.clip(None)?;
        }
        let (r, sh) = (self.radius_px(), self.shoulder_px());
        self.visual.set_shape(size_of_rect(dock), offset_in(dock, self.rect), r, self.hang, sh, false)?;
        self.dock = Some(dock);
        Ok(())
    }

    /// Paints the last scene again, where everything already is.
    pub fn repaint(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> bool {
        if !self.theme_ready || self.scene.is_none() || self.dock.is_none() {
            self.unpresent();
            return false;
        }
        let lifted = self.lift(dev);
        let (Some(scene), Some(dock)) = (&self.scene, self.dock) else { return false };
        let s = self.scale();
        let at = offset_in(dock, self.rect);
        let (dx, dy) = self.body_start();
        let body = RectF { x: at.x / s + dx, y: at.y / s + dy, w: dock.width() as f32 / s - 2.0 * dx, h: dock.height() as f32 / s - 2.0 * dy };
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        let mut poses: Vec<_> = self
            .motions
            .iter()
            .filter_map(|(who, kind, at)| {
                let cell = who.resolve(&self.parts, &scene.tasks)?;
                Some((cell, at.pose(*kind,now)?))
            })
            .collect();
        if lifted.is_some() && let Some(wave) = &self.wave && let Some(t) = wave.time(now)
            && let Some(index) = self.wave_slot(wave) {
            wave_poses(&self.parts, index, t, &mut poses);
        }
        let mut look = Look { theme, side: self.side, lens: self.lens, hair: 1.0 / s, poses, lifted: lifted.is_some(), style: self.style };
        if !look.lifted {
            look.contain_icons();
        }
        let keyboard_outline = self.keyboard.as_ref().filter(|_| super::access::focused(self.hwnd)).and_then(|nav| {
            let hit = match &nav.selected {
                super::access::Target::Control(control) => *control,
                super::access::Target::App(key, pin) => BarHit::Task(scene.tasks.iter().position(|t| &t.key == key && &t.pin_entry == pin)?),
            };
            self.hits.iter().find_map(|(r, part)| (*part == hit).then_some(*r))
        });
        let base = |look: &Look| {
            draw_on(self.visual.content_surface(), &dev.dwrite, text, theme, s, |p| {
                paint(p, &self.parts, body, scene, look);
                if let Some(r) = keyboard_outline {
                    super::access::outline(p, r);
                }
            })
        };
        let drawn = base(&look).and_then(|()| {
            if let (Some(pop), Some(at)) = (&self.pop, lifted) {
                let origin = pop.rect();
                let res = draw_on(pop.surface(), &dev.dwrite, text, theme, s, |p| {
                    p.moved(at.x / s, at.y / s, |p| paint_lifted(p, &self.parts, scene, &look));
                    for g in &self.ghosts {
                        let Some(pose) = g.timing.pose(Kind::Leave,now) else { continue };
                        let cell =
                            RectF { x: (g.at.left - origin.left) as f32 / s, y: (g.at.top - origin.top) as f32 / s, w: g.at.width() as f32 / s, h: g.at.height() as f32 / s };
                        paint::leaving(p, cell, g.icon.as_ref(), &pose, &look);
                    }
                });
                if let Err(e) = res {
                    log::debug(&format!("taskbar icons draw failed: {e}"));
                    look.contain_icons();
                    return base(&look);
                }
            }
            Ok(())
        });
        if let Err(e) = drawn {
            log::debug(&format!("taskbar draw failed: {e}"));
            self.unpresent();
            return false;
        }
        if look.lifted {
            let upper = self.wave_overlay();
            if let Some(pop) = &mut self.pop
                && let Err(e) = pop.publish(upper)
            {
                log::debug(&format!("taskbar icons show failed: {e}"));
                self.hide_pop();
                return self.repaint_clipped(dev, text, theme);
            }
        } else {
            self.hide_pop();
        }
        if let Err(e) = self.present() {
            log::debug(&format!("taskbar frame show failed: {e}"));
            self.unpresent();
            return false;
        }
        // The source of truth is the frame actually published, not whether a
        // pending replacement has already evicted the previous animation.
        self.last_motion_frame = look.lifted && (!self.motions.is_empty() || !self.ghosts.is_empty() || self.wave_active());
        true
    }

    fn repaint_clipped(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> bool {
        // This redraw must not recursively retry a broken detached window.
        let old = self.reveal;
        self.reveal = Reveal::Preparing;
        let drawn = self.repaint(dev, text, theme);
        self.reveal = old;
        drawn
    }

    /// While the icons grow under the pointer or move, prepares the window they
    /// are drawn in above the dock, with room for as far as they go; where
    /// the dock's window is in it (px). `None`: they are drawn in the dock.
    fn lift(&mut self, dev: &RenderDevice) -> Option<Vector2> {
        let busy = !self.lens.at_rest() || !self.motions.is_empty() || !self.ghosts.is_empty() || self.wave_active();
        if !lift_ready(self.presented, self.reveal, self.resizing || self.tucking, self.hiding.place(), busy) {
            return None;
        }
        if self.pop.is_none() {
            match pop::Pop::new(dev) {
                Ok(p) => self.pop = Some(p),
                Err(e) => {
                    log::debug(&format!("taskbar icons window failed: {e}"));
                    return None;
                }
            }
        }
        let room = ((ICON * self.lens.growth + BADGE_H + MOTION_ROOM) * self.scale()).ceil() as i32;
        let rect = pop::pop_rect(self.rect, self.side, room, room, self.monitor.rect);
        let pop = self.pop.as_mut()?;
        if let Err(e) = pop.prepare(dev, rect) {
            log::debug(&format!("taskbar icons window failed: {e}"));
            pop.hide();
            return None;
        }
        Some(offset_in(self.rect, pop.rect()))
    }

    pub(super) fn set_motion_pace(&mut self,pace:f32) {self.motion_pace=pace;self.visual.set_pace(pace);}

    /// Starts `kind` on Start (`None`) or app `key`.
    pub fn start_motion(&mut self, who: Option<String>, kind: Kind, now: u64) {
        self.start_cell_motion(who.map_or(MotionCell::Start, MotionCell::Group), kind, now);
    }

    pub(super) fn start_cell_motion(&mut self, who: MotionCell, kind: Kind, now: u64) {
        self.motions.retain(|(w, k, _)| !(w == &who && *k == kind));
        self.motions.push((who, kind, motion::Timing::new(now,self.motion_pace)));
    }

    pub(super) fn cancel_pending_gulp(&mut self, key: &str, now: u64) {
        self.motions.retain(|(who, kind, at)| {
            let name = match who { MotionCell::Group(k) | MotionCell::Exact { key: k, .. } => Some(k.as_str()), _ => None };
            !motion::is_obsolete_gulp(name, *kind, at.at, key, now)
        });
    }

    /// Drops the motions that are over; whether any still runs.
    pub fn moving(&mut self, now: u64) -> bool {
        self.motions.retain(|(_, kind, at)| at.active(*kind,now));
        self.ghosts.retain(|g| g.timing.active(Kind::Leave,now));
        !self.motions.is_empty() || !self.ghosts.is_empty()
    }

    pub fn stop_motions(&mut self) {
        self.motions.clear();
        self.ghosts.clear();
        self.wave = None;
    }

    /// App `key`'s card leaves its button, which is about to go; whether it
    /// has one here.
    pub fn leave(&mut self, key: &str, now: u64) -> bool {
        let Some(scene) = &self.scene else { return false };
        let Some(g) = scene.tasks.iter().position(|t| t.key == key) else { return false };
        let Some(cell) = self.parts.tasks.get(g) else { return false };
        let at = cell_on_screen(self.laid, *cell, self.scale());
        self.ghosts.push(Ghost { at, icon: scene.tasks[g].icon.clone(), timing: motion::Timing::new(now,self.motion_pace) });
        true
    }

    /// What it shows of each app, to tell what changes next.
    pub fn seen(&self) -> Vec<Seen> {
        self.scene.as_ref().map_or_else(Vec::new, |s| seen(&s.tasks))
    }

    pub(super) fn identity_of(&self, g: usize) -> Option<(&str, Option<&str>)> {
        let cell = self.scene.as_ref()?.tasks.get(g)?;
        Some((cell.key.as_str(), cell.pin_entry.as_deref()))
    }

    /// Validate the original physical landing point against the real visible
    /// cell. Never substitute the More button or the first matching twin pin.
    pub(super) fn slot_for(&self, key: &str, anchor: RectI) -> Option<usize> {
        let (x,y)=(anchor.left + anchor.width()/2, anchor.top + anchor.height()/2);
        (0..self.shown_tasks()).find(|&n| self.identity_of(n).is_some_and(|(k,_)| k == key)
            && self.part_on_screen(BarHit::Task(n)).is_some_and(|rect| rect.contains(x,y)))
    }

    pub(super) fn wave_target_for_task(&self, key: &str, anchor: RectI) -> Option<super::ripple::Target> {
        let n = self.slot_for(key, anchor)?;
        let (key, pin) = self.identity_of(n)?;
        Some(super::ripple::Target::Task { key: key.to_owned(), pin: pin.map(str::to_owned) })
    }

    pub(super) fn wave_target_for_detached(&self, window: isize, anchor: RectI) -> Option<super::ripple::Target> {
        let hwnd=HWND(window as *mut _);
        let app=crate::window::notes::detached_app(hwnd)?;
        let generation=crate::window::notes::open_generation(hwnd)?;
        self.detached_slot_at(app,anchor).then_some(super::ripple::Target::Detached { app, generation })
    }

    fn detached_slot_at(&self, app: crate::window::notes::DetachedApp, anchor: RectI) -> bool {
        self.part_on_screen(detached_hit(app)).is_some_and(|slot|
            slot.contains(anchor.left + anchor.width()/2, anchor.top + anchor.height()/2))
    }

    fn wave_slot(&self, w: &super::ripple::Wave) -> Option<usize> {
        match &w.target {
            super::ripple::Target::Task { key, pin } => {
                let n = self.slot_for(key, w.anchor)?;
                (self.identity_of(n)?.1 == pin.as_deref()).then_some(n + usize::from(self.parts.notes.is_some()) + usize::from(self.parts.todo.is_some()))
            }
            super::ripple::Target::Detached { app, generation } => {
                let hwnd=HWND(w.window as *mut _);
                let matching=crate::window::notes::detached_app(hwnd)==Some(*app);
                super::ripple::detached_index(*app,*generation,
                    crate::window::notes::open_generation(hwnd), matching && self.detached_slot_at(*app,w.anchor), self.parts.notes.is_some())
            }
        }
    }

    pub(super) fn arm_wave(&mut self, wave: super::ripple::Wave) {
        self.wave = Some(wave);
    }

    pub(super) fn last_motion_frame(&self) -> bool { self.last_motion_frame }

    fn wave_overlay(&self) -> Option<HWND> {
        self.wave.as_ref().filter(|w| w.signal.strong_count() > 0 &&
            unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(w.overlay) }.as_bool()).map(|w| w.overlay)
    }

    pub(super) fn wave_active(&self) -> bool {
        self.wave.as_ref().is_some_and(|w| w.landed.is_some())
    }

    pub(super) fn tick_wave(&mut self, now: u64) -> bool {
        let Some(mut w) = self.wave.take() else { return false };
        if !self.can_zoom() || self.resizing || self.wave_slot(&w).is_none() || !crate::window::motion::enabled()
            || !super::winwatch::is_minimized(w.window) || !super::window_motion::same_identity(w.window,w.identity) { return false }
        if w.landed.is_none() {
            if now > w.expires || w.signal.strong_count() == 0 { return false }
            w.landed = w.receipt(now);
        }
        if w.time(now).is_some_and(|t| t >= super::ripple::TAIL) { return false }
        self.wave = Some(w);
        true
    }

    /// The app under a task button.
    pub(super) fn click_motion_cell(&self, hit: BarHit) -> Option<MotionCell> {
        self.part_on_screen(hit)?;
        match hit {
            BarHit::Start => Some(MotionCell::Start),
            BarHit::Notes => Some(MotionCell::Notes),
            BarHit::Todo => Some(MotionCell::Todo),
            BarHit::Task(i) => self.identity_of(i).map(|(key, pin)| MotionCell::Exact {
                key: key.to_owned(), pin: pin.map(str::to_owned),
            }),
            _ => None,
        }
    }

    /// Lights up the part under the pointer at once (or fades the light out).
    pub fn show_hover(&mut self, part: Option<BarHit>, theme: &Theme) {
        let s = self.scale();
        let cell = part.and_then(|hv| self.hits.iter().find(|(_, h)| *h == hv)).map(|(r, hit)| {
            let r = hover_for(&self.parts, *r, *hit, self.side, self.thick, &self.lens);
            RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s }
        });
        let c = Rgba(theme.text.0, theme.text.1, theme.text.2, HOVER_ALPHA);
        if let Err(e) = self.visual.set_highlight(cell, HIGHLIGHT_RADIUS * s, c) {
            log::debug(&format!("taskbar hover failed: {e}"));
        }
    }

    /// Holds down or lets go of the lit part (see `IslandVisual::press`).
    pub fn press(&mut self, down: bool, motion: bool) {
        if let Err(e) = self.visual.press(down, motion) {
            log::debug(&format!("taskbar press failed: {e}"));
        }
    }

    /// Screen bounds of the Quick Settings cluster (Wi-Fi, Volume, Battery).
    pub fn quick_on_screen(&self) -> Option<RectI> {
        let cells: Vec<RectF> = [self.parts.wifi, self.parts.sound, self.parts.battery].into_iter().flatten().collect();
        let joined = union_rects(&cells)?;
        Some(cell_on_screen(self.laid, joined, self.scale()))
    }

    /// What is under a client point (physical px).
    pub fn hit(&self, x_px: i32, y_px: i32) -> Option<BarHit> {
        let s = self.scale();
        hit_at(&self.hits, x_px as f32 / s, y_px as f32 / s)
    }

    /// Where a part is on screen (physical px).
    pub fn part_on_screen(&self, part: BarHit) -> Option<RectI> {
        if self.hiding.place() == Place::Gone { return None; }
        let (r, _) = self.hits.iter().find(|(_, h)| *h == part)?;
        Some(cell_on_screen(self.laid, *r, self.scale()))
    }

    /// How many apps have a button; the rest are under "more".
    pub fn shown_tasks(&self) -> usize {
        self.parts.tasks.len()
    }
}

/// The "^" arrow: pointing into the screen, back toward the dock while
/// its flyout is open.
pub fn chevron_glyph(side: Side, open: bool) -> char {
    const UP: char = '\u{E96D}';
    const DOWN: char = '\u{E96E}';
    const LEFT: char = '\u{E96F}';
    const RIGHT: char = '\u{E970}';
    let (into, back) = match side {
        Side::Bottom => (UP, DOWN),
        Side::Top => (DOWN, UP),
        Side::Left => (RIGHT, LEFT),
        Side::Right => (LEFT, RIGHT),
    };
    if open { back } else { into }
}

/// How thick `r` is, across a dock's length (px).
fn across(r: RectI, vertical: bool) -> i32 {
    if vertical { r.width() } else { r.height() }
}

/// A `size` square in the middle of `cell`.
pub fn centred(cell: RectF, size: f32) -> RectF {
    RectF { x: cell.x + (cell.w - size) / 2.0, y: cell.y + (cell.h - size) / 2.0, w: size, h: size }
}

/// The notch edge for a dock on `side`.
fn edge_of(side: Side) -> Edge {
    match side {
        Side::Bottom => Edge::Bottom,
        Side::Top => Edge::Top,
        Side::Left => Edge::Left,
        Side::Right => Edge::Right,
    }
}

/// A cell (window DIPs) on screen (physical px), from the window's corner.
fn cell_on_screen(window: RectI, cell: RectF, scale: f32) -> RectI {
    let px = |v: f32| (v * scale).round() as i32;
    RectI { left: window.left + px(cell.x), top: window.top + px(cell.y), right: window.left + px(cell.x + cell.w), bottom: window.top + px(cell.y + cell.h) }
}

impl Drop for Bar {
    fn drop(&mut self) {
        super::appbar::remove(self.hwnd, &mut self.appbar);
        drop::refuse(self.hwnd);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Stable visual rail: optional Notes, then visible tasks. Start, More, tray,
/// keyboard focus and hit regions deliberately don't participate.
fn wave_poses(parts: &DockParts, index: usize, t: f32, out: &mut Vec<(RectF, Pose)>) {
    for (n, &cell) in parts.notes.iter().chain(parts.todo.iter()).chain(parts.tasks.iter()).enumerate()
        .skip(index.saturating_sub(2)).take_while(|(n, _)| *n <= index + 2) {
        let ripple = super::ripple::impulse(n.abs_diff(index), t);
        if ripple != 0.0 { out.push((cell, Pose { ripple, ..Pose::REST })); }
    }
}

/// Every clickable part, in DIPs.
fn hits_of(p: &DockParts) -> Vec<(RectF, BarHit)> {
    let mut v = vec![(p.start, BarHit::Start)];
    v.extend(p.notes.map(|r| (r, BarHit::Notes)));
    v.extend(p.todo.map(|r| (r, BarHit::Todo)));
    v.extend(p.tasks.iter().enumerate().map(|(i, r)| (*r, BarHit::Task(i))));
    v.extend(p.more.map(|r| (r, BarHit::More)));
    v.extend(p.chevron.map(|r| (r, BarHit::Chevron)));
    v.extend(p.tray.iter().enumerate().map(|(i, r)| (*r, BarHit::Tray(i))));
    v.extend(p.mic.map(|r| (r, BarHit::Mic)));
    v.extend(p.wifi.map(|r| (r, BarHit::Wifi)));
    v.extend(p.sound.map(|r| (r, BarHit::Volume)));
    v.extend(p.battery.map(|r| (r, BarHit::Battery)));
    v.extend(p.clock.map(|r| (r, BarHit::Clock)));
    v.extend(p.desktop.map(|r| (r, BarHit::Desktop)));
    v
}

fn hit_at(hits: &[(RectF, BarHit)], x: f32, y: f32) -> Option<BarHit> {
    hits.iter().find(|(r, _)| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h).map(|(_, h)| *h)
}

/// The lit rim's line, `inset` inside the glass: round one corner, along the
/// side facing the middle of the screen, and round the other.
fn rim_path(body: RectF, radius: f32, inset: f32, side: Side) -> Vec<Vector2> {
    const ARC_STEPS: usize = 16;
    let len = if side.is_vertical() { body.h } else { body.w };
    let r = radius - inset;
    // One corner: from deep inside up to the lit side.
    let corner = |i: usize| {
        let t = FRAC_PI_2 * i as f32 / ARC_STEPS as f32;
        (radius - r * t.sin(), radius - r * t.cos())
    };
    let start = (0..=ARC_STEPS).map(corner);
    let end = (0..=ARC_STEPS).rev().map(corner).map(|(d, a)| (d, len - a));
    start.chain(end).map(|(d, a)| rim_point(body, d, a, side)).collect()
}

/// The point `depth` below the lit side and `along` it.
fn rim_point(body: RectF, depth: f32, along: f32, side: Side) -> Vector2 {
    match side {
        Side::Left => Vector2 { x: body.x + body.w - depth, y: body.y + along },
        Side::Right => Vector2 { x: body.x + depth, y: body.y + along },
        Side::Top => Vector2 { x: body.x + along, y: body.y + body.h - depth },
        Side::Bottom => Vector2 { x: body.x + along, y: body.y + depth },
    }
}

/// Time over date, centred in its cell.
fn clock(p: &mut Painter, cell: RectF, theme: &Theme, (time, date): &(String, String)) {
    let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Center, ..TextStyle::default() };
    let sub = TextStyle { color: theme.subtext, ..st.clone() };
    let mid = cell.y + cell.h / 2.0;
    p.text(time, RectF { y: mid - LINE_H, h: LINE_H, ..cell }, &st);
    p.text(date, RectF { y: mid, h: LINE_H, ..cell }, &sub);
}

/// Owned artwork for the developer-only, offscreen motion contact sheet.
/// Use the production task painter/pose/marks; only the five glyphs are fixtures.
#[cfg(test)]
pub(super) fn paint_card_arrival_sample(p: &mut Painter, since: f32) {
    let theme = Theme::default();
    let style = Style { casino:true, arcade:true, chips:true, cards:true };
    let inks = [(0xE8B7,Rgba(226,163,51,255)),(0xE715,Rgba(38,155,145,255)),(0xE774,Rgba(73,119,208,255)),
                (0xE8D6,Rgba(217,104,83,255)),(0xE91B,Rgba(145,101,193,255))];
    let mut apps=Vec::new();
    let mut poses=Vec::new();
    for (i,(glyph,c)) in inks.into_iter().enumerate() {
        let cell=RectF{x:183.0+i as f32*48.0,y:301.0,w:42.0,h:48.0};
        let art=crate::ui::painter::shot::app_icon(p,40,char::from_u32(glyph).unwrap(),c);
        apps.push((cell,TaskCell{key:format!("sample-{i}"),pin_entry:None,icon:Some(art),badge:None,running:true,grouped:false,active:false,flashing:false}));
        poses.push((cell,Pose{ripple:super::ripple::impulse(i.abs_diff(2),since),..Pose::REST}));
    }
    let look=Look{theme:&theme,side:Side::Bottom,lens:Lens::default(),hair:1.,poses,lifted:false,style};
    p.round_rect(RectF{x:174.0,y:301.0,w:252.0,h:48.0},11.,Rgba(21,36,37,255));
    for (cell,app) in &apps {paint::task(p,*cell,app,theme.accent,&look);}
}

#[cfg(test)]
impl Bar {
    pub(super) fn owned_pop_above(&self) -> Option<HWND> { self.pop.as_ref()?.owned_above() }
}

#[cfg(test)]
mod tests {
    #[test]
    fn click_pose_tracks_exact_twin_and_builtins_without_aliasing() {
        use super::{DockParts, MotionCell, RectF, TaskCell};
        let cell = |x| RectF { x, y: 0.0, w: 20.0, h: 20.0 };
        let parts = DockParts { start: cell(0.0), notes: Some(cell(20.0)), todo: Some(cell(40.0)),
            tasks: vec![cell(60.0), cell(80.0), cell(100.0)], ..Default::default() };
        let task = |pin: Option<&str>| TaskCell { key: "twins".into(), pin_entry: pin.map(str::to_owned),
            icon: None, badge: None, running: true, grouped: false, active: false, flashing: false };
        let tasks = [task(Some("A.lnk")), task(Some("B.lnk")), task(None)];
        let b = MotionCell::Exact { key: "twins".into(), pin: Some("B.lnk".into()) };
        assert_eq!(b.resolve(&parts, &tasks), Some(cell(80.0)));
        assert_eq!(b.resolve(&parts, &tasks[..1]), None);
        assert_eq!(MotionCell::Exact { key: "twins".into(), pin: None }.resolve(&parts, &tasks), Some(cell(100.0)));
        assert_eq!(MotionCell::Notes.resolve(&parts, &tasks), Some(cell(20.0)));
        assert_eq!(MotionCell::Todo.resolve(&parts, &tasks), Some(cell(40.0)));
        assert_eq!(MotionCell::Todo.resolve(&DockParts::default(), &tasks), None);
        assert_eq!(MotionCell::Start.resolve(&parts, &tasks), Some(cell(0.0)));
    }

    #[test]
    fn rejected_hwnd_move_keeps_actual_rect_and_accepts_identical_retry() {
        let mut actual = 24;
        assert_eq!(super::record_applied(&mut actual, 48, Err("move failed")), Err("move failed"));
        assert_eq!(actual, 24);
        assert!(super::record_applied(&mut actual, 48, Ok::<_, &str>(())).is_ok());
        assert_eq!(actual, 48);
    }
    use super::paint::*;
    use super::*;

    #[test]
    fn region_retries_failed_set_and_clear_without_leaking_or_double_freeing() {
        let clip = Some(RectI { left: 4, top: 7, right: 44, bottom: 47 });
        let mut current = None;
        let mut released = Vec::new();
        assert!(!apply_region(&mut current, clip, |_| Some(1), |h| h == Some(99), |h| released.push(h)));
        assert_eq!(current, None);
        assert!(apply_region(&mut current, clip, |_| Some(2), |h| h == Some(2), |_| panic!("Windows owns the region")));
        assert_eq!(current, clip);
        assert!(apply_region::<u8>(&mut current, clip, |_| panic!("duplicate"), |_| panic!("duplicate"), |_| panic!()));
        assert!(!apply_region::<u8>(&mut current, None, |_| panic!(), |h| { assert!(h.is_none()); false }, |_| panic!()));
        assert_eq!(current, clip);
        assert!(apply_region::<u8>(&mut current, None, |_| panic!(), |h| h.is_none(), |_| panic!()));
        assert_eq!(current, None);
        assert_eq!(released, vec![1]);
    }

    #[test]
    fn region_allocation_failure_never_accidentally_clears_existing_region() {
        let old = Some(RectI { left: 0, top: 0, right: 40, bottom: 40 });
        let next = Some(RectI { left: 0, top: 0, right: 60, bottom: 40 });
        let mut current = old;
        assert!(!apply_region::<u8>(&mut current, next, |_| None, |_| panic!("must not clear"), |_| panic!()));
        assert_eq!(current, old);
        assert!(apply_region(&mut current, next, |_| Some(3), |h| h == Some(3), |_| panic!()));
        assert_eq!(current, next);
    }


    const MIC_TEST_ACCENT: Rgba = Rgba(1, 2, 3, 0xFF);

    #[test]
    fn the_rim_runs_round_both_corners_without_a_gap() {
        let body = RectF { x: 2.0, y: 10.0, w: 40.0, h: 200.0 };
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            let pts = rim_path(body, 14.0, 0.5, side);
            // Depth below the lit side, and distance along it.
            let at = |v: &Vector2| match side {
                Side::Left => (42.0 - v.x, v.y - 10.0, 200.0),
                Side::Right => (v.x - 2.0, v.y - 10.0, 200.0),
                Side::Top => (210.0 - v.y, v.x - 2.0, 40.0),
                Side::Bottom => (v.y - 10.0, v.x - 2.0, 40.0),
            };
            let (first, last) = (at(&pts[0]), at(&pts[pts.len() - 1]));
            let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
            assert!(near(first.0, 14.0) && near(first.1, 0.5), "{side:?} {first:?}");
            assert!(near(last.0, 14.0) && near(last.1, last.2 - 0.5), "{side:?} {last:?}");
            assert!(pts.iter().map(at).any(|(d, a, _)| near(d, 0.5) && near(a, 14.0)), "{side:?}");
            // Every point stays inside the glass's rounded corners.
            for (d, a, len) in pts.iter().map(at) {
                let into = a.min(len - a);
                if d < 14.0 && into < 14.0 {
                    let r = ((14.0 - d).powi(2) + (14.0 - into).powi(2)).sqrt();
                    assert!((r - 13.5).abs() < 1e-3, "{side:?} {r}");
                }
            }
        }
    }

    #[test]
    fn shoulders_meet_the_body_on_a_whole_pixel_at_every_scale() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25] {
            let px = whole_px_dip(SHOULDER, scale) * scale;
            assert!((px - px.round()).abs() < 1e-3, "{scale}: {px}");
            assert!((px - SHOULDER * scale).abs() <= 0.51, "{scale}: {px}");
        }
    }

    #[test]
    fn the_chevron_points_into_the_screen_and_back_when_open() {
        let (up, down, left, right) = ('\u{E96D}', '\u{E96E}', '\u{E96F}', '\u{E970}');
        assert_eq!(chevron_glyph(Side::Bottom, false), up);
        assert_eq!(chevron_glyph(Side::Bottom, true), down);
        assert_eq!(chevron_glyph(Side::Top, false), down);
        assert_eq!(chevron_glyph(Side::Left, false), right);
        assert_eq!(chevron_glyph(Side::Left, true), left);
        assert_eq!(chevron_glyph(Side::Right, false), left);
    }

    #[test]
    fn hits_find_the_part_under_the_pointer() {
        let parts = layout_dock(48.0, 1536.0, false, Contents { wifi: true, sound: true, battery: true, clock: true, ..Contents::default() }, BUTTON_W);
        let hits = hits_of(&parts);
        assert_eq!(hit_at(&hits, parts.start.x + 1.0, 24.0), Some(BarHit::Start));
        assert_eq!(hit_at(&hits, parts.wifi.unwrap().x + 1.0, 24.0), Some(BarHit::Wifi));
        assert_eq!(hit_at(&hits, parts.sound.unwrap().x + 1.0, 24.0), Some(BarHit::Volume));
        assert_eq!(hit_at(&hits, parts.battery.unwrap().x + 1.0, 24.0), Some(BarHit::Battery));
        assert_eq!(parts.mic, None);
        let theme = Theme::default();
        assert_eq!(net_look(NetLook { icon: NetIcon::Wifi(4), internet: true }, &theme), (WIFI_BARS[4], theme.text));
        assert_eq!(net_look(NetLook { icon: NetIcon::Offline, internet: false }, &theme), (GLYPH_GLOBE, theme.subtext));
        assert_eq!(net_look(NetLook { icon: NetIcon::Ethernet, internet: true }, &theme), (GLYPH_ETHERNET, theme.text));
        assert_eq!(net_look(NetLook { icon: NetIcon::Airplane, internet: false }, &theme), (GLYPH_AIRPLANE, theme.subtext));
        let look = |muted, in_use| mic_look(Mic { muted, in_use }, MIC_TEST_ACCENT, &theme);
        assert_eq!((look(true, true), look(false, true)), ((GLYPH_MIC_OFF, MUTED), (GLYPH_MIC, MIC_TEST_ACCENT)));
        assert_eq!(look(false, false), (GLYPH_MIC, theme.text));
        assert_eq!(hit_at(&hits, parts.clock.unwrap().x + 1.0, 24.0), Some(BarHit::Clock));
        assert_eq!(hit_at(&hits, parts.divider.x + 1.0, 24.0), None);
        assert_eq!(hit_at(&hits, 1.0, 24.0), None);
        let parts = layout_dock(48.0, 1536.0, false, Contents { desktop: true, ..Contents::default() }, BUTTON_W);
        assert_eq!(hit_at(&hits_of(&parts), parts.desktop.unwrap().x + 1.0, 24.0), Some(BarHit::Desktop));
    }

    #[test]
    fn notes_launcher_is_distinct_from_its_neighbors_at_each_dpi_and_orientation() {
        let content = Contents { notes: true, tasks: 2, ..Contents::default() };
        for side in [Side::Bottom, Side::Top, Side::Left, Side::Right] {
            let parts = layout_dock(THICK, 980.0, side.is_vertical(), content, BUTTON_W);
            let hits = hits_of(&parts);
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let target = |r: RectF| {
                    let x = ((r.x + r.w / 2.0) * scale).round() / scale;
                    let y = ((r.y + r.h / 2.0) * scale).round() / scale;
                    hit_at(&hits, x, y)
                };
                assert_eq!(target(parts.start), Some(BarHit::Start));
                let cell = parts.notes.unwrap();
                assert_eq!(target(cell), Some(BarHit::Notes));
                assert_eq!(target(parts.tasks[0]), Some(BarHit::Task(0)));
                let icon = paint::lifted(cell, side, ICON, 1.0);
                assert!((icon.w * scale - 28.0 * scale).abs() < 0.01);
                assert!(icon.x >= cell.x && icon.x + icon.w <= cell.x + cell.w);
                assert!(icon.y >= cell.y && icon.y + icon.h <= cell.y + cell.h);
            }
        }
    }

    #[test]
    fn a_grown_icon_stays_inside_its_highlight_and_both_inside_the_dock() {
        // The dock is always laid out this thick and drawn larger or smaller.
        let thick = THICK;
        let cell = RectF { x: 0.0, y: 100.0, w: thick + Lens::full(0.0).swell(), h: BUTTON_W };
        let grown = 1.0 + Lens::default().growth;
        let hl = highlight_rect(cell, Side::Left, grown);
        let icon = paint::lifted(cell, Side::Left, ICON, grown);
        assert!(hl.x >= cell.x + HIGHLIGHT_EDGE && hl.x + hl.w <= cell.x + cell.w - HIGHLIGHT_EDGE, "{thick}");
        assert!(icon.x >= hl.x + 3.0 && icon.y >= hl.y + 3.0, "{thick}");
    }

    #[test]
    fn the_highlight_is_a_square_around_the_icon_clear_of_the_pill() {
        // On every side of a dock as thick as it is laid out.
        let thick = THICK;
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            let cell = if side.is_vertical() { RectF { x: 0.0, y: 100.0, w: thick, h: BUTTON_W } } else { RectF { x: 100.0, y: 0.0, w: BUTTON_W, h: thick } };
            let (hl, icon) = (highlight_rect(cell, side, 1.0), centred(cell, ICON));
            let mid = |r: RectF| (r.x + r.w / 2.0, r.y + r.h / 2.0);
            assert_eq!((hl.w, mid(hl)), (hl.h, mid(icon)), "{thick} {side:?}");
            assert!(hl.w >= ICON + 8.0);
            // The icon nearly fills the dock: the same room on its two
            // sides across it, the pill within the one at the edge.
            let room = if side.is_vertical() { (icon.x - cell.x, cell.x + cell.w - icon.x - icon.w) } else { (icon.y - cell.y, cell.y + cell.h - icon.y - icon.h) };
            assert!(room.0 == room.1 && room.0 <= 10.0, "{side:?}: {room:?}");
            let pill = pill_rect(cell, side, true, 1.0);
            let apart = pill.x + pill.w <= hl.x || hl.x + hl.w <= pill.x || pill.y + pill.h <= hl.y || hl.y + hl.h <= pill.y;
            assert!(apart, "{thick} {side:?}: {pill:?} {hl:?}");
            assert!(pill.x >= cell.x && pill.y >= cell.y && pill.x + pill.w <= cell.x + cell.w && pill.y + pill.h <= cell.y + cell.h);
        }
        // Narrow tray cells keep a gap between neighbours, and the height of
        // the rest across the dock.
        let tray = highlight_rect(RectF { x: 0.0, y: 0.0, w: 48.0, h: 30.0 }, Side::Left, 1.0);
        assert_eq!((tray.w, tray.h), (HIGHLIGHT, 26.0));
    }

    #[test]
    fn an_icon_grows_from_its_foot_and_out_of_the_dock_when_set_large() {
        let rest = |cell| centred(cell, ICON);
        let mid = 100.0 + BUTTON_W / 2.0;
        let thick = THICK;
        for growth in [0.1, 0.5, 1.0] {
            let lens = Lens { growth, ..Lens::full(mid) };
            // The dock as thick as it gets under the pointer.
            let across = thick + rest_swell() + bump(&lens);
            let cell = RectF { x: 100.0, y: 0.0, w: BUTTON_W, h: across };
            let icon = paint::lifted(cell, Side::Bottom, ICON, lens.scale(mid, BUTTON_W));
            assert_eq!(icon.y + icon.h, rest(cell).y + ICON, "on its foot");
            assert_eq!(icon.x + icon.w / 2.0, mid, "in the middle along the dock");
            assert!((icon.h - ICON * (1.0 + growth)).abs() < 1e-3);
        }
        // A small zoom stays in the glass, a large one stands out of it.
        let cell = RectF { x: 100.0, y: 0.0, w: BUTTON_W, h: THICK + rest_swell() + BUMP };
        assert!(paint::lifted(cell, Side::Bottom, ICON, 1.1).y >= 0.0);
        assert!(paint::lifted(cell, Side::Bottom, ICON, 2.0).y < -10.0);
        // On the other sides it grows into the screen too.
        let side = RectF { x: 0.0, y: 100.0, w: 35.0, h: BUTTON_W };
        assert_eq!(paint::lifted(side, Side::Left, ICON, 2.0).x, rest(side).x);
        let r = paint::lifted(side, Side::Right, ICON, 2.0);
        assert_eq!(r.x + r.w, rest(side).x + ICON);
        assert_eq!(paint::lifted(RectF { y: 0.0, ..cell }, Side::Top, ICON, 2.0).y, rest(cell).y);
    }

    #[test]
    fn chips_lie_between_the_icon_and_the_screen_edge_inside_their_button() {
        for thick in [24.0, 32.0, 48.0, 72.0] {
            for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
                let across = thick + rest_swell();
                let cell = if side.is_vertical() { RectF { x: 0.0, y: 100.0, w: across, h: BUTTON_W } } else { RectF { x: 100.0, y: 0.0, w: BUTTON_W, h: across } };
                let one = paint::chip_spots(cell, side, false);
                let three = paint::chip_spots(cell, side, true);
                assert_eq!((one.len(), three.len()), (1, 3));
                assert_eq!(three[1], one[0], "the middle chip of a stack is where a lone one is");
                let icon = centred(cell, ICON);
                for (x, y) in three {
                    assert!(x - 3.0 >= cell.x && x + 3.0 <= cell.x + cell.w && y - 3.0 >= cell.y && y + 3.0 <= cell.y + cell.h, "{thick} {side:?}");
                    let beyond = match side {
                        Side::Bottom => y > icon.y + icon.h / 2.0,
                        Side::Top => y < icon.y + icon.h / 2.0,
                        Side::Left => x < icon.x + icon.w / 2.0,
                        Side::Right => x > icon.x + icon.w / 2.0,
                    };
                    assert!(beyond, "{thick} {side:?}: on the edge's side of the icon");
                }
            }
        }
    }

    #[test]
    fn the_battery_sits_in_the_middle_of_its_highlight() {
        let thick = THICK;
        let swollen = thick + Lens::full(0.0).swell();
        let cell = RectF { x: 100.0, y: 0.0, w: super::super::layout::BATTERY_LEN, h: swollen };
        let hl = wide_highlight(cell, Side::Bottom, HIGHLIGHT);
        // As tall as the arrow's and the microphone's, at the same height.
        let next = highlight_rect(RectF { w: 36.0, ..cell }, Side::Bottom, 1.0);
        assert_eq!((hl.y, hl.h), (next.y, next.h), "{thick}");
        // "7%", "78%", "100%".
        for text_w in [17.0, 24.0, 31.0] {
            let (icon, text) = battery_spots(cell, text_w);
            let (before, after) = (icon.x - hl.x, hl.x + hl.w - text - text_w);
            assert!((before - after).abs() < 0.01 && before >= 3.0, "{thick} {text_w}: {before} {after}");
        }
        // On a dock at the side the highlight doesn't swell either.
        let cell = RectF { x: 0.0, y: 100.0, w: 46.0, h: 40.0 };
        assert_eq!(wide_highlight(cell, Side::Left, 30.0), RectF { x: 8.0, y: 103.0, w: 30.0, h: 34.0 });
    }

    #[test]
    fn the_running_pill_faces_the_screen_edge_and_grows_when_active() {
        // Midway between the highlight (36 of 48) and the dock's edge.
        let v = RectF { x: 0.0, y: 100.0, w: 48.0, h: 36.0 };
        assert_eq!(pill_rect(v, Side::Left, true, 1.0), RectF { x: 1.5, y: 110.0, w: 3.0, h: 16.0 });
        assert_eq!(pill_rect(v, Side::Right, false, 1.0), RectF { x: 43.5, y: 115.5, w: 3.0, h: 5.0 });
        let h = RectF { x: 100.0, y: 0.0, w: 36.0, h: 48.0 };
        assert_eq!(pill_rect(h, Side::Bottom, false, 1.0), RectF { x: 115.5, y: 43.5, w: 5.0, h: 3.0 });
        assert_eq!(pill_rect(h, Side::Top, true, 1.0), RectF { x: 110.0, y: 1.5, w: 16.0, h: 3.0 });
    }

    #[test]
    fn a_cell_maps_to_screen_pixels_from_the_window_corner() {
        let win = RectI { left: 10, top: 447, right: 70, bottom: 633 };
        let cell = RectF { x: 0.0, y: 50.0, w: 48.0, h: 44.0 };
        assert_eq!(cell_on_screen(win, cell, 1.25), RectI { left: 10, top: 510, right: 70, bottom: 565 });
    }

    #[test]
    fn a_dock_gone_down_stays_in_its_window_while_out() {
        let window = RectI { left: 700, top: 1010, right: 1220, bottom: 1070 };
        let rest = RectI { left: 760, top: 1016, right: 1160, bottom: 1070 };
        assert!(settles_in(window, rest, Place::Out), "no window move: no jump");
        assert!(!settles_in(rest, window, Place::Out), "bigger: the window must grow");
        assert!(!settles_in(window, rest, Place::Tucked) && !settles_in(window, rest, Place::Gone));
        assert_eq!(region_in(rest, window), RectI { left: 60, top: 6, right: 460, bottom: 60 });
    }

    #[test]
    fn grouped_markers_are_distinct_and_do_not_cross_the_dock_edge() {
        for side in [Side::Top, Side::Bottom, Side::Left, Side::Right] {
            let cell = RectF { x: 0.0, y: 0.0, w: 36.0, h: 36.0 };
            for active in [false, true] {
                let (a, b) = indicators(cell, side, active, true, 1.24);
                let b = b.unwrap();
                if side.is_vertical() {
                    assert!(a.y + a.h < b.y && b.y + b.h <= cell.h);
                    assert_eq!(a.x, b.x);
                } else {
                    assert!(a.x + a.w < b.x && b.x + b.w <= cell.w);
                    assert_eq!(a.y, b.y);
                }
                assert!(indicators(cell, side, active, false, 1.0).1.is_none());
            }
        }
    }

    #[test]
    fn hover_highlight_stays_centred_on_offset_cells_and_grows_with_lens() {
        for side in [Side::Bottom, Side::Top, Side::Left, Side::Right] {
            let cell = if side.is_vertical() { RectF { x: 4.0, y: 100.0, w: 58.0, h: 36.0 } } else { RectF { x: 100.0, y: 4.0, w: 36.0, h: 58.0 } };
            let rest = hover_rect(cell, BarHit::Task(0), side, &Lens::default());
            let full = hover_rect(cell, BarHit::Task(0), side, &Lens::full(118.0));
            let mid = |r: RectF| (r.x + r.w / 2.0, r.y + r.h / 2.0);
            assert_eq!(mid(rest), mid(cell), "{side:?} rest");
            assert_eq!(mid(full), mid(cell), "{side:?} full");
            assert!(full.w > rest.w && full.h > rest.h, "{side:?}");
            // Non-zooming parts stay centred on the cell too.
            let tray = hover_rect(cell, BarHit::Tray(0), side, &Lens::full(118.0));
            assert_eq!((mid(tray), tray.w), (mid(cell), rest.w), "{side:?} tray");
        }
    }

    #[test]
    fn growing_and_shrinking_tell_apart() {
        let big = RectI { left: 700, top: 1010, right: 1220, bottom: 1070 };
        let small = RectI { left: 760, top: 1010, right: 1160, bottom: 1070 };
        assert!(contains(big, small) && !contains(small, big) && contains(big, big));
        assert_eq!(offset_in(small, big), Vector2 { x: 60.0, y: 0.0 });
    }

    #[test]
    fn quick_settings_hover_pill_groups_wifi_sound_and_battery() {
        let thick = THICK;
        let cell_h = thick + rest_swell();
        let parts = layout_dock(cell_h, 1536.0, false, Contents { wifi: true, sound: true, battery: true, clock: true, ..Contents::default() }, BUTTON_W);
        let w_hl = hover_for(&parts, parts.wifi.unwrap(), BarHit::Wifi, Side::Bottom, thick, &Lens::default());
        let s_hl = hover_for(&parts, parts.sound.unwrap(), BarHit::Volume, Side::Bottom, thick, &Lens::default());
        let b_hl = hover_for(&parts, parts.battery.unwrap(), BarHit::Battery, Side::Bottom, thick, &Lens::default());
        assert_eq!(w_hl, s_hl);
        assert_eq!(s_hl, b_hl);
        assert_eq!(w_hl.x, parts.wifi.unwrap().x + WIDE_INSET);
        assert_eq!(w_hl.x + w_hl.w, parts.battery.unwrap().x + parts.battery.unwrap().w - WIDE_INSET);
        assert_eq!(w_hl.h, HIGHLIGHT);
        // The clock's highlight is tall enough for its two lines, fits in
        // its cell, and is as tall as every other one.
        let c_cell = parts.clock.unwrap();
        let c_hl = hover_for(&parts, c_cell, BarHit::Clock, Side::Bottom, thick, &Lens::default());
        assert!(c_hl.h >= 2.0 * LINE_H && c_hl.y >= c_cell.y && c_hl.y + c_hl.h <= c_cell.y + c_cell.h, "{thick}: {c_hl:?}");
        assert_eq!((c_hl.y, c_hl.h), (w_hl.y, w_hl.h));
        let app = highlight_rect(RectF { x: 0.0, w: BUTTON_W, ..c_cell }, Side::Bottom, 1.0);
        assert_eq!((app.y, app.h), (w_hl.y, w_hl.h), "apps and the rest line up");
        // Desktop PC (no battery): Wi-Fi and Sound still share a pill.
        let no_bat = layout_dock(42.0, 1536.0, false, Contents { wifi: true, sound: true, clock: true, ..Contents::default() }, BUTTON_W);
        let w_hl = hover_for(&no_bat, no_bat.wifi.unwrap(), BarHit::Wifi, Side::Bottom, 32.0, &Lens::default());
        let s_hl = hover_for(&no_bat, no_bat.sound.unwrap(), BarHit::Volume, Side::Bottom, 32.0, &Lens::default());
        assert_eq!(w_hl, s_hl);
        assert_eq!(w_hl.w, no_bat.wifi.unwrap().w + no_bat.sound.unwrap().w - 2.0 * WIDE_INSET);
        // Only one Quick Settings icon present: falls back to its own square highlight.
        let wifi_only = layout_dock(42.0, 1536.0, false, Contents { wifi: true, ..Contents::default() }, BUTTON_W);
        let single = hover_for(&wifi_only, wifi_only.wifi.unwrap(), BarHit::Wifi, Side::Bottom, 32.0, &Lens::default());
        assert_eq!(single, highlight_rect(wifi_only.wifi.unwrap(), Side::Bottom, 1.0));
        // Vertical dock groups vertically too.
        let vert = layout_dock(48.0, 900.0, true, Contents { wifi: true, sound: true, battery: true, ..Contents::default() }, BUTTON_W);
        let vw = hover_for(&vert, vert.wifi.unwrap(), BarHit::Wifi, Side::Left, 48.0, &Lens::default());
        let vb = hover_for(&vert, vert.battery.unwrap(), BarHit::Battery, Side::Left, 48.0, &Lens::default());
        assert_eq!(vw, vb);
    }

    #[test]
    fn compact_dock_draws_wifi_and_sound_at_height_32() {
        use crate::ui::painter::shot;
        let thick = 32.0 + rest_swell();
        let contents = Contents { notes: false, todo: false, tasks: 3, tray: 0, chevron: true, mic: true, wifi: true, sound: true, battery: true, clock: true, desktop: false };
        let parts = layout_dock(thick, 1200.0, false, contents, BUTTON_W);
        let hits = hits_of(&parts);
        assert!(hits.iter().any(|(_, h)| *h == BarHit::Wifi));
        assert!(hits.iter().any(|(_, h)| *h == BarHit::Volume));
        assert!(hits.iter().any(|(_, h)| *h == BarHit::Battery));
        let theme = Theme::default();
        let scene = BarScene {
            notes: None,
            notes_icon: None, todo: None, todo_icon: None,
            clock: Some(("00:23".into(), "11/12/2026".into())),
            accent: theme.accent,
            hover: Some(BarHit::Volume),
            start_open: false,
            mic: Some(Mic { muted: false, in_use: true }),
            wifi: Some(NetLook { icon: NetIcon::Wifi(4), internet: true }),
            volume: Some((0.65, false)),
            battery: Some((84, true)),
            tasks: Vec::new(),
            tray: Vec::new(),
            chevron: Some(false),
            desktop: false,
            desktop_line: true,
        };
        let look = Look { theme: &theme, side: Side::Bottom, lens: Lens::default(), hair: 1.0, poses: Vec::new(), lifted: false, style: Style::default() };
        let px = shot::drawn(&shot::device(), (parts.len.ceil() as u32, thick.ceil() as u32), 1.0, (0, 0), Rgba(0x1C, 0x1C, 0x1E, 0xFF), |p| {
            paint(p, &parts, RectF { x: 0.0, y: 0.0, w: parts.len, h: thick }, &scene, &look);
        });
        assert!(!px.is_empty());
    }

    #[test]
    fn the_same_icon_fits_its_slot_at_rest_and_grows_on_hover() {
        use crate::ui::painter::shot;
        let theme = Theme::default();
        let dev = shot::device();
        let cell = RectF { x: 8.0, y: 8.0, w: 48.0, h: 48.0 };
        let width = |lens| {
            let pix = shot::drawn(&dev, (64, 64), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
                let icon = Some(shot::app_icon(p, 64, ' ', Rgba(220, 50, 30, 255)));
                let cell_data = TaskCell { key: String::new(), pin_entry: None, icon, badge: None, running: false, grouped: false, active: false, flashing: false };
                let look = Look { theme: &theme, side: Side::Bottom, lens, hair: 1.0, poses: Vec::new(), lifted: false, style: Style::default() };
                task(p, cell, &cell_data, theme.text, &look);
            });
            let row = &pix[(32 * 64 * 4)..(33 * 64 * 4)];
            let x: Vec<_> = row.chunks_exact(4).enumerate().filter(|(_, c)| c[2] > 180 && c[3] > 240).map(|(x, _)| x).collect();
            assert_eq!(x.first().unwrap() + x.last().unwrap(), 63);
            x.len() as f32
        };
        assert!((width(Lens::default()) - ICON).abs() <= 2.0);
        assert!((width(Lens::full(32.0)) - ICON * (1.0 + Lens::default().growth)).abs() <= 2.0);
    }

    #[test]
    fn notes_landing_pixels_reach_only_nearby_apps_then_restore_exact_art() {
        use crate::ui::painter::shot;
        let dev = shot::device();
        let theme = Theme::default();
        let thick = 58.0;
        let parts = layout_dock(thick, 620.0, false, Contents { notes: true, tasks: 3, sound: true, ..Contents::default() }, BUTTON_W);
        let notes = parts.notes.unwrap();
        let width = parts.len.ceil() as u32;
        let paint_frame = |t, contained| shot::drawn(&dev, (width, thick as u32), 1.0, (0, 0), Rgba(0,0,0,0), |p| {
            let icon = shot::synthetic_pbgra(p, 16, 16, &[22, 129, 242, 255].repeat(256));
            let scene = BarScene {
                notes: Some(NotesMark::Background), notes_icon: Some(icon.clone()), todo: None, todo_icon: None, start_open: false, accent: theme.accent,
                tasks: (0..3).map(|i| TaskCell { key: format!("QA{i}"), pin_entry: None, icon: Some(icon.clone()),
                    badge: None, running: true, grouped: false, active: false, flashing: false }).collect(),
                clock: None, hover: None, mic: None, wifi: None, volume: Some((0.5, false)), battery: None, tray: vec![], chevron: None, desktop: false, desktop_line: false,
            };
            let mut poses = Vec::new();
            wave_poses(&parts, 0, t, &mut poses);
            let mut look = Look { theme: &theme, side: Side::Bottom, lens: Lens::default(), hair: 1.0, poses, lifted: true, style: Style::default() };
            if contained { look.contain_icons(); }
            paint(p, &parts, RectF { x: 0.0, y: 0.0, w: parts.len, h: thick }, &scene, &look);
            if look.lifted { paint_lifted(p, &parts, &scene, &look); }
        });
        let rest = paint_frame(0.0, false);
        let changes = |frame: &[u8], rect: RectF| rest.chunks_exact(4).zip(frame.chunks_exact(4)).enumerate()
            .filter(|(i, (a,b))| a != b && rect.contains((i % width as usize) as f32 + 0.5, (i / width as usize) as f32 + 0.5)).count();
        for (t, target) in [(96.0, notes), (148.0, parts.tasks[0]), (200.0, parts.tasks[1])] {
            let f = paint_frame(t, false);
            assert!(changes(&f, target) > 15);
            for fixed in [parts.start, parts.tasks[2], parts.sound.unwrap()] { assert_eq!(changes(&f, fixed), 0); }
        }
        assert_eq!(rest, paint_frame(super::super::ripple::TAIL, false));
        assert_eq!(paint_frame(0.0, true), paint_frame(96.0, true));
    }

    #[test]
    fn landing_pixels_spread_then_return_exactly_to_rest_on_each_edge() {
        use crate::ui::painter::shot;
        let dev=shot::device(); let theme=Theme::default();
        for (side,dpi) in [(Side::Bottom,1.),(Side::Top,1.25),(Side::Right,1.5),(Side::Left,1.25)] {
            let v=side.is_vertical();let (w,h)=if v{(96.,330.)}else{(330.,96.)};
            let (pw,ph)=((w*dpi) as u32,(h*dpi) as u32);
            let render=|t:f32,contained:bool| shot::drawn(&dev,(pw,ph),dpi,(3,5),Rgba(0,0,0,0),|p|{
                let bmp=shot::synthetic_pbgra(p,16,16,&[22,129,242,255].repeat(256));
                let cell=|i:usize| {let along=12.+i as f32*44.;RectF{x:if v{26.}else{along},y:if v{along}else{26.},w:44.,h:44.}};
                let poses=(0usize..7).map(|i|(cell(i),Pose{ripple:super::super::ripple::impulse(i.abs_diff(3),t),..Pose::REST})).collect();
                let mut look=Look{theme:&theme,side,lens:Lens::default(),hair:1./dpi,poses,lifted:false,style:Style::default()};
                if contained{look.contain_icons();}
                let app=TaskCell{key:"paint".into(),pin_entry:None,icon:Some(bmp),badge:None,running:false,grouped:false,active:false,flashing:false};
                for i in 0..7{task(p,cell(i),&app,theme.text,&look);}
            });
            let areas=|pixels:&[u8]| {
                let mut counts=[0usize;7];
                for (i,p) in pixels.chunks_exact(4).enumerate() {
                    if p[3]<200 || p[2]<210{continue}
                    let x=(i%pw as usize) as f32;let y=(i/pw as usize) as f32;
                    let n=(((if v {y}else{x})/dpi)-12.)/44.;
                    if (0.0..7.0).contains(&n){counts[n as usize]+=1;}
                }
                counts
            };
            let rest=render(0.,false);let base=areas(&rest);assert!(base.iter().all(|n|*n>350));
            let mut peaks=[(0,0usize);7];
            for frame in 0..=26 {
                let t=frame as f32*(1000./60.);let pixels=render(t,false);let a=areas(&pixels);
                for i in 0..7 {if a[i]>peaks[i].1 {peaks[i]=(frame,a[i]);}}
                if frame==26 {assert_eq!(pixels,rest);}
                assert_eq!((a[0],a[6]),(base[0],base[6]));
            }
            assert!(peaks[3].1>base[3]*14/10 && peaks[2].1>base[2]*12/10 && peaks[1].1>base[1]*11/10);
            assert!(peaks[3].0<peaks[2].0 && peaks[2].0<peaks[1].0 && peaks[3].0<peaks[4].0 && peaks[4].0<peaks[5].0);
            assert_eq!(render(96.,true),rest,"failed lift/reveal must never paint clipped wave art");
        }
    }

    #[test]
    fn reveal_geometry_keeps_complete_artwork_on_clipped_frames_at_every_edge() {
        use crate::ui::painter::shot;
        let dev = shot::device();
        let theme = Theme::default();
        let cell = RectF { x: 28.0, y: 28.0, w: 44.0, h: 44.0 };
        for side in [Side::Bottom, Side::Top, Side::Left, Side::Right] {
            for scale in [1.0, 1.25, 1.5] {
                let w = (100.0 * scale) as u32;
                let render = |lens: Lens, moving: bool, clipped: bool| shot::drawn(&dev, (w,w), scale, (3,5), Rgba(0,0,0,0), |p| {
                    let pixels = [32,100,240,255].repeat(16*16);
                    let bmp = shot::synthetic_pbgra(p,16,16,&pixels);
                    let app = TaskCell { key: "fixture".into(), pin_entry: None, icon: Some(bmp), badge: None, running: false, grouped: false, active: false, flashing: false };
                    let poses = if moving { vec![(cell, Pose { lift: 16.0, ..Pose::REST })] } else { vec![] };
                    let mut look = Look { theme: &theme, side, lens, hair: 1.0 / scale, poses, lifted: false, style: Style::default() };
                    if clipped { look.contain_icons(); }
                    task(p,cell,&app,theme.text,&look);
                });
                let full = Lens { growth: 0.8, ..Lens::full(50.0) };
                let rest = render(Lens::default(),false,false);
                let legacy = render(full,true,false);
                let safe = render(full,true,true);
                let outside = |p: &[u8]| p.chunks_exact(4).enumerate().filter(|(i,c)| {
                    let (x,y) = (((i % w as usize) as f32 + 0.5)/scale, ((i / w as usize) as f32 + 0.5)/scale);
                    c[3]>192 && (x<cell.x || x>=cell.x+cell.w || y<cell.y || y>=cell.y+cell.h)
                }).count();
                assert!(outside(&legacy)>50, "legacy path must really reproduce edge clipping: {side:?} {scale}");
                assert_eq!(outside(&safe),0);
                assert_eq!(safe,rest,"every resting pixel survives during reveal and on pop failure");
                assert!(rest.chunks_exact(4).filter(|p| p[2]>200 && p[3]>220).count()>600);
            }
        }
    }

    #[test]
    fn reveal_ignores_cancelled_completion_and_early_watchdog_then_releases() {
        let mut s = Reveal::Sliding { token: 8, deadline: 800 };
        assert_eq!(s.wait_ms(200),Some(600));
        assert!(!s.finish(7));
        assert_eq!(s.wait_ms(799),Some(1));
        assert!(s.finish(8));
        assert_eq!(s.wait_ms(u64::MAX),None);
        let s = Reveal::Sliding { token: 9, deadline: 1200 };
        assert_eq!(s.wait_ms(800),Some(400));
        assert_eq!(s.wait_ms(1300),Some(0));
        assert_eq!(Reveal::Preparing.wait_ms(1300),None);
    }

    #[test]
    #[ignore = "isolated non-input Windows desktop only; no real shell takeover, input or capture"]
    fn owned_first_reveal_keeps_the_native_dock_whole_through_reversal() {
        use std::ffi::c_void;
        #[link(name="user32")]
        unsafe extern "system" {
            fn GetThreadDesktop(tid:u32)->*mut c_void;
            fn GetUserObjectInformationW(h:*mut c_void,k:i32,p:*mut c_void,n:u32,used:*mut u32)->i32;
            fn OpenInputDesktop(f:u32,inherit:i32,access:u32)->*mut c_void;
            fn CloseDesktop(h:*mut c_void)->i32;
        }
        let name = |h:*mut c_void| {
            let mut n=0; let mut s=[0u16;128];
            assert!(!h.is_null() && unsafe{GetUserObjectInformationW(h,2,s.as_mut_ptr().cast(),256,&mut n)} != 0);
            String::from_utf16_lossy(&s[..s.iter().position(|x|*x==0).unwrap()])
        };
        let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").unwrap();
        assert!(expected.starts_with("DotDeskmateQa-Notes-"));
        assert_eq!(name(unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())}),expected);
        let input=unsafe{OpenInputDesktop(0,0,1)}; assert_ne!(name(input),expected); unsafe{CloseDesktop(input);}
        let _queue = crate::ui_thread().unwrap();
        let dev=RenderDevice::new().unwrap(); let text=TextCache::default();
        let theme=Theme::default();
        let scene=|| BarScene { clock: None, accent: theme.accent, hover: Some(BarHit::Task(0)), start_open:false, notes:Some(NotesMark::Closed), notes_icon:None,todo:None,todo_icon:None,
            mic:None,wifi:None,volume:None,battery:None,tasks:vec![TaskCell{key:"synthetic".into(),pin_entry:None,icon:None,badge:None,running:true,grouped:false,active:false,flashing:false}],tray:vec![],chevron:None,desktop:false,desktop_line:false };
        let monitor=|scale| MonitorInfo{id:"qa-fixture".into(), rect:RectI{left:31,top:23,right:751,bottom:491},scale,primary:true};
        for (side,scale,speed) in [(Side::Bottom,1.0,crate::config::BarSpeed::Normal),(Side::Bottom,1.25,crate::config::BarSpeed::Calm),(Side::Left,1.5,crate::config::BarSpeed::Calm)] {
            let cfg=TaskbarCfg { speed,..TaskbarCfg::default() };
            let mut b=Bar::new(&dev,&monitor(scale),&cfg,side).unwrap();
            b.set_theme(&theme).unwrap();
            assert!(b.draw(&dev,&text,&theme,scene()));
            let hidden=b.hiding.set_cover(hide::Cover::Window,false);
            b.hiding=hidden; b.put_away(Place::Out,false,0,&dev,&text,&theme).unwrap();
            let mut previous=None;
            for (pass,wait) in [0u64,45,130].into_iter().enumerate() {
                b.hiding=hidden.call();b.open_up(); assert_eq!(b.tuck_wait_ms(u64::MAX),None);
                assert!(b.draw(&dev,&text,&theme,scene()));
                let rest=b.current_dock();
                let slot=b.part_on_screen(BarHit::Task(0)).unwrap();
                let hit=||BarHit::Task(0);
                assert_eq!(b.hit((slot.left+slot.right)/2-rest.left,(slot.top+slot.bottom)/2-rest.top),Some(hit()));
                b.slide_in(true,1000+pass as u64).unwrap();
                let token=b.visual.animation_token();
                if let Some(stale)=previous { assert!(!b.finish_reveal(stale)); }
                for delay in [0,15,30] {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                    assert!(!b.can_zoom());
                    assert!(b.repaint(&dev,&text,&theme));
                    assert_eq!(b.current_dock(),rest); assert_eq!(b.part_on_screen(hit()),Some(slot)); assert!(b.pop.is_none());
                }
                if pass == 2 { b.finish_reveal_without_notification().unwrap(); } else { assert!(b.finish_reveal(token)); }
                assert!(b.can_zoom()); assert_eq!(b.lens.strength,0.0);
                let mut l=Lens{on:true,..b.lens};
                l=l.step(speed.pace()).unwrap(); assert!(l.strength>0.0 && l.strength<0.5);
                b.hiding=hidden; b.put_away(Place::Out,true,2000+pass as u64,&dev,&text,&theme).unwrap();
                assert_eq!(b.tuck_wait_ms(1999),Some(1+pass as u64));
                assert_eq!(b.current_dock(),rest);
                std::thread::sleep(std::time::Duration::from_millis(wait));
                previous=Some(b.visual.animation_token());
            }
            b.hiding=hidden.call(); b.open_up(); assert!(b.draw(&dev,&text,&theme,scene())); b.slide_in(false,0).unwrap();
            assert!(b.can_zoom()); assert!(b.reveal_wait_ms(0).is_none()); assert_eq!(b.lens.strength,0.0);
        }
    }

    #[test]
    fn detached_icons_wait_for_the_first_panel_and_its_current_slide() {
        assert!(!lift_ready(false, Reveal::Idle, false, Place::Out, true));
        assert!(!lift_ready(true, Reveal::Preparing, false, Place::Out, true));
        let mut reveal = Reveal::Sliding { token: 12, deadline: 500 };
        assert!(!reveal.finish(11));
        assert!(!lift_ready(true, reveal, false, Place::Out, true));
        assert!(reveal.finish(12));
        assert!(lift_ready(true, reveal, false, Place::Out, true));
        assert!(!lift_ready(true, reveal, true, Place::Out, true));
        assert!(!lift_ready(true, reveal, false, Place::Tucked, true));
        assert!(!lift_ready(true, reveal, false, Place::Gone, true));
    }

    #[test]
    fn dock_paints_panel_and_start_icon_in_one_surface_without_host_blur() {
        use crate::ui::painter::shot;
        let dev = shot::device();
        let theme = Theme { tint: Rgba(68, 42, 24, 0), ..Theme::default() };
        let parts = layout_dock(48.0, 240.0, false, Contents::default(), BUTTON_W).stretched(240.0, false, false);
        let surface = |lifted| {
            shot::drawn(&dev, (240, 48), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
                let scene = BarScene {
                    notes: None,
                    notes_icon: None, todo: None, todo_icon: None,
                    clock: None,
                    accent: theme.accent,
                    hover: None,
                    start_open: false,
                    mic: None,
                    wifi: None,
                    volume: None,
                    battery: None,
                    tasks: Vec::new(),
                    tray: Vec::new(),
                    chevron: None,
                    desktop: false,
                    desktop_line: false,
                };
                let look = Look { theme: &theme, side: Side::Bottom, lens: Lens::default(), hair: 1.0, poses: Vec::new(), lifted, style: Style::default() };
                paint(p, &parts, RectF { x: 0.0, y: 0.0, w: 240.0, h: 48.0 }, &scene, &look);
            })
        };
        let first = surface(false);
        let panel_only = surface(true);
        let alpha = |pix: &[u8], x, y| pix[(y * 240 + x) * 4 + 3];
        assert_eq!(alpha(&first, 230, 24), panel_underlay(theme.tint).3);
        assert_eq!(alpha(&panel_only, 230, 24), alpha(&first, 230, 24));
        let start = parts.start;
        let x = start.x.ceil() as usize;
        let y = start.y.ceil() as usize;
        assert!((x..(start.x + start.w).floor() as usize).any(|i| (y..(start.y + start.h).floor() as usize).any(|j| alpha(&first, i, j) > alpha(&panel_only, i, j))));
    }

    #[test]
    fn cold_notes_launcher_paints_and_accepts_first_hit_before_shell_art_arrives() {
        use crate::ui::painter::shot;
        let dev = shot::device();
        let theme = Theme { tint: Rgba(12, 12, 12, 0), ..Theme::default() };
        let parts = layout_dock(48.0, 240.0, false, Contents { notes: true, tasks: 1, ..Contents::default() }, BUTTON_W);
        let cell = parts.notes.unwrap();
        let hits = hits_of(&parts);
        assert_eq!(hit_at(&hits, cell.x + cell.w / 2.0, cell.y + cell.h / 2.0), Some(BarHit::Notes));
        let scene = BarScene {
            notes: Some(NotesMark::Closed), notes_icon: None, todo: None, todo_icon: None, clock: None, accent: theme.accent, hover: None, start_open: false, mic: None, wifi: None, volume: None, battery: None,
            tasks: vec![TaskCell { key: "synthetic.pending".into(), pin_entry: None, icon: None, badge: None, running: false, grouped: false, active: false, flashing: false }],
            tray: vec![], chevron: None, desktop: false, desktop_line: false,
        };
        // Replace the bitmap by the production vector fallback if a cold GPU upload fails.
        // The launcher must be in the main surface before lifted icons can be enabled.
        let render = |lifted| shot::drawn(&dev, (240, 48), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            let look = Look { theme: &theme, side: Side::Bottom, lens: Lens::default(), hair: 1.0, poses: Vec::new(), lifted, style: Style::default() };
            paint(p, &parts, RectF { x: 0.0, y: 0.0, w: 240.0, h: 48.0 }, &scene, &look);
        });
        let (first, panel_only) = (render(false), render(true));
        let changed = (cell.y as usize..(cell.y + cell.h) as usize).flat_map(|y| (cell.x as usize..(cell.x + cell.w) as usize).map(move |x| (y*240+x)*4))
            .filter(|o| first[*o..*o+4] != panel_only[*o..*o+4]).count();
        assert!(changed > 150, "only {changed} Notes pixels in first frame");
    }

    const THICK: f32 = 48.0;

    /// The dock with made-up apps, at the bottom of `h` DIP.
    fn picture(name: &str, h: f32, lens: impl Fn(f32) -> Lens) {
        picture_moving(name, h, 0.0, lens, |_| Vec::new(), Style::default());
    }

    /// The same with icons in motion.
    /// A dock `full` long, or as long as its contents for 0.
    fn picture_moving(name: &str, h: f32, full: f32, lens: impl Fn(f32) -> Lens, poses: impl Fn(&DockParts) -> Vec<(RectF, Pose)>, style: Style) {
        use crate::ui::painter::shot;
        let app = |p: &mut Painter, glyph, c, (running, active): (bool, bool), badge: Option<&str>| TaskCell {
            key: format!("{glyph}"),
            pin_entry: None,
            icon: Some(shot::app_icon(p, 40, glyph, c)),
            badge: badge.map(Into::into),
            running,
            grouped: running && !active && badge.is_some(),
            active,
            flashing: false,
        };
        let contents = Contents { notes: false, todo: false, tasks: 8, tray: 0, chevron: true, mic: true, wifi: true, sound: true, battery: true, clock: true, desktop: true };
        let w = layout_dock(THICK, 1200.0, false, contents, BUTTON_W).len.max(full).ceil();
        let lens = lens(w);
        let thick = THICK + lens.swell();
        let parts = layout_dock(thick, 1200.0, false, contents, BUTTON_W).stretched(w, false, false).moved(0.0, h - thick);
        shot::clear(name, w as u32, h as u32, |p| {
            let tasks = vec![
                TaskCell { flashing: style.casino, ..app(p, '\u{E8B7}', Rgba(0xEA, 0xB3, 0x08, 0xFF), (true, false), None) },
                app(p, '\u{E774}', Rgba(0x3B, 0x82, 0xF6, 0xFF), (true, true), None),
                app(p, '\u{E715}', Rgba(0x0E, 0xA5, 0xA5, 0xFF), (true, false), Some("3")),
                app(p, '\u{E8D6}', Rgba(0xF9, 0x73, 0x55, 0xFF), (true, false), None),
                app(p, '\u{E91B}', Rgba(0xA8, 0x55, 0xF7, 0xFF), (false, false), None),
                app(p, '\u{E70B}', Rgba(0x64, 0x74, 0x8B, 0xFF), (false, false), None),
                app(p, '\u{E756}', Rgba(0x22, 0x2A, 0x3A, 0xFF), (true, false), None),
                app(p, '\u{E7FC}', Rgba(0x22, 0xC5, 0x5E, 0xFF), (false, false), None),
            ];
            let theme = Theme::default();
            let scene = BarScene {
                notes: None,
                notes_icon: None, todo: None, todo_icon: None,
                clock: Some(super::super::clock::clock_text()),
                accent: theme.accent,
                hover: None,
                start_open: true,
                mic: Some(Mic { muted: false, in_use: false }),
                wifi: Some(NetLook { icon: NetIcon::Wifi(4), internet: true }),
                volume: Some((0.72, false)),
                battery: Some((84, false)),
                tasks,
                tray: Vec::new(),
                chevron: Some(false),
                desktop: true,
                desktop_line: true,
            };
            let look = Look { theme: &theme, side: Side::Bottom, lens, hair: 0.5, poses: poses(&parts), lifted: false, style };
            paint(p, &parts, RectF { x: 0.0, y: h - thick, w, h: thick }, &scene, &look);
        });
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_dock() {
        picture("dock", THICK, |_| Lens::default());
    }

    #[test]
    #[ignore = "a picture of a full-width dock"]
    fn picture_dock_full_width() {
        picture_moving("dock-full", THICK, 1600.0, |_| Lens::default(), |_| Vec::new(), Style::default());
    }

    /// The icons under the pointer grown to 180 %, standing out of the dock.
    #[test]
    #[ignore = "a picture of a large zoom"]
    fn picture_dock_zoom() {
        picture("dock-zoom", THICK + 24.0, |w| Lens { growth: 0.8, ..Lens::full(w * 0.22) });
    }

    /// A bounce, a wiggle, a badge dropping and a pin's gleam, part way in.
    #[test]
    #[ignore = "a picture of the icons' motions"]
    fn picture_dock_motions() {
        use motion::{Kind, pose};
        picture_moving(
            "dock-motions",
            THICK + 20.0,
            0.0,
            |_| Lens::default(),
            |parts| {
                vec![
                    (parts.tasks[0], pose(Kind::Bounce, 190).unwrap()),
                    (parts.tasks[1], pose(Kind::Wiggle, 40).unwrap()),
                    (parts.tasks[2], pose(Kind::Badge, 120).unwrap()),
                    (parts.tasks[4], pose(Kind::Pin, 140).unwrap()),
                ]
            },
            Style::default(),
        );
    }

    /// The casino's dock: cards lifted and fanned under the pointer, chips,
    /// a glint of gold, a coin falling, a card turning and one dealt in.
    #[test]
    #[ignore = "a picture of the casino's dock"]
    fn picture_dock_casino() {
        use motion::{Kind, pose};
        let style = Style { casino: true, arcade:true, cards: true, chips: true };
        picture_moving(
            "dock-casino",
            THICK + 70.0,
            0.0,
            |w| Lens { growth: 0.6, ..Lens::full(w * 0.33) },
            |parts| {
                vec![
                    (parts.tasks[0], pose(Kind::Glint, 300).unwrap()),
                    (parts.tasks[2], pose(Kind::Badge, 150).unwrap()),
                    (parts.tasks[5], pose(Kind::Flip, 190).unwrap()),
                    (parts.tasks[7], pose(Kind::Deal, 260).unwrap()),
                ]
            },
            style,
        );
    }

    /// The pointer going along the dock: from 0.08 to 0.68 of it.
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_dock() {
        const FRAMES: u32 = 44;
        for i in 0..FRAMES {
            let strength = (i.min(FRAMES - 1 - i) as f32 / 4.0).min(1.0);
            picture(&format!("film-dock-{i:03}"), THICK + 10.0, |w| Lens { at: w * (0.08 + 0.6 * i as f32 / (FRAMES - 1) as f32), strength, ..Lens::full(0.0) });
        }
    }
}

#[cfg(test)]
mod paint_health_tests {
    use super::{PaintHealth, PaintState};

    #[test]
    fn paint_health_allows_a_retry_but_releases_after_persistent_loss() {
        use PaintState::{IntentionallyHidden, Missing, Visible};
        let mut health = PaintHealth::default();
        assert!(!health.failed(Visible));
        assert!(!health.failed(Missing));
        assert!(!health.failed(Missing));
        assert!(!health.failed(Visible), "a recovered frame restarts the retry budget");
        assert!(!health.failed(Missing));
        for _ in 0..5 {
            assert!(!health.failed(IntentionallyHidden), "do not fight tuck or true fullscreen");
        }
        assert!(!health.failed(Visible));
        assert!(!health.failed(Missing));
        assert!(!health.failed(Missing));
        assert!(health.failed(Missing));
    }
}

// Offscreen visual fixture only: use the same layout, task painting, fallback
// art, Casino card treatment and running chips as the real resting Dock.
#[cfg(test)]
pub(super) fn deck_visual_baseline(dev:&windows::Win32::Graphics::Direct2D::ID2D1Device,side:Side,dpi:f32)->(Vec<u8>,RectI,RectI){
    use crate::ui::painter::shot;
    let vertical=side.is_vertical();
    let (w,h)=if vertical {(220.0_f32,330.0_f32)} else {(330.0_f32,220.0_f32)};
    let thick=48.0;
    let span=if vertical {h}else{w};
    let parts=layout_dock(thick,span,vertical,Contents{tasks:3,..Contents::default()},BUTTON_W);
    let len=parts.len;
    let (x,y)=match side{
        Side::Bottom=>((w-len)*0.5,h-thick),
        Side::Top=>((w-len)*0.5,0.0),
        Side::Left=>(0.0,(h-len)*0.5),
        Side::Right=>(w-thick,(h-len)*0.5),
    };
    let body=RectF{x,y,w:if vertical{thick}else{len},h:if vertical{len}else{thick}};
    let parts=parts.moved(x,y);
    let target=parts.tasks[1];
    let screen=RectI{left:0,top:0,right:(w*dpi).round() as i32,bottom:(h*dpi).round() as i32};
    let anchor=RectI{left:(target.x*dpi).round() as i32,top:(target.y*dpi).round() as i32,right:((target.x+target.w)*dpi).round() as i32,bottom:((target.y+target.h)*dpi).round() as i32};
    let theme=Theme::default();
    let px=shot::drawn(dev,(screen.width() as u32,screen.height() as u32),dpi,(0,0),Rgba(0x26,0x2a,0x2e,255),|p|{
        let tasks=[('\u{E8B7}',Rgba(0xea,0xb3,0x08,255)),('\u{E774}',Rgba(0x3b,0x82,0xf6,255)),('\u{E715}',Rgba(0x0e,0xa5,0xa5,255))]
            .into_iter().enumerate().map(|(i,(glyph,c))|TaskCell{key:format!("deck-fixture-{i}"),pin_entry:None,icon:Some(shot::app_icon(p,40,glyph,c)),badge:None,running:i!=1,grouped:false,active:false,flashing:false}).collect();
        let scene=BarScene{notes:None,notes_icon:None,todo:None,todo_icon:None,clock:None,accent:theme.accent,hover:None,start_open:false,mic:None,wifi:None,volume:None,battery:None,tasks,tray:vec![],chevron:None,desktop:false,desktop_line:false};
        let look=Look{theme:&theme,side,lens:Lens::default(),hair:1.0/dpi,poses:Vec::new(),lifted:false,style:Style{casino:true,arcade:true,cards:true,chips:true}};
        paint(p,&parts,body,&scene,&look);
    });
    (px,screen,anchor)
}
// Test entry point only: exercise the same painter and style-of-config path as
// the visible bar; never creates a window, opens an app, or reads user icons.
#[cfg(test)]
mod arcade_palette_qa {
    use super::*;
    use crate::config::{HoverLook, IconStyle, RunningMarks};
    use crate::ui::painter::shot;

    #[test]
    #[ignore = "serial WARP; NP_SHOTS must name an isolated output directory"]
    fn picture_arcade_dock_style_matrix() {
        let out = std::path::PathBuf::from(std::env::var_os("NP_SHOTS").expect("fixture output"));
        assert!(out.is_dir());
        for (theme_name, side, thick, dpi, label) in [
            ("balatro", Side::Bottom, 28.0_f32, 1.0_f32, "bottom28-100"),
            ("balatro", Side::Top, 48.0, 1.25, "top48-125"),
            ("balatro", Side::Left, 48.0, 1.5, "left48-150"),
            ("glass", Side::Bottom, 28.0, 1.0, "bottom28-100"),
            ("light", Side::Right, 28.0, 1.5, "right28-150"),
        ] {
            let config=crate::config::parse(&format!("theme = \"{theme_name}\"")).unwrap();
            let theme = config.active_theme();
            let stock=config.is_stock_balatro();
            assert_eq!(stock,theme_name=="balatro");
            let vertical = side.is_vertical();
            let (w,h) = if vertical { (96_u32,384_u32) } else { (384,96) };
            let (pw,ph) = ((w as f32*dpi).round() as usize, (h as f32*dpi).round() as usize);
            let (x,y) = match side {
                Side::Bottom => (0.0, h as f32 - thick),
                Side::Right => (w as f32 - thick, 0.0),
                _ => (0.0, 0.0)
            };
            let body = RectF {x,y,w:if vertical {thick} else {384.0},h:if vertical {384.0} else {thick}};
            let parts = layout_dock(thick,384.0,vertical,Contents{notes:true,todo:true,tasks:3,..Default::default()},BUTTON_W)
                .stretched(384.0,vertical,false).moved(x,y);
            assert_eq!(parts.tasks.len(),3);
            let center = |r:RectF|(r.x+r.w*0.5,r.y+r.h*0.5);
            let fixed = center(parts.tasks[2]);
            let hovered = center(parts.tasks[1]);
            let index = |x:f32,y:f32| {
                let (x,y)=((x*dpi).floor() as usize,(y*dpi).floor() as usize);
                assert!(x<pw && y<ph); (y*pw+x)*4
            };
            // Empty gutter halfway through the dock body, outside all cells and trim.
            let gutter = if vertical {index(body.x+thick*0.5,12.0)} else {index(12.0,body.y+thick*0.5)};
            let mut frames = Vec::<Vec<u8>>::new();
            for hover in [false,true] {
                for mask in 0..8 {
                    let mut cfg=config.taskbar.clone();
                    cfg.icon_style=if mask&1!=0 {IconStyle::Casino} else {IconStyle::Plain};
                    cfg.hover=if mask&2!=0 {HoverLook::Cards} else {HoverLook::Zoom};
                    cfg.marks=if mask&4!=0 {RunningMarks::Chips} else {RunningMarks::Lines};
                    // Same production gate as the Host, not a hand-set
                    // decorative flag. Manual Casino stays legacy elsewhere.
                    let style=Style::for_theme(&cfg,stock);
                    assert_eq!(style.arcade,stock && mask&1!=0);
                    assert_eq!((style.casino,style.cards,style.chips),(mask&1!=0,mask&2!=0,mask&4!=0));
                    let state=if hover {"hover"} else {"rest"};
                    let name=format!("arcade-dock-{theme_name}-{label}-{state}-{mask}");
                    let img=shot::themed_at(&name,w,h,dpi,theme,|p|{
                        let icon=|px:[u8;4]|shot::synthetic_pbgra(p,8,8,&px.repeat(64));
                        let tasks=[[213u8,131,37,255],[73,129,207,255],[183,114,49,255]].into_iter()
                            .enumerate().map(|(i,px)|TaskCell{
                                key:format!("fixture-{i}"),pin_entry:(i==0).then(||"fixture-pin".to_string()),icon:Some(icon(px)),
                                badge:(i==0).then(||"3".to_string()),running:i<2,grouped:i==0,active:i==1,flashing:false,
                            }).collect();
                        let scene=BarScene{
                            notes:Some(NotesMark::Background),todo:Some(NotesMark::Closed),notes_icon:Some(icon([131,159,74,255])),todo_icon:Some(icon([71,94,181,255])),
                            clock:None,accent:theme.accent,hover:hover.then_some(BarHit::Task(1)),start_open:false,
                            mic:None,wifi:None,volume:None,battery:None,tasks,tray:vec![],chevron:None,desktop:false,desktop_line:false,
                        };
                        let lens=if hover {Lens::full(if vertical {hovered.1}else{hovered.0})}else{Lens::default()};
                        let look=Look{theme,side,lens,hair:1.0/dpi,poses:vec![],lifted:false,style};
                        paint(p,&parts,body,&scene,&look);
                    });
                    assert_eq!(img.len(),pw*ph*4);
                    if !hover {
                        let o=index(fixed.0,fixed.1);
                        for (c,v) in [183u8,114,49,255].into_iter().enumerate(){
                            assert!(img[o+c].abs_diff(v)<=2,"existing application icon not legible: {name} {:?}",&img[o..o+4]);
                        }
                    }
                    frames.push(img);
                }
            }
            for i in 0..16_usize {
                // Hover/marks never change the rail, even when selected independently.
                assert_eq!(&frames[i][gutter..gutter+4],&frames[i&1][gutter..gutter+4],"{label}: rail linked to hover or mark");
            }
            if stock {
                assert_ne!(&frames[0][gutter..gutter+4],&frames[1][gutter..gutter+4],"{label}: Balatro rail absent");
            } else {
                assert_eq!(&frames[0][gutter..gutter+4],&frames[1][gutter..gutter+4],"{label}: non-Balatro Casino has leaked the rail");
            }
            for base in [0usize,1,4,5] {
                assert!(frames[base]==frames[base|2],"{label}: hover-only cards changed resting paint");
                assert!(frames[base|8]!=frames[base|10],"{label}: cards preference had no effect under pointer");
            }
            for base in 0..4 {assert!(frames[base]!=frames[base|4],"{label}: chips and lines indistinguishable");}
        }
    }
}

