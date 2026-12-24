//! A glass popup beside the dock: the windows of an app with several, the
//! dock's menus, the hidden tray icons, Quick Settings, the calendar and
//! the Start menu. It fades in beside the button that opened it, takes
//! focus, and closes (fading) as soon as it loses focus, or on Esc. The
//! host owns it and draws its content.

use std::sync::Once;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, SendInput, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, LoadCursorW, PostMessageW,
    RegisterClassExW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SwitchToThisWindow, WA_INACTIVE, WM_ACTIVATE,
    WM_CLOSE, WM_KEYDOWN, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, Result, w};

use super::geometry::{self, Side};
use super::tray::parse::TrayId;
use crate::config::{Rgba, Theme};
use crate::layout::{RectF, RectI};
use crate::monitors::MonitorInfo;
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::ui::painter::{Painter, TextCache, draw_on};

pub const CLASS: PCWSTR = w!("DeskmateFlyout");

/// Corner radius and the gap from the dock (DIP).
const RADIUS: f32 = 12.0;
const GAP: f32 = 8.0;
/// A second click on the button that opened it, this soon after it
/// closed, means "close", not "open again" (ms).
const REOPEN_MS: u64 = 300;
/// The windows list (DIP): padding, row height and the close button.
pub const PAD: f32 = 6.0;
pub const ROW_H: f32 = 36.0;
pub const CLOSE_W: f32 = 32.0;
pub const LIST_W: f32 = 280.0;
/// A small compositor allowance, not part of the animation pace.
const FADE_SETTLE_MS: u64 = 24;

/// The next actual expiry, rather than the age of whichever timer fired.
/// A queued old timer must never destroy a newly closed flyout.
pub(super) fn next_fade_wait(deadlines: impl Iterator<Item = u64>, now: u64) -> Option<u32> {
    deadlines.filter(|&end| end > now).min().map(|end| end.saturating_sub(now).clamp(1, u32::MAX as u64) as u32)
}
/// A glass menu (DIP): its width, row height, and separator gap.
pub const MENU_W: f32 = 228.0;
pub const MENU_ROW_H: f32 = 32.0;
pub const MENU_SEP_H: f32 = 9.0;
/// The hover highlight, as on the dock.
const HOVER_RADIUS: f32 = 8.0;
const HOVER_ALPHA: u8 = 0x24;
/// Marks a flyout that handles Esc itself (the Start menu empties its
/// search box first).
const OWN_ESC: isize = 1;

/// What a flyout shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlyoutKind {
    /// The windows of the app with this group key.
    Windows(String),
    Menu(MenuOf),
    TrayOverflow,
    QuickSettings,
    Calendar,
    /// Our own Start menu.
    Start,
}

/// Which menu a flyout is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuOf {
    /// Right click on the app with this group key.
    Task(String),
    Recent(String, super::app_menu::ListKind),
    /// The apps that didn't fit.
    More,
    /// Right click on the dock itself.
    Dock,
    /// Right click on the Start button (Win+X power menu).
    Start,
    /// Right click on the Wi-Fi / Network button.
    Wifi,
    /// Right click on the Sound / Volume button.
    Volume,
    /// Right click on the Battery button.
    Battery,
    /// Right click on the Clock.
    Clock,
    /// Right click on a tray icon whose app can't be reached.
    Tray(TrayId),
}

/// Whether a click should open `kind`, given when a flyout last closed.
pub fn should_reopen(last_close: Option<(&FlyoutKind, u64)>, kind: &FlyoutKind, now_ms: u64) -> bool {
    !matches!(last_close, Some((k, t)) if k == kind && now_ms.saturating_sub(t) < REOPEN_MS)
}

/// The rows of a windows list `w` DIP wide.
pub fn row_rects(n: usize, w: f32) -> Vec<RectF> {
    (0..n).map(|i| RectF { x: PAD, y: PAD + i as f32 * ROW_H, w: w - 2.0 * PAD, h: ROW_H }).collect()
}

