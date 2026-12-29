//! App: owns config, devices, the island visual, panels and the tray; reacts
//! to window messages and `AppEvent`s on the UI thread.
//!
//! The closed island (collapsed pill or slim line) is click-through: a 100 ms
//! poll watches the cursor and opens the island after it rests there for
//! `hover_delay_ms`. The open island takes mouse input normally.

use std::sync::mpsc::Receiver;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_NEXT, VK_PRIOR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, KillTimer, PostMessageW, RegisterWindowMessageW, SPI_SETDESKWALLPAPER, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetTimer, SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_HOTKEY, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SYSCHAR, WM_SYSKEYUP, WM_TIMER,
};
use windows::core::{HSTRING, Result, w};

use crate::i18n::{tr, trf};
use crate::config::{self, Config, ConfigHolder, Dodge, FollowMode, OpenOn, Rgba};
use crate::events::{AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_EVENT, WM_APP_FOREGROUND, WM_APP_PICKER, WM_APP_PREVIEW, WM_APP_QUIT, WM_APP_SHOW, WM_APP_TRAY};
use crate::layout::{RectF, RectI, SizeClass, corner_radius, frame_rect, island_rect, island_size_dip};
use crate::log;
use crate::monitors::{self, MonitorInfo};

use crate::music::panel::MusicPanel;
use crate::panels::{Ctx, Panel, PanelId, panel_order};
use crate::popups::sources::{self, AudioWatch, BluetoothWatch};
use crate::popups::volume_keys::{self, VolumeKeys};
use crate::setup::identity::Outcome;
use crate::popups::{self as popup, PopupKind, PopupQueue};
use crate::preview::{Preview, Signal};
use crate::presence::{HoverDwell, Presence, hover_zone, presence, rest_size};
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::platform::clock;
use crate::search::panel::SearchAction;
use crate::taskbar;
use crate::tools::{
    self, News, capture,
    picker::{self, Picked, Picker},
};
use crate::ui::hit::{Action, HitRegion, drag_action, drag_out, hit_test};
use crate::ui::painter::{Painter, TextCache, TextStyle, draw_on, draw_part};
#[cfg(test)]
use crate::ui::tabs::draw_tabs;
use crate::ui::tabs::{TAB_ROW_HEIGHT, TabWheel, draw_controls_title_tip, draw_tabs_with_update, draw_update, step_tab};
use crate::ui::touch::{self, Lift, TouchDrag};
use crate::update::{self, Finished, Status};
use crate::window::tray::{Tray, TrayCommand};
use crate::window::hotkeys::{Hotkeys, JOBS, Job, Refused};
use crate::window::{foreground, motion::enabled as windows_animates, overlay};

mod access;
mod flap;
mod frames;
mod messages;
mod notices;
mod notes_window;
mod todo_window;
mod placement;
mod reconfig;
mod switch;
mod watching;
#[cfg(test)]
mod startup_hit_tests;

use switch::{Switch, tab_split};

const TIMER_COLLAPSE: usize = 1;
const TIMER_POLL: usize = 2;
const TIMER_POPUP: usize = 3;
/// Twice a second while the open panel shows something that moves (seek bar, lyrics).
const TIMER_TICK: usize = 4;
/// Waits after a clipboard change before reading it, so the copying app
/// can finish writing (reading at once makes its write fail).
const TIMER_CLIP: usize = 5;
const CLIP_SETTLE_MS: u32 = 150;
/// Windows' volume popup can come a little after ours.
const OSD_AWAY_MS: u64 = 2500;
/// The idle island's clock moves on.
const TIMER_IDLE: usize = 6;
/// Now and then, with "Change every day" on: is there a new wallpaper?
const TIMER_DAILY: usize = 7;
/// The file preview follows the selection.
const TIMER_PREVIEW: usize = 8;
/// The island closes before a screenshot asked for in it.
const TIMER_SHOT: usize = 9;
const SHOT_WAIT_MS: u32 = 450;
const GLYPH_UPDATE: char = '\u{E896}';
const GLYPH_BELL_OFF: char = '\u{E7ED}';
/// Windows have settled after another one came to the front.
const TIMER_SETTLE: usize = 11;
const SETTLE_MS: u32 = 400;
/// Exact hover-dwell completion while pointer sits on the closed island.
const TIMER_DWELL: usize = 12;
/// Shows closed content right after fade-out while the shrink spring finishes.
const TIMER_CONTENT: usize = 13;
const CONTENT_SWAP_MS: u32 = 80;
/// Opens the next tab once the click on it has been shown (`select_tab`).
const TIMER_SWITCH: usize = 14;
/// Asks again for keys another program had.
const TIMER_KEYS: usize = 10;
/// Frames of the closed island's redrawn animations (`frames`).
const TIMER_FRAMES: usize = 15;
const TIMER_CONFIG_RETRY: usize = 16;
const TIMER_EVENT_RETRY: usize = 17;
const TIMER_CLICK_OPEN_RETRY: usize = 34;
const TIMER_ALT_TAB: usize = 35;
const CONFIG_RETRY_MS: u32 = 350;
const CONFIG_READ_RETRIES: u8 = 3;
const DAILY_MS: u32 = 30 * 60_000;
/// The idle island while a timer runs.
const COUNTDOWN_MS: u32 = 1000;
/// The idle island's text (DIP), and the gap between time and day.
const IDLE_TEXT: f32 = 12.5;
const IDLE_GAP: f32 = 8.0;
/// Pointer travel (DIP) with the button down that turns a click into a drag.
const DRAG_START_DIP: f32 = 6.0;
/// Live activity on the closed island: art at the left, bars at the right (DIP).
const LIVE_ART: f32 = 22.0;
const LIVE_BARS_W: f32 = 19.5;
const LIVE_BARS_H: f32 = 14.0;
const LIVE_PAD: f32 = 7.0;

/// The closed island's picture and equaliser heights (DIP): as usual, or
/// smaller on a lower island, so both keep room above and below.
fn live_sizes(h: f32) -> (f32, f32) {
    (LIVE_ART.min(h - 6.0), LIVE_BARS_H.min(h - 10.0))
}
const WM_INPUT: u32 = 0x00FF;
const WM_POWERBROADCAST: u32 = 0x0218;
/// Cursor poll while the island is visible: hover dwell and monitor follow.
const POLL_MS: u32 = 50;
/// How often the pointer check also looks whether an always-on-top window
/// has come over the island or the dock.
const TOP_CHECK_MS: u64 = 250;
/// From Win32_UI_Controls; defined here to avoid pulling in that whole feature.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// One wheel notch: a finger's swipe turns the tabs by this much.
const WHEEL_NOTCH: i32 = 120;
/// Content fades: out fast when closing, in once the shape has mostly grown.
const FADE_OUT_MS: i64 = 70;
const FADE_IN_MS: i64 = 130;
const FADE_IN_DELAY_MS: i64 = 50;
/// Tab hover highlight on the open island.
const TAB_HOVER_ALPHA: u8 = 0x1A;
const TAB_HOVER_RADIUS: f32 = 8.0;

pub struct App {
    pub cfg: ConfigHolder,
    config_error: Option<config::ConfigError>,
    config_retries: u8,
    tx: EventSender,
    rx: Receiver<AppEvent>,
    dev: RenderDevice,
    visual: IslandVisual,
    /// The music's colour the island is tinted with, while it plays.
    tinted: Option<crate::config::Rgba>,
    /// Whether the island is solid now (see `solid_closed`).
    solid_now: bool,
    text: TextCache,
    monitor: MonitorInfo,
    monitor_count: usize,
    size: SizeClass,
    presence: Presence,
    dwell: HoverDwell,
    /// Where the window currently is (physical px).
    window_rect: RectI,
    startup_presented: bool,
    shape_at_rest: bool,
    shape_recovery: Option<(usize, u64)>,
    rest_region: overlay::RestRegion,
    /// Where the island is heading (physical px).
    target_rect: RectI,
    paused: bool,
    polling_ms: Option<u32>,
    /// The hover delay's timer is set: the pointer check runs often, and
    /// setting or killing a timer each time costs more than the check.
    dwell_armed: bool,
    /// When the pointer check next looks for windows over ours (tick ms).
    next_top_check: u64,
    tracking_leave: bool,
    collapse_pending: bool,
    collapse_due: u64,
    /// Whether the closed island's content has been drawn and faded in for the current state.
    content_shown: bool,
    /// Absolute earliest publication time for the current closed-content transition.
    content_due: Option<u64>,
    panels: Vec<Box<dyn Panel>>,
    notes_window: Option<crate::window::notes::Window>,
    todo_window: Option<crate::window::notes::Window>,
    active: usize,
    /// A tab switch on its way.
    switch: Option<Switch>,
    hits: Vec<HitRegion>,
    /// A slider or seek bar being dragged while the button is down: its
    /// rect (DIP) and its action.
    dragging: Option<(RectF, Action)>,
    /// Something that can be dragged out is pressed (DIP point): moving
    /// 6 DIP does this.
    press: Option<(f32, f32, Action)>,
    /// The wheel over the tabs (or sideways) going from tab to tab.
    tab_wheel: TabWheel,
    /// A finger on the open island, from touch-down to lift.
    touch: Option<TouchDrag>,
    /// The active panel follows the pointer until the button is up.
    pressed_in: bool,
    /// The press that opened the notch must not activate a freshly shown control.
    opening_press: bool,
    /// Non-drag action at button-down; a different target at release cancels it.
    click_press: Option<Action>,
    notch_keys: crate::ui::field::Keyboard,
    key_focus: Option<Action>,
    editor_focus: Option<Action>,
    notch_access: crate::window::notch_access::Access,
    /// A part lit only because it is held down (DIP); it goes dark again
    /// when let go. Tabs are lit by hovering already.
    press_lit: Option<RectF>,
    /// Existing public hit index only. Never retain note text, URLs or clipboard payloads for feedback.
    ack_hit: Option<usize>,
    /// The first half of a character that comes in two.
    half_char: Option<u16>,
    /// The closed clock, a level's number and the cover, animated by redrawing.
    frames: frames::Frames,
    /// Exact currently selected popup visual generation; a redraw cannot
    /// own an earned result from another popup.
    popup_visual_generation: Option<u64>,
    popups: PopupQueue,
    /// Popups that wait until the island can show them.
    waiting: Vec<PopupKind>,
    audio: Option<AudioWatch>,
    bluetooth: Option<BluetoothWatch>,
    /// Holds the volume keys so only the notch shows the volume popup.
    volume_keys: Option<VolumeKeys>,
    /// Opened from the dock: stays open until this tick (ms) or until the
    /// pointer arrives, as it starts far from the island.
    held_until: Option<u64>,
    brightness: Option<windows::Win32::System::Power::HPOWERNOTIFY>,
    /// The first brightness broadcast after registering is the current value.
    brightness_primed: bool,
    caps_registered: bool,
    hotkeys: Hotkeys,
    refused: Refused,
    switcher: taskbar::Switcher,
    preview: Option<Preview>,
    picker: Option<Picker>,
    /// The screenshot waiting for the island to close is of the whole screen.
    shot_whole: Option<bool>,
    /// The wallpaper section a new picture comes from every day.
    daily_from: Option<crate::wallpaper::sources::Section>,
    /// The calendar was opened for want of music, not picked.
    stood_in: bool,
    tray: Tray,
    taskbar_created: u32,
    /// An emergency restore stays in effect even if settings cannot be saved.
    taskbar_released: bool,
    restarting: bool,
    batch_paint: Option<bool>,
    event_retry_armed: bool,
    deferred_event: Option<AppEvent>,
    pending_click_open: Option<(u64, u8)>,
}

