//! Our own taskbar, replacing Windows' (see CLAUDE.md, "The dock").
//!
//! A thread-local `Host` on the UI thread owns the bars. `App` calls in
//! with `sync`/`on_event`/`on_foreground`/`on_displays_changed`/`shutdown`;
//! every taskbar window procedure calls `route`.
//!
//! Re-entrancy: Win32 calls the host makes (moving or destroying a window,
//! app-bar messages) can send messages straight back into a bar's window
//! procedure. While the host is busy those go to `DefWindowProc`, and work
//! that must not be lost (a sync, the clock tick) is queued and run once
//! the outer call returns.

mod access;
pub(crate) mod desktop;
mod appbar;
mod motion;
mod windows_quick;
pub mod badges;
pub mod bar;
mod app_menu;
mod buttons;
mod menus;
mod messages;
mod panes;
mod shell_bar;
mod show_desktop;
mod start_host;
mod start_key;
mod status;
mod card;
mod gold;
pub mod cal_flyout;
pub mod clock;
mod drag;
pub mod drop;
pub mod explorer;
pub mod flyout;
pub mod geometry;
pub mod hide;
pub mod icons;
pub mod layout;
pub mod lens;
pub mod netwatch;
pub mod numkeys;
pub mod peek;
mod peekbar;
pub mod pins;
pub mod power;
pub mod quick;
mod ripple;
mod reflow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DetachedDockMotion { Launched, Restore, Minimize }

/// Only the dedicated Notes window opts in; the global observer deliberately ignores our process.
pub(crate) fn detached_prepare_motion(hwnd: HWND) {
    let Some(app) = crate::window::notes::detached_app(hwnd) else { return };
    let (custom, keep_native) = enter(|slot| slot.as_ref().map(|h| (h.detached_custom_motion_enabled(app),h.cfg.window_effect==crate::config::WindowEffect::Casino)).unwrap_or((false,false))).unwrap_or((false,false));
    crate::window::notes::sync_custom_motion_with_native(app, custom, keep_native);
}

pub(crate) fn detached_sample(hwnd: HWND, generation: u64) {
    run(Deferred::OwnedDetachedSample(hwnd.0 as isize, generation));
}
pub(crate) fn cancel_detached_open(hwnd:HWND,generation:u64) { run(Deferred::OwnedDetachedCancel(hwnd.0 as isize,generation)); }
pub(crate) fn detached_closed(hwnd: HWND, generation: u64) {
    run(Deferred::OwnedDetachedClosed(hwnd.0 as isize, generation));
}
pub(crate) fn detached_dock_motion(hwnd: HWND, generation: u64, source: isize, kind: DetachedDockMotion) -> bool {
    enter(|slot| slot.as_mut().is_some_and(|host| host.owned_detached_dock(hwnd, generation, source, kind))).unwrap_or(false)
}
pub mod start;
mod start_context;
pub mod tasks;
mod task_watch;
mod tip;
pub mod tray;
mod traybar;
mod tuck;
pub mod watchdog;
pub mod winwatch;
mod window_motion;
#[cfg(test)]
mod dock_settings_fixture;
#[cfg(test)]
pub(crate) mod notes_dock_fixture;
pub mod workarea;

use std::cell::{Cell, RefCell};

thread_local! {
    /// How long the dock's animations take next to the usual ones (see
    /// `BarSpeed`), for the popups it opens.
    static PACE: Cell<f32> = const { Cell::new(1.0) };
}

/// The dock's animation pace, for a popup's visual.
pub(super) fn pace() -> f32 {
    PACE.with(Cell::get)
}
use std::collections::{HashMap, VecDeque};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Power::{HPOWERNOTIFY, RegisterPowerSettingNotification, UnregisterPowerSettingNotification};
use windows::Win32::System::SystemServices::{GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING, MK_LBUTTON};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_LWIN, VK_SHIFT};

use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_WINDOW_HANDLE, GetCursorPos, HSHELL_GETMINRECT, HWND_BROADCAST, KillTimer, PBT_POWERSETTINGCHANGE, PostMessageW, RegisterWindowMessageW, SPI_SETWORKAREA,
    SetTimer, WM_CLOSE, WM_SETTINGCHANGE, WM_LBUTTONUP, WM_MBUTTONUP, WM_CAPTURECHANGED, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_POWERBROADCAST,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER,
};

use windows::core::w;

use crate::config::{BatteryOpens, Config, TaskbarCfg, Theme};
use crate::controls::audio::Audio;
use crate::controls::tiles::volume_glyph;
use crate::controls::service::ControlsState;
use crate::platform::win_facts::send_keys;
use crate::events::{AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_NUMBER, WM_APP_SHOW_DESKTOP, WM_APP_START, WM_APP_TASKS, WM_APP_DOCK_WINDOW};
use crate::events::WM_APP_APPBAR;
use windows::Win32::UI::Shell::{ABN_FULLSCREENAPP, ABN_POSCHANGED};
use crate::layout::RectI;
use crate::log;
use crate::monitors::{self, MonitorInfo};
use crate::net;
use crate::notifications::store::{NotifItem, NotifKey};
use crate::popups::volume_keys::next_level;
use crate::render::device::RenderDevice;
use crate::ui::painter::TextCache;
use bar::{Bar, BarHit, BarScene, Mic, NetLook};
use geometry::Side;
use hide::Place;
use tasks::{ShellEvent, TaskList};
use explorer::{PendingTakeover, Takeover};
use watchdog::Readiness;

/// Redraws the clock at the top of each minute (on the first bar).
const TIMER_CLOCK: usize = 1;
/// Drops flyouts once their closing fade is over.
const TIMER_FADE: usize = 2;
/// After Explorer came back: hides its taskbar again as it finishes starting.
const TIMER_EXPLORER: usize = 5;
const TIMER_TAKEOVER: usize = 22;
const TIMER_PAINT_HEALTH: usize = 27;
const PAINT_RETRY_MS: u32 = 240;
const TIMER_DOCK_POINTER: usize = 28;
const TIMER_APPBAR_POSITION: usize = 29;
const DOCK_POINTER_MS: u32 = 50;
const DOCK_TOP_CHECK_MS: u64 = 250;
const SPACE_VERIFY_COOLDOWN_MS: u64 = 2000;
/// The next frame of the icons growing or shrinking.
const TIMER_LENS: usize = 7;
/// A second look at the windows; see `look_again`.
const TIMER_LOOK: usize = 8;
/// Waits briefly after Win comes up to see whether another app handled it.
const TIMER_START_KEY: usize = 12;
/// A work area change the guard held back, tried again (issue #9).
const TIMER_SPACE: usize = 9;
const TIMER_REFLOW: usize = 32;
const TIMER_DEAD: usize = 13;
/// Frames of the icons' motions (`motion`).
const TIMER_MOTION: usize = 18;
const DEAD_MS: u32 = 1000;
const DEAD_LOOKS: u32 = 4;
const LOOK_MS: u32 = 500;
const START_SETTLE_MS: u32 = 50;
const EXPLORER_MS: u32 = 500;
const EXPLORER_LOOKS: u32 = 20;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_MOUSEHOVER: u32 = 0x02A1;

/// How the taskbar runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Replaces Windows' taskbar (hides it, reserves screen space).
    Real,
    /// Drawn over Windows' taskbar for a look; changes nothing in Windows.
    Preview,
}

/// `preview` wins over `enabled`, so a look never hides Windows' bar.
fn mode_of(t: &TaskbarCfg) -> Option<Mode> {
    if t.preview {
        Some(Mode::Preview)
    } else if t.enabled {
        Some(Mode::Real)
    } else {
        None
    }
}

/// Replacing Explorer affects all monitors. In preview, a partial view is fine.
fn enough_bars(mode: Mode, wanted: usize, ready: usize) -> bool {
    ready > 0 && (mode == Mode::Preview || wanted == ready)
}

/// Whether a config change needs the bars re-created (rather than redrawn).
fn same_bars(a: &TaskbarCfg, b: &TaskbarCfg) -> bool {
    a.monitors == b.monitors && a.edge == b.edge
}

/// HWNDs, the Explorer takeover and the tray survive metric/shape edits.
fn same_layout(a: &TaskbarCfg, b: &TaskbarCfg) -> bool {
    a.shape == b.shape
        && (matches!(a.edge, crate::config::BarEdge::Top | crate::config::BarEdge::Bottom) || a.vertical_align == b.vertical_align)
        && a.height_dip() == b.height_dip() && a.dock_zoom() == b.dock_zoom() && a.gap_dip() == b.gap_dip()
}

