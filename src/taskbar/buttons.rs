//! The app buttons: what a click does, the windows flyout, the flyouts'
//! shared input, and where a minimised window animates to. Menus are in
//! `menus.rs`, Start in `start_host.rs`, Quick Settings and the calendar in
//! `panes.rs`.

use windows::Win32::Foundation::{LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SHELLHOOKINFO, SetTimer, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WM_TIMER};

use super::app_menu::Recent;
use super::numkeys;
use super::bar::{BarHit, ICON, TaskCell};
use super::cal_flyout::CalState;
use super::flyout::{self, Flyout, FlyoutKind, RowHit};
use super::pins::{self, PinTarget};
use super::quick::QuickState;
use super::start::StartMenu;
use super::tasks::{self, Group, TaskClick, TaskWindow, click_action};
use super::tray::host::Icon;
use super::menus::{MenuCmd, MenuItem};
use super::{Host, TIMER_FADE, WM_MOUSEHOVER, WM_MOUSELEAVE, badges, point, winwatch};
use crate::config::BarApps;
use crate::layout::{RectF, RectI};
use crate::log;
use crate::platform::shell::{icons::native_icon_px, shell_name};
use crate::settings::edit::save_key;
use crate::ui::painter::{Align, TextStyle};
use crate::i18n::{tr, trf};

/// The least size of the icon drawn grown under the pointer (px).
const LARGE_PX: i32 = 48;
/// The windows flyout lists at most this many.
pub(super) const MAX_ROWS: usize = 12;
/// Segoe Fluent Icons' close glyph.
pub(super) const GLYPH_CLOSE: char = '\u{E8BB}';
const CLOSE_SIZE: f32 = 10.0;
pub(super) const ROW_TEXT: f32 = 13.0;
pub(super) const ROW_INDENT: f32 = 12.0;
pub(super) const TIMER_CALENDAR: usize = 9;
pub(super) const TIMER_QUICK_REFRESH: usize = 14;
pub(super) const TIMER_RECENT: usize = 15;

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
    pub(super) recent: Option<(std::sync::mpsc::Receiver<Vec<Recent>>, u64, String)>,
    pub hover: Option<RowHit>,
    /// Local keyboard focus, separate from pointer hover. Reset on replacement;
    /// Enter checks this exact action is still present in the current frame.
    pub(super) focus: Option<super::messages::Target>,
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
    pub(super) start_return: Option<super::access::ReturnTo>,
}

impl OpenFlyout {
    /// A flyout with nothing of its own in it yet.
    pub(super) fn plain(flyout: Flyout, bar: usize, anchor: RectI) -> OpenFlyout {
        OpenFlyout {
            flyout,
            bar,
            anchor,
            rows: Vec::new(),
            items: Vec::new(),
            recent: None,
            hover: None,
            focus: None,
            tracking: false,
            tray: Vec::new(),
            quick: None,
            cal: None,
            start: None,
            start_return: None,
        }
    }

    /// The "^" flyout with `tray`'s icons.
    pub fn tray(flyout: Flyout, bar: usize, anchor: RectI, tray: Vec<Icon>) -> OpenFlyout {
        OpenFlyout { tray, ..OpenFlyout::plain(flyout, bar, anchor) }
    }

    pub(super) fn navigate(&mut self, choices: &[super::messages::Target], reverse: bool) {
        let n = choices.len();
        let old = self.focus.as_ref().and_then(|a| choices.iter().position(|v| v == a));
        let next = if n == 0 { None } else { Some(match (old,reverse) {
            (None,false) => 0, (None,true) => n-1,
            (Some(i),false) => (i+1)%n, (Some(i),true) => (i+n-1)%n,
        }) };
        self.focus = next.map(|i| choices[i].clone());
    }

    fn is_menu(&self) -> bool {
        matches!(self.flyout.kind, FlyoutKind::Menu(_))
    }

    pub(super) fn is_overflow(&self) -> bool {
        self.flyout.kind == FlyoutKind::TrayOverflow
    }

    pub(super) fn menu_layout(&self) -> (Vec<RectF>, Vec<f32>, (f32, f32)) {
        let seps: Vec<bool> = self.items.iter().map(|it| it.separator_before).collect();
        flyout::menu_layout(&seps)
    }