/// Whether an event that changed the panels needs the island redrawn. The slim
/// line only shows the music colour, so it redraws just when that changes.
fn needs_redraw(size: SizeClass, changed: bool, before: Option<crate::config::Rgba>, after: Option<crate::config::Rgba>) -> bool {
    changed && (size != SizeClass::Slim || before != after)
}

/// Whether a background redraw is safe for the current surface anchor (not
/// mid-closing fade and not awaiting a closed size change).
fn should_redraw_surface(content_shown: bool, rest_changed: bool) -> bool {
    content_shown && !rest_changed
}

/// Only live/ready states may redraw from panel events; during a closing fade
/// (`content_shown == false`), `finish_shrink` draws the new state after settling.
fn should_redraw_panel_update(
    content_shown: bool,
    rest_changed: bool,
    size: SizeClass,
    changed: bool,
    before: Option<crate::config::Rgba>,
    after: Option<crate::config::Rgba>,
) -> bool {
    should_redraw_surface(content_shown, rest_changed) && needs_redraw(size, changed, before, after)
}

fn can_select_tab(size: SizeClass) -> bool {
    size == SizeClass::Expanded
}

/// Whether a press on the island opens it: only while closed, when it opens
/// on click, and not on a notification, whose press opens its app.
fn press_opens(open_on: OpenOn, size: SizeClass, notification: bool) -> bool {
    open_on == OpenOn::Click && size != SizeClass::Expanded && !notification
}

fn is_open_full_note(action: &Action) -> bool {
    matches!(action, Action::Note(crate::notes::panel::NoteAction::OpenFull))
}

/// Whether panel hit regions, actions, and hover highlights are active.
fn can_interact_with_panel(size: SizeClass, content_shown: bool) -> bool {
    size == SizeClass::Expanded && content_shown
}

/// Whether a closed island can expand onto a requested tab right now.
fn can_open_tab(paused: bool, presence: Presence) -> bool {
    !paused && presence != Presence::Hidden
}

/// The tab row with tab `selected` lit, and the update button when there is
/// one; returns the area below it.
fn draw_tab_row(p: &mut Painter, full: RectF, order: &[PanelId], selected: usize, hits: &mut Vec<HitRegion>) -> RectF {
    let ready = matches!(update::status(), Status::Ready(_));
    let area = draw_tabs_with_update(p, full, order, order[selected], ready, hits);
    if ready {
        draw_update(p, full, order.len(), hits);
    }
    area
}