/// Work queued while the host was busy.
enum Deferred {
    Palette(Theme),
    Sync(Box<Config>, RenderDevice, EventSender),
    PreviewMetric(crate::settings::dock_preview::Request),
    Foreground,
    NotesIcon,
    OwnedDetachedSample(isize, u64),
    OwnedDetachedClosed(isize, u64),
    OwnedDetachedCancel(isize, u64),
    DockArtReady,
    Displays,
    SessionResume,
    Shutdown,
    Clock,
    /// A dock's resize animation ended (its raw HWND, and its generation).
    AnimDone(isize, usize),
    /// Windows reported a battery or power source change.
    Battery,
    /// The microphone was muted or unmuted, or is another one now.
    Mic,
    /// Master speaker volume or mute changed.
    Volume(f32, bool),
    /// Default audio output changed.
    AudioDevice,
    /// Friendly name of the default audio output.
    AudioOutputName(Option<String>),
    /// Network connectivity / Wi-Fi signal changed.
    NetStatus(netwatch::NetStatus),
    /// Screen brightness changed.
    Brightness(u8),
    /// Controls service state update (for open Quick Settings flyout).
    Controls(ControlsState),
    /// A reminder fired; refresh open calendar flyout if showing.
    ReminderDue,
    /// Calendar feeds or built-in schedules updated; refresh open calendar flyout.
    CalendarsChanged,
    /// A shell hook message (code, lParam).
    Shell(usize, isize),
    /// A window was cloaked or uncloaked.
    Window(isize),
    WindowMotion(isize, window_motion::Signal),
    /// A flyout asked to close (its raw HWND).
    Close(isize),
    /// An app added, changed or removed a tray icon.
    Tray,
    /// Explorer made a taskbar (it restarted), or changed the work area.
    Explorer,
    AppbarPosition,
    PresentationCheck,
    /// Every notification Windows holds.
    Notifications(Vec<NotifItem>),
    /// Post-dismiss notification confirmation for the open Calendar flyout.
    NotificationDismissed(Option<std::collections::HashSet<u32>>),
    /// Original notification activation succeeded.
    NotificationOpened(NotifKey),
    /// Original notification activation unavailable.
    NotificationOpenUnavailable,
    /// Win and a digit (the app, and whether for a new window).
    Number(usize, bool),
    /// The Windows key alone, with its press sequence and external-input snapshot.
    StartKey(usize, usize),
    ShowDesktop,
    DockKeyboardLost(isize),
    /// Apps, icons or files for the Start menu.
    Start(crate::search::News),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingStart {
    seq: usize,
    ext_seq: usize,
    fg: Option<isize>,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    /// True while the host runs; see the module notes.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static QUEUE: RefCell<VecDeque<Deferred>> = const { RefCell::new(VecDeque::new()) };
    /// Whether our bar is replacing Windows' (readable while busy).
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    /// Whether any dock exists, including preview or pending takeover.
    static TRACKING_WINDOWS: Cell<bool> = const { Cell::new(false) };
    /// A failed surface must not re-hide Explorer on an unrelated config refresh.
    static PAINT_RELEASED: Cell<bool> = const { Cell::new(false) };
    /// The shell hook's message id (0 until registered; readable while busy).
    static SHELL_MSG: Cell<u32> = const { Cell::new(0) };
    /// The notifications as last reported, for a dock started later.
    static NOTES: RefCell<Vec<NotifItem>> = const { RefCell::new(Vec::new()) };
    /// Whether mirroring Windows notifications is enabled in config.
    static NOTIFS_ENABLED: Cell<bool> = const { Cell::new(true) };
    /// What Explorer broadcasts when it has made its taskbar.
    static CREATED_MSG: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
}

/// Win+X: Windows' quick link menu, what its own Start gives on a right-click.
const WIN_X: [u16; 2] = [VK_LWIN.0, b'X' as u16];

/// What a right-click on the dock opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightMenu {
    WinX,
    Task(usize),
    Tray(usize),
    Nothing,
    Dock,
}

fn right_menu(hit: Option<BarHit>) -> RightMenu {
    match hit {
        Some(BarHit::Start) => RightMenu::WinX,
        Some(BarHit::Task(g)) => RightMenu::Task(g),
        Some(BarHit::Tray(k)) => RightMenu::Tray(k),
        Some(BarHit::More) => RightMenu::Nothing,
        _ => RightMenu::Dock,
    }
}

/// Explorer's taskbar may have changed: it is new, or the space it holds is.
fn is_explorer_news(msg: u32, wp: WPARAM) -> bool {
    (msg != 0 && msg == CREATED_MSG.with(|m| *m)) || (msg == WM_SETTINGCHANGE && wp.0 as u32 == SPI_SETWORKAREA.0)
}

fn is_appbar_position(msg: u32, wp: WPARAM) -> bool {
    msg == WM_APP_APPBAR && wp.0 as u32 == ABN_POSCHANGED
}

/// The shell's fullscreen event is a wake-up, not monitor-specific evidence.
fn is_appbar_fullscreen(msg: u32, wp: WPARAM) -> bool {
    msg == WM_APP_APPBAR && wp.0 as u32 == ABN_FULLSCREENAPP
}

struct Host {
    mode: Mode,
    /// Resolved once per start, before Windows' bar is hidden.
    side: Side,
    cfg: TaskbarCfg,
    /// Canonical selected visual profile. Numeric equality is not identity.
    theme_profile: String,
    /// Exact theme family controls new original art, independently of the
    /// native effect engine or legacy per-theme icon preference.
    arcade_theme: bool,
    /// Decorative Start may also be opted out via the icon preference.
    arcade_start: bool,
    notes_entry: bool,
    todo_entry: bool,
    todo_icon: Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>,
    notes_icon: Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>,
    theme: Theme,
    dev: RenderDevice,
    tx: EventSender,
    text: TextCache,
    bars: Vec<Bar>,
    /// Exclusive, recoverable ownership of Explorer's taskbar in Real mode.
    takeover: Option<Takeover>,
    pending_takeover: Option<PendingTakeover>,
    /// Windows' main taskbar window as last hidden: another one means
    /// Explorer restarted.
    explorer: Option<isize>,
    /// Looks left at a restarted Explorer (see `TIMER_EXPLORER`).
    explorer_looks: u32,
    appbar_timer: Option<HWND>,
    next_layer_check: u64,
    next_space_verify: u64,
    blur_available: bool,
    /// Looks left for tray icons of an app End task ended.
    dead_looks: u32,
    work_guard: workarea::Guard,
    /// The strips our docks last kept from maximised windows.
    held: Vec<RectI>,
    /// The bar (raw HWND) and part under the pointer.
    hover: Option<(isize, BarHit)>,
    motion: bool,
    /// The microphone is muted; `None` without one.
    mic: Option<bool>,
    /// Core Audio handle for quick volume & mute changes from the dock.
    audio: Option<Audio>,
    /// Speaker `(level, muted)`; `None` without an output device.
    volume: Option<(f32, bool)>,
    /// Friendly name of the default audio output, for the Sound tooltip.
    output_name: Option<String>,
    /// Accumulates mouse-wheel notches on the Sound icon.
    wheel_vol: i32,
    /// Event-driven network watcher and latest network status.
    net_watch: Option<netwatch::NetWatch>,
    net_status: netwatch::NetStatus,
    /// (percent, charging) as last drawn; `None` without a battery.
    battery: Option<(u8, bool)>,
    /// Windows' quick settings had focus as the battery was pressed.
    quick_was_open: bool,
    quick_brightness: Option<f32>,
    /// Battery and power source notifications, on the first bar.
    power: Vec<HPOWERNOTIFY>,
    /// Running windows and pins, grouped into buttons.
    tasks: TaskList,
    /// The window in front when last looked at.
    front: Option<isize>,
    /// The bar (raw HWND) the shell hook reports to.
    watching: Option<isize>,
    icons: icons::IconCache,
    card: card::Feedback,
    native_motion: window_motion::Observer,
    flyout: Option<buttons::OpenFlyout>,
    /// The last flyout to close, and when (ms since boot).
    last_close: Option<(flyout::FlyoutKind, u64)>,
    /// Closed flyouts still fading out.
    fading: Vec<flyout::Flyout>,
    /// Receives apps' tray icons while ours replaces Windows' bar.
    tray: Option<tray::host::TrayHost>,
    tray_view: traybar::TrayView,
    /// The label naming what the pointer rests on.
    tip: tip::Tip,
    /// Previews of an app's windows.
    peek: Option<peek::Peek>,
    /// Where the pointer was as it came onto the button it is on (screen px).
    aim: Option<(i32, i32)>,
    /// A button crossed on the way to the previews (bar, group): it shows
    /// its own only if the pointer stays on it.
    aim_wait: Option<(usize, usize)>,
    badges: badges::Badges,
    /// The screen (monitor id) each window is on.
    screens: HashMap<isize, String>,
    /// A button held down, or dragged.
    press: Option<drag::Press>,
    armed: messages::Armed,
    middle: messages::Armed,
    /// Something dragged over the dock from elsewhere.
    over: drop::DragOver,
    /// Win+1 to 9 and Win alone, while ours replaces Windows' taskbar.
    number_keys: Option<numkeys::NumberKeys>,
    /// Waiting briefly to see if another app handles a lone Windows key.
    pending_start: Option<PendingStart>,
    /// Last `numkeys::start_seq()` already acted upon (prevents double-toggle on spam).
    last_handled_start_seq: usize,
    /// Timestamp (ms) of the last Start menu toggle to absorb rapid `Win` spam.
    last_start_toggle_ms: u64,
    /// Timestamp (ms) of the last reactive Windows Start menu dismissal.
    last_start_dismiss_ms: u64,
    /// Show Desktop minimize/restore state when Desktop Launcher owns Show Desktop.
    show_desktop: show_desktop::ShowDesktopState,
    /// The Start menu's apps and what was opened from it.
    catalog: start::Catalog,
}

/// Runs `f` on the host unless it is already running; `None` when busy.
fn enter<R>(f: impl FnOnce(&mut Option<Host>) -> R) -> Option<R> {
    if BUSY.get() {
        return None;
    }
    BUSY.set(true);
    let r = HOST.with_borrow_mut(f);
    ENABLED.set(HOST.with_borrow(|h| h.as_ref().is_some_and(|h| h.takeover.is_some())));
    TRACKING_WINDOWS.set(HOST.with_borrow(|h| h.is_some()));
    BUSY.set(false);
    while let Some(job) = QUEUE.with_borrow_mut(|q| q.pop_front()) {
        run(job);
    }
    Some(r)
}

