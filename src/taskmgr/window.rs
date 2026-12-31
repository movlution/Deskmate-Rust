//! Native Win32 + DirectComposition window host for the full Deskmate Task Manager.
//! Zero overhead when closed: closing hides the HWND and signals `App` to stop
//! the `FullSampler`.

use std::cell::Cell;
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Foundation::Numerics::Vector2;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{CompositionDrawingSurface, CompositionStretch, SpriteVisual};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

use super::ui::FullTaskMgr;
use crate::config::{Config, Rgba, Theme};
use crate::events::{AppEvent, EventSender};
use crate::i18n::tr;
use crate::layout::{RectF, RectI};
use crate::monitors::MonitorInfo;
use crate::platform::dwm;
use crate::render::device::RenderDevice;
use crate::ui::painter::{TextCache, draw_on};

pub(crate) const CLASS: PCWSTR = w!("DeskmateTaskManager");
const STYLE: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;
const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(WS_EX_APPWINDOW.0 | WS_EX_NOREDIRECTIONBITMAP.0);
const WANTED_DIP: (f32, f32) = (1080.0, 700.0);
const MIN_DIP: (f32, f32) = (760.0, 480.0);

static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Layout,
    Close,
    Minimized(bool),
    Click { x: i32, y: i32, right: bool, double: bool },
    Move(i32, i32),
    Leave,
    Wheel(i32, i32, i32),
    Key { key: u16, ctrl: bool, shift: bool },
    CtrlState(bool),
    Char(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub hwnd: isize,
    pub generation: u64,
    pub input: Input,
}

struct Dispatch {
    tx: EventSender,
    generation: Cell<u64>,
    open: Cell<bool>,
    layout_posted: Cell<bool>,
    tracking: Cell<bool>,
}

impl Dispatch {
    fn send(&self, hwnd: HWND, input: Input) {
        if self.open.get() {
            self.tx.send(AppEvent::TaskMgrWindow(Event { hwnd: hwnd.0 as isize, generation: self.generation.get(), input }));
        }
    }

