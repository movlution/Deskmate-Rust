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

mod appbar;
mod windows_quick;
pub mod badges;
pub mod bar;
mod app_menu;
mod buttons;
mod menus;
mod messages;
mod panes;
mod shell_bar;
mod start_host;
mod start_key;
mod status;
mod card;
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
pub mod start;
mod start_context;
pub mod tasks;
mod tip;
pub mod tray;
mod traybar;
mod tuck;
pub mod watchdog;
pub mod winwatch;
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
    WM_RBUTTONUP, WM_TIMER,
};

use windows::core::w;

use crate::config::{BatteryOpens, Config, TaskbarCfg, Theme};
use crate::controls::audio::Audio;
use crate::controls::panel::volume_glyph;
use crate::controls::service::ControlsState;
use crate::controls::system::send_keys;
use crate::events::{AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_NUMBER, WM_APP_START, WM_APP_TASKS};
use crate::events::WM_APP_APPBAR;
use windows::Win32::UI::Shell::ABN_POSCHANGED;
use crate::layout::RectI;
use crate::log;
use crate::monitors::{self, MonitorInfo};
use crate::net;
use crate::notifications::store::NotifItem;
use crate::popups::volume_keys::next_level;
use crate::render::device::RenderDevice;
use crate::ui::painter::TextCache;
use bar::{Bar, BarHit, BarScene, Mic, NetLook};
use geometry::Side;
use hide::Place;
use tasks::{ShellEvent, TaskList};
use explorer::Marker;
use watchdog::Watchdog;

/// Redraws the clock at the top of each minute (on the first bar).
const TIMER_CLOCK: usize = 1;
/// Drops flyouts once their closing fade is over.
const TIMER_FADE: usize = 2;
/// After Explorer came back: hides its taskbar again as it finishes starting.
const TIMER_EXPLORER: usize = 5;
/// The next frame of the icons growing or shrinking.
const TIMER_LENS: usize = 7;
/// A second look at the windows; see `look_again`.
const TIMER_LOOK: usize = 8;
/// Waits briefly after Win comes up to see whether another app handled it.
const TIMER_START_KEY: usize = 12;
/// A work area change the guard held back, tried again (issue #9).
const TIMER_SPACE: usize = 9;
const TIMER_DEAD: usize = 13;
const DEAD_MS: u32 = 1000;
const DEAD_LOOKS: u32 = 4;
const LOOK_MS: u32 = 500;
const START_SETTLE_MS: u32 = 80;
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

/// Whether a config change needs the bars re-created (rather than redrawn).
fn same_bars(a: &TaskbarCfg, b: &TaskbarCfg) -> bool {
    a.monitors == b.monitors && a.shape == b.shape && a.edge == b.edge && a.height_dip() == b.height_dip() && a.gap_dip() == b.gap_dip() && a.icon_scale() == b.icon_scale()
}

/// Work queued while the host was busy.
enum Deferred {
    Sync(Box<Config>, RenderDevice, EventSender),
    Foreground,
    Displays,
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
    /// A shell hook message (code, lParam).
    Shell(usize, isize),
    /// A window was cloaked or uncloaked.
    Window(isize),
    /// A flyout asked to close (its raw HWND).
    Close(isize),
    /// An app added, changed or removed a tray icon.
    Tray,
    /// Explorer made a taskbar (it restarted), or changed the work area.
    Explorer,
    /// Every notification Windows holds.
    Notifications(Vec<NotifItem>),
    /// Win and a digit (the app, and whether for a new window).
    Number(usize, bool),
    /// The Windows key alone, with its press sequence and external-input snapshot.
    StartKey(usize, usize),
    /// The cursor is at (`x`, `y`) while a dock is tucked.
    Cursor(i32, i32),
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
    /// Whether any dock is currently tucked (readable without borrowing `HOST`).
    static ANY_TUCKED: Cell<bool> = const { Cell::new(false) };
    /// The shell hook's message id (0 until registered; readable while busy).
    static SHELL_MSG: Cell<u32> = const { Cell::new(0) };
    /// The notifications as last reported, for a dock started later.
    static NOTES: RefCell<Vec<NotifItem>> = const { RefCell::new(Vec::new()) };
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
    (msg != 0 && msg == CREATED_MSG.with(|m| *m)) || (msg == WM_SETTINGCHANGE && wp.0 as u32 == SPI_SETWORKAREA.0) || (msg == WM_APP_APPBAR && wp.0 as u32 == ABN_POSCHANGED)
}

