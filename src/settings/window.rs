//! The Settings window: a normal app window with Windows 11 acrylic glass,
//! a sidebar of pages with coloured icons, and rows of switches, choices
//! and sliders grouped into glass cards. Every change is
//! written straight into config.toml, which the island already watches, so
//! it applies live.

use std::cell::Cell;
use std::ops::Range;
use std::time::{Duration, Instant};

use windows::Foundation::Numerics::Vector2;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{CompositionDrawingSurface, CompositionStretch, SpriteVisual};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::Accessibility::{UiaReturnRawElementProvider, UiaRootObjectId};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, KillTimer, SetTimer, WM_TIMER, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GWLP_USERDATA, GetClientRect, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, HICON, IDC_ARROW, IMAGE_ICON, IsIconic, LR_DEFAULTCOLOR, LoadCursorW, LoadIconW, LoadImageW,
    MINMAXINFO, SM_CXSMICON, SM_CYSMICON, RegisterClassExW, SW_RESTORE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, WM_ACTIVATE, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CLOSE, WM_DPICHANGED, WM_GETMINMAXINFO, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_SETFOCUS, WM_SIZE, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

use super::calendars::{self, CalHit, PROVIDERS};
use super::edit::{toml_array, toml_string};
use crate::calendar::feeds::{self, Check};
use super::model::{Control, Page, Row, cards, chosen_language, languages, move_panel, order_tabs, pages, slider_toml, slider_value, toggle_panel};
use super::widgets::{self, INSET, Look, Pointer, R_CARD, R_CONTROL, WHITE, faint, lit};
use crate::config::{self, Config, Rgba, Theme};
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::log;
use crate::render::device::RenderDevice;
use crate::update::Status;
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};
use crate::ui::touch;

mod access;
mod view;

pub(crate) use view::aurora;
use view::View;

const CLASS: PCWSTR = w!("DeskmateSettings");
const START_W: f32 = 940.0;
const START_H: f32 = 660.0;
const MIN_W: f32 = 780.0;
const MIN_H: f32 = 520.0;
const SIDEBAR_W: f32 = 236.0;
const PAD: f32 = 32.0;
/// Where the page's title and the line under it sit.
const TITLE_Y: f32 = 26.0;
const SUBTITLE_Y: f32 = 64.0;
/// Where the page's cards start to show (they scroll under the title).
const TOP: f32 = 104.0;
/// Pages get no wider than this, however wide the window.
const CONTENT_MAX_W: f32 = 820.0;
/// Between two cards.
const CARD_GAP: f32 = 18.0;
/// Room left under the last card when scrolled to the end.
const BOTTOM_ROOM: f32 = 28.0;
const WHEEL_STEP: f32 = 60.0;
/// The sidebar's pages: where the first is, how far apart, how tall.
const NAV_TOP: f32 = 82.0;
const NAV_STEP: f32 = 36.0;
const NAV_H: f32 = 32.0;
const TILE: f32 = 24.0;
/// The island preview at the top of Appearance.
const PREVIEW_H: f32 = 122.0;
/// Windows' message when the pointer leaves the window.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Set in a mouse message's wparam while the left button is down.
const MK_LBUTTON: usize = 0x0001;

thread_local! {
    /// The open window, so the tray brings it forward instead of opening a second.
    static OPEN: Cell<isize> = const { Cell::new(0) };
    // ReleaseCapture synchronously sends WM_CAPTURECHANGED back to this HWND.
    static RELEASING: Cell<isize> = const { Cell::new(0) };
}

#[derive(Clone, Debug, PartialEq)]
enum Hit {
    Nav(usize),
    Toggle(&'static str, &'static str, bool),
    Choice(&'static str, &'static str, &'static str),
    Language(&'static str),
    Slider(usize, RectF),
    /// A visible, noninteractive description for an inactive preference.
    /// UI Automation can read its reason; mouse/keyboard never activate it.
    Unavailable(usize),
    Panel(&'static str, bool),
    /// A tab one place up (-1) or down (1).
    MoveTab(&'static str, i32),
    Theme(String),
    Unmute(String),
    OpenData,
    OpenConfig,
    Project,
    CheckUpdate,
    InstallUpdate,
    /// Windows' list of apps for the Store's copy; our own remover otherwise.
    Uninstall,
    Cal(CalHit),
}

impl Hit {
    fn same_control(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Toggle(a, b, _), Self::Toggle(c, d, _)) => (a, b) == (c, d),
            (Self::Slider(a, _), Self::Slider(b, _)) => a == b,
            (Self::Panel(a, _), Self::Panel(b, _)) => a == b,
            _ => self == other,
        }
    }
}

fn next_control(current: Option<usize>, len: usize, backwards: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (current, backwards) {
        (Some(i), true) if i > 0 => i - 1,
        (_, true) => len - 1,
        (Some(i), false) => (i + 1) % len,
        (None, false) => 0,
    })
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;

    #[test]
    fn settings_bounds_fit_scaled_and_signed_monitor_work_areas() {
        for (scale, work) in [
            (1.25, RECT { left: 0, top: 0, right: 1366, bottom: 728 }),
            (1.5, RECT { left: 0, top: 0, right: 1366, bottom: 720 }),
            (2.0, RECT { left: -1366, top: -216, right: 0, bottom: 520 }),
        ] {
            let (w, h) = minimum_settings_size(scale, Some(work));
            assert!(w <= work.right - work.left && h <= work.bottom - work.top && w > 0 && h > 0);
            let wanted = RECT { left: work.left + 200, top: work.top + 110, right: work.left + 1800, bottom: work.top + 1250 };
            let fitted = fit_settings_rect(wanted, work);
            assert!(fitted.left >= work.left && fitted.top >= work.top && fitted.right <= work.right && fitted.bottom <= work.bottom);
        }
    }

    #[test]
    fn focus_order_wraps_without_skipping_the_first_control() {
        assert_eq!(next_control(None, 0, false), None);
        assert_eq!(next_control(None, 4, false), Some(0));
        assert_eq!(next_control(None, 4, true), Some(3));
        assert_eq!(next_control(Some(0), 4, true), Some(3));
        assert_eq!(next_control(Some(3), 4, false), Some(0));
        assert_eq!(next_control(Some(2), 4, true), Some(1));
        assert!(Hit::Toggle("general", "start_with_windows", false).same_control(&Hit::Toggle("general", "start_with_windows", true)));
    }

    #[test]
    fn settings_timer_ids_are_distinct() {
        let ids = [crate::window::cursor::TIMER, TIMER_CHECK, TIMER_CONTACT, TIMER_DOCK_PREVIEW];
        let unique: std::collections::HashSet<usize> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len(), "duplicate settings HWND timer IDs");
        assert!(ids.iter().all(|&id| id != 0));
    }
}

/// Looks again while a calendar link is being checked.
const TIMER_CHECK: usize = 1;
const CHECK_MS: u32 = 250;
const TIMER_CONTACT: usize = 2;
const TIMER_DOCK_PREVIEW: usize = 3;
const DOCK_PREVIEW_MS: u32 = 33;
const SETTLE_MS: u64 = 176;

fn released_action(start: Option<Hit>, end: Option<Hit>) -> Option<Hit> {
    // Exact action, not only its visual identity: discard stale toggles.
    start.filter(|h| Some(h) == end.as_ref())
}