// Pointer hover lights the target in the compositor only, as on every tab.
// The auxiliary full name is reserved for explicit keyboard focus.
fn draw_notch_keyboard_title(p: &mut Painter, full: RectF, area: RectF, active: PanelId, hits: &[HitRegion], focus: Option<&Action>) -> bool {
    matches!(focus, Some(Action::SelectTab(PanelId::Controls))) && draw_controls_title_tip(p, full, area, active, hits.first().map(|tab| tab.rect.x))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ClickTarget {
    PopupNotif(crate::notifications::store::NotifKey),
    Panel,
    Ignore,
}

fn classify_click(size: SizeClass, content_shown: bool, action: &Action) -> ClickTarget {
    if size == SizeClass::Popup
        && content_shown
        && let Action::Notif(crate::notifications::panel::NotifAction::Open(id)) = action
    {
        return ClickTarget::PopupNotif(*id);
    }
    if can_interact_with_panel(size, content_shown) {
        return ClickTarget::Panel;
    }
    ClickTarget::Ignore
}

/// Corner radius (px), whether the top is flush with the screen edge, and
/// shoulder width (px) for a state.
fn shape_of(island: &crate::config::IslandCfg, size: SizeClass, scale: f32) -> (f32, Option<crate::render::shoulder::Edge>, f32) {
    let hang = island.shape == crate::config::Shape::Hanging || size == SizeClass::Slim;
    let edge = hang.then_some(crate::render::shoulder::Edge::Top);
    (corner_radius(island, size, scale), edge, crate::layout::shoulder_snapped_dip(island, size, scale) * scale)
}

/// The closed island with nothing going on: the time, the day (or what is
/// left of a running timer), and an optional strip indicator.
fn draw_idle(
    p: &mut Painter,
    area: RectF,
    theme: &crate::config::Theme,
    dot: Option<crate::panels::StripIndicator>,
    countdown: Option<String>,
    time: &str,
    turning: Option<(&str, f32)>,
) {
    let time = time.to_string();
    let soft_color = if countdown.is_some() { theme.accent } else { theme.subtext };
    let day = countdown.unwrap_or_else(clock::day_text);
    let bold = TextStyle { size: IDLE_TEXT + 1.0, weight: 600, color: theme.text, ..TextStyle::default() };
    let soft = TextStyle { size: IDLE_TEXT, color: soft_color, ..TextStyle::default() };
    let mark = if dot.is_some() { 14.0 } else { 0.0 };
    let tw = (p.text_width(&time, &bold).ceil() + 1.0).min((area.w - 16.0 - mark).max(0.0));
    let max_dw = (area.w - 16.0 - tw - IDLE_GAP - mark).max(0.0);
    let dw = (p.text_width(&day, &soft).ceil() + 1.0).min(max_dw);
    let x = area.x + ((area.w - tw - IDLE_GAP - dw - mark) / 2.0).max(8.0);
    match turning {
        Some((old, t)) => flap::draw(p, RectF { x, y: area.y, w: tw, h: area.h }, old, &time, t, &bold),
        None => p.text(&time, RectF { x, y: area.y, w: tw, h: area.h }, &bold),
    }
    if dw > 0.0 {
        p.text(&day, RectF { x: x + tw + IDLE_GAP, y: area.y, w: dw, h: area.h }, &soft);
    }
    if let Some(d) = dot {
        p.icon(d.glyph, RectF { x: x + tw + IDLE_GAP + dw + 2.0, y: area.y, w: 12.0, h: area.h }, 9.0, d.color);
    }
}

fn make_panel(id: PanelId, tx: &EventSender) -> Box<dyn Panel> {
    match id {
        PanelId::Music => Box::new(MusicPanel::new(tx.clone())),
        PanelId::Ai => Box::new(crate::ai::panel::AiPanel::default()),
        PanelId::Calendar => Box::new(crate::calendar::panel::CalendarPanel::new(tx)),
        PanelId::Todo => Box::new(crate::todo::panel::TodoPanel::new()),
        PanelId::Notes => Box::new(crate::notes::panel::NotesPanel::new()),
        PanelId::Shelf => Box::new(crate::shelf::panel::ShelfPanel::new()),
        PanelId::ScreenTime => Box::new(crate::screentime::panel::TimePanel::new()),
        PanelId::Widgets => Box::new(crate::widgets::panel::WidgetsPanel::new()),
        PanelId::Wallpapers => Box::new(crate::wallpaper::panel::WallPanel::new()),
        PanelId::Search => Box::new(crate::search::panel::SearchPanel::new()),
        PanelId::Tools => Box::new(tools::panel::ToolsPanel::new()),
        PanelId::TaskMgr => Box::new(crate::taskmgr::panel::TaskPanel::new()),
        PanelId::Clipboard => Box::new(crate::clipboard::panel::ClipPanel::new()),
        PanelId::Notifications => Box::new(crate::notifications::panel::NotifPanel::new(tx)),
        PanelId::Controls => Box::new(crate::controls::panel::ControlsPanel::new()),
    }
}

/// The tab the island opens on: a notification's own while one shows.
fn tab_on_open(popup: Option<&PopupKind>, ids: &[PanelId], active: usize) -> usize {
    match popup {
        Some(PopupKind::Notification { .. }) => ids.iter().position(|i| *i == PanelId::Notifications).unwrap_or(active),
        _ => active,
    }
}

fn panel_ids(cfg: &Config) -> Vec<PanelId> {
    let order = panel_order(&cfg.panels);
    if order.is_empty() { vec![PanelId::Music] } else { order }
}

/// Builds panels in config order, reusing existing ones (they keep their
/// state and background services).
fn arrange_panels(ids: &[PanelId], mut old: Vec<Box<dyn Panel>>, tx: &EventSender) -> Vec<Box<dyn Panel>> {
    ids.iter()
        .map(|id| match old.iter().position(|p| p.id() == *id) {
            Some(i) => old.swap_remove(i),
            None => make_panel(*id, tx),
        })
        .collect()
}

impl App {
    /// Constructs a hidden UI. No taskbar takeover, source watchers, or first-show input dispatch here.
    fn hidden(holder: ConfigHolder, tx: EventSender, rx: Receiver<AppEvent>) -> Result<Self> {
        let cfg = &holder.current;
        let hwnd = tx.hwnd();
        let dev = RenderDevice::new()?;
        let mut visual = IslandVisual::new(&dev, hwnd)?;
        visual.content_from_island();
        visual.set_pace(cfg.taskbar.speed.pace());
        visual.set_theme(&cfg.notch_theme())?;
        let monitor = choose_monitor(cfg).unwrap_or(MonitorInfo { id: String::new(), rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 }, scale: 1.0, primary: true });
        if let Err(e) = visual.set_notch_arcade(cfg.notch_arcade_ace(), monitor.scale, crate::config::Rgba(210, 171, 106, 255)) {
            log::debug(&format!("Notch chrome failed: {e}"));
        }
        let tray = Tray::add(hwnd, cfg.general.show_tray_icon);
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let mut panels = arrange_panels(&panel_ids(cfg), Vec::new(), &tx);
        for panel in &mut panels { panel.set_motion_pace(cfg.taskbar.speed.pace()); }
        Ok(App {
            cfg: holder,
            config_error: None,
            config_retries: CONFIG_READ_RETRIES,
            tx,
            rx,
            dev,
            visual,
            tinted: None,
            solid_now: false,
            text: TextCache::default(),
            monitor,
            monitor_count: monitors::enumerate().len(),
            size: SizeClass::Collapsed,
            presence: Presence::Normal,
            dwell: HoverDwell::default(),
            window_rect: RectI::default(),
            startup_presented: false,
            shape_at_rest: false,
            shape_recovery: None,
            rest_region: overlay::RestRegion::default(),
            target_rect: RectI::default(),
            paused: false,
            polling_ms: None,
            dwell_armed: false,
            next_top_check: 0,
            tracking_leave: false,
            collapse_pending: false,
            collapse_due: 0,
            content_shown: true,
            content_due: None,
            panels,
            notes_window: None,
            todo_window: None,
            active: 0,
            switch: None,
            hits: Vec::new(),
            dragging: None,
            press: None,
            tab_wheel: TabWheel::default(),
            touch: None,
            pressed_in: false,
            opening_press: false,
            click_press: None,
            notch_keys: Default::default(),
            key_focus: None,
            editor_focus: None,
            notch_access: crate::window::notch_access::Access::new(hwnd),
            press_lit: None,
            ack_hit: None,
            half_char: None,
            frames: frames::Frames::default(),
            popup_visual_generation: None,
            popups: PopupQueue::default(),
            waiting: Vec::new(),
            audio: None,
            bluetooth: None,
            volume_keys: None,
            held_until: None,
            brightness: None,
            brightness_primed: false,
            caps_registered: false,
            hotkeys: Hotkeys::default(),
            refused: Refused::default(),
            switcher: taskbar::Switcher::default(),
            preview: None,
            picker: None,
            shot_whole: None,
            daily_from: None,
            stood_in: false,
            tray,
            taskbar_created,
            taskbar_released: false,
            restarting: false,
            batch_paint: None,
            event_retry_armed: false,
            deferred_event: None,
            pending_click_open: None,
        })
    }

    pub fn new(holder: ConfigHolder, start_error: Option<config::ReloadError>, tx: EventSender, rx: Receiver<AppEvent>) -> Result<Self> {
        crate::calendar::feeds::set_notes(holder.current.calendar.notes);
        let hwnd = tx.hwnd();
        let mut app = Self::hidden(holder, tx, rx)?;
        config::watch::spawn(config::data_dir(), app.tx.clone());
        app.resize_content()?;
        overlay::set_click_through(hwnd, true);
        taskbar::sync(&app.cfg.current, &app.dev, &app.tx);
        app.sync_theme_surfaces();
        app.update_foreground_watch();
        app.route_to_panels(&AppEvent::ConfigChanged);
        app.presence = app.compute_presence();
        app.place(app.rest_size(), false)?;
        app.redraw();
        // Prepare services as before. The native show waits for overlay::attach.
        app.apply_visibility();
        app.update_sources();
        popup::osd::watch();
        app.tell_tabs();
        crate::shelf::drop::accept(hwnd, app.tx.clone());
        if let Err(e) = crate::clipboard::watch::listen(hwnd) {
            log::debug(&format!("clipboard listener failed: {e}"));
        }
        if let Some(error) = start_error {
            // Defaults let the UI open but must not alter sign-in settings on a failed read.
            app.config_failed(error);
        } else {
            app.apply_autostart();
        }
        app.look_at_wallpaper(false);
        match update::finish() {
            Some(Finished::New) => app.note(GLYPH_UPDATE, tr("Updated"), &trf("This is Deskmate {}", &[&env!("CARGO_PKG_VERSION")])),
            Some(Finished::Not) => app.push_popup(PopupKind::Error(tr("The update couldn't be put in place. Nothing has changed.").into())),
            None => {}
        }
        Ok(app)
    }

    /// The search key: opens the Search tab ready to type, or closes it.
    fn toggle_search(&mut self) {
        let Some(idx) = self.panels.iter().position(|p| p.id() == PanelId::Search) else { return };
        if self.size == SizeClass::Expanded && self.shown_tab() == idx && self.panels[idx].holds_open() {
            self.collapse();
            return;
        }
        // On its way there, it opens ready to type (`open_tab`).
        if self.show_tab(PanelId::Search) && self.switch.is_none() {
            self.panel_action(&Action::Search(SearchAction::Focus));
        }
    }

    /// The screenshot key, or the Tools tab once the island has closed.
    fn take_shot(&mut self, whole: bool) {
        // Pressed again: never mind.
        if self.picker.take().is_some() {
            self.sync_rest_input();
            return;
        }
        let at = if whole { self.monitor.rect } else { capture::whole() };
        let grabbed = capture::grab(at).and_then(|shot| {
            if whole {
                capture::save(shot, self.tx.clone());
            } else {
                self.picker = Some(Picker::open(shot, self.hwnd(), &self.dev, &self.text, self.cfg.current.active_theme())?);
                self.sync_rest_input();
            }
            Ok(())
        });
        if let Err(e) = grabbed {
            log::debug(&format!("screenshot failed: {e}"));
            self.note(tools::panel::GLYPH_TROUBLE, tr("No screenshot"), tr("Windows didn't allow it just now"));
        }
    }

    fn on_picker(&mut self, s: picker::Signal, lparam: LPARAM) {
        let Some(p) = &mut self.picker else { return };
        let Some(end) = p.on_signal(s, lparam, &self.dev, &self.text) else { return };
        self.picker = None;
        self.sync_rest_input();
        if let Picked::Part(shot) = end {
            capture::save(shot, self.tx.clone());
        }
    }

    fn note(&mut self, glyph: char, title: &str, detail: &str) {
        self.push_popup(PopupKind::Note { glyph, title: title.into(), detail: detail.into() });
    }

    /// News for the Tools tab: what the island itself does about it.
    fn on_tool(&mut self, n: &News) {
        match n {
            News::DragIn => {
                self.select_tab(PanelId::Tools);
            }
            News::Files(_) => {
                if self.show_tab(PanelId::Tools) {
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                }
            }
            News::Shot(Ok(s)) => {
                use crate::clipboard::watch::{Payload, write};
                let copied = self.cfg.current.screenshots.copy
                    && write(self.hwnd(), Payload::Image { png: &s.png, dib: &s.dib }).inspect_err(|e| log::debug(&format!("screenshot copy failed: {e}"))).is_ok();
                let detail = if copied { tr("Copied, and kept in the Tools tab") } else { tr("Kept in the Tools tab") };
                self.note(tools::panel::GLYPH_SHOT, tr("Screenshot taken"), detail);
            }
            News::Shot(Err(e)) => {
                log::debug(&format!("screenshot not kept: {e}"));
                self.note(tools::panel::GLYPH_TROUBLE, tr("No screenshot"), tr("It couldn't be saved"));
            }
            News::Shots(_) | News::Inspected { .. } | News::Progress { .. } | News::Converted { .. } => {}
        }
    }

    /// Files dragged over the island: the shelf shows where to drop them.
    fn on_shelf(&mut self, n: &crate::shelf::News) {
        use crate::shelf::News;
        let (News::Over { x, y, .. } | News::Dropped { x, y, .. }) = n else { return };
        if !self.show_tab(PanelId::Shelf) {
            return;
        }
        if matches!(n, News::Dropped { .. }) {
            self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
        }
        let s = self.monitor.scale;
        let (x, y) = ((x - self.target_rect.left) as f32 / s, (y - self.target_rect.top) as f32 / s);
        // The shelf, open or about to be.
        if let Some(p) = self.panels.iter_mut().find(|p| p.id() == PanelId::Shelf) {
            p.on_hover(x, y);
        }
    }

    /// Opens the island on a tab; false when it can't open now.
    fn show_tab(&mut self, id: PanelId) -> bool {
        if (id == PanelId::Notes && self.focus_notes_window()) || (id == PanelId::Todo && self.focus_todo_window()) {
            return false;
        }
        if self.size == SizeClass::Expanded {
            self.select_tab(id);
        } else if can_open_tab(self.paused, self.presence)
            && let Some(idx) = self.panels.iter().position(|p| p.id() == id)
        {
            // Straight onto the tab (expanding opens it).
            self.active = idx;
            self.stood_in = false;
            self.expand();
        }
        self.size == SizeClass::Expanded && self.panels[self.shown_tab()].id() == id
    }

    /// The tab that is open, or about to be.
    fn shown_tab(&self) -> usize {
        self.switch.map_or(self.active, |s| s.to)
    }

    fn now_ms() -> u64 {
        unsafe { GetTickCount64() }
    }

    fn sync_theme_surfaces(&mut self) {
        crate::window::cursor::sync(&self.cfg.current, self.paused);
        taskbar::desktop::sync(&self.cfg.current, self.paused || self.taskbar_released, &self.dev);
        self.switcher.sync(&self.cfg.current, self.paused, self.hwnd(), TIMER_ALT_TAB, &self.dev);
    }

    fn hwnd(&self) -> HWND {
        self.tx.hwnd()
    }

    /// Redraws the content surface for the current state.
    fn redraw(&mut self) {
        let size = self.size;
        if size != SizeClass::Expanded || self.switch.is_some() { crate::window::cursor::working(self.hwnd(), false); }
        // Below the open island's tab row, what a tab draws can switch on its own.
        let split = if size == SizeClass::Expanded { tab_split(self.monitor.scale) } else { 0.0 };
        if let Err(e) = self.visual.set_split(split) {
            log::debug(&format!("split failed: {e}"));
        }
        if size == SizeClass::Expanded
            && let Some(s) = self.switch
        {
            return self.redraw_tabs(s.to);
        }
        let theme = self.cfg.current.notch_content_theme();
        let arcade = self.cfg.current.notch_arcade_ace();
        let (time, turning) = if size == SizeClass::Idle { self.idle_clock() } else { (String::new(), None) };
        let rolling = if size == SizeClass::Level { self.level_roll(self.popups.peek().cloned().as_ref()) } else { None };
        let full = self.body_rect();
        let active = self.active;
        let order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        let popup_kind = self.popups.peek().cloned();
        let popup_icon = popup_kind.as_ref().and_then(|kind| self.panels.iter().find_map(|panel| panel.popup_icon(kind))).cloned();
        let live = self.panels.iter().find_map(|p| p.live());
        let cover_turn = if size == SizeClass::Collapsed { live.as_ref().and_then(|l| self.cover_turn(l.art.as_ref())) } else { None };
        // Without a picture there is no colour of its own to take.
        self.follow_music_colour(live.as_ref().filter(|l| l.art.is_some()).map(|l| l.color));
        let key_focus = self.key_focus.as_ref().filter(|_| self.notch_keys.has_keyboard());
        let panels = &mut self.panels;
        let mut hits = Vec::new();
        let res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &theme, self.monitor.scale, |p| {
            p.set_notch_arcade(arcade);
            match size {
                SizeClass::Expanded => {
                    let area = draw_tab_row(p, full, &order, active, &mut hits);
                    panels[active].draw(p, area, &mut hits);
                    if let Some(hit) = key_focus.and_then(|a| hits.iter().find(|h| &h.action == a)) {
                        p.round_rect_stroke(messages::notch_focus_face(&hits, hit), 6.0, 2.0, p.theme.text);
                    }
                    draw_notch_keyboard_title(p, full, area, order[active], &hits, key_focus);
                }
                SizeClass::Slim => {
                    // No room for art here: the line glows in the music's colour.
                    if let Some(l) = &live {
                        let c = l.color;
                        p.round_rect(full, full.h / 2.0, crate::config::Rgba(c.0, c.1, c.2, 0xCC));
                    }
                }
                SizeClass::Idle => {
                    let dot = panels.iter().find_map(|p| p.strip_indicator());
                    let turning = turning.as_ref().map(|(old, t)| (old.as_str(), *t));
                    draw_idle(p, full, &theme, dot, panels.iter().find_map(|p| p.countdown()), &time, turning);
                }
                SizeClass::Level | SizeClass::Popup if popup_kind.is_some() => {
                    if let Some(k) = &popup_kind {
                        popup::draw(p, full, k, popup_icon.as_ref(), rolling.as_ref());
                        if let Some(item) = k.notification_item() {
                            hits.push(HitRegion { rect: full, action: Action::Notif(crate::notifications::panel::NotifAction::Open(item.key())), drag: false });
                        }
                    }
                }
                SizeClass::Collapsed if live.is_some() => {
                    if let Some(l) = &live {
                        let art = live_sizes(full.h).0;
                        let r = RectF { x: full.x + LIVE_PAD, y: (full.h - art) / 2.0, w: art, h: art };
                        frames::draw_cover(p, r, l.art.as_ref(), l.color, cover_turn.as_ref());
                    }
                }
                // A popup on its way out has nothing left to show.
                SizeClass::Level | SizeClass::Popup => {}
                SizeClass::Collapsed => {
                    let indicators: Vec<_> = panels.iter().filter_map(|p| p.strip_indicator()).collect();
                    let mut x = full.x + full.w - 14.0 - 16.0 * indicators.len() as f32;
                    for ind in indicators {
                        p.icon(ind.glyph, RectF { x, y: 0.0, w: 16.0, h: full.h }, 11.0, ind.color);
                        x += 16.0;
                    }
                }
            }
        });
        if let Err(e) = res {
            log::debug(&format!("redraw failed: {e}"));
        }
        if size == SizeClass::Expanded { crate::window::cursor::working(self.hwnd(), self.panels[active].working()); }
        self.replace_notch_hits(hits);
        self.sync_notch_access();
        self.keep_frames(size);
        self.update_tick();
    }

    /// Runs the redraw timer only while the open panel needs it, at its rate.
    fn update_tick(&self) {
        let want = if self.size == SizeClass::Expanded { self.panels[self.active].tick_ms() } else { None };
        unsafe {
            if let Some(ms) = want {
                SetTimer(Some(self.hwnd()), TIMER_TICK, ms, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
            }
            if self.size == SizeClass::Idle {
                let counting = self.panels.iter().any(|p| p.countdown().is_some());
                SetTimer(Some(self.hwnd()), TIMER_IDLE, if counting { COUNTDOWN_MS } else { clock::delay_now() }, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_IDLE);
            }
        }
    }

    /// Equaliser bars on the closed pill while something plays.
    fn update_bars(&mut self) {
        let live = self.panels.iter().find_map(|p| p.live());
        let show = self.size == SizeClass::Collapsed && !self.paused && self.presence != Presence::Hidden;
        let place = match (show, live) {
            (true, Some(l)) => {
                let (w, h) = island_size_dip(&self.cfg.current.island, SizeClass::Collapsed);
                let s = self.monitor.scale;
                let sh = crate::layout::shoulder_snapped_dip(&self.cfg.current.island, SizeClass::Collapsed, s);
                let bars = live_sizes(h).1;
                Some(((w - sh - LIVE_PAD - 4.0 - LIVE_BARS_W) * s, (h - bars) / 2.0 * s, bars * s, s, l.color))
            }
            _ => None,
        };
        if let Err(e) = self.visual.set_bars(place) {
            log::debug(&format!("bars failed: {e}"));
        }
    }

    /// Gives an event to every panel; redraws if any of them changed.
    fn route_to_panels(&mut self, e: &AppEvent) {
        let hwnd = self.tx.hwnd();
        let before = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        let mut changed = false;
        let mut notes_changed = false;
        let detached = self.notes_window.as_ref().filter(|w| w.is_open()).map(|w| w.hwnd);
        for (i, p) in self.panels.iter_mut().enumerate() {
            let notes_hwnd = detached.filter(|_| p.id() == PanelId::Notes);
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd: notes_hwnd.unwrap_or(hwnd), dev: &self.dev };
            let panel_changed = p.on_event(e, &mut ctx);
            // A cancelled request can finish without changing any pixels.
            if let Some(window) = notes_hwnd {
                crate::window::cursor::working(window, p.working());
            } else if self.size == SizeClass::Expanded && i == self.active && self.switch.is_none() {
                crate::window::cursor::working(hwnd, p.working());
            }
            if notes_hwnd.is_some() {
                notes_changed |= panel_changed;
            } else {
                changed |= panel_changed && (self.size != SizeClass::Expanded || i == self.active);
            }
        }
        if notes_changed {
            self.redraw_notes_window(true);
        }
        let after = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        if changed && matches!((e, self.panels[self.active].id()), (AppEvent::NotesReady, PanelId::Notes) | (AppEvent::Search(_), PanelId::Search)) {
            // These updates can replace index-based hits under a cached provider.
            self.notch_access.invalidate();
        }
        let rest_changed = self.rest_changed();
        // About to change size or mid-closing fade: drawn once settled.
        if should_redraw_panel_update(self.content_shown, rest_changed, self.size, changed, before, after) {
            if let Some(needed) = &mut self.batch_paint {
                *needed = true;
            } else {
                self.redraw();
            }
        }
        if self.content_shown && !rest_changed {
            self.update_bars();
        }
        self.refresh_rest();
        let popups: Vec<PopupKind> = self.panels.iter_mut().flat_map(|p| p.take_popups()).collect();
        for k in popups {
            self.push_popup(k);
        }
    }

    fn expand(&mut self) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            return;
        }
        if self.is_detached(self.panels[self.active].id()) {
            let Some(other) = self.panels.iter().position(|p| !self.is_detached(p.id())) else { return };
            self.active = other;
        }
        if !self.preflight_shape_change() { return; }
        // Reminders behind the one showing come once it is closed again.
        self.waiting.extend(self.popups.clear());
        self.kill_content_swap();
        self.content_shown = true;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
        }
        self.arm_dwell(None);
        self.collapse_pending = false;
        unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE); }
        overlay::set_click_through(self.hwnd(), false);
        self.clear_hover_highlight();
        let _ = self.visual.set_content_opacity(0.0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(SizeClass::Expanded, true) {
            log::debug(&format!("expand failed: {e}"));
            self.restore_failed_placement();
            return;
        }
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
        self.look_at_wallpaper(false);
        if windows_animates() {
            let (ms, delay) = if self.cfg.current.island.open_on == OpenOn::Click { (90, 0) } else { (FADE_IN_MS, FADE_IN_DELAY_MS) };
            let _ = self.visual.fade_content(1.0, ms, delay);
        } else {
            let _ = self.visual.set_content_opacity(1.0);
        }
    }

    fn cancel_pointer_interaction(&mut self) {
        let had_touch = self.touch.take().is_some();
        let had_capture = self.dragging.is_some() || self.pressed_in || had_touch;
        self.dragging = None;
        self.press = None;
        self.click_press = None;
        self.pressed_in = false;
        self.release_part();
        if had_capture {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    fn collapse(&mut self) {
        self.collapse_with_notes_handoff(false);
    }

    fn collapse_with_notes_handoff(&mut self, handoff: bool) {
        self.cancel_click_open();
        self.collapse_pending = false;
        self.held_until = None;
        if self.size != SizeClass::Expanded {
            return;
        }
        overlay::set_click_through(self.hwnd(), true);
        self.key_focus = None;
        self.editor_focus = None;
        self.notch_keys.release();
        self.clear_hover_highlight();
        // An automatic close already saw a leave. Do not demand a second leave
        // if the pointer returns between the close and the next 50ms sample.
        let mut cursor = POINT::default();
        let rest = island_rect(self.monitor.rect, self.monitor.scale, &self.cfg.current.island, self.rest_size());
        let still_inside = unsafe { GetCursorPos(&mut cursor) }.is_ok() && rest.contains(cursor.x, cursor.y);
        self.dwell.closed_at(still_inside);
        self.cancel_pointer_interaction();
        self.half_char = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
        }
        self.drop_switch();
        self.with_active(|p, ctx| {
            if handoff && p.id() == PanelId::Notes {
                p.notes_handoff();
            } else {
                p.on_close(ctx);
            }
        });
        self.begin_closed_transition(self.rest_size());
    }

    /// Runs `f` on the active panel with a context.
    fn with_active<R>(&mut self, f: impl FnOnce(&mut dyn Panel, &mut Ctx) -> R) -> R {
        let hwnd = self.tx.hwnd();
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
        let result = f(self.panels[self.active].as_mut(), &mut ctx);
        if self.size == SizeClass::Expanded && self.switch.is_none() {
            crate::window::cursor::working(hwnd, self.panels[self.active].working());
        }
        result
    }

    /// The dock's battery was clicked: the notch's Quick Controls, or
    /// Windows' own quick settings when the notch can't show them.
    fn open_controls(&mut self) {
        let tab = self.panels.iter().position(|p| p.id() == PanelId::Controls);
        let can = tab.is_some() && can_open_tab(self.paused, self.presence);
        let open = self.size == SizeClass::Expanded;
        match (controls_action(can), tab) {
            // A second click closes it, like Windows' own quick settings.
            (ControlsAction::Notch, Some(idx)) if open && self.shown_tab() == idx => self.collapse(),
            (ControlsAction::Notch, Some(_)) if open => self.select_tab(PanelId::Controls),
            (ControlsAction::Notch, Some(idx)) => {
                // Collapsed: open straight onto the tab (expand opens it).
                self.stood_in = false;
                self.active = idx;
                self.expand();
                if self.size == SizeClass::Expanded {
                    self.held_until = Some(unsafe { GetTickCount64() } + DOCK_HOLD_MS);
                }
            }
            _ => crate::controls::system::send_keys(&[VK_LWIN.0, u16::from(b'A')]),
        }
    }

    /// A mouse message's point, from the island's top-left (pixels).
    fn island_px(&self, lparam: LPARAM) -> (i32, i32) {
        let (ox, oy) = self.island_origin();
        ((lparam.0 & 0xFFFF) as i16 as i32 - ox, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - oy)
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let (x, y) = self.island_px(lparam);
        (x as f32 / self.monitor.scale, y as f32 / self.monitor.scale)
    }

    fn drag_to(&mut self, x: f32, done: bool) {
        let Some((r, base)) = &self.dragging else { return };
        let f = ((x - r.x) / r.w).clamp(0.0, 1.0);
        let a = drag_action(base, f, done);
        self.panel_action(&a);
    }

    fn panel_action(&mut self, a: &Action) {
        if !can_interact_with_panel(self.size, self.content_shown) {
            return;
        }
        if matches!(a, Action::Todo(crate::todo::panel::TodoAction::OpenFull)) { self.open_todo_window(None); return; }
        if is_open_full_note(a) {
            self.open_notes_window(None);
            return;
        }
        if self.with_active(|p, ctx| p.on_action(a, ctx)) && should_redraw_surface(self.content_shown, self.rest_changed()) {
            self.redraw();
        }
    }

    fn on_click(&mut self, x_px: i32, y_px: i32) {
        let s = self.monitor.scale;
        let (x,y)=(x_px as f32/s,y_px as f32/s);
        let Some(i)=self.hits.iter().rposition(|h| h.rect.contains(x,y)) else {return};
        let action=self.hits[i].action.clone();
        self.activate_notch_action_at(&action,Some(i));
    }

    fn activate_notch_action(&mut self, action: &Action) {
        self.activate_notch_action_at(action,None);
    }

    fn activate_notch_action_at(&mut self, action: &Action, hit: Option<usize>) {
        match classify_click(self.size, self.content_shown, action) {
            ClickTarget::Ignore => return,
            ClickTarget::PopupNotif(key) => {
                let Some(item) = self.popups.peek().and_then(PopupKind::notification_item).filter(|i| i.key() == key) else { return; };
                self.waiting.extend(self.popups.clear());
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
                }
                self.dwell.block_until_leave();
                self.begin_closed_transition(self.rest_size());
                crate::notifications::activate::open(item, self.tx.clone());
                return;
            }
            ClickTarget::Panel => {}
        }
        // Identical feedback for an accepted pointer, keyboard or accessibility
        // invocation. It acknowledges input; it never claims an OS job succeeded.
        self.acknowledge_notch_action(action,hit);
        if matches!(action, Action::Todo(crate::todo::panel::TodoAction::OpenFull)) { self.open_todo_window(None); return; }
        if is_open_full_note(action) {
            self.open_notes_window(None);
            return;
        }
        self.notch_access.invalidate();
        self.editor_focus = self.is_notch_field(action).then(|| action.clone());
        let redraw = match action {
            Action::SelectTab(id) => {
                self.select_tab(*id);
                // Clicked to search: type at once (on the way there, `open_tab` does).
                *id == PanelId::Search
                    && self.switch.is_none()
                    && self.panels[self.active].id() == PanelId::Search
                    && self.with_active(|p, ctx| p.on_action(&Action::Search(SearchAction::Focus), ctx))
            }
            Action::Update => {
                self.install_update();
                false
            }
            a => self.with_active(|p, ctx| p.on_action(a, ctx)),
        };
        if redraw && self.notch_keys.has_keyboard() {
            use crate::controls::tiles::CtlAction;
            let next = match action {
                Action::Ctl(CtlAction::OpenMixer) => Some(CtlAction::CloseMixer),
                Action::Ctl(CtlAction::CloseMixer) => Some(CtlAction::OpenMixer),
                _ => None,
            };
            if let Some(next) = next {
                self.key_focus = Some(Action::Ctl(next));
            }
        }
        if redraw && should_redraw_surface(self.content_shown, self.rest_changed()) {
            self.redraw();
        } else {
            self.sync_notch_access();
        }
    }

    pub fn on_event(&mut self, e: AppEvent) {
        // Only the dock's Start menu wants these.
        let e = match e {
            AppEvent::Start(news) => return taskbar::on_start(news),
            e => e,
        };
        let cal_waiting_open = matches!(e, AppEvent::NotificationOpenUnavailable) && taskbar::calendar_waiting_notification_open();
        taskbar::on_event(&e);
        // The Quick Controls tab shows these too.
        if matches!(e, AppEvent::Volume { .. } | AppEvent::MicMuted(_) | AppEvent::Brightness(_)) {
            self.route_to_panels(&e);
        }
        match e {
            AppEvent::ConfigChanged => self.reload_config(),
            AppEvent::DockMetricPreview => {
                use crate::settings::dock_preview::Request;
                let request=crate::settings::dock_preview::take_for_theme(self.cfg.current.theme_profile_id());
                match request {
                    Some(Request::Preview(sample)) => {
                        if !self.taskbar_released { taskbar::preview_metric(Request::Preview(sample)); }
                    }
                    Some(Request::End { reload,theme }) => {
                        // The final saved value goes straight to normal config sync.
                        // Reload itself may select a different theme. The old
                        // gesture then has no authority to clear the new preview.
                        if reload { self.reload_config(); }
                        if self.cfg.current.theme_profile_id()==theme.as_str() && !self.taskbar_released {
                            taskbar::preview_metric(Request::End{reload,theme});
                        }
                    }
                    None => {}
                }
            }
            AppEvent::Run(cmd) => self.run_tray(cmd),
            AppEvent::OpenControls => self.open_controls(),
            AppEvent::ActivateDockNotes { ref display, source } => self.activate_dock_notes(display, source),
            AppEvent::NotesWindow(event) => self.on_notes_window(event),
            AppEvent::ActivateDockTodo { ref display, source } => self.activate_dock_todo(display, source),
            AppEvent::TodoWindow(event) => self.on_todo_window(event),
            AppEvent::OpenTab(id) => {
                if self.show_tab(id) {
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                }
            }
            AppEvent::CloseIsland => self.collapse(),
            AppEvent::NotificationOpened(key) => {
                self.route_to_panels(&AppEvent::NotificationOpened(key));
                if self.size == SizeClass::Expanded && self.panels[self.active].id() == PanelId::Notifications {
                    self.collapse();
                }
            }
            AppEvent::NotificationOpenUnavailable => {
                let panel_showing = self.size == SizeClass::Expanded && self.panels[self.active].id() == PanelId::Notifications;
                self.route_to_panels(&AppEvent::NotificationOpenUnavailable);
                if !panel_showing && !cal_waiting_open {
                    self.show_action_error(tr("This notification has no direct target.").into());
                }
            }
            AppEvent::Tool(n) => {
                self.on_tool(&n);
                self.route_to_panels(&AppEvent::Tool(n));
            }
            AppEvent::Shelf(n) => {
                self.on_shelf(&n);
                self.route_to_panels(&AppEvent::Shelf(n));
            }
            AppEvent::Screenshot { whole } => {
                self.collapse();
                self.shot_whole = (unsafe { SetTimer(Some(self.hwnd()), TIMER_SHOT, SHOT_WAIT_MS, None) } != 0).then_some(whole);
            }
            AppEvent::Preview(n) => {
                if let Some(p) = &mut self.preview {
                    p.on_news(n, &self.dev, self.cfg.current.active_theme());
                }
            }
            AppEvent::WallpaperColours => self.on_wallpaper_colours(),
            AppEvent::Update(s) => self.on_update(s),
            AppEvent::Identity(ref how) => {
                self.on_identity(how);
                self.route_to_panels(&e);
            }
            AppEvent::ConfigError(e) => {
                log::debug(&e.to_string());
                self.show_action_error(e.to_string());
            }
            AppEvent::AudioDeviceChanged => {
                if let Some(a) = &mut self.audio {
                    a.rebind();
                }
            }
            AppEvent::Volume { level, muted } if self.cfg.current.popups.volume => {
                self.push_popup(PopupKind::Volume { level, muted });
            }
            AppEvent::MicMuted(m) if self.cfg.current.popups.mic => self.push_popup(PopupKind::Mic(m)),
            AppEvent::CapsLock(on) if self.cfg.current.popups.caps_lock => self.push_popup(PopupKind::Caps(on)),
            AppEvent::Brightness(b) if self.cfg.current.popups.brightness => {
                self.push_popup(PopupKind::Brightness(b));
            }
            AppEvent::BluetoothConnected { name, battery } if self.cfg.current.popups.bluetooth => {
                self.push_popup(PopupKind::Bluetooth { name, battery });
            }
            AppEvent::Media { .. }
            | AppEvent::Lyrics { .. }
            | AppEvent::WidgetDrives { .. }
            | AppEvent::Weather { .. }
            | AppEvent::Places { .. }
            | AppEvent::TimerEnded(_)
            | AppEvent::ReminderDue
            | AppEvent::CalendarsChanged
            | AppEvent::EventSoon { .. }
            | AppEvent::Wallpaper(_)
            | AppEvent::DailyWallpaper
            | AppEvent::Search(_)
            | AppEvent::TaskSample { .. }
            | AppEvent::TaskIcon(_)
            | AppEvent::ClipboardChanged
            | AppEvent::ClipboardReady
            | AppEvent::NotesReady
            | AppEvent::Notifications(_)
            | AppEvent::RefreshNotifications
            | AppEvent::NotificationAccess(_)
            | AppEvent::NotificationIcon(_)
            | AppEvent::NotificationDismissed { .. }
            | AppEvent::DismissNotif(_)
            | AppEvent::Controls(_) => self.route_to_panels(&e),
            AppEvent::Volume { .. }
            | AppEvent::MicMuted(_)
            | AppEvent::CapsLock(_)
            | AppEvent::Brightness(_)
            | AppEvent::BluetoothConnected { .. }
            | AppEvent::DockArtReady
            | AppEvent::TrayChanged
            | AppEvent::NetStatus(_)
            | AppEvent::AudioOutputName(_)
            | AppEvent::Start(_) => {}
        }
    }

    fn open_settings(&self) {
        crate::settings::window::open(&self.dev);
        // For the card of the theme made from it.
        crate::wallpaper::colours::look(false, self.tx.clone());
    }

    /// Sent setup messages can overtake posted detached editor input. Never
    /// consume it out of order or destroy its editor before normal processing.
    pub(crate) fn setup_idle(&mut self) -> bool {
        if self.restarting || self.picker.is_some() || self.shot_whole.is_some()
            || self.dragging.is_some() || self.press.is_some() || self.touch.is_some()
            || self.pressed_in || self.opening_press || self.click_press.is_some()
            || capture::setup_busy() || tools::convert::setup_busy() || self.half_char.is_some()
            || self.notes_window.iter().chain(self.todo_window.iter()).any(|w| w.setup_input_pending())
            || unsafe { windows::Win32::UI::WindowsAndMessaging::GetQueueStatus(windows::Win32::UI::WindowsAndMessaging::QS_KEY | windows::Win32::UI::WindowsAndMessaging::QS_MOUSEBUTTON) } >> 16 != 0 {
            return false;
        }
        if self.deferred_event.is_none() {
            self.deferred_event = self.rx.try_recv().ok();
        }
        if self.deferred_event.is_some() {
            self.tx.wake_ui();
            return false;
        }
        true
    }

    /// Noninteractive: perform both durability checks, no discard path.
    pub(crate) fn prepare_setup_close(&mut self) -> bool {
        let mut safe = true;
        for panel in &mut self.panels {
            if matches!(panel.id(), PanelId::Notes | PanelId::Todo) {
                // Do not run the saver through an unfinished composition or
                // pending pasted image: its ACK can observe a change of focus.
                if panel.setup_blocks_close() { safe = false; continue; }
                safe &= panel.prepare_remove() && !panel.setup_blocks_close();
            }
        }
        safe
    }

    /// A03: explicit app operations must never discard a live, unprotected draft.
    /// OS-forced logout remains on the separate window shutdown path.
    fn notes_can_leave(&mut self) -> bool {
        if self.panels.iter_mut().find(|p| p.id() == PanelId::Notes).is_none_or(|p| p.prepare_remove()) {
            return true;
        }
        let message = HSTRING::from(tr("Notes could not be saved. Retry, or copy edits before closing Deskmate."));
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};
            MessageBoxW(Some(self.hwnd()), &message, &HSTRING::from(tr("Notes")), MB_OK | MB_ICONWARNING);
        }
        false
    }

    fn todo_can_leave(&mut self) -> bool {
        if self.panels.iter_mut().find(|p| p.id() == PanelId::Todo).is_none_or(|p| p.prepare_remove()) { return true; }
        let message = HSTRING::from(tr("Discard the unsaved Todo draft and continue?"));
        // The default is No: an explicit Yes permits discarding only this
        // in-memory draft at exit, never overwriting a rejected task file.
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW};
            MessageBoxW(Some(self.hwnd()), &message, &HSTRING::from(tr("Todo")), MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) == IDYES
        }
    }

    fn run_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::OpenSettings => self.open_settings(),
            TrayCommand::TogglePause => self.set_paused(!self.paused),
            TrayCommand::Restart => {
                if self.restarting || !self.notes_can_leave() || !self.todo_can_leave() {
                    return;
                }
                match crate::restart_process(|| unsafe { PostMessageW(Some(self.hwnd()), WM_APP_QUIT, WPARAM(0), LPARAM(0)) }) {
                    Ok(()) => self.restarting = true,
                    Err(e) => {
                        log::debug(&format!("restart failed: {e}"));
                        self.show_action_error(tr("Couldn't restart Deskmate. It is still running.").into());
                    }
                }
            }
            TrayCommand::Quit => {
                if self.notes_can_leave() && self.todo_can_leave() {
                    self.quit();
                }
            }
            TrayCommand::Update => self.install_update(),
            TrayCommand::ShowWindowsTaskbar => {
                self.taskbar_released = true;
                taskbar::desktop::stop();
                taskbar::shutdown();
                match crate::settings::edit::save_key("taskbar", "enabled", "false") {
                    Ok(_) => self.reload_config(),
                    Err(e) => {
                        log::debug(&format!("taskbar off setting couldn't be saved: {e}"));
                        self.show_action_error(tr("Deskmate stopped replacing the taskbar, but couldn't save the setting.").into());
                    }
                }
            }
        }
    }

    /// The setup takes over, and starts the new version.
    fn install_update(&mut self) {
        if !self.notes_can_leave() || !self.todo_can_leave() {
            return;
        }
        match update::install() {
            Ok(()) => self.quit(),
            Err(e) => self.push_popup(PopupKind::Error(e)),
        }
    }

    fn on_update(&mut self, s: Status) {
        let version = match &s {
            Status::Ready(o) => o.version.clone(),
            _ => String::new(),
        };
        if update::note(s) {
            self.note(GLYPH_UPDATE, tr("Update ready"), &trf("{}: open the island and click Update", &[&version]));
        }
        crate::settings::window::refresh();
        if should_redraw_surface(self.content_shown, self.rest_changed()) {
            self.redraw();
        }
    }

    /// Notifications were set up, or not.
    fn on_identity(&mut self, how: &Outcome) {
        match how {
            // It counts from the next start on.
            Outcome::Done => self.run_tray(TrayCommand::Restart),
            Outcome::Declined => self.note(GLYPH_BELL_OFF, tr("Not set up"), tr("Permission wasn't given")),
            Outcome::Failed(e) => self.push_popup(PopupKind::Error(trf("Notifications couldn't be set up: {}", &[e]))),
        }
    }

    /// Not at once: destroying the window frees what is running here.
    fn quit(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_APP_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    /// The tray icon's menu, at the cursor.
    fn show_app_menu(&mut self) {
        if let Some(cmd) = self.tray.show_menu(self.paused, taskbar::enabled(), matches!(update::status(), Status::Ready(_))) {
            self.run_tray(cmd);
        }
    }

    fn clear_hover_highlight(&mut self) {
        self.clear_notch_ack();
        let _ = self.visual.set_notch_highlight(None, 0.0, Rgba(0, 0, 0, 0), windows_animates());
    }
}