    fn layout(&self, hwnd: HWND) {
        if self.open.get() && !self.layout_posted.replace(true) {
            self.send(hwnd, Input::Layout);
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
            hIcon: LoadIconW(Some(module.into()), PCWSTR(1 as _)).unwrap_or_default(),
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

fn work_area(monitor: HMONITOR) -> Option<RectI> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool().then_some(RectI {
        left: info.rcWork.left,
        top: info.rcWork.top,
        right: info.rcWork.right,
        bottom: info.rcWork.bottom,
    })
}

fn frame_size(dip: (f32, f32), dpi: u32) -> (i32, i32) {
    let scale = dpi as f32 / 96.0;
    let mut r = RECT { left: 0, top: 0, right: (dip.0 * scale).round() as i32, bottom: (dip.1 * scale).round() as i32 };
    let _ = unsafe { AdjustWindowRectExForDpi(&mut r, STYLE, false, EX_STYLE, dpi) };
    (r.right - r.left, r.bottom - r.top)
}

fn start_rect(monitor: &MonitorInfo) -> RectI {
    let rc = RECT { left: monitor.rect.left, top: monitor.rect.top, right: monitor.rect.right, bottom: monitor.rect.bottom };
    let work = work_area(unsafe { MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST) }).unwrap_or(monitor.rect);
    let (w, h) = frame_size(WANTED_DIP, (monitor.scale * 96.0).round().max(96.0) as u32);
    let w = w.min(work.width().max(1));
    let h = h.min(work.height().max(1));
    let x = work.left + (work.width() - w) / 2;
    let y = work.top + (work.height() - h) / 2;
    RectI { left: x, top: y, right: x + w, bottom: y + h }
}

fn dpi(hwnd: HWND) -> u32 {
    let d = unsafe { GetDpiForWindow(hwnd) };
    if d == 0 { 96 } else { d }
}

fn mouse_xy(lp: LPARAM) -> (i32, i32) {
    (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32)
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if crate::window::cursor::handle(hwnd, msg, wp, lp) {
        return LRESULT(1);
    }
    if msg == WM_NCCREATE && lp.0 != 0 {
        let cs = unsafe { &*(lp.0 as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize) };
    } else if msg == WM_NCDESTROY {
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let route = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Dispatch).as_ref() };
    match msg {
        WM_GETMINMAXINFO if lp.0 != 0 => {
            let (w, h) = frame_size(MIN_DIP, dpi(hwnd));
            let mmi = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
            mmi.ptMinTrackSize = POINT { x: w, y: h };
            return LRESULT(0);
        }
        WM_DPICHANGED if lp.0 != 0 => {
            let r = unsafe { *(lp.0 as *const RECT) };
            let _ = unsafe { SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE) };
            if let Some(d) = route {
                d.layout(hwnd);
            }
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => {
            if let Some(d) = route.filter(|d| d.open.get()) {
                d.layout(hwnd);
            }
            return LRESULT(0);
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    if let Some(d) = route {
        match msg {
            WM_CLOSE => d.send(hwnd, Input::Close),
            WM_SIZE => {
                if wp.0 as u32 == SIZE_MINIMIZED {
                    d.send(hwnd, Input::Minimized(true));
                } else {
                    d.send(hwnd, Input::Minimized(false));
                    d.layout(hwnd);
                }
            }
            WM_THEMECHANGED => d.layout(hwnd),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = mouse_xy(lp);
                d.send(hwnd, Input::Click { x, y, right: false, double: msg == WM_LBUTTONDBLCLK });
            }
            WM_RBUTTONUP => {
                let (x, y) = mouse_xy(lp);
                d.send(hwnd, Input::Click { x, y, right: true, double: false });
            }
            WM_MOUSEMOVE if d.open.get() => {
                if !d.tracking.get() {
                    let mut tr = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    d.tracking.set(unsafe { TrackMouseEvent(&mut tr) }.is_ok());
                }
                let (x, y) = mouse_xy(lp);
                d.send(hwnd, Input::Move(x, y));
            }
            0x02A3 => {
                d.tracking.set(false);
                d.send(hwnd, Input::Leave);
            }
            WM_KILLFOCUS => d.send(hwnd, Input::CtrlState(false)),
            WM_MOUSEWHEEL => {
                let (sx, sy) = mouse_xy(lp);
                let mut pt = POINT { x: sx, y: sy };
                if unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt) }.as_bool() {
                    d.send(hwnd, Input::Wheel(pt.x, pt.y, (wp.0 >> 16) as i16 as i32));
                }
            }
            WM_KEYDOWN => {
                let key = wp.0 as u16;
                let ctrl = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) < 0 };
                let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 };
                if key == VK_CONTROL.0 {
                    d.send(hwnd, Input::CtrlState(true));
                }
                d.send(hwnd, Input::Key { key, ctrl, shift });
            }
            WM_KEYUP if wp.0 as u16 == VK_CONTROL.0 => d.send(hwnd, Input::CtrlState(false)),
            WM_CHAR | WM_IME_CHAR => d.send(hwnd, Input::Char(wp.0 as u16)),
            _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

pub struct TaskMgrWindow {
    pub hwnd: HWND,
    dispatch: Box<Dispatch>,
    _target: DesktopWindowTarget,
    sprite: SpriteVisual,
    surface: Option<(CompositionDrawingSurface, i32, i32)>,
    pub ui: FullTaskMgr,
    half: Option<u16>,
    topmost: bool,
}

impl TaskMgrWindow {
    pub fn create(dev: &RenderDevice, monitor: &MonitorInfo, tx: EventSender) -> Result<Self> {
        register();
        let dispatch = Box::new(Dispatch { tx, generation: Cell::new(0), open: Cell::new(false), layout_posted: Cell::new(false), tracking: Cell::new(false) });
        let r = start_rect(monitor);
        let hwnd = unsafe {
            let module = GetModuleHandleW(None)?;
            CreateWindowExW(
                EX_STYLE,
                CLASS,
                &HSTRING::from(tr("Task Manager")),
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
        dwm::enable_window_backdrop(hwnd);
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
                Ok(Self { hwnd, dispatch, _target: target, sprite, surface: None, ui: FullTaskMgr::new(), half: None, topmost: false })
            }
            Err(e) => {
                let _ = unsafe { DestroyWindow(hwnd) };
                Err(e)
            }
        }
    }

    pub fn is_open(&self) -> bool {
        self.dispatch.open.get()
    }

    pub fn accepts(&self, e: Event) -> bool {
        self.is_open() && self.hwnd.0 as isize == e.hwnd && self.dispatch.generation.get() == e.generation
    }

