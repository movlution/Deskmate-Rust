//! The preview's window: glass in the middle of the screen, never taking
//! the keyboard.

use std::sync::Once;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, HWND_TOPMOST, IDC_ARROW, LoadCursorW, MA_NOACTIVATE, PostMessageW,
    RegisterClassExW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEWHEEL, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WINDOW_LONG_PTR_INDEX, WM_CANCELMODE, WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_MOUSEMOVE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, Result, w};

use super::Signal;
use super::content::{Body, Loaded, Item, FOLDER_ROWS};
use crate::config::{Backdrop,Rgba, Theme};
use crate::events::WM_APP_PREVIEW;
use crate::layout::RectF;
use crate::log;
use crate::monitors::{self, MonitorInfo};
use crate::render::device::RenderDevice;
use crate::render::image::upload_pbgra;
use crate::render::island::IslandVisual;
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on, draw_part};

const CLASS: PCWSTR = w!("DeskmatePreview");

/// Sizes in DIP.
const RADIUS: f32 = 18.0;
const HEAD: f32 = 52.0;
const PAD: f32 = 12.0;
const BUTTON: f32 = 36.0;
/// A picture never gets more of the screen than this, nor less room than that.
const SHARE: f32 = 0.78;
const LEAST: (f32, f32) = (400.0, 180.0);
const TEXT_PAGE: (f32, f32) = (780.0, 620.0);
const ICON_PAGE: (f32, f32) = (400.0, 190.0);
const ICON: f32 = 128.0;
const LINE_H: f32 = 18.0;
const TEXT: f32 = 13.0;
/// How far one notch of the wheel goes.
const WHEEL_LINES: i32 = 3;
const DENSE: u8 = 0xF6;
const TAB: &str = "    ";

const ROW_H: f32 = 24.0;
const GLYPH_FOLDER: char = '\u{E8B7}';
const GLYPH_FILE: char = '\u{E7C3}';
const GLYPH_BACK: char = '\u{E72B}';
const GLYPH_OPEN: char = '\u{E8A7}';
const GLYPH_CLOSE: char = '\u{E711}';

/// The body's size (DIP) for a file on a screen of `screen` DIP.
fn body_size(body: &Body, screen: (f32, f32), scale: f32) -> (f32, f32) {
    let most = (screen.0 * SHARE, screen.1 * SHARE - HEAD);
    match body {
        Body::Picture(p) => {
            let own = (p.size.0.max(1) as f32 / scale, p.size.1.max(1) as f32 / scale);
            let k = (most.0 / own.0).min(most.1 / own.1).min(1.0);
            ((own.0 * k).round(), (own.1 * k).round())
        }
        Body::Folder(_) => (480f32.min(most.0), 520f32.min(most.1)),
        Body::Text(_) => (TEXT_PAGE.0.min(most.0), TEXT_PAGE.1.min(most.1)),
        Body::Icon(_) => ICON_PAGE,
    }
}

/// `text` in lines of at most `cols` characters.
fn lines(text: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(8);
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.replace('\t', TAB);
        let chars: Vec<char> = line.chars().filter(|c| !c.is_control()).collect();
        if chars.is_empty() {
            out.push(String::new());
        }
        out.extend(chars.chunks(cols).map(|c| c.iter().collect::<String>()));
    }
    out
}

/// The theme with a thicker tint: what is behind must not show through the
/// words of a text.
fn dense(theme: &Theme) -> Theme {
    let t = theme.tint;
    Theme { tint: Rgba(t.0, t.1, t.2, t.3.max(DENSE)), ..theme.clone() }
}

fn effective_blur(theme:&Theme,available:bool)->bool {
    theme.backdrop==Backdrop::Glass&&available
}
fn preview_blurs(theme:&Theme)->bool {
    effective_blur(theme,theme.backdrop==Backdrop::Glass&&crate::render::blur_available())
}

/// The header's buttons for a window `w` DIP wide: open, close.
fn buttons(w: f32) -> [RectF; 2] {
    let y = (HEAD - BUTTON) / 2.0;
    let close = RectF { x: w - PAD - BUTTON + 4.0, y, w: BUTTON, h: BUTTON };
    [RectF { x: close.x - BUTTON, ..close }, close]
}

