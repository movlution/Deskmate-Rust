//! The dock's glass menus: right click on an app, the dock, Start and the
//! tray buttons, and "more"; what each choice does.

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_LWIN;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
use super::app_menu::{self, ListKind, Profile, Recent};
use super::buttons::{GLYPH_CLOSE, OpenFlyout, ROW_INDENT, ROW_TEXT, TIMER_RECENT, now_ms};
use super::bar::BarHit;
use super::flyout::{self, Flyout, FlyoutKind, MenuOf};
use super::geometry;
use super::pins;
use super::tasks::Group;
use super::tray::host::Icon;
use super::{Host, winwatch};
use crate::config::{BarHide, Rgba};
use crate::controls::system::{open, send_keys};
use crate::events::AppEvent;
use crate::layout::{RectF, RectI};
use crate::log;
use crate::platform::shell::icons::native_icon_px;
use crate::settings::edit::{save_key, toml_array};
use crate::ui::painter::{Align, TextStyle};
use crate::window::tray::TrayCommand;
use crate::i18n::tr;

/// "End task": a stop sign.
const GLYPH_END: char = '\u{E71A}';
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
const GLYPH_RECENT: char = '\u{E81C}';
const GLYPH_BACK: char = '\u{E72B}';
const KEYS_RUN: &[u16] = &[VK_LWIN.0, b'R' as u16];

