//! Shared native detached Notes/Todo surface. Win32 owns caption and window states;
//! App owns each panel model and persistence.
use std::cell::Cell;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};

use windows::Foundation::Numerics::Vector2;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{CompositionDrawingSurface, CompositionStretch, SpriteVisual};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow, PAINTSTRUCT, ScreenToClient,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetKeyState, ReleaseCapture, SetCapture, TRACKMOUSEEVENT, TME_LEAVE, TrackMouseEvent, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_SPACE, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

use crate::config::{Rgba, Theme};
use crate::events::{AppEvent, EventSender};
use crate::i18n::tr;
use crate::layout::{RectF, RectI};
use crate::monitors::MonitorInfo;
use crate::ui::hit::{Action, HitRegion, hit_test};
use crate::panels::{Ctx, Panel, TextInput};
use crate::render::device::RenderDevice;
use crate::ui::painter::{TextCache, draw_on};

pub(crate) const CLASS: PCWSTR = w!("DeskmateNotes");
const STYLE: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;
const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(WS_EX_APPWINDOW.0 | WS_EX_NOREDIRECTIONBITMAP.0);
const WANTED_DIP: (f32, f32) = (920.0, 640.0);
const MIN_DIP: (f32, f32) = (560.0, 340.0);
const TIMER_PANEL: usize = 1;
const NOTES_ICON: PCWSTR = PCWSTR(2 as _);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DetachedApp { Notes, Todo }
const TODO_CLASS: PCWSTR = w!("DeskmateTodo");
const TODO_ICON: PCWSTR = PCWSTR(3 as _);
static TODO_OWNED: AtomicIsize = AtomicIsize::new(0);
static TODO_RUNNING: AtomicBool = AtomicBool::new(false);
impl DetachedApp {
    pub(crate) const ALL: [Self; 2] = [Self::Notes, Self::Todo];

    pub(crate) fn argument(self) -> &'static str {
        match self { Self::Notes => "--notes", Self::Todo => "--todo" }
    }

    pub(crate) fn show_code(self) -> usize {
        match self { Self::Notes => 3, Self::Todo => 4 }
    }

    pub(crate) fn app_id(self) -> &'static str {
        match self { Self::Notes => "Movlution.Deskmate.Notes", Self::Todo => "Movlution.Deskmate.Todo" }
    }

    pub(crate) fn icon_resource(self) -> i32 { self.icon().0 as i32 }

    fn class(self) -> PCWSTR { match self { Self::Notes => CLASS, Self::Todo => TODO_CLASS } }
    fn icon(self) -> PCWSTR { match self { Self::Notes => NOTES_ICON, Self::Todo => TODO_ICON } }
    fn title(self) -> &'static str { match self { Self::Notes => tr("Notes"), Self::Todo => tr("Todo") } }
    fn owned(self) -> &'static AtomicIsize { match self { Self::Notes => &OWNED, Self::Todo => &TODO_OWNED } }
    fn running(self) -> &'static AtomicBool { match self { Self::Notes => &RUNNING, Self::Todo => &TODO_RUNNING } }
    fn presented(self) -> &'static AtomicU64 { match self { Self::Notes => &PRESENTED, Self::Todo => &TODO_PRESENTED } }
    fn custom_motion(self) -> &'static AtomicBool { match self { Self::Notes => &NOTES_CUSTOM_MOTION, Self::Todo => &TODO_CUSTOM_MOTION } }
    pub(crate) fn owned_hwnd(self) -> HWND { HWND(self.owned().load(Ordering::Acquire) as *mut _) }
    pub(crate) fn owns_window(self, hwnd: HWND) -> bool { !hwnd.is_invalid() && self.owned_hwnd() == hwnd }
}
pub(crate) fn todo_owns(hwnd: HWND) -> bool { !hwnd.is_invalid() && TODO_OWNED.load(Ordering::Acquire) == hwnd.0 as isize }
pub(crate) fn todo_running() -> bool { TODO_RUNNING.load(Ordering::Acquire) }

static OWNED: AtomicIsize = AtomicIsize::new(0);
// Only a confirmed per-HWND DWM policy permits the detached app's custom cue.
// Casino is supplemental and keeps native transitions; Glide owns motion.
static NOTES_CUSTOM_MOTION: AtomicBool = AtomicBool::new(false);
static TODO_CUSTOM_MOTION: AtomicBool = AtomicBool::new(false);
static TODO_PRESENTED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn detached_app(hwnd: HWND) -> Option<DetachedApp> {
    [DetachedApp::Notes, DetachedApp::Todo].into_iter().find(|app| app.owns_window(hwnd))
}

pub(crate) fn owns_custom_motion(hwnd: HWND) -> bool {
    detached_app(hwnd).is_some_and(|app| app.custom_motion().load(Ordering::Acquire))
}