struct Host {
    mode: Mode,
    /// Resolved once per start, before Windows' bar is hidden.
    side: Side,
    cfg: TaskbarCfg,
    theme: Theme,
    dev: RenderDevice,
    tx: EventSender,
    text: TextCache,
    bars: Vec<Bar>,
    /// What to put back in Windows (Real mode, once Windows' bar is hidden).
    marker: Option<Marker>,
    /// Keeps Windows' taskbar hidden meanwhile.
    keeper: Option<explorer::Keeper>,
    watchdog: Option<Watchdog>,
    /// Windows' main taskbar window as last hidden: another one means
    /// Explorer restarted.
    explorer: Option<isize>,
    /// Looks left at a restarted Explorer (see `TIMER_EXPLORER`).
    explorer_looks: u32,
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
    /// Something dragged over the dock from elsewhere.
    over: drop::DragOver,
    /// Win+1 to 9 and Win alone, while ours replaces Windows' taskbar.
    number_keys: Option<numkeys::NumberKeys>,
    /// Waiting briefly to see if another app handles a lone Windows key.
    pending_start: Option<PendingStart>,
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
    ENABLED.set(HOST.with_borrow(|h| h.as_ref().is_some_and(|h| h.mode == Mode::Real)));
    ANY_TUCKED.set(HOST.with_borrow(|h| h.as_ref().is_some_and(|h| h.bars.iter().any(|b| b.hiding.place() == Place::Tucked))));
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
        Deferred::Foreground => slot.iter_mut().for_each(Host::on_foreground),
        Deferred::Displays => slot.iter_mut().for_each(Host::on_displays_changed),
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
        Deferred::Shell(code, lp) => slot.iter_mut().for_each(|h| h.on_shell(code, lp)),
        Deferred::Window(w) => slot.iter_mut().for_each(|h| h.on_window(w)),
        Deferred::Close(w) => slot.iter_mut().for_each(|h| h.on_close(w)),
        Deferred::Tray => slot.iter_mut().for_each(Host::on_tray_changed),
        Deferred::Explorer => slot.iter_mut().for_each(Host::check_explorer),
        Deferred::Notifications(all) => slot.iter_mut().for_each(|h| h.on_notifications(&all)),
        Deferred::Number(n, new) => slot.iter_mut().for_each(|h| h.on_number(n, new)),
        Deferred::StartKey(seq, ext_seq) => slot.iter_mut().for_each(|h| h.on_start_key(seq, ext_seq)),
        Deferred::Cursor(x, y) => slot.iter_mut().for_each(|h| h.on_cursor(x, y)),
        Deferred::Start(news) => {
            if let Some(h) = slot.as_mut() {
                h.on_start_news(news);
            }
        }
    });
}

/// Starts, changes or stops the taskbar to match `cfg.taskbar`.
pub fn sync(cfg: &Config, dev: &RenderDevice, tx: &EventSender) {
    run(Deferred::Sync(Box::new(cfg.clone()), dev.clone(), tx.clone()));
}