fn run(job: Deferred) {
    if BUSY.get() {
        QUEUE.with_borrow_mut(|q| q.push_back(job));
        return;
    }
    enter(|slot| match job {
        Deferred::Sync(cfg, dev, tx) => sync_slot(slot, &cfg, &dev, &tx),
        Deferred::PreviewMetric(request) => if let Some(h)=slot.as_mut(){h.preview_metric(request);},
        Deferred::Foreground => slot.iter_mut().for_each(Host::on_foreground),
        Deferred::Palette(t) => {
            if let Some(h) = slot.as_mut() {
                h.set_theme(&t);
                h.redraw_all();
            }
        }
        Deferred::NotesIcon => slot.iter_mut().for_each(Host::redraw_all),
        Deferred::OwnedDetachedSample(w, generation) => slot.iter_mut().for_each(|h| h.sample_owned_detached(w, generation)),
        Deferred::OwnedDetachedClosed(w, generation) => slot.iter_mut().for_each(|h| h.close_owned_detached(w, generation)),
        Deferred::OwnedDetachedCancel(w,generation) => slot.iter_mut().for_each(|h| if crate::window::notes::open_generation(HWND(w as *mut _))==Some(generation) {h.cancel_owned_open(w);h.retire_detached_effects(w);}),
        Deferred::DockArtReady => slot.iter_mut().for_each(Host::pump_dock_art),
        Deferred::Displays => slot.iter_mut().for_each(Host::on_displays_changed),
        Deferred::SessionResume => slot.iter_mut().for_each(Host::on_session_resume),
        Deferred::Shutdown => drop(slot.take()),
        Deferred::Clock => slot.iter_mut().for_each(Host::tick),
        Deferred::AnimDone(key, seq) => slot.iter_mut().for_each(|h| h.on_anim_done(key, seq)),
        Deferred::Battery => slot.iter_mut().for_each(Host::refresh_battery),
        Deferred::Mic => slot.iter_mut().for_each(Host::refresh_mic),
        Deferred::Volume(level, muted) => slot.iter_mut().for_each(|h| h.on_volume(level, muted)),
        Deferred::AudioDevice => slot.iter_mut().for_each(Host::on_audio_device_changed),
        Deferred::AudioOutputName(name) => slot.iter_mut().for_each(|h| h.on_output_name(name.clone())),
        Deferred::NetStatus(s) => {
            if let Some(h) = slot.as_mut() {
                h.on_net_status(s);
            }
        }
        Deferred::Brightness(b) => slot.iter_mut().for_each(|h| h.on_brightness(b)),
        Deferred::Controls(s) => {
            if let Some(h) = slot.as_mut() {
                h.on_controls_event(s);
            }
        }
        Deferred::ReminderDue => slot.iter_mut().for_each(Host::on_reminder_due),
        Deferred::CalendarsChanged => slot.iter_mut().for_each(Host::on_calendars_changed),
        Deferred::Shell(code, lp) => slot.iter_mut().for_each(|h| h.on_shell(code, lp)),
        Deferred::Window(w) => slot.iter_mut().for_each(|h| h.on_window(w)),
        Deferred::WindowMotion(w, signal) => slot.iter_mut().for_each(|h| h.native_window_changed(w, signal)),
        Deferred::Close(w) => slot.iter_mut().for_each(|h| h.on_close(w)),
        Deferred::Tray => slot.iter_mut().for_each(Host::on_tray_changed),
        Deferred::Explorer => slot.iter_mut().for_each(Host::check_explorer),
        Deferred::AppbarPosition => slot.iter_mut().for_each(Host::schedule_appbar_position),
        Deferred::PresentationCheck => slot.iter_mut().for_each(Host::refresh_hiding),
        Deferred::Notifications(all) => slot.iter_mut().for_each(|h| h.on_notifications(&all)),
        Deferred::NotificationDismissed(remaining) => slot.iter_mut().for_each(|h| h.on_notification_dismissed(remaining.as_ref())),
        Deferred::NotificationOpened(key) => slot.iter_mut().for_each(|h| h.on_notification_opened(key)),
        Deferred::NotificationOpenUnavailable => slot.iter_mut().for_each(Host::on_notification_open_unavailable),
        Deferred::Number(n, new) => slot.iter_mut().for_each(|h| h.on_number(n, new)),
        Deferred::StartKey(seq, ext_seq) => slot.iter_mut().for_each(|h| h.on_start_key(seq, ext_seq)),
        Deferred::ShowDesktop => slot.iter_mut().for_each(Host::toggle_show_desktop),
        Deferred::DockKeyboardLost(w) => {
            let hwnd = HWND(w as *mut _);
            if !access::focused(hwnd) {
                slot.iter_mut().for_each(|h| h.clear_dock_keyboard(hwnd));
            }
        }
        Deferred::Start(news) => {
            if let Some(h) = slot.as_mut() {
                h.on_start_news(news);
            }
        }
    });
}

pub(crate) fn calendar_waiting_notification_open() -> bool {
    if BUSY.get() {
        return false;
    }
    HOST.with_borrow(|slot| {
        slot.as_ref()
            .and_then(|h| h.flyout.as_ref())
            .and_then(|f| f.cal.as_ref())
            .is_some_and(cal_flyout::CalState::waiting_open)
    })
}

/// Starts, changes or stops the taskbar to match `cfg.taskbar`.
pub(crate) fn redraw_notes() {
    run(Deferred::NotesIcon);
}

/// Keyboard navigation deliberately focuses the dock itself. Only its
/// existing, identity-checked return target can stand in for foreground.
pub(crate) fn notes_dock_keyboard_origin(source: isize, window: HWND) -> bool {
    let hwnd = HWND(source as *mut _);
    if !access::focused(hwnd) || BUSY.get() {
        return false;
    }
    HOST.with_borrow(|slot| {
        slot.as_ref().filter(|h| h.notes_entry).is_some_and(|h| {
            h.bars.iter().any(|b| {
                b.hwnd == hwnd
                    && b.hiding.place() == Place::Out
                    && b.part_on_screen(BarHit::Notes).is_some()
                    && b.keyboard.as_ref().and_then(|nav| nav.return_to).is_some_and(|previous| previous.matches(window))
            })
        })
    })
}

pub(crate) fn todo_dock_keyboard_origin(source: isize, window: HWND) -> bool {
    let hwnd = HWND(source as *mut _);
    if !access::focused(hwnd) || BUSY.get() { return false; }
    HOST.with_borrow(|slot| slot.as_ref().filter(|h| h.todo_entry).is_some_and(|h| h.bars.iter().any(|b|
        b.hwnd == hwnd && b.hiding.place() == Place::Out && b.part_on_screen(BarHit::Todo).is_some()
            && b.keyboard.as_ref().and_then(|nav| nav.return_to).is_some_and(|previous| previous.matches(window)))))
}

pub(crate) fn update_palette(theme: Theme) { run(Deferred::Palette(theme)); }

pub(crate) fn preview_metric(request: crate::settings::dock_preview::Request) {
    run(Deferred::PreviewMetric(request));
}

pub fn sync(cfg: &Config, dev: &RenderDevice, tx: &EventSender) {
    run(Deferred::Sync(Box::new(cfg.clone()), dev.clone(), tx.clone()));
}

fn sync_slot(slot: &mut Option<Host>, cfg: &Config, dev: &RenderDevice, tx: &EventSender) {
    let was_notifs = NOTIFS_ENABLED.replace(cfg.notifications.enabled);
    if !cfg.notifications.enabled {
        NOTES.with_borrow_mut(Vec::clear);
        if was_notifs && let Some(h) = slot.as_mut() {
            h.on_notifications(&[]);
        }
    }
    if !cfg.taskbar.enabled {
        PAINT_RELEASED.set(false);
    }
    let want = mode_of(&cfg.taskbar).filter(|mode| *mode != Mode::Real || !PAINT_RELEASED.get());
    if let Some(h) = slot.as_mut()
        && Some(h.mode) == want
        && same_bars(&h.cfg, &cfg.taskbar)
    {
        let profile_changed=h.theme_profile!=cfg.theme_profile_id();
        let metrics_previewed = h.bars.iter().any(|b| b.previewing);
        let layout_changed = !same_layout(&h.cfg, &cfg.taskbar);
        let geometry_changed = layout_changed || metrics_previewed;
        let reserve_changed = h.cfg.keeps_room() != cfg.taskbar.keeps_room()
            || (layout_changed && cfg.taskbar.keeps_room());
        if reserve_changed && h.takeover.is_some() {
            h.work_guard.begin_transition(&h.bars.iter().map(|b| b.monitor.rect).collect::<Vec<_>>());
        }
        let pins_changed = h.cfg.pinned != cfg.taskbar.pinned;
        // Ordinary hover/lens motion may move the accepted launcher pixels
        // during local feedback. A committed launcher configuration change
        // retires that acknowledgment before rebuilding its slots; no late
        // art at a moved/reassigned pin and no replay of native actions.
        let notes_entry = crate::panels::panel_order(&cfg.panels).contains(&crate::panels::PanelId::Notes);
        let todo_entry = crate::panels::panel_order(&cfg.panels).contains(&crate::panels::PanelId::Todo);
        if pins_changed||h.cfg.zoom!=cfg.taskbar.zoom||h.cfg.zoom_size!=cfg.taskbar.zoom_size
            ||h.notes_entry!=notes_entry||h.todo_entry!=todo_entry {
            h.release_open_motion();
        }
        let (was_sound, was_mic) = (h.cfg.sound, h.cfg.mic);
        let effect_changed=h.cfg.window_effect!=cfg.taskbar.window_effect;
        let art_changed=h.arcade_theme!=cfg.is_stock_balatro();
        let style_changed=bar::Style::for_theme(&h.cfg,h.arcade_theme)!=bar::Style::for_theme(&cfg.taskbar,cfg.is_stock_balatro());
        h.theme_profile=cfg.theme_profile_id().to_owned();
        h.cfg = cfg.taskbar.clone();
        h.arcade_theme = cfg.is_stock_balatro();
        h.arcade_start = cfg.notch_arcade_ace();
        h.notes_entry = notes_entry;
        h.todo_entry = todo_entry;
        numkeys::set_start_key(h.takeover.is_some() && h.cfg.start_menu);
        numkeys::set_show_desktop_key(h.takeover.is_some() && desktop::is_active());
        if !desktop::is_active() {
            h.show_desktop.clear();
        }
        if !h.cfg.start_menu {
            h.cancel_pending_start();
        }
        PACE.with(|p| p.set(h.cfg.speed.pace()));
        if profile_changed || art_changed || style_changed { h.cancel_theme_interaction(); }
        else if effect_changed { h.cancel_card(); }
        h.sync_popup_motion();
        if geometry_changed {
            h.cancel_layout_interaction();
            for b in &mut h.bars {
                let result = if b.previewing { b.preview_geometry(&h.dev, &h.cfg, false) } else { b.reconfigure(&h.dev, &h.cfg) };
                if let Err(e) = result {
                    log::debug(&format!("taskbar layout change failed; restoring Explorer: {e}"));
                    shutdown();
                    return;
                }
            }
        }
        h.bars.iter_mut().for_each(|b| {
            b.set_motion_pace(h.cfg.speed.pace());
            b.style = bar::Style::for_theme(&h.cfg,h.arcade_theme);
            if !h.cfg.zoom {
                b.lens = lens::Lens::default(); b.lens_tick=None;
            }
        });
        if pins_changed {
            h.load_pins();
        }
        if h.cfg.wifi && h.net_watch.is_none() {
            h.net_watch = Some(netwatch::NetWatch::start(tx.clone()));
        } else if !h.cfg.wifi {
            h.net_watch = None;
        }
        if (!was_sound && h.cfg.sound) || (!was_mic && h.cfg.mic) {
            if h.audio.is_none() {
                h.audio = Audio::new().ok();
            }
            if !was_mic && h.cfg.mic {
                h.mic = h.audio.as_ref().and_then(Audio::mic_muted);
            }
            if !was_sound && h.cfg.sound {
                h.volume = h.audio.as_ref().and_then(Audio::volume);
                refresh_output_name(tx.clone());
            }
        }
        h.sync_native_motion();
        let theme = cfg.island_dock_theme();
        let theme_changed = h.theme != theme;
        h.set_theme(&theme);
        // Live style change keeps the same HWND and exact selected app or
        // result. Different hand/list geometry retires stale pointer hits.
        let arcade = h.arcade_start;
        let casino = h.cfg.icon_style == crate::config::IconStyle::Casino;
        let cat = &h.catalog;
        let changed_start_style = h.flyout.as_mut().is_some_and(|f| {
            let changed = f.start.as_mut().is_some_and(|m| m.set_style(casino, arcade, cat));
            if changed { f.flyout.show_hover(None, &h.theme); }
            changed
        });
        if changed_start_style || theme_changed || profile_changed || art_changed || style_changed { h.draw_start(); }
        h.refresh_tray();
        // No foreground transition is required for a config edit. Classify
        // fullscreen before publishing a new frame; negotiate the actual
        // reservation before laying out the final surface and hit regions.
        h.refresh_hiding();
        h.keep_space();
        h.redraw_all();
        h.refresh_hiding();
        h.place_tray();
        return;
    }
    // Dropping the old host takes its bars down and gives Windows' bar back.
    drop(slot.take());
    *slot = want.and_then(|mode| Host::start(mode, cfg, dev, tx));
}