/// Called on the UI thread before presentation and when the Dock changes
/// its policy. Only the exact independently owned HWND is ever touched.
pub(crate) fn sync_custom_motion(app: DetachedApp, desired: bool) {
    sync_custom_motion_with_native(app, desired, false);
}

/// Casino's transparent cards supplement, rather than replace, the real
/// native transition. Glide still needs an exclusive, confirmed opt-out.
/// A rejected policy must never permit a speculative custom cue.
pub(crate) fn sync_custom_motion_with_native(app: DetachedApp, desired: bool, keep_native: bool) {
    let hwnd = app.owned_hwnd();
    if !app.owns_window(hwnd) { return; }
    let confirmed = crate::window::motion::set_native_transitions_disabled(hwnd, desired && !keep_native);
    app.custom_motion().store(desired && confirmed, Ordering::Release);
    if !confirmed { crate::log::debug("Detached DWM transition attribute not accepted; custom effect disabled"); }
}

/// Simulate refusal of the opt-out while keeping the same owned test HWND.
#[cfg(test)]
pub(crate) fn qa_revoke_notes_motion_owner(hwnd: HWND) {
    assert!(owns(hwnd));
    assert!(std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").is_ok_and(|x| x.starts_with("DotDeskmateQa-Notes-")));
    sync_custom_motion(DetachedApp::Notes, false);
}
static RUNNING: AtomicBool = AtomicBool::new(false);
// Lifetime is per presentation, not per reusable HWND. A late card from a
// closed document host must never act on a new presentation of that HWND.
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);
static PRESENTED: AtomicU64 = AtomicU64::new(0);

fn next_epoch(n: u64) -> u64 { n.wrapping_add(1).max(1) }

pub(crate) fn open_generation(hwnd: HWND) -> Option<u64> {
    let app = detached_app(hwnd)?;
    if !app.running().load(Ordering::Acquire) || !unsafe { IsWindowVisible(hwnd) }.as_bool() { return None; }
    let generation = app.presented().load(Ordering::Acquire);
    (generation != 0).then_some(generation)
}

pub(crate) fn owns(hwnd: HWND) -> bool {
    !hwnd.is_invalid() && OWNED.load(Ordering::Acquire) == hwnd.0 as isize
}
pub(crate) fn running() -> bool {
    RUNNING.load(Ordering::Acquire)
}

pub(crate) fn dock_icon(dev: &RenderDevice) -> Result<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1> {
    icon_bitmap_for(dev, NOTES_ICON)
}
pub(crate) fn todo_icon(dev: &RenderDevice) -> Result<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1> {
    icon_bitmap_for(dev, TODO_ICON)
}
fn icon_bitmap_for(dev: &RenderDevice, icon_id: PCWSTR) -> Result<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1> {
    unsafe {
        let module = GetModuleHandleW(None)?;
        let icon = HICON(LoadImageW(Some(module.into()), icon_id, IMAGE_ICON, 64, 64, LR_DEFAULTCOLOR)?.0);
        let bitmap = crate::render::image::icon_bitmap(dev, icon, 64);
        let _ = DestroyIcon(icon);
        bitmap
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    Layout,
    Observe,
    Close,
    Down(i32, i32),
    Move,
    Up(i32, i32),
    Cancel,
    Blur,
    Wheel(i32, i32, i32),
    Key { key: u16, shift: bool, ctrl: bool, repeat: bool },
    Char(u16, TextInput),
    Composition(bool),
    Tick,
}

/// Use integers rather than HWND references because App's mailbox is Send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    pub(crate) hwnd: isize,
    pub(crate) generation: u64,
    pub(crate) input: Input,
}

struct Dispatch {
    tx: EventSender,
    kind: DetachedApp,
    generation: Cell<u64>,
    open: Cell<bool>,
    layout_posted: Cell<bool>,
    move_posted: Cell<bool>,
    tracking: Cell<bool>,
    move_to: Cell<Option<(i32, i32)>>,
}

impl Dispatch {
    fn send(&self, hwnd: HWND, input: Input) {
        if self.open.get() {
            let event = Event { hwnd: hwnd.0 as isize, generation: self.generation.get(), input };
            self.tx.send(match self.kind { DetachedApp::Notes => AppEvent::NotesWindow(event), DetachedApp::Todo => AppEvent::TodoWindow(event) });
        }
    }

    fn layout(&self, hwnd: HWND) {
        if self.open.get() && !self.layout_posted.replace(true) {
            self.send(hwnd, Input::Layout);
        }
    }

    fn motion(&self, hwnd: HWND, at: Option<(i32, i32)>) {
        if self.open.get() {
            // Enter, move and leave share one mailbox. If Windows sends leave
            // then immediate re-entry, a queued stale leave cannot win.
            self.move_to.set(at);
            if !self.move_posted.replace(true) {
                self.send(hwnd, Input::Move);
            }
        }
    }
}

