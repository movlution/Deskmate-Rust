//! Primary-monitor desktop surface. Never parent into Explorer or change the wallpaper.
mod art;
mod model;
mod worker;
use std::{cell::RefCell, collections::HashMap, sync::Once, time::Instant};
use windows::{
    Foundation::Numerics::Vector2,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Direct2D::ID2D1Bitmap1,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{Result, w},
};
use crate::{
    platform::clock,
    time::date::{Day, Month},
    calendar::feeds,
    calendar::marks::DayMarks,
    calendar::panel::DesktopAddError,
    calendar::remind,
    config::{Config, IconStyle, Rgba, Theme},
    events::{AppEvent, DesktopCmd, EventSender},
    i18n::{tr, trf},
    layout::{RectF, RectI},
    panels::PanelId,
    render::{device::RenderDevice, image::upload_pbgra, island::IslandVisual},
    ui::painter::{TextCache, draw_on},
};
use worker::{Job, Reply, Worker};

pub(crate) use model::ProductivityData;

const READY: u32 = WM_APP + 1;
const NOTICE: usize = 3;
const FRAME: usize = 1;
const CLOCK: usize = 2;

thread_local! {
    static HOST: RefCell<Option<Desktop>> = const { RefCell::new(None) };
    static SINKING_FOR_RESTORE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn is_active() -> bool {
    HOST.with(|slot| slot.try_borrow().is_ok_and(|s| s.is_some()))
}

pub(crate) fn owns_hwnd(h: isize) -> bool {
    HOST.with(|slot| slot.try_borrow().is_ok_and(|s| s.as_ref().is_some_and(|d| d.window.0.0 as isize == h)))
}

pub(crate) fn is_folded() -> bool {
    HOST.with(|slot| slot.try_borrow().is_ok_and(|s| s.as_ref().is_some_and(|d| d.folded)))
}

pub(crate) fn reveal_for_show_desktop() {
    let target = HOST.with(|slot| {
        let Ok(mut s) = slot.try_borrow_mut() else { return None };
        let h = s.as_mut()?;
        if h.folded {
            h.folded = false;
            h.reset();
            h.paint();
        }
        Some((h.window.0, h.r))
    });
    if let Some((hwnd, r)) = target {
        unsafe {
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.width(), r.height(), SWP_SHOWWINDOW | SWP_NOACTIVATE);
        }
        crate::platform::win_facts::focus_own_window(hwnd, false);
    }
}