/// Events the bar reacts to.
pub fn on_event(e: &AppEvent) {
    match e {
        AppEvent::TrayChanged => run(Deferred::Tray),
        AppEvent::MicMuted(_) => run(Deferred::Mic),
        AppEvent::Volume { level, muted } => run(Deferred::Volume(*level, *muted)),
        AppEvent::DockArtReady => run(Deferred::DockArtReady),
        AppEvent::AudioDeviceChanged => run(Deferred::AudioDevice),
        AppEvent::AudioOutputName(name) => run(Deferred::AudioOutputName(name.clone())),
        AppEvent::NetStatus(s) => run(Deferred::NetStatus(s.clone())),
        AppEvent::Brightness(b) => run(Deferred::Brightness(*b)),
        AppEvent::Controls(s) => run(Deferred::Controls(s.clone())),
        AppEvent::ReminderDue => run(Deferred::ReminderDue),
        AppEvent::CalendarsChanged => run(Deferred::CalendarsChanged),
        AppEvent::Notifications(all) => {
            if !NOTIFS_ENABLED.get() {
                NOTES.with_borrow_mut(Vec::clear);
                run(Deferred::Notifications(Vec::new()));
                return;
            }
            // An app turned off in Windows gets no badge either.
            use crate::notifications::windows_settings::{Allowed, for_app};
            let all: Vec<NotifItem> = all.iter().filter(|i| for_app(&i.aumid) != Allowed::Nothing).cloned().collect();
            NOTES.with_borrow_mut(|n| *n = all.clone());
            run(Deferred::Notifications(all));
        }
        AppEvent::NotificationDismissed { remaining, .. } => run(Deferred::NotificationDismissed(remaining.clone())),
        AppEvent::NotificationOpened(key) => run(Deferred::NotificationOpened(*key)),
        AppEvent::NotificationOpenUnavailable => run(Deferred::NotificationOpenUnavailable),
        _ => {}
    }
}

/// Apps, icons or files for the Start menu (they can't wait in `on_event`,
/// which only borrows).
pub fn on_start(news: crate::search::News) {
    run(Deferred::Start(news));
}

/// The foreground window changed.
pub fn on_foreground() {
    run(Deferred::Foreground);
}

/// Whether a dock needs foreground-window notifications even before
/// Explorer replacement finishes, or in preview.
pub fn tracking_windows() -> bool {
    TRACKING_WINDOWS.get()
}

/// Monitors were added, removed, moved or rescaled.
pub fn on_displays_changed() {
    run(Deferred::Displays);
}

/// Session unlocked or power resumed; re-verify Explorer suppression and work area.
pub fn on_session_resume() {
    run(Deferred::SessionResume);
}

/// Takes the bars down and gives Windows' taskbar back.
pub fn shutdown() {
    run(Deferred::Shutdown);
}

/// Whether our bar is replacing Windows' right now (not a preview).
pub fn enabled() -> bool {
    ENABLED.get()
}

/// Window procedure hook for every taskbar window.
pub fn route(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if BUSY.get() {
        if msg == windows::Win32::UI::WindowsAndMessaging::WM_KILLFOCUS {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::DockKeyboardLost(hwnd.0 as isize)));
            return None;
        }
        if msg == WM_TIMER && wp.0 == TIMER_CLOCK {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Clock));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_ANIM_DONE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::AnimDone(hwnd.0 as isize, wp.0)));
            return Some(LRESULT(0));
        }
        if msg == WM_POWERBROADCAST && wp.0 as u32 == PBT_POWERSETTINGCHANGE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Battery));
            return Some(LRESULT(0));
        }
        if msg != 0 && msg == SHELL_MSG.get() {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Shell(wp.0, lp.0)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_TASKS {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Window(wp.0 as isize)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_DOCK_WINDOW {
            if let Some(signal) = window_motion::Signal::from_event(lp.0 as u32) {
                QUEUE.with_borrow_mut(|q| q.push_back(Deferred::WindowMotion(wp.0 as isize, signal)));
            }
            return Some(LRESULT(0));
        }
        if msg == WM_APP_NUMBER {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Number(wp.0, lp.0 != 0)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_START {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::StartKey(wp.0, lp.0 as usize)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_SHOW_DESKTOP {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::ShowDesktop));
            return Some(LRESULT(0));
        }
        if is_appbar_fullscreen(msg, wp) {
            crate::window::foreground::request_recheck();
            QUEUE.with_borrow_mut(|q| {
                if !q.iter().any(|job| matches!(job, Deferred::PresentationCheck)) {
                    q.push_back(Deferred::PresentationCheck);
                }
            });
            return Some(LRESULT(0));
        }
        if is_appbar_position(msg, wp) {
            QUEUE.with_borrow_mut(|q| {
                if !q.iter().any(|job| matches!(job, Deferred::AppbarPosition)) {
                    q.push_back(Deferred::AppbarPosition);
                }
            });
            return Some(LRESULT(0));
        }
        if is_explorer_news(msg, wp) {
            QUEUE.with_borrow_mut(|q| {
                q.push_back(Deferred::Explorer);
                if msg == WM_SETTINGCHANGE && !q.iter().any(|job| matches!(job, Deferred::AppbarPosition)) {
                    q.push_back(Deferred::AppbarPosition);
                }
            });
            return Some(LRESULT(0));
        }
        if msg == WM_CLOSE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Close(hwnd.0 as isize)));
            return Some(LRESULT(0));
        }
        return None;
    }
    enter(|slot| slot.as_mut().and_then(|h| h.on_message(hwnd, msg, wp, lp))).flatten()
}

/// Client point from a mouse message's lParam (signed 16-bit halves).
fn point(lp: LPARAM) -> (i32, i32) {
    (i32::from(lp.0 as u16 as i16), i32::from((lp.0 >> 16) as u16 as i16))
}

