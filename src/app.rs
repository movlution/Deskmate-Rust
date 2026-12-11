//! App: owns config, devices, the island visual, panels and the tray; reacts
//! to window messages and `AppEvent`s on the UI thread.
//!
//! The closed island (collapsed pill or slim line) is click-through: a 100 ms
//! poll watches the cursor and opens the island after it rests there for
//! `hover_delay_ms`. The open island takes mouse input normally.

use std::sync::mpsc::Receiver;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_NEXT, VK_PRIOR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, KillTimer, PostMessageW, RegisterWindowMessageW, SPI_SETDESKWALLPAPER, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetTimer, SetWindowPos,
    ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SYSCHAR, WM_SYSKEYUP, WM_TIMER,
};
use windows::core::{Result, w};

use crate::i18n::{tr, trf};
use crate::config::{self, Config, ConfigHolder, Dodge, FollowMode, Rgba};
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
use crate::search::panel::SearchAction;
use crate::taskbar::{self, clock};
use crate::tools::{
    self, News, capture,
    picker::{self, Picked, Picker},
};
use crate::ui::hit::{Action, HitRegion, drag_action, drag_out, hit_test};
use crate::ui::painter::{Painter, TextCache, TextStyle, draw_on, draw_part};
use crate::ui::tabs::{TAB_ROW_HEIGHT, TabWheel, draw_tabs, draw_update, step_tab};
use crate::ui::touch::{self, Lift, TouchDrag};
use crate::update::{self, Finished, Status};
use crate::window::tray::{Tray, TrayCommand};
use crate::window::hotkeys::{Hotkeys, JOBS, Job, Refused};
use crate::window::{foreground, motion::enabled as windows_animates, overlay};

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
const WM_INPUT: u32 = 0x00FF;
const WM_POWERBROADCAST: u32 = 0x0218;
/// Cursor poll while the island is visible: hover dwell and monitor follow.
const POLL_MS: u32 = 50;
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
// Fade only: directional movement would compete with scanning the new panel.
const SWITCH_OUT_MS: i64 = 55;
const SWITCH_IN_MS: i64 = 120;

pub struct App {
    pub cfg: ConfigHolder,
    config_text: String,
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
    /// Where the island is heading (physical px).
    target_rect: RectI,
    paused: bool,
    polling: bool,
    tracking_leave: bool,
    collapse_pending: bool,
    /// Whether the closed island's content has been drawn and faded in for the current state.
    content_shown: bool,
    panels: Vec<Box<dyn Panel>>,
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
    /// The first half of a character that comes in two.
    half_char: Option<u16>,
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
    preview: Option<Preview>,
    picker: Option<Picker>,
    /// The screenshot waiting for the island to close is of the whole screen.
    shot_whole: bool,
    /// The wallpaper section a new picture comes from every day.
    daily_from: Option<crate::wallpaper::sources::Section>,
    /// The calendar was opened for want of music, not picked.
    stood_in: bool,
    tray: Tray,
    taskbar_created: u32,
    /// Single-instance mutex; released early on Restart.
    mutex: HANDLE,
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

/// Whether panel hit regions, actions, and hover highlights are active.
fn can_interact_with_panel(size: SizeClass, content_shown: bool) -> bool {
    size == SizeClass::Expanded && content_shown
}

/// Whether a closed island can expand onto a requested tab right now.
fn can_open_tab(paused: bool, presence: Presence) -> bool {
    !paused && presence != Presence::Hidden
}

/// A tab switch on its way. The click shows at once: the tab row is drawn
/// again, and what was below it fades out. The next tab opens right after
/// (that may take a moment), and is drawn once the old picture has gone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Switch {
    /// The tab whose picture fades out.
    from: usize,
    /// The tab coming.
    to: usize,
    /// When that picture has gone (tick, ms).
    gone_at: u64,
}

/// What a click on tab `idx` does, with tab `active` open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pick {
    /// It is the tab there is, or the one coming.
    Stay,
    /// Off to it.
    Go,
    /// Off to it instead of the one that was coming.
    Instead,
    /// Back to the open tab, before it was even closed.
    Back,
}

fn pick(active: usize, switch: Option<Switch>, idx: usize) -> Pick {
    match switch {
        None if idx == active => Pick::Stay,
        None => Pick::Go,
        Some(s) if idx == s.to => Pick::Stay,
        Some(s) if idx == s.from && active == s.from => Pick::Back,
        Some(_) => Pick::Instead,
    }
}

/// Where the open island's tab row ends on the surface (px): whole pixels,
/// in the gap between its dots and the first thing a tab draws.
fn tab_split(scale: f32) -> f32 {
    (TAB_ROW_HEIGHT * scale).round()
}

