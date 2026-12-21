//! Detached Notes surface. Win32 owns the caption and window states; the
//! App owns the one Notes panel, its document and its saver.
use std::cell::Cell;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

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
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetKeyState, ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_SPACE, VK_TAB};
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
static OWNED: AtomicIsize = AtomicIsize::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);

pub(crate) fn owns(hwnd: HWND) -> bool {
    !hwnd.is_invalid() && OWNED.load(Ordering::Acquire) == hwnd.0 as isize
}
pub(crate) fn running() -> bool {
    RUNNING.load(Ordering::Acquire)
}

pub(crate) fn dock_icon(dev: &RenderDevice) -> Result<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1> {
    unsafe {
        let module = GetModuleHandleW(None)?;
        let icon = HICON(LoadImageW(Some(module.into()), NOTES_ICON, IMAGE_ICON, 64, 64, LR_DEFAULTCOLOR)?.0);
        let bitmap = crate::render::image::icon_bitmap(dev, icon, 64);
        let _ = DestroyIcon(icon);
        bitmap
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    Layout,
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
    generation: Cell<u64>,
    open: Cell<bool>,
    layout_posted: Cell<bool>,
    move_posted: Cell<bool>,
    move_to: Cell<Option<(i32, i32)>>,
}

impl Dispatch {
    fn send(&self, hwnd: HWND, input: Input) {
        if self.open.get() {
            self.tx.send(AppEvent::NotesWindow(Event { hwnd: hwnd.0 as isize, generation: self.generation.get(), input }));
        }
    }

    fn layout(&self, hwnd: HWND) {
        if self.open.get() && !self.layout_posted.replace(true) {
            self.send(hwnd, Input::Layout);
        }
    }

    fn motion(&self, hwnd: HWND, x: i32, y: i32) {
        if self.open.get() {
            self.move_to.set(Some((x, y)));
            if !self.move_posted.replace(true) {
                self.send(hwnd, Input::Move);
            }
        }
    }
}

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(Some(module.into()), NOTES_ICON).unwrap_or_default(),
            hIconSm: LoadImageW(Some(module.into()), NOTES_ICON, IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_SHARED)
                .map(|h| HICON(h.0))
                .unwrap_or_default(),
            lpfnWndProc: Some(proc),
            lpszClassName: CLASS,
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
            WM_MOUSEMOVE if unsafe { GetCapture() } == hwnd => {
                let (x, y) = mouse(lp);
                d.motion(hwnd, x, y);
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
    hits: Vec<HitRegion>,
    pressed: Option<Action>,
    key_focus: Option<Action>,
    suppress_char: Option<u16>,
    selecting: bool,
    half: Option<u16>,
    tick: Option<u32>,
    monitor: String,
}

impl Window {
    pub(crate) fn create(dev: &RenderDevice, monitor: &MonitorInfo, tx: EventSender) -> Result<Self> {
        register();
        let dispatch =
            Box::new(Dispatch { tx, generation: Cell::new(0), open: Cell::new(false), layout_posted: Cell::new(false), move_posted: Cell::new(false), move_to: Cell::new(None) });
        let r = start_rect(monitor);
        let hwnd = unsafe {
            let module = GetModuleHandleW(None)?;
            CreateWindowExW(
                EX_STYLE,
                CLASS,
                &HSTRING::from(tr("Notes")),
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
                OWNED.store(hwnd.0 as isize, Ordering::Release);
                Ok(Self {
                    hwnd,
                    dispatch,
                    _target: target,
                    sprite,
                    surface: None,
                    hits: Vec::new(),
                    pressed: None,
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

    pub(crate) fn is_open(&self) -> bool {
        self.dispatch.open.get()
    }

    pub(crate) fn accepts(&self, event: Event) -> bool {
        self.is_open() && self.hwnd.0 as isize == event.hwnd && self.dispatch.generation.get() == event.generation
    }

    /// Begins an ownership generation before any show-induced message.
    pub(crate) fn prepare(&mut self, monitor: &MonitorInfo) {
        if !self.is_open() {
            self.dispatch.generation.set(self.dispatch.generation.get().wrapping_add(1));
            self.dispatch.open.set(true);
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
            // Explicit Dock/Notch user action only; never inject input or
            // take foreground by making the window topmost.
            let _ = SetForegroundWindow(self.hwnd);
            RUNNING.store(IsWindowVisible(self.hwnd).as_bool(), Ordering::Release);
        }
    }

    pub(crate) fn hide(&mut self) {
        RUNNING.store(false, Ordering::Release);
        self.dispatch.open.set(false);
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
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w <= 0 || h <= 0 || unsafe { IsIconic(self.hwnd) }.as_bool() {
            self.set_tick(None);
            return Ok(());
        }
        let scale = dpi(self.hwnd) as f32 / 96.0;
        let area = RectF { x: 0.0, y: 0.0, w: w as f32 / scale, h: h as f32 / scale };
        let fresh = self.surface.as_ref().is_none_or(|(_, old_w, old_h)| (*old_w, *old_h) != (w, h));
        let surface = if fresh { ctx.dev.create_surface(w as f32, h as f32)? } else { self.surface.as_ref().unwrap().0.clone() };
        let mut hits = Vec::new();
        draw_on(&surface, &ctx.dev.dwrite, text, theme, scale, |p| {
            let Rgba(r, g, b, _) = theme.tint;
            p.round_rect(area, 0.0, Rgba(r, g, b, 0xff));
            panel.draw_detached(p, area, &mut hits);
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
        self.key_focus = self.key_focus.take().filter(|a| hits.iter().any(|h| h.action == *a));
        self.hits = hits;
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
        if key == VK_TAB.0 && !ctrl {
            self.suppress_char = Some(u16::from(b'\t'));
            let had_transient = panel.has_transient_input();
            panel.on_detached_focus_lost();
            // The slash menu uses the editor's arrow/Enter handling. The
            // cached hits may still include it until we repaint after Tab.
            use crate::notes::panel::NoteAction::{SlashPopup, SlashSelect};
            let choices = self.hits.iter().filter(|h| !matches!(h.action, Action::Note(SlashPopup | SlashSelect { .. }))).collect::<Vec<_>>();
            let current = self.key_focus.as_ref().and_then(|a| choices.iter().position(|h| h.action == *a));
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
            Input::Tick => true,
            Input::Close => false,
            Input::Down(x, y) => {
                let (x, y) = self.point(x, y);
                let had_focus = self.key_focus.take().is_some();
                self.pressed = hit_test(&self.hits, x, y).map(|hit| hit.action.clone());
                let had_transient = panel.has_transient_input();
                self.selecting = panel.on_press(x, y, ctx);
                had_focus || self.selecting || (had_transient && !panel.has_transient_input())
            }
            Input::Move => {
                self.dispatch.move_posted.set(false);
                if self.selecting
                    && let Some((x, y)) = self.dispatch.move_to.take()
                {
                    let (x, y) = self.point(x, y);
                    panel.on_press_move(x, y);
                    return true;
                }
                false
            }
            Input::Up(x, y) => {
                let (x, y) = self.point(x, y);
                let pressed = self.pressed.take();
                if std::mem::take(&mut self.selecting) {
                    panel.on_press_move(x, y);
                    true
                } else {
                    pressed.is_some_and(|a| hit_test(&self.hits, x, y).is_some_and(|h| h.action == a) && panel.on_action(&a, ctx))
                }
            }
            Input::Cancel => {
                self.selecting = false;
                self.pressed = None;
                false
            }
            Input::Blur => {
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
                panel.on_hover(x, y);
                panel.on_wheel(delta)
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
        if OWNED.compare_exchange(self.hwnd.0 as isize, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            RUNNING.store(false, Ordering::Release);
        }
        self.dispatch.open.set(false);
        self.set_tick(None);
        release(self.hwnd);
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

#[cfg(test)]
mod tests;