impl Host {
    /// Builds and paints the docks before replacing Explorer's taskbar.
    fn start(mode: Mode, cfg: &Config, dev: &RenderDevice, tx: &EventSender) -> Option<Host> {
        PACE.with(|p| p.set(cfg.taskbar.speed.pace()));
        let audio = Audio::new().ok();
        let mic = audio.as_ref().and_then(Audio::mic_muted);
        let volume = audio.as_ref().and_then(Audio::volume);
        let net_watch = cfg.taskbar.wifi.then(|| netwatch::NetWatch::start(tx.clone()));
        let mut h = Host {
            mode,
            side: geometry::resolve_side(cfg.taskbar.edge, explorer::windows_side()),
            cfg: cfg.taskbar.clone(),
            theme_profile: cfg.theme_profile_id().to_owned(),
            arcade_theme: cfg.is_stock_balatro(),
            arcade_start: cfg.notch_arcade_ace(),
            notes_entry: crate::panels::panel_order(&cfg.panels).contains(&crate::panels::PanelId::Notes),
            todo_entry: crate::panels::panel_order(&cfg.panels).contains(&crate::panels::PanelId::Todo),
            todo_icon: crate::window::notes::todo_icon(dev).ok(),
            notes_icon: crate::window::notes::dock_icon(dev).ok(),
            theme: cfg.island_dock_theme(),
            dev: dev.clone(),
            tx: tx.clone(),
            text: TextCache::default(),
            bars: Vec::new(),
            takeover: None,
            pending_takeover: None,
            explorer: None,
            explorer_looks: 0,
            appbar_timer: None,
            next_layer_check: 0,
            next_space_verify: 0,
            blur_available: crate::render::blur_available(),
            dead_looks: 0,
            work_guard: workarea::Guard::default(),
            held: Vec::new(),
            hover: None,
            motion: crate::window::motion::enabled(),
            mic,
            audio,
            volume,
            output_name: None,
            wheel_vol: 0,
            net_watch,
            net_status: netwatch::NetStatus::default(),
            battery: crate::controls::system::battery(),
            quick_was_open: false,
            quick_brightness: None,
            power: Vec::new(),
            tasks: TaskList::new(),
            front: None,
            watching: None,
            icons: icons::IconCache::with_wake({ let tx = tx.clone(); move || tx.send(AppEvent::DockArtReady) }),
            card: card::Feedback::default(),
            native_motion: window_motion::Observer::default(),
            flyout: None,
            last_close: None,
            fading: Vec::new(),
            tray: None,
            tray_view: traybar::TrayView::default(),
            tip: tip::Tip::default(),
            peek: None,
            aim: None,
            aim_wait: None,
            badges: badges::Badges::default(),
            screens: HashMap::new(),
            press: None,
            armed: messages::Armed::default(),
            middle: messages::Armed::default(),
            over: drop::DragOver::default(),
            number_keys: None,
            pending_start: None,
            last_handled_start_seq: 0,
            last_start_toggle_ms: 0,
            last_start_dismiss_ms: 0,
            show_desktop: show_desktop::ShowDesktopState::default(),
            catalog: start::Catalog::default(),
        };
        let monitors = monitors::try_enumerate().unwrap_or_default();
        let wanted = geometry::wanted_monitors(&monitors, h.cfg.monitors);
        if wanted.is_empty() {
            log::debug("taskbar: no usable monitor; leaving Explorer alone");
            return None;
        }
        h.load_pins();
        for w in winwatch::enum_tasks() {
            h.tasks.upsert(w);
        }
        h.tasks.set_active(winwatch::foreground());
        let expected = wanted.len();
        h.add_bars(wanted);
        if !enough_bars(mode, expected, h.bars.len()) {
            log::debug("taskbar: not enough docks could be painted; leaving Explorer alone");
            return None;
        }
        if mode == Mode::Real {
            match PendingTakeover::start() {
                Ok(pending) => h.pending_takeover = Some(pending),
                Err(e) => {
                    log::debug(&format!("taskbar: Explorer remains available: {e}"));
                    return None;
                }
            }
            if !h.arm_takeover() {
                return None;
            }
        }
        h.explorer = explorer::explorer_main_tray().map(|t| t.0 as isize);
        h.keep_space();
        h.watch_tasks();
        h.arm_dock_pointer();
        h.sync_native_motion();
        log::debug(&format!("taskbar: watching windows, {} buttons", h.tasks.groups().len()));
        // A preview shows the real icons too: everything still reaches
        // Windows' own bar.
        h.start_tray();
        NOTES.with_borrow(|n| h.badges.update(n));
        h.redraw_all();
        h.refresh_hiding();
        h.arm_clock();
        h.watch_power();
        refresh_output_name(tx.clone());
        Some(h)
    }

    fn arm_takeover(&self) -> bool {
        self.pending_takeover.is_none() || self.bars.first().is_some_and(|b| unsafe { SetTimer(Some(b.hwnd), TIMER_TAKEOVER, 50, None) } != 0)
    }

    fn on_takeover_timer(&mut self, hwnd: HWND) {
        let state = self.pending_takeover.as_mut().map(PendingTakeover::readiness);
        if state == Some(Readiness::Waiting) {
            return;
        }
        let _ = unsafe { KillTimer(Some(hwnd), TIMER_TAKEOVER) };
        let Some(pending) = self.pending_takeover.take() else { return };
        let result = if state != Some(Readiness::Ready) {
            Err("watchdog didn't confirm it is watching this process".into())
        } else if self.bars.iter().any(|bar| !bar.ready_for_takeover()) || !self.arm_paint_health() {
            PAINT_RELEASED.set(true);
            Err("the replacement dock isn't ready to take over".into())
        } else {
            pending.acquire()
        };
        match result {
            Ok(takeover) => {
                self.takeover = Some(takeover);
                self.explorer = explorer::explorer_main_tray().map(|t| t.0 as isize);
                self.work_guard.begin_transition(&self.bars.iter().map(|b| b.monitor.rect).collect::<Vec<_>>());
                self.place_tray();
                self.keep_space();
                self.watch_numbers();
            }
            Err(e) => {
                log::debug(&format!("taskbar: Explorer remains available: {e}"));
                shutdown();
            }
        }
    }

    fn arm_dock_pointer(&self) {
        if let Some(b) = self.bars.first()
            && unsafe { SetTimer(Some(b.hwnd), TIMER_DOCK_POINTER, DOCK_POINTER_MS, None) } == 0
        {
            log::debug("taskbar: pointer fallback unavailable; keeping native edge hits");
        }
    }