pub fn list_height(n: usize) -> f32 {
    2.0 * PAD + n as f32 * ROW_H
}

/// The rows of a menu of `n` items (without separators).
#[cfg(test)]
pub fn menu_rows(n: usize) -> Vec<RectF> {
    (0..n).map(|i| RectF { x: PAD, y: PAD + i as f32 * MENU_ROW_H, w: MENU_W - 2.0 * PAD, h: MENU_ROW_H }).collect()
}

/// A menu's size (DIP).
#[cfg(test)]
pub fn menu_size(n: usize) -> (f32, f32) {
    (MENU_W, 2.0 * PAD + n as f32 * MENU_ROW_H)
}

/// Rows and separator Y-midpoints (DIP) for a menu where `sep_before[i]` adds
/// a hairline divider above item `i`.
pub fn menu_layout(sep_before: &[bool]) -> (Vec<RectF>, Vec<f32>, (f32, f32)) {
    let mut y = PAD;
    let mut rows = Vec::with_capacity(sep_before.len());
    let mut seps = Vec::new();
    for (i, &sep) in sep_before.iter().enumerate() {
        if sep && i > 0 {
            seps.push(y + MENU_SEP_H / 2.0);
            y += MENU_SEP_H;
        }
        rows.push(RectF { x: PAD, y, w: MENU_W - 2.0 * PAD, h: MENU_ROW_H });
        y += MENU_ROW_H;
    }
    (rows, seps, (MENU_W, y + PAD))
}

/// The tray icons kept off the dock: a grid of square cells.
pub const OVERFLOW_COLS: usize = 5;
pub const OVERFLOW_CELL: f32 = 36.0;

/// The cells of `n` icons under "^", row by row.
pub fn overflow_cells(n: usize) -> Vec<RectF> {
    (0..n)
        .map(|i| {
            let (col, row) = ((i % OVERFLOW_COLS) as f32, (i / OVERFLOW_COLS) as f32);
            RectF { x: PAD + col * OVERFLOW_CELL, y: PAD + row * OVERFLOW_CELL, w: OVERFLOW_CELL, h: OVERFLOW_CELL }
        })
        .collect()
}

/// The "^" flyout's size (DIP) for `n` icons.
pub fn overflow_size(n: usize) -> (f32, f32) {
    let cols = n.clamp(1, OVERFLOW_COLS) as f32;
    let rows = n.div_ceil(OVERFLOW_COLS).max(1) as f32;
    (2.0 * PAD + cols * OVERFLOW_CELL, 2.0 * PAD + rows * OVERFLOW_CELL)
}

pub fn menu_hit(rows: &[RectF], x: f32, y: f32) -> Option<usize> {
    rows.iter().position(|r| r.contains(x, y))
}

/// Where a flyout grows from (px, from its corner): the middle of the
/// button that opened it, brought onto the flyout's nearest edge.
pub fn pop_origin(flyout: RectI, anchor: RectI) -> (f32, f32) {
    let cx = (anchor.left + anchor.right) as f32 / 2.0 - flyout.left as f32;
    let cy = (anchor.top + anchor.bottom) as f32 / 2.0 - flyout.top as f32;
    (cx.clamp(0.0, flyout.width() as f32), cy.clamp(0.0, flyout.height() as f32))
}

/// A part of a windows-list row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowHit {
    Open(usize),
    Close(usize),
}

pub fn row_hit(rows: &[RectF], x: f32, y: f32) -> Option<RowHit> {
    let i = rows.iter().position(|r| r.contains(x, y))?;
    let r = rows[i];
    Some(if x >= r.x + r.w - CLOSE_W { RowHit::Close(i) } else { RowHit::Open(i) })
}