impl Drop for App {
    fn drop(&mut self) {
        crate::window::cursor::sync(&self.cfg.current, true);
        taskbar::desktop::stop();
        self.switcher.stop();
        taskbar::shutdown();
        tools::convert::end();
        foreground::stop();
        popup::osd::stop();
        if self.caps_registered {
            sources::unregister_caps_lock();
            self.caps_registered = false;
        }
        if let Some(h) = self.brightness.take() {
            sources::unregister_brightness(h);
        }
    }
}

/// The character a `WM_CHAR` completes: some (emoji) come as two.
fn joined(half: &mut Option<u16>, unit: u16) -> Option<char> {
    let first = half.take();
    if (0xD800..0xDC00).contains(&unit) {
        *half = Some(unit);
        return None;
    }
    char::decode_utf16(first.into_iter().chain([unit])).last()?.ok()
}

fn choose_monitor(cfg: &Config) -> Option<MonitorInfo> {
    let list = monitors::enumerate();
    let cursor = monitors::cursor_monitor().map(|m| m.id);
    monitors::pick_monitor(cfg.general.follow, cfg.general.fixed_monitor.as_deref(), cursor.as_deref(), &list).cloned()
}

/// How long the notch, opened from the dock, waits for the pointer.
const DOCK_HOLD_MS: u64 = 5_000;