    fn on_dock_pointer(&mut self, hwnd: HWND) {
        if self.bars.first().is_none_or(|bar| bar.hwnd != hwnd) {
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_DOCK_POINTER) };
            return;
        }
        let now = buttons::now_ms();
        // Video playback, borderless mode changes and secondary-monitor
        // presentations can change without a foreground or shell task event.
        // Recheck at the existing slow layer cadence, before pointer/raise.
        if now >= self.next_layer_check {
            self.next_layer_check = now.saturating_add(DOCK_TOP_CHECK_MS);
            self.refresh_hiding();
            if self.takeover.is_some() {
                self.bars.iter().for_each(Bar::raise_if_covered);
                self.verify_kept_space();
            }
        }
        self.pump_dock_art();
        if self.bars.iter().any(|b| b.hiding.place() == Place::Tucked) {
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                self.on_cursor(pt.x, pt.y);
            }
        }

    }

    fn pump_dock_art(&mut self) {
        if self.icons.maintain(&self.dev, buttons::now_ms()) {
            self.redraw_all();
        }
    }

    fn arm_paint_health(&self) -> bool {
        self.bars.first().is_some_and(|b| unsafe { SetTimer(Some(b.hwnd), TIMER_PAINT_HEALTH, PAINT_RETRY_MS, None) } != 0)
    }

    fn on_paint_health(&mut self, hwnd: HWND) {
        if self.takeover.is_none() || self.bars.first().is_none_or(|bar| bar.hwnd != hwnd) {
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_PAINT_HEALTH) };
            return;
        }
        self.pump_dock_art();
        for i in 0..self.bars.len() {
            if self.bars[i].paint_state() == bar::PaintState::Missing {
                self.bars[i].retry_theme(&self.theme);
                self.draw_bar(i);
            }
            if self.bars[i].persistent_paint_failure() {
                log::debug("taskbar: replacement paint did not recover; restoring Explorer");
                PAINT_RELEASED.set(true);
                shutdown();
                return;
            }
        }
    }

    fn add_bars(&mut self, mons: Vec<MonitorInfo>) {
        let presentations = crate::window::foreground::scan_windows();
        for m in mons {
            match Bar::new(&self.dev, &m, &self.cfg, self.side) {
                Ok(mut b) => {
                    b.style = bar::Style::for_theme(&self.cfg,self.arcade_theme);
                    if let Err(e) = b.set_theme(&self.theme) {
                        log::debug(&format!("taskbar theme failed: {e}"));
                        continue;
                    }
                    // Never publish the initial topmost frame over an already
                    // presenting app (also applies when a monitor is added).
                    let on_screen: Vec<_> = crate::window::foreground::screen_windows(&presentations, m.rect).into_iter().map(|w| w.app).collect();
                    let hidden = crate::window::foreground::screen_state(&on_screen, m.rect).0;
                    if hidden {
                        b.hiding = b.hiding.set_cover(hide::Cover::Fullscreen, false);
                    }
                    let i = self.bars.len();
                    self.bars.push(b);
                    let painted = if hidden {
                        // Allocate the real surface and dock geometry without publishing Gone pixels.
                        let scene = self.scene(i);
                        self.bars[i].draw(&self.dev, &self.text, &self.theme, scene)
                    } else { self.draw_bar(i) };
                    if !painted {
                        log::debug(&format!("taskbar: first paint failed for {}", m.id));
                        self.bars.pop();
                    }
                }
                Err(e) => log::debug(&format!("taskbar bar for {} failed: {e}", m.id)),
            }
        }
    }

    fn refresh_system_backdrop(&mut self) {
        let blur = crate::render::blur_available();
        if blur != self.blur_available {
            self.blur_available = blur;
            let theme = self.theme.clone();
            self.set_theme(&theme);
            self.redraw_all();
        }
    }

    fn set_theme(&mut self, t: &Theme) {
        self.theme = t.clone();
        for b in &mut self.bars {
            if let Err(e) = b.set_theme(t) {
                log::debug(&format!("taskbar theme failed: {e}"));
            }
        }
    }

    fn scene(&mut self, i: usize) -> BarScene {
        let hwnd = self.bars[i].hwnd;
        let (tray, chevron) = self.tray_scene(i);
        let mut scene = BarScene {
            notes: self.notes_entry.then(bar::NotesMark::sample),
            notes_icon: self.notes_icon.clone(),
            todo: self.todo_entry.then(bar::NotesMark::sample_todo),
            todo_icon: self.todo_icon.clone(),
            clock: self.cfg.clock.then(|| if self.side.is_vertical() { clock::clock_text_short() } else { clock::clock_text() }),
            accent: self.theme.accent,
            hover: self.hover.filter(|(h, _)| *h == hwnd.0 as isize).map(|(_, p)| p),
            start_open: self.flyout.as_ref().is_some_and(|f| f.bar == i && f.start.is_some()),
            mic: self.mic_button(),
            wifi: self.cfg.wifi.then(|| NetLook { icon: self.net_status.icon, internet: self.net_status.internet }),
            volume: self.cfg.sound.then(|| self.volume.unwrap_or((0.0, true))),
            battery: self.battery,
            tasks: Vec::new(),
            tray,
            chevron,
            desktop: self.cfg.desktop,
            desktop_line: self.cfg.desktop_line,
        };
        scene.tasks = self.task_cells(i, &scene);
        self.icons.submit_due(buttons::now_ms());
        scene
    }

    /// Draws dock `i`; one that is tucked away is drawn when it comes out.
    pub(super) fn redraw(&mut self, i: usize) {
        self.draw_bar(i);
    }

    fn draw_bar(&mut self, i: usize) -> bool {
        if self.bars[i].hiding.place() != Place::Out {
            self.validate_local_reveal();
            return false;
        }
        let scene = self.scene(i);
        let news = motion::news(&self.bars[i].seen(), &bar::seen(&scene.tasks));
        let painted = self.bars[i].draw(&self.dev, &self.text, &self.theme, scene);
        for (key, kind) in news {
            let kind = if kind == motion::Kind::Wiggle && self.bars[i].style.casino { motion::Kind::Glint } else { kind };
            self.move_icon(i, Some(key), kind);
        }
        if self.tray_bar() == Some(i) {
            self.publish_tray_rects();
        }
        self.validate_local_reveal();
        painted
    }

    fn redraw_all(&mut self) {
        for i in 0..self.bars.len() {
            self.redraw(i);
        }
    }

    /// One-shot timer for the next minute; re-armed on every tick.
    fn arm_clock(&self) {
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_CLOCK, clock::delay_now(), None);
            }
        }
    }

    fn on_reminder_due(&mut self) {
        if let Some(f) = self.flyout.as_mut()
            && let Some(c) = f.cal.as_mut()
        {
            c.reload_reminders();
            self.draw_calendar();
        }
    }

    fn on_calendars_changed(&mut self) {
        if self.flyout.as_ref().is_some_and(|f| f.cal.is_some()) {
            self.draw_calendar();
        }
    }

    fn tick(&mut self) {
        // Explorer may have taken its strip back without a word.
        self.check_explorer();
        self.icons.maintain(&self.dev, buttons::now_ms()); // recovery if Windows lost a completion wake
        self.battery = crate::controls::system::battery();
        self.redraw_all();
        self.arm_clock();
    }

    pub(super) fn dismiss_windows_start_if_active(&mut self, hwnd: HWND) -> bool {
        let now = buttons::now_ms();
        if !should_dismiss_start(self.takeover.is_some(), self.cfg.start_menu, now, self.last_start_dismiss_ms) {
            return false;
        }
        let restore_fg = self.front.filter(|&h| !self.is_ours(h)).or_else(|| self.tasks.active()).map(|h| HWND(h as *mut _));
        if explorer::dismiss_windows_start(hwnd, restore_fg, crate::platform::keyhook::OWN_MASK_INPUT) {
            self.last_start_dismiss_ms = now;
            self.rehide_explorer();
            return true;
        }
        false
    }

    fn on_foreground(&mut self) {
        let front = winwatch::foreground();
        let is_ours = front.is_some_and(|h| self.is_ours(h));
        let is_launcher = front.is_some_and(desktop::owns_hwnd);
        let is_shell_desktop = front.is_some_and(|h| !is_ours && !is_launcher && crate::platform::explorer::is_desktop_class(&winwatch::class_of(HWND(h as *mut _))));
        if is_shell_desktop && desktop::is_active() {
            desktop::ensure_above_shell_desktop();
        }
        if self.show_desktop.is_active() {
            let hwnd_opt = front.map(|h| HWND(h as *mut _));
            let front_root = crate::platform::win_facts::foreground_root_hwnd().map(|h| h.0 as isize);
            let is_task = hwnd_opt.is_some_and(|hwnd| !is_ours && !is_launcher && !is_shell_desktop && crate::platform::win_facts::counts_as_task(&winwatch::facts(hwnd)));
            let iconic = front.is_some_and(winwatch::is_minimized);
            self.show_desktop.on_foreground_change(front, front_root, is_ours, is_launcher, is_shell_desktop, is_task, iconic, buttons::now_ms());
        }
        if is_ours {
            if self.pending_start.is_some_and(|p| p.fg != front) {
                self.cancel_pending_start();
            }
            self.front = front;
            return;
        }
        // Reactive backstop: if Windows Start (`StartMenuExperienceHost.exe`)
        // wakes up despite hooks (e.g., UIPI while an elevated window has focus),
        // dismiss it cleanly without touching Search (`SearchHost.exe`) or Quick Settings.
        if let Some(h) = front
            && self.dismiss_windows_start_if_active(HWND(h as *mut _))
        {
            return;
        }
        self.open_foreground_changed();
        self.native_motion_focus();
        self.check_explorer_restarted();
        // Explorer can show its bar again (e.g. around the Start menu).
        self.rehide_explorer();
        self.refresh_hiding();
        // Also called as the front window moves: the rest is only for a new one.
        self.bars.iter().for_each(Bar::raise_strip);
        if self.pending_start.is_some_and(|p| p.fg != front) {
            self.cancel_pending_start();
        }
        if front != self.front {
            self.front = front;
            if let Some(t) = &self.tray {
                t.ensure_first();
            }
            if let Some(h) = front
                && !self.is_ours(h)
                && self.tasks.window(h).is_some()
            {
                self.update_tasks(|t| t.set_active(Some(h)));
            }
            self.recheck_tray_settings();
            // A flyout that never got focus won't receive a deactivation message.
            if front.is_some_and(|h| !self.is_ours(h)) {
                self.close_flyout();
                self.close_peek();
            }
        }
    }

    fn preview_metric(&mut self, request: crate::settings::dock_preview::Request) {
        use crate::settings::dock_preview::Request;
        // Deferred dock commands may outlive the App's config check.
        // In particular, a stale End must never restore/cancel a new drag.
        if request.theme()!=self.theme_profile.as_str(){return;}
        let active = self.bars.iter().any(|b| b.previewing);
        let preview = match request {
            Request::Preview(s)=>s.apply(&self.cfg,&self.theme_profile),
            Request::End{..}=>None,
        };
        if preview.is_none() && !active { return; }
        if !active { self.cancel_layout_interaction(); }
        self.refresh_hiding();
        let cfg = preview.as_ref().unwrap_or(&self.cfg);
        for b in &mut self.bars {
            if let Err(e) = b.preview_geometry(&self.dev, cfg, preview.is_some()) {
                log::debug(&format!("dock live resize failed; restoring Explorer: {e}"));
                shutdown();
                return;
            }
        }
        self.redraw_all();
        self.refresh_hiding();
        self.place_tray();
    }

    /// Retire old visual ownership while leaving already-issued native
    /// activation/minimize/close requests alone. For unchanged geometry
    /// an open Start remains the same HWND and selected app.
    fn cancel_theme_interaction(&mut self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture};
        self.press=None;
        self.over=Default::default();
        self.hover=None;
        self.aim=None;
        self.aim_wait=None;
        self.tip.hide();
        self.close_peek();
        self.drop_faded();
        self.cancel_card();
        self.cancel_pending_start();
        let capture=unsafe { GetCapture() };
        for b in &mut self.bars {
            b.stop_motions();
            b.lens=lens::Lens::default();
            b.lens_tick=None;
            self.armed.cancel(b.hwnd);
            self.middle.cancel(b.hwnd);
            if capture==b.hwnd { let _=unsafe { ReleaseCapture() }; }
            for id in [TIMER_MOTION,TIMER_LENS,peekbar::TIMER_AIM,peekbar::TIMER_PEEK] {
                let _=unsafe { KillTimer(Some(b.hwnd),id) };
            }
        }
        // The Start menu can remap selection across card/list style, but
        // no pending old card turn/press should resume under the new ink.
        if self.flyout.as_ref().is_some_and(|f|f.start.is_none()) {
            self.close_flyout();
            self.drop_faded();
        } else if let Some(f)=&mut self.flyout {
            if let Some(m)=&mut f.start { m.cancel_press(); m.snap_motion(); }
            f.flyout.show_hover(None,&self.theme);
        }
    }

    fn cancel_layout_interaction(&mut self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture};
        self.press = None;
        self.over = Default::default();
        self.hover = None;
        self.aim = None;
        self.aim_wait = None;
        self.tip.hide();
        self.close_peek();
        self.close_flyout();
        self.fading.clear();
        self.cancel_card();
        self.cancel_pending_start();
        let capture = unsafe { GetCapture() };
        for b in &self.bars {
            self.armed.cancel(b.hwnd);
            self.middle.cancel(b.hwnd);
            if capture == b.hwnd { let _ = unsafe { ReleaseCapture() }; }
            for id in [peekbar::TIMER_AIM, peekbar::TIMER_PEEK, tuck::TIMER_EDGE, tuck::TIMER_REVEAL, tuck::TIMER_TUCK] {
                let _ = unsafe { KillTimer(Some(b.hwnd), id) };
            }
        }
    }

    fn on_session_resume(&mut self) {
        if self.takeover.is_none() {
            return;
        }
        self.check_explorer_restarted();
        self.rehide_explorer();
        self.next_space_verify = 0;
        self.work_guard.begin_transition(&self.bars.iter().map(|b| b.monitor.rect).collect::<Vec<_>>());
        self.refresh_hiding();
        self.place_tray();
        if let Some(t) = &self.tray {
            t.ensure_first();
        }
        self.bars.iter().for_each(Bar::raise_if_covered);
        self.recommit_space();
    }

    fn on_displays_changed(&mut self) {
        // Previews and deferred aiming refer to the old bar indices. Cancel
        // while their HWNDs still exist, before reconciling the monitor set.
        self.aim_wait = None;
        self.aim = None;
        self.close_peek();
        for b in &self.bars {
            let _ = unsafe { KillTimer(Some(b.hwnd), peekbar::TIMER_AIM) };
            let _ = unsafe { KillTimer(Some(b.hwnd), peekbar::TIMER_PEEK) };
        }
        self.tip.hide();
        if let Some(hwnd) = self.appbar_timer.take() {
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_APPBAR_POSITION) };
        }
        self.reset_native_motion();
        self.cancel_card();
        self.cancel_pending_start();
        let Some(all) = monitors::try_enumerate() else {
            log::debug("taskbar: display topology unavailable; giving Explorer its taskbar back");
            shutdown();
            return;
        };
        let wanted = geometry::wanted_monitors(&all, self.cfg.monitors);
        let ids: Vec<String> = self.bars.iter().map(|b| b.monitor.id.clone()).collect();
        let (create, remove) = geometry::reconcile(&ids, &wanted);
        let existed = self.bars.len();
        self.add_bars(create);
        let mut old = 0;
        let dev = &self.dev;
        self.bars.retain_mut(|b| {
            old += 1;
            if old > existed {
                return true; // Newly painted on the desired monitor.
            }
            if remove.contains(&b.monitor.id) {
                return false;
            }
            if let Some(m) = wanted.iter().find(|m| m.id == b.monitor.id) {
                b.monitor = m.clone();
            }
            let placed = if b.previewing { b.reconfigure(dev, &self.cfg) } else { b.place(dev) };
            match placed {
                Ok(()) => true,
                Err(e) => {
                    log::debug(&format!("taskbar place failed: {e}"));
                    false
                }
            }
        });
        if !enough_bars(self.mode, wanted.len(), self.bars.len()) || !self.arm_takeover() || (self.takeover.is_some() && !self.arm_paint_health()) {
            log::debug("taskbar: not enough usable docks after a display change; restoring Explorer");
            shutdown();
            return;
        }
        self.negotiate_space(true);
        self.hover = None;
        // New scales need new icons, and a flyout may hang from a gone bar.
        self.icons.clear();
        numkeys::set_start_open(false);
        self.flyout = None;
        self.peek = None;
        self.fading.clear();
        self.redraw_all();
        self.refresh_hiding();
        self.arm_clock();
        // The first bar may be a new one.
        self.watch_power();
        self.watch_tasks();
        self.arm_dock_pointer();
        self.sync_native_motion();
        self.place_tray();
    }

    /// The dock on the screen the pointer is on.
    fn bar_at_pointer(&self) -> Option<usize> {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt) }.ok()?;
        self.bars.iter().position(|b| b.monitor.rect.contains(pt.x, pt.y))
    }

    fn on_notifications(&mut self, all: &[NotifItem]) {
        self.badges.update(all);
        self.saw_active();
        self.redraw_all();
        if let Some(f) = self.flyout.as_mut()
            && let Some(c) = f.cal.as_mut()
        {
            c.set_notifications(all.to_vec());
            self.draw_calendar();
        }
    }

    fn on_notification_dismissed(&mut self, remaining: Option<&std::collections::HashSet<u32>>) {
        let redraw = self.flyout.as_mut().and_then(|f| f.cal.as_mut()).is_some_and(|c| c.on_dismiss_finished(remaining));
        if redraw {
            self.draw_calendar();
        }
    }

    fn on_notification_opened(&mut self, key: NotifKey) {
        let should_close = self.flyout.as_mut().and_then(|f| f.cal.as_mut()).is_some_and(|c| c.on_open_result(Some(key)));
        if should_close {
            self.close_flyout();
        }
    }

    fn on_notification_open_unavailable(&mut self) {
        let redraw = self.flyout.as_mut().and_then(|f| f.cal.as_mut()).is_some_and(|c| c.on_open_result(None));
        if redraw {
            self.draw_calendar();
        }
    }

    /// The pointer is at `at` (px along dock `i`), or has left it: the icons
    /// grow or shrink.
    fn move_lens(&mut self, i: usize, at: Option<i32>) {
        let b = &mut self.bars[i];
        if !b.can_zoom() {
            return;
        }
        let next = match at {
            Some(px) if self.cfg.zoom && self.motion => lens::Lens { at: px as f32 / b.scale(), on: true, growth: self.cfg.zoom_growth(), ..b.lens },
            _ => lens::Lens { on: false, ..b.lens },
        };
        if next == b.lens {
            return;
        }
        let turned = next.on != b.lens.on;
        b.lens = next;
        if turned {
            b.lens_tick=Some(buttons::now_ms());
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_LENS, lens::FRAME_MS, None);
            }
        } else if next.step(self.cfg.speed.pace()).is_none() {
            // Still coming in, the timer paints it.
            self.bars[i].repaint(&self.dev, &self.text, &self.theme);
        }
    }

    /// Moves Start (`None`) or app `key` on dock `i`, when Windows animates
    /// and the dock is out.
    pub(super) fn move_icon(&mut self, i: usize, who: Option<String>, kind: motion::Kind) {
        self.move_icon_later(i, who, kind, 0);
    }

    /// As `move_icon`, starting `delay` ms from now; the icon rests until then.
    pub(super) fn move_icon_later(&mut self, i: usize, who: Option<String>, kind: motion::Kind, delay: u64) {
        if !self.motion || self.bars[i].hiding.place() != Place::Out {
            return;
        }
        self.bars[i].start_motion(who, kind, unsafe { windows::Win32::System::SystemInformation::GetTickCount64() } + delay);
        self.arm_icon_motion(i);
    }

    fn arm_icon_motion(&mut self, i: usize) {
        unsafe {
            SetTimer(Some(self.bars[i].hwnd), TIMER_MOTION, motion::FRAME_MS, None);
        }
        self.bars[i].repaint(&self.dev, &self.text, &self.theme);
    }

    /// Bounces the clicked Start button or app icon.
    fn bounce(&mut self, i: usize, part: BarHit) {
        if !self.motion || self.bars[i].hiding.place() != Place::Out { return; }
        let Some(cell) = self.bars[i].click_motion_cell(part) else { return; };
        let kind = if part != BarHit::Start && self.bars[i].style.casino { motion::Kind::Flip } else { motion::Kind::Bounce };
        self.bars[i].start_cell_motion(cell, kind, buttons::now_ms());
        self.arm_icon_motion(i);
    }

    fn on_motion_timer(&mut self, i: usize) {
        let b = &mut self.bars[i];
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        let ordinary = b.moving(now);
        let previously_active = b.last_motion_frame();
        let waiting = self.motion && b.tick_wave(now);
        if !self.motion || (!ordinary && !waiting) || b.hiding.place() != Place::Out {
            b.stop_motions();
            unsafe {
                let _ = KillTimer(Some(b.hwnd), TIMER_MOTION);
            }
        } else if !ordinary && !previously_active && !b.wave_active() {
            // Only waiting for the compositor receipt; no new image to paint.
            return;
        }
        b.repaint(&self.dev, &self.text, &self.theme);
    }

    /// A stationary pointer may not produce another WM_MOUSEMOVE after an
    /// autohide reveal. Use the tracker's normal geometry and start from rest.
    fn resume_reveal_hover(&mut self, i: usize) {
        if !self.motion || !self.cfg.zoom || !self.bars[i].can_zoom() {
            return;
        }
        let b = &self.bars[i];
        let mut point = POINT::default();
        if unsafe { GetCursorPos(&mut point) }.is_err()
            || unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(point) } != b.hwnd
            || !unsafe { ScreenToClient(b.hwnd, &mut point) }.as_bool()
        {
            return;
        }
        let hit = b.hit(point.x, point.y);
        let launcher = matches!(hit, Some(BarHit::Start | BarHit::Notes | BarHit::Todo | BarHit::Task(_)));
        self.move_lens(i, launcher.then_some(if b.side.is_vertical() { point.y } else { point.x }));
        self.set_hover(i, hit);
    }

    fn on_lens_timer(&mut self, i: usize) {
        let out = self.bars[i].can_zoom();
        let now=buttons::now_ms();
        let elapsed=self.bars[i].lens_tick.replace(now).map_or(u64::from(lens::FRAME_MS),|last|now.saturating_sub(last));
        match self.bars[i].lens.step_elapsed(self.cfg.speed.pace(),elapsed).filter(|_| out) {
            Some(l) => {
                self.bars[i].lens = l;
                self.bars[i].draw_lens(&self.dev, &self.text, &self.theme);
                if let Some(part) = self.hover.filter(|(k, _)| *k == self.bars[i].hwnd.0 as isize).map(|(_, p)| p) {
                    self.bars[i].show_hover(Some(part), &self.theme);
                }
            }
            None => unsafe {
                self.bars[i].lens_tick=None;
                let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_LENS);
            },
        }
    }

    fn on_cursor(&mut self, x: i32, y: i32) {
        for i in 0..self.bars.len() {
            self.on_edge_point(i, x, y);
        }
    }

    fn bar_index(&self, hwnd: HWND) -> Option<usize> {
        self.bars.iter().position(|b| b.hwnd == hwnd)
    }

    /// A flyout asked to close (while the host was busy).
    fn on_close(&mut self, w: isize) {
        if self.flyout.as_ref().is_some_and(|f| f.flyout.hwnd.0 as isize == w) {
            self.close_flyout();
        }
    }

    fn set_hover(&mut self, i: usize, part: Option<BarHit>) {
        let key = self.bars[i].hwnd.0 as isize;
        let new = part.map(|p| (key, p));
        if new == self.hover {
            return;
        }
        self.hover = new;
        self.wheel_vol = 0;
        self.tip.hide();
        if part == Some(BarHit::Start) && self.cfg.start_menu {
            // The apps may be read before the click.
            self.catalog.prefetch(&self.tx);
        }
        if new.is_some() {
            // Hover tracking ends with each hover: armed again per part.
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_HOVER | TME_LEAVE, hwndTrack: self.bars[i].hwnd, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut t);
            }
        }
        self.bars[i].show_hover(part, &self.theme);
        self.peek_follows(i, part);
    }
}

