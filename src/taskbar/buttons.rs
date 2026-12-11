//! The app buttons: what a click does, the glass menus (right click on an
//! app or the dock, and "more"), the windows flyout, the Start menu's
//! window, and where a minimised window animates to.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_DOWN, VK_LWIN, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, KillTimer, SHELLHOOKINFO, SetTimer, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_CONTEXTMENU, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONUP, WM_TIMER,
};

use super::app_menu::{self, Profile, Recent};
use super::bar::{BarHit, ICON, TaskCell};
use super::cal_flyout::{self, CalFlyoutAction, CalState};
use super::flyout::{self, Flyout, FlyoutKind, MenuOf, RowHit};
use super::geometry;
use super::netwatch::NetIcon;
use super::pins::{self, PinTarget};
use super::power;
use super::quick::{QuickAction, QuickSeed, QuickState};
use super::start::{self, Keyed, StartAction, StartMenu};
use super::start_context::{self, Choice as StartContextChoice};
use super::tasks::{self, Group, TaskClick, TaskWindow, click_action};
use super::tray::host::Icon;
use super::{Host, NOTES, TIMER_FADE, WM_MOUSELEAVE, badges, point, winwatch};
use crate::config::{BarApps, BarHide, Rgba};
use crate::controls::system::{open, send_keys};
use crate::events::AppEvent;
use crate::layout::{RectF, RectI};
use crate::log;
use crate::net;
use crate::platform::shell::{icons::native_icon_px, shell_name};
use crate::panels::PanelId;
use crate::search;
use crate::settings::edit::{save_key, toml_array};
use crate::ui::painter::{Align, TextStyle};
use crate::window::tray::TrayCommand;
use crate::i18n::{tr, trf};

/// The least size of the icon drawn grown under the pointer (px).
const LARGE_PX: i32 = 48;
/// The windows flyout lists at most this many.
const MAX_ROWS: usize = 12;
/// Segoe Fluent Icons' close glyph.
const GLYPH_CLOSE: char = '\u{E8BB}';
/// "End task": a stop sign.
const GLYPH_END: char = '\u{E71A}';
const CLOSE_SIZE: f32 = 10.0;
const ROW_TEXT: f32 = 13.0;
const ROW_INDENT: f32 = 12.0;
/// A menu line's leading icon or glyph (DIP), and the gap after it.
const MENU_ICON: f32 = 16.0;
const MENU_GLYPH: f32 = 14.0;
const MENU_GAP: f32 = 10.0;
/// Segoe Fluent Icons for the menus.
const GLYPH_PIN: char = '\u{E718}';
const GLYPH_UNPIN: char = '\u{E77A}';
const GLYPH_SETTINGS: char = '\u{E713}';
const GLYPH_OPEN: char = '\u{E8A7}';
const GLYPH_TASKBAR: char = '\u{E75B}';
const GLYPH_TASKMGR: char = '\u{E9D9}';
const GLYPH_TERMINAL: char = '\u{E756}';
const GLYPH_FOLDER: char = '\u{E8B7}';
const GLYPH_APPS: char = '\u{E71D}';
const GLYPH_RUN: char = '\u{E751}';
const GLYPH_DESKTOP: char = '\u{E7F4}';
const GLYPH_WIFI: char = '\u{E701}';
const GLYPH_GLOBE: char = '\u{E774}';
const GLYPH_HELP: char = '\u{E897}';
const GLYPH_VOLUME: char = '\u{E767}';
const GLYPH_MUTE: char = '\u{E74F}';
const GLYPH_BATTERY: char = '\u{E83F}';
const GLYPH_CLOCK: char = '\u{E823}';
const TIMER_CALENDAR: usize = 9;
const TIMER_QUICK_REFRESH: usize = 14;
const TIMER_RECENT: usize = 15;
const GLYPH_RECENT: char = '\u{E81C}';
const GLYPH_BACK: char = '\u{E72B}';
const CALENDAR_TICK_MS: u32 = 1000;
const KEYS_RUN: &[u16] = &[VK_LWIN.0, b'R' as u16];
const KEYS_DESKTOP: &[u16] = &[VK_LWIN.0, b'D' as u16];

/// A line of an app's right-click menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskLine {
    Pin,
    Unpin,
    CloseOne,
    CloseAll,
    /// Ends the app's programs, as Windows' taskbar can.
    EndTask,
}

impl TaskLine {
    fn label(self) -> &'static str {
        match self {
            TaskLine::Pin => k!("Pin to taskbar"),
            TaskLine::Unpin => k!("Unpin from taskbar"),
            TaskLine::CloseOne => k!("Close window"),
            TaskLine::CloseAll => k!("Close all windows"),
            TaskLine::EndTask => k!("End task"),
        }
    }

    fn glyph(self) -> char {
        match self {
            TaskLine::Pin => GLYPH_PIN,
            TaskLine::Unpin => GLYPH_UNPIN,
            TaskLine::CloseOne | TaskLine::CloseAll => GLYPH_CLOSE,
            TaskLine::EndTask => GLYPH_END,
        }
    }
}

/// An app's menu: pin or unpin, and close what is open; with `end_task`
/// (Windows' own switch for it), end it too.
fn task_lines(pinned: bool, windows: usize, end_task: bool) -> Vec<TaskLine> {
    let pin = if pinned { TaskLine::Unpin } else { TaskLine::Pin };
    let mut v = match windows {
        0 => vec![pin],
        1 => vec![pin, TaskLine::CloseOne],
        _ => vec![pin, TaskLine::CloseAll],
    };
    if windows > 0 && end_task {
        v.push(TaskLine::EndTask);
    }
    v
}