/// Whether an island opened from the dock is still waiting for the pointer.
fn held_open(until: Option<u64>, now: u64) -> bool {
    until.is_some_and(|t| now < t)
}

/// The tab to open with `active` last used, and whether the calendar stands
/// in for Music: it does while nothing plays, until music is back.
fn first_tab(active: usize, music: Option<usize>, calendar: Option<usize>, playing: bool, stood_in: bool) -> (usize, bool) {
    match (music, calendar) {
        (Some(m), Some(c)) if active == m && !playing => (c, true),
        (Some(m), Some(c)) if active == c && playing && stood_in => (m, false),
        _ => (active, stood_in),
    }
}

/// What a click on the dock's battery opens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ControlsAction {
    /// The notch, on its Quick Controls tab.
    Notch,
    /// Windows' quick settings (Win+A).
    WindowsQuickSettings,
}

/// `notch_can`: the notch has its Quick Controls tab and can open now.
fn controls_action(notch_can: bool) -> ControlsAction {
    if notch_can { ControlsAction::Notch } else { ControlsAction::WindowsQuickSettings }
}

/// The music's colour the island takes (`[music] tint`): closed only, so
/// the open island's text stays easy to read whatever the colour.
/// Whether the island is solid: asked for, and closed (open, it stays glass).
fn solid_closed(on: bool, size: SizeClass) -> bool {
    on && size != SizeClass::Expanded
}