    /// What is under a point (DIP), and the part a hover lights up.
    pub(super) fn hit(&self, x: f32, y: f32) -> Option<(RowHit, RectF)> {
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
    pub(super) fn task_cells(&mut self, i: usize, scene: &super::bar::BarScene) -> Vec<TaskCell> {
        let scale = self.bars[i].scale();
        let px = native_icon_px(ICON, scale);
        let large_px = LARGE_PX.max(native_icon_px(ICON * 2.0, scale));
        // Detached Notes/Todo publish their actual foreground mark. Ordinary
        // cells must use the same live foreground, not a stale shell receipt.
        let active = winwatch::active_task(self.tasks.active(), |h| self.is_ours(h));
        let groups = self.bar_groups(i);
        let mut out = Vec::with_capacity(groups.len());
        let visible = self.bars[i].layout_scene(scene, groups.len()).0.tasks.len();
        for (index, g) in groups.iter().enumerate() {
            let icon = if index < visible {
                let sources = self.icon_sources(g);
                let (size, smaller) = if self.cfg.zoom { (large_px, Some(px)) } else { (px, None) };
                self.icons.dock_art(&g.key, &sources, size, smaller)
            } else {
                None // Overflow gets its art on demand in its own menu.
            };
            let unread = if self.cfg.badges { self.badges.count(&self.app_ids(g)) } else { 0 };
            out.push(TaskCell {
                key: g.key.clone(),
                pin_entry: self.pin_entry(g),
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
    pub(super) fn saw_active(&mut self) -> bool {
        let Some(k) = self.tasks.active().and_then(|a| self.tasks.group_of(a)) else { return false };
        let ids = self.app_ids(&self.tasks.groups()[k]);
        self.badges.saw(&ids)
    }

    /// Win and a digit: app `n`, on the main dock.
    pub(super) fn on_number(&mut self, n: usize, new_window: bool) {
        let Some(i) = self.tray_bar() else { return };
        let Some(g) = self.bar_groups(i).get(n).cloned() else { return };
        self.close_peek();
        let active = winwatch::active_task(self.tasks.active(), |h| self.is_ours(h));
        match tasks::number_action(&g, active) {
            _ if new_window => self.launch_group(i, &g),
            TaskClick::Launch | TaskClick::Choose => self.launch_group(i, &g),
            TaskClick::Activate(h) => self.focus_with_card(h, i, None),
            TaskClick::Minimize(h) => self.toggle_single_window(h, i, None),
        }
    }

    pub(super) fn pin_entry(&self, g: &Group) -> Option<String> {
        let slot = g.pin?;
        self.cfg.pinned.as_ref()?.get(slot).cloned()
    }

    pub(super) fn first_window(&self, g: &Group) -> Option<&TaskWindow> {
        g.windows.first().and_then(|h| self.tasks.window(*h))
    }

    /// Where an app's icon can come from, best first.
    pub(super) fn icon_sources(&self, g: &Group) -> Vec<String> {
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
    pub(super) fn group_name(&self, g: &Group) -> String {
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
            return self.launch_group_at(i, &group, anchor);
        }
        let active = winwatch::active_task(self.tasks.active(), |h| self.is_ours(h));
        match click_action(&group, active) {
            TaskClick::Launch => {
                self.show_desktop.clear();
                self.close_peek();
                self.launch_group_at(i, &group, anchor);
            }
            TaskClick::Activate(h) => {
                self.show_desktop.clear();
                self.close_peek();
                self.focus_with_card(h, i, anchor);
            }
            TaskClick::Minimize(h) => {
                self.close_peek();
                self.toggle_single_window(h, i, anchor);
            }
            TaskClick::Choose => {
                if self.peek.as_ref().is_some_and(|p| p.bar == i && p.key == group.key) {
                    if let TaskClick::Activate(h) = tasks::number_action(&group, active) {
                        self.close_peek();
                        self.focus_with_card(h, i, anchor);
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

    fn toggle_single_window(&mut self, window: isize, source: usize, anchor: Option<RectI>) {
        if winwatch::is_minimized(window) { self.focus_with_card(window, source, anchor); }
        else { self.minimize_with_card(window, source, anchor); }
    }

    /// Opens the app (a new window when it's running) without blocking the UI thread.
    pub(super) fn launch_group(&mut self, origin: usize, g: &Group) {
        self.launch_group_at(origin, g, None);
    }

    fn launch_group_at(&mut self, origin: usize, g: &Group, click: Option<RectI>) {
        self.show_desktop.clear();
        let Some(e) = self.launch_entry(g) else { return };
        let bar = self.bars.get(origin).filter(|b| b.hiding.place() == super::hide::Place::Out && self.bar_groups(origin).iter().any(|shown| shown.same_slot(g))).map(|_| origin);
        let fallback = self.first_window(g).map(|w| w.exe.clone()).filter(|exe| !exe.is_empty() && *exe != e);
        self.launch_from_dock(bar, g, e, fallback, click);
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

    fn group_windows(&self, key: &str) -> Vec<isize> {
        self.tasks.groups().iter().find(|g| g.key == key).map(|g| g.windows.iter().take(MAX_ROWS).copied().collect()).unwrap_or_default()
    }

    /// A click on an app with several windows: opens its list, or closes it
    /// when it's already open (or only just closed).
    pub(super) fn toggle_windows_flyout(&mut self, i: usize, key: &str, anchor: RectI) {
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
            if let Some(super::messages::Target::Window(hwnd, close)) = &f.focus
                && let Some(i) = f.rows.iter().position(|h| h == hwnd)
                && let Some(r) = flyout::hit_rect(&rows, if *close { RowHit::Close(i) } else { RowHit::Open(i) }) {
                super::access::outline(p,r);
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
        numkeys::set_start_open(open.start.is_some());
        if let Some(mut old) = self.flyout.replace(open) {
            if old.is_overflow() { self.tip.hide(); }
            self.armed.cancel(old.flyout.hwnd);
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
            if old.quick.take().is_some() {
                unsafe {
                    let _ = KillTimer(Some(old.flyout.hwnd), TIMER_QUICK_REFRESH);
                    let _ = KillTimer(Some(old.flyout.hwnd), super::panes::TIMER_QUICK_PENDING);
                }
                super::panes::release_quick_capture(old.flyout.hwnd);
            }
            if old.start.is_some() {
                unsafe {
                    let _ = KillTimer(Some(old.flyout.hwnd), super::start_host::TIMER_FLIP);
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

    /// Suppress only surfaces/capture associated with the monitor entering
    /// fullscreen. Existing fades are HWNDs too; do not wait for their timer.
    pub(super) fn suppress_dock_popups_for_fullscreen(&mut self, i: usize) {
        let bar = &self.bars[i];
        let (hwnd, monitor) = (bar.hwnd, bar.monitor.id.clone());
        self.armed.cancel(hwnd);
        self.middle.cancel(hwnd);
        if self.aim_wait.is_some_and(|(owner,_)| owner == i) {
            self.aim_wait = None;
            let _ = unsafe { KillTimer(Some(hwnd), super::peekbar::TIMER_AIM) };
        }
        if self.press.as_ref().is_some_and(|p| p.bar() == i) { self.end_press(); }
        if self.hover.is_some_and(|(owner,_)| owner == hwnd.0 as isize) {
            self.hover = None;
            self.wheel_vol = 0;
            self.bars[i].show_hover(None, &self.theme);
        }
        self.tip.hide_on(&monitor);
        if self.peek.as_ref().is_some_and(|p| p.bar == i) { self.close_peek(); }
        if self.flyout.as_ref().is_some_and(|f| f.bar == i) { self.close_flyout(); }
        self.fading.retain(|f| f.monitor_id != monitor);
        self.clear_dock_keyboard(hwnd);
        self.suppress_effects_on(hwnd,self.bars[i].monitor.rect);
    }

    /// Closes the flyout, remembering it so a click on its button right
    /// after doesn't reopen it.
    pub(super) fn close_flyout(&mut self) {
        numkeys::set_start_open(false);
        if let Some(mut f) = self.flyout.take() {
            if f.is_overflow() { self.tip.hide(); }
            self.armed.cancel(f.flyout.hwnd);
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
            if f.quick.take().is_some() {
                unsafe {
                    let _ = KillTimer(Some(f.flyout.hwnd), TIMER_QUICK_REFRESH);
                    let _ = KillTimer(Some(f.flyout.hwnd), super::panes::TIMER_QUICK_PENDING);
                }
                super::panes::release_quick_capture(f.flyout.hwnd);
            }
            if f.start.is_some() {
                unsafe {
                    let _ = KillTimer(Some(f.flyout.hwnd), super::start_host::TIMER_FLIP);
                }
                self.catalog.on_close();
                self.redraw(f.bar);
            }
            let was_tray = f.is_overflow();
            self.last_close = Some((f.flyout.kind.clone(), now_ms()));
            if self.bars.get(f.bar).is_some_and(|b| b.hiding.place() != super::hide::Place::Gone) {
                self.fade(f.flyout);
            }
            // The "^" points back into the screen.
            if was_tray && let Some(i) = self.tray_bar() {
                self.redraw(i);
            }
        }
    }

    /// Lets a closed flyout fade before its window goes.
    fn fade(&mut self, mut f: Flyout) {
        if !self.motion || !crate::window::motion::enabled() {
            return; // The dropped window closes immediately, without a fade.
        }
        if !f.fade_out() { return; }
        self.fading.clear();
        self.fading.push(f);
        self.expire_fades();
    }

    /// A delayed WM_TIMER is only a request to check real deadlines. Each
    /// close owns its duration even when the speed changes or another closes.
    pub(super) fn on_fade_timer(&mut self, hwnd: windows::Win32::Foundation::HWND) {
        if self.bars.first().is_some_and(|b| b.hwnd == hwnd) {
            self.expire_fades();
        } else {
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_FADE) };
        }
    }

    fn expire_fades(&mut self) {
        let now = now_ms();
        self.fading.retain(|f| f.fade_until > now);
        let wait = flyout::next_fade_wait(self.fading.iter().map(|f| f.fade_until), now);
        if let (Some(b), Some(ms)) = (self.bars.first(), wait) {
            if unsafe { SetTimer(Some(b.hwnd), TIMER_FADE, ms, None) } != 0 { return; }
        }
        self.drop_faded();
    }

    /// Apply speed at interaction boundaries; an in-flight close and Start
    /// hand keep their own paced timeline. Never reset focus, capture or dwell.
    pub(super) fn sync_popup_motion(&mut self) {
        let pace = self.cfg.speed.pace();
        let enabled = crate::window::motion::enabled();
        self.tip.set_pace(pace);
        if let Some(p) = &mut self.peek { p.set_motion(enabled, pace); }
        if let Some(f) = &mut self.flyout {
            f.flyout.set_motion(enabled, pace);
            if let Some(menu) = &mut f.start { menu.set_motion(enabled, pace); }
        }
    }

    /// Drop all fading HWNDs immediately (layout, full suppression, shutdown or accessibility).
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
                let changed_tray = f.is_overflow() && hit != f.hover;
                if changed_tray { self.tip.hide(); }
                if !f.tracking || changed_tray {
                    let flags = if f.is_overflow() && hit.is_some() { TME_LEAVE | TME_HOVER } else { TME_LEAVE };
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: flags, hwndTrack: f.flyout.hwnd, dwHoverTime: 0 };
                    f.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
                }
                if hit != f.hover {
                    f.hover = hit;
                    f.flyout.show_hover(found.map(|(_, r)| r), &self.theme);
                }
            }
            WM_MOUSEHOVER if self.flyout.as_ref().is_some_and(OpenFlyout::is_overflow) => self.overflow_tip(lp),
            WM_MOUSELEAVE => {
                let f = self.flyout.as_mut()?;
                if f.is_overflow() { self.tip.hide(); }
                f.tracking = false;
                if f.hover.take().is_some() {
                    f.flyout.show_hover(None, &self.theme);
                }
            }
            WM_LBUTTONDOWN if self.flyout.as_ref().is_some_and(|f| matches!(f.flyout.kind, FlyoutKind::Windows(_))) => {
                if self.flyout.as_mut()?.focus.take().is_some() { self.draw_windows_flyout(self.flyout.as_ref()?); }
            }
            WM_KEYDOWN if self.flyout.as_ref().is_some_and(|f| matches!(f.flyout.kind,FlyoutKind::Windows(_))) => {
                use super::messages::Target;
                use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState,VK_SHIFT,VK_SPACE,VK_TAB};
                let f = self.flyout.as_mut()?;
                let key = wp.0 as u16;
                if [VK_TAB.0,VK_UP.0,VK_DOWN.0].contains(&key) {
                    let tab = key == VK_TAB.0;
                    let choices: Vec<_> = f.rows.iter().flat_map(|&hwnd| {
                        [Some(Target::Window(hwnd,false)),tab.then_some(Target::Window(hwnd,true))].into_iter().flatten()
                    }).collect();
                    f.navigate(&choices, key == VK_UP.0 || (tab && unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 }));
                    self.draw_windows_flyout(self.flyout.as_ref()?);
                } else if [VK_RETURN.0,VK_SPACE.0].contains(&key) {
                    if lp.0 & (1 << 30) == 0 && let Some(Target::Window(hwnd,close)) = f.focus.as_ref()
                        && f.rows.contains(hwnd) && self.tasks.window(*hwnd).is_some() {
                        let (hwnd,close,bar) = (*hwnd,*close,f.bar);
                        if close { self.close_task(hwnd); }
                        else { self.focus_with_card(hwnd,bar,None); self.close_flyout(); }
                    }
                } else { return None; }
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
                        // Capture the launcher while the flyout still owns the click.
                        self.focus_with_card(f.rows[r], f.bar, None);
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

    /// `HSHELL_GETMINRECT`: a window is minimising or coming back; it
    /// animates into (or out of) its app's button on the first dock (or
    /// "more").
    pub(super) fn min_rect(&mut self, lp: isize) -> LRESULT {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_own_windows_take_the_icon_from_our_program() {
        let own = r"E:\app\deskmate.exe";
        let pkg = r"shell:AppsFolder\Deskmate!App".to_string();
        // Someone else's app: pin, then its app id, then its program.
        assert_eq!(icon_order(Some("pin".into()), Some(pkg.clone()), r"C:\x.exe", own), ["pin".to_string(), pkg.clone(), r"C:\x.exe".to_string()]);
        // Ours (any letter case): the program first.
        assert_eq!(icon_order(None, Some(pkg), r"e:\APP\Deskmate.exe", own)[0], r"e:\APP\Deskmate.exe");
    }
}
