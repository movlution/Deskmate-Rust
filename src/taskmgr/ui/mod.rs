//! Full Deskmate Task Manager UI controller and root Direct2D renderer:
//! left navigation rail (7 tabs), live search bar, contextual primary toolbar,
//! feedback banner with UAC retry, themed context menu, Run/Affinity/Confirm
//! modals, icon cache, and keyboard navigation.

mod performance;
mod processes;
mod tables;
mod updates;
mod view;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_F5, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
};

use crate::config::{Config, Rgba, TaskUpdateSpeed};
use crate::events::{AppEvent, EventSender};
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::platform::process::PriorityClass;
use crate::search::shell::Shell;
use crate::taskmgr::calc::{ProcId, ProcessFilter, ProcessStatus, SortCol, SortDir, collect_process_tree, fmt_bytes_short, fmt_mhz, fmt_uptime};
use crate::taskmgr::endtask::{self, ProcessCmd};
use crate::taskmgr::panel::History;
use crate::taskmgr::sampler::{FullPage, FullSample, FullSampler};
use crate::taskmgr::services::{ServiceItem, ServiceOp, ServiceStatus};
use crate::taskmgr::startup::StartupItem;
use crate::ui::field::Field;

pub(super) const ROW_H: f32 = 30.0;
pub(super) const GLYPH_APP: char = '\u{ECAA}';
pub(super) const GLYPH_CHEVRON_RIGHT: char = '\u{E76C}';
pub(super) const GLYPH_CHEVRON_DOWN: char = '\u{E70D}';
const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_REFRESH: char = '\u{E72C}';
const GLYPH_PAUSE: char = '\u{E769}';
const GLYPH_PLAY: char = '\u{E768}';
const GLYPH_ADD: char = '\u{E710}';
const GLYPH_PIN: char = '\u{E718}';
const GLYPH_OPEN: char = '\u{E8A7}';

pub(super) const C_MEM: Rgba = Rgba(0xB3, 0x8C, 0xFF, 0xFF);
pub(super) const C_NPU: Rgba = Rgba(0x4D, 0xD0, 0xC3, 0xFF);
pub(super) const C_GPU: Rgba = Rgba(0x5C, 0xE0, 0x8A, 0xFF);
pub(super) const C_DISK: Rgba = Rgba(0xFF, 0xB8, 0x4D, 0xFF);
pub(super) const C_NET: Rgba = Rgba(0x4D, 0xA6, 0xFF, 0xFF);
pub(super) const C_HOT: Rgba = Rgba(0xFF, 0xB8, 0x4D, 0xFF);
pub(super) const C_DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
pub(super) const C_OK: Rgba = Rgba(0x5C, 0xE0, 0x8A, 0xFF);

const ICON_CACHE_MAX: usize = 160;
const ICON_INFLIGHT_MAX: usize = 8;

pub(super) fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