/// A slider at the same displayed value is an input no-op. In particular,
/// inherited opacity can display 100% without an explicit profile override.
fn unchanged_visual_slider(table: &str, key: &str, value: f32, base: f32) -> bool {
    Config::is_theme_visual_key(table, key) && value == base
}

/// Repeated arrow keys can edit a slider, but only within the profile
/// that received the initial key-down. A theme switch retires this token.
fn slider_key_repeat(owner: &mut Option<String>, theme: &str, repeat: bool) -> bool {
    if repeat { owner.as_deref() == Some(theme) }
    else { *owner = Some(theme.to_owned()); true }
}

fn contact_duration(speed: crate::config::BarSpeed) -> u64 {
    (SETTLE_MS as f32 * speed.pace()).round().max(1.0) as u64
}

fn settle_alpha(elapsed: Duration, duration_ms: u64) -> u8 {
    let remaining = (1.0 - elapsed.as_secs_f32() * 1000.0 / duration_ms.max(1) as f32).clamp(0.0, 1.0);
    (164.0 * remaining * remaining).round() as u8
}

/// Three restrained print marks share the existing control bounds. The
/// central stroke compresses while pressed, then expands/settles for the
/// confirmed save. No extra geometry, input target or independent timer.
fn arcade_contact(r: RectF, progress: Option<f32>) -> [Option<RectF>; 3] {
    if r.w < 12.0 || r.h < 8.0 { return [None; 3]; }
    let cx = r.x + r.w * 0.5;
    let cap = (r.w - 8.0).max(4.0);
    let base = (r.w * 0.28).clamp(5.0, 19.0).min(cap);
    let p = progress.map(|v| v.clamp(0.0, 1.0));
    let scale = p.map_or(0.72, |t| {
        if t < 0.32 { 0.72 + 0.40 * (t / 0.32) } else { 1.12 - 0.12 * ((t - 0.32) / 0.68) }
    });
    let w = (base * scale).min(cap);
    let y = r.y + r.h - 3.5;
    let center = Some(RectF { x: cx - w * 0.5, y, w, h: 2.0 });
    if p.is_none() || r.w < 26.0 { return [center, None, None]; }
    let wing = 2.0_f32.min(((r.w - w) * 0.5 - 3.0).max(0.0));
    if wing < 1.0 { return [center, None, None]; }
    let gap = 2.0 + p.unwrap_or(0.0) * 1.0;
    [center, Some(RectF { x: cx - w * 0.5 - gap - wing, y: y + 0.5, w: wing, h: 1.0 }),
     Some(RectF { x: cx + w * 0.5 + gap, y: y + 0.5, w: wing, h: 1.0 })]
}

fn paint_arcade_contact(p: &mut Painter, r: RectF, progress: Option<f32>, ink: Rgba, alpha: u8) {
    let parts = arcade_contact(r, progress);
    if let Some(center) = parts[0] {
        p.round_rect(center, 0.0, Rgba(ink.0, ink.1, ink.2, alpha));
    }
    for wing in parts[1..].iter().flatten() {
        p.round_rect(*wing, 0.0, Rgba(210, 171, 106, alpha.saturating_sub(42)));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notice { WriteError, LastTab }
impl Notice {
    fn words(self) -> String {
        match self {
            Self::WriteError => format!("config.toml: {}. {}.", tr("That didn't work"), tr("Try again")),
            Self::LastTab => format!("{} ≥ 1", tr("Tabs")),
        }
    }
}

#[cfg(test)]
mod impact_tests {
    use super::*;
    #[test]
    fn settings_release_requires_same_action_and_current_value() {
        let toggle = Hit::Toggle("general", "auto", true);
        assert_eq!(released_action(Some(toggle.clone()), Some(toggle.clone())), Some(toggle.clone()));
        for end in [None, Some(Hit::Toggle("general", "auto", false)), Some(Hit::Nav(0))] {
            assert!(released_action(Some(toggle.clone()), end).is_none());
        }
        assert!(released_action(None, Some(toggle)).is_none());
    }

    #[test]
    fn own_capture_notice_skips_only_the_reentrant_self_release() {
        assert!(own_capture_notice(12, 12, WM_CAPTURECHANGED));
        assert!(!own_capture_notice(0, 12, WM_CAPTURECHANGED));
        assert!(!own_capture_notice(12, 20, WM_CAPTURECHANGED));
        assert!(!own_capture_notice(12, 12, WM_CANCELMODE));
    }

    #[test]
    fn arcade_contact_stays_inside_hit_for_all_poses() {
        for w in [12.0, 26.0, 28.0, 60.0, 240.0] {
            for h in [8.0, 26.0, 44.0] {
                let r = RectF { x: 13.0, y: 9.0, w, h };
                assert_eq!(arcade_contact(r, None).iter().flatten().count(), 1);
                for i in 0..=40 {
                    let marks = arcade_contact(r, Some(i as f32 / 40.0));
                    assert!(marks[0].is_some());
                    for m in marks.iter().flatten() {
                        assert!(m.x >= r.x && m.y >= r.y && m.x + m.w <= r.x+r.w && m.y+m.h <= r.y+r.h);
                    }
                }
            }
        }
        assert!(arcade_contact(RectF { x: 0.0, y: 0.0, w: 7.0, h: 5.0 }, Some(0.5)).iter().all(Option::is_none));
    }

    #[test]
    fn held_slider_keys_cannot_cross_an_accepted_theme_switch() {
        let mut key = None;
        assert!(slider_key_repeat(&mut key, "balatro", false));
        assert!(slider_key_repeat(&mut key, "balatro", true));
        assert!(!slider_key_repeat(&mut key, "glass", true));
        key = None; // replace_view_config / accepted theme selection cancels it
        assert!(!slider_key_repeat(&mut key, "balatro", true));
        assert!(slider_key_repeat(&mut key, "glass", false));
        assert!(slider_key_repeat(&mut key, "glass", true));
    }

    #[test]
    fn equal_displayed_visual_slider_does_not_freeze_an_inherited_value() {
        let cfg = config::parse("theme = \"balatro\"").unwrap();
        assert!(cfg.island.opacity.is_none());
        let displayed = (f32::from(cfg.island_dock_theme().tint.3) / 2.55).round();
        assert_eq!(displayed, 100.0);
        assert!(unchanged_visual_slider("island", "opacity", 100.0, displayed));
        assert!(!unchanged_visual_slider("island", "opacity", 95.0, displayed));
        assert!(!unchanged_visual_slider("island", "hover_delay_ms", 250.0, 250.0));
    }

    #[test]
    #[ignore="isolated WARP Settings impact samples; NP_SHOTS output"]
    fn picture_arcade_settings_contact() {
        use crate::ui::painter::shot;
        let cfg=Config::default();
        let theme = Theme { accent: Rgba(210,171,106,255), ..cfg.active_theme().clone() };
        for (name, progress, elapsed, value) in [
            ("press", None, 0_u64, 0.42_f32),
            ("confirm", Some(0.0_f32), 0, 0.78),
            ("impact", Some(0.32), 56, 0.78),
            ("settled", Some(1.0), SETTLE_MS, 0.78)
        ] {
            shot::themed(&format!("settings-impact-{name}"), 400, 100, &theme, |p| {
                let card=RectF { x: 14.0, y: 14.0, w: 372.0, h: 72.0 };
                p.round_rect(card, 12.0, Rgba(35,39,58,255));
                p.text("Dock size", RectF { x: 27.0, y: 19.0, w: 150.0, h: 24.0 },
                    &TextStyle { color: p.theme.text, size: 13.0, weight: 600, ..TextStyle::default() });
                let track=RectF { x: 152.0, y: 43.0, w: 208.0, h: 32.0 };
                widgets::slider(p, track, value, if progress.is_none() { Look::Pressed } else { Look::Idle });
                let alpha=if progress.is_none() {188} else {settle_alpha(Duration::from_millis(elapsed), SETTLE_MS)};
                if alpha>0 {paint_arcade_contact(p, track, progress, theme.accent, alpha);}
            });
        }
    }

    #[test]
    fn settings_confirmation_settles_once_without_overshooting() {
        assert_eq!(settle_alpha(Duration::ZERO, SETTLE_MS), 164);
        assert!(settle_alpha(Duration::from_millis(80), SETTLE_MS) > settle_alpha(Duration::from_millis(128), SETTLE_MS));
        assert_eq!(settle_alpha(Duration::from_millis(SETTLE_MS), SETTLE_MS), 0);
        assert_eq!(settle_alpha(Duration::from_secs(5), SETTLE_MS), 0);
        use crate::config::BarSpeed::*;
        assert_eq!([Calm, Normal, Quick].map(contact_duration), [264, 176, 106]);
        for pace in [Calm, Normal, Quick] {
            let duration = contact_duration(pace);
            assert!(settle_alpha(Duration::from_millis(duration / 2), duration) > 0);
            assert_eq!(settle_alpha(Duration::from_millis(duration), duration), 0);
        }
    }
}

struct Win {
    hwnd: HWND,
    dev: RenderDevice,
    _target: DesktopWindowTarget,
    content: SpriteVisual,
    surface: CompositionDrawingSurface,
    text: TextCache,
    view: View,
    hits: Vec<(RectF, Hit)>,
    unavailable: Vec<RectF>,
    controls: Vec<(RectF, Hit)>,
    focus: Option<Hit>,
    access: access::Access,
    pressed: Option<Hit>,
    settle: Option<(Hit, Instant, u64)>,
    last_dock_preview: Option<super::dock_preview::Sample>,
    /// Stable selected profile for the entire slider gesture, including
    /// the period before the first queued Dock preview sample.
    drag_theme: Option<String>,
    key_theme: Option<String>,
    /// A finger down: where, its last height, and whether it has dragged.
    finger: Option<((f32, f32), f32, bool)>,
    /// Windows will say when the mouse leaves.
    tracking: bool,
    scale: f32,
}

/// Opens the Settings window, or brings it forward if it is already open.
pub fn open(dev: &RenderDevice) {
    let open = OPEN.with(|o| o.get());
    if open != 0 {
        let h = HWND(open as *mut _);
        unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            raise(h);
        }
        return;
    }
    if let Err(e) = create(dev) {
        log::debug(&format!("settings window failed: {e}"));
    }
}

/// Something it shows has changed elsewhere.
pub fn refresh() {
    if let Some(w) = state(HWND(OPEN.get() as *mut _)) {
        w.redraw();
    }
}

/// The settings themselves mean something else now.
pub fn reread() {
    if let Some(w) = state(HWND(OPEN.get() as *mut _)) {
        w.replace_view_config(read_config());
        w.retitle();
        w.redraw();
    }
}

/// The app already validated and accepted this configuration. Reuse it
/// rather than racing a second disk read. An ACK of our own unchanged
/// visible state must not interrupt its earned feedback.
pub(crate) fn sync_accepted_config(cfg: &Config) {
    if let Some(w) = state(HWND(OPEN.get() as *mut _)) {
        let changed = w.view.cfg.theme_profile_id() != cfg.theme_profile_id() || !w.view.cfg.same_effective_settings(cfg);
        if changed {
            w.replace_view_config(cfg.clone());
            w.retitle();
            w.redraw();
        }
    }
}

fn work_area(monitor: HMONITOR) -> Option<RECT> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() }.then_some(info.rcWork)
}