pub(crate) fn ensure_above_shell_desktop() {
    let target = HOST.with(|slot| {
        let Ok(s) = slot.try_borrow() else { return None };
        let h = s.as_ref()?;
        (!h.folded).then_some(h.window.0)
    });
    if let Some(hwnd) = target
        && crate::platform::win_facts::window_covered_by_shell_desktop(hwnd)
    {
        unsafe {
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

pub(crate) fn sink_for_restore() {
    let hwnd = HOST.with(|slot| slot.try_borrow().ok().and_then(|s| s.as_ref().map(|d| d.window.0)));
    if let Some(hwnd) = hwnd {
        SINKING_FOR_RESTORE.set(true);
        let anchor = crate::platform::win_facts::desktop_restore_anchor(hwnd);
        unsafe {
            let _ = SetWindowPos(hwnd, Some(anchor), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        SINKING_FOR_RESTORE.set(false);
    }
}

pub(crate) fn stop() {
    HOST.with(|slot| {
        if let Ok(mut s) = slot.try_borrow_mut() {
            s.take();
        }
    });
    super::numkeys::set_show_desktop_key(false);
}

pub(crate) fn enabled(c: &Config, paused: bool) -> bool {
    !paused && c.taskbar.enabled && !c.taskbar.preview && c.taskbar.desktop_launcher && c.is_stock_balatro()
}

pub(crate) fn sync(c: &Config, paused: bool, dev: &RenderDevice, tx: &EventSender) {
    if !enabled(c, paused) {
        return stop();
    }
    let Some(r) = crate::monitors::enumerate().into_iter().find(|m| m.primary).map(|m| m.rect) else { return stop() };
    HOST.with(|slot| {
        let Ok(mut s) = slot.try_borrow_mut() else { return };
        if s.as_ref().is_some_and(|h| h.r != r) {
            s.take();
        }
        if s.is_none() {
            match Desktop::new(dev, r, c, tx.clone()) {
                Ok(h) => *s = Some(h),
                Err(e) => {
                    crate::log::debug(&format!("desktop launcher: {e}"));
                    return;
                }
            }
        }
        if let Some(h) = s.as_mut() {
            h.tx = tx.clone();
            h.pace = c.taskbar.speed.pace();
            h.casino = c.taskbar.icon_style == IconStyle::Casino;
            h.motion = h.casino && crate::window::motion::enabled();
            let pins = c.taskbar.pinned.clone().unwrap_or_default();
            if h.pins != pins {
                h.pins = pins;
                let _ = h.worker.tx.try_send(Job::Scan);
                h.rebuild();
            }
            h.paint();
        }
    });
    super::numkeys::set_show_desktop_key(super::enabled() && is_active());
}

pub(crate) fn sync_productivity(data: ProductivityData, calendar_events_changed: bool) {
    HOST.with(|slot| {
        let Ok(mut s) = slot.try_borrow_mut() else { return };
        let Some(h) = s.as_mut() else { return };
        let changed = h.prod != data || calendar_events_changed;
        if !changed {
            return;
        }
        let reminders_changed = h.prod.reminders != data.reminders;
        h.prod = data;
        if h.prod.todos.iter().all(|t| !t.done) {
            h.todo_confirm_clear = false;
            h.todo_show_done = false;
        }
        if let Some(open_idx) = h.note_open
            && !h.prod.notes.iter().any(|(idx, _)| *idx == open_idx)
        {
            h.note_open = None;
            h.note_scroll = 0.;
        }
        if calendar_events_changed || reminders_changed {
            h.rebuild_cal_cache();
        }
        h.paint();
    })
}

pub(crate) fn on_todo_add_result(ok: bool) {
    HOST.with(|slot| {
        let Ok(mut s) = slot.try_borrow_mut() else { return };
        let Some(h) = s.as_mut() else { return };
        h.apply_todo_add_result(ok);
        h.paint();
    })
}

pub(crate) fn on_note_add_result(ok: bool) {
    HOST.with(|slot| {
        let Ok(mut s) = slot.try_borrow_mut() else { return };
        let Some(h) = s.as_mut() else { return };
        h.apply_note_add_result(ok);
        h.paint();
    })
}

pub(crate) fn on_reminder_add_result(result: std::result::Result<(Day, usize), DesktopAddError>) {
    HOST.with(|slot| {
        let Ok(mut s) = slot.try_borrow_mut() else { return };
        let Some(h) = s.as_mut() else { return };
        h.apply_reminder_add_result(result);
        h.paint();
    })
}

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

#[derive(PartialEq, Clone, Copy, Debug)]
enum Hit {
    Card(usize),
    Tab(usize),
    Prev,
    Next,
    Search,
    Fold,
    CalPrev,
    CalNext,
    CalToday,
    CalOpen,
    CalDay(usize),
    CalClearMarks,
    CalSubmit,
    CalRemoveRem(usize),
    CalInput,
    NoteInput,
    NoteOpenFull,
    NoteBack,
    NoteSelect(usize),
    NoteCheck(usize),
    NoteRetry,
    TodoInput,
    TodoFilter,
    TodoOpenFull,
    TodoToggle(usize),
    TodoRemove(usize),
    TodoShowDone,
    TodoClearDone,
    TodoRetry,
}

struct Desktop {
    dev: RenderDevice,
    tx: EventSender,
    visual: IslandVisual,
    text: TextCache,
    theme: Theme,
    wall: ID2D1Bitmap1,
    r: RectI,
    scale: f32,
    offset: (f32, f32),
    window: Window,
    worker: Worker,
    apps: Vec<(String, String)>,
    pins: Vec<String>,
    icons: HashMap<String, Option<ID2D1Bitmap1>>,
    loaded: bool,
    busy: usize,
    order: Vec<usize>,
    page: usize,
    tab: usize,
    query: String,
    high: Option<u16>,
    sel: usize,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    press_point: (f32, f32),
    failed: bool,
    point: (f32, f32),
    focus: bool,
    input: model::InputTarget,
    folded: bool,
    motion: bool,
    casino: bool,
    pace: f32,
    deal: Option<Instant>,
    change: Option<Instant>,
    // Only indices in the current catalog. Rebuilding always drops the outgoing page.
    fade: Option<(Instant, Vec<usize>)>,
    from: [f32; 5],
    hit: Option<(usize, Instant)>,
    pending: Option<String>,
    message: Option<(String, Instant)>,
    minute: String,
    date: String,
    animating: bool,
    hits: Vec<(Hit, RectF)>,
    // Productivity state
    prod: ProductivityData,
    cal_today: Day,
    cal_month: Month,
    cal_marks: DayMarks,
    cal_week_starts: u8,
    cal_days: [Day; 42],
    cal_dots: [Vec<Rgba>; 42],
    cal_agenda: Vec<model::AgendaItem>,
    cal_next: Option<(String, String)>,
    cal_wheel: i32,
    cal_scroll: f32,
    cal_input: String,
    cal_error: Option<&'static str>,
    cal_notice: Option<(String, Instant)>,
    note_open: Option<usize>,
    note_scroll: f32,
    note_input: String,
    note_error: Option<&'static str>,
    todo_filter: model::TodoFilter,
    todo_show_done: bool,
    todo_confirm_clear: bool,
    todo_scroll: f32,
    todo_input: String,
    todo_error: Option<&'static str>,
}

impl Desktop {
    fn new(dev: &RenderDevice, r: RectI, c: &Config, tx: EventSender) -> Result<Self> {
        let class = w!("DeskmateDesktop");
        let instance = unsafe { GetModuleHandleW(None)? };
        static ONCE: Once = Once::new();
        ONCE.call_once(|| unsafe {
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            });
        });
        let (w, h) = (r.width(), r.height());
        let window = Window(unsafe {
            CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP, class, w!("Deskmate Desktop"), WS_POPUP, r.left, r.top, w, h, None, None, Some(instance.into()), None)?
        });
        let hwnd = window.0;
        let mut visual = IslandVisual::new(dev, hwnd)?;
        visual.resize_content(dev, w as f32, h as f32)?;
        visual.set_shape(Vector2 { x: w as f32, y: h as f32 }, Vector2 { x: 0., y: 0. }, 0., None, 0., false)?;
        visual.snap_pop(true)?;
        visual.set_content_opacity(1.)?;
        let scale = (w as f32 / 1440.).min(h as f32 / 810.);
        let offset = ((w as f32 / scale - 1440.) / 2., (h as f32 / scale - 810.) / 2.);
        let worker = Worker::start(hwnd.0 as isize).map_err(|_| windows::core::Error::from_thread())?;
        let _ = worker.tx.try_send(Job::Scan);

        let today = clock::today();
        let ws = clock::week_start();
        let month = Month::of(today);
        let mut this = Self {
            dev: dev.clone(),
            tx,
            visual,
            text: TextCache::default(),
            theme: c.active_theme().clone(),
            wall: art::wall(dev)?,
            r,
            scale,
            offset,
            window,
            worker,
            apps: vec![],
            pins: c.taskbar.pinned.clone().unwrap_or_default(),
            icons: HashMap::new(),
            loaded: false,
            busy: 0,
            order: vec![],
            page: 0,
            tab: 0,
            query: String::new(),
            high: None,
            sel: 0,
            hover: None,
            pressed: None,
            press_point: (0., 0.),
            failed: false,
            point: (720., 405.),
            focus: false,
            input: model::InputTarget::Search,
            folded: false,
            motion: false,
            casino: false,
            pace: 1.,
            deal: None,
            change: None,
            fade: None,
            from: [0.; 5],
            hit: None,
            pending: None,
            message: None,
            minute: String::new(),
            date: String::new(),
            animating: false,
            hits: Vec::new(),
            prod: ProductivityData::default(),
            cal_today: today,
            cal_month: month,
            cal_marks: DayMarks::new(today),
            cal_week_starts: ws,
            cal_days: month.grid(ws),
            cal_dots: std::array::from_fn(|_| Vec::new()),
            cal_agenda: Vec::new(),
            cal_next: None,
            cal_wheel: 0,
            cal_scroll: 0.,
            cal_input: String::new(),
            cal_error: None,
            cal_notice: None,
            note_open: None,
            note_scroll: 0.,
            note_input: String::new(),
            note_error: None,
            todo_filter: model::TodoFilter::Open,
            todo_show_done: false,
            todo_confirm_clear: false,
            todo_scroll: 0.,
            todo_input: String::new(),
            todo_error: None,
        };
        this.rebuild_cal_cache();
        this.clock();
        this.draw()?;
        unsafe {
            SetWindowPos(hwnd, Some(crate::platform::win_facts::desktop_insert_after(hwnd)), r.left, r.top, w, h, SWP_SHOWWINDOW | SWP_NOACTIVATE)?;
        }
        Ok(this)
    }

    fn rebuild_cal_cache(&mut self) {
        self.cal_days = self.cal_month.grid(self.cal_week_starts);
        for (i, d) in self.cal_days.iter().enumerate() {
            let mine = self.prod.reminders.iter().any(|rem| !rem.said && rem.day() == *d).then_some(Rgba(255, 204, 107, 255));
            self.cal_dots[i] = mine.into_iter().chain(feeds::colours_on(*d)).take(3).collect();
        }
        let picked = self.cal_marks.picked();
        self.cal_agenda = model::build_agenda(picked, feeds::on(picked), &self.prod.reminders);
        self.cal_next = if self.cal_agenda.is_empty() {
            model::next_upcoming(self.cal_today, remind::now(), &self.prod.reminders, feeds::on)
        } else {
            None
        };
    }

    fn apply_todo_add_result(&mut self, ok: bool) {
        if ok {
            self.todo_input.clear();
            self.todo_error = None;
            self.todo_scroll = 0.;
        } else {
            self.todo_error = Some(k!("Couldn't update the task."));
        }
    }

    fn apply_note_add_result(&mut self, ok: bool) {
        if ok {
            self.note_input.clear();
            self.note_error = None;
            self.note_scroll = 0.;
            self.note_open = None;
        } else {
            self.note_error = Some(k!("It couldn't be saved"));
        }
    }

    fn apply_reminder_add_result(&mut self, result: std::result::Result<(Day, usize), DesktopAddError>) {
        match result {
            Ok((day, count)) => {
                self.cal_input.clear();
                self.cal_error = None;
                self.cal_marks.reset(day);
                self.cal_month = Month::of(day);
                self.cal_scroll = 0.;
                let msg = if count == 1 { tr("Event added").into() } else { trf("Added to {} days", &[&count]) };
                self.cal_notice = Some((msg, Instant::now()));
                self.rebuild_cal_cache();
            }
            Err(DesktopAddError::NoTime) => {
                self.cal_error = Some(k!("Add a time, like 6pm or tomorrow"));
            }
            Err(DesktopAddError::NoTitle) => {
                self.cal_error = Some(k!("Type an event title"));
            }
            Err(DesktopAddError::Past) => {
                self.cal_error = Some(k!("That time is over"));
            }
            Err(DesktopAddError::Full) => {
                self.cal_error = Some(k!("Calendar is full"));
            }
        }
    }

    fn shown(&self) -> &[usize] {
        let n = self.page * 5;
        &self.order[n..(n + 5).min(self.order.len())]
    }

    fn rebuild(&mut self) {
        self.order = model::order(&self.apps, &self.pins, self.tab, &self.query);
        self.page = 0;
        self.sel = if self.query.is_empty() { self.shown().len() / 2 } else { 0 };
        self.reset();
    }

    fn reset(&mut self) {
        self.pressed = None;
        self.hit = None;
        self.deal = None;
        self.change = None;
        self.fade = None;
        self.hover = None;
        self.request_icons();
    }

    fn request_icons(&mut self) {
        if self.busy != 0 {
            return;
        }
        let ids: Vec<_> = self.shown().iter().map(|&i| &self.apps[i].1).filter(|id| !self.icons.contains_key(*id)).cloned().collect();
        let n = ids.len();
        if n > 0 && self.worker.tx.try_send(Job::Icons(ids)).is_ok() {
            self.busy = n
        }
    }

    fn news(&mut self) {
        while let Ok(msg) = self.worker.rx.try_recv() {
            match msg {
                Reply::Apps(mut list) => {
                    for pin in &self.pins {
                        if std::path::Path::new(pin).is_absolute() && !list.iter().any(|(_, id)| id.eq_ignore_ascii_case(pin)) {
                            let name = std::path::Path::new(pin).file_stem().unwrap_or_default().to_string_lossy().into_owned();
                            list.push((name, pin.clone()));
                        }
                    }
                    let opening = model::deal_on_load(self.loaded, self.motion, self.folded, !self.query.is_empty());
                    self.loaded = true;
                    if self.apps != list {
                        self.apps = list;
                        self.rebuild();
                        if opening {
                            self.deal = Some(Instant::now());
                        }
                    }
                }
                Reply::Icon(id, px) => {
                    self.busy = self.busy.saturating_sub(1);
                    if self.icons.len() >= 80 {
                        self.icons.clear()
                    }
                    self.icons.insert(id, px.and_then(|p| upload_pbgra(&self.dev, 96, 96, &p).ok()));
                }
                Reply::Opened(id, ok) => {
                    if self.pending.as_ref() == Some(&id) {
                        self.pending = None;
                        let msg = if ok { format!("✓  {}", self.apps.iter().find(|(_, key)| *key == id).map_or("", |a| &a.0)) } else { tr("Could not open the app").to_owned() };
                        self.message = Some((msg, Instant::now()));
                    }
                }
            }
        }
        self.request_icons()
    }

    fn age(&self, start: Instant) -> f32 {
        if self.motion { start.elapsed().as_secs_f32() * 1000. / self.pace } else { 10000. }
    }

    fn elapsed(&self, start: Option<Instant>) -> f32 {
        start.map_or(10000., |t| self.age(t))
    }

    fn blend(&self) -> f32 {
        self.fade.as_ref().map_or(1., |(t, _)| model::blend(self.age(*t)))
    }

    fn swap(&mut self, previous: Vec<usize>, selected: usize, hover: Option<Hit>) {
        self.sel = selected.min(self.shown().len().saturating_sub(1));
        self.hover = hover;
        if self.motion && previous != self.shown() && !previous.is_empty() {
            self.fade = Some((Instant::now(), previous));
        }
    }

    fn lift(&self, i: usize) -> f32 {
        let u = (self.elapsed(self.change) / 240.).min(1.);
        let target = if self.sel == i { 1. } else { 0. };
        target + (self.from[i] - target) * (1. - u).powi(2) * (1. - 2.7 * u)
    }

    fn choose(&mut self, i: usize) {
        if self.sel == i {
            return;
        }
        self.from = std::array::from_fn(|k| self.lift(k));
        self.change = Some(Instant::now());
        self.sel = i;
    }

    fn impact(&self, i: usize) -> f32 {
        self.hit.filter(|(k, _)| *k == i).map_or(1., |(_, t)| (self.age(t) / 530.).min(1.))
    }

    fn pose(&self, i: usize) -> model::Pose {
        let slots = self.order.len().min(5);
        let tilt = if self.motion && self.hover == Some(Hit::Card(i)) { ((self.point.0 - 720. - 136. * (i as f32 - (slots as f32 - 1.) / 2.)) / 26.).clamp(-4., 4.) } else { 0. };
        model::pose(i, slots, self.elapsed(self.deal), self.lift(i), tilt, self.pressed == Some(Hit::Card(i)), self.impact(i))
    }

    fn pick(&self, x: f32, y: f32) -> Option<Hit> {
        if self.folded {
            return Some(Hit::Fold);
        }
        if let Some((action, _)) = self.hits.iter().rev().find(|(_, r)| r.contains(x, y)) {
            return Some(*action);
        }
        if self.sel < self.shown().len() && self.pose(self.sel).hit(x, y) {
            return Some(Hit::Card(self.sel));
        }
        for i in 0..self.shown().len() {
            if self.pose(i).hit(x, y) {
                return Some(Hit::Card(i));
            }
        }
        None
    }

    fn set_input(&mut self, target: model::InputTarget) {
        self.input = target;
        self.focus = true;
    }

    fn send(&self, cmd: DesktopCmd) {
        self.tx.send(AppEvent::Desktop(cmd));
    }

    fn activate(&mut self, h: Hit) {
        self.activate_with_modifiers(h, false, false);
    }

    fn activate_with_modifiers(&mut self, h: Hit, shift: bool, ctrl: bool) {
        match h {
            Hit::Card(i) => {
                let Some(&a) = self.shown().get(i) else { return };
                if self.pending.is_some() {
                    return;
                }
                self.choose(i);
                let id = self.apps[a].1.clone();
                self.message = None;
                self.hit = Some((i, Instant::now()));
                if self.worker.tx.try_send(Job::Open(id.clone())).is_ok() {
                    self.pending = Some(id)
                } else {
                    self.message = Some((tr("Could not open the app").into(), Instant::now()))
                }
            }
            Hit::Tab(n) => {
                let old = self.shown().to_vec();
                let (sel, hover) = (self.sel, self.hover);
                self.tab = n;
                self.query.clear();
                self.rebuild();
                self.swap(old, sel, hover)
            }
            Hit::Next | Hit::Prev => {
                let pages = self.order.len().div_ceil(5).max(1);
                if pages == 1 {
                    return;
                }
                let old = self.shown().to_vec();
                let (sel, hover) = (self.sel, self.hover);
                self.page = (self.page + if h == Hit::Next { 1 } else { pages - 1 }) % pages;
                self.reset();
                self.swap(old, sel, hover)
            }
            Hit::Search => self.set_input(model::InputTarget::Search),
            Hit::Fold => {
                self.folded = !self.folded;
                self.reset();
                let (w, h) = if self.folded { ((195. * self.scale) as i32, (52. * self.scale) as i32) } else { (self.r.width(), self.r.height()) };
                unsafe {
                    let _ = SetWindowPos(self.window.0, None, self.r.left, self.r.top, w, h, SWP_NOACTIVATE);
                }
            }
            Hit::CalPrev => {
                self.cal_month = self.cal_month.moved(-1);
                self.rebuild_cal_cache();
            }
            Hit::CalNext => {
                self.cal_month = self.cal_month.moved(1);
                self.rebuild_cal_cache();
            }
            Hit::CalToday => {
                self.cal_notice = None;
                self.cal_marks.reset(self.cal_today);
                self.cal_month = Month::of(self.cal_today);
                self.cal_scroll = 0.;
                self.rebuild_cal_cache();
            }
            Hit::CalOpen => self.send(DesktopCmd::OpenTab(PanelId::Calendar)),
            Hit::CalDay(i) => {
                if let Some(&day) = self.cal_days.get(i) {
                    self.cal_notice = None;
                    self.cal_marks.click(day, shift, ctrl);
                    if !shift && !ctrl {
                        self.cal_month = Month::of(day);
                    }
                    self.cal_scroll = 0.;
                    self.rebuild_cal_cache();
                }
            }
            Hit::CalClearMarks => {
                self.cal_marks.clear_marks();
                self.rebuild_cal_cache();
            }
            Hit::CalSubmit => self.submit_calendar_input(),
            Hit::CalRemoveRem(idx) => {
                if let Some(model::AgendaItem::Reminder { at, title, .. }) = self.cal_agenda.get(idx) {
                    self.send(DesktopCmd::ReminderRemove { at: *at, what: title.clone() });
                }
            }
            Hit::CalInput => self.set_input(model::InputTarget::Cal),
            Hit::NoteInput => self.set_input(model::InputTarget::Note),
            Hit::NoteOpenFull => {
                let target = self.note_open.and_then(|open_idx| self.prod.notes.iter().find(|(idx, _)| *idx == open_idx).map(|(idx, n)| (*idx, n.at_ms)));
                self.send(DesktopCmd::OpenNotesWindow(target));
            }
            Hit::NoteBack => {
                self.note_open = None;
                self.note_scroll = 0.;
            }
            Hit::NoteSelect(idx) => {
                if let Some((real_idx, _)) = self.prod.notes.get(idx) {
                    self.note_open = Some(*real_idx);
                    self.note_scroll = 0.;
                }
            }
            Hit::NoteCheck(line_idx) => {
                if let Some(open_idx) = self.note_open
                    && let Some((_, note)) = self.prod.notes.iter().find(|(idx, _)| *idx == open_idx)
                    && let Some(line) = model::parse_note_lines(&note.text).get(line_idx)
                    && let crate::notes::format::LineKind::Checklist { checked } = line.kind
                {
                    self.send(DesktopCmd::NoteToggleChecklist {
                        note: open_idx,
                        revision: self.prod.notes_revision,
                        at: line.at,
                        checked,
                    });
                }
            }
            Hit::NoteRetry => self.send(DesktopCmd::NoteRetry),
            Hit::TodoInput => self.set_input(model::InputTarget::Todo),
            Hit::TodoFilter => {
                self.todo_filter = match self.todo_filter {
                    model::TodoFilter::Open => model::TodoFilter::All,
                    model::TodoFilter::All => model::TodoFilter::Open,
                };
                self.todo_scroll = 0.;
                self.todo_confirm_clear = false;
            }
            Hit::TodoOpenFull => self.send(DesktopCmd::OpenTodoWindow),
            Hit::TodoToggle(idx) => {
                if let Some(t) = self.prod.todos.get(idx) {
                    self.todo_error = None;
                    self.send(DesktopCmd::TodoToggle { id: t.added_ms, done: t.done });
                }
            }
            Hit::TodoRemove(idx) => {
                if let Some(t) = self.prod.todos.get(idx) {
                    self.todo_error = None;
                    self.send(DesktopCmd::TodoRemove { id: t.added_ms, done: t.done });
                }
            }
            Hit::TodoShowDone => {
                self.todo_show_done = !self.todo_show_done;
                self.todo_confirm_clear = false;
            }
            Hit::TodoClearDone => {
                if !self.todo_confirm_clear {
                    self.todo_confirm_clear = true;
                } else {
                    self.todo_confirm_clear = false;
                    self.send(DesktopCmd::TodoClearDone);
                }
            }
            Hit::TodoRetry => self.send(DesktopCmd::TodoRetry),
        }
    }

    fn submit_active_input(&mut self) {
        match self.input {
            model::InputTarget::Search => {}
            model::InputTarget::Todo => {
                if self.todo_input.trim().is_empty() {
                    return;
                }
                self.todo_error = None;
                self.send(DesktopCmd::TodoAdd(self.todo_input.clone()));
            }
            model::InputTarget::Note => {
                if self.note_input.trim().is_empty() {
                    return;
                }
                self.note_error = None;
                self.send(DesktopCmd::NoteAdd(self.note_input.clone()));
            }
            model::InputTarget::Cal => self.submit_calendar_input(),
        }
    }

    fn submit_calendar_input(&mut self) {
        if self.cal_input.trim().is_empty() {
            return;
        }
        self.cal_error = None;
        self.cal_notice = None;
        if !self.cal_marks.is_empty() {
            self.send(DesktopCmd::ReminderAddMany { text: self.cal_input.clone(), days: self.cal_marks.days() });
        } else {
            self.send(DesktopCmd::ReminderAdd { text: self.cal_input.clone(), day: self.cal_marks.picked() });
        }
    }

    fn key(&mut self, k: VIRTUAL_KEY, repeat: bool) {
        self.key_with_ctrl(k, repeat, unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0);
    }

    fn key_with_ctrl(&mut self, k: VIRTUAL_KEY, repeat: bool, ctrl: bool) {
        if self.folded {
            if k == VK_RETURN {
                self.activate(Hit::Fold)
            }
            return;
        }
        if k == VK_K && ctrl {
            if self.input == model::InputTarget::Search {
                self.query.clear();
                self.rebuild();
            } else {
                self.set_input(model::InputTarget::Search);
            }
            return;
        }
        if self.input != model::InputTarget::Search {
            match k {
                VK_RETURN if !repeat => self.submit_active_input(),
                VK_ESCAPE => match self.input {
                    model::InputTarget::Todo => {
                        if !self.todo_input.is_empty() {
                            self.todo_input.clear();
                            self.todo_error = None;
                        } else {
                            self.input = model::InputTarget::Search;
                        }
                    }
                    model::InputTarget::Note => {
                        if !self.note_input.is_empty() {
                            self.note_input.clear();
                            self.note_error = None;
                        } else {
                            self.input = model::InputTarget::Search;
                        }
                    }
                    model::InputTarget::Cal => {
                        if !self.cal_input.is_empty() {
                            self.cal_input.clear();
                            self.cal_error = None;
                        } else {
                            self.input = model::InputTarget::Search;
                        }
                    }
                    model::InputTarget::Search => {}
                },
                VK_BACK => match self.input {
                    model::InputTarget::Todo => {
                        model::edit_input(&mut self.todo_input, '\u{8}', 256);
                        self.todo_error = None;
                    }
                    model::InputTarget::Note => {
                        model::edit_input(&mut self.note_input, '\u{8}', 1000);
                        self.note_error = None;
                    }
                    model::InputTarget::Cal => {
                        model::edit_input(&mut self.cal_input, '\u{8}', 160);
                        self.cal_error = None;
                    }
                    model::InputTarget::Search => {}
                },
                _ => {}
            }
            return;
        }

        let n = self.shown().len();
        match k {
            VK_RETURN if !repeat && (!self.query.is_empty() || self.elapsed(self.deal) >= self.sel as f32 * 49. + 235.) => self.activate(Hit::Card(self.sel)),
            VK_ESCAPE if !self.query.is_empty() => {
                self.query.clear();
                self.rebuild()
            }
            VK_ESCAPE if !repeat => self.activate(Hit::Fold),
            VK_BACK => {
                if model::edit_input(&mut self.query, '\u{8}', 120) {
                    self.rebuild()
                }
            }
            VK_LEFT | VK_RIGHT if n > 0 => self.choose((self.sel + if k == VK_LEFT { n - 1 } else { 1 }) % n),
            VK_NEXT | VK_DOWN => self.activate(Hit::Next),
            VK_PRIOR | VK_UP => self.activate(Hit::Prev),
            VK_TAB => self.activate(Hit::Tab((self.tab + 1) % 3)),
            _ => (),
        }
    }

    fn clock(&mut self) {
        self.date = clock::long_date().to_uppercase();
        unsafe {
            SetTimer(Some(self.window.0), CLOCK, clock::delay_now(), None);
        }
        self.minute = chrono::Local::now().format("%H:%M").to_string();
        let today = clock::today();
        let ws = clock::week_start();
        if today != self.cal_today || ws != self.cal_week_starts {
            if self.cal_marks.picked() == self.cal_today && self.cal_marks.is_empty() {
                self.cal_marks.reset(today);
                self.cal_month = Month::of(today);
            }
            self.cal_today = today;
            self.cal_week_starts = ws;
            self.rebuild_cal_cache();
        }
    }

    fn draw(&mut self) -> Result<()> {
        crate::window::cursor::working(self.window.0, !self.loaded || self.pending.is_some());
        let mut hits = Vec::new();
        let res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &self.theme, self.scale, |p| art::paint(self, p, &mut hits));
        self.hits = hits;
        res
    }

    fn paint(&mut self) {
        let notice_ms = [
            self.message.as_ref().map(|(_, t)| 1600u32.saturating_sub(t.elapsed().as_millis() as u32)),
            self.cal_notice.as_ref().map(|(_, t)| 3000u32.saturating_sub(t.elapsed().as_millis() as u32)),
        ];
        if notice_ms[0] == Some(0) {
            self.message = None;
        }
        if notice_ms[1] == Some(0) {
            self.cal_notice = None;
        }
        if let Some(ms) = notice_ms.into_iter().flatten().filter(|&m| m > 0).min() {
            unsafe {
                SetTimer(Some(self.window.0), NOTICE, ms, None);
            }
        }
        if self.blend() >= 1. {
            self.fade = None;
        }
        if self.elapsed(self.deal) >= 730. {
            self.deal = None;
        }
        if self.elapsed(self.change) >= 460. {
            self.change = None;
        }
        if let Err(e) = self.draw() {
            crate::log::debug(&format!("desktop draw: {e}"));
            self.failed = true;
            self.animating = false;
            unsafe {
                let _ = KillTimer(Some(self.window.0), FRAME);
                SetTimer(Some(self.window.0), CLOCK, 5000, None);
            }
            unsafe {
                let _ = ShowWindow(self.window.0, SW_HIDE);
            }
            return;
        }
        if self.failed {
            self.failed = false;
            unsafe {
                let _ = ShowWindow(self.window.0, SW_SHOWNOACTIVATE);
            }
        }
        let moving = !self.folded && (self.fade.is_some() || self.deal.is_some() || self.change.is_some() || self.hit.is_some_and(|(_, t)| self.age(t) < 560.));
        if moving != self.animating {
            self.animating = moving;
            unsafe {
                if moving {
                    SetTimer(Some(self.window.0), FRAME, 16, None);
                } else {
                    let _ = KillTimer(Some(self.window.0), FRAME);
                }
            }
        }
    }

    fn wheel(&mut self, delta: i32, sx: i32, sy: i32) {
        if self.folded || delta == 0 {
            return;
        }
        let x = (sx - self.r.left) as f32 / self.scale - self.offset.0;
        let y = (sy - self.r.top) as f32 / self.scale - self.offset.1;
        if art::CAL_GRID_RECT.contains(x, y) {
            self.cal_wheel += delta;
            let steps = self.cal_wheel / 120;
            self.cal_wheel -= steps * 120;
            if steps != 0 {
                self.cal_month = self.cal_month.moved(-steps);
                self.rebuild_cal_cache();
            }
        } else if art::CAL_AGENDA_RECT.contains(x, y) {
            self.cal_scroll -= delta as f32 / 120. * 26.;
            self.cal_scroll = self.cal_scroll.max(0.);
        } else if art::NOTES_BODY_RECT.contains(x, y) {
            self.note_scroll -= delta as f32 / 120. * 34.;
            self.note_scroll = self.note_scroll.max(0.);
        } else if art::TODO_LIST_RECT.contains(x, y) {
            self.todo_scroll -= delta as f32 / 120. * 36.;
            self.todo_scroll = self.todo_scroll.max(0.);
        } else if self.order.len() > 5 {
            self.activate(if delta > 0 { Hit::Prev } else { Hit::Next });
        }
    }

    fn event(&mut self, m: u32, w: usize, l: isize) -> bool {
        match m {
            READY => self.news(),
            WM_TIMER if w == FRAME => (),
            WM_TIMER if w == CLOCK => self.clock(),
            WM_TIMER if w == NOTICE => {
                if self.message.as_ref().is_some_and(|(_, t)| t.elapsed().as_millis() >= 1600) {
                    self.message = None;
                }
                if self.cal_notice.as_ref().is_some_and(|(_, t)| t.elapsed().as_millis() >= 3000) {
                    self.cal_notice = None;
                }
                unsafe {
                    let _ = KillTimer(Some(self.window.0), NOTICE);
                }
            }
            WM_TIMECHANGE => self.clock(),
            WM_SETTINGCHANGE => self.motion = self.casino && crate::window::motion::enabled(),
            WM_SETFOCUS | WM_KILLFOCUS => {
                self.focus = m == WM_SETFOCUS;
                self.pressed = None;
            }
            WM_CAPTURECHANGED => self.pressed = None,
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
                let x = l as i16 as f32 / self.scale - self.offset.0;
                let y = (l >> 16) as i16 as f32 / self.scale - self.offset.1;
                let h = self.pick(x, y);
                use crate::window::cursor::{self, Target};
                let is_text = matches!(h, Some(Hit::Search | Hit::CalInput | Hit::NoteInput | Hit::TodoInput));
                cursor::hover(self.window.0, if is_text { Target::Text } else { Target::button(h.is_some()) });
                if m == WM_MOUSEMOVE && h == self.hover && (!self.motion || ((x - self.point.0).abs() < 4. && (y - self.point.1).abs() < 4.)) {
                    return true;
                }
                let prev = self.hover;
                self.point = (x, y);
                self.hover = h;
                if let Some(Hit::Card(i)) = h {
                    self.choose(i)
                }
                if m == WM_MOUSEMOVE && self.animating && prev == h {
                    return true;
                }
                if m == WM_LBUTTONDOWN {
                    self.pressed = h;
                    self.press_point = (x, y);
                    unsafe {
                        SetCapture(self.window.0);
                    }
                }
                if m == WM_LBUTTONUP {
                    let down = self.pressed.take();
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let (shift, ctrl) = crate::platform::win_facts::click_modifiers(w);
                    if let Some(a) = down
                        && (h == down || matches!(a, Hit::Card(_)) && (x - self.press_point.0).hypot(y - self.press_point.1) < 6.)
                    {
                        self.activate_with_modifiers(a, shift, ctrl)
                    }
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (w >> 16) as i16 as i32;
                let sx = l as i16 as i32;
                let sy = (l >> 16) as i16 as i32;
                self.wheel(delta, sx, sy);
            }
            WM_KEYDOWN => self.key(VIRTUAL_KEY(w as u16), l & (1 << 30) != 0),
            WM_CHAR if !self.folded => {
                let ch = w as u16;
                if (0xd800..=0xdbff).contains(&ch) {
                    self.high = Some(ch);
                    return true;
                }
                if let Some(Ok(c)) = char::decode_utf16(self.high.take().into_iter().chain([ch])).next() {
                    if c == '\u{7f}' {
                        match self.input {
                            model::InputTarget::Search => {
                                if model::edit_input(&mut self.query, c, 120) {
                                    self.rebuild();
                                }
                            }
                            model::InputTarget::Todo => {
                                model::edit_input(&mut self.todo_input, c, 256);
                                self.todo_error = None;
                            }
                            model::InputTarget::Note => {
                                model::edit_input(&mut self.note_input, c, 1000);
                                self.note_error = None;
                            }
                            model::InputTarget::Cal => {
                                model::edit_input(&mut self.cal_input, c, 160);
                                self.cal_error = None;
                            }
                        }
                    } else if !c.is_control() {
                        match self.input {
                            model::InputTarget::Search => {
                                if model::edit_input(&mut self.query, c, 120) {
                                    self.rebuild();
                                }
                            }
                            model::InputTarget::Todo => {
                                model::edit_input(&mut self.todo_input, c, 256);
                                self.todo_error = None;
                            }
                            model::InputTarget::Note => {
                                model::edit_input(&mut self.note_input, c, 1000);
                                self.note_error = None;
                            }
                            model::InputTarget::Cal => {
                                model::edit_input(&mut self.cal_input, c, 160);
                                self.cal_error = None;
                            }
                        }
                    }
                }
            }
            WM_CLOSE => {
                if !self.folded {
                    self.activate(Hit::Fold)
                }
            }
            _ => return false,
        }
        self.paint();
        true
    }
}

unsafe extern "system" fn proc(hwnd: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if crate::window::cursor::handle(hwnd, m, w, l) {
        return LRESULT(1);
    }
    if m == WM_SYSCOMMAND && (w.0 & 0xFFF0) == SC_MINIMIZE as usize {
        return LRESULT(0);
    }
    if m == WM_WINDOWPOSCHANGING && l.0 != 0 {
        // Activation must never raise this surface over another open app,
        // while keeping it above Windows' native desktop wallpaper (`Progman`/`WorkerW`).
        let pos = unsafe { &mut *(l.0 as *mut WINDOWPOS) };
        if !pos.flags.contains(SWP_NOZORDER) && !SINKING_FOR_RESTORE.get() {
            let target = crate::platform::win_facts::desktop_insert_after(hwnd);
            if target != hwnd {
                pos.hwndInsertAfter = target;
            }
        }
    }
    if HOST.try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(|h| h.window.0 == hwnd && h.event(m, w.0, l.0))).unwrap_or(false)).unwrap_or(false) {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, m, w, l) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opt_in_respects_shell_and_theme() {
        let mut cfg = crate::config::parse("theme = 'graphite'\n[taskbar]\nenabled = true").unwrap();
        assert!(!enabled(&cfg, false));
        cfg.taskbar.desktop_launcher = true;
        assert!(enabled(&cfg, false));
        assert!(!enabled(&cfg, true));
        cfg.taskbar.preview = true;
        assert!(!enabled(&cfg, false));
        cfg.taskbar.preview = false;
        cfg.taskbar.enabled = false;
        assert!(!enabled(&cfg, false));
        cfg.taskbar.enabled = true;
        cfg.theme = "light".into();
        assert!(!enabled(&cfg, false));
    }

    #[test]
    fn desktop_has_no_task_button_or_fullscreen_suppression() {
        use crate::platform::explorer::*;
        let class = "DeskmateDesktop";
        assert!(is_no_paste_class(class) && is_desktop_class(class) && is_never_fullscreen_class(class));
        assert!(IGNORED_SHELL_CLASSES.contains(&class));
        assert_ne!(FRAME, CLOCK);
        assert_ne!(NOTICE, CLOCK);
        assert_ne!(NOTICE, FRAME);
        assert_ne!(crate::window::cursor::TIMER, FRAME);
        assert_ne!(crate::window::cursor::TIMER, CLOCK);
        assert_ne!(crate::window::cursor::TIMER, NOTICE);
    }

    #[test]
    fn deal_settles_at_each_speed_and_scale() {
        use crate::config::BarSpeed;
        for speed in [BarSpeed::Quick, BarSpeed::Normal, BarSpeed::Calm] {
            for scale in [1., 1.25, 1.5, 2.] {
                for n in 1..=5 {
                    for i in 0..n {
                        let elapsed = 720. * speed.pace();
                        let p = model::pose(i, n, elapsed / speed.pace(), 1., 0., false, 1.);
                        assert!(p.hit((p.x * scale).round() / scale, (p.y * scale).round() / scale));
                        assert!(!p.back);
                        assert!(p.x > 100. && p.x < 1340. && p.y < 520.);
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "renders offscreen Direct2D desktop launcher preview to NP_SHOTS"]
    fn picture_desktop_launcher() {
        use crate::calendar::ics::Event;
        use crate::calendar::remind::Reminder;
        use crate::calendar::words::DAY_MIN;
        use crate::notes::Note;
        use crate::todo::Todo;
        use crate::ui::painter::shot;

        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let cfg = crate::config::parse("theme = 'balatro'").unwrap();
        let theme = cfg.active_theme().clone();
        let (tx, _rx) = EventSender::new(HWND::default());
        let mut h = Desktop::new(&dev, RectI { left: -30000, top: -30000, right: -28560, bottom: -29190 }, &cfg, tx).unwrap();
        h.apps = vec![
            ("Microsoft Store".into(), "A".into()),
            ("Workspace".into(), "B".into()),
            ("Firefox".into(), "C".into()),
            ("File Explorer".into(), "D".into()),
            ("Terminal".into(), "E".into()),
            ("Visual Studio Code".into(), "F".into()),
        ];
        h.loaded = true;
        h.minute = "09:42".into();
        h.date = "WEDNESDAY, DECEMBER 30, 2026".into();
        let today = Day { year: 2026, month: 12, day: 30 };
        h.cal_today = today;
        h.cal_marks.reset(today);
        h.cal_month = Month::of(today);
        h.cal_days = h.cal_month.grid(0);
        let mid = today.number() * DAY_MIN;
        let now_ms = crate::time::now_unix_ms();
        h.prod = ProductivityData {
            todos: vec![
                Todo { text: "Review PR #42".into(), due: Some(mid + 10 * 60), done: false, added_ms: 1 },
                Todo { text: "Weekly team sync".into(), due: Some(mid + 14 * 60), done: false, added_ms: 2 },
                Todo { text: "Prepare release notes".into(), due: Some(mid + DAY_MIN + 9 * 60), done: false, added_ms: 3 },
                Todo { text: "Refactor desktop layout".into(), due: None, done: false, added_ms: 4 },
                Todo { text: "Update dependencies".into(), due: None, done: true, added_ms: 5 },
                Todo { text: "Archive old logs".into(), due: None, done: true, added_ms: 6 },
            ],
            todo_problem: None,
            notes: vec![
                (0, Note { text: "# Sprint Goals\n- [x] Ship launcher\n- [ ] Test Win10".into(), at_ms: now_ms - 120_000 }),
                (1, Note { text: "# Design Ideas\nKeep Arcade Ace clean and legible".into(), at_ms: now_ms - 3_600_000 }),
                (2, Note { text: "Grocery\nCoffee beans, oat milk".into(), at_ms: now_ms - 86_400_000 }),
            ],
            notes_revision: 1,
            notes_loading: false,
            notes_problem: false,
            reminders: vec![
                Reminder { what: "Standup call".into(), at: mid + 10 * 60, all_day: false, said: false, seen: false },
                Reminder { what: "Call dentist".into(), at: mid + 16 * 60, all_day: false, said: false, seen: false },
            ],
        };
        h.cal_dots[15] = vec![Rgba(255, 204, 107, 255), Rgba(76, 154, 255, 255)];
        h.cal_dots[30] = vec![Rgba(255, 204, 107, 255)];
        h.cal_agenda = model::build_agenda(
            today,
            vec![(Rgba(76, 154, 255, 255), Event { title: "Product Review".into(), start: mid + 11 * 60, end: mid + 12 * 60, all_day: false })],
            &h.prod.reminders,
        );
        h.rebuild();
        h.sel = 3;
        let wall_px = art::wall_pixels();
        shot::themed_at("desktop-launcher", 1440, 810, 1.0, &theme, |p| {
            h.wall = shot::synthetic_pbgra(p, 600, 338, &wall_px);
            for (id, glyph, col) in [
                ("A", '\u{E719}', Rgba(56, 138, 224, 255)),
                ("B", '\u{E8F1}', Rgba(184, 92, 62, 255)),
                ("C", '\u{E774}', Rgba(224, 108, 48, 255)),
                ("D", '\u{E8B7}', Rgba(234, 184, 58, 255)),
                ("E", '\u{E756}', Rgba(64, 72, 92, 255)),
            ] {
                h.icons.insert(id.into(), Some(shot::app_icon(p, 64, glyph, col)));
            }
            let mut hits = Vec::new();
            art::paint(&h, p, &mut hits);
        });
    }

    #[test]
    fn productivity_snapshot_eq_and_filter_defaults() {
        let a = ProductivityData::default();
        assert_eq!(a, ProductivityData::default());
        assert_eq!(model::TodoFilter::default(), model::TodoFilter::Open);
        assert_eq!(model::InputTarget::default(), model::InputTarget::Search);
    }

    #[test]
    fn desktop_productivity_interactions_emit_commands_and_preserve_drafts() {
        use crate::notes::Note;
        use crate::todo::Todo;

        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let cfg = crate::config::parse("theme = 'balatro'").unwrap();
        let (tx, rx) = EventSender::new(HWND::default());
        let mut h = Desktop::new(&dev, RectI { left: -30000, top: -30000, right: -28560, bottom: -29190 }, &cfg, tx).unwrap();
        h.prod = ProductivityData {
            todos: vec![
                Todo { text: "Open task".into(), due: None, done: false, added_ms: 10 },
                Todo { text: "Done task".into(), due: None, done: true, added_ms: 20 },
            ],
            todo_problem: None,
            notes: vec![(0, Note { text: "# Plan\n- [ ] Step one".into(), at_ms: 500 })],
            notes_revision: 3,
            notes_loading: false,
            notes_problem: false,
            reminders: vec![],
        };

        // Todo filter, done fold, and 2-step clear confirmation
        assert_eq!(h.todo_filter, model::TodoFilter::Open);
        h.activate(Hit::TodoFilter);
        assert_eq!(h.todo_filter, model::TodoFilter::All);
        h.activate(Hit::TodoFilter);
        assert_eq!(h.todo_filter, model::TodoFilter::Open);
        h.activate(Hit::TodoShowDone);
        assert!(h.todo_show_done);
        h.activate(Hit::TodoClearDone);
        assert!(h.todo_confirm_clear, "first click only arms confirmation");
        assert!(rx.try_recv().is_err());
        h.activate(Hit::TodoClearDone);
        assert!(!h.todo_confirm_clear);
        assert!(matches!(rx.try_recv(), Ok(AppEvent::Desktop(DesktopCmd::TodoClearDone))));

        // Todo input draft is kept until App confirms, Escape clears draft then blurs back to Search
        h.activate(Hit::TodoInput);
        assert_eq!(h.input, model::InputTarget::Todo);
        h.todo_input = "Pay rent friday".into();
        h.key(VK_RETURN, false);
        assert!(matches!(rx.try_recv(), Ok(AppEvent::Desktop(DesktopCmd::TodoAdd(t))) if t == "Pay rent friday"));
        assert_eq!(h.todo_input, "Pay rent friday", "draft kept until confirmed");
        h.key(VK_ESCAPE, false);
        assert!(h.todo_input.is_empty());
        assert_eq!(h.input, model::InputTarget::Todo);
        h.key(VK_ESCAPE, false);
        assert_eq!(h.input, model::InputTarget::Search);

        // Notes preview and checklist toggle
        h.activate(Hit::NoteSelect(0));
        assert_eq!(h.note_open, Some(0));
        h.activate(Hit::NoteCheck(1));
        assert!(matches!(
            rx.try_recv(),
            Ok(AppEvent::Desktop(DesktopCmd::NoteToggleChecklist { note: 0, revision: 3, at: 7, checked: false }))
        ));
        h.activate(Hit::NoteBack);
        assert_eq!(h.note_open, None);

        // Calendar month navigation, day pick, Shift/Ctrl marking, batch reminder, and Ctrl+K focus return
        let start_month = h.cal_month;
        h.activate(Hit::CalNext);
        assert_eq!(h.cal_month, start_month.moved(1));
        h.activate(Hit::CalPrev);
        assert_eq!(h.cal_month, start_month);
        let picked_cell = h.cal_days[10];
        h.activate(Hit::CalDay(10));
        assert_eq!(h.cal_marks.picked(), picked_cell);
        assert_eq!(h.cal_month, Month::of(picked_cell));
        h.activate_with_modifiers(Hit::CalDay(12), true, false);
        assert_eq!(h.cal_marks.days(), [h.cal_days[10], h.cal_days[11], h.cal_days[12]]);
        h.activate_with_modifiers(Hit::CalDay(14), false, true);
        assert_eq!(h.cal_marks.days(), [h.cal_days[10], h.cal_days[11], h.cal_days[12], h.cal_days[14]]);
        // Shift/Ctrl clicking a leading/trailing adjacent-month cell keeps the month grid steady
        let before_month = h.cal_month;
        h.activate_with_modifiers(Hit::CalDay(0), false, true);
        assert_eq!(h.cal_month, before_month);
        assert_eq!(h.cal_marks.len(), 5);
        h.activate_with_modifiers(Hit::CalDay(0), false, true);
        assert_eq!(h.cal_marks.len(), 4);
        h.activate(Hit::CalInput);
        h.cal_input = "Offsite".into();
        h.activate(Hit::CalSubmit);
        assert!(matches!(rx.try_recv(), Ok(AppEvent::Desktop(DesktopCmd::ReminderAddMany { text, days })) if text == "Offsite" && days.len() == 4));
        h.activate(Hit::CalClearMarks);
        assert!(h.cal_marks.is_empty());
        h.activate(Hit::CalToday);
        assert_eq!(h.cal_marks.picked(), h.cal_today);
        assert_eq!(h.cal_month, Month::of(h.cal_today));

        // Add results keep drafts on failure and clear on confirmation
        h.todo_input = "Task A".into();
        h.apply_todo_add_result(false);
        assert!(h.todo_error.is_some());
        h.todo_input = "Task A".into();
        h.apply_todo_add_result(true);
        assert!(h.todo_input.is_empty() && h.todo_error.is_none());

        h.note_input = "Quick idea".into();
        h.apply_note_add_result(false);
        assert!(h.note_error.is_some());
        assert_eq!(h.note_input, "Quick idea");
        h.apply_note_add_result(true);
        assert!(h.note_input.is_empty() && h.note_error.is_none());

        h.cal_input = "Call mum".into();
        h.apply_reminder_add_result(Err(DesktopAddError::NoTime));
        assert!(h.cal_error.is_some());
        assert_eq!(h.cal_input, "Call mum");
        h.apply_reminder_add_result(Ok((h.cal_today, 2)));
        assert!(h.cal_input.is_empty() && h.cal_error.is_none() && h.cal_notice.is_some());

        // Ctrl+K returns focus from a productivity input back to Search
        h.activate(Hit::TodoInput);
        assert_eq!(h.input, model::InputTarget::Todo);
        h.key_with_ctrl(VK_K, false, true);
        assert_eq!(h.input, model::InputTarget::Search);
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::*;

    #[test]
    fn opening_only_and_smooth_fade() {
        assert!(model::deal_on_load(false, true, false, false));
        assert!(!model::deal_on_load(true, true, false, false));
        assert!(!model::deal_on_load(false, false, false, false));
        assert!(!model::deal_on_load(false, true, true, false));
        assert!(!model::deal_on_load(false, true, false, true));
        assert_eq!(model::blend(0.), 0.);
        assert_eq!(model::blend(75.), 0.5);
        assert_eq!(model::blend(150.), 1.);
        assert_eq!(model::blend(900.), 1.);
        for ms in 1..=150 {
            assert!(model::blend(ms as f32) >= model::blend(ms as f32 - 1.));
        }
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop and a composition device"]
    fn native_paging_changes_ink_only() {
        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let cfg = crate::config::parse("theme='balatro'").unwrap();
        let (tx, _rx) = EventSender::new(HWND::default());
        let mut h = Desktop::new(&dev, RectI { left: -30000, top: -30000, right: -29040, bottom: -29460 }, &cfg, tx).unwrap();
        h.apps = (0..12).map(|i| (format!("Terminal {i}"), format!("fixture-{i}"))).collect();
        h.loaded = true;
        h.motion = true;
        h.rebuild();
        h.sel = 1;
        let geometry = |d: &Desktop| {
            (0..d.shown().len())
                .map(|i| {
                    let b = d.pose(i);
                    assert!(!b.back);
                    (b.x, b.y, b.angle, b.w, b.h)
                })
                .collect::<Vec<_>>()
        };
        let before = geometry(&h);
        h.key(VK_NEXT, false);
        assert_eq!(h.page, 1);
        assert_eq!(h.sel, 1);
        assert!(h.deal.is_none() && h.change.is_none() && h.fade.is_some());
        assert_eq!(geometry(&h), before);
        h.fade.as_mut().unwrap().0 = Instant::now() - std::time::Duration::from_millis(75);
        h.draw().unwrap();
        h.activate(Hit::Next);
        assert_eq!(h.shown().len(), 2);
        assert_eq!(geometry(&h), before[..2]);
        assert_eq!(h.fade.as_ref().unwrap().1, [5, 6, 7, 8, 9]);
        h.event(WM_MOUSEWHEEL, 120 << 16, 0);
        assert_eq!(geometry(&h), before);
        h.activate(Hit::Tab(1));
        assert!(h.deal.is_none());
        h.activate(Hit::Fold);
        h.activate(Hit::Fold);
        assert!(h.deal.is_none() && h.fade.is_none());
        h.motion = false;
        h.activate(Hit::Next);
        h.paint();
        assert!(!h.animating && h.fade.is_none() && h.deal.is_none());
        h.key(VK_NEXT, false);
        h.key(VK_NEXT, false);
        assert_eq!(h.page, 0);
    }
}