/// The part of a row a hover lights up.
pub fn hit_rect(rows: &[RectF], h: RowHit) -> Option<RectF> {
    match h {
        RowHit::Open(i) => rows.get(i).map(|r| RectF { w: r.w - CLOSE_W, ..*r }),
        RowHit::Close(i) => rows.get(i).map(|r| RectF { x: r.x + r.w - CLOSE_W, w: CLOSE_W, ..*r }),
    }
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            // Double clicks on tray icons in the "^" flyout.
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

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(result) = super::start_context::on_menu_message(hwnd, msg, wp, lp) {
        return result;
    }
    let close = match msg {
        WM_ACTIVATE => (wp.0 & 0xFFFF) as u32 == WA_INACTIVE,
        WM_KEYDOWN => wp.0 as u16 == VK_ESCAPE.0 && unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } != OWN_ESC,
        _ => false,
    };
    if close {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        return LRESULT(0);
    }
    if let Some(r) = super::route(hwnd, msg, wp, lp) {
        return r;
    }
    // The host owns the window: never let Windows destroy it on its own.
    if msg == WM_CLOSE {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

pub struct Flyout {
    pub hwnd: HWND,
    pub kind: FlyoutKind,
    pub(super) monitor_id: String,
    visual: IslandVisual,
    scale: f32,
    motion: bool,
    /// Absolute monotonic end of an already started close animation.
    pub(super) fade_until: u64,
}

/// Where a `w`×`h` px flyout goes beside `anchor`: the Start menu from the
/// dock's start, the others from their button's far side.
fn place(kind: &FlyoutKind, anchor: RectI, w: i32, h: i32, mon: &MonitorInfo, side: Side) -> RectI {
    let gap = (GAP * mon.scale).round() as i32;
    match kind {
        FlyoutKind::Start => geometry::start_rect(anchor, w, h, mon.rect, gap, side),
        _ => geometry::flyout_rect(anchor, w, h, mon.rect, gap, side),
    }
}

impl Flyout {
    /// A hidden flyout beside `anchor` (screen px). `show` puts it up.
    pub fn open(dev: &RenderDevice, theme: &Theme, kind: FlyoutKind, anchor: RectI, mon: &MonitorInfo, side: Side, size_dip: (f32, f32)) -> Result<Flyout> {
        register_class();
        let s = mon.scale;
        let (w, h) = ((size_dip.0 * s).round() as i32, (size_dip.1 * s).round() as i32);
        let r = place(&kind, anchor, w, h, mon, side);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS,
                w!("Deskmate flyout"),
                WS_POPUP,
                r.left,
                r.top,
                w,
                h,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        // From here, a failure destroys the window.
        let built = (|| {
            let on = BOOL(1);
            unsafe {
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&on as *const BOOL).cast(), size_of::<BOOL>() as u32);
                if kind == FlyoutKind::Start {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, OWN_ESC);
                }
            }
            let mut visual = IslandVisual::new(dev, hwnd)?;
            visual.set_pace(super::pace());
            visual.set_theme(theme)?;
            visual.resize_content(dev, w as f32, h as f32)?;
            let size = Vector2 { x: w as f32, y: h as f32 };
            visual.set_shape(size, Vector2 { x: 0.0, y: 0.0 }, RADIUS * s, None, 0.0, false)?;
            Ok(visual)
        })();
        match built {
            Ok(visual) => Ok(Flyout { hwnd, kind, monitor_id: mon.id.clone(), visual, scale: s, motion: crate::window::motion::enabled(), fade_until: 0 }),
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                Err(e)
            }
        }
    }

    /// Paints the content (DIP coordinates from the flyout's corner).
    pub fn draw(&self, dev: &RenderDevice, text: &TextCache, theme: &Theme, f: impl FnOnce(&mut Painter)) -> Result<()> {
        draw_on(self.visual.content_surface(), &dev.dwrite, text, theme, self.scale, f)
    }

    /// Shows it at its final coordinates and takes focus so a click
    /// elsewhere closes it.
    pub fn show(&self) {
        let open = if !self.motion {
            self.visual.snap_pop(true)
        } else {
            match self.kind {
                FlyoutKind::QuickSettings => self.visual.pop_quick(),
                // Do not scale interactive rows away from native hit geometry.
                _ => self.visual.fade_start(true, true),
            }
        };
        if let Err(e) = open {
            crate::log::debug(&format!("taskbar flyout animation failed: {e}"));
            let _ = self.visual.snap_pop(true);
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE);
            if !SetForegroundWindow(self.hwnd).as_bool() {
                // Only the program that had the last input may come to the
                // front, and the Windows key went to another. Input of
                // nothing (a pointer moved by nothing) makes it ours.
                let nothing = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
                SendInput(&[nothing], size_of::<INPUT>() as i32);
                if !SetForegroundWindow(self.hwnd).as_bool() {
                    SwitchToThisWindow(self.hwnd, true);
                }
            }
        }
    }

    pub(super) fn snap_shown(&mut self) {
        self.motion = false;
        let snapped = self.visual.snap_pop(true).and_then(|_| self.visual.finish_highlight());
        if let Err(e) = snapped {
            crate::log::debug(&format!("taskbar flyout snap failed: {e}"));
        }
    }

    pub(super) fn set_motion(&mut self, enabled: bool, pace: f32) {
        self.visual.set_pace(pace);
        if self.motion && !enabled { self.snap_shown(); }
        self.motion = enabled;
    }

    /// Fade its final geometry without moving clickable rows. Record the
    /// actual submitted duration; never re-time an already running fade.
    pub(super) fn fade_out(&mut self) -> bool {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        if let Err(e) = self.visual.fade_start(false, true) {
            crate::log::debug(&format!("taskbar flyout animation failed: {e}"));
            return false;
        }
        self.fade_until = super::buttons::now_ms().saturating_add(self.visual.popup_fade_out_ms().max(0) as u64 + FADE_SETTLE_MS);
        true
    }

    /// Lights up `r` (DIP), or fades the light out.
    pub fn show_hover(&mut self, r: Option<RectF>, theme: &Theme) {
        let s = self.scale;
        let px = r.map(|r| RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s });
        let c = Rgba(theme.text.0, theme.text.1, theme.text.2, HOVER_ALPHA);
        if let Err(e) = self.visual.set_notch_highlight(px, HOVER_RADIUS * s, c, self.motion) {
            crate::log::debug(&format!("taskbar flyout hover failed: {e}"));
        }
    }

    /// Holds down or lets go of the lit row (see `IslandVisual::press`).
    pub fn press(&mut self, down: bool, motion: bool) {
        if let Err(e) = self.visual.press(down, motion) {
            crate::log::debug(&format!("taskbar flyout press failed: {e}"));
        }
    }

    /// Its monitor's scale.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// A client point (physical px) in DIP.
    pub fn to_dip(&self, x: i32, y: i32) -> (f32, f32) {
        (x as f32 / self.scale, y as f32 / self.scale)
    }
}