/// Whether "End task" is on in Windows (Settings, System, Advanced or For
/// developers). Newer Windows keeps it a key deeper than older.
fn windows_offers_end_task() -> bool {
    use crate::controls::registry::read_number;
    use windows::core::w;
    let name = w!("TaskbarEndTask");
    let now = read_number(w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced\TaskbarDeveloperSettings"), name);
    now.or_else(|| read_number(w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"), name)) == Some(1)
}

/// The programs to end, each once, from the app's windows' (process id,
/// program path). Never PixelPerch (`own`), and never Explorer: that would
/// take the desktop and taskbar down; its windows are closed instead.
fn to_end(running: &[(u32, &str)], own: u32) -> Vec<u32> {
    let mut v: Vec<u32> = Vec::new();
    for &(pid, exe) in running {
        let explorer = exe.rsplit('\\').next().is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"));
        if pid != 0 && pid != own && !explorer && !v.contains(&pid) {
            v.push(pid);
        }
    }
    v
}

/// Ends a program the person asked to end. Fails quietly for ones running
/// as administrator.
fn end_program(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        match OpenProcess(PROCESS_TERMINATE, false, pid) {
            Ok(h) => {
                if let Err(e) = TerminateProcess(h, 1) {
                    log::debug(&format!("taskbar: end task failed: {e}"));
                }
                let _ = CloseHandle(h);
            }
            Err(e) => log::debug(&format!("taskbar: end task not allowed: {e}")),
        }
    }
}

/// Where to look for an app's icon, best first: its pin, its app id, its
/// program. For our own windows the program comes first: its embedded icon
/// is always current, unlike the package's logo.
fn icon_order(pin: Option<String>, entry: Option<String>, exe: &str, own_exe: &str) -> Vec<String> {
    let ours = !exe.is_empty() && exe.eq_ignore_ascii_case(own_exe);
    let mut v: Vec<String> = Vec::with_capacity(3);
    if ours {
        v.push(exe.to_string());
    }
    v.extend(pin);
    v.extend(entry);
    if !ours {
        v.push(exe.to_string());
    }
    v
}

/// What a menu line does. Apps are named by group key: the list may change
/// while the menu is up.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum MenuCmd {
    TogglePin(String),
    CloseAll(String),
    CloseWindow(String, isize),
    Launch(String),
    Browser(String, &'static str),
    Windows(String, RectI),
    Recent(String, String, RectI),
    TaskMenu(String, RectI),
    RecentItem(String),
    Status,
    EndTask(String),
    Open(String),
    Run(TrayCommand),
    SetAutohide(bool),
    /// Start this program (one already running then shows itself).
    Start(String),
    OpenTarget(&'static str),
    OpenTerminal,
    Keys(&'static [u16]),
    ToggleMute,
}

pub(super) struct MenuItem {
    label: String,
    glyph: Option<char>,
    icon: Option<ID2D1Bitmap1>,
    /// The app in front, in the "more" list.
    bold: bool,
    separator_before: bool,
    cmd: MenuCmd,
}

impl MenuItem {
    fn item(label: impl Into<String>, glyph: Option<char>, cmd: MenuCmd) -> Self {
        Self { label: label.into(), glyph, icon: None, bold: false, separator_before: false, cmd }
    }

    fn sep(mut self) -> Self {
        self.separator_before = true;
        self
    }
}

pub(super) fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// An open flyout and what it shows.
pub(super) struct OpenFlyout {
    pub flyout: Flyout,
    /// The bar it hangs from, and its anchor (screen px).
    pub bar: usize,
    pub anchor: RectI,
    /// A windows flyout's windows, one per row.
    pub rows: Vec<isize>,
    /// A menu's lines.
    pub items: Vec<MenuItem>,
    recent: Option<(std::sync::mpsc::Receiver<Vec<Recent>>, u64)>,
    pub hover: Option<RowHit>,
    /// Leave tracking is on.
    pub tracking: bool,
    /// The "^" flyout's icons, one per cell.
    pub tray: Vec<Icon>,
    /// Quick Settings flyout state.
    pub quick: Option<QuickState>,
    /// Calendar & Clock flyout state.
    pub cal: Option<CalState>,
    /// The Start menu.
    pub start: Option<StartMenu>,
}

impl OpenFlyout {
    /// A flyout with nothing of its own in it yet.
    fn plain(flyout: Flyout, bar: usize, anchor: RectI) -> OpenFlyout {
        OpenFlyout { flyout, bar, anchor, rows: Vec::new(), items: Vec::new(), recent: None, hover: None, tracking: false, tray: Vec::new(), quick: None, cal: None, start: None }
    }

    /// The "^" flyout with `tray`'s icons.
    pub fn tray(flyout: Flyout, bar: usize, anchor: RectI, tray: Vec<Icon>) -> OpenFlyout {
        OpenFlyout { tray, ..OpenFlyout::plain(flyout, bar, anchor) }
    }

    fn is_menu(&self) -> bool {
        matches!(self.flyout.kind, FlyoutKind::Menu(_))
    }

    fn is_overflow(&self) -> bool {
        self.flyout.kind == FlyoutKind::TrayOverflow
    }

    fn menu_layout(&self) -> (Vec<RectF>, Vec<f32>, (f32, f32)) {
        let seps: Vec<bool> = self.items.iter().map(|it| it.separator_before).collect();
        flyout::menu_layout(&seps)
    }

    /// What is under a point (DIP), and the part a hover lights up.
    fn hit(&self, x: f32, y: f32) -> Option<(RowHit, RectF)> {
        if self.is_overflow() {
            let cells = flyout::overflow_cells(self.tray.len());
            let i = flyout::menu_hit(&cells, x, y)?;
            return Some((RowHit::Open(i), cells[i]));
        }
        if self.is_menu() {
            let (rows, _, _) = self.menu_layout();
            let i = flyout::menu_hit(&rows, x, y)?;
            return (self.items[i].cmd != MenuCmd::Status).then_some((RowHit::Open(i), rows[i]));
        }
        let rows = flyout::row_rects(self.rows.len(), flyout::LIST_W);
        let h = flyout::row_hit(&rows, x, y)?;
        Some((h, flyout::hit_rect(&rows, h)?))
    }
}

impl Host {
    /// One button per app, for a bar at `scale`.
    pub(super) fn task_cells(&mut self, i: usize) -> Vec<TaskCell> {
        let scale = self.bars[i].monitor.scale;
        let px = native_icon_px(ICON, scale);
        let large_px = LARGE_PX.max(native_icon_px(ICON * 2.0, scale));
        let active = self.tasks.active();
        let groups = self.bar_groups(i);
        let mut out = Vec::with_capacity(groups.len());
        for g in &groups {
            let sources = self.icon_sources(g);
            let icon = if self.cfg.zoom {
                self.icons.get(&self.dev, &g.key, &sources, large_px).or_else(|| self.icons.get(&self.dev, &g.key, &sources, px))
            } else {
                self.icons.get(&self.dev, &g.key, &sources, px)
            };
            let unread = if self.cfg.badges { self.badges.count(&self.app_ids(g)) } else { 0 };
            out.push(TaskCell {
                icon,
                badge: badges::label(unread),
                running: !g.windows.is_empty(),
                grouped: g.windows.len() > 1,
                active: active.is_some_and(|a| g.windows.contains(&a)),
                flashing: g.flashing,
            });
        }
        out
    }

    /// Whether each dock shows only its own screen's windows.
    pub(super) fn apart(&self) -> bool {
        self.cfg.apps == BarApps::Screen && self.bars.len() > 1
    }

    /// The apps dock `i` shows, in order (a button's number is its index).
    pub(super) fn bar_groups(&self, i: usize) -> Vec<Group> {
        if !self.apart() {
            return self.tasks.groups().to_vec();
        }
        let id = &self.bars[i].monitor.id;
        // A window not placed yet shows everywhere rather than nowhere.
        tasks::on_screen(self.tasks.groups(), |w| self.screens.get(&w).is_none_or(|s| s == id))
    }

    /// The ids (lower case) an app's notifications can carry.
    pub(super) fn app_ids(&self, g: &Group) -> Vec<String> {
        let pin = self.pin_entry(g).and_then(|e| match pins::pin_target(&e) {
            PinTarget::App(id) => Some(id),
            PinTarget::Path(_) => None,
        });
        let windows = g.windows.iter().filter_map(|h| self.tasks.window(*h)?.aumid.clone());
        windows.chain(pin).chain([g.key.clone()]).map(|s| s.to_lowercase()).collect()
    }

    /// The app in front has shown what it had to say.
    pub(super) fn saw_active(&mut self) {
        let g = self.tasks.active().and_then(|a| self.tasks.group_of(a)).map(|k| self.tasks.groups()[k].clone());
        if let Some(g) = g {
            let ids = self.app_ids(&g);
            self.badges.saw(&ids);
        }
    }

    /// Win and a digit: app `n`, on the main dock.
    pub(super) fn on_number(&mut self, n: usize, new_window: bool) {
        let Some(i) = self.tray_bar() else { return };
        let Some(g) = self.bar_groups(i).get(n).cloned() else { return };
        self.close_peek();
        let active = winwatch::active_task(self.tasks.active(), |h| self.is_ours(h));
        match tasks::number_action(&g, active) {
            _ if new_window => self.launch_group(&g),
            TaskClick::Launch | TaskClick::Choose => self.launch_group(&g),
            TaskClick::Activate(h) => self.focus_with_card(h),
            TaskClick::Minimize(h) => self.minimize_with_card(h),
        }
    }

    fn pin_entry(&self, g: &Group) -> Option<String> {
        let slot = g.pin?;
        self.cfg.pinned.as_ref()?.get(slot).cloned()
    }

    pub(super) fn first_window(&self, g: &Group) -> Option<&TaskWindow> {
        g.windows.first().and_then(|h| self.tasks.window(*h))
    }

    /// Where an app's icon can come from, best first.
    fn icon_sources(&self, g: &Group) -> Vec<String> {
        let own = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        match self.first_window(g) {
            Some(w) => icon_order(self.pin_entry(g), Some(pins::entry_for_window(w)), &w.exe, &own),
            None => self.pin_entry(g).into_iter().collect(),
        }
    }

    /// What opens the app (and what pinning it saves): its pin, else its
    /// packaged app id, else its program.
    pub(super) fn launch_entry(&self, g: &Group) -> Option<String> {
        if let Some(e) = self.pin_entry(g) {
            return Some(e);
        }
        let w = self.first_window(g)?;
        match w.aumid.as_deref() {
            Some(id) if id.contains('!') => Some(pins::entry_for_window(w)),
            _ if !w.exe.is_empty() => Some(w.exe.clone()),
            _ => Some(pins::entry_for_window(w)).filter(|e| !e.is_empty()),
        }
    }

    /// The app's name as Start shows it, else its window's title, else its
    /// program's.
    fn group_name(&self, g: &Group) -> String {
        let shell = self
            .pin_entry(g)
            .into_iter()
            .chain(self.first_window(g).map(pins::entry_for_window))
            .filter(|e| matches!(pins::pin_target(e), PinTarget::App(_)) || e.to_lowercase().ends_with(".lnk"))
            .find_map(|e| shell_name(&e));
        shell
            .or_else(|| self.first_window(g).map(|w| w.title.clone()).filter(|t| !t.is_empty()))
            .or_else(|| self.pin_entry(g).and_then(|e| shell_name(&e)))
            .or_else(|| self.first_window(g).and_then(|w| std::path::Path::new(&w.exe).file_stem().map(|s| s.to_string_lossy().into_owned())))
            .unwrap_or_else(|| g.key.clone())
    }

    /// A left click on app `g` (anchor: its button on screen, for the
    /// windows flyout). With `shift`, starts a new window like Windows' taskbar.
    pub(super) fn click_task(&mut self, i: usize, g: usize, anchor: Option<RectI>, shift: bool) {
        let Some(group) = self.bar_groups(i).get(g).cloned() else {
            self.close_peek();
            return;
        };
        if shift {
            self.close_peek();
            return self.launch_group(&group);
        }
        let active = winwatch::active_task(self.tasks.active(), |h| self.is_ours(h));
        match click_action(&group, active) {
            TaskClick::Launch => {
                self.close_peek();
                self.launch_group(&group);
            }
            TaskClick::Activate(h) => {
                self.close_peek();
                self.focus_with_card(h);
            }
            TaskClick::Minimize(h) => {
                self.close_peek();
                if winwatch::is_minimized(h) {
                    self.focus_with_card(h);
                } else {
                    self.minimize_with_card(h);
                }
            }
            TaskClick::Choose => {
                if self.peek.as_ref().is_some_and(|p| p.bar == i && p.key == group.key) {
                    if let TaskClick::Activate(h) = tasks::number_action(&group, active) {
                        self.close_peek();
                        self.focus_with_card(h);
                    } else {
                        self.close_peek();
                    }
                } else {
                    self.close_peek();
                    if let Some(a) = anchor
                        && !(g < self.bars[i].shown_tasks() && self.show_peek(i, g))
                    {
                        self.toggle_windows_flyout(i, &group.key, a);
                    }
                }
            }
        }
    }

    /// Opens the app (a new window when it's running) without blocking the UI thread.
    pub(super) fn launch_group(&mut self, g: &Group) {
        let Some(e) = self.launch_entry(g) else { return };
        if let Some(i) =
            self.bars.iter().enumerate().find(|(i, b)| b.hiding.place() == super::hide::Place::Out && self.bar_groups(*i).iter().any(|shown| shown.key == g.key)).map(|(i, _)| i)
        {
            self.start_card(i, g, super::card::Action::Launch, Vec::new());
        }
        let fallback = self.first_window(g).map(|w| w.exe.clone()).filter(|exe| !exe.is_empty() && *exe != e);
        pins::launch_async(e, fallback);
    }

    pub(super) fn task_menu(&mut self, i: usize, g: usize) {
        let Some(group) = self.bar_groups(i).get(g).cloned() else { return };
        let Some(anchor) = self.bars[i].part_on_screen(BarHit::Task(g)) else { return };
        self.close_peek();
        self.tip.hide();
        self.task_menu_for(i, &group, anchor);
    }

    fn task_menu_for(&mut self, i: usize, group: &Group, anchor: RectI) {
        let key = group.key.clone();
        let px = native_icon_px(MENU_ICON, self.bars[i].monitor.scale);
        let icon = self.icons.get(&self.dev, &key, &self.icon_sources(group), px);
        let first = self.first_window(group);
        let pin = group.pin.and_then(|idx| self.tasks.pin_keys(idx));
        let id = first.and_then(|w| w.aumid.as_deref()).or_else(|| pin.and_then(|p| p.aumid.as_deref()));
        let exe = first.map(|w| w.exe.as_str()).filter(|s| !s.is_empty()).or_else(|| pin.and_then(|p| p.exe.as_deref()));
        let profile = exe.and_then(|exe| Profile::for_app(exe, id));
        let launchable = self.launch_entry(group).is_some();
        let mut items = Vec::new();
        if let Some((exe, actions)) = exe.zip(profile.and_then(Profile::browser_actions)) {
            for (label, args) in actions {
                items.push(MenuItem::item(tr(label), Some(GLYPH_OPEN), MenuCmd::Browser(exe.to_owned(), args)));
            }
        }
        if profile == Some(Profile::Explorer) {
            items.push(MenuItem::item(tr("Downloads"), Some(GLYPH_FOLDER), MenuCmd::OpenTarget("shell:Downloads")));
            items.push(MenuItem::item(tr("Documents"), Some(GLYPH_FOLDER), MenuCmd::OpenTarget("shell:Personal")));
        }
        if let Some(id) = id.filter(|id| pins::valid_app_id(id))
            && profile.and_then(Profile::browser_actions).is_none()
        {
            items.push(MenuItem::item(tr("Recent items"), Some(GLYPH_RECENT), MenuCmd::Recent(key.clone(), id.to_owned(), anchor)));
        }
        if group.windows.len() > 1 {
            items.push(MenuItem::item(tr("Show windows"), Some(GLYPH_APPS), MenuCmd::Windows(key.clone(), anchor)));
        }
        if launchable {
            let label = profile.map(|p| tr(p.name()).to_owned()).unwrap_or_else(|| self.group_name(group));
            items.push(MenuItem { label, glyph: icon.is_none().then_some(GLYPH_OPEN), icon, bold: true, separator_before: !items.is_empty(), cmd: MenuCmd::Launch(key.clone()) });
        }
        for line in task_lines(group.pin.is_some(), group.windows.len(), windows_offers_end_task()) {
            if !launchable && line == TaskLine::Pin {
                continue;
            }
            items.push(MenuItem::item(
                tr(line.label()),
                Some(line.glyph()),
                match line {
                    TaskLine::Pin | TaskLine::Unpin => MenuCmd::TogglePin(key.clone()),
                    TaskLine::CloseOne => MenuCmd::CloseWindow(key.clone(), group.windows[0]),
                    TaskLine::CloseAll => MenuCmd::CloseAll(key.clone()),
                    TaskLine::EndTask => MenuCmd::EndTask(key.clone()),
                },
            ));
        }
        self.toggle_menu(i, MenuOf::Task(key), items, Some(anchor));
    }

    fn recent_items(key: String, anchor: RectI, result: Option<Vec<Recent>>) -> Vec<MenuItem> {
        let back = MenuItem::item(tr("Back"), Some(GLYPH_BACK), MenuCmd::TaskMenu(key, anchor));
        let mut items = vec![back];
        match result {
            Some(rows) if !rows.is_empty() => {
                items.extend(rows.into_iter().enumerate().map(|(i, r)| {
                    let item = MenuItem::item(r.label, Some(GLYPH_FOLDER), MenuCmd::RecentItem(r.path));
                    if i == 0 { item.sep() } else { item }
                }));
            }
            other => {
                let label = if other.is_none() { tr("Loading recent items...") } else { tr("No recent items") };
                items.push(MenuItem::item(label, None, MenuCmd::Status).sep());
            }
        }
        items
    }

    fn open_recent(&mut self, i: usize, key: String, id: String, anchor: RectI) {
        let kind = FlyoutKind::Menu(MenuOf::Recent(key.clone()));
        if self.show_menu(i, kind, Self::recent_items(key.clone(), anchor, None), anchor)
            && let Some(f) = self.flyout.as_mut()
        {
            if unsafe { SetTimer(Some(f.flyout.hwnd), TIMER_RECENT, 60, None) } != 0 {
                f.recent = Some((app_menu::recent_async(id), now_ms().saturating_add(2000)));
            } else {
                f.items = Self::recent_items(key, anchor, Some(Vec::new()));
                self.redraw_menu();
            }
        }
    }

    fn redraw_menu(&self) {
        if let Some(f) = self.flyout.as_ref() {
            self.draw_menu(f);
        }
    }

    fn poll_recent(&mut self) {
        let Some(f) = self.flyout.as_mut() else { return };
        let FlyoutKind::Menu(MenuOf::Recent(key)) = &f.flyout.kind else { return };
        let Some((rx, deadline)) = &f.recent else { return };
        if unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } != f.flyout.hwnd {
            self.close_flyout();
            return;
        }
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) if now_ms() < *deadline => return,
            Err(_) => Vec::new(),
        };
        let (bar, anchor, key) = (f.bar, f.anchor, key.clone());
        if result.is_empty() {
            unsafe {
                let _ = KillTimer(Some(f.flyout.hwnd), TIMER_RECENT);
            }
            f.recent = None;
            f.items = Self::recent_items(key, anchor, Some(result));
            self.redraw_menu();
        } else {
            self.close_flyout();
            self.drop_faded();
            self.show_menu(bar, FlyoutKind::Menu(MenuOf::Recent(key.clone())), Self::recent_items(key, anchor, Some(result)), anchor);
        }
    }

    /// The apps that didn't fit, with their icons; picking one acts like a
    /// click on it.
    pub(super) fn more_menu(&mut self, i: usize) {
        let shown = self.bars[i].shown_tasks();
        let hidden: Vec<Group> = self.bar_groups(i).into_iter().skip(shown).collect();
        if hidden.is_empty() {
            return;
        }
        let px = native_icon_px(MENU_ICON, self.bars[i].monitor.scale);
        let active = self.tasks.active();
        let mut items = Vec::with_capacity(hidden.len());
        for g in &hidden {
            let sources = self.icon_sources(g);
            let icon = self.icons.get(&self.dev, &g.key, &sources, px);
            items.push(MenuItem {
                label: self.group_name(g),
                glyph: None,
                icon,
                bold: active.is_some_and(|a| g.windows.contains(&a)),
                separator_before: false,
                cmd: MenuCmd::Open(g.key.clone()),
            });
        }
        let anchor = self.bars[i].part_on_screen(BarHit::More);
        self.toggle_menu(i, MenuOf::More, items, anchor);
    }

    /// Right click on Start: Windows-like Win+X power user menu.
    pub(super) fn start_menu(&mut self, i: usize) {
        let items = vec![
            MenuItem::item("Terminal", Some(GLYPH_TERMINAL), MenuCmd::OpenTerminal),
            MenuItem::item("Task Manager", Some(GLYPH_TASKMGR), MenuCmd::OpenTarget("taskmgr.exe")),
            MenuItem::item("Settings", Some(GLYPH_SETTINGS), MenuCmd::OpenTarget("ms-settings:")),
            MenuItem::item("File Explorer", Some(GLYPH_FOLDER), MenuCmd::OpenTarget("explorer.exe")),
            MenuItem::item("Installed apps", Some(GLYPH_APPS), MenuCmd::OpenTarget("ms-settings:appsfeatures")).sep(),
            MenuItem::item("Run", Some(GLYPH_RUN), MenuCmd::Keys(KEYS_RUN)),
            MenuItem::item("Desktop", Some(GLYPH_DESKTOP), MenuCmd::Keys(KEYS_DESKTOP)).sep(),
            MenuItem::item(tr("Windows quick links (Win+X)"), Some(GLYPH_SETTINGS), MenuCmd::Keys(&super::WIN_X)),
        ];
        let anchor = self.bars[i].part_on_screen(BarHit::Start);
        self.toggle_menu(i, MenuOf::Start, items, anchor);
    }

    /// Right click on the Wi-Fi / Network icon.
    pub(super) fn wifi_menu(&mut self, i: usize) {
        let items = vec![
            MenuItem::item("Network & Internet settings", Some(GLYPH_GLOBE), MenuCmd::OpenTarget("ms-settings:network-status")),
            MenuItem::item("Wi-Fi settings", Some(GLYPH_WIFI), MenuCmd::OpenTarget("ms-settings:network-wifi")),
            MenuItem::item("Troubleshoot problems", Some(GLYPH_HELP), MenuCmd::OpenTarget("ms-settings:troubleshoot")),
            MenuItem::item("Taskbar settings", Some(GLYPH_SETTINGS), MenuCmd::Run(TrayCommand::OpenSettings)).sep(),
        ];
        let anchor = self.bars[i].part_on_screen(BarHit::Wifi);
        self.toggle_menu(i, MenuOf::Wifi, items, anchor);
    }

    /// Right click on the Sound / Volume icon.
    pub(super) fn volume_menu(&mut self, i: usize) {
        let muted = self.volume.is_some_and(|(_, m)| m);
        let mut items = Vec::new();
        if self.volume.is_some() {
            items.push(MenuItem::item(if muted { "Unmute" } else { "Mute" }, Some(if muted { GLYPH_VOLUME } else { GLYPH_MUTE }), MenuCmd::ToggleMute));
        }
        items.push(MenuItem::item("Open volume mixer", Some(GLYPH_VOLUME), MenuCmd::OpenTarget("ms-settings:apps-volume")));
        items.push(MenuItem::item("Sound settings", Some(GLYPH_SETTINGS), MenuCmd::OpenTarget("ms-settings:sound")));
        items.push(MenuItem::item("Taskbar settings", Some(GLYPH_TASKBAR), MenuCmd::Run(TrayCommand::OpenSettings)).sep());
        let anchor = self.bars[i].part_on_screen(BarHit::Volume);
        self.toggle_menu(i, MenuOf::Volume, items, anchor);
    }

    /// Right click on the Battery icon.
    pub(super) fn battery_menu(&mut self, i: usize) {
        let items = vec![
            MenuItem::item("Power & battery settings", Some(GLYPH_BATTERY), MenuCmd::OpenTarget("ms-settings:powersleep")),
            MenuItem::item("Taskbar settings", Some(GLYPH_SETTINGS), MenuCmd::Run(TrayCommand::OpenSettings)).sep(),
        ];
        let anchor = self.bars[i].part_on_screen(BarHit::Battery);
        self.toggle_menu(i, MenuOf::Battery, items, anchor);
    }

    /// Right click on the Clock.
    pub(super) fn clock_menu(&mut self, i: usize) {
        let mut items = vec![
            MenuItem::item("Adjust date and time", Some(GLYPH_CLOCK), MenuCmd::OpenTarget("ms-settings:dateandtime")),
            MenuItem::item("Notification settings", Some(GLYPH_SETTINGS), MenuCmd::OpenTarget("ms-settings:notifications")),
            MenuItem::item("Taskbar settings", Some(GLYPH_TASKBAR), MenuCmd::Run(TrayCommand::OpenSettings)).sep(),
        ];
        if super::enabled() {
            items.push(MenuItem::item(tr("Show Windows' taskbar"), Some(GLYPH_TASKBAR), MenuCmd::Run(TrayCommand::ShowWindowsTaskbar)));
        }
        let anchor = self.bars[i].part_on_screen(BarHit::Clock);
        self.toggle_menu(i, MenuOf::Clock, items, anchor);
    }

    /// Right click on the dock itself, at (`x`, `y`) in bar `i` (client px).
    pub(super) fn dock_menu(&mut self, i: usize, x: i32, y: i32) {
        let hides = self.cfg.hiding() != BarHide::Off;
        let mut items = vec![
            MenuItem::item("Task Manager", Some(GLYPH_TASKMGR), MenuCmd::OpenTarget("taskmgr.exe")),
            MenuItem::item("Show desktop", Some(GLYPH_DESKTOP), MenuCmd::Keys(KEYS_DESKTOP)),
            MenuItem::item(if hides { tr("Turn auto-hide off") } else { tr("Turn auto-hide on") }, Some(if hides { GLYPH_PIN } else { GLYPH_UNPIN }), MenuCmd::SetAutohide(!hides))
                .sep(),
            MenuItem::item("Taskbar settings", Some(GLYPH_SETTINGS), MenuCmd::Run(TrayCommand::OpenSettings)),
        ];
        if super::enabled() {
            items.push(MenuItem::item(tr("Show Windows' taskbar"), Some(GLYPH_TASKBAR), MenuCmd::Run(TrayCommand::ShowWindowsTaskbar)));
        }
        let b = &self.bars[i];
        let anchor = geometry::pointer_anchor(b.rect, b.rect.left + x, b.rect.top + y, b.side.is_vertical());
        self.toggle_menu(i, MenuOf::Dock, items, Some(anchor));
    }

    /// Right click on a tray icon whose app can't be reached for its own menu.
    pub(super) fn silent_menu(&mut self, i: usize, icon: &Icon, anchor: Option<RectI>) {
        let open = MenuItem::item(tr("Open"), Some(GLYPH_OPEN), MenuCmd::Start(icon.exe.clone()));
        self.toggle_menu(i, MenuOf::Tray(icon.id), vec![open], anchor);
    }

    /// Opens a glass menu beside `anchor`, or closes it when it's already
    /// open (or only just closed).
    fn toggle_menu(&mut self, i: usize, of: MenuOf, items: Vec<MenuItem>, anchor: Option<RectI>) {
        let Some(anchor) = anchor else { return };
        let kind = FlyoutKind::Menu(of);
        if self.flyout.as_ref().is_some_and(|f| f.flyout.kind == kind) {
            self.close_flyout();
            return;
        }
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if !flyout::should_reopen(last, &kind, now_ms()) {
            return;
        }
        self.show_menu(i, kind, items, anchor);
    }

    fn show_menu(&mut self, i: usize, kind: FlyoutKind, items: Vec<MenuItem>, anchor: RectI) -> bool {
        if items.is_empty() {
            return false;
        }
        let seps: Vec<bool> = items.iter().map(|it| it.separator_before).collect();
        let (_, _, size) = flyout::menu_layout(&seps);
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &self.bars[i].monitor, self.side, size) {
            Ok(f) => {
                let open = OpenFlyout { items, ..OpenFlyout::plain(f, i, anchor) };
                self.draw_menu(&open);
                open.flyout.show();
                self.replace_flyout(open);
                true
            }
            Err(e) => {
                log::debug(&format!("taskbar menu failed: {e}"));
                false
            }
        }
    }

    /// Opens the Quick Settings flyout anchored to `part` (Wi-Fi, Volume, Battery).
    pub(super) fn toggle_quick_settings(&mut self, i: usize, part: BarHit) {
        let kind = FlyoutKind::QuickSettings;
        if self.flyout.as_ref().is_some_and(|f| f.flyout.kind == kind) {
            self.close_flyout();
            self.last_close = None;
            return;
        }
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if !flyout::should_reopen(last, &kind, now_ms()) {
            return;
        }
        let Some(anchor) = self.bars[i].quick_on_screen().or_else(|| self.bars[i].part_on_screen(part)) else { return };
        self.tip.hide();
        let (wifi, wifi_name) = match &self.net_status.icon {
            NetIcon::Wifi(_) => (Some(true), Some(self.net_status.label.clone())),
            NetIcon::Airplane => (Some(false), None),
            _ => (None, None),
        };
        let seed = QuickSeed { volume: self.volume, mic_muted: self.mic, wifi, wifi_name, battery: self.battery, brightness: self.quick_brightness };
        let mut quick = QuickState::open(self.tx.clone(), seed);
        let size = quick.size_dip();
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &self.bars[i].monitor, self.side, size) {
            Ok(f) => {
                if let Err(e) = f.draw(&self.dev, &self.text, &self.theme, |p| quick.draw(p)) {
                    log::debug(&format!("taskbar quick initial draw failed: {e}"));
                    self.tx.send(AppEvent::OpenControls);
                    return;
                }
                let hwnd = f.hwnd;
                let open = OpenFlyout { quick: Some(quick), ..OpenFlyout::plain(f, i, anchor) };
                self.replace_flyout(open);
                if let Some(f) = self.flyout.as_mut() {
                    f.flyout.show();
                    // Let the compositor present the panel before querying devices.
                    if unsafe { SetTimer(Some(hwnd), TIMER_QUICK_REFRESH, 1, None) } == 0
                        && let Some(q) = f.quick.as_mut()
                    {
                        q.start_refresh();
                    }
                }
            }
            Err(e) => {
                log::debug(&format!("taskbar quick settings failed: {e}"));
                self.tx.send(AppEvent::OpenControls);
            }
        }
    }

    /// Opens the Calendar & Clock flyout anchored to the dock's clock.
    pub(super) fn toggle_calendar(&mut self, i: usize) {
        let kind = FlyoutKind::Calendar;
        if self.flyout.as_ref().is_some_and(|f| f.flyout.kind == kind) {
            self.close_flyout();
            return;
        }
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if !flyout::should_reopen(last, &kind, now_ms()) {
            return;
        }
        let Some(anchor) = self.bars[i].part_on_screen(BarHit::Clock) else { return };
        self.tip.hide();
        let notes = NOTES.with_borrow(|n| n.clone());
        let mut cal = CalState::open(notes);
        let size = (cal_flyout::WIDTH, cal_flyout::HEIGHT);
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &self.bars[i].monitor, self.side, size) {
            Ok(f) => {
                let _ = f.draw(&self.dev, &self.text, &self.theme, |p| cal.draw(p));
                unsafe {
                    SetTimer(Some(f.hwnd), TIMER_CALENDAR, CALENDAR_TICK_MS, None);
                }
                f.show();
                let open = OpenFlyout { cal: Some(cal), ..OpenFlyout::plain(f, i, anchor) };
                self.replace_flyout(open);
            }
            Err(e) => log::debug(&format!("taskbar calendar flyout failed: {e}")),
        }
    }

    /// Opens our own Start menu over dock `i`'s Start button, or closes it.
    /// Windows' own opens when ours can't.
    pub(super) fn toggle_start(&mut self, i: usize) {
        self.cancel_pending_start();
        let kind = FlyoutKind::Start;
        if self.flyout.as_ref().is_some_and(|f| f.flyout.kind == kind) {
            self.close_flyout();
            return;
        }
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if !flyout::should_reopen(last, &kind, now_ms()) {
            return;
        }
        let Some(anchor) = self.bars[i].part_on_screen(BarHit::Start) else { return windows_start() };
        self.tip.hide();
        self.close_peek();
        let mon = self.bars[i].monitor.clone();
        self.catalog.on_open(&self.tx, mon.scale);
        let mut menu = StartMenu::new(start::height_for(mon.rect.height() as f32 / mon.scale, !self.side.is_vertical()));
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &mon, self.side, menu.size()) {
            Ok(f) => {
                let cat = &mut self.catalog;
                let _ = f.draw(&self.dev, &self.text, &self.theme, |p| menu.draw(p, cat));
                f.show();
                // What is typed from now on comes here.
                menu.field.focus(f.hwnd);
                self.replace_flyout(OpenFlyout { start: Some(menu), ..OpenFlyout::plain(f, i, anchor) });
                self.draw_start();
                self.redraw(i);
            }
            Err(e) => {
                log::debug(&format!("taskbar start menu failed: {e}"));
                windows_start();
            }
        }
    }

    pub(super) fn draw_start(&mut self) {
        let Some(f) = self.flyout.as_mut() else { return };
        let Some(m) = f.start.as_mut() else { return };
        let cat = &mut self.catalog;
        if let Err(e) = f.flyout.draw(&self.dev, &self.text, &self.theme, |p| m.draw(p, cat)) {
            log::debug(&format!("taskbar start menu draw failed: {e}"));
        }
    }

    /// Lights up what is under the pointer at (`px`, `py`), client px.
    fn hover_start(&mut self, px: i32, py: i32) {
        let Some(f) = self.flyout.as_mut() else { return };
        let Some(m) = f.start.as_mut() else { return };
        let (x, y) = f.flyout.to_dip(px, py);
        if !f.tracking {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: f.flyout.hwnd, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut t);
            }
            f.tracking = true;
        }
        f.flyout.show_hover(m.hit_at(x, y).and_then(|h| h.hover), &self.theme);
        if m.point_power(x, y) {
            self.draw_start();
        }
    }

    /// The same where the pointer is now: what is under it changed.
    fn hover_start_again(&mut self, hwnd: HWND) {
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err() || !ScreenToClient(hwnd, &mut pt).as_bool() {
                return;
            }
        }
        self.hover_start(pt.x, pt.y);
    }

    /// Does what was clicked or chosen in the Start menu.
    fn run_start(&mut self, a: StartAction) {
        let hwnd = self.flyout.as_ref().map(|f| f.flyout.hwnd);
        match a {
            StartAction::Focus => {}
            StartAction::AllApps => {
                if let Some(m) = self.flyout.as_mut().and_then(|o| o.start.as_mut()) {
                    m.show_all_apps(&self.catalog);
                }
                self.draw_start();
                if let Some(h) = hwnd {
                    self.hover_start_again(h);
                }
            }
            StartAction::Open(f) => {
                // Opened while the menu still has the focus: what opens may
                // come to the front.
                if search::open(&f.target) {
                    self.catalog.opened(&f);
                    self.close_flyout();
                } else {
                    if let Some(m) = self.flyout.as_mut().and_then(|o| o.start.as_mut()) {
                        m.could_not_open(&f, &self.catalog);
                    }
                    self.draw_start();
                }
            }
            StartAction::Settings => {
                open("ms-settings:");
                self.close_flyout();
            }
            StartAction::Explorer => {
                open("explorer.exe");
                self.close_flyout();
            }
            StartAction::ClearRecent => {
                self.catalog.clear_recent();
                if let Some(m) = self.flyout.as_mut().and_then(|o| o.start.as_mut()) {
                    m.on_apps(&self.catalog);
                }
                self.draw_start();
                if let Some(h) = hwnd {
                    self.hover_start_again(h);
                }
            }
            StartAction::Power | StartAction::Dismiss => {
                if let Some(m) = self.flyout.as_mut().and_then(|o| o.start.as_mut()) {
                    if a == StartAction::Power {
                        m.toggle_power();
                    } else {
                        m.dismiss();
                    }
                }
                self.draw_start();
                if let Some(h) = hwnd {
                    self.hover_start_again(h);
                }
            }
            StartAction::Do(p) => {
                self.close_flyout();
                // Sleep returns only on waking: not on this thread.
                net::spawn("power", move || power::run(p));
            }
        }
    }

    fn start_context_menu(&mut self, hwnd: HWND, pointer: Option<(i32, i32)>) -> Option<()> {
        let f = self.flyout.as_mut()?;
        let dip = pointer.map(|(x, y)| f.flyout.to_dip(x, y));
        let (app, hit) = f.start.as_mut()?.context_app(dip, &self.catalog)?;
        let search::Target::App(id) = &app.target else { return None };
        let scale = self.bars.get(f.bar)?.monitor.scale;
        let (x, y) = pointer.unwrap_or_else(|| (((hit.x + hit.w / 2.0) * scale).round() as i32, ((hit.y + hit.h) * scale).round() as i32));
        let mut at = POINT { x, y };
        if !unsafe { ClientToScreen(hwnd, &mut at) }.as_bool() {
            return None;
        }
        let entry = format!(r"shell:AppsFolder\{id}");
        let exe = (!id.contains('!')).then(|| pins::program_of_app(id)).flatten();
        let candidate = self.cfg.pinned.as_ref().and_then(|list| {
            list.iter().enumerate().find_map(|(i, pin)| {
                let keys = self.tasks.pin_keys(i)?;
                let identical = pin.eq_ignore_ascii_case(&entry) || keys.aumid.as_ref().is_some_and(|a| a.eq_ignore_ascii_case(id));
                let same_exe = keys.aumid.is_none() && exe.as_ref().zip(keys.exe.as_ref()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
                (identical || same_exe).then_some(i)
            })
        });
        match start_context::show(hwnd, at, id, candidate.is_some()) {
            StartContextChoice::Open => self.run_start(StartAction::Open(app)),
            StartContextChoice::DockPin => {
                let list = self.cfg.pinned.clone().unwrap_or_default();
                let new = candidate.map_or_else(|| pins::pinned_with(&list, &entry), |i| pins::pinned_without(&list, i));
                self.set_pinned(new);
                self.hover_start_again(hwnd);
            }
            StartContextChoice::Native => self.close_flyout(),
            StartContextChoice::Dismissed => self.hover_start_again(hwnd),
        }
        Some(())
    }

    fn on_start_flyout(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let hwnd = self.flyout.as_ref()?.flyout.hwnd;
        match msg {
            WM_MOUSEMOVE => {
                let (px, py) = point(lp);
                self.hover_start(px, py);
            }
            WM_MOUSELEAVE => {
                let f = self.flyout.as_mut()?;
                f.tracking = false;
                f.flyout.show_hover(None, &self.theme);
                if f.start.as_mut()?.point_power(-1.0, -1.0) {
                    self.draw_start();
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let f = self.flyout.as_mut()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                f.start.as_mut()?.press(x, y);
            }
            WM_LBUTTONUP => {
                let f = self.flyout.as_mut()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                if let Some(a) = f.start.as_mut()?.release(x, y) {
                    self.run_start(a);
                }
            }
            WM_CAPTURECHANGED => self.flyout.as_mut()?.start.as_mut()?.cancel_press(),
            WM_RBUTTONUP => {
                self.start_context_menu(hwnd, Some(point(lp)));
            }
            WM_CONTEXTMENU if lp.0 == -1 => {
                self.start_context_menu(hwnd, None);
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as i32;
                let (sx, sy) = point(lp);
                let mut pt = POINT { x: sx, y: sy };
                if unsafe { ScreenToClient(hwnd, &mut pt) }.as_bool() {
                    let f = self.flyout.as_mut()?;
                    let (x, y) = f.flyout.to_dip(pt.x, pt.y);
                    let m = f.start.as_mut()?;
                    m.cancel_press();
                    if m.wants_wheel(x, y) && m.on_wheel(delta, &self.catalog) {
                        self.draw_start();
                        self.hover_start_again(hwnd);
                    }
                }
            }
            WM_KEYDOWN => match self.flyout.as_mut()?.start.as_mut()?.on_key(VIRTUAL_KEY(wp.0 as u16), &self.catalog) {
                Keyed::Ignored => return None,
                Keyed::Redraw => self.draw_start(),
                Keyed::Run(a) => self.run_start(a),
                Keyed::Close => self.close_flyout(),
            },
            WM_CHAR => {
                let c = char::from_u32(wp.0 as u32)?;
                if self.flyout.as_mut()?.start.as_mut()?.type_char(c, &self.catalog) {
                    self.draw_start();
                    self.hover_start_again(hwnd);
                }
            }
            WM_CLOSE => self.close_flyout(),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    /// News for the Start menu: the apps, their icons, files.
    pub(super) fn on_start_news(&mut self, news: search::News) {
        let menu = self.flyout.as_mut().and_then(|f| f.start.as_mut());
        let open = menu.is_some();
        let redraw = match news {
            search::News::Files { asked, paths } => menu.is_some_and(|m| m.on_files(asked, paths, &self.catalog)),
            search::News::Apps(_) => {
                let changed = self.catalog.on_news(&self.dev, news);
                match self.flyout.as_mut().and_then(|f| f.start.as_mut()) {
                    Some(m) if changed => m.on_apps(&self.catalog),
                    Some(_) => {}
                    // Read ahead: nothing more is asked until it opens.
                    None => self.catalog.on_close(),
                }
                changed
            }
            // Asked for a menu since closed: asked again when it opens.
            search::News::Icon { .. } if !open => false,
            search::News::Icon { .. } => self.catalog.on_news(&self.dev, news),
        };
        if redraw && open {
            self.draw_start();
        }
    }

    pub(super) fn draw_quick(&mut self) {
        let Some(f) = self.flyout.as_mut() else { return };
        let Some(q) = f.quick.as_mut() else { return };
        if let Err(e) = f.flyout.draw(&self.dev, &self.text, &self.theme, |p| q.draw(p)) {
            q.hits.clear();
            q.reset_pointer();
            log::debug(&format!("taskbar quick settings draw failed: {e}"));
        }
    }

    pub(super) fn draw_calendar(&mut self) {
        let Some(f) = self.flyout.as_mut() else { return };
        let Some(c) = f.cal.as_mut() else { return };
        if let Err(e) = f.flyout.draw(&self.dev, &self.text, &self.theme, |p| c.draw(p)) {
            log::debug(&format!("taskbar calendar draw failed: {e}"));
        }
    }

    fn draw_menu(&self, f: &OpenFlyout) {
        let (rows, seps, _) = f.menu_layout();
        let theme = &self.theme;
        let sep_col = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, 0x38);
        let res = f.flyout.draw(&self.dev, &self.text, theme, |p| {
            for &sy in &seps {
                p.round_rect(RectF { x: flyout::PAD + 6.0, y: sy - 0.5, w: flyout::MENU_W - 2.0 * (flyout::PAD + 6.0), h: 1.0 }, 0.5, sep_col);
            }
            for (r, it) in rows.iter().zip(&f.items) {
                let lead = RectF { x: r.x + ROW_INDENT, y: r.y + (r.h - MENU_ICON) / 2.0, w: MENU_ICON, h: MENU_ICON };
                if let Some(bmp) = &it.icon {
                    p.crisp_image(bmp, lead);
                } else if let Some(g) = it.glyph {
                    p.icon(g, lead, MENU_GLYPH, theme.text);
                }
                let st = TextStyle {
                    size: ROW_TEXT,
                    weight: if it.bold { 600 } else { 400 },
                    color: if it.cmd == MenuCmd::Status { theme.subtext } else { theme.text },
                    align: Align::Left,
                    ..TextStyle::default()
                };
                let tx = lead.x + MENU_ICON + MENU_GAP;
                p.text(&it.label, RectF { x: tx, w: r.x + r.w - tx - ROW_INDENT, ..*r }, &st);
            }
        });
        if let Err(e) = res {
            log::debug(&format!("taskbar menu draw failed: {e}"));
        }
    }

    /// Saves one of the dock's settings; the change arrives with the config.
    pub(super) fn save(&self, key: &str, value: &str) {
        if let Err(e) = save_key("taskbar", key, value) {
            log::debug(&format!("taskbar: {e}"));
        }
    }

    pub(super) fn close_task(&mut self, hwnd: isize) {
        if self.close_pending(&[hwnd]) {
            return;
        }
        self.card_for_window(hwnd, super::card::Action::Close, vec![hwnd]);
        winwatch::close(hwnd);
        self.look_again();
    }

    /// Does what a menu line says.
    fn run_menu(&mut self, i: usize, cmd: MenuCmd) {
        let groups = self.bar_groups(i);
        let find = |key: &str| groups.iter().position(|g| g.key == key);
        match cmd {
            MenuCmd::TogglePin(key) => {
                if let Some(g) = find(&key) {
                    self.toggle_pin(&groups[g]);
                }
            }
            MenuCmd::CloseWindow(key, hwnd) => {
                if find(&key).is_some_and(|g| groups[g].windows.contains(&hwnd)) {
                    self.close_task(hwnd);
                }
            }
            MenuCmd::CloseAll(key) => {
                if let Some(g) = find(&key) {
                    let windows: Vec<_> = groups[g].windows.iter().copied().filter(|h| !self.close_pending(&[*h])).collect();
                    if windows.is_empty() {
                        return;
                    }
                    self.start_card(i, &groups[g], super::card::Action::Close, windows.clone());
                    windows.iter().for_each(|w| winwatch::close(*w));
                    self.look_again();
                }
            }
            MenuCmd::Launch(key) => {
                if let Some(g) = find(&key) {
                    self.launch_group(&groups[g]);
                }
            }
            MenuCmd::Browser(exe, args) => app_menu::launch_browser(exe, args),
            MenuCmd::Windows(key, anchor) => self.toggle_windows_flyout(i, &key, anchor),
            MenuCmd::TaskMenu(key, anchor) => {
                if let Some(g) = find(&key) {
                    self.task_menu_for(i, &groups[g], anchor);
                }
            }
            MenuCmd::Recent(key, id, anchor) => self.open_recent(i, key, id, anchor),
            MenuCmd::RecentItem(path) => pins::launch_async(path, None),
            MenuCmd::Status => {}
            MenuCmd::EndTask(key) => {
                if let Some(g) = find(&key) {
                    self.end_task(&groups[g]);
                    self.sweep_tray_soon(self.bars[i].hwnd);
                }
            }
            MenuCmd::Open(key) => {
                if let Some(g) = find(&key) {
                    let anchor = self.bars[i].part_on_screen(BarHit::More);
                    self.click_task(i, g, anchor, false);
                }
            }
            MenuCmd::Run(c) => self.tx.send(AppEvent::Run(c)),
            MenuCmd::Start(exe) => open(&exe),
            MenuCmd::SetAutohide(on) => self.save("autohide", if on { "true" } else { "false" }),
            MenuCmd::OpenTarget(url) => open(url),
            MenuCmd::OpenTerminal => open_terminal(),
            MenuCmd::Keys(keys) => send_keys(keys),
            MenuCmd::ToggleMute => self.toggle_mute(),
        }
    }

    /// Ends the app's programs; Explorer's windows are only closed.
    fn end_task(&self, g: &Group) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Threading::GetCurrentProcessId;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
        let running: Vec<(u32, &str, isize)> = g
            .windows
            .iter()
            .map(|&h| {
                let mut pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(HWND(h as *mut _), Some(&mut pid));
                }
                (pid, self.tasks.window(h).map_or("", |w| w.exe.as_str()), h)
            })
            .collect();
        let pids: Vec<(u32, &str)> = running.iter().map(|&(p, e, _)| (p, e)).collect();
        let ending = to_end(&pids, unsafe { GetCurrentProcessId() });
        for &(pid, _, h) in &running {
            if !ending.contains(&pid) {
                winwatch::close(h);
            }
        }
        ending.into_iter().for_each(end_program);
    }

    fn toggle_pin(&mut self, g: &Group) {
        let list = self.cfg.pinned.clone().unwrap_or_default();
        let new = match g.pin {
            Some(slot) => pins::pinned_without(&list, slot),
            None => match self.launch_entry(g) {
                Some(e) => pins::pinned_with(&list, &e),
                None => return,
            },
        };
        self.set_pinned(new);
    }

    /// Saves the pins and shows them at once (the config reload that
    /// follows then changes nothing).
    pub(super) fn set_pinned(&mut self, list: Vec<String>) {
        if let Err(e) = save_key("taskbar", "pinned", &toml_array(&list)) {
            log::debug(&format!("taskbar: {e}"));
            return;
        }
        self.cfg.pinned = Some(list);
        self.load_pins();
        self.redraw_all();
    }

    fn group_windows(&self, key: &str) -> Vec<isize> {
        self.tasks.groups().iter().find(|g| g.key == key).map(|g| g.windows.iter().take(MAX_ROWS).copied().collect()).unwrap_or_default()
    }

    /// A click on an app with several windows: opens its list, or closes it
    /// when it's already open (or only just closed).
    fn toggle_windows_flyout(&mut self, i: usize, key: &str, anchor: RectI) {
        let kind = FlyoutKind::Windows(key.to_string());
        if self.flyout.as_ref().is_some_and(|f| f.flyout.kind == kind) {
            self.close_flyout();
            return;
        }
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if flyout::should_reopen(last, &kind, now_ms()) {
            self.show_windows_flyout(i, key, anchor);
        }
    }

    /// Opens (or replaces) the windows list of app `key`.
    fn show_windows_flyout(&mut self, i: usize, key: &str, anchor: RectI) {
        let rows = self.group_windows(key);
        if rows.is_empty() {
            self.close_flyout();
            return;
        }
        let size = (flyout::LIST_W, flyout::list_height(rows.len()));
        let kind = FlyoutKind::Windows(key.to_string());
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &self.bars[i].monitor, self.side, size) {
            Ok(f) => {
                let open = OpenFlyout { rows, ..OpenFlyout::plain(f, i, anchor) };
                self.draw_windows_flyout(&open);
                open.flyout.show();
                self.replace_flyout(open);
            }
            Err(e) => log::debug(&format!("taskbar flyout failed: {e}")),
        }
    }

    fn draw_windows_flyout(&self, f: &OpenFlyout) {
        let rows = flyout::row_rects(f.rows.len(), flyout::LIST_W);
        let active = self.tasks.active();
        let items: Vec<(String, bool)> = f.rows.iter().map(|h| (self.tasks.window(*h).map(|w| w.title.clone()).unwrap_or_default(), Some(*h) == active)).collect();
        let theme = &self.theme;
        let res = f.flyout.draw(&self.dev, &self.text, theme, |p| {
            for (r, (title, front)) in rows.iter().zip(&items) {
                let st = TextStyle { size: ROW_TEXT, weight: if *front { 600 } else { 400 }, color: theme.text, align: Align::Left, ..TextStyle::default() };
                let text = RectF { x: r.x + ROW_INDENT, w: r.w - ROW_INDENT - flyout::CLOSE_W, ..*r };
                p.text(if title.is_empty() { tr("Untitled window") } else { title }, text, &st);
                let close = RectF { x: r.x + r.w - flyout::CLOSE_W, w: flyout::CLOSE_W, ..*r };
                p.icon(GLYPH_CLOSE, close, CLOSE_SIZE, theme.subtext);
            }
        });
        if let Err(e) = res {
            log::debug(&format!("taskbar flyout draw failed: {e}"));
        }
    }

    /// The tip of app button `g`: its window's title, or how many it has.
    pub(super) fn task_tip(&self, i: usize, g: usize) -> String {
        let Some(group) = self.bar_groups(i).get(g).cloned() else { return String::new() };
        let name = self.group_name(&group);
        match group.windows.as_slice() {
            [] => name,
            [one] => self.tasks.window(*one).map(|w| w.title.clone()).filter(|t| !t.is_empty()).unwrap_or(name),
            many => trf("{} — {} windows", &[&name, &many.len()]),
        }
    }

    /// Keeps an open windows list in step with the app's windows.
    pub(super) fn refresh_flyout(&mut self) {
        let Some(f) = &self.flyout else { return };
        let FlyoutKind::Windows(key) = &f.flyout.kind else { return };
        let rows = self.group_windows(key);
        if rows == f.rows {
            self.draw_windows_flyout(f);
        } else if rows.len() < 2 {
            // Nothing left to choose between.
            self.close_flyout();
        } else {
            let (i, anchor, key) = (f.bar, f.anchor, key.clone());
            self.show_windows_flyout(i, &key, anchor);
        }
    }

    /// Puts `open` up in place of any flyout showing (which fades away).
    pub(super) fn replace_flyout(&mut self, open: OpenFlyout) {
        let opening_quick = open.quick.is_some();
        if opening_quick {
            self.drop_faded();
        }
        if let Some(mut old) = self.flyout.replace(open) {
            if old.recent.take().is_some() {
                unsafe {
                    let _ = KillTimer(Some(old.flyout.hwnd), TIMER_RECENT);
                }
            }
            let closing_quick = old.quick.is_some();
            if old.cal.is_some() {
                unsafe {
                    let _ = KillTimer(Some(old.flyout.hwnd), TIMER_CALENDAR);
                }
            }
            if let Some(mut q) = old.quick.take() {
                unsafe {
                    let _ = KillTimer(Some(old.flyout.hwnd), TIMER_QUICK_REFRESH);
                    if q.dragging.take().is_some() {
                        let _ = ReleaseCapture();
                    }
                }
            }
            if old.start.is_some() && self.flyout.as_ref().is_some_and(|f| f.start.is_none()) {
                self.catalog.on_close();
                self.redraw(old.bar);
            }
            // An entering Quick Settings panel is translucent until its pop animation settles.
            if !opening_quick && !closing_quick {
                self.fade(old.flyout);
            }
        }
    }

    /// Closes the flyout, remembering it so a click on its button right
    /// after doesn't reopen it.
    pub(super) fn close_flyout(&mut self) {
        if let Some(mut f) = self.flyout.take() {
            if f.recent.take().is_some() {
                unsafe {
                    let _ = KillTimer(Some(f.flyout.hwnd), TIMER_RECENT);
                }
            }
            if f.cal.is_some() {
                unsafe {
                    let _ = KillTimer(Some(f.flyout.hwnd), TIMER_CALENDAR);
                }
            }
            if let Some(mut q) = f.quick.take() {
                unsafe {
                    let _ = KillTimer(Some(f.flyout.hwnd), TIMER_QUICK_REFRESH);
                    if q.dragging.take().is_some() {
                        let _ = ReleaseCapture();
                    }
                }
            }
            if f.start.is_some() {
                self.catalog.on_close();
                self.redraw(f.bar);
            }
            let was_tray = f.is_overflow();
            self.last_close = Some((f.flyout.kind.clone(), now_ms()));
            self.fade(f.flyout);
            // The "^" points back into the screen.
            if was_tray && let Some(i) = self.tray_bar() {
                self.redraw(i);
            }
        }
    }

    /// Lets a closed flyout shrink and fade before its window goes.
    fn fade(&mut self, f: Flyout) {
        f.fade_out();
        self.fading.push(f);
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_FADE, flyout::FADE_MS, None);
            }
        }
    }

    /// The fade is over: the closed flyouts' windows go.
    pub(super) fn drop_faded(&mut self) {
        self.fading.clear();
        if let Some(b) = self.bars.first() {
            unsafe {
                let _ = KillTimer(Some(b.hwnd), TIMER_FADE);
            }
        }
    }

    /// Messages for the open flyout's window.
    pub(super) fn on_flyout(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.flyout.as_ref().is_some_and(|f| f.start.is_some()) {
            return self.on_start_flyout(msg, wp, lp);
        }
        if self.flyout.as_ref().is_some_and(|f| f.quick.is_some()) {
            return self.on_quick_flyout(msg, wp, lp);
        }
        if self.flyout.as_ref().is_some_and(|f| f.cal.is_some()) {
            return self.on_cal_flyout(msg, wp, lp);
        }
        match msg {
            WM_TIMER if wp.0 == TIMER_RECENT => self.poll_recent(),
            WM_MOUSEMOVE => {
                let f = self.flyout.as_mut()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                let found = f.hit(x, y);
                let hit = found.map(|(h, _)| h);
                if !f.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: f.flyout.hwnd, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut t);
                    }
                    f.tracking = true;
                }
                if hit != f.hover {
                    f.hover = hit;
                    f.flyout.show_hover(found.map(|(_, r)| r), &self.theme);
                }
            }
            WM_MOUSELEAVE => {
                let f = self.flyout.as_mut()?;
                f.tracking = false;
                if f.hover.take().is_some() {
                    f.flyout.show_hover(None, &self.theme);
                }
            }
            WM_KEYDOWN if self.flyout.as_ref().is_some_and(OpenFlyout::is_menu) => {
                let f = self.flyout.as_mut()?;
                let n = f.items.len();
                if n == 0 {
                    return Some(LRESULT(0));
                }
                let vk = wp.0 as u16;
                if vk == VK_DOWN.0 || vk == VK_UP.0 {
                    let cur = match f.hover {
                        Some(RowHit::Open(i)) => i,
                        _ => {
                            if vk == VK_DOWN.0 {
                                n - 1
                            } else {
                                0
                            }
                        }
                    };
                    let Some(next) = (1..=n).map(|step| if vk == VK_DOWN.0 { (cur + step) % n } else { (cur + n - step) % n }).find(|&i| f.items[i].cmd != MenuCmd::Status) else {
                        return Some(LRESULT(0));
                    };
                    let (rows, _, _) = f.menu_layout();
                    f.hover = Some(RowHit::Open(next));
                    f.flyout.show_hover(rows.get(next).copied(), &self.theme);
                } else if vk == VK_RETURN.0
                    && let Some(RowHit::Open(k)) = f.hover
                    && let Some(cmd) = f.items.get(k).map(|it| it.cmd.clone())
                {
                    let bar = f.bar;
                    self.close_flyout();
                    self.run_menu(bar, cmd);
                }
            }
            WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONUP if self.flyout.as_ref().is_some_and(OpenFlyout::is_overflow) => {
                self.overflow_click(msg, lp);
            }
            WM_LBUTTONUP => {
                let f = self.flyout.as_ref()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                let hit = f.hit(x, y).map(|(h, _)| h);
                if f.is_menu() {
                    if let Some(RowHit::Open(k)) = hit
                        && let Some(cmd) = f.items.get(k).map(|it| it.cmd.clone())
                    {
                        let bar = f.bar;
                        self.close_flyout();
                        self.run_menu(bar, cmd);
                    }
                    return Some(LRESULT(0));
                }
                match hit {
                    Some(RowHit::Open(r)) => {
                        // Activate first, while the flyout still holds the focus.
                        self.focus_with_card(f.rows[r]);
                        self.close_flyout();
                    }
                    Some(RowHit::Close(r)) => self.close_task(f.rows[r]),
                    None => {}
                }
            }
            WM_CLOSE => self.close_flyout(),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn on_quick_flyout(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_TIMER if wp.0 == TIMER_QUICK_REFRESH => {
                let f = self.flyout.as_mut()?;
                unsafe {
                    let _ = KillTimer(Some(f.flyout.hwnd), TIMER_QUICK_REFRESH);
                }
                f.quick.as_mut()?.start_refresh();
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let f = self.flyout.as_mut()?;
                let hwnd = f.flyout.hwnd;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                let q = f.quick.as_mut()?;
                if let Some(QuickAction::Slider(s, track)) = q.press_at(x, y) {
                    q.dragging = Some((s, track));
                    unsafe {
                        SetCapture(hwnd);
                    }
                    let dock_vol = q.drag_to(x, false);
                    self.draw_quick();
                    if let Some(v) = dock_vol {
                        self.apply_dock_volume(v);
                    }
                }
            }
            WM_MOUSEMOVE => {
                let (px, py) = point(lp);
                let (redraw, dock_vol) = {
                    let f = self.flyout.as_mut()?;
                    let (x, y) = f.flyout.to_dip(px, py);
                    if !f.tracking {
                        let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: f.flyout.hwnd, dwHoverTime: 0 };
                        unsafe {
                            let _ = TrackMouseEvent(&mut t);
                        }
                        f.tracking = true;
                    }
                    let q = f.quick.as_mut()?;
                    if q.dragging.is_some() { (true, q.drag_to(x, false)) } else { (q.move_pointer(Some((x, y))), None) }
                };
                if redraw {
                    self.draw_quick();
                    if let Some(v) = dock_vol {
                        self.apply_dock_volume(v);
                    }
                }
            }
            WM_MOUSELEAVE => {
                let f = self.flyout.as_mut()?;
                f.tracking = false;
                if f.quick.as_mut()?.move_pointer(None) {
                    self.draw_quick();
                }
            }
            WM_CAPTURECHANGED => {
                if let Some(f) = self.flyout.as_mut()
                    && let Some(q) = f.quick.as_mut()
                {
                    q.dragging = None;
                    q.reset_pointer();
                }
            }
            WM_LBUTTONUP => {
                let (was_drag, dock_vol) = {
                    let f = self.flyout.as_mut()?;
                    let (px, py) = point(lp);
                    let (x, _y) = f.flyout.to_dip(px, py);
                    let q = f.quick.as_mut()?;
                    if q.dragging.is_some() {
                        let v = q.drag_to(x, true);
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                        (true, v)
                    } else {
                        (false, None)
                    }
                };
                if was_drag {
                    self.draw_quick();
                    if let Some(v) = dock_vol {
                        self.apply_dock_volume(v);
                    }
                    return Some(LRESULT(0));
                }
                let (redraw, dock_vol, action) = {
                    let f = self.flyout.as_mut()?;
                    let (px, py) = point(lp);
                    let (x, y) = f.flyout.to_dip(px, py);
                    let q = f.quick.as_mut()?;
                    let Some(act) = q.release_at(x, y) else {
                        return Some(LRESULT(0));
                    };
                    let (r, dv) = q.click(&act);
                    (r, dv, act)
                };
                if matches!(action, QuickAction::Settings | QuickAction::MoreSettings | QuickAction::Help) {
                    self.close_flyout();
                    return Some(LRESULT(0));
                }
                if redraw {
                    self.draw_quick();
                }
                if let Some(v) = dock_vol {
                    self.apply_dock_volume(v);
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as i32;
                let (redraw, dock_vol) = {
                    let f = self.flyout.as_mut()?;
                    let (sx, sy) = point(lp);
                    let mut pt = POINT { x: sx, y: sy };
                    unsafe {
                        let _ = ScreenToClient(f.flyout.hwnd, &mut pt);
                    }
                    let (x, y) = f.flyout.to_dip(pt.x, pt.y);
                    f.quick.as_mut()?.on_wheel_at(x, y, delta)
                };
                if redraw {
                    self.draw_quick();
                }
                if let Some(v) = dock_vol {
                    self.apply_dock_volume(v);
                }
            }
            WM_CLOSE => self.close_flyout(),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn on_cal_flyout(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_TIMER if wp.0 == TIMER_CALENDAR => self.draw_calendar(),
            WM_MOUSEMOVE => {
                let f = self.flyout.as_mut()?;
                let (px, py) = point(lp);
                let (x, y) = f.flyout.to_dip(px, py);
                if !f.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: f.flyout.hwnd, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut t);
                    }
                    f.tracking = true;
                }
                let hover = f.cal.as_ref()?.hit_at(x, y).and_then(|h| h.hover);
                f.flyout.show_hover(hover, &self.theme);
            }
            WM_MOUSELEAVE => {
                let f = self.flyout.as_mut()?;
                f.tracking = false;
                f.flyout.show_hover(None, &self.theme);
            }
            WM_LBUTTONUP => {
                let (action, redraw) = {
                    let f = self.flyout.as_mut()?;
                    let (px, py) = point(lp);
                    let (x, y) = f.flyout.to_dip(px, py);
                    let c = f.cal.as_mut()?;
                    let Some(act) = c.hit_at(x, y).map(|h| h.action.clone()) else {
                        return Some(LRESULT(0));
                    };
                    let r = c.click(&act);
                    (act, r)
                };
                match action {
                    CalFlyoutAction::OpenCalendarTab => {
                        self.close_flyout();
                        self.tx.send(AppEvent::OpenTab(PanelId::Calendar));
                        return Some(LRESULT(0));
                    }
                    CalFlyoutAction::OpenNotif(id) => {
                        let aumid = self
                            .flyout
                            .as_ref()
                            .and_then(|f| f.cal.as_ref())
                            .and_then(|c| c.notifications.iter().find(|n| n.id == id))
                            .map(|n| n.aumid.clone())
                            .unwrap_or_default();
                        self.close_flyout();
                        crate::notifications::activate::open(id, aumid);
                        return Some(LRESULT(0));
                    }
                    CalFlyoutAction::DismissNotif(id) => self.tx.send(AppEvent::DismissNotif(Some(id))),
                    CalFlyoutAction::ClearAllNotifs => self.tx.send(AppEvent::DismissNotif(None)),
                    _ => {}
                }
                if redraw {
                    self.draw_calendar();
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as i32;
                let redraw = {
                    let f = self.flyout.as_mut()?;
                    let (sx, sy) = point(lp);
                    let mut pt = POINT { x: sx, y: sy };
                    unsafe {
                        let _ = ScreenToClient(f.flyout.hwnd, &mut pt);
                    }
                    let (x, y) = f.flyout.to_dip(pt.x, pt.y);
                    f.cal.as_mut()?.on_wheel(x, y, delta)
                };
                if redraw {
                    self.draw_calendar();
                }
            }
            WM_CLOSE => self.close_flyout(),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    /// `HSHELL_GETMINRECT`: a window is minimising; it animates into its
    /// app's button on the first dock (or into "more").
    pub(super) fn min_rect(&self, lp: isize) -> LRESULT {
        let info = lp as *mut SHELLHOOKINFO;
        if info.is_null() {
            return LRESULT(0);
        }
        // SAFETY: for HSHELL_GETMINRECT, lParam is a SHELLHOOKINFO Windows
        // keeps alive for this call.
        let hwnd = unsafe { (*info).hwnd.0 as isize };
        let Some(bar) = self.bars.first() else { return LRESULT(0) };
        let Some(g) = self.tasks.group_of(hwnd) else { return LRESULT(0) };
        let part = if g < bar.shown_tasks() { BarHit::Task(g) } else { BarHit::More };
        let Some(r) = bar.part_on_screen(part) else { return LRESULT(0) };
        unsafe {
            (*info).rc = RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
        }
        LRESULT(1)
    }

    /// Whether `h` is one of our own windows (their activation isn't a
    /// window change for the dock).
    pub(super) fn is_ours(&self, h: isize) -> bool {
        self.bars.iter().any(|b| b.hwnd.0 as isize == h)
            || self.peek.as_ref().is_some_and(|p| p.hwnd.0 as isize == h)
            || self.flyout.as_ref().is_some_and(|f| f.flyout.hwnd.0 as isize == h)
            || self.fading.iter().any(|f| f.hwnd.0 as isize == h)
    }
}