fn fit_settings_rect(wanted: RECT, work: RECT) -> RECT {
    let w = (wanted.right - wanted.left).max(1).min((work.right - work.left).max(1));
    let h = (wanted.bottom - wanted.top).max(1).min((work.bottom - work.top).max(1));
    let x = wanted.left.clamp(work.left, (work.right - w).max(work.left));
    let y = wanted.top.clamp(work.top, (work.bottom - h).max(work.top));
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

fn minimum_settings_size(scale: f32, work: Option<RECT>) -> (i32, i32) {
    let desired = ((MIN_W * scale).round() as i32, (MIN_H * scale).round() as i32);
    work.map_or(desired, |r| (desired.0.min((r.right - r.left).max(1)), desired.1.min((r.bottom - r.top).max(1))))
}

fn create(dev: &RenderDevice) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            // The app icon (resource 1) on the title bar and taskbar button.
            hIcon: LoadIconW(Some(instance.into()), PCWSTR(1 as _)).unwrap_or_default(),
            hIconSm: LoadImageW(Some(instance.into()), PCWSTR(1 as _), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_DEFAULTCOLOR)
                .map(|h| HICON(h.0))
                .unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            &HSTRING::from(tr("Deskmate Settings")),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            START_W as i32,
            START_H as i32,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_ok() {
            r.right = r.left + (START_W * scale).round() as i32;
            r.bottom = r.top + (START_H * scale).round() as i32;
            let r = work_area(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)).map_or(r, |work| fit_settings_rect(r, work));
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        glass(hwnd);
        let win = Win::new(hwnd, dev.clone(), scale)?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(win)) as isize);
        OPEN.with(|o| o.set(hwnd.0 as isize));
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        raise(hwnd);
        if let Some(w) = state(hwnd) {
            w.layout();
        }
    }
    Ok(())
}

/// Brings the window to the front. Windows may refuse focus to a process
/// the user isn't using, so it is also lifted in the z-order directly.
pub fn raise(h: HWND) {
    unsafe {
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(h);
    }
}

/// Dark title bar and acrylic glass behind the whole window (gated on build).
pub fn glass(hwnd: HWND) {
    crate::platform::dwm::enable_window_backdrop(hwnd);
}

fn state(hwnd: HWND) -> Option<&'static mut Win> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Win;
    // SAFETY: set from Box::into_raw in `create`, cleared in WM_NCDESTROY; only
    // this window's procedure (one UI thread) touches it.
    unsafe { p.as_mut() }
}

fn own_capture_notice(releasing: isize, hwnd: isize, msg: u32) -> bool {
    releasing != 0 && releasing == hwnd && msg == WM_CAPTURECHANGED
}