fn sync_slot(slot: &mut Option<Host>, cfg: &Config, dev: &RenderDevice, tx: &EventSender) {
    let want = mode_of(&cfg.taskbar);
    if let Some(h) = slot.as_mut()
        && Some(h.mode) == want
        && same_bars(&h.cfg, &cfg.taskbar)
    {
        let pins_changed = h.cfg.pinned != cfg.taskbar.pinned;
        let (was_sound, was_mic) = (h.cfg.sound, h.cfg.mic);
        h.cfg = cfg.taskbar.clone();
        numkeys::set_start_key(h.mode == Mode::Real && h.cfg.start_menu);
        if !h.cfg.start_menu {
            h.cancel_pending_start();
        }
        PACE.with(|p| p.set(h.cfg.speed.pace()));
        h.bars.iter_mut().for_each(|b| {
            b.visual.set_pace(h.cfg.speed.pace());
            if !h.cfg.zoom {
                b.lens = lens::Lens::default();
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
        h.set_theme(cfg.active_theme());
        h.refresh_tray();
        h.redraw_all();
        h.keep_space();
        h.refresh_hiding();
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
        AppEvent::AudioDeviceChanged => run(Deferred::AudioDevice),
        AppEvent::AudioOutputName(name) => run(Deferred::AudioOutputName(name.clone())),
        AppEvent::NetStatus(s) => run(Deferred::NetStatus(s.clone())),
        AppEvent::Brightness(b) => run(Deferred::Brightness(*b)),
        AppEvent::Controls(s) => run(Deferred::Controls(s.clone())),
        AppEvent::ReminderDue => run(Deferred::ReminderDue),
        AppEvent::Notifications(all) => {
            // An app turned off in Windows gets no badge either.
            use crate::notifications::windows_settings::{Allowed, for_app};
            let all: Vec<NotifItem> = all.iter().filter(|i| for_app(&i.aumid) != Allowed::Nothing).cloned().collect();
            NOTES.with_borrow_mut(|n| *n = all.clone());
            run(Deferred::Notifications(all));
        }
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

/// Cursor check forwarded from the island's existing poll: wakes a tucked
/// dock even if a topmost or elevated window sits above its 2 px strip.
pub fn on_cursor(x: i32, y: i32) {
    if ANY_TUCKED.get() {
        run(Deferred::Cursor(x, y));
    }
}

/// Monitors were added, removed, moved or rescaled.
pub fn on_displays_changed() {
    run(Deferred::Displays);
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
        if msg == WM_APP_NUMBER {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Number(wp.0, lp.0 != 0)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_START {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::StartKey(wp.0, lp.0 as usize)));
            return Some(LRESULT(0));
        }
        if is_explorer_news(msg, wp) {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Explorer));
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
    /// Builds the bars; in Real mode hides Windows' bar first. `None` (with
    /// Windows' bar given back) when no bar could be made.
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
            theme: cfg.active_theme().clone(),
            dev: dev.clone(),
            tx: tx.clone(),
            text: TextCache::default(),
            bars: Vec::new(),
            marker: None,
            keeper: None,
            watchdog: None,
            explorer: None,
            explorer_looks: 0,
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
            icons: icons::IconCache::default(),
            card: card::Feedback::default(),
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
            over: drop::DragOver::default(),
            number_keys: None,
            pending_start: None,
            catalog: start::Catalog::default(),
        };
        if mode == Mode::Real {
            // The watchdog first: from the moment Windows' bar is hidden,
            // something outside this process can put it back.
            h.watchdog = watchdog::spawn().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok();
            h.marker = explorer::hide().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok();
            // Only with a marker: without one nothing could bring it back.
            h.keeper = h.marker.and_then(|_| explorer::Keeper::start());
        }
        h.explorer = explorer::explorer_main_tray().map(|t| t.0 as isize);
        h.add_bars(geometry::wanted_monitors(&monitors::enumerate(), h.cfg.monitors));
        if h.bars.is_empty() {
            log::debug("taskbar: no bar could be created; leaving Windows' taskbar as it was");
            return None; // Drop gives Windows' bar back.
        }
        h.keep_space();
        h.load_pins();
        h.watch_tasks();
        for w in winwatch::enum_tasks() {
            h.tasks.upsert(w);
        }
        h.tasks.set_active(winwatch::foreground());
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

    fn add_bars(&mut self, mons: Vec<MonitorInfo>) {
        for m in mons {
            match Bar::new(&self.dev, &m, &self.cfg, self.side) {
                Ok(mut b) => {
                    if let Err(e) = b.visual.set_theme(&self.theme) {
                        log::debug(&format!("taskbar theme failed: {e}"));
                    }
                    self.bars.push(b);
                }
                Err(e) => log::debug(&format!("taskbar bar for {} failed: {e}", m.id)),
            }
        }
    }

    fn set_theme(&mut self, t: &Theme) {
        self.theme = t.clone();
        for b in &mut self.bars {
            if let Err(e) = b.visual.set_theme(t) {
                log::debug(&format!("taskbar theme failed: {e}"));
            }
        }
    }

    fn scene(&mut self, i: usize) -> BarScene {
        let hwnd = self.bars[i].hwnd;
        let tasks = self.task_cells(i);
        let (tray, chevron) = self.tray_scene(i);
        BarScene {
            clock: self.cfg.clock.then(|| if self.side.is_vertical() { clock::clock_text_short() } else { clock::clock_text() }),
            accent: self.theme.accent,
            hover: self.hover.filter(|(h, _)| *h == hwnd.0 as isize).map(|(_, p)| p),
            start_open: self.flyout.as_ref().is_some_and(|f| f.bar == i && f.start.is_some()),
            mic: self.mic_button(),
            wifi: self.cfg.wifi.then(|| NetLook { icon: self.net_status.icon, internet: self.net_status.internet }),
            volume: self.cfg.sound.then(|| self.volume.unwrap_or((0.0, true))),
            battery: self.battery,
            tasks,
            tray,
            chevron,
            desktop: self.cfg.desktop,
            desktop_line: self.cfg.desktop_line,
        }
    }

    /// Draws dock `i`; one that is tucked away is drawn when it comes out.
    pub(super) fn redraw(&mut self, i: usize) {
        if self.bars[i].hiding.place() != Place::Out {
            return;
        }
        let scene = self.scene(i);
        self.bars[i].draw(&self.dev, &self.text, &self.theme, scene);
        if self.tray_bar() == Some(i) {
            self.publish_tray_rects();
        }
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

    fn tick(&mut self) {
        // Explorer may have taken its strip back without a word.
        self.keep_space();
        self.battery = crate::controls::system::battery();
        self.redraw_all();
        self.arm_clock();
    }

    fn on_foreground(&mut self) {
        // Explorer can show its bar again (e.g. around the Start menu).
        if self.mode == Mode::Real {
            explorer::rehide();
        }
        if let Some(t) = &self.tray {
            t.ensure_first();
        }
        self.check_explorer();
        self.refresh_hiding();
        // Also called as the front window moves: the rest is only for a new one.
        let front = winwatch::foreground();
        self.bars.iter().for_each(Bar::raise_strip);
        if self.pending_start.is_some_and(|p| p.fg != front) {
            self.cancel_pending_start();
        }
        if front != self.front {
            self.front = front;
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

    fn on_displays_changed(&mut self) {
        self.cancel_card();
        self.cancel_pending_start();
        let all = monitors::enumerate();
        let wanted = geometry::wanted_monitors(&all, self.cfg.monitors);
        let ids: Vec<String> = self.bars.iter().map(|b| b.monitor.id.clone()).collect();
        let (create, remove) = geometry::reconcile(&ids, &wanted);
        self.bars.retain(|b| !remove.contains(&b.monitor.id));
        for b in &mut self.bars {
            if let Some(m) = wanted.iter().find(|m| m.id == b.monitor.id) {
                b.monitor = m.clone();
            }
            if let Err(e) = b.place(&self.dev) {
                log::debug(&format!("taskbar place failed: {e}"));
            }
        }
        self.add_bars(create);
        self.keep_space();
        self.hover = None;
        // New scales need new icons, and a flyout may hang from a gone bar.
        self.icons.clear();
        self.flyout = None;
        self.peek = None;
        self.fading.clear();
        self.redraw_all();
        self.refresh_hiding();
        self.arm_clock();
        // The first bar may be a new one.
        self.watch_power();
        self.watch_tasks();
        self.place_tray();
    }

    /// Feeds the pins to the task list. The first time, they're imported
    /// from Windows' own taskbar and saved to the config.
    fn load_pins(&mut self) {
        let entries = match &self.cfg.pinned {
            Some(list) => list.clone(),
            None => {
                let list = pins::import_windows_pins();
                log::debug(&format!("taskbar: imported {} pins from Windows", list.len()));
                if let Err(e) = crate::settings::edit::save_key("taskbar", "pinned", &crate::settings::edit::toml_array(&list)) {
                    log::debug(&format!("taskbar: {e}"));
                }
                self.cfg.pinned = Some(list.clone());
                list
            }
        };
        self.tasks.set_pins(entries.iter().map(|e| pins::keys_for(e)).collect());
    }

    /// Window events go to the first bar; moves them when it changes.
    fn watch_tasks(&mut self) {
        let first = self.bars.first().map(|b| b.hwnd.0 as isize);
        if first == self.watching {
            return;
        }
        if let Some(old) = self.watching.take() {
            winwatch::stop(HWND(old as *mut _));
            SHELL_MSG.set(0);
        }
        if let Some(f) = first {
            SHELL_MSG.set(winwatch::start(HWND(f as *mut _)));
            self.watching = first;
        }
        self.watch_numbers();
    }

    /// Win+1 to 9 and Win alone are reported to the first bar too.
    fn watch_numbers(&mut self) {
        let Some(b) = self.bars.first().filter(|_| self.mode == Mode::Real) else { return };
        match &self.number_keys {
            Some(k) => k.report_to(b.hwnd),
            None => self.number_keys = numkeys::NumberKeys::start(b.hwnd).map_err(|e| log::debug(&format!("taskbar: {e}"))).ok(),
        }
        numkeys::set_start_key(self.cfg.start_menu);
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

    /// The pointer is at `at` (px along dock `i`), or has left it: the icons
    /// grow or shrink.
    fn move_lens(&mut self, i: usize, at: Option<i32>) {
        let b = &mut self.bars[i];
        if b.hiding.place() != Place::Out {
            return;
        }
        let next = match at {
            Some(px) if self.cfg.zoom && self.motion => lens::Lens { at: px as f32 / b.monitor.scale, on: true, ..b.lens },
            _ => lens::Lens { on: false, ..b.lens },
        };
        if next == b.lens {
            return;
        }
        let turned = next.on != b.lens.on;
        b.lens = next;
        if turned {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_LENS, lens::FRAME_MS, None);
            }
        } else if next.step(self.cfg.speed.pace()).is_none() {
            // Still coming in, the timer paints it.
            self.bars[i].repaint(&self.dev, &self.text, &self.theme);
        }
    }

    fn on_lens_timer(&mut self, i: usize) {
        let out = self.bars[i].hiding.place() == Place::Out;
        match self.bars[i].lens.step(self.cfg.speed.pace()).filter(|_| out) {
            Some(l) => {
                self.bars[i].lens = l;
                self.bars[i].draw_lens(&self.dev, &self.text, &self.theme);
                if let Some(part) = self.hover.filter(|(k, _)| *k == self.bars[i].hwnd.0 as isize).map(|(_, p)| p) {
                    self.bars[i].show_hover(Some(part), &self.theme);
                }
            }
            None => unsafe {
                let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_LENS);
            },
        }
    }

    /// Runs `f` on the task list and redraws when a button changed (a title
    /// alone changes nothing on the dock).
    fn update_tasks(&mut self, f: impl FnOnce(&mut TaskList) -> bool) {
        let (groups, active) = (self.tasks.groups().to_vec(), self.tasks.active());
        if f(&mut self.tasks) && (self.tasks.groups() != groups.as_slice() || self.tasks.active() != active) {
            log::debug(&format!("taskbar: {} buttons", self.tasks.groups().len()));
            self.redraw_all();
            self.refresh_flyout();
            self.refresh_peek();
            self.refresh_hiding();
        }
    }

    fn on_shell(&mut self, code: usize, lp: isize) {
        match tasks::shell_event(code, lp) {
            Some(ShellEvent::Created(w)) => {
                self.on_window(w);
                self.look_again();
            }
            Some(ShellEvent::Redraw(w)) => self.on_window(w),
            Some(ShellEvent::Destroyed(w)) => self.update_tasks(|t| t.remove(w)),
            // Our own dock, menus and flyouts coming forward change nothing.
            Some(ShellEvent::Activated(Some(h))) if self.is_ours(h) => {}
            Some(ShellEvent::Activated(w)) => {
                // A window can gain focus before Windows reported it created.
                if let Some(h) = w
                    && self.tasks.window(h).is_none()
                {
                    self.on_window(h);
                }
                if let Some(activated) = w
                    && self.tasks.window(activated).is_some()
                {
                    for task in self.tasks.handles().filter_map(|h| self.tasks.window(h)).filter(|t| winwatch::is_whatsapp_main(t)) {
                        winwatch::normalize_whatsapp_order(task, activated);
                    }
                }
                self.update_tasks(|t| t.set_active(w));
                self.saw_active();
                self.redraw_all();
                self.look_again();
            }
            Some(ShellEvent::Flash(w)) => self.update_tasks(|t| t.flash(w)),
            None => {}
        }
    }

    /// Re-reads one window: it gains, keeps or loses its button.
    fn on_window(&mut self, w: isize) {
        let task = winwatch::task(HWND(w as *mut _));
        self.update_tasks(|t| match task {
            Some(tw) => t.upsert(tw),
            None => t.remove(w),
        });
    }

    /// Some apps (Discord, when opened from the tray) show a window first and
    /// ask for its button a moment later, which nobody is told about.
    fn look_again(&self) {
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_LOOK, LOOK_MS, None);
            }
        }
    }

    fn on_look_timer(&mut self, hwnd: HWND) {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_LOOK);
        }
        let (come, gone) = self.tasks.differences(&winwatch::task_handles());
        for w in come.into_iter().chain(gone) {
            self.on_window(w);
        }
    }

    /// The window follows a dock that finished shrinking.
    fn on_anim_done(&mut self, key: isize, seq: usize) {
        let Some(i) = self.bars.iter().position(|b| b.hwnd.0 as isize == key) else { return };
        if !self.bars[i].visual.is_current_anim(seq) {
            return;
        }
        let was_tucking = self.bars[i].is_tucking();
        match self.bars[i].finish_shrink() {
            Ok(true) => self.redraw(i),
            Ok(false) => {}
            Err(e) => log::debug(&format!("taskbar resize failed: {e}")),
        }
        if was_tucking && !self.bars[i].is_tucking() {
            unsafe {
                let _ = KillTimer(Some(self.bars[i].hwnd), tuck::TIMER_TUCK);
            }
            self.wake_if_at_edge(i);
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
        BarHit::Task(_) | BarHit::More | BarHit::Tray(_) | BarHit::Chevron | BarHit::Wifi | BarHit::Volume | BarHit::Battery | BarHit::Clock => {}
    }
}