    pub fn open(&mut self, cfg: &Config, tx: EventSender) {
        if !self.is_open() {
            let epoch = NEXT_EPOCH.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.wrapping_add(1).max(1))).unwrap_or(1);
            self.dispatch.generation.set(epoch);
            self.dispatch.open.set(true);
            let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(tr("Task Manager"))) };
            self.ui.open(cfg, tx);
        }
        self.set_always_on_top(cfg.taskmgr.always_on_top);
    }

    pub fn is_foreground_visible(&self) -> bool {
        self.is_open()
            && unsafe {
                IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() && GetForegroundWindow() == self.hwnd
            }
    }

    pub fn show(&self) {
        crate::platform::win_facts::focus_own_window(self.hwnd, self.topmost);
    }

    pub fn hide(&mut self) {
        self.dispatch.open.set(false);
        self.dispatch.tracking.set(false);
        self.dispatch.layout_posted.set(false);
        self.half = None;
        self.ui.close();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub fn set_always_on_top(&mut self, on: bool) {
        if self.topmost == on {
            return;
        }
        self.topmost = on;
        let z = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
        let _ = unsafe { SetWindowPos(self.hwnd, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
    }

    pub fn paint(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<()> {
        let mut r = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut r)? };
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 || unsafe { IsIconic(self.hwnd) }.as_bool() {
            return Ok(());
        }
        let scale = dpi(self.hwnd) as f32 / 96.0;
        let area = RectF { x: 0.0, y: 0.0, w: w as f32 / scale, h: h as f32 / scale };
        let fresh = self.surface.as_ref().is_none_or(|(_, ow, oh)| (*ow, *oh) != (w, h));
        let surface = if fresh { dev.create_surface(w as f32, h as f32)? } else { self.surface.as_ref().unwrap().0.clone() };
        draw_on(&surface, &dev.dwrite, text, theme, scale, |p| {
            let Rgba(cr, cg, cb, _) = theme.tint;
            p.round_rect(area, 0.0, Rgba(cr, cg, cb, 0xFF));
            self.ui.draw(p, area);
        })?;
        if fresh {
            let brush = dev.compositor.CreateSurfaceBrushWithSurface(&surface)?;
            brush.SetStretch(CompositionStretch::None)?;
            brush.SetHorizontalAlignmentRatio(0.0)?;
            brush.SetVerticalAlignmentRatio(0.0)?;
            self.sprite.SetSize(Vector2 { x: w as f32, y: h as f32 })?;
            self.sprite.SetBrush(&brush)?;
            self.surface = Some((surface, w, h));
        }
        crate::window::cursor::working(self.hwnd, self.ui.working());
        Ok(())
    }

    pub fn handle_input(&mut self, input: Input) -> bool {
        let scale = dpi(self.hwnd) as f32 / 96.0;
        match input {
            Input::Layout => {
                self.dispatch.layout_posted.set(false);
                true
            }
            Input::Close => false,
            Input::Minimized(m) => {
                self.ui.set_minimized(m);
                false
            }
            Input::Click { x, y, right, double } => self.ui.on_click(x as f32 / scale, y as f32 / scale, right, double),
            Input::Move(x, y) => {
                let changed = self.ui.on_move(x as f32 / scale, y as f32 / scale);
                crate::window::cursor::hover(self.hwnd, self.ui.cursor_target());
                changed
            }
            Input::Leave => {
                crate::window::cursor::hover(self.hwnd, crate::window::cursor::Target::Arrow);
                self.ui.on_leave()
            }
            Input::Wheel(x, y, delta) => self.ui.on_wheel(x as f32 / scale, y as f32 / scale, delta),
            Input::Key { key, ctrl, shift } => self.ui.on_key(VIRTUAL_KEY(key), ctrl, shift),
            Input::CtrlState(held) => self.ui.set_ctrl_held(held),
            Input::Char(unit) => {
                if (0xD800..=0xDBFF).contains(&unit) {
                    self.half = Some(unit);
                    return false;
                }
                let ch = if let Some(hi) = self.half.take() {
                    if (0xDC00..=0xDFFF).contains(&unit) { char::decode_utf16([hi, unit]).next().and_then(std::result::Result::ok) } else { char::from_u32(u32::from(unit)) }
                } else {
                    char::from_u32(u32::from(unit))
                };
                ch.is_some_and(|c| self.ui.on_char(c))
            }
        }
    }
}

impl Drop for TaskMgrWindow {
    fn drop(&mut self) {
        self.ui.close();
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn taskmgr_window_timer_ids_are_distinct() {
        let ids = [crate::window::cursor::TIMER];
        let unique: std::collections::HashSet<usize> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len());
        assert!(ids.iter().all(|&id| id != 0));
    }
}