fn release_owned_capture(hwnd: HWND) {
    if unsafe { GetCapture() } != hwnd { return; }
    let old = RELEASING.replace(hwnd.0 as isize);
    unsafe { let _ = ReleaseCapture(); }
    RELEASING.set(old);
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if crate::window::cursor::handle(hwnd, msg, wparam, lparam) {
        return LRESULT(1);
    }
    // A self-release already removed the gesture. Do not take a second &mut Win.
    if own_capture_notice(RELEASING.get(), hwnd.0 as isize, msg) { return LRESULT(0); }
    // Capture can synchronously notify the previous HWND; acquire before the
    // handler borrows Win. Its final owner is checked again on down and on up.
    if msg == WM_LBUTTONDOWN && state(hwnd).is_some_and(|w| touch::from_finger() || w.hit_at(w.dip(lparam)).is_some()) {
        unsafe { SetCapture(hwnd); }
    }
    if msg == WM_NCDESTROY {
        let p = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut Win;
        if !p.is_null() {
            let mut w = unsafe { Box::from_raw(p) };
            w.end_dock_preview(false);
            drop(w);
        }
        OPEN.with(|o| o.set(0));
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_GETMINMAXINFO {
        let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
        let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
        let work = work_area(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) });
        let (w, h) = minimum_settings_size(scale, work);
        info.ptMinTrackSize.x = w;
        info.ptMinTrackSize.y = h;
        return LRESULT(0);
    }
    // These two send the window messages before they return, so no `&mut Win`
    // may be held across them: it would be handed out twice, or freed in use.
    if msg == WM_CLOSE {
        let _ = unsafe { DestroyWindow(hwnd) };
        return LRESULT(0);
    }
    if msg == WM_DPICHANGED {
        if let Some(w) = state(hwnd) {
            w.scale = (wparam.0 & 0xFFFF) as f32 / 96.0;
        }
        let requested = unsafe { *(lparam.0 as *const RECT) };
        let monitor = unsafe { MonitorFromRect(&requested, MONITOR_DEFAULTTONEAREST) };
        let r = work_area(monitor).map_or(requested, |work| fit_settings_rect(requested, work));
        unsafe {
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        // Also when only the scale changed, and no WM_SIZE came.
        if let Some(w) = state(hwnd) {
            w.layout();
        }
        return LRESULT(0);
    }
    // No mutable Window reference escapes to COM, even if Windows sends back
    // another window message while registering a provider or notifying a client.
    if msg == WM_GETOBJECT
        && lparam.0 as i32 == UiaRootObjectId
        && let Some(root) = state(hwnd).map(|w| w.access.root())
    {
        return unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &root) };
    }
    if msg == access::NOTIFY {
        if let Some(notifications) = state(hwnd).map(|w| w.access.notifications()) {
            notifications.emit();
        }
        return LRESULT(0);
    }
    if msg == access::ACT {
        let pending = state(hwnd).map(|w| w.access.drain()).unwrap_or_default();
        for (id, action) in pending {
            if action == access::Action::Focus {
                let _ = unsafe { SetForegroundWindow(hwnd) };
            }
            if let Some(w) = state(hwnd) {
                w.access_action(id, action);
            }
        }
        return LRESULT(0);
    }
    match state(hwnd) {
        Some(w) => w.handle(msg, wparam, lparam).unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }),
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl Win {
    fn new(hwnd: HWND, dev: RenderDevice, scale: f32) -> Result<Win> {
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };
        let root = c.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
        target.SetRoot(&root)?;
        let content = c.CreateSpriteVisual()?;
        root.Children()?.InsertAtTop(&content)?;
        let surface = dev.create_surface(1.0, 1.0)?;
        Ok(Win {
            hwnd,
            dev,
            _target: target,
            content,
            surface,
            text: TextCache::default(),
            view: {
                let mut v = View {
                    notice: None,
                    pages: pages(),
                    page: 0,
                    cfg: Default::default(),
                    scroll: 0.0,
                    nav_scroll: 0.0,
                    measured: Default::default(),
                    drag: None,
                    provider: 0,
                    ptr: Pointer::default(),
                    size: (0.0, 0.0),
                };
                v.set_cfg(read_config());
                v
            },
            hits: Vec::new(),
            unavailable: Vec::new(),
            controls: Vec::new(),
            focus: None,
            access: access::Access::new(hwnd),
            pressed: None,
            settle: None,
            last_dock_preview: None,
            drag_theme: None,
            key_theme: None,
            finger: None,
            tracking: false,
            scale,
        })
    }

    /// Both reload entry points must quiesce an old press/drag before
    /// showing a different theme, even if its effective metric is equal.
    fn replace_view_config(&mut self, cfg: Config) {
        let theme_changed = self.view.cfg.theme_profile_id() != cfg.theme_profile_id();
        let changed = self.last_dock_preview.as_ref().is_some_and(|s|
            s.metric.current(&cfg.taskbar) != s.base
                || cfg.taskbar.shape != self.view.cfg.taskbar.shape
                || cfg.taskbar.edge != self.view.cfg.taskbar.edge
                || cfg.taskbar.monitors != self.view.cfg.taskbar.monitors
                || cfg.taskbar.enabled != self.view.cfg.taskbar.enabled
                || cfg.taskbar.preview != self.view.cfg.taskbar.preview);
        let deactivated = self.view.drag.is_some_and(|(i, _, _)| self.view.pages[self.view.page].rows.get(i)
            .is_none_or(|r| !r.control.available(&cfg)));
        if theme_changed || changed || deactivated { self.cancel_press(true); }
        if theme_changed || !self.view.cfg.same_effective_settings(&cfg) { self.settle = None; }
        self.view.set_cfg(cfg);
    }

    fn handle(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_SIZE => self.layout(),
            WM_ACTIVATE => {
                // Pick up edits made in the file or the island meanwhile.
                self.replace_view_config(read_config());
                self.redraw();
                return None;
            }
            WM_KEYDOWN if self.on_key(VIRTUAL_KEY(wparam.0 as u16), lparam) => {}
            WM_SETFOCUS => self.redraw(),
            WM_KILLFOCUS | WM_CANCELMODE => {
                self.settle = None;
                self.cancel_press(true);
                self.redraw();
            }
            WM_LBUTTONDOWN => {
                let at = self.dip(lparam);
                self.focus = None;
                self.cancel_press(false);
                self.settle = None;
                let hit = self.hit_at(at);
                let captured = unsafe { GetCapture() } == self.hwnd;
                let hit = hit.filter(|_| captured);
                self.view.ptr = Pointer { at: Some(at), down: hit.is_some() };
                if let Some(slider @ Hit::Slider(..)) = hit {
                    self.activate(slider, Some(at.0));
                } else {
                    if captured && touch::from_finger() { self.finger = Some((at, at.1, false)); }
                    self.pressed = hit;
                    self.redraw();
                }
            }
            WM_MOUSEMOVE if self.finger.is_some() => {
                let (x, y) = self.dip(lparam);
                if let Some(((sx, sy), last, moved)) = self.finger.as_mut() {
                    *moved = *moved || touch::is_drag(x - *sx, y - *sy);
                    if *moved {
                        // The page follows the finger, and nothing stays pressed.
                        self.pressed = None;
                        self.view.scroll -= y - *last;
                        *last = y;
                        self.view.ptr = Pointer::default();
                        self.redraw();
                    }
                }
            }
            WM_CAPTURECHANGED => {
                if self.cancel_press(false) { self.redraw(); }
            }
            WM_MOUSEMOVE if self.view.drag.is_some() => self.on_drag(self.dip(lparam).0),
            WM_LBUTTONUP if self.view.drag.is_some() => self.on_drag_end(self.dip(lparam).0),
            WM_MOUSEMOVE => self.on_hover(self.dip(lparam), wparam.0 & MK_LBUTTON != 0),
            WM_LBUTTONUP => {
                let at = self.dip(lparam);
                let target = released_action(self.pressed.take(), self.hit_at(at)).filter(|_| unsafe { GetCapture() } == self.hwnd);
                let finger = self.finger.take().is_some();
                self.view.ptr.down = false;
                release_owned_capture(self.hwnd);
                self.view.ptr = if finger { Pointer::default() } else { Pointer { at: Some(at), down: false } };
                if let Some(hit) = target { self.activate(hit, None); } else { self.redraw(); }
            }
            WM_MOUSELEAVE => self.on_leave(),
            WM_MOUSEWHEEL => {
                self.cancel_press(true);
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
                self.view.scroll_wheel(delta / 120.0 * WHEEL_STEP);
                self.redraw();
            }
            WM_TIMER if wparam.0 == TIMER_DOCK_PREVIEW => {
                if unsafe { GetCapture() } == self.hwnd && self.view.drag.is_some() {
                    self.publish_dock_preview();
                } else {
                    self.end_dock_preview(false);
                }
            }
            WM_TIMER if wparam.0 == TIMER_CONTACT => {
                if self.settle.as_ref().is_none_or(|(_, t, duration)| settle_alpha(t.elapsed(), *duration) == 0) || !crate::window::motion::enabled() {
                    self.settle = None;
                    unsafe { let _ = KillTimer(Some(self.hwnd), TIMER_CONTACT); }
                }
                self.redraw();
            }
            WM_TIMER if wparam.0 == TIMER_CHECK => {
                if feeds::check() != Check::Checking {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_CHECK);
                    }
                }
                self.redraw();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn dip(&self, lparam: LPARAM) -> (f32, f32) {
        let x = (lparam.0 & 0xFFFF) as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    /// The mouse moved: redraws only when it is over something else now.
    fn on_hover(&mut self, at: (f32, f32), down: bool) {
        if touch::from_finger() {
            return;
        }
        self.track_leave();
        let was = (under(&self.hits, self.view.ptr.at), self.view.ptr.down);
        use crate::window::cursor::{self, Target};
        let hit = self.hits.iter().rev().find(|(r, _)| r.contains(at.0, at.1)).map(|(_, h)| h);
        cursor::hover(self.hwnd, match hit {
            Some(Hit::Slider(..)) => Target::Slider,
            None if self.unavailable.iter().any(|r| r.contains(at.0, at.1)) => Target::Disabled,
            other => Target::button(other.is_some()),
        });
        let down = down && self.pressed.is_some() && self.pressed.as_ref() == hit;
        self.view.ptr = Pointer { at: Some(at), down };
        if (under(&self.hits, self.view.ptr.at), down) != was {
            self.redraw();
        }
    }

    fn on_leave(&mut self) {
        self.tracking = false;
        let was = under(&self.hits, self.view.ptr.at);
        self.view.ptr = Pointer::default();
        if was.is_some() {
            self.redraw();
        }
    }

    /// Asks Windows for WM_MOUSELEAVE, once each time the mouse comes in.
    fn track_leave(&mut self) {
        if self.tracking {
            return;
        }
        let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
        self.tracking = unsafe { TrackMouseEvent(&mut t).is_ok() };
    }

    /// Matches the drawing surface to the client area and redraws.
    fn layout(&mut self) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        let (pw, ph) = ((r.right - r.left).max(1) as f32, (r.bottom - r.top).max(1) as f32);
        if (pw, ph) != (self.view.size.0 * self.scale, self.view.size.1 * self.scale) || self.view.size.0 == 0.0 {
            if self.last_dock_preview.is_some() { self.cancel_press(true); }
            if let Err(e) = self.resize(pw, ph) {
                log::debug(&format!("settings resize failed: {e}"));
                return;
            }
            self.view.size = (pw / self.scale, ph / self.scale);
        }
        self.redraw();
    }

    fn resize(&mut self, pw: f32, ph: f32) -> Result<()> {
        self.surface = self.dev.create_surface(pw, ph)?;
        let brush = self.dev.compositor.CreateSurfaceBrushWithSurface(&self.surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        self.content.SetBrush(&brush)?;
        self.content.SetSize(Vector2 { x: pw, y: ph })
    }

    fn redraw(&mut self) {

        let accent = self.view.cfg.active_theme().accent;
        let theme = Theme { text: WHITE, subtext: faint(0x9E), accent: Rgba(accent.0, accent.1, accent.2, 0xFF), ..Theme::default() };
        let mut hits = Vec::new();
        let surface = self.surface.clone();
        let dwrite = self.dev.dwrite.clone();
        self.view.clamp_scroll();
        // Before Windows 11 22H2 there is no acrylic behind a whole window.
        let blur = crate::render::blur_available() && crate::support::system_backdrop();
        let view = &self.view;
        let focus = self.focus.as_ref().filter(|_| unsafe { GetFocus() } == self.hwnd);
        let res = draw_on(&surface, &dwrite, &self.text, &theme, self.scale, |p| {
            view.draw_controls(p, !blur, &mut hits);
            // Inset static contact and a short edge-settle after a confirmed action.
            let local = self.pressed.as_ref().filter(|_| view.ptr.down).map(|h| (h, 188u8, None))
                .or_else(|| self.settle.as_ref().filter(|_| crate::window::motion::enabled()).map(|(h, t, duration)| {
                    let elapsed = t.elapsed();
                    (h, settle_alpha(elapsed, *duration), Some((elapsed.as_secs_f32()*1000.0 / (*duration).max(1) as f32).clamp(0.0, 1.0)))
                }));
            if let Some((h, alpha, progress)) = local.filter(|(_, alpha, _)| *alpha > 0)
                && let Some((r, actual)) = hits.iter().rev().find(|(_, a)| h.same_control(a))
                && let Some(r) = view.clip_hit(*r, actual).filter(|r| r.w >= 12.0 && r.h >= 8.0)
            {
                let c = theme.accent;
                if view.cfg.notch_arcade_ace() {
                    paint_arcade_contact(p, r, progress, c, alpha);
                } else {
                    let w = (r.w * 0.36).clamp(8.0, 24.0);
                    p.round_rect(RectF { x: r.x + (r.w - w) * 0.5, y: r.y + r.h - 3.5, w, h: 2.0 }, 1.0, Rgba(c.0,c.1,c.2,alpha));
                }
            }
            if let Some((r, hit)) = focus.and_then(|f| hits.iter().find(|(_, h)| f.same_control(h)))
                && let Some(r) = view.clip_hit(*r, hit)
            {
                p.round_rect_stroke(r.inset(2.0), R_CONTROL, 2.0, WHITE);
            }
        });
        if let Err(e) = res {
            log::debug(&format!("settings draw failed: {e}"));
        }
        let interactive = |h: &Hit| !matches!(h, Hit::Unavailable(_));
        self.hits = hits.iter().filter(|(_, h)| interactive(h)).filter_map(|(r, hit)| view.clip_hit(*r, hit).map(|r| (r, hit.clone()))).collect();
        self.unavailable.clear();
        self.unavailable.extend(hits.iter().filter(|(_, h)| !interactive(h)).filter_map(|(r, h)| view.clip_hit(*r, h)));
        let busy = self.hits.iter().any(|(_, h)| matches!(h, Hit::CheckUpdate) && matches!(crate::update::status(), Status::Looking))
            || (self.hits.iter().any(|(_, h)| matches!(h, Hit::Cal(_))) && feeds::checking());
        crate::window::cursor::working(self.hwnd, busy);
        self.access.sync(view, self.scale, &hits, focus);
        self.view.clamp_scroll();
        self.controls = hits.into_iter().filter(|(_, h)| interactive(h)).collect();
    }

    fn access_action(&mut self, id: i32, action: access::Action) {
        let Some(hit) = self.access.hit(id) else { return };
        match action {
            access::Action::Focus => {
                if let Some(i) = self.controls.iter().position(|(_, h)| h.same_control(&hit)) {
                    self.focus_control(i);
                }
            }
            access::Action::Activate => self.activate(hit, None),
            access::Action::Slide(value) => {
                if let Hit::Slider(i, _) = hit {
                    self.set_slider(i, value);
                }
            }
        }
    }

    fn focus_control(&mut self, i: usize) {
        let Some((r, hit)) = self.controls.get(i).cloned() else { return };
        self.view.reveal(r, &hit);
        self.focus = Some(hit);
        self.redraw();
    }

    fn on_key(&mut self, key: VIRTUAL_KEY, lparam: LPARAM) -> bool {
        if matches!(key, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END)
            && !slider_key_repeat(&mut self.key_theme, self.view.cfg.theme_profile_id(), lparam.0 & (1 << 30) != 0) {
            return true;
        }
        let current = self.focus.as_ref().and_then(|focus| self.controls.iter().position(|(_, h)| h.same_control(focus)));
        match key {
            VK_ESCAPE if self.cancel_press(true) => self.redraw(),
            VK_TAB => {
                let back = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
                if let Some(i) = next_control(current, self.controls.len(), back) {
                    self.focus_control(i);
                }
            }
            VK_RETURN | VK_SPACE => {
                // Holding Enter must not toggle options repeatedly or open many windows.
                if lparam.0 & (1 << 30) == 0
                    && let Some((_, hit)) = current.and_then(|i| self.controls.get(i).cloned())
                {
                    self.activate(hit, None);
                }
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END => {
                if let Some((_, Hit::Slider(i, _))) = current.and_then(|i| self.controls.get(i)) {
                    let i = *i;
                    if let Some((_, _, min, max, step, value)) = self.view.slider_info(i) {
                        let value = match key {
                            VK_HOME => min,
                            VK_END => max,
                            VK_LEFT | VK_DOWN => value - step,
                            _ => value + step,
                        };
                        self.set_slider(i, value);
                    }
                } else {
                    let next = match key {
                        VK_HOME => (!self.controls.is_empty()).then_some(0),
                        VK_END => self.controls.len().checked_sub(1),
                        _ => next_control(current, self.controls.len(), matches!(key, VK_LEFT | VK_UP)),
                    };
                    if let Some(i) = next {
                        self.focus_control(i);
                    }
                }
            }
            VK_NEXT | VK_PRIOR => {
                let page = (self.view.size.1 - TOP - 16.0).max(WHEEL_STEP);
                self.view.scroll += if key == VK_NEXT { page } else { -page };
                self.redraw();
            }
            _ => return false,
        }
        true
    }

    fn set_slider(&mut self, i: usize, value: f32) {
        if let Some((t, k, min, max, step, base)) = self.view.slider_info(i) {
            let value = slider_value((value - min) / (max - min), min, max, step);
            self.settle = None;
            if unchanged_visual_slider(t, k, value, base) { self.redraw(); return; }
            let cue = self.controls.iter().find(|(_, h)| matches!(h, Hit::Slider(n, _) if *n == i)).map(|(_, h)| h.clone());
            let accepted = self.write(t, k, &slider_toml(value, step));
            if self.view.cfg.notch_arcade_ace() && value != base && accepted {
                self.confirm_contact(cue);
            }
            self.redraw();
        }
    }

    /// What is under (`x`, `y`): the topmost hit.
    fn hit_at(&self, (x, y): (f32, f32)) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h.clone())
    }

    fn cancel_press(&mut self, release: bool) -> bool {
        // No commit on capture loss. Restore the last confirmed slider value.
        let had = self.pressed.take().is_some() | self.finger.take().is_some() | self.view.drag.take().is_some() | self.view.ptr.down;
        self.drag_theme = None;
        self.key_theme = None;
        self.view.ptr.down = false;
        self.end_dock_preview(false);
        if release { release_owned_capture(self.hwnd); }
        had
    }

    fn activate(&mut self, hit: Hit, pointer_x: Option<f32>) {
        let previous_page = self.view.page;
        let mut accepted = false;
        self.settle = None;
        let cue = match &hit {
            Hit::Nav(i) if *i != self.view.page => Some(hit.clone()),
            Hit::Toggle(..) | Hit::Panel(..) | Hit::MoveTab(..) => Some(hit.clone()),
            Hit::Choice(..) | Hit::Theme(..) | Hit::Language(..) | Hit::Unmute(..)
                if self.view.cfg.notch_arcade_ace() => Some(hit.clone()),
            _ => None,
        };
        match hit {
            Hit::Nav(i) => {
                if self.view.notice.take().is_some() { self.retitle(); }
                self.view.page = i;
                self.view.scroll = 0.0;
            }
            Hit::Toggle("taskbar", "autohide", on) => accepted = self.write_all("taskbar", super::edit::dock_autohide_keys(on)),
            Hit::Toggle(t, k, on) => accepted = self.write(t, k, &on.to_string()),
            Hit::Choice(t, k, v) => accepted = self.write(t, k, &toml_string(v)),
            Hit::Panel(name, on) => {
                let list = toggle_panel(&self.view.cfg.panels, name, on);
                if list.is_empty() {
                    self.view.notice = Some(Notice::LastTab);
                    self.retitle();
                    self.redraw();
                    return;
                }
                let panel_changed = list != self.view.cfg.panels;
                accepted = self.write_all("", &[("panels", &toml_array(&list)), ("panels_version", &config::PANELS_VERSION.to_string())]) && panel_changed;
            }
            Hit::MoveTab(name, by) => {
                let list = move_panel(&self.view.cfg.panels, name, by);
                let panel_changed = list != self.view.cfg.panels;
                accepted = self.write_all("", &[("panels", &toml_array(&list)), ("panels_version", &config::PANELS_VERSION.to_string())]) && panel_changed;
            }
            Hit::Theme(name) => accepted = self.write("", "theme", &toml_string(&name)),
            Hit::Language(code) => accepted = self.write("general", "language", &toml_string(code)),
            Hit::Unmute(app) => {
                let list: Vec<String> = self.view.cfg.notifications.muted_apps.iter().filter(|a| **a != app).cloned().collect();
                accepted = self.write("notifications", "muted_apps", &toml_array(&list));
            }
            Hit::OpenData => shell_open(&config::data_dir().to_string_lossy()),
            Hit::OpenConfig => shell_open(&config::config_path().to_string_lossy()),
            Hit::Project => shell_open(crate::update::PAGE),
            Hit::CheckUpdate => crate::update::check_now(),
            Hit::InstallUpdate => crate::update::ask_install(),
            Hit::Uninstall => uninstall(),
            Hit::Unavailable(_) => return,
            Hit::Slider(i, track) => {
                let Some(x) = pointer_x else { return };
                if unsafe { GetCapture() } != self.hwnd { return; }
                self.drag_theme = Some(self.view.cfg.theme_profile_id().to_owned());
                self.view.drag = Some((i, track, 0.0));
                self.on_drag(x);
                return;
            }
            Hit::Cal(h) => self.on_calendar(h),
        }
        if previous_page != self.view.page || accepted {
            let cue=cue.filter(|h| !matches!(h, Hit::Choice(..)|Hit::Theme(..)|Hit::Language(..)|Hit::Unmute(..))
                || self.view.cfg.notch_arcade_ace());
            self.confirm_contact(cue);
        }
        self.redraw();
    }

    /// Only called after an accepted state change, never for a failed save
    /// or unchanged selection. The persistent value/focus remains sufficient
    /// when Windows motion effects are off.
    fn confirm_contact(&mut self, cue: Option<Hit>) {
        if let Some(h) = cue.filter(|_| self.view.notice.is_none() && crate::window::motion::enabled()) {
            if unsafe { SetTimer(Some(self.hwnd), TIMER_CONTACT, 24, None) } != 0 {
                self.settle = Some((h, Instant::now(), contact_duration(self.view.cfg.taskbar.speed)));
            }
        }
    }

    fn on_calendar(&mut self, h: CalHit) {
        match h {
            CalHit::Provider(i) => self.view.provider = i,
            CalHit::Open(i) => shell_open(PROVIDERS[i.min(PROVIDERS.len() - 1)].page),
            CalHit::Paste => {
                // Only on a press: the clipboard is read once and not kept.
                let text = crate::clipboard::watch::read_text(self.hwnd).unwrap_or_default();
                feeds::add(&text);
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_CHECK, CHECK_MS, None);
                }
            }
            CalHit::Remove(i) => {
                self.access.forget_calendar_removals();
                feeds::remove(i);
            }
        }
    }

    fn on_drag(&mut self, x: f32) {
        let Some((i, track, _)) = self.view.drag else { return };
        if self.drag_theme.as_deref() != Some(self.view.cfg.theme_profile_id()) {
            self.cancel_press(true);
            self.redraw();
            return;
        }
        let Some((_, _, min, max, step)) = self.view.slider_of(i) else { return };
        let v = slider_value((x - track.x) / track.w, min, max, step);
        let changed = self.view.drag.is_none_or(|(_, _, previous)| previous != v);
        self.view.drag = Some((i, track, v));
        if self.last_dock_preview.is_none() && self.publish_dock_preview() {
            if unsafe { SetTimer(Some(self.hwnd), TIMER_DOCK_PREVIEW, DOCK_PREVIEW_MS, None) } == 0 {
                // Without a timer, the first preview still works; it ends on release.
                log::debug("settings: dock preview timer unavailable");
            }
        }
        if changed { self.redraw(); }
    }

    fn publish_dock_preview(&mut self) -> bool {
        use super::dock_preview::{Metric, Request, Sample};
        let Some((i, _, value)) = self.view.drag else { return false };
        let Some((table, key, _, _, _, base)) = self.view.slider_info(i) else { return false };
        let Some(metric) = Metric::from_key(table, key) else { return false };
        if self.last_dock_preview.is_none() && base == value { return false; }
        let Some(theme) = self.drag_theme.as_ref().filter(|t| t.as_str() == self.view.cfg.theme_profile_id()) else { return false; };
        let sample = Sample { metric, value, base, theme: theme.clone() };
        if self.last_dock_preview.as_ref() == Some(&sample) { return false; }
        self.last_dock_preview = Some(sample.clone());
        super::dock_preview::queue(Request::Preview(sample));
        true
    }

    fn end_dock_preview(&mut self, reload: bool) {
        if let Some(sample) = self.last_dock_preview.take() {
            unsafe { let _ = KillTimer(Some(self.hwnd), TIMER_DOCK_PREVIEW); }
            super::dock_preview::queue(super::dock_preview::Request::End { reload, theme: sample.theme });
        }
    }

    fn on_drag_end(&mut self, x: f32) {
        // Taken before letting go, which runs WM_CAPTURECHANGED at once.
        let drag = self.view.drag.take().filter(|_| unsafe { GetCapture() } == self.hwnd);
        let theme = self.drag_theme.take();
        release_owned_capture(self.hwnd);
        // A finger leaves nothing under it to light up.
        self.view.ptr = if touch::from_finger() { Pointer::default() } else { Pointer { down: false, ..self.view.ptr } };
        let Some((i, track, _)) = drag else { self.end_dock_preview(false); self.redraw(); return };
        let Some(theme) = theme.filter(|t| t == self.view.cfg.theme_profile_id()) else {
            self.end_dock_preview(false);
            self.redraw();
            return;
        };
        if let Some((t, k, min, max, step, base)) = self.view.slider_info(i) {
            self.settle = None;
            // The mouse-up position is authoritative even if Windows coalesced the last move.
            let v = slider_value((x - track.x) / track.w, min, max, step);
            let metric = super::dock_preview::Metric::from_key(t, k);
            let base = metric.map_or(base, |metric| self.last_dock_preview.as_ref()
                .filter(|s| s.metric == metric && s.theme == theme).map_or(base, |s| s.base));
            if unchanged_visual_slider(t, k, v, base) {
                self.end_dock_preview(false);
                self.redraw();
                return;
            }
            let value = slider_toml(v, step);
            let accepted = if let Some(metric) = metric {
                let result = super::edit::save_metric(t, k, &value, metric, base, &theme);
                self.accept_write(result)
            } else {
                let result = super::edit::save_keys_for_theme(t, &[(k, &value)], &theme);
                self.accept_write(result)
            };
            if self.view.cfg.notch_arcade_ace() && accepted {
                self.confirm_contact(Some(Hit::Slider(i, track)));
            }
        }
        self.end_dock_preview(true);
        self.redraw();
    }

    /// Sets one key in config.toml (the island reloads it by itself).
    fn write(&mut self, table: &str, key: &str, value: &str) -> bool {
        self.write_all(table, &[(key, value)])
    }

    /// The title bar, in the current language.
    fn retitle(&self) {
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(self.view.window_name()));
        }
    }

    fn write_all(&mut self, table: &str, keys: &[(&str, &str)]) -> bool {
        let result = super::edit::save_keys_for_theme(table, keys, self.view.cfg.theme_profile_id());
        self.accept_write(result)
    }

    fn accept_write(&mut self, result: std::result::Result<super::edit::SaveReceipt, String>) -> bool {
        match result {
            Ok(receipt) => {
                let changed=receipt.changed;
                let c=receipt.config;
                if self.view.cfg.theme_profile_id() != c.theme_profile_id() { self.key_theme = None; }
                // The words change at once; the island follows when it reads the file.
                let lang = crate::i18n::apply(&c.general.language);
                let recovered = self.view.notice.take().is_some();
                self.view.set_cfg(c);
                if lang || recovered { self.retitle(); }
                changed
            }
            Err(e) => {
                self.settle = None;
                self.view.notice = Some(Notice::WriteError);
                self.retitle();
                log::debug(&format!("settings: {e}"));
                false
            }
        }
    }
}