impl Drop for Flyout {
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
    fn stale_or_other_fade_deadlines_do_not_cut_off_a_new_popup() {
        assert_eq!(next_fade_wait([148, 230, 190].into_iter(), 148), Some(42));
        assert_eq!(next_fade_wait([148, 230, 190].into_iter(), 205), Some(25));
        assert_eq!(next_fade_wait([148, 230, 190].into_iter(), 230), None);
        // The old HWND's short fade timer can fire after a new Calm close.
        assert_eq!(next_fade_wait([270].into_iter(), 126), Some(144));
    }

    #[test]
    #[ignore = "shows a non-activating test flyout and reads only its pixels"]
    fn live_quick_tile_wheel_replaces_the_composed_frame() {
        use crate::config::Backdrop;
        use crate::events::EventSender;
        use crate::taskbar::quick::{QuickAction, QuickSeed, QuickState};
        use std::time::{Duration, Instant};
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetWindowRect, MSG, PM_REMOVE, PeekMessageW};

        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let theme = Theme { backdrop: Backdrop::Solid, tint: Rgba(25, 26, 29, 255), ..Theme::default() };
        let text = TextCache::default();
        let monitor = crate::monitors::cursor_monitor().unwrap();
        let x = (monitor.rect.left + monitor.rect.right) / 2;
        let y = (monitor.rect.top + monitor.rect.bottom) / 2;
        let anchor = RectI { left: x, right: x + 48, top: y, bottom: y + 20 };
        let (tx, _) = EventSender::new(HWND::default());
        let mut quick = QuickState::open(tx, QuickSeed { wifi: Some(true), ..QuickSeed::default() });
        let f = Flyout::open(&dev, &theme, FlyoutKind::QuickSettings, anchor, &monitor, Side::Bottom, quick.size_dip()).unwrap();
        let draw = |q: &mut QuickState| f.draw(&dev, &text, &theme, |p| q.draw(p)).unwrap();
        draw(&mut quick);
        unsafe { SetWindowPos(f.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap() };
        let mut bounds = RECT::default();
        unsafe { GetWindowRect(f.hwnd, &mut bounds).unwrap() };
        let crop = RectI { left: bounds.left + 10, top: bounds.top + 10, right: bounds.right - 10, bottom: bounds.bottom - 10 };
        let capture = || {
            let end = Instant::now() + Duration::from_millis(120);
            while Instant::now() < end {
                unsafe {
                    let mut m = MSG::default();
                    while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&m);
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            crate::tools::capture::grab(crop).unwrap().px
        };
        let first = capture();
        assert!(quick.click(&QuickAction::Page(1)).0);
        draw(&mut quick);
        let second = capture();
        assert_ne!(first, second);
        let dot = quick.hits.iter().find(|h| h.action == QuickAction::Page(1)).unwrap().rect;
        let (x, y) = (dot.x + dot.w / 2.0, dot.y + dot.h / 2.0);
        assert!(quick.move_pointer(Some((x, y))));
        draw(&mut quick);
        assert_ne!(capture(), second);

        for _ in 0..3 {
            assert_eq!(quick.on_wheel_at(x, y, 120), (true, None));
            draw(&mut quick);
            assert!(capture() == first, "the first page retained pixels from the second");
            assert_eq!(quick.on_wheel_at(x, y, -120), (true, None));
            draw(&mut quick);
            assert!(capture() == second, "the second page retained pixels from the first");
        }
    }

    #[test]
    fn dock_mixer_stays_in_the_same_flyout_on_scaled_secondary_outputs() {
        use crate::events::EventSender;
        use crate::taskbar::quick::{QuickAction, QuickSeed, QuickState};

        let (tx, _events) = EventSender::new(HWND::default());
        // Never start the pending service: these are pure geometry and route checks.
        let mut quick = QuickState::open(tx, QuickSeed::default());
        let closed = quick.size_dip();
        assert!(quick.click(&QuickAction::OpenMixer).0);
        let mixer = quick.size_dip();
        assert_eq!(closed, mixer);

        let rect = |left, top, right, bottom| RectI { left, top, right, bottom };
        let monitor = MonitorInfo { id: "synthetic".into(), rect: rect(-2400, -300, -800, 600), scale: 1.5, primary: false };
        let w = (mixer.0 * monitor.scale).round() as i32;
        let h = (mixer.1 * monitor.scale).round() as i32;
        let bottom_button = rect(-1150, 555, -1010, 595);
        let left_button = rect(-2395, 120, -2350, 165);
        for (side, button) in [(Side::Bottom, bottom_button), (Side::Left, left_button)] {
            let pane = place(&FlyoutKind::QuickSettings, button, w, h, &monitor, side);
            assert!((pane.left >= monitor.rect.left) && (pane.right <= monitor.rect.right) && (pane.top >= monitor.rect.top) && (pane.bottom <= monitor.rect.bottom));
            assert_eq!((pane.width(), pane.height()), (w, h));
            assert_eq!(pane, place(&FlyoutKind::QuickSettings, button, w, h, &monitor, side));
            match side {
                Side::Bottom => assert!(pane.bottom < button.top),
                Side::Left => assert!(pane.left > button.right),
                _ => unreachable!(),
            }
        }
        assert!(quick.click(&QuickAction::Back).0);
        assert_eq!(quick.size_dip(), closed);
    }

    #[test]
    fn flyout_reopens_only_after_a_real_close() {
        let k = FlyoutKind::TrayOverflow;
        assert!(should_reopen(None, &k, 1_000));
        assert!(!should_reopen(Some((&k, 900)), &k, 1_000));
        assert!(should_reopen(Some((&k, 500)), &k, 1_000));
        assert!(should_reopen(Some((&FlyoutKind::Windows("a".into()), 900)), &k, 1_000));
    }

    #[test]
    fn menu_rows_stack_inside_the_padding() {
        let rows = menu_rows(2);
        assert_eq!(rows[1], RectF { x: 6.0, y: 38.0, w: MENU_W - 12.0, h: 32.0 });
        assert_eq!(menu_size(2), (MENU_W, 76.0));
        assert_eq!(menu_hit(&rows, 20.0, 40.0), Some(1));
        assert_eq!(menu_hit(&rows, 2.0, 40.0), None);
        assert_eq!(menu_hit(&rows, 20.0, 71.0), None);
        let (srows, seps, size) = menu_layout(&[true, true, false]);
        assert_eq!(seps, vec![6.0 + 32.0 + 4.5]);
        assert_eq!(srows[1].y, 6.0 + 32.0 + MENU_SEP_H);
        assert_eq!(size, (MENU_W, 2.0 * 6.0 + 3.0 * 32.0 + MENU_SEP_H));
    }

    #[test]
    fn the_overflow_is_a_grid_of_five_columns() {
        let c = overflow_cells(7);
        assert_eq!(c.len(), 7);
        assert_eq!(c[0], RectF { x: 6.0, y: 6.0, w: 36.0, h: 36.0 });
        assert_eq!(c[5], RectF { x: 6.0, y: 42.0, w: 36.0, h: 36.0 });
        assert_eq!(c[6], RectF { x: 42.0, y: 42.0, w: 36.0, h: 36.0 });
        assert_eq!(overflow_size(7), (192.0, 84.0));
        assert_eq!(overflow_size(3), (120.0, 48.0));
        assert_eq!(menu_hit(&c, 50.0, 50.0), Some(6));
    }

    #[test]
    fn a_flyout_springs_out_of_the_button_that_opened_it() {
        let r = |left, top, right, bottom| RectI { left, top, right, bottom };
        // Left dock: the popup is to the right of the button, so it grows
        // from its left side, level with the button.
        assert_eq!(pop_origin(r(100, 300, 320, 420), r(0, 380, 60, 425)), (0.0, 102.5));
        // Bottom dock: the popup is above, so it grows from its bottom edge.
        assert_eq!(pop_origin(r(400, 880, 620, 1000), r(500, 1020, 545, 1080)), (122.5, 120.0));
    }

    #[test]
    fn window_rows_stack_and_tell_open_from_close() {
        let rows = row_rects(3, 280.0);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1], RectF { x: 6.0, y: 42.0, w: 268.0, h: 36.0 });
        assert_eq!(list_height(3), 120.0);
        assert_eq!(row_hit(&rows, 20.0, 50.0), Some(RowHit::Open(1)));
        assert_eq!(row_hit(&rows, 260.0, 10.0), Some(RowHit::Close(0)));
        assert_eq!(row_hit(&rows, 2.0, 2.0), None);
        assert_eq!(row_hit(&rows, 20.0, 119.0), None);
        assert_eq!(hit_rect(&rows, RowHit::Close(0)), Some(RectF { x: 242.0, y: 6.0, w: 32.0, h: 36.0 }));
    }
}