impl Drop for Host {
    /// Takes the bars down; in Real mode gives Windows' bar back, then
    /// ends the watchdog.
    fn drop(&mut self) {
        self.net_watch = None;
        numkeys::set_start_key(false);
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
        self.keeper = None;
        if self.mode == Mode::Real
            && let Some(m) = self.marker.take().or_else(explorer::read_marker)
        {
            explorer::restore(&m, &self.held);
        }
        self.watchdog = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn pins_redraw_but_size_shape_gap_and_edge_rebuild() {
        use crate::config::BarShape;
        let base = TaskbarCfg::default();
        assert!(same_bars(&base, &TaskbarCfg { pinned: Some(vec![]), ..base.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { height: 40.0, ..base.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { shape: BarShape::Island, gap: 0.0, ..base.clone() }));
        // A notch ignores the gap; an island moves with it.
        assert!(same_bars(&base, &TaskbarCfg { gap: 0.0, ..base.clone() }));
        let island = TaskbarCfg { shape: BarShape::Island, ..base.clone() };
        assert!(!same_bars(&island, &TaskbarCfg { gap: 0.0, ..island.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { edge: crate::config::BarEdge::Left, ..base.clone() }));
        // Turning auto-hide on or off moves windows, not the docks.
        assert!(same_bars(&base, &TaskbarCfg { autohide: false, ..base.clone() }));
    }
}