// Small per-HWND value in extra window bytes. The window never takes keyboard focus;
// Explorer retains Space/Esc/Enter. No pointer to the owner or compositor in wndproc.
const POINTER_STATE: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(0);
const PRESENTATION: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(size_of::<isize>() as i32);

// A window may be reused for another file, or the system may recycle its HWND.
// A click belongs to the exact presentation it was released on, not just its window.
fn next_presentation() -> isize {
    static NEXT: AtomicIsize = AtomicIsize::new(1);
    loop {
        let id = NEXT.fetch_add(RANGE, Ordering::Relaxed);
        if id != 0 { return id; } // 0 is reserved for keyboard signals.
    }
}
// Each presentation owns a disjoint token range: 0 = header, +1 = Back, +2.. = item.
const RANGE: isize=2048;
const _: ()=assert!(FOLDER_ROWS+2 < RANGE as usize);
const ROW_TOP: WINDOW_LONG_PTR_INDEX=WINDOW_LONG_PTR_INDEX((2*size_of::<isize>()) as i32);
const ROW_COUNT: WINDOW_LONG_PTR_INDEX=WINDOW_LONG_PTR_INDEX((3*size_of::<isize>()) as i32);
const ROW_HELD: WINDOW_LONG_PTR_INDEX=WINDOW_LONG_PTR_INDEX((4*size_of::<isize>()) as i32);
const HAS_BACK: WINDOW_LONG_PTR_INDEX=WINDOW_LONG_PTR_INDEX((5*size_of::<isize>()) as i32);
pub(super) fn browse_offset(view:isize,ticket:isize)->Option<usize>{
    let offset=ticket.wrapping_sub(view) as usize;
    if view!=0 && (1..=FOLDER_ROWS+1).contains(&offset) {Some(offset-1)}else{None}
}
fn back_button()->RectF{RectF{x:PAD-4.0,y:(HEAD-BUTTON)/2.0,w:BUTTON,h:BUTTON}}
fn row_ticket(view:isize, client:(f32,f32), point:(f32,f32), top:usize, count:usize, back:bool)->isize {
    let (x,y)=point;
    if view==0{return 0}
    if back && back_button().contains(x,y){return view.wrapping_add(1)}
    let (w,h)=client;
    let list=RectF{x:2.0*PAD,y:HEAD+PAD,w:(w-4.0*PAD).max(0.0),h:(h-HEAD-3.0*PAD).max(0.0)};
    if !list.contains(x,y) || x>=list.x+list.w || y>=list.y+list.h {return 0}
    let row=((y-list.y)/ROW_H) as usize;
    let Some(index)=top.checked_add(row) else{return 0};
    if row >= (list.h/ROW_H) as usize || index >= count.min(FOLDER_ROWS){return 0}
    view.wrapping_add(2+index as isize)
}
const WM_MOUSELEAVE: u32 = 0x02A3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Button {
    #[default]
    None,
    Open,
    Close,
}