/// The tab row with tab `selected` lit, and the update button when there is
/// one; returns the area below it.
fn draw_tab_row(p: &mut Painter, full: RectF, order: &[PanelId], selected: usize, hits: &mut Vec<HitRegion>) -> RectF {
    let area = draw_tabs(p, full, order, order[selected], hits);
    if matches!(update::status(), Status::Ready(_)) {
        draw_update(p, full, order.len(), hits);
    }
    area
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ClickTarget {
    PopupNotif(u32),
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
fn draw_idle(p: &mut Painter, area: RectF, theme: &crate::config::Theme, dot: Option<crate::panels::StripIndicator>, countdown: Option<String>) {
    let time = clock::clock_text().0;
    let soft_color = if countdown.is_some() { theme.accent } else { theme.subtext };
    let day = countdown.unwrap_or_else(clock::day_text);
    let bold = TextStyle { size: IDLE_TEXT + 1.0, weight: 600, color: theme.text, ..TextStyle::default() };
    let soft = TextStyle { size: IDLE_TEXT, color: soft_color, ..TextStyle::default() };
    let mark = if dot.is_some() { 14.0 } else { 0.0 };
    let tw = (p.text_width(&time, &bold).ceil() + 1.0).min((area.w - 16.0 - mark).max(0.0));
    let max_dw = (area.w - 16.0 - tw - IDLE_GAP - mark).max(0.0);
    let dw = (p.text_width(&day, &soft).ceil() + 1.0).min(max_dw);
    let x = area.x + ((area.w - tw - IDLE_GAP - dw - mark) / 2.0).max(8.0);
    p.text(&time, RectF { x, y: area.y, w: tw, h: area.h }, &bold);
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

/// The app a click on `popup` opens: a notification's, when known.
fn app_of_popup(popup: Option<&PopupKind>) -> Option<&str> {
    match popup {
        Some(PopupKind::Notification { aumid, .. }) if !aumid.is_empty() => Some(aumid),
        _ => None,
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

fn read_config_text() -> String {
    std::fs::read_to_string(config::config_path()).unwrap_or_default()
}

impl App {
    pub fn new(cfg: Config, tx: EventSender, rx: Receiver<AppEvent>, mutex: HANDLE) -> Result<Self> {
        let hwnd = tx.hwnd();
        let dev = RenderDevice::new()?;
        let mut visual = IslandVisual::new(&dev, hwnd)?;
        visual.content_from_island();
        visual.set_theme(cfg.active_theme())?;
        let monitor = choose_monitor(&cfg).unwrap_or(MonitorInfo { id: String::new(), rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 }, scale: 1.0, primary: true });
        let tray = Tray::add(hwnd);
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        crate::calendar::feeds::set_notes(cfg.calendar.notes);
        let panels = arrange_panels(&panel_ids(&cfg), Vec::new(), &tx);
        config::watch::spawn(config::data_dir(), tx.clone());
        let mut app = App {
            cfg: ConfigHolder { current: cfg },
            config_text: read_config_text(),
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
            target_rect: RectI::default(),
            paused: false,
            polling: false,
            tracking_leave: false,
            collapse_pending: false,
            content_shown: true,
            panels,
            active: 0,
            switch: None,
            hits: Vec::new(),
            dragging: None,
            press: None,
            tab_wheel: TabWheel::default(),
            touch: None,
            pressed_in: false,
            half_char: None,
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
            preview: None,
            picker: None,
            shot_whole: false,
            daily_from: None,
            stood_in: false,
            tray,
            taskbar_created,
            mutex,
        };
        app.resize_content()?;
        overlay::set_click_through(hwnd, true);
        taskbar::sync(&app.cfg.current, &app.dev, &app.tx);
        app.update_foreground_watch();
        app.presence = app.compute_presence();
        app.place(app.rest_size(), false)?;
        app.redraw();
        app.apply_visibility();
        app.update_sources();
        popup::osd::watch();
        app.tell_tabs();
        crate::shelf::drop::accept(hwnd, app.tx.clone());
        if let Err(e) = crate::clipboard::watch::listen(hwnd) {
            log::debug(&format!("clipboard listener failed: {e}"));
        }
        app.apply_autostart();
        app.look_at_wallpaper(false);
        match update::finish() {
            Some(Finished::New) => app.note(GLYPH_UPDATE, tr("Updated"), &trf("This is PixelPerch {}", &[&env!("CARGO_PKG_VERSION")])),
            Some(Finished::Not) => app.push_popup(PopupKind::Error(tr("The update couldn't be put in place. Nothing has changed.").into())),
            None => {}
        }
        Ok(app)
    }

    /// Starts/stops popup sources to match `popups.*` flags.
    fn update_sources(&mut self) {
        let p = self.cfg.current.popups.clone();
        let hwnd = self.hwnd();
        let t = &self.cfg.current.taskbar;
        if p.volume || p.mic || ((t.enabled || t.preview) && (t.mic || t.sound)) {
            if self.audio.is_none() {
                self.audio = AudioWatch::new(self.tx.clone()).inspect_err(|e| log::debug(&format!("audio watch failed: {e}"))).ok();
            }
        } else {
            self.audio = None;
        }
        if p.caps_lock != self.caps_registered {
            if p.caps_lock {
                self.caps_registered = sources::register_caps_lock(hwnd).is_ok();
            } else {
                sources::unregister_caps_lock();
                self.caps_registered = false;
            }
        }
        if p.brightness && self.brightness.is_none() {
            self.brightness_primed = false;
            self.brightness = sources::register_brightness(hwnd);
        } else if !p.brightness {
            if let Some(h) = self.brightness.take() {
                sources::unregister_brightness(h);
            }
        }
        if p.bluetooth {
            if self.bluetooth.is_none() {
                self.bluetooth = BluetoothWatch::new(self.tx.clone()).inspect_err(|e| log::debug(&format!("bluetooth watch failed: {e}"))).ok();
            }
        } else {
            self.bluetooth = None;
        }
        if p.volume {
            if self.volume_keys.is_none() {
                self.volume_keys = VolumeKeys::start().inspect_err(|e| log::debug(e)).ok();
            }
        } else {
            self.volume_keys = None;
        }
        self.update_volume_keys();
        self.update_daily();
        update::sync(self.cfg.current.general.updates, &self.tx);
        self.update_hotkeys();
        if !self.cfg.current.preview.enabled {
            self.preview = None;
        } else if self.preview.is_none() {
            self.preview = Some(Preview::start(self.tx.clone(), TIMER_PREVIEW));
        }
    }

    /// Asks Windows for the keys in the settings.
    fn update_hotkeys(&mut self) {
        let hwnd = self.hwnd();
        let mut refused = Vec::new();
        for job in JOBS {
            let has = |id| self.panels.iter().any(|p| p.id() == id);
            let key = match job {
                Job::Search if has(PanelId::Search) => self.cfg.current.search.key,
                Job::Screenshot if has(PanelId::Tools) => self.cfg.current.screenshots.key,
                _ => Default::default(),
            };
            if !self.hotkeys.set(hwnd, job, key) {
                refused.push(key);
            }
        }
        for key in self.refused.note(&refused) {
            self.push_popup(PopupKind::Error(trf("{} is taken by another app. Pick other keys in Settings, Tabs.", &[&key])));
        }
        unsafe {
            match self.refused.wait() {
                Some(ms) => {
                    SetTimer(Some(hwnd), TIMER_KEYS, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(hwnd), TIMER_KEYS);
                }
            }
        }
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
            return;
        }
        let at = if whole { self.monitor.rect } else { capture::whole() };
        let grabbed = capture::grab(at).and_then(|shot| {
            if whole {
                capture::save(shot, self.tx.clone());
            } else {
                self.picker = Some(Picker::open(shot, self.hwnd(), &self.dev, &self.text, self.cfg.current.active_theme())?);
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
        let Some(end) = p.on_signal(s, lparam, &self.dev, &self.text, self.cfg.current.active_theme()) else { return };
        self.picker = None;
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
            News::Shots(_) | News::Progress { .. } | News::Converted { .. } => {}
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

    /// Looks for the picture of the day now and then while that is on.
    fn update_daily(&mut self) {
        let from = self.cfg.current.wallpapers.section();
        if from == self.daily_from {
            return;
        }
        self.daily_from = from;
        unsafe {
            if from.is_some() {
                SetTimer(Some(self.hwnd()), TIMER_DAILY, DAILY_MS, None);
                self.tx.send(AppEvent::DailyWallpaper);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_DAILY);
            }
        }
    }

    /// The volume keys are ours exactly while the notch would show their
    /// popup; otherwise Windows handles them and shows its own.
    fn update_volume_keys(&self) {
        let shows = self.cfg.current.popups.volume && !self.paused && self.presence != Presence::Hidden && self.size != SizeClass::Expanded;
        volume_keys::set_taking(shows && self.volume_keys.is_some());
    }

    fn now_ms() -> u64 {
        unsafe { GetTickCount64() }
    }

    /// Queues a popup and shows it unless the island is open, hidden or paused.
    fn push_popup(&mut self, k: PopupKind) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            if k.can_wait() {
                self.waiting.push(k);
            }
            return;
        }
        let dur = self.cfg.current.popups.duration_ms as u64;
        if k.doubles_windows() {
            popup::osd::keep_away(dur.max(OSD_AWAY_MS));
        }
        self.popups.push(k, Self::now_ms(), dur);
        self.show_current_popup();
    }

    /// The island can be seen again, closed: what has waited for that.
    fn show_waiting(&mut self) {
        for k in std::mem::take(&mut self.waiting) {
            self.push_popup(k);
        }
    }

    /// Shows the current popup (growing into popup size if needed) or, when
    /// none is left, returns to the closed island (or opens it if hovered).
    fn show_current_popup(&mut self) {
        let now = Self::now_ms();
        let current = self.popups.current(now).cloned();
        let Some(kind) = current else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
            if self.size.is_popup() {
                if self.cursor_inside() {
                    self.expand();
                } else {
                    self.begin_closed_transition(self.rest_size());
                }
            }
            return;
        };
        let size = kind.size();
        if self.size != size {
            self.kill_content_swap();
            self.content_shown = true;
            self.clear_hover_highlight();
            let _ = self.visual.set_content_opacity(0.0);
            let _ = self.visual.set_bars(None);
            if let Err(e) = self.place(size, true) {
                log::debug(&format!("popup place failed: {e}"));
                return;
            }
            self.redraw();
            if windows_animates() {
                let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
            } else {
                let _ = self.visual.set_content_opacity(1.0);
            }
        } else {
            self.redraw();
        }
        let clickable = app_of_popup(Some(&kind)).is_some() && self.cursor_inside();
        overlay::set_click_through(self.hwnd(), !clickable);
        if let Some(deadline) = self.popups.deadline() {
            let wait = deadline.saturating_sub(now).max(1) as u32;
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None);
            }
        }
    }

    fn hwnd(&self) -> HWND {
        self.tx.hwnd()
    }

    /// The size the island takes while closed.
    fn rest_size(&self) -> SizeClass {
        let live = self.panels.iter().any(|p| p.live().is_some());
        let island = &self.cfg.current.island;
        rest_size(self.presence, live, island.idle, island.music_line)
    }

    /// Whether music started or ended while closed, for another size.
    fn rest_changed(&self) -> bool {
        let closed = self.size != SizeClass::Expanded && !self.size.is_popup();
        closed && !self.paused && self.presence != Presence::Hidden && self.size != self.rest_size()
    }

    /// The closed island takes its new size.
    fn refresh_rest(&mut self) {
        if !self.rest_changed() {
            return;
        }
        let _ = self.visual.set_bars(None);
        self.begin_closed_transition(self.rest_size());
    }

    fn kill_content_swap(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_CONTENT);
        }
    }

    /// Fades out old content, animates to `size`, and schedules the new closed
    /// content to appear once the fade-out finishes.
    fn begin_closed_transition(&mut self, size: SizeClass) {
        overlay::set_click_through(self.hwnd(), true);
        self.content_shown = false;
        self.hits.clear();
        if !windows_animates() {
            self.kill_content_swap();
            self.content_shown = true;
            let _ = self.place(size, false);
            let _ = self.visual.set_content_opacity(1.0);
            self.redraw();
            self.update_bars();
            return;
        }
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        if let Err(e) = self.place_with(size, true, true) {
            log::debug(&format!("closed transition failed: {e}"));
            self.content_shown = true;
            let _ = self.visual.set_content_opacity(1.0);
            if self.size == SizeClass::Expanded {
                overlay::set_click_through(self.hwnd(), false);
            }
            self.redraw();
            return;
        }
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_CONTENT, CONTENT_SWAP_MS, None);
        }
    }

    /// The content surface is always expanded-size; the island clip reveals part of it.
    fn resize_content(&mut self) -> Result<()> {
        let (w, h) = self.content_px();
        self.visual.resize_content(&self.dev, w, h)
    }

    /// The content surface's size (px).
    fn content_px(&self) -> (f32, f32) {
        let (w, h) = island_size_dip(&self.cfg.current.island, SizeClass::Expanded);
        let s = self.monitor.scale;
        ((w * s).ceil(), (h * s).ceil())
    }

    /// Where the content is drawn (DIP): inside the body, as a hanging
    /// notch's shoulders take the outer columns.
    fn body_rect(&self) -> RectF {
        let (cw, ch) = island_size_dip(&self.cfg.current.island, self.size);
        let sh = crate::layout::shoulder_snapped_dip(&self.cfg.current.island, self.size, self.monitor.scale);
        RectF { x: sh, y: 0.0, w: cw - 2.0 * sh, h: ch }
    }

    /// Moves/resizes the island to `size` on the current monitor.
    ///
    /// The window stays where it is (`frame_rect`, room for every size) and
    /// the island springs to its new size and place inside it. The window
    /// moves only for another monitor or island settings.
    pub fn place(&mut self, size: SizeClass, animate: bool) -> Result<()> {
        self.place_with(size, animate, false)
    }

    fn place_with(&mut self, size: SizeClass, animate: bool, hold_content: bool) -> Result<()> {
        let island = &self.cfg.current.island;
        let scale = self.monitor.scale;
        let target = island_rect(self.monitor.rect, scale, island, size);
        let (radius, hang, shoulder) = shape_of(island, size, scale);
        let tsize = Vector2 { x: target.width() as f32, y: target.height() as f32 };
        let frame = frame_rect(self.monitor.rect, scale, island);
        let moved = self.window_rect != frame;
        if moved {
            self.move_window(frame)?;
        }
        let offset = Vector2 { x: (target.left - frame.left) as f32, y: (target.top - frame.top) as f32 };
        self.visual.set_shape_holding(tsize, offset, radius, hang, shoulder, animate && !moved && windows_animates(), hold_content)?;
        self.size = size;
        self.target_rect = target;
        self.update_volume_keys();
        Ok(())
    }

    fn move_window(&mut self, r: RectI) -> Result<()> {
        unsafe {
            SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE)?;
        }
        self.window_rect = r;
        Ok(())
    }

    /// A shape animation finished (or the fade-out window closed): settle
    /// content & retracting shoulders, and fade closed content back in once.
    fn finish_shrink(&mut self, from_anim: bool) {
        if from_anim {
            self.kill_content_swap();
            if let Err(e) = self.visual.settle_content() {
                log::debug(&format!("content settle failed: {e}"));
            }
        } else if let Err(e) = self.visual.settle_anchor() {
            log::debug(&format!("content anchor settle failed: {e}"));
        }
        if self.size != SizeClass::Expanded && !self.size.is_popup() && !self.content_shown {
            self.content_shown = true;
            self.redraw();
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, 0);
        }
        self.update_bars();
    }

    /// Where the island's top-left is in the window (pixels): the window has
    /// room for every size.
    fn island_origin(&self) -> (i32, i32) {
        (self.target_rect.left - self.window_rect.left, self.target_rect.top - self.window_rect.top)
    }

    /// Redraws the content surface for the current state.
    fn redraw(&mut self) {
        let size = self.size;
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
        let theme = self.cfg.current.active_theme().clone();
        let full = self.body_rect();
        let active = self.active;
        let order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        let popup_kind = self.popups.peek().cloned();
        let popup_icon = popup_kind.as_ref().and_then(|kind| self.panels.iter().find_map(|panel| panel.popup_icon(kind))).cloned();
        let live = self.panels.iter().find_map(|p| p.live());
        // Without a picture there is no colour of its own to take.
        self.follow_music_colour(live.as_ref().filter(|l| l.art.is_some()).map(|l| l.color));
        let panels = &mut self.panels;
        let mut hits = Vec::new();
        let res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &theme, self.monitor.scale, |p| {
            match size {
                SizeClass::Expanded => {
                    let area = draw_tab_row(p, full, &order, active, &mut hits);
                    panels[active].draw(p, area, &mut hits);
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
                    draw_idle(p, full, &theme, dot, panels.iter().find_map(|p| p.countdown()));
                }
                SizeClass::Level | SizeClass::Popup if popup_kind.is_some() => {
                    if let Some(k) = &popup_kind {
                        popup::draw(p, full, k, popup_icon.as_ref());
                        if let PopupKind::Notification { id, .. } = k {
                            hits.push(HitRegion { rect: full, action: Action::Notif(crate::notifications::panel::NotifAction::Open(*id)), drag: false });
                        }
                    }
                }
                SizeClass::Collapsed if live.is_some() => {
                    if let Some(l) = &live {
                        let r = RectF { x: full.x + LIVE_PAD, y: (full.h - LIVE_ART) / 2.0, w: LIVE_ART, h: LIVE_ART };
                        match &l.art {
                            Some(bmp) => p.image(bmp, r, 7.0),
                            None => p.icon('\u{E8D6}', r, 13.0, l.color),
                        }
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
        self.hits = hits;
        self.update_tick();
    }

    /// While tabs switch, only the tab row is drawn again (tab `selected`
    /// lit): below it, the old tab's picture stays as it was, fading out.
    /// Only the tabs can be clicked meanwhile.
    fn redraw_tabs(&mut self, selected: usize) {
        let theme = self.cfg.current.active_theme().clone();
        let full = self.body_rect();
        let order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        let s = self.monitor.scale;
        let band = RECT { left: 0, top: 0, right: self.content_px().0 as i32, bottom: tab_split(s) as i32 };
        let mut hits = Vec::new();
        let res = draw_part(self.visual.content_surface(), band, &self.dev.dwrite, &self.text, &theme, s, |p| {
            draw_tab_row(p, full, &order, selected, &mut hits);
        });
        if let Err(e) = res {
            log::debug(&format!("tab row redraw failed: {e}"));
        }
        self.hits = hits;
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
                Some(((w - sh - LIVE_PAD - 4.0 - LIVE_BARS_W) * s, (h - LIVE_BARS_H) / 2.0 * s, LIVE_BARS_H * s, s, l.color))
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
        for p in self.panels.iter_mut() {
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
            changed |= p.on_event(e, &mut ctx);
        }
        let after = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        let rest_changed = self.rest_changed();
        // About to change size or mid-closing fade: drawn once settled.
        if should_redraw_panel_update(self.content_shown, rest_changed, self.size, changed, before, after) {
            self.redraw();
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
        // Reminders behind the one showing come once it is closed again.
        self.waiting.extend(self.popups.clear());
        self.kill_content_swap();
        self.content_shown = true;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            let _ = KillTimer(Some(self.hwnd()), TIMER_DWELL);
        }
        overlay::set_click_through(self.hwnd(), false);
        self.clear_hover_highlight();
        let _ = self.visual.set_content_opacity(0.0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(SizeClass::Expanded, true) {
            log::debug(&format!("expand failed: {e}"));
            return;
        }
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
        self.look_at_wallpaper(false);
        if windows_animates() {
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
        } else {
            let _ = self.visual.set_content_opacity(1.0);
        }
    }

    fn cancel_pointer_interaction(&mut self) {
        let had_capture = self.dragging.is_some() || self.pressed_in;
        self.dragging = None;
        self.press = None;
        self.pressed_in = false;
        if had_capture {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    fn collapse(&mut self) {
        self.collapse_pending = false;
        self.held_until = None;
        if self.size != SizeClass::Expanded {
            return;
        }
        overlay::set_click_through(self.hwnd(), true);
        self.clear_hover_highlight();
        self.dwell.block_until_leave();
        self.cancel_pointer_interaction();
        self.half_char = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
        }
        self.drop_switch();
        self.with_active(|p, ctx| p.on_close(ctx));
        self.begin_closed_transition(self.rest_size());
    }

    /// Runs `f` on the active panel with a context.
    fn with_active<R>(&mut self, f: impl FnOnce(&mut dyn Panel, &mut Ctx) -> R) -> R {
        let hwnd = self.tx.hwnd();
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
        f(self.panels[self.active].as_mut(), &mut ctx)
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

    /// Opened by the pointer: the calendar instead of an empty Music tab.
    fn pick_first_tab(&mut self) {
        let at = |id| self.panels.iter().position(|p| p.id() == id);
        let playing = self.panels.iter().any(|p| p.live().is_some());
        (self.active, self.stood_in) = first_tab(self.active, at(PanelId::Music), at(PanelId::Calendar), playing, self.stood_in);
    }

    /// Goes to tab `id` (see `Switch`). Opening a tab can take a moment (its
    /// files, icons): the click shows first, so it never seems ignored.
    /// Wheel steps towards the next tab (`delta` > 0) or the one before.
    fn turn_tabs(&mut self, delta: i32) {
        let step = self.tab_wheel.turn(delta);
        let shown = self.shown_tab();
        let to = step_tab(shown, self.panels.len(), step);
        if to != shown {
            self.select_tab(self.panels[to].id());
        }
    }
    fn select_tab(&mut self, id: PanelId) {
        if !can_select_tab(self.size) || !self.content_shown {
            return;
        }
        self.stood_in = false;
        let Some(idx) = self.panels.iter().position(|p| p.id() == id) else { return };
        match pick(self.active, self.switch, idx) {
            Pick::Stay => return,
            Pick::Go => {
                self.cancel_pointer_interaction();
                self.half_char = None;
                let delay = if windows_animates() { SWITCH_OUT_MS } else { 0 };
                if delay > 0
                    && let Err(e) = self.visual.panel_out(0.0, delay)
                {
                    log::debug(&format!("tab switch failed: {e}"));
                }
                self.switch = Some(Switch { from: self.active, to: idx, gone_at: Self::now_ms() + delay as u64 });
            }
            Pick::Instead => {
                if let Some(s) = &mut self.switch {
                    s.to = idx;
                }
            }
            Pick::Back => {
                self.drop_switch();
                if let Err(e) = if windows_animates() { self.visual.panel_back(SWITCH_IN_MS) } else { self.visual.panel_at_rest() } {
                    log::debug(&format!("tab switch failed: {e}"));
                }
                self.redraw();
                return;
            }
        }
        // A timer comes after Windows has shown what was just drawn; a
        // posted message would come before.
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_SWITCH, 1, None);
        }
        self.redraw();
    }

    /// The next tab opens, and is drawn once the old picture has gone.
    fn on_switch(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_SWITCH);
        }
        let Some(s) = self.switch else { return };
        if self.active != s.to {
            self.open_tab(s.to);
        }
        let now = Self::now_ms();
        if now < s.gone_at {
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_SWITCH, (s.gone_at - now) as u32, None);
            }
            return;
        }
        self.switch = None;
        if let Err(e) = if windows_animates() { self.visual.panel_in(0.0, SWITCH_IN_MS) } else { self.visual.panel_at_rest() } {
            log::debug(&format!("tab switch failed: {e}"));
        }
        self.redraw();
    }

    /// Closes the open tab and opens tab `idx`.
    fn open_tab(&mut self, idx: usize) {
        self.with_active(|p, ctx| p.on_close(ctx));
        self.active = idx;
        self.with_active(|p, ctx| p.on_open(ctx));
        // Clicked to search, or its key pressed: type at once.
        if self.panels[idx].id() == PanelId::Search {
            self.with_active(|p, ctx| p.on_action(&Action::Search(SearchAction::Focus), ctx));
        }
    }

    /// A tab switch stops where it is: the open tab stays open (to close
    /// with the island), and its picture fades out with the rest.
    fn drop_switch(&mut self) {
        self.switch = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_SWITCH);
        }
    }

    /// A tab switch ends at once, the next tab open: the panels or the
    /// surface are about to change. The caller draws it whole.
    fn finish_switch(&mut self) {
        let Some(s) = self.switch else { return };
        self.drop_switch();
        if self.active != s.to {
            self.open_tab(s.to);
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
        if self.with_active(|p, ctx| p.on_action(a, ctx)) && should_redraw_surface(self.content_shown, self.rest_changed()) {
            self.redraw();
        }
    }

    fn on_click(&mut self, x_px: i32, y_px: i32) {
        let s = self.monitor.scale;
        let Some(hit) = hit_test(&self.hits, x_px as f32 / s, y_px as f32 / s).cloned() else { return };
        match classify_click(self.size, self.content_shown, &hit.action) {
            ClickTarget::Ignore => return,
            ClickTarget::PopupNotif(id) => {
                let aumid = match self.popups.peek() {
                    Some(PopupKind::Notification { id: cur, aumid, .. }) if *cur == id => aumid.clone(),
                    _ => String::new(),
                };
                self.waiting.extend(self.popups.clear());
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
                }
                self.dwell.block_until_leave();
                self.begin_closed_transition(self.rest_size());
                crate::notifications::activate::open(id, aumid);
                return;
            }
            ClickTarget::Panel => {}
        }
        let redraw = match &hit.action {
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
        if redraw && should_redraw_surface(self.content_shown, self.rest_changed()) {
            self.redraw();
        }
    }

    pub fn on_event(&mut self, e: AppEvent) {
        // Only the dock's Start menu wants these.
        let e = match e {
            AppEvent::Start(news) => return taskbar::on_start(news),
            e => e,
        };
        taskbar::on_event(&e);
        // The Quick Controls tab shows these too.
        if matches!(e, AppEvent::Volume { .. } | AppEvent::MicMuted(_) | AppEvent::Brightness(_)) {
            self.route_to_panels(&e);
        }
        match e {
            AppEvent::ConfigChanged => self.reload_config(),
            AppEvent::Run(cmd) => self.run_tray(cmd),
            AppEvent::OpenControls => self.open_controls(),
            AppEvent::OpenTab(id) => {
                if self.show_tab(id) {
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                }
            }
            AppEvent::CloseIsland => self.collapse(),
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
                self.shot_whole = whole;
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SHOT, SHOT_WAIT_MS, None);
                }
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
                log::debug(&format!("config.toml: {e}"));
                self.push_popup(PopupKind::Error(e.to_string()));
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
            AppEvent::Media(_)
            | AppEvent::Lyrics { .. }
            | AppEvent::Weather { .. }
            | AppEvent::TimerEnded(_)
            | AppEvent::ReminderDue
            | AppEvent::CalendarsChanged
            | AppEvent::EventSoon { .. }
            | AppEvent::Wallpaper(_)
            | AppEvent::DailyWallpaper
            | AppEvent::Search(_)
            | AppEvent::TaskSample(_)
            | AppEvent::ClipboardChanged
            | AppEvent::Notifications(_)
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
            | AppEvent::TrayChanged
            | AppEvent::NetStatus(_)
            | AppEvent::AudioOutputName(_)
            | AppEvent::Start(_) => {}
        }
    }

    /// Re-reads config.toml; on a parse error the last good config stays.
    fn reload_config(&mut self) {
        let text = read_config_text();
        if text == self.config_text {
            return;
        }
        self.config_text = text;
        if let Err(e) = self.cfg.reload(&self.config_text) {
            self.on_event(AppEvent::ConfigError(e));
            return;
        }
        self.apply_config();
        self.apply_autostart();
        self.look_at_wallpaper(false);
    }

    /// The desktop's picture has other colours: the config means them now.
    fn on_wallpaper_colours(&mut self) {
        if self.cfg.reload(&self.config_text).is_ok() && self.cfg.current.theme == config::WALLPAPER_THEME {
            self.apply_config();
        }
        crate::settings::window::reread();
    }

    /// Looks whether the island's colours still are the desktop's.
    fn look_at_wallpaper(&self, changed: bool) {
        if self.cfg.current.theme == config::WALLPAPER_THEME {
            crate::wallpaper::colours::look(changed, self.tx.clone());
        }
    }

    fn apply_autostart(&self) {
        if let Err(e) = crate::autostart::apply(self.cfg.current.general.start_with_windows) {
            log::debug(&format!("start with windows failed: {e}"));
        }
    }

    /// The island's theme, its tint leaning towards the music's colour
    /// while it plays (with that option on).
    fn island_theme(&self) -> crate::config::Theme {
        let theme = self.cfg.current.active_theme().clone();
        let theme = match self.tinted {
            Some(c) => crate::config::Theme { tint: crate::render::music_tint(theme.tint, c), ..theme },
            None => theme,
        };
        if self.solid_now { solid_of(theme) } else { theme }
    }

    fn set_island_theme(&mut self) {
        if let Err(e) = self.visual.set_theme(&self.island_theme()) {
            log::debug(&format!("theme failed: {e}"));
        }
    }

    /// Tints the island with the playing music's colour, or stops.
    fn follow_music_colour(&mut self, live: Option<crate::config::Rgba>) {
        let want = music_colour(live, self.cfg.current.music.tint, self.size);
        let solid = solid_closed(self.cfg.current.island.solid, self.size);
        if want != self.tinted || solid != self.solid_now {
            self.tinted = want;
            self.solid_now = solid;
            self.set_island_theme();
        }
    }

    fn apply_config(&mut self) {
        // Before the tabs may change places.
        self.finish_switch();
        // Settings may have switched it already; the words are drawn again below.
        if crate::i18n::apply(&self.cfg.current.general.language) {
            // Changed in the file: an open Settings window follows too.
            crate::settings::window::reread();
        }
        self.set_island_theme();
        crate::calendar::feeds::set_notes(self.cfg.current.calendar.notes);
        let cfg = &self.cfg.current;
        taskbar::sync(cfg, &self.dev, &self.tx);
        let new_order = panel_ids(cfg);
        let old_order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        if new_order != old_order {
            let active_id = old_order.get(self.active).copied();
            let old = std::mem::take(&mut self.panels);
            self.panels = arrange_panels(&new_order, old, &self.tx);
            let same = active_id.and_then(|id| self.panels.iter().position(|p| p.id() == id));
            self.active = same.unwrap_or(0);
            if self.size == SizeClass::Expanded && same.is_none() {
                self.with_active(|p, ctx| p.on_open(ctx));
            }
        }
        self.update_foreground_watch();
        self.tell_tabs();
        self.presence = self.compute_presence();
        if self.size != SizeClass::Expanded {
            self.size = self.rest_size();
        }
        self.refresh_monitor();
        self.apply_visibility();
        self.update_sources();
        self.redraw();
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.collapse();
        }
        self.apply_visibility();
        self.refresh_rest();
    }

    /// Shows/hides the window for pause and fullscreen, and runs the poll only
    /// while the island is visible.
    fn apply_visibility(&mut self) {
        let show = !self.paused && self.presence != Presence::Hidden;
        self.update_volume_keys();
        let _ = self.visual.set_visible(show);
        unsafe {
            let _ = ShowWindow(self.hwnd(), if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        self.set_polling(show);
        for p in self.panels.iter_mut() {
            p.on_visibility(show);
        }
    }

    fn set_polling(&mut self, on: bool) {
        if on == self.polling {
            return;
        }
        self.polling = on;
        unsafe {
            if on {
                SetTimer(Some(self.hwnd()), TIMER_POLL, POLL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POLL);
                let _ = KillTimer(Some(self.hwnd()), TIMER_DWELL);
            }
        }
    }

    fn refresh_monitor(&mut self) {
        self.monitor_count = monitors::enumerate().len();
        if let Some(m) = choose_monitor(&self.cfg.current) {
            self.monitor = m;
        }
        self.kill_content_swap();
        self.finish_switch();
        self.content_shown = true;
        self.clear_hover_highlight();
        if let Err(e) = self.resize_content().and_then(|_| self.place(self.size, false)) {
            log::debug(&format!("place failed: {e}"));
        }
        self.redraw();
        let _ = self.visual.set_content_opacity(1.0);
        self.update_bars();
    }

    /// Dragged files go to the tabs there are.
    fn tell_tabs(&self) {
        let has = |id| self.panels.iter().any(|p| p.id() == id);
        crate::shelf::drop::set_tabs(has(PanelId::Shelf), has(PanelId::Tools));
    }

    /// Foreground hooks run only when something depends on them.
    fn update_foreground_watch(&self) {
        let i = &self.cfg.current.island;
        if i.hide_in_fullscreen || i.dodge != Dodge::Off || taskbar::enabled() {
            foreground::start(self.hwnd());
        } else {
            foreground::stop();
        }
    }

    fn compute_presence(&self) -> Presence {
        let cfg = &self.cfg.current.island;
        let screen = self.monitor.rect;
        let (fullscreen, maximized) = foreground::screen_state(&foreground::app_windows(screen), screen);
        presence(fullscreen, maximized, cfg)
    }

    fn on_foreground(&mut self) {
        let new = self.compute_presence();
        if new == self.presence {
            return;
        }
        let was_hidden = self.presence == Presence::Hidden;
        self.presence = new;
        if new == Presence::Hidden {
            self.collapse();
        } else if self.size != SizeClass::Expanded && !self.size.is_popup() {
            if was_hidden {
                self.kill_content_swap();
                self.content_shown = true;
                if let Err(e) = self.place(self.rest_size(), false) {
                    log::debug(&format!("presence place failed: {e}"));
                }
                self.redraw();
                let _ = self.visual.set_content_opacity(1.0);
                self.update_bars();
            } else {
                self.begin_closed_transition(self.rest_size());
            }
        }
        if new == Presence::Hidden || self.size != SizeClass::Collapsed {
            let _ = self.visual.set_bars(None);
        }
        self.apply_visibility();
    }

    /// Cursor poll: hover dwell opens the island; follows the cursor across
    /// monitors while closed; collapses if the cursor left without a leave event.
    fn on_poll(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        taskbar::on_cursor(pt.x, pt.y);
        if self.dragging.is_some() || self.pressed_in || self.picker.is_some() {
            return;
        }
        let inside = self.hot_zone().contains(pt.x, pt.y);
        let now = unsafe { GetTickCount64() };
        let delay = self.cfg.current.island.hover_delay_ms;
        if self.size == SizeClass::Expanded {
            self.dwell.update(inside, now, delay);
            if inside {
                self.held_until = None;
            }
            if !inside && !self.collapse_pending && !held_open(self.held_until, now) && !self.panels[self.active].holds_open() {
                self.schedule_collapse();
            }
            return;
        }
        let notif_popup = self.size == SizeClass::Popup && matches!(self.popups.peek(), Some(PopupKind::Notification { .. }));
        if notif_popup {
            overlay::set_click_through(self.hwnd(), !self.target_rect.contains(pt.x, pt.y));
        }
        if !notif_popup && self.dwell.update(inside, now, delay) {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_DWELL);
            }
            self.pick_first_tab();
            let ids: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
            self.active = tab_on_open(self.popups.current(now), &ids, self.active);
            self.expand();
            return;
        }
        unsafe {
            match (!notif_popup).then(|| self.dwell.remaining_ms(now, delay)).flatten() {
                Some(ms) => {
                    SetTimer(Some(self.hwnd()), TIMER_DWELL, ms.max(1), None);
                }
                None => {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_DWELL);
                }
            }
        }
        if !self.waiting.is_empty() {
            self.show_waiting();
        }
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        if follow && self.monitor_count > 1 && !inside {
            if let Some(m) = monitors::cursor_monitor() {
                if m.id != self.monitor.id {
                    self.refresh_monitor();
                    self.on_foreground();
                }
            }
        }
    }

    fn schedule_collapse(&mut self) {
        self.collapse_pending = true;
        let delay = self.cfg.current.island.collapse_delay_ms;
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_COLLAPSE, delay, None);
        }
    }

    fn open_settings(&self) {
        crate::settings::window::open(&self.dev);
        // For the card of the theme made from it.
        crate::wallpaper::colours::look(false, self.tx.clone());
    }

    fn run_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::OpenSettings => self.open_settings(),
            TrayCommand::TogglePause => self.set_paused(!self.paused),
            TrayCommand::Restart => unsafe {
                // Release the single-instance mutex so the new copy can start.
                let _ = CloseHandle(self.mutex);
                self.mutex = HANDLE::default();
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).spawn();
                }
                self.quit();
            },
            TrayCommand::Quit => self.quit(),
            TrayCommand::Update => self.install_update(),
            TrayCommand::ShowWindowsTaskbar => match crate::settings::edit::save_key("taskbar", "enabled", "false") {
                // Act at once; the config watcher's reload then finds nothing to change.
                Ok(cfg) => taskbar::sync(&cfg, &self.dev, &self.tx),
                Err(e) => {
                    log::debug(&format!("taskbar off failed: {e}"));
                    self.push_popup(PopupKind::Error(e));
                }
            },
        }
    }

    /// The setup takes over, and starts the new version.
    fn install_update(&mut self) {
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

    fn track_leave(&mut self) {
        if self.tracking_leave {
            return;
        }
        let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd(), dwHoverTime: 0 };
        self.tracking_leave = unsafe { TrackMouseEvent(&mut tme).is_ok() };
    }

    fn clear_hover_highlight(&mut self) {
        let _ = self.visual.set_highlight(None, 0.0, Rgba(0, 0, 0, 0));
    }

    fn update_hover_highlight(&mut self, lparam: LPARAM) {
        if !can_interact_with_panel(self.size, self.content_shown) {
            return;
        }
        let (x, y) = self.dip_from_lparam(lparam);
        let s = self.monitor.scale;
        let col = {
            let t = self.cfg.current.active_theme().text;
            Rgba(t.0, t.1, t.2, TAB_HOVER_ALPHA)
        };
        let hit = hit_test(&self.hits, x, y).and_then(|h| match h.action {
            Action::SelectTab(_) => Some((h.rect, TAB_HOVER_RADIUS)),
            Action::Update => Some((h.rect, h.rect.h / 2.0)),
            _ => None,
        });
        let px = hit.map(|(r, _)| RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s });
        let rad = hit.map_or(0.0, |(_, r)| r * s);
        let _ = self.visual.set_highlight(px, rad, col);
    }

    /// The area that counts as "on the island" right now.
    fn hot_zone(&self) -> RectI {
        if self.size == SizeClass::Expanded { hover_zone(self.target_rect, self.monitor.rect.top) } else { self.target_rect }
    }

    fn cursor_inside(&self) -> bool {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt).is_ok() && self.hot_zone().contains(pt.x, pt.y) }
    }

    /// Returns `Some` when the message was fully handled.
    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_APP_EVENT => {
                while let Ok(e) = self.rx.try_recv() {
                    self.on_event(e);
                }
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE => {
                // Transparency effects switched on/off: glass or dense tint.
                self.set_island_theme();
                if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize {
                    self.look_at_wallpaper(true);
                }
                None
            }
            WM_APP_SHOW => {
                self.set_paused(false);
                if wparam.0 == 1 {
                    self.open_settings();
                }
                Some(LRESULT(0))
            }
            WM_APP_ANIM_DONE => {
                if self.visual.is_current_anim(wparam.0) {
                    self.finish_shrink(true);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CONTENT => {
                self.kill_content_swap();
                if self.size != SizeClass::Expanded && !self.size.is_popup() {
                    self.finish_shrink(false);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SWITCH => {
                self.on_switch();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_DWELL => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_DWELL);
                }
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                if can_interact_with_panel(self.size, self.content_shown) {
                    self.redraw();
                    if !self.cursor_inside() && !self.collapse_pending && !held_open(self.held_until, Self::now_ms()) {
                        self.schedule_collapse();
                    }
                }
                None
            }
            WM_APP_FOREGROUND => {
                // Once more in a moment: some change after they have said so.
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SETTLE, SETTLE_MS, None);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                if !can_interact_with_panel(self.size, self.content_shown) {
                    return Some(LRESULT(0));
                }
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some(h) = hit_test(&self.hits, x, y).filter(|h| h.drag).cloned() {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.dragging = Some((h.rect, h.action.clone()));
                    self.drag_to(x, false);
                }
                self.press = hit_test(&self.hits, x, y).and_then(|h| drag_out(&h.action)).map(|a| (x, y, a));
                // Not into a tab that is leaving, or not shown yet.
                if self.dragging.is_none() && self.switch.is_none() && self.with_active(|p, ctx| p.on_press(x, y, ctx)) {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.pressed_in = true;
                    self.redraw();
                }
                self.touch = None;
                // A finger may swipe or scroll: it doesn't drag items out.
                if self.size == SizeClass::Expanded && self.dragging.is_none() && !self.pressed_in && touch::from_finger() {
                    self.press = None;
                    self.touch = Some(TouchDrag::new(x, y, y < TAB_ROW_HEIGHT));
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                }
                Some(LRESULT(0))
            }
            WM_CLIPBOARDUPDATE => {
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_CLIP, CLIP_SETTLE_MS, None);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_IDLE => {
                // The next minute (redrawing sets the timer again).
                if self.size == SizeClass::Idle && should_redraw_surface(self.content_shown, self.rest_changed()) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SETTLE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SETTLE);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_DAILY => {
                self.route_to_panels(&AppEvent::DailyWallpaper);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CLIP => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_CLIP);
                }
                self.route_to_panels(&AppEvent::ClipboardChanged);
                Some(LRESULT(0))
            }
            WM_CHAR if can_interact_with_panel(self.size, self.content_shown) => {
                let c = joined(&mut self.half_char, wparam.0 as u16);
                if c.is_some_and(|c| self.with_active(|p, ctx| p.on_char(c, ctx))) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_APP_PREVIEW => {
                if let (Some(p), Some(s)) = (&mut self.preview, Signal::from_id(wparam.0)) {
                    p.on_signal(s, lparam, &self.dev, self.cfg.current.active_theme());
                }
                Some(LRESULT(0))
            }
            WM_APP_PICKER => {
                if let Some(s) = picker::Signal::from_id(wparam.0) {
                    self.on_picker(s, lparam);
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // Alt+F4 while typing in the island.
                self.collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_KEYS => {
                self.update_hotkeys();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SHOT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SHOT);
                }
                self.take_shot(self.shot_whole);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_PREVIEW => {
                if let Some(p) = &mut self.preview {
                    p.on_timer();
                }
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                match Job::from_id(wparam.0) {
                    Some(Job::Search) if self.picker.is_none() => self.toggle_search(),
                    Some(Job::Screenshot) => self.take_shot(false),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN if can_interact_with_panel(self.size, self.content_shown) => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                if matches!(key, VK_PRIOR | VK_NEXT) && unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 {
                    let step = if key == VK_PRIOR { -1 } else { 1 };
                    let to = step_tab(self.shown_tab(), self.panels.len(), step);
                    self.select_tab(self.panels[to].id());
                    return Some(LRESULT(0));
                }
                if self.switch.is_none() && self.with_active(|p, ctx| p.on_key(key, ctx)) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // Alt let go after Alt+Space: no menu to go into.
            WM_SYSKEYUP | WM_SYSCHAR if self.size == SizeClass::Expanded => Some(LRESULT(0)),
            // Sideways (a tilted wheel, two fingers on a touchpad) goes from tab
            // to tab anywhere on the island: right is the next one.
            WM_MOUSEHWHEEL if self.size == SizeClass::Expanded => {
                self.turn_tabs(((wparam.0 >> 16) & 0xFFFF) as i16 as i32);
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL if self.size == SizeClass::Expanded => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                // The wheel tells where on the screen, everything else where in the window.
                let (sx, sy) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
                let s = self.monitor.scale;
                let (x, y) = ((sx - self.target_rect.left) as f32 / s, (sy - self.target_rect.top) as f32 / s);
                // Over the tabs it goes from tab to tab: down is the next one.
                if y < TAB_ROW_HEIGHT {
                    self.turn_tabs(-delta);
                    return Some(LRESULT(0));
                }
                if self.switch.is_some() || !self.content_shown {
                    return Some(LRESULT(0));
                }
                self.panels[self.active].on_hover(x, y);
                if self.panels[self.active].on_wheel(delta) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.touch.is_some() => {
                // A finger still down keeps the island open.
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                let (x, y) = self.dip_from_lparam(lparam);
                let notches = self.touch.as_mut().map_or(0, |t| t.move_to(x, y));
                if notches != 0 && y >= TAB_ROW_HEIGHT {
                    self.panels[self.active].on_hover(x, y);
                    if self.panels[self.active].on_wheel(notches) {
                        self.redraw();
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.press.is_some() => {
                if !can_interact_with_panel(self.size, self.content_shown) {
                    self.press = None;
                    return Some(LRESULT(0));
                }
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some((_, _, a)) = self.press.take_if(|(px, py, _)| (x - *px).hypot(y - *py) >= DRAG_START_DIP) {
                    self.panel_action(&a);
                }
                Some(LRESULT(0))
            }
            // Taken away (another window came up): no button-up follows.
            WM_CAPTURECHANGED => {
                self.dragging = None;
                self.press = None;
                self.pressed_in = false;
                self.dragging = None;
                self.press = None;
                // A finger kept the island open; with it gone, close as a
                // pointer that left would.
                if self.touch.take().is_some() && !self.cursor_inside() {
                    self.schedule_collapse();
                }
                None
            }
            WM_MOUSEMOVE if self.pressed_in => {
                if !can_interact_with_panel(self.size, self.content_shown) {
                    self.cancel_pointer_interaction();
                    return Some(LRESULT(0));
                }
                let (x, y) = self.dip_from_lparam(lparam);
                self.panels[self.active].on_press_move(x, y);
                self.redraw();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.dragging.is_some() => {
                if !can_interact_with_panel(self.size, self.content_shown) {
                    self.cancel_pointer_interaction();
                    return Some(LRESULT(0));
                }
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_to(x, false);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if self.size == SizeClass::Popup {
                    let (ix, iy) = self.island_px(lparam);
                    if ix < 0 || iy < 0 || ix >= self.target_rect.width() || iy >= self.target_rect.height() {
                        overlay::set_click_through(self.hwnd(), true);
                    }
                }
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.track_leave();
                self.update_hover_highlight(lparam);
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_leave = false;
                self.clear_hover_highlight();
                self.schedule_collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_COLLAPSE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.collapse_pending = false;
                if !self.cursor_inside() && !held_open(self.held_until, Self::now_ms()) && !self.panels[self.active].holds_open() {
                    self.collapse();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POLL => {
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POPUP => {
                self.show_current_popup();
                Some(LRESULT(0))
            }
            WM_INPUT => {
                if let Some(on) = sources::caps_lock_from_raw_input(lparam) {
                    self.on_event(AppEvent::CapsLock(on));
                }
                // DefWindowProc must still run for WM_INPUT cleanup.
                None
            }
            WM_POWERBROADCAST => {
                if let Some(b) = sources::brightness_from_broadcast(wparam, lparam) {
                    if self.brightness_primed {
                        self.on_event(AppEvent::Brightness(b));
                    }
                    self.brightness_primed = true;
                }
                Some(LRESULT(1))
            }
            WM_LBUTTONUP => {
                if let Some(t) = self.touch.take() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let (x, y) = self.dip_from_lparam(lparam);
                    let lift = t.lift(x, y);
                    match lift {
                        Lift::Tap => {}
                        Lift::NextTab => self.turn_tabs(WHEEL_NOTCH),
                        Lift::PreviousTab => self.turn_tabs(-WHEEL_NOTCH),
                        Lift::Close => self.collapse(),
                        Lift::Nothing => {}
                    }
                    // The finger held the close back; lifted off the island,
                    // it closes as a pointer that left would.
                    if !matches!(lift, Lift::Close) && !self.cursor_inside() {
                        self.schedule_collapse();
                    }
                    if t.moved() {
                        self.press = None;
                        return Some(LRESULT(0));
                    }
                }
                if self.dragging.is_some() {
                    // Finished before letting go: that runs WM_CAPTURECHANGED
                    // at once, which drops the drag.
                    let (x, _) = self.dip_from_lparam(lparam);
                    self.drag_to(x, true);
                    self.dragging = None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return Some(LRESULT(0));
                }
                self.press = None;
                if std::mem::take(&mut self.pressed_in) {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return Some(LRESULT(0));
                }
                let (x, y) = self.island_px(lparam);
                self.on_click(x, y);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TICK => {
                if can_interact_with_panel(self.size, self.content_shown) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_APP_TRAY => {
                let mouse = (lparam.0 as u32) & 0xFFFF;
                if mouse == WM_RBUTTONUP || mouse == WM_LBUTTONUP {
                    self.show_app_menu();
                }
                Some(LRESULT(0))
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.picker = None;
                self.refresh_monitor();
                self.on_foreground();
                taskbar::on_displays_changed();
                Some(LRESULT(0))
            }
            m if m == self.taskbar_created && m != 0 => {
                self.tray.readd();
                popup::osd::watch();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        taskbar::shutdown();
        tools::convert::end();
        foreground::stop();
        popup::osd::stop();
        if let Some(h) = self.brightness.take() {
            sources::unregister_brightness(h);
        }
        if !self.mutex.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.mutex);
            }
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

/// Loads config at startup; on error returns defaults plus the error.
pub fn load_startup_config() -> (Config, Option<config::ConfigError>) {
    match config::parse(&read_config_text()) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e)),
    }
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
    use super::*;
    use crate::config::Rgba;

    fn notice(aumid: &str) -> PopupKind {
        PopupKind::Notification { id: 1, app: "App".into(), title: "Hi".into(), body: String::new(), aumid: aumid.into() }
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
    fn a_click_on_a_tab_goes_there_and_another_click_changes_its_mind() {
        let going = |from, to| Some(Switch { from, to, gone_at: 0 });
        assert_eq!(pick(2, None, 2), Pick::Stay);
        assert_eq!(pick(2, None, 5), Pick::Go);
        // On the way from 2 to 5, before 2 has closed, and after.
        for active in [2, 5] {
            assert_eq!(pick(active, going(2, 5), 5), Pick::Stay, "{active}");
            assert_eq!(pick(active, going(2, 5), 7), Pick::Instead, "{active}");
        }
        assert_eq!(pick(2, going(2, 5), 2), Pick::Back, "2 is still open: it only comes back");
        assert_eq!(pick(5, going(2, 5), 2), Pick::Instead, "5 has opened: 2 opens again");
        // On the way to 7 instead, with 5 open already.
        assert_eq!(pick(5, going(2, 7), 5), Pick::Instead);
    }

    #[test]
    fn the_tab_row_and_what_a_tab_draws_meet_where_nothing_is() {
        let dev = crate::ui::painter::shot::device();
        let order = crate::panels::panel_order(&Config::default().panels);
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5] {
            let split = tab_split(scale);
            let w = (560.0 * scale) as u32;
            let mut area = RectF::default();
            let px = crate::ui::painter::shot::drawn(&dev, (w, (80.0 * scale) as u32), scale, (0, 0), Rgba(0, 0, 0, 0), |p| {
                area = draw_tabs(p, RectF { x: 12.0, y: 0.0, w: 536.0, h: 260.0 }, &order, order[0], &mut Vec::new());
            });
            let lowest = px.chunks_exact(4).enumerate().filter(|(_, c)| c[3] != 0).map(|(i, _)| i as u32 / w).max();
            assert!(lowest.is_some_and(|y| (y as f32) < split), "{scale}: tabs down to row {lowest:?}, split at {split}");
            // The first a tab draws (the wallpapers' head) is 4 DIP above its area.
            assert!((area.y - 4.0) * scale >= split, "{scale}: {area:?}, split at {split}");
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
        let notif = Action::Notif(NotifAction::Open(7));
        let tab_search = Action::SelectTab(PanelId::Search);
        let focus_search = Action::Search(SearchAction::Focus);
        let update = Action::Update;

        // Expanded & shown: panel clicks work, including Notifications panel items.
        assert_eq!(classify_click(SizeClass::Expanded, true, &tab_search), ClickTarget::Panel);
        assert_eq!(classify_click(SizeClass::Expanded, true, &focus_search), ClickTarget::Panel);
        assert_eq!(classify_click(SizeClass::Expanded, true, &update), ClickTarget::Panel);
        assert_eq!(classify_click(SizeClass::Expanded, true, &notif), ClickTarget::Panel);

        // Active notification popup: only NotifAction::Open triggers popup activation.
        assert_eq!(classify_click(SizeClass::Popup, true, &notif), ClickTarget::PopupNotif(7));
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
    #[ignore = "a picture for the README"]
    fn picture_closed() {
        let theme = crate::config::Theme::default();
        crate::ui::painter::shot::clear("closed", 160, 30, |p| draw_idle(p, RectF { x: 0.0, y: 0.0, w: 160.0, h: 30.0 }, &theme, None, None));
    }
}