/// Exercise actual Settings HWND messages on the private desktop only.
#[cfg(test)]
pub(crate) fn owned_dock_slider_gesture(dev: &RenderDevice, cfg: &Config,
    mut received: impl FnMut(super::dock_preview::Request)) {
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
    use super::dock_preview::{self, Request};
    assert!(std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").is_ok_and(|s| s.starts_with("DotDeskmateQa-Notes-")));
    assert_eq!(OPEN.get(), 0);
    assert!(dock_preview::take().is_none());
    let before = std::fs::read(config::config_path()).ok();
    let owner = cfg.theme_profile_id().to_owned();
    create(dev).unwrap();
    let hwnd = HWND(OPEN.get() as *mut _);
    struct Close(HWND);
    impl Drop for Close { fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.0); } } }
    let _close = Close(hwnd);
    let (track, scale) = {
        let w = state(hwnd).unwrap();
        w.view.set_cfg(cfg.clone());
        w.view.page = w.view.pages.iter().position(|page| page.rows.iter().any(|r|
            matches!(r.control, Control::Slider { table: "taskbar", key: "height", .. }))).unwrap();
        w.redraw();
        let pos = w.controls.iter().position(|(_, h)| matches!(h, Hit::Slider(i, _) if
            w.view.slider_of(*i).is_some_and(|(t,k,..)| t == "taskbar" && k == "height"))).unwrap();
        w.focus_control(pos);
        let (_, hit) = w.hits.iter().find(|(_,h)| matches!(h, Hit::Slider(i, _) if
            w.view.slider_of(*i).is_some_and(|(t,k,..)| t == "taskbar" && k == "height"))).unwrap();
        let Hit::Slider(_, track) = hit else { unreachable!() };
        (*track, w.scale)
    };
    let point = |f: f32| {
        let x = ((track.x + f * track.w) * scale).round() as i16;
        let y = ((track.y + track.h * 0.5) * scale).round() as i16;
        LPARAM(((y as u16 as u32) << 16 | x as u16 as u32) as isize)
    };
    unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(MK_LBUTTON)), Some(point(0.75))); }
    assert!(unsafe { GetCapture() } == hwnd, "private Settings captured slider");
    assert!(state(hwnd).unwrap().view.drag.is_some());
    let first = dock_preview::take().expect("preview queued on down");
    assert!(matches!(&first, Request::Preview(s) if s.theme == owner)); received(first.clone());
    unsafe {
        SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(MK_LBUTTON)), Some(point(0.25)));
        SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_DOCK_PREVIEW)), Some(LPARAM(0)));
    }
    let second = dock_preview::take().expect("latest preview on timer");
    assert_ne!(first, second); received(second);
    unsafe { SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_ESCAPE.0 as usize)), Some(LPARAM(0))); }
    let canceled = Request::End { reload: false, theme: owner.clone() };
    assert_eq!(dock_preview::take(), Some(canceled.clone()));
    received(canceled);
    assert!(unsafe { GetCapture() } != hwnd);
    unsafe { SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_DOCK_PREVIEW)), Some(LPARAM(0))); }
    assert!(dock_preview::take().is_none(), "stale timer cannot resurrect canceled gesture");
    assert_eq!(std::fs::read(config::config_path()).ok(), before, "preview and cancel did not write settings");

    // Only the disposable native test executable's adjacent config can be
    // written. Verify an actual mouse-up without a last move saves UP.x.
    let path = config::config_path();
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    assert!(dir.to_string_lossy().contains("DeskmateNotesFormatQA-20261221-202056876"));
    assert_eq!(path, dir.join("data").join("config.toml"));
    struct Restore(std::path::PathBuf, Option<Vec<u8>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(bytes) = &self.1 { std::fs::write(&self.0, bytes).unwrap(); }
            else if self.0.exists() { std::fs::remove_file(&self.0).unwrap(); }
        }
    }
    let _restore = Restore(path.clone(), before);
    let original_height = cfg.taskbar.height_set();
    std::fs::write(&path, format!("theme = {}\n[taskbar]\nheight = {original_height}\n", toml_string(&owner))).unwrap();
    state(hwnd).unwrap().view.set_cfg(cfg.clone());
    state(hwnd).unwrap().redraw();
    unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(MK_LBUTTON)), Some(point(0.75))); }
    let first = dock_preview::take().expect("second gesture preview");
    received(first);
    assert_eq!(crate::config::parse(&std::fs::read_to_string(&path).unwrap()).unwrap().taskbar.height_set(), cfg.taskbar.height_set());
    // No MOVE after down; the release itself is at the 0.9 position.
    unsafe { SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(point(0.9))); }
    let saved_text = std::fs::read_to_string(&path).unwrap();
    let saved = crate::config::parse(&saved_text).unwrap().taskbar.height_set();
    let expected = slider_value(0.9, crate::config::DOCK_MIN, crate::config::DOCK_MAX, 2.0);
    assert_eq!(saved, expected, "mouse-up coordinate, not last preview, is persisted");
    let raw: toml::Table = toml::from_str(&saved_text).unwrap();
    assert_eq!(raw["taskbar"]["height"].as_float().or_else(|| raw["taskbar"]["height"].as_integer().map(|n| n as f64)), Some(original_height as f64));
    let saved_profile = &raw["theme_profiles"][owner.as_str()]["taskbar"]["height"];
    assert_eq!(saved_profile.as_float().or_else(|| saved_profile.as_integer().map(|n| n as f64)), Some(expected as f64));
    let committed = Request::End { reload: true, theme: owner.clone() };
    assert_eq!(dock_preview::take(), Some(committed.clone()));
    received(committed);
    assert!(unsafe { GetCapture() } != hwnd);

    // A same-height theme switch during a live slider drag cancels it.
    // Only this private test's owned adjacent config is changed.
    unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(MK_LBUTTON)), Some(point(0.25))); }
    assert!(state(hwnd).unwrap().view.drag.is_some());
    let preview = dock_preview::take().expect("third gesture preview");
    assert!(matches!(&preview, Request::Preview(s) if s.theme == owner));
    // This gesture tests Settings and its actual latest-only queue. The
    // host fixture independently tests theme switching on its own baseline;
    // it has not adopted our disposable file's just-saved height.
    let other = if owner == "light" { "black" } else { "light" };
    let switched = format!("theme = {}\n[taskbar]\nheight = {saved}\n", toml_string(other));
    std::fs::write(&path, &switched).unwrap();
    reread();
    assert!(state(hwnd).unwrap().view.drag.is_none());
    assert!(unsafe { GetCapture() } != hwnd);
    let canceled = Request::End { reload: false, theme: owner };
    assert_eq!(dock_preview::take(), Some(canceled));
    unsafe { SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(point(0.75))); }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), switched);
    assert!(dock_preview::take().is_none(), "stale mouse-up must not resume a canceled preview");
}

fn read_config() -> Config {
    let text = std::fs::read_to_string(config::config_path()).unwrap_or_default();
    config::parse(&text).unwrap_or_default()
}

/// Opens the window that removes Deskmate; it asks before doing anything
/// and offers to keep the settings.
fn uninstall() {
    if crate::store::STORE {
        return shell_open("ms-settings:appsfeatures");
    }
    let started = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(crate::setup::UNINSTALL).spawn());
    if let Err(e) = started {
        log::debug(&format!("starting the uninstall failed: {e}"));
        shell_open("ms-settings:appsfeatures");
    }
}

fn shell_open(path: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL);
    }
}

/// The place of the topmost thing under the pointer, if any.
fn under(hits: &[(RectF, Hit)], at: Option<(f32, f32)>) -> Option<RectF> {
    let (x, y) = at?;
    hits.iter().rev().map(|(r, _)| *r).find(|r| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h)
}