impl Button {
    fn decode(bits: isize) -> Self {
        match bits & 3 { 1 => Self::Open, 2 => Self::Close, _ => Self::None }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pointer {
    hot: Button,
    down: Button,
    tracking: bool,
}

impl Pointer {
    fn unpack(v: isize) -> Self {
        Self { hot: Button::decode(v), down: Button::decode(v >> 2), tracking: v & 16 != 0 }
    }

    fn bits(self) -> isize {
        self.hot as isize | ((self.down as isize) << 2) | ((self.tracking as isize) << 4)
    }

    fn spot(self) -> (Button, bool) {
        if self.down != Button::None && self.hot != self.down {
            (Button::None, false)
        } else {
            (self.hot, self.hot != Button::None && self.down == self.hot)
        }
    }

    fn release(&mut self, over: Button) -> Button {
        self.hot = over;
        let accept = self.down == over;
        self.down = Button::None;
        if accept { over } else { Button::None }
    }
}

fn button_at(w: f32, x: f32, y: f32) -> Button {
    let [open, close] = buttons(w);
    if open.contains(x, y) { Button::Open } else if close.contains(x, y) { Button::Close } else { Button::None }
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            cbWndExtra: (6 * size_of::<isize>()) as i32,
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

/// Clicks and the wheel go to the island's window, which owns everything.
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if crate::window::cursor::handle(hwnd, msg, wp, lp) {
        return LRESULT(1);
    }
    unsafe {
        let say = |s: Signal, l: isize| {
            let island = HWND(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut _);
            let _ = PostMessageW(Some(island), WM_APP_PREVIEW, WPARAM(s as usize), LPARAM(l));
        };
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSELEAVE | WM_CAPTURECHANGED | WM_CANCELMODE => {
                let old = Pointer::unpack(GetWindowLongPtrW(hwnd, POINTER_STATE));
                let mut state = old;
                let mut fire = Button::None;
                let mut browse=0isize;
                let mut held=GetWindowLongPtrW(hwnd,ROW_HELD);
                if matches!(msg, WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP) {
                    let mut r = Default::default();
                    let _ = GetClientRect(hwnd, &mut r);
                    let scale = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                    let (x, y) = ((lp.0 & 0xFFFF) as i16 as f32 / scale, ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / scale);
                    state.hot = button_at(r.right as f32 / scale, x, y);
                    if !state.tracking && x >= 0.0 && y >= 0.0 && x < r.right as f32 / scale && y < r.bottom as f32 / scale {
                        let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                        state.tracking = TrackMouseEvent(&mut t).is_ok();
                    }
                    let row=row_ticket(GetWindowLongPtrW(hwnd,PRESENTATION),
                        (r.right as f32/scale,r.bottom as f32/scale),(x,y),GetWindowLongPtrW(hwnd,ROW_TOP) as usize,
                        GetWindowLongPtrW(hwnd,ROW_COUNT) as usize,GetWindowLongPtrW(hwnd,HAS_BACK)!=0);
                    crate::window::cursor::hover(hwnd, crate::window::cursor::Target::button(row != 0 || state.hot != Button::None));
                    if msg==WM_LBUTTONDOWN {held=row;}
                    if msg==WM_LBUTTONUP {if row!=0 && held==row {browse=row;} held=0;}
                    if msg==WM_MOUSEMOVE && wp.0 & 1==0 {held=0;}
                    match msg {
                        WM_LBUTTONDOWN => state.down = state.hot,
                        WM_LBUTTONUP => fire = state.release(state.hot),
                        // A non-activating window may not retain capture outside its client.
                        WM_MOUSEMOVE if wp.0 & 1 == 0 => state.down = Button::None,
                        _ => {}
                    }
                } else if msg == WM_MOUSELEAVE {
                    state.tracking = false;
                    state.hot = Button::None;
                    if GetCapture() != hwnd { state.down = Button::None; held=0; }
                } else {
                    state.down = Button::None; held=0;
                }
                SetWindowLongPtrW(hwnd,ROW_HELD,held);
                if state != old { SetWindowLongPtrW(hwnd, POINTER_STATE, state.bits()); }
                if state.spot() != old.spot() { say(Signal::RedrawHeader, hwnd.0 as isize); }
                // Save state before changing capture: ReleaseCapture may synchronously re-enter.
                if msg == WM_LBUTTONDOWN && (state.down != Button::None || held!=0) { SetCapture(hwnd); }
                if matches!(msg, WM_LBUTTONUP | WM_CANCELMODE) && GetCapture() == hwnd { let _ = ReleaseCapture(); }
                if browse!=0 { say(Signal::Browse,browse); }
                if fire != Button::None {
                    let view = GetWindowLongPtrW(hwnd, PRESENTATION);
                    if view != 0 { say(if fire == Button::Open { Signal::Open } else { Signal::Close }, view); }
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                say(Signal::Wheel, ((wp.0 >> 16) & 0xFFFF) as i16 as isize);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

pub struct PreviewWindow {
    hwnd: HWND,
    visual: IslandVisual,
    // Last palette whose backdrop and complete content both succeeded.
    palette: Theme,
    backdrop_blurs:bool,
    file: Loaded,
    picture: Option<ID2D1Bitmap1>,
    lines: Vec<String>,
    /// The first line on view.
    top: usize,
    back: bool,
    size: (f32, f32),
    scale: f32,
}

impl PreviewWindow {
    pub fn open(file: Loaded, explorer: HWND, island: HWND, dev: &RenderDevice, text: &TextCache, theme: &Theme, pace:f32) -> Result<PreviewWindow> {
        register_class();
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = unsafe { CreateWindowExW(ex, CLASS, w!("Deskmate preview"), WS_POPUP, 0, 0, 16, 16, None, None, Some(GetModuleHandleW(None)?.into()), None)? };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, island.0 as isize);
            SetWindowLongPtrW(hwnd, PRESENTATION, next_presentation());
        }
        let _ = crate::platform::dwm::enable_host_backdrop(hwnd);
        let visual = IslandVisual::new(dev, hwnd).inspect_err(|_| unsafe {
            let _ = DestroyWindow(hwnd);
        })?;
        // From here on dropping it destroys the window.
        let mut w = PreviewWindow { hwnd, visual, palette:theme.clone(),backdrop_blurs:preview_blurs(theme), file, picture: None, lines: Vec::new(), top: 0, back:false, size: LEAST, scale: 1.0 };
        w.visual.set_pace(pace);
        w.visual.set_theme(&dense(theme))?;
        w.refresh(explorer, dev, text, theme)?;
        let middle = Vector2 { x: w.size.0 * w.scale / 2.0, y: w.size.1 * w.scale / 2.0 };
        if crate::window::motion::enabled() { w.visual.pop(middle, true)?; }
        else { w.visual.snap_pop(true)?; }
        Ok(w)
    }

    pub(super) fn working(&self, busy: bool) {
        crate::window::cursor::working(self.hwnd, busy);
    }

    pub(super) fn target_ids(&self) -> (isize, isize) {
        (self.hwnd.0 as isize, unsafe { GetWindowLongPtrW(self.hwnd, PRESENTATION) })
    }

    pub(super) fn redraw_header(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) {
        if &self.palette!=theme {
            // A palette change needs the backdrop and every content pixel,
            // not just the two header buttons on the previous theme.
            if let Err(e)=self.draw(dev,text,theme){log::debug(&format!("preview palette redraw failed: {e}"));}
            return;
        }
        // Repaint only two buttons; an image or long text preview is retained untouched.
        let w = self.size.0;
        let s = self.scale;
        let [open, close] = buttons(w);
        let part = RECT {
            left: (open.x * s).floor() as i32,
            top: (open.y * s).floor() as i32,
            right: ((close.x + close.w) * s).ceil() as i32,
            bottom: ((close.y + close.h) * s).ceil() as i32,
        };
        let spot = Pointer::unpack(unsafe { GetWindowLongPtrW(self.hwnd, POINTER_STATE) }).spot();
        if let Err(e) = draw_part(self.visual.content_surface(), part, &dev.dwrite, text, theme, s, |p| draw_buttons(p, open, close, theme, spot)) {
            log::debug(&format!("preview header redraw failed: {e}"));
        }
    }

    /// Change art on the same file presentation, with no reposition,
    /// native activation, reload, scroll reset or new input generation.
    pub(super) fn sync_visual_theme(&mut self,dev:&RenderDevice,text:&TextCache,theme:&Theme,pace:f32,settle:bool)->Result<()> {
        self.visual.set_pace(pace);
        if settle{self.visual.snap_pop(true)?;}
        if &self.palette!=theme{self.draw(dev,text,theme)?;}
        else {
            // Transparency effects is an OS preference, not a Theme
            // field. Rebind only the existing glass backdrop if it changed;
            // the retained file and content surface need no repaint.
            let blur=preview_blurs(theme);
            if self.backdrop_blurs!=blur{
                self.visual.set_theme(&dense(theme))?;
                self.backdrop_blurs=blur;
            }
        }
        Ok(())
    }

    pub fn file(&self) -> &Loaded {
        &self.file
    }

    /// Shows another file in the same window.
    pub fn show(&mut self, file: Loaded, back:bool, explorer: HWND, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<()> {
        // A gesture started on the previous file must not launch its replacement.
        unsafe {
            SetWindowLongPtrW(self.hwnd, PRESENTATION, next_presentation());
            SetWindowLongPtrW(self.hwnd,ROW_HELD,0);
            let mut pointer = Pointer::unpack(GetWindowLongPtrW(self.hwnd, POINTER_STATE));
            pointer.down = Button::None;
            SetWindowLongPtrW(self.hwnd, POINTER_STATE, pointer.bits());
            if GetCapture() == self.hwnd { let _ = ReleaseCapture(); }
        }
        self.back=back;
        self.file = file;
        self.refresh(explorer, dev, text, theme)
    }

    fn refresh(&mut self, explorer: HWND, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<()> {
        let mon: MonitorInfo = monitors::info_for(unsafe { MonitorFromWindow(explorer, MONITOR_DEFAULTTONEAREST) }).ok_or_else(windows::core::Error::empty)?;
        let s = mon.scale;
        self.scale = s;
        let (bw, bh) = body_size(&self.file.body, (mon.rect.width() as f32 / s, mon.rect.height() as f32 / s), s);
        self.size = (bw.max(LEAST.0) + 2.0 * PAD, bh.max(LEAST.1) + HEAD + PAD);
        self.picture = match &self.file.body {
            Body::Picture(p) | Body::Icon(Some(p)) => Some(upload_pbgra(dev, p.size.0, p.size.1, &p.data)?),
            Body::Text(_) | Body::Icon(None) | Body::Folder(_) => None,
        };
        self.top = 0;
        unsafe {
            SetWindowLongPtrW(self.hwnd,ROW_TOP,0);
            SetWindowLongPtrW(self.hwnd,ROW_COUNT,match &self.file.body { Body::Folder(items)=>items.len() as isize,_=>0 });
            SetWindowLongPtrW(self.hwnd,HAS_BACK,self.back as isize);
        }
        self.lines = Vec::new();
        let (w, h) = ((self.size.0 * s).round(), (self.size.1 * s).round());
        self.visual.resize_content(dev, w, h)?;
        self.visual.set_shape(Vector2 { x: w, y: h }, Vector2 { x: 0.0, y: 0.0 }, RADIUS * s, None, 0.0, false)?;
        self.draw(dev, text, theme)?;
        let (x, y) = (mon.rect.left + (mon.rect.width() - w as i32) / 2, mon.rect.top + (mon.rect.height() - h as i32) / 2);
        unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w as i32, h as i32, SWP_NOACTIVATE | SWP_SHOWWINDOW) }
    }

    pub(super) fn folder_path(&self,index:usize)->Option<String>{
        let Body::Folder(items)=&self.file.body else{return None};
        let name=&items.get(index)?.name;
        let child=std::path::Path::new(name);
        if !matches!((child.components().next(),child.components().count()),(Some(std::path::Component::Normal(_)),1)) {return None}
        std::path::Path::new(&self.file.path).join(child).to_str().map(str::to_owned)
    }

    fn body_rect(&self) -> RectF {
        RectF { x: PAD, y: HEAD, w: self.size.0 - 2.0 * PAD, h: self.size.1 - HEAD - PAD }
    }

    /// Lines of text that fit.
    fn page(&self) -> usize {
        ((self.body_rect().h - 2.0 * PAD) / if matches!(self.file.body,Body::Folder(_)){ROW_H}else{LINE_H}).floor().max(1.0) as usize
    }

    pub fn scroll(&mut self, delta: i32, dev: &RenderDevice, text: &TextCache, theme: &Theme) {
        let by = -(delta.signum() * WHEEL_LINES * (delta.abs() / 120).max(1));
        let count=match &self.file.body {Body::Folder(items)=>items.len(), _=>self.lines.len()};
        let last = count.saturating_sub(self.page());
        let top = self.top.saturating_add_signed(by as isize).min(last);
        if top == self.top {
            if &self.palette!=theme {
                if let Err(e)=self.draw(dev,text,theme){log::debug(&format!("preview palette redraw failed: {e}"));}
            }
            return;
        }
        self.top = top;
        unsafe {SetWindowLongPtrW(self.hwnd,ROW_TOP,top as isize);SetWindowLongPtrW(self.hwnd,ROW_HELD,0);}
        if let Err(e) = self.draw(dev, text, theme) {
            log::debug(&format!("preview redraw failed: {e}"));
        }
    }

    fn draw(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<()> {
        if &self.palette!=theme{
            let blur=preview_blurs(theme);
            self.visual.set_theme(&dense(theme))?;
            self.backdrop_blurs=blur;
        }
        let spot = Pointer::unpack(unsafe { GetWindowLongPtrW(self.hwnd, POINTER_STATE) }).spot();
        let body = self.body_rect();
        let mono = TextStyle { size: TEXT, color: theme.text, mono: true, ..TextStyle::default() };
        let (page, top, back) = (self.page(), self.top, self.back);
        let PreviewWindow { visual, file, picture, lines: shown, size, scale, .. } = self;
        draw_on(visual.content_surface(), &dev.dwrite, text, theme, *scale, |p| {
            draw_head(p, size.0, file, theme, spot,back);
            match (&file.body, &*picture) {
                (Body::Picture(px), Some(bmp)) => p.image(bmp, fitted(px.size, body, *scale), 10.0),
                (Body::Icon(_), Some(bmp)) => p.scaled_image(bmp, RectF { x: body.x + (body.w - ICON) / 2.0, y: body.y + (body.h - ICON) / 2.0, w: ICON, h: ICON }),
                (Body::Folder(items),_)=> draw_folder(p,body,items.iter().skip(top).take(page),theme),
                (Body::Text(t), _) => {
                    p.round_rect(body, 10.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x0E));
                    let inner = body.inset(PAD);
                    if shown.is_empty() {
                        let one = p.text_width("0000000000", &mono) / 10.0;
                        *shown = lines(t, (inner.w / one.max(1.0)).floor() as usize);
                    }
                    for (k, l) in shown.iter().skip(top).take(page).enumerate() {
                        p.text(l, RectF { y: inner.y + k as f32 * LINE_H, h: LINE_H, ..inner }, &mono);
                    }
                }
                _ => {}
            }
        })?;
        self.palette=theme.clone();
        Ok(())
    }
}

/// A picture in the middle of `r`, no larger than it is.
fn fitted(px: (u32, u32), r: RectF, scale: f32) -> RectF {
    let own = (px.0.max(1) as f32 / scale, px.1.max(1) as f32 / scale);
    let k = (r.w / own.0).min(r.h / own.1).min(1.0);
    let (w, h) = (own.0 * k, own.1 * k);
    RectF { x: r.x + (r.w - w) / 2.0, y: r.y + (r.h - h) / 2.0, w, h }
}

fn draw_folder<'a>(p: &mut Painter, body: RectF, on_view: impl Iterator<Item = &'a Item>, theme: &Theme) {
    p.round_rect(body, 10.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x0E));
    let list = body.inset(PAD);
    let name = TextStyle { size: TEXT, color: theme.text, ..TextStyle::default() };
    for (k, item) in on_view.enumerate() {
        let row = RectF { y: list.y + k as f32 * ROW_H, h: ROW_H, ..list };
        let (glyph, tint) = if item.folder { (GLYPH_FOLDER, theme.accent) } else { (GLYPH_FILE, theme.subtext) };
        p.icon(glyph, RectF { w: 20.0, ..row }, 14.0, tint);
        p.text(&item.name, RectF { x: row.x + 28.0, w: row.w - 28.0, ..row }, &name);
    }
}

fn draw_head(p: &mut Painter, w: f32, file: &Loaded, theme: &Theme, spot: (Button, bool),back:bool) {
    let [open, close] = buttons(w);
    if back { p.icon(GLYPH_BACK,back_button(),14.0,theme.text); }
    let x = PAD + 6.0 + if back { BUTTON } else { 0.0 };
    let room = open.x - x - 8.0;
    p.text(&file.name, RectF { x, y: 8.0, w: room, h: 20.0 }, &TextStyle { size: 14.0, weight: 600, color: theme.text, ..TextStyle::default() });
    p.text(&file.facts, RectF { x, y: 27.0, w: room, h: 16.0 }, &TextStyle { size: 11.5, color: theme.subtext, align: Align::Left, ..TextStyle::default() });
    draw_buttons(p, open, close, theme, spot);
}

fn draw_buttons(p: &mut Painter, open: RectF, close: RectF, theme: &Theme, spot: (Button, bool)) {
    let highlight = match spot.0 { Button::Open => Some(open), Button::Close => Some(close), Button::None => None };
    if let Some(r) = highlight {
        // Stationary ink, no layout shift, timer, or animation for a frequent utility action.
        let ink = theme.text;
        let face = r.inset(if spot.1 { 3.0 } else { 2.0 });
        p.round_rect(face, 8.0, Rgba(ink.0, ink.1, ink.2, if spot.1 { 0x38 } else { 0x1E }));
        if spot.1 { p.round_rect_stroke(face.inset(0.5), 7.5, 1.0, theme.accent); }
    }
    p.icon(GLYPH_OPEN, open, 14.0, theme.text);
    p.icon(GLYPH_CLOSE, close, 13.0, theme.text);
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::content::Pixels;
    use super::*;

    const SCREEN: (f32, f32) = (1536.0, 864.0);

    fn picture(w: u32, h: u32) -> Body {
        Body::Picture(Pixels { size: (w, h), data: Vec::new() })
    }

    #[test]
    #[ignore="owned preview only on guarded isolated non-input desktop"]
    fn owned_preview_theme_switch_preserves_presentation_and_scroll(){
        use std::ffi::c_void;
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow,GetWindowRect};
        #[link(name="user32")]
        unsafe extern "system"{
            fn GetThreadDesktop(id:u32)->*mut c_void;
            fn OpenInputDesktop(flags:u32,inherit:i32,access:u32)->*mut c_void;
            fn CloseDesktop(h:*mut c_void)->i32;
            fn GetUserObjectInformationW(h:*mut c_void,index:i32,data:*mut c_void,len:u32,needed:*mut u32)->i32;
        }
        let desk_name=|h:*mut c_void|{
            assert!(!h.is_null());
            let mut name=[0u16;128];
            let mut n=0;
            assert_ne!(unsafe{GetUserObjectInformationW(h,2,name.as_mut_ptr().cast(),size_of_val(&name) as u32,&mut n)},0);
            String::from_utf16_lossy(&name[..name.iter().position(|x|*x==0).unwrap_or(name.len())])
        };
        let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private desktop");
        assert!(expected.starts_with("DotDeskmateQa-Notes-"));
        let own=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
        let input=unsafe{OpenInputDesktop(0,0,1)};
        let original=desk_name(input);
        unsafe{CloseDesktop(input)};
        assert_eq!(desk_name(own),expected);
        assert_ne!(original,expected);
        let _queue=crate::ui_thread().unwrap();
        let dev=RenderDevice::new().unwrap();
        let text=TextCache::default();
        struct Own(HWND);
        impl Drop for Own{fn drop(&mut self){let _=unsafe{DestroyWindow(self.0)};}}
        let explorer=Own(crate::window::overlay::create().unwrap());
        let island=Own(crate::window::overlay::create().unwrap());
        let file=|name:&str|Loaded{path:format!("fixture-{name}"),name:name.into(),facts:"synthetic dataset".into(),
            body:Body::Folder((0..100).map(|n|Item{name:format!("fixture-{n}"),folder:n%2==0}).collect())};
        let dark=crate::config::parse("theme=\"balatro\"").unwrap();
        let light=crate::config::parse("theme=\"light\"").unwrap();
        let rect=|hwnd:HWND|{
            let mut r=RECT::default();unsafe{GetWindowRect(hwnd,&mut r)}.unwrap();
            (r.left,r.top,r.right,r.bottom)
        };
        let mut w=PreviewWindow::open(file("first"),explorer.0,island.0,&dev,&text,dark.active_theme(),0.6).unwrap();
        assert_eq!(w.visual.motion_pace(),0.6);
        w.scroll(-120,&dev,&text,dark.active_theme());
        assert!(w.top>0);
        let before=(w.target_ids(),rect(w.hwnd),w.top,w.size,w.scale);
        let foreground=unsafe{GetForegroundWindow()};
        w.sync_visual_theme(&dev,&text,light.active_theme(),1.5,true).unwrap();
        assert_eq!(&w.palette,light.active_theme());
        assert_eq!(w.visual.motion_pace(),1.5);
        assert_eq!((w.target_ids(),rect(w.hwnd),w.top,w.size,w.scale),before);
        assert_eq!(unsafe{GetForegroundWindow()},foreground);
        // The header-only route cannot introduce another mixed palette.
        w.redraw_header(&dev,&text,dark.active_theme());
        assert_eq!(&w.palette,dark.active_theme());
        assert_eq!((w.target_ids(),rect(w.hwnd),w.top,w.size,w.scale),before);
        // Reusing the real preview for new content still receives the
        // fresh backdrop, and only the actual file replacement changes id.
        w.show(file("second"),false,explorer.0,&dev,&text,light.active_theme()).unwrap();
        assert_eq!(&w.palette,light.active_theme());
        assert_eq!(w.target_ids().0,(before.0).0);
        assert_ne!(w.target_ids().1,(before.0).1);
        assert_eq!(w.top,0);
        drop(w);
        let input=unsafe{OpenInputDesktop(0,0,1)};
        assert_eq!(desk_name(input),original);
        unsafe{CloseDesktop(input)};
    }

    #[test]
    fn transparency_preference_changes_only_the_effective_glass_backdrop(){
        let glass=Theme{backdrop:Backdrop::Glass,..Theme::default()};
        let solid=Theme{backdrop:Backdrop::Solid,..Theme::default()};
        assert!(effective_blur(&glass,true));
        assert!(!effective_blur(&glass,false));
        assert!(!effective_blur(&solid,true));
        assert!(!effective_blur(&solid,false));
        assert_eq!(dense(&glass).backdrop,Backdrop::Glass);
    }
    #[test]
    fn pictures_keep_their_shape_and_fit_the_screen() {
        let (w, h) = body_size(&picture(4000, 3000), SCREEN, 1.25);
        assert!(w <= SCREEN.0 * SHARE && h + HEAD <= SCREEN.1 * SHARE + 1.0);
        assert!((w / h - 4.0 / 3.0).abs() < 0.01);
        // A small one isn't blown up.
        assert_eq!(body_size(&picture(125, 50), SCREEN, 1.25), (100.0, 40.0));
    }

    #[test]
    fn a_small_picture_sits_in_the_middle() {
        let r = fitted((125, 50), RectF { x: 0.0, y: 0.0, w: 300.0, h: 140.0 }, 1.25);
        assert_eq!(r, RectF { x: 100.0, y: 50.0, w: 100.0, h: 40.0 });
    }

    #[test]
    fn long_lines_go_on_below_and_empty_ones_stay() {
        assert_eq!(lines("0123456789ab\n\nx\ty", 10), ["0123456789", "ab", "", "x    y"]);
    }

    #[test]
    fn releases_only_activate_the_button_that_was_pressed() {
        for down in [Button::None, Button::Open, Button::Close] {
            for over in [Button::None, Button::Open, Button::Close] {
                let mut state = Pointer { down, hot: over, tracking: true };
                assert_eq!(Pointer::unpack(state.bits()), state);
                assert_eq!(state.spot().1, down != Button::None && down == over);
                assert_eq!(state.release(over), if down == over { over } else { Button::None });
                assert_eq!(state.release(over), Button::None, "release cannot activate twice");
            }
        }
    }

    #[test]
    fn header_hotspots_retain_half_open_geometry_and_cancel_outside() {
        let [open, close] = buttons(424.0);
        assert_eq!(button_at(424.0, open.x, open.y), Button::Open);
        assert_eq!(button_at(424.0, open.x + open.w, open.y), Button::Close);
        assert_eq!(button_at(424.0, close.x + close.w, close.y), Button::None);
        let mut state = Pointer { down: Button::Close, hot: Button::None, tracking: false };
        assert_eq!(state.spot(), (Button::None, false));
        assert_eq!(state.release(Button::None), Button::None);
    }

    #[test]
    fn the_buttons_are_inside_the_header() {
        let [open, close] = buttons(424.0);
        assert!(open.x + open.w <= close.x && close.x + close.w <= 424.0);
        assert!(open.y >= 0.0 && open.y + open.h <= HEAD);
    }
    #[test]
    fn folder_targets_are_stable_across_scroll_file_replacements_and_back() {
        let v=next_presentation(); let next=next_presentation();
        let at=(2.0*PAD+5.0, HEAD+PAD+1.0); let size=(500.0,340.0);
        let id=row_ticket(v,size,at,7,12,false);
        assert_eq!(browse_offset(v,id),Some(8));
        assert_eq!(browse_offset(next,id),None);
        assert_ne!(id,row_ticket(v,size,at,8,12,false));
        assert_eq!(row_ticket(v,size,at,12,12,false),0);
        assert_eq!(row_ticket(v,size,(2.0,HEAD+4.0),0,9,true),0);
        assert_eq!(browse_offset(v,row_ticket(v,size,(PAD+5.0, HEAD/2.0),0,0,true)),Some(0));
        assert_eq!(browse_offset(v,v),None);
    }
}