/// Windows' own Start menu, when ours can't open.
pub(super) fn windows_start() {
    send_keys(&[VK_LWIN.0]);
}

/// Opens Windows Terminal (`wt.exe`), falling back to PowerShell if absent.
fn open_terminal() {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL};
    use windows::core::w;
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let h = ShellExecuteW(None, w!("open"), w!("wt.exe"), None, None, SW_SHOWNORMAL);
        if (h.0 as isize) <= 32 {
            open("powershell.exe");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_own_windows_take_the_icon_from_our_program() {
        let own = r"E:\app\pixelperch.exe";
        let pkg = r"shell:AppsFolder\PixelPerch!App".to_string();
        // Someone else's app: pin, then its app id, then its program.
        assert_eq!(icon_order(Some("pin".into()), Some(pkg.clone()), r"C:\x.exe", own), ["pin".to_string(), pkg.clone(), r"C:\x.exe".to_string()]);
        // Ours (any letter case): the program first.
        assert_eq!(icon_order(None, Some(pkg), r"e:\APP\PixelPerch.exe", own)[0], r"e:\APP\PixelPerch.exe");
    }

    #[test]
    fn an_apps_menu_offers_pinning_and_closing_what_is_open() {
        assert_eq!(task_lines(false, 0, false), [TaskLine::Pin]);
        assert_eq!(task_lines(true, 1, false), [TaskLine::Unpin, TaskLine::CloseOne]);
        assert_eq!(task_lines(false, 3, false), [TaskLine::Pin, TaskLine::CloseAll]);
        assert_eq!((TaskLine::Unpin.label(), TaskLine::CloseAll.label()), ("Unpin from taskbar", "Close all windows"));
    }
    #[test]
    fn menu_items_preserve_separator_placement() {
        let items = [
            MenuItem::item("A", None, MenuCmd::ToggleMute),
            MenuItem::item("B", None, MenuCmd::OpenTarget("ms-settings:")).sep(),
            MenuItem::item("C", None, MenuCmd::SetAutohide(true)),
        ];
        let seps: Vec<bool> = items.iter().map(|it| it.separator_before).collect();
        let (rows, sep_ys, _) = flyout::menu_layout(&seps);
        assert_eq!(rows.len(), 3);
        assert_eq!(sep_ys.len(), 1);
        assert!(rows[1].y > rows[0].y + rows[0].h);
    }

    #[test]
    fn end_task_is_offered_only_when_windows_offers_it_and_something_runs() {
        assert_eq!(task_lines(false, 1, true), [TaskLine::Pin, TaskLine::CloseOne, TaskLine::EndTask]);
        assert_eq!(task_lines(true, 0, true), [TaskLine::Unpin], "nothing running to end");
        assert_eq!(TaskLine::EndTask.label(), "End task");
    }

    #[test]
    fn end_task_never_ends_pixelperch_or_explorer_and_ends_each_program_once() {
        let running = [(10, "C:\\A\\app.exe"), (10, "C:\\A\\app.exe"), (11, "C:\\A\\app.exe"), (7, "C:\\Windows\\Explorer.EXE"), (5, "E:\\pp\\pixelperch.exe")];
        assert_eq!(to_end(&running, 5), [10, 11]);
    }
}