pub(super) fn heat_color(frac: f32, accent: Rgba) -> Rgba {
    let f = frac.clamp(0.0, 1.0);
    if f < 0.02 {
        Rgba(0, 0, 0, 0)
    } else if f < 0.25 {
        faint(accent, 0x1A)
    } else if f < 0.60 {
        faint(C_HOT, 0x30)
    } else {
        faint(C_DANGER, 0x44)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub(super) enum PerfTarget {
    #[default]
    Cpu,
    Memory,
    Disk(usize),
    Net(usize),
    Gpu(usize),
    Npu,
}

#[derive(Default)]
pub(super) struct GpuHist {
    pub(super) overall: History,
    pub(super) d3d: History,
    pub(super) copy: History,
    pub(super) decode: History,
    pub(super) encode: History,
}

#[derive(Clone, Debug)]
pub(super) enum FullHit {
    Nav(FullPage),
    SearchFocus,
    SearchClear,
    PrimaryAction,
    TogglePause,
    Refresh,
    CycleSpeed,
    TogglePinTop,
    OpenRunModal,
    OpenWinTaskMgr,
    ToggleSystemReplace(bool),
    SetFilter(ProcessFilter),
    ToggleGrouped,
    Sort(SortCol),
    SelectRow(String),
    ToggleGroup(String),
    ToggleUser(u32),
    SelectPerf(PerfTarget),
    ToggleCpuCores,
    DismissBanner,
    BannerElevate,
    MenuAction(MenuChoice),
    MenuClose,
    ModalBackdrop,
    ModalClose,
    ModalConfirm,
    ModalInput,
    ModalToggleAdmin,
    ModalToggleCore(usize),
    ModalQuickCmd(&'static str),
    Noop,
}

#[derive(Clone, Debug)]
pub(super) enum MenuChoice {
    EndTask(bool),
    EndTree,
    Restart,
    Suspend(bool),
    Efficiency(bool),
    OpenPriorityMenu,
    BackToMainMenu,
    Priority(PriorityClass),
    OpenAffinity,
    OpenLocation(String),
    Properties(String),
    SearchOnline(String),
    StartupToggle(bool),
    ServiceOp(ServiceOp),
    GoToDetails(u32),
    OpenServicesMsc,
    SessionControl(u32, bool),
}

#[derive(Clone, Debug)]
struct MenuItem {
    label: String,
    choice: MenuChoice,
    enabled: bool,
    sep_before: bool,
}

#[derive(Clone, Debug)]
struct ContextMenu {
    x: f32,
    y: f32,
    items: Vec<MenuItem>,
}

#[derive(Clone, Debug)]
enum Modal {
    RunNewTask { elevated: bool },
    SetAffinity { name: String, id: ProcId, mask: usize, sys_mask: usize },
    Confirm { title: String, detail: String, confirm_label: String, cmd: ProcessCmd },
}

#[derive(Clone, Debug)]
enum BannerKind {
    Success,
    Error,
    NeedsElevation { tool: String, args: String },
}

#[derive(Clone, Debug)]
struct Banner {
    text: String,
    kind: BannerKind,
}

pub struct FullTaskMgr {
    sampler: Option<FullSampler>,
    generation: u64,
    page: FullPage,
    // Redraws borrow the same snapshot even when the page updates its hit regions.
    sample: Option<Arc<FullSample>>,
    startup_items: Vec<StartupItem>,
    service_items: Vec<ServiceItem>,

    pub(super) hist_cpu: History,
    pub(super) hist_cpu_kernel: History,
    pub(super) hist_cores: Vec<History>,
    pub(super) hist_mem: History,
    pub(super) hist_npu: History,
    pub(super) hist_disks: HashMap<String, (History, History, History)>,
    pub(super) hist_nets: HashMap<u64, (History, History)>,
    pub(super) hist_gpus: HashMap<(u32, u32), GpuHist>,

    pub(super) icons: HashMap<String, Option<ID2D1Bitmap1>>,
    icons_worker: Option<Shell>,
    icons_pending: HashSet<String>,

    pub(super) search: Field,
    pub(super) search_focused: bool,
    pub(super) filter: ProcessFilter,
    pub(super) grouped: bool,
    pub(super) expanded_groups: HashSet<String>,
    pub(super) expanded_users: HashSet<u32>,
    pub(super) selected_row: Option<String>,
    pub(super) visible_keys: Vec<String>,
    pub(super) sort_col: SortCol,
    pub(super) sort_dir: SortDir,
    pub(super) scroll: f32,
    pub(super) max_scroll: f32,
    pub(super) list_rect: RectF,

    pub(super) perf_target: PerfTarget,
    pub(super) cpu_per_core_view: bool,

    pub(super) ctrl_held: bool,
    speed: TaskUpdateSpeed,
    paused_manual: bool,
    always_on_top: bool,
    replace_windows: bool,
    ifeo_state: crate::taskmgr::ifeo::SystemReplaceState,

    pending_action: Option<String>,
    banner: Option<Banner>,
    menu: Option<ContextMenu>,
    modal: Option<Modal>,
    run_field: Field,

    hits: Vec<(RectF, FullHit)>,
    hovered: Option<usize>,
    last_area: RectF,
    tx: Option<EventSender>,
}

impl Default for FullTaskMgr {
    fn default() -> Self {
        Self::new()
    }
}

impl FullTaskMgr {
    pub fn new() -> Self {
        Self {
            sampler: None,
            generation: 0,
            page: FullPage::Processes,
            sample: None,
            startup_items: Vec::new(),
            service_items: Vec::new(),
            hist_cpu: History::default(),
            hist_cpu_kernel: History::default(),
            hist_cores: Vec::new(),
            hist_mem: History::default(),
            hist_npu: History::default(),
            hist_disks: HashMap::new(),
            hist_nets: HashMap::new(),
            hist_gpus: HashMap::new(),
            icons: HashMap::new(),
            icons_worker: None,
            icons_pending: HashSet::new(),
            search: Field::default(),
            search_focused: false,
            filter: ProcessFilter::All,
            grouped: true,
            expanded_groups: HashSet::new(),
            expanded_users: HashSet::new(),
            selected_row: None,
            visible_keys: Vec::new(),
            sort_col: SortCol::Cpu,
            sort_dir: SortDir::Desc,
            scroll: 0.0,
            max_scroll: 0.0,
            list_rect: RectF::default(),
            perf_target: PerfTarget::Cpu,
            cpu_per_core_view: false,
            ctrl_held: false,
            speed: TaskUpdateSpeed::Normal,
            paused_manual: false,
            always_on_top: false,
            replace_windows: false,
            ifeo_state: crate::taskmgr::ifeo::SystemReplaceState::Inactive,
            pending_action: None,
            banner: None,
            menu: None,
            modal: None,
            run_field: Field::default(),
            hits: Vec::new(),
            hovered: None,
            last_area: RectF::default(),
            tx: None,
        }
    }

    pub fn open(&mut self, cfg: &Config, tx: EventSender) {
        self.speed = cfg.taskmgr.update_speed;
        self.always_on_top = cfg.taskmgr.always_on_top;
        self.replace_windows = cfg.taskmgr.replace_windows;
        self.ifeo_state = crate::taskmgr::ifeo::status();
        self.tx = Some(tx.clone());
        if self.sampler.is_none() {
            let eff_speed = if self.paused_manual { TaskUpdateSpeed::Paused } else { self.speed };
            let sampler = FullSampler::start(tx, self.page, eff_speed);
            self.generation = sampler.generation();
            self.sampler = Some(sampler);
        }
    }

    pub fn close(&mut self) {
        if let Some(s) = self.sampler.take() {
            s.stop();
        }
        self.icons_worker = None;
        self.icons_pending.clear();
        self.menu = None;
        self.modal = None;
        self.pending_action = None;
        self.ctrl_held = false;
    }

    pub fn apply_config(&mut self, cfg: &Config) {
        self.speed = cfg.taskmgr.update_speed;
        self.always_on_top = cfg.taskmgr.always_on_top;
        self.replace_windows = cfg.taskmgr.replace_windows;
        if let Some(s) = &self.sampler {
            s.set_speed(if self.paused_manual { TaskUpdateSpeed::Paused } else { self.speed });
        }
    }

    pub fn set_minimized(&mut self, minimized: bool) {
        if let Some(s) = &self.sampler {
            s.set_minimized(minimized);
        }
    }

    pub fn working(&self) -> bool {
        self.pending_action.is_some()
    }

    #[cfg(test)]
    pub fn always_on_top(&self) -> bool {
        self.always_on_top
    }

    pub fn on_click(&mut self, x: f32, y: f32, right: bool, double: bool) -> bool {
        if right {
            if self.modal.is_some() {
                return false;
            }
            // Select row under pointer first, then build contextual menu.
            if let Some((_, FullHit::SelectRow(key))) = self.hits.iter().rev().find(|(r, h)| r.contains(x, y) && matches!(h, FullHit::SelectRow(_))).cloned() {
                self.selected_row = Some(key);
                self.open_context_menu(x, y);
                return true;
            }
            return self.menu.take().is_some();
        }

        let Some(hit) = self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h.clone()) else {
            self.search_focused = false;
            return self.menu.take().is_some();
        };
        if !matches!(hit, FullHit::SearchFocus) {
            self.search_focused = false;
        }
        if double && let FullHit::SelectRow(ref key) = hit {
            if self.page == FullPage::Processes && !key.starts_with("pid:") {
                if !self.expanded_groups.remove(key) {
                    self.expanded_groups.insert(key.clone());
                }
                return true;
            }
            if self.page == FullPage::Users && key.starts_with("user:")
                && let Ok(sid) = key["user:".len()..].parse::<u32>()
            {
                if !self.expanded_users.remove(&sid) {
                    self.expanded_users.insert(sid);
                }
                return true;
            }
        }
        self.handle_hit(hit)
    }

    pub fn on_move(&mut self, x: f32, y: f32) -> bool {
        let next = self.hits.iter().rposition(|(r, _)| r.contains(x, y));
        let changed = next != self.hovered;
        self.hovered = next;
        changed
    }

    pub fn on_leave(&mut self) -> bool {
        self.hovered.take().is_some()
    }

    pub(crate) fn cursor_target(&self) -> crate::window::cursor::Target {
        match self.hovered.and_then(|i| self.hits.get(i)) {
            Some((_, FullHit::SearchFocus | FullHit::ModalInput)) => crate::window::cursor::Target::Text,
            Some((_, FullHit::Noop | FullHit::MenuClose | FullHit::ModalBackdrop)) | None => crate::window::cursor::Target::Arrow,
            Some(_) => crate::window::cursor::Target::Button,
        }
    }

    pub fn on_wheel(&mut self, x: f32, y: f32, delta: i32) -> bool {
        if !self.list_rect.contains(x, y) || self.max_scroll <= 0.0 {
            return false;
        }
        let next = (self.scroll - (delta as f32 / 120.0) * ROW_H * 3.0).clamp(0.0, self.max_scroll);
        let changed = (next - self.scroll).abs() > 0.5;
        self.scroll = next;
        changed
    }

    pub fn on_key(&mut self, key: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
        if ctrl && key == VIRTUAL_KEY(b'F' as u16) {
            if self.page != FullPage::Performance {
                self.search_focused = true;
                return true;
            }
        }
        if ctrl && key == VIRTUAL_KEY(b'N' as u16) {
            self.open_run_modal();
            return true;
        }
        if key == VK_F5 {
            if let Some(s) = &self.sampler {
                s.refresh_now();
            }
            return true;
        }
        if ctrl && key == VK_TAB {
            let idx = FullPage::ALL.iter().position(|&p| p == self.page).unwrap_or(0);
            let next = if shift { (idx + FullPage::ALL.len() - 1) % FullPage::ALL.len() } else { (idx + 1) % FullPage::ALL.len() };
            self.switch_page(FullPage::ALL[next]);
            return true;
        }
        if key == VK_ESCAPE {
            if self.modal.take().is_some() {
                return true;
            }
            if self.menu.take().is_some() {
                return true;
            }
            if !self.search.text.is_empty() {
                self.search.text.clear();
                self.scroll = 0.0;
                return true;
            }
            if self.search_focused {
                self.search_focused = false;
                return true;
            }
            return false;
        }
        if self.modal.is_some() {
            if key == VK_RETURN {
                return self.handle_hit(FullHit::ModalConfirm);
            }
            return false;
        }
        if !self.search_focused && !self.visible_keys.is_empty() {
            let cur = self.selected_row.as_ref().and_then(|k| self.visible_keys.iter().position(|v| v == k));
            let jump = match key {
                VK_DOWN => Some(cur.map_or(0, |i| (i + 1).min(self.visible_keys.len() - 1))),
                VK_UP => Some(cur.map_or(0, |i| i.saturating_sub(1))),
                VK_HOME => Some(0),
                VK_END => Some(self.visible_keys.len() - 1),
                VK_NEXT => Some(cur.map_or(0, |i| (i + 12).min(self.visible_keys.len() - 1))),
                VK_PRIOR => Some(cur.map_or(0, |i| i.saturating_sub(12))),
                _ => None,
            };
            if let Some(target) = jump {
                self.selected_row = Some(self.visible_keys[target].clone());
                let row_y = target as f32 * ROW_H;
                if row_y < self.scroll {
                    self.scroll = row_y;
                } else if row_y + ROW_H > self.scroll + self.list_rect.h {
                    self.scroll = (row_y + ROW_H - self.list_rect.h).max(0.0);
                }
                return true;
            }
            if (key == VK_RIGHT || key == VK_LEFT) && let Some(sel) = self.selected_row.clone() {
                if self.page == FullPage::Processes && !sel.starts_with("pid:") {
                    if key == VK_RIGHT {
                        self.expanded_groups.insert(sel);
                    } else {
                        self.expanded_groups.remove(&sel);
                    }
                    return true;
                }
            }
            if key == VIRTUAL_KEY(0x2E) {
                // VK_DELETE -> End task
                return self.run_primary_action();
            }
        }
        false
    }

    pub fn on_char(&mut self, c: char) -> bool {
        if let Some(Modal::RunNewTask { .. }) = &self.modal {
            if c == '\r' {
                return self.handle_hit(FullHit::ModalConfirm);
            }
            self.run_field.type_char(c);
            return true;
        }
        if self.search_focused {
            if c == '\r' {
                self.search_focused = false;
                return true;
            }
            self.search.type_char(c);
            self.scroll = 0.0;
            return true;
        }
        false
    }

    pub fn set_ctrl_held(&mut self, held: bool) -> bool {
        if self.ctrl_held == held {
            return false;
        }
        self.ctrl_held = held;
        true
    }

    fn switch_page(&mut self, page: FullPage) {
        if self.page == page {
            return;
        }
        self.page = page;
        self.scroll = 0.0;
        self.menu = None;
        self.hovered = None;
        self.selected_row = None;
        if let Some(s) = &self.sampler {
            s.set_page(page);
        }
    }

    fn handle_hit(&mut self, hit: FullHit) -> bool {
        match hit {
            FullHit::Nav(p) => self.switch_page(p),
            FullHit::SearchFocus => self.search_focused = true,
            FullHit::SearchClear => {
                self.search.text.clear();
                self.scroll = 0.0;
            }
            FullHit::PrimaryAction => return self.run_primary_action(),
            FullHit::TogglePause => {
                self.paused_manual = !self.paused_manual;
                if let Some(s) = &self.sampler {
                    s.set_speed(if self.paused_manual { TaskUpdateSpeed::Paused } else { self.speed });
                }
            }
            FullHit::Refresh => {
                if let Some(s) = &self.sampler {
                    s.refresh_now();
                }
            }
            FullHit::CycleSpeed => {
                self.speed = self.speed.next();
                self.paused_manual = self.speed == TaskUpdateSpeed::Paused;
                if let Some(s) = &self.sampler {
                    s.set_speed(self.speed);
                }
                if let Some(tx) = &self.tx {
                    tx.send(AppEvent::SaveTaskMgrSetting { key: "update_speed", value: format!("\"{}\"", self.speed.name()) });
                }
            }
            FullHit::TogglePinTop => {
                self.always_on_top = !self.always_on_top;
                if let Some(tx) = &self.tx {
                    tx.send(AppEvent::SaveTaskMgrSetting { key: "always_on_top", value: self.always_on_top.to_string() });
                }
            }
            FullHit::OpenRunModal => self.open_run_modal(),
            FullHit::OpenWinTaskMgr => endtask::open_task_manager(),
            FullHit::ToggleSystemReplace(enable) => {
                self.dispatch(ProcessCmd::SetSystemReplace(enable), tr("Updating Windows shortcut…").into());
            }
            FullHit::SetFilter(f) => {
                self.filter = f;
                self.scroll = 0.0;
            }
            FullHit::ToggleGrouped => {
                self.grouped = !self.grouped;
                self.scroll = 0.0;
            }
            FullHit::Sort(col) => {
                if self.sort_col == col {
                    self.sort_dir = self.sort_dir.flipped();
                } else {
                    self.sort_col = col;
                    self.sort_dir = if matches!(col, SortCol::Name | SortCol::User) { SortDir::Asc } else { SortDir::Desc };
                }
            }
            FullHit::SelectRow(key) => {
                self.selected_row = Some(key);
                self.menu = None;
            }
            FullHit::ToggleGroup(key) => {
                if !self.expanded_groups.remove(&key) {
                    self.expanded_groups.insert(key);
                }
            }
            FullHit::ToggleUser(sid) => {
                if !self.expanded_users.remove(&sid) {
                    self.expanded_users.insert(sid);
                }
            }
            FullHit::SelectPerf(t) => self.perf_target = t,
            FullHit::ToggleCpuCores => self.cpu_per_core_view = !self.cpu_per_core_view,
            FullHit::DismissBanner => self.banner = None,
            FullHit::BannerElevate => {
                if let Some(Banner { kind: BannerKind::NeedsElevation { tool, args }, .. }) = self.banner.take() {
                    self.dispatch(ProcessCmd::Elevate { tool, args }, tr("Requesting administrator permission…").into());
                }
            }
            FullHit::MenuAction(MenuChoice::OpenPriorityMenu) => {
                if self.menu.is_some() {
                    let current = self.selected_process_priority();
                    let protected = self.selected_process_target().is_none_or(|(_, _, prot)| prot);
                    let mut items = Vec::with_capacity(7);
                    items.push(MenuItem { label: format!("← {}", tr("Back")), choice: MenuChoice::BackToMainMenu, enabled: true, sep_before: false });
                    for (idx, pr) in PriorityClass::ALL.iter().copied().enumerate() {
                        let mark = if current == Some(pr) { "✓ " } else { "" };
                        items.push(MenuItem { label: format!("{mark}{}", tr(pr.label_key())), choice: MenuChoice::Priority(pr), enabled: !protected, sep_before: idx == 0 });
                    }
                    if let Some(menu) = &mut self.menu {
                        menu.items = items;
                    }
                    self.hovered = None;
                }
            }
            FullHit::MenuAction(MenuChoice::BackToMainMenu) => {
                if let Some((x, y)) = self.menu.as_ref().map(|m| (m.x, m.y)) {
                    self.open_context_menu(x, y);
                }
            }
            FullHit::MenuAction(choice) => {
                self.menu = None;
                self.hovered = None;
                self.run_menu_choice(choice);
            }
            FullHit::MenuClose => {
                self.menu = None;
                self.hovered = None;
            }
            FullHit::ModalBackdrop | FullHit::ModalClose => {
                self.modal = None;
                self.hovered = None;
            }
            FullHit::Noop | FullHit::ModalInput => return false,
            FullHit::ModalToggleAdmin => {
                if let Some(Modal::RunNewTask { elevated, .. }) = &mut self.modal {
                    *elevated = !*elevated;
                }
            }
            FullHit::ModalQuickCmd(cmd) => {
                self.run_field.text = cmd.to_string();
            }
            FullHit::ModalToggleCore(i) => {
                if let Some(Modal::SetAffinity { mask, .. }) = &mut self.modal {
                    *mask ^= 1usize << i;
                }
            }
            FullHit::ModalConfirm => {
                let Some(modal) = self.modal.take() else { return false };
                match modal {
                    Modal::RunNewTask { elevated, .. } => {
                        let cmdline = self.run_field.text.trim().to_string();
                        if !cmdline.is_empty() {
                            self.dispatch(ProcessCmd::RunNewTask { cmdline, elevated }, tr("Starting task…").into());
                        }
                    }
                    Modal::SetAffinity { name, id, mask, .. } => {
                        self.dispatch(ProcessCmd::SetAffinity { name, id, mask }, tr("Updating affinity…").into());
                    }
                    Modal::Confirm { cmd, .. } => {
                        self.dispatch(cmd, tr("Working…").into());
                    }
                }
            }
        }
        true
    }

    fn open_run_modal(&mut self) {
        self.run_field.text.clear();
        self.modal = Some(Modal::RunNewTask { elevated: false });
        self.hovered = None;
    }

    fn dispatch(&mut self, cmd: ProcessCmd, pending: String) {
        if let Some(tx) = self.tx.clone() {
            self.pending_action = Some(pending);
            endtask::dispatch_action(cmd, tx, self.generation);
        }
    }

    fn run_primary_action(&mut self) -> bool {
        match self.page {
            FullPage::Processes | FullPage::Details | FullPage::Users => {
                let Some((name, procs, protected)) = self.selected_process_target() else { return false };
                if protected {
                    return false;
                }
                self.dispatch(ProcessCmd::EndTask { name: name.clone(), procs, force: false }, trf("Ending {}…", &[&name]));
                true
            }
            FullPage::Performance => self.copy_perf_summary(),
            FullPage::AppHistory => {
                if let Some(s) = &self.sampler {
                    s.reset_history();
                    self.banner = Some(Banner { text: tr("Usage history cleared.").into(), kind: BannerKind::Success });
                }
                true
            }
            FullPage::Startup => {
                let Some(it) = self.selected_startup().cloned() else { return false };
                if it.disabled_by_policy {
                    return false;
                }
                let enable = !it.enabled;
                self.dispatch(ProcessCmd::StartupToggle { item: it.clone(), enable }, tr("Updating startup app…").into());
                true
            }
            FullPage::Services => {
                let Some(sv) = self.selected_service().cloned() else { return false };
                let op = if sv.status == ServiceStatus::Running { ServiceOp::Stop } else { ServiceOp::Start };
                self.dispatch(ProcessCmd::ServiceControl { name: sv.name, op }, tr("Updating service…").into());
                true
            }
        }
    }

    fn copy_perf_summary(&mut self) -> bool {
        let Some(s) = &self.sample else { return false };
        let summary = format!(
            "CPU: {} ({:.0}%, {})\nMemory: {} / {}\nUptime: {}\nProcesses: {}  Threads: {}  Handles: {}",
            s.specs.cpu.name,
            s.cpu,
            fmt_mhz(s.cpu_mhz),
            fmt_bytes_short(s.mem.used_phys),
            fmt_bytes_short(s.mem.total_phys),
            fmt_uptime(s.uptime_ms),
            s.mem.processes,
            s.mem.threads,
            s.mem.handles
        );
        if write_clipboard_text(&summary) {
            self.banner = Some(Banner { text: tr("Copied summary to clipboard.").into(), kind: BannerKind::Success });
        } else {
            self.banner = Some(Banner { text: tr("Couldn't copy to clipboard.").into(), kind: BannerKind::Error });
        }
        true
    }

    fn selected_process_target(&self) -> Option<(String, Vec<ProcId>, bool)> {
        let s = self.sample.as_ref()?;
        let sel = self.selected_row.as_deref()?;
        if let Some(pid_s) = sel.strip_prefix("pid:") {
            let pid = pid_s.parse::<u32>().ok()?;
            let entry = s.details.iter().find(|d| d.id.pid == pid)?;
            return Some((entry.display.clone(), vec![entry.id], entry.protected));
        }
        let group_key = if let Some(rest) = sel.strip_prefix("uapp:") {
            rest.split_once(':')?.1
        } else {
            sel
        };
        let g = s.groups.iter().find(|g| g.key == group_key)?;
        Some((g.display.clone(), g.procs(), g.protected))
    }

    fn selected_process_exe(&self) -> Option<String> {
        let s = self.sample.as_ref()?;
        let sel = self.selected_row.as_deref()?;
        if let Some(pid_s) = sel.strip_prefix("pid:") {
            let pid = pid_s.parse::<u32>().ok()?;
            return s.details.iter().find(|d| d.id.pid == pid)?.exe_path.clone();
        }
        let group_key = if let Some(rest) = sel.strip_prefix("uapp:") { rest.split_once(':')?.1 } else { sel };
        s.groups.iter().find(|g| g.key == group_key)?.exe_path.clone()
    }

    fn selected_process_efficiency(&self) -> bool {
        let Some(s) = self.sample.as_ref() else { return false };
        let Some(sel) = self.selected_row.as_deref() else { return false };
        if let Some(pid_s) = sel.strip_prefix("pid:") {
            let Ok(pid) = pid_s.parse::<u32>() else { return false };
            return s.details.iter().find(|d| d.id.pid == pid).is_some_and(|d| d.status == ProcessStatus::Efficiency);
        }
        let group_key = if let Some(rest) = sel.strip_prefix("uapp:") {
            let Some((_, k)) = rest.split_once(':') else { return false };
            k
        } else {
            sel
        };
        s.groups.iter().find(|g| g.key == group_key).is_some_and(|g| g.status == ProcessStatus::Efficiency)
    }

    fn selected_process_priority(&self) -> Option<PriorityClass> {
        let s = self.sample.as_ref()?;
        let sel = self.selected_row.as_deref()?;
        if let Some(pid_s) = sel.strip_prefix("pid:") {
            let pid = pid_s.parse::<u32>().ok()?;
            return s.details.iter().find(|d| d.id.pid == pid)?.priority;
        }
        let group_key = if let Some(rest) = sel.strip_prefix("uapp:") { rest.split_once(':')?.1 } else { sel };
        let g = s.groups.iter().find(|g| g.key == group_key)?;
        let first_pid = g.procs().first()?.pid;
        s.details.iter().find(|d| d.id.pid == first_pid)?.priority
    }

    fn selected_startup(&self) -> Option<&StartupItem> {
        let sel = self.selected_row.as_deref()?;
        self.startup_items.iter().find(|it| it.id == sel)
    }

    fn selected_service(&self) -> Option<&ServiceItem> {
        let sel = self.selected_row.as_deref()?.strip_prefix("svc:")?;
        self.service_items.iter().find(|sv| sv.name == sel)
    }

    fn open_context_menu(&mut self, x: f32, y: f32) {
        let mut items = Vec::new();
        match self.page {
            FullPage::Processes | FullPage::Details => {
                if let Some((name, procs, protected)) = self.selected_process_target() {
                    let exe = self.selected_process_exe();
                    let is_eff = self.selected_process_efficiency();
                    items.push(MenuItem { label: tr("End task").into(), choice: MenuChoice::EndTask(false), enabled: !protected, sep_before: false });
                    items.push(MenuItem { label: tr("Force end").into(), choice: MenuChoice::EndTask(true), enabled: !protected, sep_before: false });
                    items.push(MenuItem { label: tr("End process tree").into(), choice: MenuChoice::EndTree, enabled: !protected, sep_before: false });
                    if self.page == FullPage::Processes && let Some(first) = procs.first() {
                        items.push(MenuItem { label: tr("Go to details").into(), choice: MenuChoice::GoToDetails(first.pid), enabled: true, sep_before: true });
                    }
                    if let Some(path) = exe.clone() {
                        items.push(MenuItem { label: tr("Restart").into(), choice: MenuChoice::Restart, enabled: !protected, sep_before: false });
                        items.push(MenuItem { label: tr("Open file location").into(), choice: MenuChoice::OpenLocation(path.clone()), enabled: true, sep_before: true });
                        items.push(MenuItem { label: tr("Properties").into(), choice: MenuChoice::Properties(path), enabled: true, sep_before: false });
                    }
                    items.push(MenuItem { label: tr("Suspend").into(), choice: MenuChoice::Suspend(true), enabled: !protected, sep_before: true });
                    items.push(MenuItem { label: tr("Resume").into(), choice: MenuChoice::Suspend(false), enabled: !protected, sep_before: false });
                    let eff_lbl = if is_eff { tr("Turn off Efficiency mode") } else { tr("Efficiency mode") };
                    items.push(MenuItem { label: eff_lbl.into(), choice: MenuChoice::Efficiency(!is_eff), enabled: !protected, sep_before: true });
                    items.push(MenuItem { label: tr("Set priority…").into(), choice: MenuChoice::OpenPriorityMenu, enabled: !protected, sep_before: false });
                    items.push(MenuItem { label: tr("Set affinity").into(), choice: MenuChoice::OpenAffinity, enabled: !protected, sep_before: false });
                    items.push(MenuItem { label: tr("Search online").into(), choice: MenuChoice::SearchOnline(name), enabled: true, sep_before: true });
                }
            }
            FullPage::Startup => {
                if let Some(it) = self.selected_startup().cloned() {
                    let lbl = if it.enabled { tr("Disable") } else { tr("Enable") };
                    items.push(MenuItem { label: lbl.into(), choice: MenuChoice::StartupToggle(!it.enabled), enabled: !it.disabled_by_policy, sep_before: false });
                    if let Some(path) = it.exe_path {
                        items.push(MenuItem { label: tr("Open file location").into(), choice: MenuChoice::OpenLocation(path.clone()), enabled: true, sep_before: true });
                        items.push(MenuItem { label: tr("Properties").into(), choice: MenuChoice::Properties(path), enabled: true, sep_before: false });
                    }
                    items.push(MenuItem { label: tr("Search online").into(), choice: MenuChoice::SearchOnline(it.name), enabled: true, sep_before: true });
                }
            }
            FullPage::Services => {
                if let Some(sv) = self.selected_service().cloned() {
                    let running = sv.status == ServiceStatus::Running;
                    items.push(MenuItem { label: tr("Start").into(), choice: MenuChoice::ServiceOp(ServiceOp::Start), enabled: !running, sep_before: false });
                    items.push(MenuItem { label: tr("Stop").into(), choice: MenuChoice::ServiceOp(ServiceOp::Stop), enabled: running, sep_before: false });
                    items.push(MenuItem { label: tr("Restart").into(), choice: MenuChoice::ServiceOp(ServiceOp::Restart), enabled: running, sep_before: false });
                    if sv.pid > 0 {
                        items.push(MenuItem { label: tr("Go to details").into(), choice: MenuChoice::GoToDetails(sv.pid), enabled: true, sep_before: true });
                    }
                    items.push(MenuItem { label: tr("Open Services").into(), choice: MenuChoice::OpenServicesMsc, enabled: true, sep_before: true });
                }
            }
            FullPage::Users => {
                if let Some(sel) = self.selected_row.as_deref() {
                    if let Some(sid_s) = sel.strip_prefix("user:")
                        && let Ok(sid) = sid_s.parse::<u32>()
                    {
                        items.push(MenuItem { label: tr("Disconnect").into(), choice: MenuChoice::SessionControl(sid, false), enabled: true, sep_before: false });
                        items.push(MenuItem { label: tr("Sign out").into(), choice: MenuChoice::SessionControl(sid, true), enabled: true, sep_before: false });
                    } else if self.selected_process_target().is_some_and(|(_, _, prot)| !prot) {
                        items.push(MenuItem { label: tr("End task").into(), choice: MenuChoice::EndTask(false), enabled: true, sep_before: false });
                    }
                }
            }
            _ => {}
        }
        if !items.is_empty() {
            self.menu = Some(ContextMenu { x, y, items });
            self.hovered = None;
        }
    }

    fn run_menu_choice(&mut self, choice: MenuChoice) {
        match choice {
            MenuChoice::EndTask(force) => {
                if let Some((name, procs, false)) = self.selected_process_target() {
                    self.dispatch(ProcessCmd::EndTask { name: name.clone(), procs, force }, trf("Ending {}…", &[&name]));
                }
            }
            MenuChoice::EndTree => {
                if let (Some((name, procs, false)), Some(s)) = (self.selected_process_target(), self.sample.as_ref()) {
                    let mut tree = Vec::new();
                    for root in procs {
                        for id in collect_process_tree(root, &s.details) {
                            if !tree.contains(&id) {
                                tree.push(id);
                            }
                        }
                    }
                    self.dispatch(ProcessCmd::EndTree { name: name.clone(), procs: tree }, trf("Ending {}…", &[&name]));
                }
            }
            MenuChoice::Restart => {
                if let (Some((name, procs, false)), Some(exe_path)) = (self.selected_process_target(), self.selected_process_exe()) {
                    self.dispatch(ProcessCmd::Restart { name: name.clone(), procs, exe_path }, trf("Restarting {}…", &[&name]));
                }
            }
            MenuChoice::Suspend(suspend) => {
                if let Some((name, procs, false)) = self.selected_process_target() {
                    self.dispatch(ProcessCmd::Suspend { name, procs, suspend }, tr("Working…").into());
                }
            }
            MenuChoice::Efficiency(enable) => {
                if let Some((name, procs, false)) = self.selected_process_target() {
                    self.dispatch(ProcessCmd::SetEfficiency { name, procs, enable }, tr("Working…").into());
                }
            }
            MenuChoice::OpenPriorityMenu | MenuChoice::BackToMainMenu => {}
            MenuChoice::Priority(priority) => {
                if let Some((name, procs, false)) = self.selected_process_target() {
                    self.dispatch(ProcessCmd::SetPriority { name, procs, priority }, tr("Working…").into());
                }
            }
            MenuChoice::OpenAffinity => {
                if let Some((name, procs, false)) = self.selected_process_target()
                    && let Some(&id) = procs.first()
                    && let Some((mask, sys_mask)) = crate::platform::process::process_affinity(id)
                {
                    self.modal = Some(Modal::SetAffinity { name, id, mask, sys_mask });
                    self.hovered = None;
                }
            }
            MenuChoice::OpenLocation(p) => self.dispatch(ProcessCmd::OpenLocation(p), tr("Opening…").into()),
            MenuChoice::Properties(p) => self.dispatch(ProcessCmd::Properties(p), tr("Opening…").into()),
            MenuChoice::SearchOnline(q) => self.dispatch(ProcessCmd::SearchOnline(q), tr("Opening…").into()),
            MenuChoice::StartupToggle(enable) => {
                if let Some(it) = self.selected_startup().cloned() {
                    self.dispatch(ProcessCmd::StartupToggle { item: it, enable }, tr("Updating startup app…").into());
                }
            }
            MenuChoice::ServiceOp(op) => {
                if let Some(sv) = self.selected_service().cloned() {
                    self.dispatch(ProcessCmd::ServiceControl { name: sv.name, op }, tr("Updating service…").into());
                }
            }
            MenuChoice::GoToDetails(pid) => {
                self.switch_page(FullPage::Details);
                self.selected_row = Some(format!("pid:{pid}"));
            }
            MenuChoice::OpenServicesMsc => crate::platform::shell::open_target("services.msc"),
            MenuChoice::SessionControl(sid, logoff) => {
                let title = if logoff { tr("Sign out user?") } else { tr("Disconnect user?") };
                let detail = if logoff { tr("Unsaved work in that session may be lost.") } else { tr("That session will remain running in the background.") };
                self.modal = Some(Modal::Confirm {
                    title: title.into(),
                    detail: detail.into(),
                    confirm_label: (if logoff { tr("Sign out") } else { tr("Disconnect") }).into(),
                    cmd: ProcessCmd::SessionControl { session_id: sid, logoff },
                });
                self.hovered = None;
            }
        }
    }
}

fn write_clipboard_text(text: &str) -> bool {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * 2;
        let ok = if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
            let ptr = GlobalLock(hmem) as *mut u8;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr, bytes);
                let _ = GlobalUnlock(hmem);
                SetClipboardData(CF_UNICODETEXT, Some(windows::Win32::Foundation::HANDLE(hmem.0))).is_ok()
            } else {
                let _ = HGLOBAL(hmem.0);
                false
            }
        } else {
            false
        };
        let _ = CloseClipboard();
        ok
    }
}

#[cfg(test)]
mod tests;