fn register(kind: DetachedApp) {
    static ONCE: Once = Once::new();
    static TODO_ONCE: Once = Once::new();
    let once = match kind { DetachedApp::Notes => &ONCE, DetachedApp::Todo => &TODO_ONCE };
    once.call_once(|| unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(Some(module.into()), kind.icon()).unwrap_or_default(),
            hIconSm: LoadImageW(Some(module.into()), kind.icon(), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_SHARED)
                .map(|h| HICON(h.0))
                .unwrap_or_default(),
            lpfnWndProc: Some(proc),
            lpszClassName: kind.class(),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

fn work_area(monitor: HMONITOR) -> Option<RectI> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    (unsafe { GetMonitorInfoW(monitor, &mut info) }).as_bool().then(|| rect(info.rcWork))
}

fn rect(r: RECT) -> RectI {
    RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

fn win_rect(r: RectI) -> RECT {
    RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

fn frame_size(dip: (f32, f32), dpi: u32) -> (i32, i32) {
    let scale = dpi as f32 / 96.0;
    let mut r = RECT { left: 0, top: 0, right: (dip.0 * scale).round() as i32, bottom: (dip.1 * scale).round() as i32 };
    let _ = unsafe { AdjustWindowRectExForDpi(&mut r, STYLE, false, EX_STYLE, dpi) };
    (r.right - r.left, r.bottom - r.top)
}

pub(crate) fn fit(wanted: RectI, work: RectI) -> RectI {
    let width = wanted.width().max(1).min(work.width().max(1));
    let height = wanted.height().max(1).min(work.height().max(1));
    let x = wanted.left.clamp(work.left, (work.right - width).max(work.left));
    let y = wanted.top.clamp(work.top, (work.bottom - height).max(work.top));
    RectI { left: x, top: y, right: x + width, bottom: y + height }
}

fn start_rect(monitor: &MonitorInfo) -> RectI {
    let native = unsafe { MonitorFromRect(&win_rect(monitor.rect), MONITOR_DEFAULTTONEAREST) };
    let work = work_area(native).unwrap_or(monitor.rect);
    let (width, height) = frame_size(WANTED_DIP, (monitor.scale * 96.0).round().max(96.0) as u32);
    let x = work.left + (work.width() - width) / 2;
    let y = work.top + (work.height() - height) / 2;
    fit(RectI { left: x, top: y, right: x + width, bottom: y + height }, work)
}

fn dpi(hwnd: HWND) -> u32 {
    let scale = unsafe { GetDpiForWindow(hwnd) };
    if scale == 0 { 96 } else { scale }
}

fn reposition(hwnd: HWND, r: RectI) {
    let _ = unsafe { SetWindowPos(hwnd, None, r.left, r.top, r.width(), r.height(), SWP_NOZORDER | SWP_NOACTIVATE) };
}

fn mouse(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

fn release(hwnd: HWND) {
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if crate::window::cursor::handle(hwnd, msg, wp, lp) {
        return LRESULT(1);
    }
    if msg == WM_NCCREATE && lp.0 != 0 {
        let create = unsafe { &*(lp.0 as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize) };
    } else if msg == WM_NCDESTROY {
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // The Box belongs to Window for the entire HWND lifetime. This is only
    // shared access; a nested Win32 message never aliases an App borrow.
    let route = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Dispatch).as_ref() };
    match msg {
        WM_GETMINMAXINFO if lp.0 != 0 => {
            let (w, h) = frame_size(MIN_DIP, dpi(hwnd));
            let work = work_area(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) });
            let (w, h) = work.map_or((w, h), |r| (w.min(r.width().max(1)), h.min(r.height().max(1))));
            let mmi = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
            mmi.ptMinTrackSize = POINT { x: w, y: h };
            return LRESULT(0);
        }
        WM_DPICHANGED if lp.0 != 0 => {
            let requested = unsafe { *(lp.0 as *const RECT) };
            let work = work_area(unsafe { MonitorFromRect(&requested, MONITOR_DEFAULTTONEAREST) });
            let r = rect(requested);
            reposition(hwnd, work.map_or(r, |work| fit(r, work)));
            if let Some(d) = route {
                d.layout(hwnd);
            }
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => {
            if let Some(d) = route.filter(|d| d.open.get()) {
                if !unsafe { IsIconic(hwnd) }.as_bool() && !unsafe { IsZoomed(hwnd) }.as_bool() {
                    let mut previous = RECT::default();
                    if unsafe { GetWindowRect(hwnd, &mut previous) }.is_ok()
                        && let Some(work) = work_area(unsafe { MonitorFromRect(&previous, MONITOR_DEFAULTTONEAREST) })
                    {
                        let current = rect(previous);
                        let next = fit(current, work);
                        if next != current {
                            reposition(hwnd, next);
                        }
                    }
                }
                d.layout(hwnd);
            }
            return LRESULT(0);
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            unsafe {
                BeginPaint(hwnd, &mut paint);
                let _ = EndPaint(hwnd, &paint);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    if let Some(d) = route {
        match msg {
            WM_CLOSE => d.send(hwnd, Input::Close),
            WM_ACTIVATE | WM_EXITSIZEMOVE => {
                // Observe after the native operation; never steal the OS
                // focus/activation contract or repaint private editor data.
                d.send(hwnd, Input::Observe);
                return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            }
            WM_SIZE | WM_THEMECHANGED => d.layout(hwnd),
            WM_KILLFOCUS => {
                release(hwnd);
                d.send(hwnd, Input::Blur);
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = mouse(lp);
                if d.open.get() {
                    unsafe { SetCapture(hwnd) };
                    d.send(hwnd, Input::Down(x, y));
                }
            }
            WM_MOUSEMOVE if d.open.get() => {
                if !d.tracking.get() {
                    let mut tr = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    d.tracking.set(unsafe { TrackMouseEvent(&mut tr) }.is_ok());
                }
                let (x, y) = mouse(lp);
                d.motion(hwnd, Some((x, y)));
            }
            0x02A3 => { // WM_MOUSELEAVE
                d.tracking.set(false);
                d.motion(hwnd, None);
            }
            WM_LBUTTONUP => {
                let (x, y) = mouse(lp);
                d.send(hwnd, Input::Up(x, y));
                release(hwnd);
            }
            WM_CAPTURECHANGED => d.send(hwnd, Input::Cancel),
            WM_CANCELMODE => {
                release(hwnd);
                d.send(hwnd, Input::Cancel);
            }
            WM_MOUSEWHEEL => {
                let (x, y) = mouse(lp);
                let mut pt = POINT { x, y };
                if unsafe { ScreenToClient(hwnd, &mut pt) }.as_bool() {
                    d.send(hwnd, Input::Wheel(pt.x, pt.y, (wp.0 >> 16) as i16 as i32));
                }
            }
            WM_KEYDOWN => d.send(
                hwnd,
                Input::Key {
                    key: wp.0 as u16,
                    shift: unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 },
                    ctrl: unsafe { GetKeyState(i32::from(VK_CONTROL.0)) < 0 },
                    repeat: lp.0 & (1 << 30) != 0,
                },
            ),
            WM_CHAR => d.send(
                hwnd,
                Input::Char(wp.0 as u16, TextInput { physical: (lp.0 >> 16) & 0xff != 0, repeat: lp.0 & (1 << 30) != 0, shift: unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 } }),
            ),
            // A Unicode window receives one UTF-16 unit here. Consuming the
            // message avoids DefWindowProc generating that WM_CHAR again.
            WM_IME_CHAR => d.send(hwnd, Input::Char(wp.0 as u16, TextInput::default())),
            WM_IME_STARTCOMPOSITION => {
                d.send(hwnd, Input::Composition(true));
                return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            }
            WM_IME_ENDCOMPOSITION => {
                let result = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
                d.send(hwnd, Input::Composition(false));
                return result;
            }
            WM_TIMER if wp.0 == TIMER_PANEL => d.send(hwnd, Input::Tick),
            _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

pub(crate) struct Window {
    pub(crate) hwnd: HWND,
    dispatch: Box<Dispatch>,
    _target: DesktopWindowTarget,
    sprite: SpriteVisual,
    surface: Option<(CompositionDrawingSurface, i32, i32)>,
    // Last successfully painted palette and DPI of the retained surface.
    // Only an actual colour change may repaint a normally iconic window.
    frame_style: Option<(Theme,f32)>,
    hits: Vec<HitRegion>,
    pressed: Option<Action>,
    hovered: Option<Action>,
    key_focus: Option<Action>,
    suppress_char: Option<u16>,
    selecting: bool,
    half: Option<u16>,
    tick: Option<u32>,
    monitor: String,
}

impl Window {
    pub(crate) fn create(dev: &RenderDevice, monitor: &MonitorInfo, tx: EventSender) -> Result<Self> {
        Self::create_kind(dev, monitor, tx, DetachedApp::Notes)
    }

    pub(crate) fn create_todo(dev: &RenderDevice, monitor: &MonitorInfo, tx: EventSender) -> Result<Self> {
        Self::create_kind(dev, monitor, tx, DetachedApp::Todo)
    }

    fn create_kind(dev: &RenderDevice, monitor: &MonitorInfo, tx: EventSender, kind: DetachedApp) -> Result<Self> {
        register(kind);
        let dispatch =
            Box::new(Dispatch { tx, kind, generation: Cell::new(0), open: Cell::new(false), layout_posted: Cell::new(false), tracking: Cell::new(false), move_posted: Cell::new(false), move_to: Cell::new(None) });
        let r = start_rect(monitor);
        let hwnd = unsafe {
            let module = GetModuleHandleW(None)?;
            CreateWindowExW(
                EX_STYLE,
                kind.class(),
                &HSTRING::from(kind.title()),
                STYLE,
                r.left,
                r.top,
                r.width(),
                r.height(),
                None,
                None,
                Some(module.into()),
                Some((&*dispatch as *const Dispatch).cast()),
            )?
        };
        let build = || -> Result<(DesktopWindowTarget, SpriteVisual)> {
            let c = &dev.compositor;
            let interop: ICompositorDesktopInterop = c.cast()?;
            let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };
            let root = c.CreateContainerVisual()?;
            root.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
            target.SetRoot(&root)?;
            let sprite = c.CreateSpriteVisual()?;
            root.Children()?.InsertAtTop(&sprite)?;
            Ok((target, sprite))
        };
        match build() {
            Ok((target, sprite)) => {
                #[cfg(not(feature = "store"))]
                if let Err(e) = crate::platform::win_facts::set_window_app_id(hwnd, Some(kind.app_id())) {
                    crate::log::debug(&format!("Detached app identity: {e}"));
                }
                kind.custom_motion().store(false, Ordering::Release);
                kind.owned().store(hwnd.0 as isize, Ordering::Release);
                Ok(Self {
                    hwnd,
                    dispatch,
                    _target: target,
                    sprite,
                    surface: None,
                    frame_style: None,
                    hits: Vec::new(),
                    pressed: None,
                    hovered: None,
                    key_focus: None,
                    suppress_char: None,
                    selecting: false,
                    half: None,
                    tick: None,
                    monitor: monitor.id.clone(),
                })
            }
            Err(e) => {
                let _ = unsafe { DestroyWindow(hwnd) };
                Err(e)
            }
        }
    }

    pub(crate) fn setup_input_pending(&self) -> bool { self.is_open() && self.half.is_some() }

    pub(crate) fn is_open(&self) -> bool {
        self.dispatch.open.get()
    }

    pub(crate) fn accepts(&self, event: Event) -> bool {
        self.is_open() && self.hwnd.0 as isize == event.hwnd && self.dispatch.generation.get() == event.generation
    }

    /// Begins an ownership generation before any show-induced message.
    pub(crate) fn prepare(&mut self, monitor: &MonitorInfo) {
        if !self.is_open() {
            let epoch = NEXT_EPOCH.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(next_epoch(n))).unwrap();
            self.dispatch.generation.set(epoch);
            self.dispatch.open.set(true);
            // Windows retains rcNormalPosition while iconic. Applying the
            // minimized (-32000, -32000) HWND rect here destroys that placement.
            // Preserve it and let the normal native restore choose its monitor.
            if unsafe { IsIconic(self.hwnd) }.as_bool() { return; }
            if self.monitor != monitor.id {
                self.monitor.clone_from(&monitor.id);
                reposition(self.hwnd, start_rect(monitor));
            } else {
                let mut existing = RECT::default();
                if unsafe { GetWindowRect(self.hwnd, &mut existing) }.is_ok()
                    && let Some(work) = work_area(unsafe { MonitorFromRect(&win_rect(monitor.rect), MONITOR_DEFAULTTONEAREST) })
                {
                    let kept = rect(existing);
                    let bounded = fit(kept, work);
                    if bounded != kept {
                        reposition(self.hwnd, bounded);
                    }
                }
            }
        }
    }

    pub(crate) fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if IsIconic(self.hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
            // A launcher may start the process with STARTF_USESHOWWINDOW and
            // SW_HIDE, overriding the first ShowWindow command. Only for this
            // explicit user gesture, publish the already-painted HWND once
            // without moving it, changing z order, or synthesizing input.
            if !IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() {
                let _ = SetWindowPos(self.hwnd, None, 0, 0, 0, 0,
                    SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            let visible = IsWindowVisible(self.hwnd).as_bool();
            if visible { let _ = SetForegroundWindow(self.hwnd); }
            self.dispatch.kind.presented().store(if visible { self.dispatch.generation.get() } else { 0 }, Ordering::Release);
            self.dispatch.kind.running().store(visible, Ordering::Release);
        }
    }

    /// A shell link forwards activation from a short-lived second process.
    /// Keep the stronger foreground retry out of normal Dock and Notch motion.
    pub(crate) fn focus_from_start(&self) {
        if self.is_open() && unsafe { IsWindowVisible(self.hwnd) }.as_bool() && unsafe { GetForegroundWindow() } != self.hwnd {
            crate::platform::win_facts::focus_own_window(self.hwnd, false);
        }
    }

    pub(crate) fn hide(&mut self) {
        self.dispatch.kind.presented().store(0, Ordering::Release);
        self.dispatch.kind.running().store(false, Ordering::Release);
        self.dispatch.open.set(false);
        self.dispatch.tracking.set(false);
        self.hovered = None;
        self.dispatch.layout_posted.set(false);
        self.dispatch.move_posted.set(false);
        self.dispatch.move_to.set(None);
        self.pressed = None;
        self.key_focus = None;
        self.suppress_char = None;
        self.selecting = false;
        self.half = None;
        self.hits.clear();
        self.set_tick(None);
        release(self.hwnd);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub(crate) fn invalidate_input(&mut self) {
        self.hovered = None;
        self.hits.clear();
        self.pressed = None;
        self.key_focus = None;
        self.selecting = false;
        release(self.hwnd);
    }

    fn set_tick(&mut self, tick: Option<u32>) {
        if self.tick != tick {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_PANEL);
                self.tick = tick.filter(|&ms| SetTimer(Some(self.hwnd), TIMER_PANEL, ms, None) != 0);
            }
        }
    }

    fn point(&self, x: i32, y: i32) -> (f32, f32) {
        let scale = dpi(self.hwnd) as f32 / 96.0;
        (x as f32 / scale, y as f32 / scale)
    }

    pub(crate) fn paint(&mut self, ctx: &Ctx<'_>, text: &TextCache, theme: &Theme, panel: &mut dyn Panel) -> Result<()> {
        let mut r = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut r)? };
        let iconic = unsafe { IsIconic(self.hwnd) }.as_bool();
        // On re-opening a hidden iconic HWND, redraw the retained surface from
        // the current model BEFORE restore: the Notch may have edited the note.
        // A presented minimized app normally skips painting, except when
        // its actual palette changed. Recolour the retained surface without
        // dispatching native restore, moving the window, enabling a tick or
        // publishing new hit geometry for an inaccessible client.
        let preparing_iconic = iconic && self.is_open() && !unsafe { IsWindowVisible(self.hwnd) }.as_bool();
        let recoloring_iconic=iconic && self.is_open() && !preparing_iconic
            && self.surface.is_some()
            && self.frame_style.as_ref().is_some_and(|(previous,_)|previous!=theme);
        let (w, h) = if preparing_iconic || recoloring_iconic {
            self.surface.as_ref().map(|(_, w, h)| (*w, *h)).filter(|(w,h)| *w > 0 && *h > 0)
                .ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?
        } else {
            (r.right - r.left, r.bottom - r.top)
        };
        if w <= 0 || h <= 0 || (iconic && !preparing_iconic && !recoloring_iconic) {
            self.set_tick(None);
            return Ok(());
        }
        // Preserve the exact retained frame scale while minimized; a real
        // restored client/DPI change is handled by normal Layout paint.
        let scale = if recoloring_iconic { self.frame_style.as_ref().unwrap().1 } else { dpi(self.hwnd) as f32 / 96.0 };
        let area = RectF { x: 0.0, y: 0.0, w: w as f32 / scale, h: h as f32 / scale };
        let fresh = self.surface.as_ref().is_none_or(|(_, old_w, old_h)| (*old_w, *old_h) != (w, h));
        let surface = if fresh { ctx.dev.create_surface(w as f32, h as f32)? } else { self.surface.as_ref().unwrap().0.clone() };
        let mut hits = Vec::new();
        draw_on(&surface, &ctx.dev.dwrite, text, theme, scale, |p| {
            let Rgba(r, g, b, _) = theme.tint;
            p.round_rect(area, 0.0, Rgba(r, g, b, 0xff));
            panel.draw_detached(p, area, &mut hits);
            // A calm inset edge on controls only. Leave editing and popup
            // whitespace untouched; keyboard focus is drawn above this cue.
            if let Some(action) = self.hovered.as_ref()
                && let Some(hit) = hits.iter().rev().find(|h| &h.action == action)
                && hit.rect.w >= 8.0 && hit.rect.h >= 8.0
            {
                let down = self.pressed.as_ref() == Some(action);
                let Rgba(r,g,b,_) = if down { theme.accent } else { theme.text };
                let rect = hit.rect.inset(if down { 2.0 } else { 1.0 });
                p.round_rect(rect, 5.0, Rgba(r,g,b, if down { 30 } else { 12 }));
                p.round_rect_stroke(rect, 5.0, if down { 1.8 } else { 1.0 }, Rgba(r,g,b, if down { 190 } else { 79 }));
            }
            if let Some(focus) = self.key_focus.as_ref().and_then(|a| hits.iter().find(|h| h.action == *a)) {
                p.round_rect_stroke(focus.rect.inset(1.0), 6.0, 2.0, theme.text);
            }
        })?;
        if fresh {
            // Present only after the new surface contains the entire frame.
            let brush = ctx.dev.compositor.CreateSurfaceBrushWithSurface(&surface)?;
            brush.SetStretch(CompositionStretch::None)?;
            brush.SetHorizontalAlignmentRatio(0.0)?;
            brush.SetVerticalAlignmentRatio(0.0)?;
            self.sprite.SetSize(Vector2 { x: w as f32, y: h as f32 })?;
            self.sprite.SetBrush(&brush)?;
            self.surface = Some((surface, w, h));
        }
        self.frame_style=Some((theme.clone(),scale));
        if recoloring_iconic {
            self.set_tick(None);
            return Ok(());
        }
        self.key_focus = self.key_focus.take().filter(|a| hits.iter().any(|h| h.action == *a));
        self.hovered = self.hovered.take().filter(|a| hits.iter().any(|h| h.action == *a));
        self.hits = hits;
        super::cursor::working(self.hwnd, panel.working());
        self.set_tick(panel.tick_ms());
        Ok(())
    }

    fn char(&mut self, unit: u16) -> Option<char> {
        if (0xd800..=0xdbff).contains(&unit) {
            self.half = Some(unit);
            None
        } else if let Some(high) = self.half.take() {
            if (0xdc00..=0xdfff).contains(&unit) { char::decode_utf16([high, unit]).next()?.ok() } else { char::from_u32(u32::from(unit)) }
        } else {
            char::from_u32(u32::from(unit))
        }
    }

    fn key(&mut self, key: u16, shift: bool, ctrl: bool, repeat: bool, panel: &mut dyn Panel, ctx: &mut Ctx<'_>) -> bool {
        self.suppress_char = None;
        if ctrl && !shift && (key == b'F' as u16 || key == b'N' as u16) {
            use crate::notes::panel::NoteAction;
            use crate::todo::panel::TodoAction;
            let action = match (self.dispatch.kind, key == b'F' as u16) {
                (DetachedApp::Notes, true) => Action::Note(NoteAction::Search),
                (DetachedApp::Notes, false) => Action::Note(NoteAction::New),
                (DetachedApp::Todo, true) => Action::Todo(TodoAction::Search),
                (DetachedApp::Todo, false) => Action::Todo(TodoAction::Write),
            };
            self.suppress_char = Some(key - 64);
            if repeat || !self.hits.iter().any(|h| h.action == action) { return false; }
            self.key_focus = None;
            self.hovered = None;
            return panel.on_action(&action, ctx);
        }
        if key == VK_TAB.0 && !ctrl {
            self.suppress_char = Some(u16::from(b'\t'));
            let had_transient = panel.has_transient_input();
            panel.on_detached_focus_lost();
            // The slash menu uses the editor's arrow/Enter handling. The
            // cached hits may still include it until we repaint after Tab.
            use crate::notes::panel::NoteAction::{SlashPopup, SlashSelect};
            let choices = self.hits.iter().filter(|h| !matches!(h.action, Action::Note(SlashPopup | SlashSelect { .. }))).collect::<Vec<_>>();
            let current = self.key_focus.as_ref().and_then(|a| choices.iter().position(|h| h.action == *a));
            self.hovered = None;
            self.key_focus = focus_index(current, choices.len(), shift).map(|which| choices[which].action.clone());
            return self.key_focus.is_some() || (had_transient && !panel.has_transient_input());
        }
        if key == VK_ESCAPE.0 && self.key_focus.take().is_some() {
            self.suppress_char = Some(27);
            return true;
        }
        if !ctrl
            && (key == VK_RETURN.0 || key == VK_SPACE.0)
            && let Some(action) = self.key_focus.clone()
        {
            self.suppress_char = Some(if key == VK_RETURN.0 { u16::from(b'\r') } else { u16::from(b' ') });
            if !repeat && self.hits.iter().any(|h| h.action == action) {
                panel.on_action(&action, ctx);
                // The editor can take keyboard ownership from its focus
                // target or a command such as creating a blank note.
                if panel.holds_open() {
                    self.key_focus = None;
                }
            }
            return true;
        }
        panel.on_key_with_modifiers(VIRTUAL_KEY(key), shift, ctrl, ctx)
    }

    /// Just this surface's input state. The model remains the App's panel.
    /// Returns true when repainting (Close is handled by the App first).
    pub(crate) fn input(&mut self, msg: Input, panel: &mut dyn Panel, ctx: &mut Ctx<'_>) -> bool {
        match msg {
            Input::Layout => {
                self.dispatch.layout_posted.set(false);
                self.invalidate_input();
                true
            }
            Input::Observe => false,
            Input::Tick => true,
            Input::Close => false,
            Input::Down(x, y) => {
                let (x, y) = self.point(x, y);
                let had_focus = self.key_focus.take().is_some();
                self.pressed = hit_test(&self.hits, x, y).map(|hit| hit.action.clone());
                let hover = feedback_target(&self.hits, x, y);
                let hover_changed = self.hovered != hover;
                self.hovered = hover;
                let had_transient = panel.has_transient_input();
                self.selecting = panel.on_press(x, y, ctx);
                hover_changed || self.hovered.is_some() || had_focus || self.selecting || (had_transient && !panel.has_transient_input())
            }
            Input::Move => {
                self.dispatch.move_posted.set(false);
                let Some((x, y)) = self.dispatch.move_to.take() else { return self.hovered.take().is_some(); };
                let (x, y) = self.point(x, y);
                if self.selecting {
                    panel.on_press_move(x, y);
                    return true;
                }
                use super::cursor::{self, Target};
                cursor::hover(self.hwnd, match hit_test(&self.hits, x, y).map(|h| &h.action) {
                    Some(Action::Note(crate::notes::panel::NoteAction::FocusEdit | crate::notes::panel::NoteAction::Search)) |
                    Some(Action::Todo(crate::todo::panel::TodoAction::Write | crate::todo::panel::TodoAction::Search | crate::todo::panel::TodoAction::FocusEdit)) => Target::Text,
                    Some(a) if is_feedback_action(a) => Target::Button,
                    _ => Target::Arrow,
                });
                let next = feedback_target(&self.hits, x, y).filter(|h| self.pressed.as_ref().is_none_or(|p| p == h));
                if next == self.hovered { return false; }
                self.hovered = next;
                true
            }
            Input::Up(x, y) => {
                let (x, y) = self.point(x, y);
                let pressed = self.pressed.take();
                let had_contact = self.hovered.is_some() || pressed.as_ref().is_some_and(is_feedback_action);
                self.hovered = feedback_target(&self.hits, x, y);
                if std::mem::take(&mut self.selecting) {
                    panel.on_press_move(x, y);
                    true
                } else {
                    pressed.is_some_and(|a| hit_test(&self.hits, x, y).is_some_and(|h| h.action == a) && panel.on_action(&a, ctx)) || had_contact
                }
            }
            Input::Cancel => {
                self.selecting = false;
                if self.pressed.take().is_some() {
                    self.hovered = None;
                    true
                } else {
                    false // Capture released after ordinary Up: keep hover.
                }
            }
            Input::Blur => {
                self.hovered = None;
                self.selecting = false;
                self.pressed = None;
                self.half = None;
                self.key_focus = None;
                self.suppress_char = None;
                panel.on_text_composition(false);
                panel.on_detached_focus_lost();
                true
            }
            Input::Wheel(x, y, delta) => {
                let (x, y) = self.point(x, y);
                let clear = self.hovered.take().is_some() | self.pressed.take().is_some();
                panel.on_hover(x, y);
                panel.on_wheel(delta) || clear
            }
            Input::Key { key, shift, ctrl, repeat } => self.key(key, shift, ctrl, repeat, panel, ctx),
            Input::Char(unit, input) => self.suppress_char.take() != Some(unit) && self.char(unit).is_some_and(|c| panel.on_text_input(c, input, ctx)),
            Input::Composition(active) => {
                self.suppress_char = None;
                panel.on_text_composition(active)
            }
        }
    }
}

fn is_feedback_action(action: &Action) -> bool {
    use crate::notes::panel::NoteAction::{FocusEdit, Search, SlashPopup};
    matches!(action, Action::Note(n) if !matches!(n, FocusEdit | Search | SlashPopup))
        || matches!(action, Action::Todo(t) if !matches!(t, crate::todo::panel::TodoAction::Write | crate::todo::panel::TodoAction::Search | crate::todo::panel::TodoAction::FocusEdit))
}

fn feedback_target(hits: &[HitRegion], x: f32, y: f32) -> Option<Action> {
    hit_test(hits, x, y).filter(|h| is_feedback_action(&h.action)).map(|h| h.action.clone())
}

fn focus_index(current: Option<usize>, len: usize, backwards: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (current, backwards) {
        (None | Some(0), true) => len - 1,
        (Some(at), true) => at - 1,
        (None, false) => 0,
        (Some(at), false) => (at + 1) % len,
    })
}

impl Drop for Window {
    fn drop(&mut self) {
        if self.dispatch.kind.owned().compare_exchange(self.hwnd.0 as isize, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            self.dispatch.kind.presented().store(0, Ordering::Release);
            self.dispatch.kind.custom_motion().store(false, Ordering::Release);
            self.dispatch.kind.running().store(false, Ordering::Release);
        }
        self.dispatch.open.set(false);
        self.set_tick(None);
        release(self.hwnd);
        #[cfg(not(feature = "store"))]
        let _ = crate::platform::win_facts::set_window_app_id(self.hwnd, None);
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    #[test]
    fn notes_epoch_never_reuses_the_hidden_sentinel() {
        assert_eq!(next_epoch(1), 2);
        assert_eq!(next_epoch(u64::MAX), 1);
        assert!(open_generation(HWND::default()).is_none());
    }
}

#[cfg(test)]
mod tests;