/// How much one notch of the wheel turns the volume, as on Windows' own icon.
const VOLUME_PER_NOTCH: f32 = 0.02;
const WHEEL_NOTCH: f32 = 120.0;

/// The speaker level after the wheel turned by `delta`.
fn volume_after_wheel(level: f32, delta: i16) -> f32 {
    (level + f32::from(delta) / WHEEL_NOTCH * VOLUME_PER_NOTCH).clamp(0.0, 1.0)
}

/// The wheel turned over the dock; the island shows the new level.
fn turn_volume(delta: i16) {
    let Ok(audio) = crate::controls::audio::Audio::new() else { return };
    let Some((level, _)) = audio.volume() else { return };
    if let Err(e) = audio.set_volume(volume_after_wheel(level, delta)) {
        log::debug(&format!("taskbar: volume from the wheel failed: {e}"));
    }
}

fn mic_muted() -> Option<bool> {
    Audio::new().ok()?.mic_muted()
}

fn refresh_output_name(tx: EventSender) {
    net::spawn("dock-audio", move || {
        let name = Audio::new().ok().and_then(|a| a.default_output_name());
        tx.send(AppEvent::AudioOutputName(name));
    });
}

fn click(h: BarHit) {
    let win = VK_LWIN.0;
    match h {
        BarHit::Start => send_keys(&[win]),
        BarHit::Desktop => send_keys(&[win, u16::from(b'D')]),
        BarHit::Mic => crate::controls::system::open(tray::MIC_SETTINGS),
        BarHit::Notes | BarHit::Todo | BarHit::Task(_) | BarHit::More | BarHit::Tray(_) | BarHit::Chevron | BarHit::Wifi | BarHit::Volume | BarHit::Battery | BarHit::Clock => {}
    }
}