/// A line of an app's right-click menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskLine {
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
pub(super) fn task_lines(pinned: bool, windows: usize, end_task: bool) -> Vec<TaskLine> {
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
pub(super) fn windows_offers_end_task() -> bool {
    use crate::controls::registry::read_number;
    use windows::core::w;
    let name = w!("TaskbarEndTask");
    let now = read_number(w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced\TaskbarDeveloperSettings"), name);
    now.or_else(|| read_number(w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"), name)) == Some(1)
}

/// The programs to end, each once, from the app's windows' (process id,
/// program path). Never Deskmate (`own`), and never Explorer: that would
/// take the desktop and taskbar down; its windows are closed instead.
pub(super) fn to_end(running: &[(u32, &str)], own: u32) -> Vec<u32> {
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
pub(super) fn end_program(pid: u32) {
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
    Recent(String, String, RectI, ListKind),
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
    OpenTaskManager,
    OpenTerminal,
    ShowDesktop,
    Keys(&'static [u16]),
    ToggleMute,
}

pub(super) struct MenuItem {
    pub(super) label: String,
    pub(super) glyph: Option<char>,
    pub(super) icon: Option<ID2D1Bitmap1>,
    /// The app in front, in the "more" list.
    pub(super) bold: bool,
    pub(super) separator_before: bool,
    pub(super) cmd: MenuCmd,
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

/// Opens Windows Terminal (`wt.exe`), falling back to PowerShell if absent.
pub(super) fn open_terminal() {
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

impl Host {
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
            for list in [ListKind::Recent, ListKind::Frequent] {
                items.push(MenuItem::item(tr(list.title()), Some(GLYPH_RECENT), MenuCmd::Recent(key.clone(), id.to_owned(), anchor, list)));
            }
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

    fn recent_items(key: String, anchor: RectI, list: ListKind, result: Option<Vec<Recent>>) -> Vec<MenuItem> {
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
                let label = tr(list.status(other.is_none()));
                items.push(MenuItem::item(label, None, MenuCmd::Status).sep());
            }
        }
        items
    }

    fn retry_recent(key: String, id: String, anchor: RectI, list: ListKind) -> Vec<MenuItem> {
        vec![
            MenuItem::item(tr("Back"), Some(GLYPH_BACK), MenuCmd::TaskMenu(key.clone(), anchor)),
            MenuItem::item(tr("Try again"), None, MenuCmd::Recent(key, id, anchor, list)).sep(),
        ]
    }

    fn open_recent(&mut self, i: usize, key: String, id: String, anchor: RectI, list: ListKind) {
        let kind = FlyoutKind::Menu(MenuOf::Recent(key.clone(), list));
        if self.show_menu(i, kind, Self::recent_items(key.clone(), anchor, list, None), anchor)
            && let Some(f) = self.flyout.as_mut()
        {
            if unsafe { SetTimer(Some(f.flyout.hwnd), TIMER_RECENT, 60, None) } != 0 {
                f.recent = Some((app_menu::recent_async(id.clone(), list), now_ms().saturating_add(2000), id));
            } else {
                f.items = Self::retry_recent(key, id, anchor, list);
                self.redraw_menu();
            }
        }
    }

    fn redraw_menu(&self) {
        if let Some(f) = self.flyout.as_ref() {
            self.draw_menu(f);
        }
    }

    pub(super) fn poll_recent(&mut self) {
        let Some(f) = self.flyout.as_mut() else { return };
        let FlyoutKind::Menu(MenuOf::Recent(key, list)) = &f.flyout.kind else { return };
        let Some((rx, deadline, id)) = &f.recent else { return };
        if unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } != f.flyout.hwnd {
            self.close_flyout();
            return;
        }
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) if now_ms() < *deadline => return,
            Err(_) => {
                let items = Self::retry_recent(key.clone(), id.clone(), f.anchor, *list);
                unsafe { let _ = KillTimer(Some(f.flyout.hwnd), TIMER_RECENT); }
                f.recent = None;
                f.items = items;
                self.redraw_menu();
                return;
            }
        };
        let (bar, anchor, key, list) = (f.bar, f.anchor, key.clone(), *list);
        if result.is_empty() {
            unsafe {
                let _ = KillTimer(Some(f.flyout.hwnd), TIMER_RECENT);
            }
            f.recent = None;
            f.items = Self::recent_items(key, anchor, list, Some(result));
            self.redraw_menu();
        } else {
            self.close_flyout();
            self.drop_faded();
            self.show_menu(bar, FlyoutKind::Menu(MenuOf::Recent(key.clone(), list)), Self::recent_items(key, anchor, list, Some(result)), anchor);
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
            MenuItem::item("Task Manager", Some(GLYPH_TASKMGR), MenuCmd::OpenTaskManager),
            MenuItem::item("Settings", Some(GLYPH_SETTINGS), MenuCmd::OpenTarget("ms-settings:")),
            MenuItem::item("File Explorer", Some(GLYPH_FOLDER), MenuCmd::OpenTarget("explorer.exe")),
            MenuItem::item("Installed apps", Some(GLYPH_APPS), MenuCmd::OpenTarget("ms-settings:appsfeatures")).sep(),
            MenuItem::item("Run", Some(GLYPH_RUN), MenuCmd::Keys(KEYS_RUN)),
            MenuItem::item("Desktop", Some(GLYPH_DESKTOP), MenuCmd::ShowDesktop).sep(),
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
            MenuItem::item("Task Manager", Some(GLYPH_TASKMGR), MenuCmd::OpenTaskManager),
            MenuItem::item("Show desktop", Some(GLYPH_DESKTOP), MenuCmd::ShowDesktop),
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
        if items.is_empty() || self.bars[i].hiding.place() == super::hide::Place::Gone { return false; }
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

    /// Does what a menu line says.
    pub(super) fn run_menu(&mut self, i: usize, cmd: MenuCmd) {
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
                    self.launch_group(i, &groups[g]);
                }
            }
            MenuCmd::Browser(exe, args) => app_menu::launch_browser(exe, args),
            MenuCmd::Windows(key, anchor) => self.toggle_windows_flyout(i, &key, anchor),
            MenuCmd::TaskMenu(key, anchor) => {
                if let Some(g) = find(&key) {
                    self.task_menu_for(i, &groups[g], anchor);
                }
            }
            MenuCmd::Recent(key, id, anchor, list) => self.open_recent(i, key, id, anchor, list),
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
            MenuCmd::SetAutohide(on) => {
                if let Err(e) = crate::settings::edit::save_keys("taskbar", crate::settings::edit::dock_autohide_keys(on)) {
                    log::debug(&format!("taskbar: {e}"));
                }
            }
            MenuCmd::OpenTarget(url) => open(url),
            MenuCmd::OpenTaskManager => self.tx.send(AppEvent::OpenTaskManager),
            MenuCmd::OpenTerminal => open_terminal(),
            MenuCmd::ShowDesktop => self.toggle_show_desktop(),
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
        // Apps unpinned here, from Start or by a drop, whose buttons go
        // with their pins: in the casino their cards are taken off the table.
        let old = self.cfg.pinned.clone().unwrap_or_default();
        let gone: Vec<usize> = old.iter().enumerate().filter(|(_, p)| !list.contains(p)).map(|(slot, _)| slot).collect();
        let mut leaving: Vec<String> =
            (0..self.bars.len()).flat_map(|i| self.bar_groups(i)).filter(|g| g.windows.is_empty() && g.pin.is_some_and(|slot| gone.contains(&slot))).map(|g| g.key).collect();
        leaving.sort();
        leaving.dedup();
        for key in &leaving {
            self.deal_out(key);
        }
        let before = self.cfg.pinned.replace(list).unwrap_or_default();
        self.load_pins();
        self.redraw_all();
        // What was just pinned pops in: in the casino it is dealt in, or,
        // already on the dock as it runs, turned over.
        let added: Vec<usize> = self.cfg.pinned.iter().flatten().enumerate().filter(|(_, p)| !before.contains(p)).map(|(slot, _)| slot).collect();
        for i in 0..self.bars.len() {
            for g in self.bar_groups(i).into_iter().filter(|g| g.pin.is_some_and(|slot| added.contains(&slot))) {
                let kind = match (self.bars[i].style.casino, g.windows.is_empty()) {
                    (false, _) => super::motion::Kind::Pin,
                    (true, true) => super::motion::Kind::Deal,
                    (true, false) => super::motion::Kind::Flip,
                };
                self.move_icon(i, Some(g.key), kind);
            }
        }
    }

    /// In the casino, an app's button about to go on unpinning leaves as a
    /// card taken off the table.
    fn deal_out(&mut self, key: &str) {
        if !self.motion {
            return;
        }
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        for b in self.bars.iter_mut().filter(|b| b.style.casino && b.hiding.place() == super::hide::Place::Out) {
            if b.leave(key, now) {
                unsafe {
                    SetTimer(Some(b.hwnd), super::TIMER_MOTION, super::motion::FRAME_MS, None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::flyout;

    #[test]
    fn frequent_menu_uses_inert_pending_empty_rows_and_only_selected_file_actions() {
        let a = RectI { left: -42, top: 2, right: 0, bottom: 44 };
        for result in [None, Some(vec![])] {
            let r = Host::recent_items("app".into(), a, ListKind::Frequent, result);
            assert!(matches!(&r[0].cmd, MenuCmd::TaskMenu(key, rect) if key == "app" && *rect == a));
            assert_eq!(r[1].cmd, MenuCmd::Status);
        }
        let retry = Host::retry_recent("app".into(), "a.b".into(), a, ListKind::Frequent);
        assert!(matches!(&retry[1].cmd, MenuCmd::Recent(key, id, rect, ListKind::Frequent) if key=="app" && id=="a.b" && *rect==a));
        let path = r"C:\Work\plan.txt";
        let r = Host::recent_items("app".into(), a, ListKind::Frequent, Some(vec![Recent { label:"Plan".into(),path:path.into() }]));
        assert_eq!(r[1].cmd, MenuCmd::RecentItem(path.into()));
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
    fn end_task_never_ends_deskmate_or_explorer_and_ends_each_program_once() {
        let running = [(10, "C:\\A\\app.exe"), (10, "C:\\A\\app.exe"), (11, "C:\\A\\app.exe"), (7, "C:\\Windows\\Explorer.EXE"), (5, "E:\\pp\\deskmate.exe")];
        assert_eq!(to_end(&running, 5), [10, 11]);
    }
}