/// `theme` with its tint as one solid colour.
fn solid_of(theme: crate::config::Theme) -> crate::config::Theme {
    let crate::config::Rgba(r, g, b, _) = theme.tint;
    crate::config::Theme { backdrop: crate::config::Backdrop::Solid, tint: crate::config::Rgba(r, g, b, 0xFF), ..theme }
}

fn music_colour(live: Option<crate::config::Rgba>, on: bool, size: SizeClass) -> Option<crate::config::Rgba> {
    live.filter(|_| on && size != SizeClass::Expanded)
}

#[cfg(test)]
mod tests {
    use super::notices::app_of_popup;
    use super::*;
    use crate::config::Rgba;

    fn notice(aumid: &str) -> PopupKind {
        PopupKind::Notification { id: 1, at_ms: 0, app: "App".into(), title: "Hi".into(), body: String::new(), aumid: aumid.into() }
    }

    #[test]
    fn a_notification_showing_opens_the_island_on_its_tab() {
        let ids = [PanelId::Music, PanelId::Notifications];
        assert_eq!(tab_on_open(Some(&notice("a.b")), &ids, 0), 1);
        assert_eq!(tab_on_open(Some(&PopupKind::Error("x".into())), &ids, 0), 0, "other popups keep the tab");
        assert_eq!(tab_on_open(None, &ids, 0), 0);
        assert_eq!(tab_on_open(Some(&notice("a.b")), &[PanelId::Music], 0), 0, "no tab to show it in");
    }