impl Host {
    pub(super) fn toggle_show_desktop(&mut self) {
        self.close_flyout();
        self.close_peek();
        self.tip.hide();
        self.show_desktop.toggle();
        crate::platform::keyhook::rearm_if_cooled();
    }
}

impl Drop for Host {
    /// Takes the bars down; in Real mode gives Windows' bar back, then
    /// ends the watchdog.
    fn drop(&mut self) {
        self.net_watch = None;
        self.pending_takeover = None;
        // Host destruction retires the short local acknowledgment; there is
        // no pending native focus/restore action at teardown.
        self.cancel_open_motion();
        for app in [crate::window::notes::DetachedApp::Notes, crate::window::notes::DetachedApp::Todo] {
            crate::window::notes::sync_custom_motion(app, false);
        }
        self.reset_native_motion();
        numkeys::set_start_key(false);
        numkeys::set_show_desktop_key(false);
        self.number_keys = None;
        // Apps' icons go back to Windows' bar alone before it returns.
        self.tray = None;
        self.tip.hide();
        self.peek = None;
        self.flyout = None;
        self.fading.clear();
        self.unwatch_power();
        if let Some(w) = self.watching.take() {
            winwatch::stop(HWND(w as *mut _));
            SHELL_MSG.set(0);
        }
        self.bars.clear();
        if let Some(takeover) = self.takeover.take() {
            takeover.finish(&self.held);
        }
    }
}

const START_DISMISS_COOLDOWN_MS: u64 = 80;

fn should_dismiss_start(takeover: bool, custom_start: bool, now_ms: u64, last_dismiss_ms: u64) -> bool {
    takeover && custom_start && (last_dismiss_ms == 0 || now_ms.saturating_sub(last_dismiss_ms) >= START_DISMISS_COOLDOWN_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reactive_start_dismissal_respects_takeover_config_and_cooldown() {
        assert!(!should_dismiss_start(false, true, 1_000, 0));
        assert!(!should_dismiss_start(true, false, 1_000, 0));
        assert!(should_dismiss_start(true, true, 1_000, 0));
        assert!(!should_dismiss_start(true, true, 1_050, 1_000));
        assert!(should_dismiss_start(true, true, 1_080, 1_000));
    }

    #[test]
    fn replacing_explorer_requires_a_working_dock_for_every_requested_screen() {
        assert!(!enough_bars(Mode::Real, 0, 0));
        assert!(!enough_bars(Mode::Real, 1, 0));
        assert!(!enough_bars(Mode::Real, 2, 1));
        assert!(enough_bars(Mode::Real, 2, 2));
        assert!(enough_bars(Mode::Preview, 2, 1));
    }

    #[test]
    fn right_click_on_start_opens_windows_quick_link_menu() {
        assert_eq!(right_menu(Some(BarHit::Start)), RightMenu::WinX);
        assert_eq!(right_menu(Some(BarHit::Task(2))), RightMenu::Task(2));
        assert_eq!(right_menu(Some(BarHit::More)), RightMenu::Nothing);
        assert_eq!(right_menu(None), RightMenu::Dock, "an empty part keeps the dock's menu");
        assert_eq!(right_menu(Some(BarHit::Clock)), RightMenu::Dock);
        assert_eq!(WIN_X, [VK_LWIN.0, b'X' as u16]);
    }

    #[test]
    fn the_wheel_turns_the_volume_two_percent_a_notch() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        assert!(near(volume_after_wheel(0.5, 120), 0.52));
        assert!(near(volume_after_wheel(0.5, -240), 0.46));
        // A touchpad's small steps move it as far as the fingers go.
        assert!(near(volume_after_wheel(0.5, 30), 0.505));
        assert_eq!(volume_after_wheel(0.99, 120), 1.0);
        assert_eq!(volume_after_wheel(0.01, -120), 0.0);
    }

    #[test]
    fn preview_never_hides_windows_taskbar() {
        let t = |enabled, preview| TaskbarCfg { enabled, preview, ..TaskbarCfg::default() };
        assert_eq!(mode_of(&t(true, true)), Some(Mode::Preview));
        assert_eq!(mode_of(&t(false, true)), Some(Mode::Preview));
        assert_eq!(mode_of(&t(true, false)), Some(Mode::Real));
        assert_eq!(mode_of(&t(false, false)), None);
    }

    #[test]
    fn only_topology_rebuilds_while_effective_metrics_relayout() {
        use crate::config::BarShape;
        let base = TaskbarCfg::default();
        assert!(same_bars(&base, &TaskbarCfg { pinned: Some(vec![]), ..base.clone() }));
        assert!(same_bars(&base, &TaskbarCfg { height: 40.0, ..base.clone() }));
        assert!(!same_layout(&base, &TaskbarCfg { height: 40.0, ..base.clone() }));
        assert!(!same_layout(&base, &TaskbarCfg { shape: BarShape::Island, gap: 0.0, ..base.clone() }));
        // A notch ignores the gap; an island moves with it.
        assert!(same_layout(&base, &TaskbarCfg { gap: 0.0, ..base.clone() }));
        let island = TaskbarCfg { shape: BarShape::Island, ..base.clone() };
        assert!(!same_layout(&island, &TaskbarCfg { gap: 0.0, ..island.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { edge: crate::config::BarEdge::Left, ..base.clone() }));
        // Turning auto-hide on or off moves windows, not the docks.
        assert!(same_bars(&base, &TaskbarCfg { autohide: false, ..base.clone() }));
        // Auto may resolve to either side. Explicit horizontal edges ignore alignment.
        for edge in [crate::config::BarEdge::Auto, crate::config::BarEdge::Left, crate::config::BarEdge::Right, crate::config::BarEdge::Top, crate::config::BarEdge::Bottom] {
            let a = TaskbarCfg { edge, ..base.clone() };
            assert_eq!(same_layout(&a, &TaskbarCfg { vertical_align: crate::config::VerticalAlign::Top, ..a.clone() }), matches!(edge, crate::config::BarEdge::Top | crate::config::BarEdge::Bottom));
        }
    }

    #[test]
    fn dock_bar_and_flyout_timer_ids_are_distinct() {
        let bar_ids = [
            crate::window::cursor::TIMER,
            TIMER_CLOCK,
            TIMER_FADE,
            tuck::TIMER_EDGE,
            tuck::TIMER_AWAY,
            TIMER_EXPLORER,
            peekbar::TIMER_PEEK,
            TIMER_LENS,
            TIMER_LOOK,
            TIMER_SPACE,
            peekbar::TIMER_AIM,
            tuck::TIMER_TUCK,
            TIMER_START_KEY,
            TIMER_DEAD,
            card::TIMER,
            TIMER_MOTION,
            TIMER_TAKEOVER,
            tuck::TIMER_REVEAL,
            window_motion::TIMER,
            card::TIMER_OPEN,
            TIMER_PAINT_HEALTH,
            TIMER_DOCK_POINTER,
            TIMER_APPBAR_POSITION,
            TIMER_REFLOW,
        ];
        let bar_unique: std::collections::HashSet<usize> = bar_ids.iter().copied().collect();
        assert_eq!(bar_unique.len(), bar_ids.len(), "duplicate dock bar HWND timer IDs");
        assert!(bar_ids.iter().all(|&id| id != 0));

        let flyout_ids = [
            crate::window::cursor::TIMER,
            buttons::TIMER_CALENDAR,
            buttons::TIMER_QUICK_REFRESH,
            buttons::TIMER_RECENT,
            start_host::TIMER_FLIP,
            panes::TIMER_QUICK_PENDING,
        ];
        let flyout_unique: std::collections::HashSet<usize> = flyout_ids.iter().copied().collect();
        assert_eq!(flyout_unique.len(), flyout_ids.len(), "duplicate dock flyout HWND timer IDs");
        assert!(flyout_ids.iter().all(|&id| id != 0));
    }
}