    #[test]
    fn a_click_on_a_notification_opens_the_app_it_came_from() {
        assert_eq!(app_of_popup(Some(&notice("com.squirrel.Discord.Discord"))), Some("com.squirrel.Discord.Discord"));
        assert_eq!(app_of_popup(Some(&notice(""))), None, "nothing known to open");
        assert_eq!(app_of_popup(Some(&PopupKind::Error("x".into()))), None);
        assert_eq!(app_of_popup(None), None);
    }

    #[test]
    fn controls_hover_only_highlights_like_other_tabs() {
        let cfg = Config::default();
        let order = panel_ids(&cfg);
        for (w, h) in [(520, 200), (560, 260)] {
            let shoulder = crate::layout::shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, 1.0);
            let full = RectF { x: shoulder, y: 0.0, w: w as f32 - 2.0 * shoulder, h: h as f32 };
            for (slug, hovered, focus) in
                [("controls", PanelId::Controls, None), ("sibling", PanelId::Calendar, None), ("keyboard-reference", PanelId::Controls, Some(Action::SelectTab(PanelId::Controls)))]
            {
                crate::ui::painter::shot::themed(&format!("notch-hover-title-{slug}-{w}"), w, h, &cfg.themes["glass"], |p| {
                    let mut hits = Vec::new();
                    let area = draw_tabs(p, full, &order, PanelId::Notes, &mut hits);
                    p.text("Sample note", RectF { h: 28.0, ..area }, &TextStyle { color: p.theme.text, ..TextStyle::default() });
                    let tab = hits.iter().find(|hit| hit.action == Action::SelectTab(hovered)).unwrap();
                    let mark = messages::notch_hover_mark(&hits, tab.rect.x + tab.rect.w / 2.0, tab.rect.y + tab.rect.h / 2.0).unwrap();
                    assert_eq!(mark.rect, tab.rect);
                    assert_eq!(mark.radius, TAB_HOVER_RADIUS);
                    p.round_rect(mark.rect, mark.radius, mark.ink(p.theme));
                    assert_eq!(draw_notch_keyboard_title(p, full, area, PanelId::Notes, &hits, focus.as_ref()), focus.is_some());
                    assert!(messages::notch_hover_mark(&hits, full.x + 20.0, full.y + 16.0).is_none(), "the header's text is not itself a hover target");
                });
            }
        }
    }

    #[test]
    #[ignore = "synthetic Direct2D capture of the actual Notch target and painter paths"]
    fn quick_controls_feedback_stays_on_its_tile_face() {
        use crate::controls::{
            panel::ControlsPanel,
            tiles::{CtlAction, TileId},
        };
        use crate::ui::painter::shot;
        let cfg = Config::default();
        let order = panel_ids(&cfg);
        let center = |r: RectF| (r.x + r.w * 0.5, r.y + r.h * 0.5);
        let inside = |a: RectF, b: RectF| a.x >= b.x && a.y >= b.y && a.x + a.w <= b.x + b.w + 0.01 && a.y + a.h <= b.y + b.h + 0.01;
        let steps = [
            ("wifi-details", CtlAction::More(TileId::Wifi)),
            ("wifi-toggle", CtlAction::Toggle(TileId::Wifi)),
            ("bluetooth-details", CtlAction::More(TileId::Bluetooth)),
            ("bluetooth-toggle", CtlAction::Toggle(TileId::Bluetooth)),
            ("neighbor-airplane", CtlAction::Toggle(TileId::Airplane)),
        ];
        for (w, h) in [(520, 200), (560, 260)] {
            let shoulder = crate::layout::shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, 1.0);
            let full = RectF { x: shoulder, y: 0.0, w: w as f32 - shoulder * 2.0, h: h as f32 };
            for theme_name in ["glass", "light"] {
                let theme = &cfg.themes[theme_name];
                let mut panel = ControlsPanel::for_tile_feedback_picture();
                let mut hits = Vec::new();
                let label = |tag: &str| format!("controls-feedback-{theme_name}-{w}-{tag}");
                let paint_panel = |p: &mut Painter, panel: &mut ControlsPanel, hits: &mut Vec<HitRegion>| {
                    let body = draw_tabs(p, full, &order, PanelId::Controls, hits);
                    panel.draw(p, body, hits);
                };
                shot::themed(&label("idle"), w, h, theme, |p| paint_panel(p, &mut panel, &mut hits));
                let target = |action: CtlAction| hits.iter().find(|hit| hit.action == Action::Ctl(action.clone())).unwrap();
                let mut previous = None::<RectF>;
                for (slug, action) in &steps {
                    let hit = target(action.clone());
                    let (x, y) = center(hit.rect);
                    let mark = messages::notch_hover_mark(&hits, x, y).unwrap();
                    assert!(inside(mark.rect, hit.rect));
                    assert!(mark.rect.h == 2.0 && mark.rect.w <= 18.0);
                    assert!(hit.rect.w >= 36.0 && hit.rect.h >= 45.0);
                    assert_eq!(messages::notch_pressed_mark(&hits, hit).rect, mark.rect);
                    assert_eq!(messages::notch_hover_mark(&hits, x, hit.rect.y + hit.rect.h - 1.0).unwrap().rect, mark.rect);
                    assert!(previous.is_none_or(|r| r != mark.rect), "moving to a different action moves its own mark");
                    previous = Some(mark.rect);
                    shot::themed(&label(slug), w, h, theme, |p| {
                        // The live compositor places the mark below the D2D content, too.
                        p.round_rect(mark.rect, mark.radius, mark.ink(p.theme));
                        paint_panel(p, &mut panel, &mut Vec::new());
                    });
                }
                for id in [TileId::Wifi, TileId::Bluetooth] {
                    let toggle = target(CtlAction::Toggle(id));
                    let detail = target(CtlAction::More(id));
                    assert!(toggle.rect.x + toggle.rect.w <= detail.rect.x + 0.01);
                    for (tag, hit) in [("toggle", toggle), ("details", detail)] {
                        let face = messages::notch_focus_face(&hits, hit);
                        assert!(inside(face, hit.rect));
                        shot::themed(&label(&format!("key-{id:?}-{tag}")), w, h, theme, |p| {
                            paint_panel(p, &mut panel, &mut Vec::new());
                            p.round_rect_stroke(face, 6.0, 2.0, p.theme.text);
                        });
                    }
                }
                assert!(messages::notch_hover_mark(&hits, full.x + full.w + 1.0, full.y + full.h + 1.0).is_none());
                shot::themed(&label("leave"), w, h, theme, |p| paint_panel(p, &mut panel, &mut Vec::new()));
            }
        }
    }

    #[test]
    fn choosing_windows_quick_settings_keeps_the_notch_controls_tab() {
        use crate::config::BatteryOpens;
        let mut cfg = Config::default();
        assert!(panel_ids(&cfg).contains(&PanelId::Controls));
        cfg.taskbar.battery = BatteryOpens::Windows;
        // With the dock off, the battery button isn't there: the tab stays.
        assert!(panel_ids(&cfg).contains(&PanelId::Controls));
        cfg.taskbar.enabled = true;
        let ids = panel_ids(&cfg);
        assert!(ids.contains(&PanelId::Controls));
        assert_eq!(ids, panel_ids(&Config::default()));
    }

    #[test]
    fn a_solid_closed_island_hides_what_is_behind_but_the_open_one_stays_glass() {
        use crate::config::{Backdrop, Rgba, Theme};
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed] {
            assert!(solid_closed(true, size));
            assert!(!solid_closed(false, size));
        }
        assert!(!solid_closed(true, SizeClass::Expanded));
        let glass = Theme { tint: Rgba(0x20, 0x30, 0x40, 0x80), ..Theme::default() };
        let s = solid_of(glass.clone());
        assert_eq!((s.backdrop, s.tint), (Backdrop::Solid, Rgba(0x20, 0x30, 0x40, 0xFF)));
        assert_eq!(s.text, glass.text);
    }

    #[test]
    fn the_music_colour_is_on_the_closed_island_only() {
        let c = Some(Rgba(250, 250, 250, 255));
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed, SizeClass::Level, SizeClass::Popup] {
            assert_eq!(music_colour(c, true, size), c, "{size:?}");
        }
        assert_eq!(music_colour(c, true, SizeClass::Expanded), None, "open, the text must stay easy to read");
        assert_eq!(music_colour(c, false, SizeClass::Collapsed), None, "not chosen");
        assert_eq!(music_colour(None, true, SizeClass::Collapsed), None);
    }

    #[test]
    fn notch_opened_from_the_dock_waits_for_the_pointer() {
        assert!(held_open(Some(6_000), 1_000));
        assert!(!held_open(Some(6_000), 6_000));
        assert!(!held_open(None, 1_000));
    }

    #[test]
    fn the_calendar_stands_in_for_silent_music_only() {
        let (m, c) = (Some(0), Some(1));
        assert_eq!(first_tab(0, m, c, false, false), (1, true));
        assert_eq!(first_tab(1, m, c, true, true), (0, false));
        // Picked by hand, it stays; other tabs always do.
        assert_eq!(first_tab(1, m, c, true, false), (1, false));
        assert_eq!(first_tab(4, m, c, false, false), (4, false));
        assert_eq!(first_tab(0, m, None, false, false), (0, false));
    }

    #[test]
    fn battery_opens_the_notch_tab_or_windows_quick_settings() {
        assert_eq!(controls_action(true), ControlsAction::Notch);
        assert_eq!(controls_action(false), ControlsAction::WindowsQuickSettings);
    }

    #[test]
    fn characters_that_come_in_two_are_put_together() {
        let mut half = None;
        assert_eq!(joined(&mut half, u16::from(b'a')), Some('a'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, 0xDC4D), Some('👍'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, u16::from(b'b')), Some('b'));
        assert_eq!(joined(&mut half, 0xDC4D), None);
    }

    #[test]
    fn slim_line_redraws_when_the_music_colour_changes() {
        let (a, b) = (Some(Rgba(1, 2, 3, 255)), Some(Rgba(9, 9, 9, 255)));
        assert!(needs_redraw(SizeClass::Slim, true, a, b));
        assert!(needs_redraw(SizeClass::Slim, true, None, a));
        assert!(!needs_redraw(SizeClass::Slim, true, a, a));
        assert!(needs_redraw(SizeClass::Collapsed, true, a, a));
        assert!(!needs_redraw(SizeClass::Expanded, false, a, b));
    }

    #[test]
    fn closing_transition_suppresses_panel_redraw_until_content_settles() {
        let a = Some(Rgba(1, 2, 3, 255));
        assert!(!should_redraw_panel_update(false, false, SizeClass::Collapsed, true, a, a));
        assert!(!should_redraw_panel_update(false, false, SizeClass::Idle, true, None, None));
        assert!(!should_redraw_panel_update(true, true, SizeClass::Collapsed, true, a, a));
        assert!(should_redraw_panel_update(true, false, SizeClass::Collapsed, true, a, a));
        assert!(!should_redraw_surface(false, false));
        assert!(!should_redraw_surface(true, true));
        assert!(should_redraw_surface(true, false));
    }

    #[test]
    fn tabs_only_switch_while_expanded() {
        for size in SizeClass::ALL {
            assert_eq!(can_select_tab(size), size == SizeClass::Expanded, "{size:?}");
        }
    }

    #[test]
    fn the_closed_picture_and_bars_shrink_with_a_low_island() {
        assert_eq!(live_sizes(34.0), (LIVE_ART, LIVE_BARS_H));
        assert_eq!(live_sizes(18.0), (12.0, 8.0));
    }

    #[test]
    fn a_press_opens_the_closed_island_only_when_it_opens_on_click() {
        for size in SizeClass::ALL {
            assert_eq!(press_opens(OpenOn::Click, size, false), size != SizeClass::Expanded, "{size:?}");
            assert!(!press_opens(OpenOn::Hover, size, false), "{size:?}");
            assert!(!press_opens(OpenOn::Click, size, true), "{size:?}");
        }
    }

    #[test]
    fn panel_interaction_requires_expanded_and_shown_content() {
        for size in SizeClass::ALL {
            assert_eq!(can_interact_with_panel(size, true), size == SizeClass::Expanded, "{size:?}");
            assert!(!can_interact_with_panel(size, false), "{size:?}");
        }
    }

    #[test]
    fn closed_island_only_opens_tabs_when_visible_and_unpaused() {
        assert!(can_open_tab(false, Presence::Normal));
        assert!(can_open_tab(false, Presence::Slim));
        assert!(!can_open_tab(true, Presence::Normal));
        assert!(!can_open_tab(false, Presence::Hidden));
        assert!(!can_open_tab(true, Presence::Hidden));
    }

    #[test]
    fn clicks_are_gated_by_state_and_closing_transition() {
        use crate::notifications::panel::NotifAction;
        let key = crate::notifications::store::NotifItem { id: 7, at_ms: 1, aumid: "QA.App".into(), app: "QA".into(), title: "test".into(), body: "test".into() }.key();
        let notif = Action::Notif(NotifAction::Open(key));
        let tab_search = Action::SelectTab(PanelId::Search);
        let focus_search = Action::Search(SearchAction::Focus);
        let update = Action::Update;

        // Expanded & shown: panel clicks work, including Notifications panel items.
        assert_eq!(classify_click(SizeClass::Expanded, true, &tab_search), ClickTarget::Panel);
        assert_eq!(classify_click(SizeClass::Expanded, true, &focus_search), ClickTarget::Panel);
        assert_eq!(classify_click(SizeClass::Expanded, true, &update), ClickTarget::Panel);
        assert_eq!(classify_click(SizeClass::Expanded, true, &notif), ClickTarget::Panel);

        // Active notification popup: only NotifAction::Open triggers popup activation.
        assert_eq!(classify_click(SizeClass::Popup, true, &notif), ClickTarget::PopupNotif(key));
        assert_eq!(classify_click(SizeClass::Popup, true, &tab_search), ClickTarget::Ignore);

        // During closing transition (content_shown == false) or other closed sizes: stale hits are ignored.
        for size in SizeClass::ALL {
            assert_eq!(classify_click(size, false, &notif), ClickTarget::Ignore, "{size:?}");
            assert_eq!(classify_click(size, false, &tab_search), ClickTarget::Ignore, "{size:?}");
            assert_eq!(classify_click(size, false, &focus_search), ClickTarget::Ignore, "{size:?}");
            assert_eq!(classify_click(size, false, &update), ClickTarget::Ignore, "{size:?}");
        }
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed, SizeClass::Level] {
            assert_eq!(classify_click(size, true, &notif), ClickTarget::Ignore, "{size:?}");
            assert_eq!(classify_click(size, true, &tab_search), ClickTarget::Ignore, "{size:?}");
        }
    }

    #[test]
    fn shape_of_snaps_hanging_shoulders_to_whole_pixels() {
        let cfg = crate::config::IslandCfg::default();
        for scale in [1.0, 1.1, 1.25, 1.33, 1.5, 1.75] {
            let (_, edge, sh) = shape_of(&cfg, SizeClass::Collapsed, scale);
            assert_eq!(edge, Some(crate::render::shoulder::Edge::Top));
            assert!((sh - sh.round()).abs() < 1e-3, "scale {scale}: shoulder {sh}");
        }
        assert_eq!(shape_of(&cfg, SizeClass::Slim, 1.25).2, 0.0);
    }

    #[test]
    fn overlay_timer_ids_are_distinct() {
        let ids = [
            crate::window::cursor::TIMER,
            TIMER_COLLAPSE,
            TIMER_POLL,
            TIMER_POPUP,
            TIMER_TICK,
            TIMER_CLIP,
            TIMER_IDLE,
            TIMER_DAILY,
            TIMER_PREVIEW,
            TIMER_SHOT,
            TIMER_KEYS,
            TIMER_SETTLE,
            TIMER_DWELL,
            TIMER_CONTENT,
            TIMER_SWITCH,
            TIMER_FRAMES,
            TIMER_CONFIG_RETRY,
            TIMER_EVENT_RETRY,
            TIMER_CLICK_OPEN_RETRY,
            TIMER_ALT_TAB,
        ];
        let unique: std::collections::HashSet<usize> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len(), "duplicate overlay HWND timer IDs");
        assert!(ids.iter().all(|&id| id != 0), "Win32 timer IDs must be non-zero");
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_closed() {
        let theme = crate::config::Theme::default();
        crate::ui::painter::shot::clear("closed", 160, 30, |p| draw_idle(p, RectF { x: 0.0, y: 0.0, w: 160.0, h: 30.0 }, &theme, None, None, &clock::clock_text().0, None));
    }
}
