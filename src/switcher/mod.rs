//! Stock Balatro's Alt+Tab. Independent of whether the dock replaces Explorer.
//! Freeze Z order per gesture and keep the outgoing deck independent of focus.
mod art;
mod deck;
mod flow;
mod icons;
mod keys;

use std::{cell::Cell, cell::RefCell, time::Instant};
use windows::{
    Foundation::Numerics::Vector2,
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Direct2D::ID2D1Bitmap1,
            Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY},
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, VK_MENU},
            WindowsAndMessaging::*,
        },
    },
    core::{Result, w},
};
use crate::{
    config::Config,
    events::WM_APP_ALT_TAB,
    i18n::tr,
    layout::{RectI, fitted},
    log,
    platform::{dwm::Thumbnail as Thumb, keyhook::KeyHook, win_facts},
    render::{device::RenderDevice, image::upload_pbgra, island::IslandVisual},
    ui::painter::{TextCache, draw_on},
};
use keys::Action;

const SHOW_MS: u32 = 65;
const FRAME_MS: u32 = 15;
const WATCH_MS: u32 = 180;

fn enabled(cfg: &Config, paused: bool) -> bool {
    !paused && cfg.is_stock_balatro()
}
fn advance(current: Option<usize>, n: usize, reverse: bool) -> Option<usize> {
    if n == 0 {
        return None;
    }
    Some(match current {
        Some(i) if reverse => (i + n - 1) % n,
        Some(i) => (i + 1) % n,
        None if reverse => n - 1,
        None => 0,
    })
}
fn tween(from: f32, active: bool, t: f32) -> f32 {
    let end = if active { 1. } else { 0. };
    let u = 1. - t.clamp(0., 1.);
    end + (from - end) * u * u * (1.4 * u - 0.4)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ClickOutcome {
    Card(usize),
    Background,
    Ignore,
}

fn match_press_release(pressed: Option<Option<usize>>, released: Option<usize>) -> ClickOutcome {
    match (pressed, released) {
        (Some(Some(a)), Some(b)) if a == b => ClickOutcome::Card(a),
        (Some(None), None) => ClickOutcome::Background,
        _ => ClickOutcome::Ignore,
    }
}

struct Background {
    flow: flow::Flow,
    bitmap: ID2D1Bitmap1,
}
impl Background {
    fn new(dev: &RenderDevice) -> Result<Self> {
        let mut flow = flow::Flow::new();
        let bitmap = upload_pbgra(dev, flow::W, flow::H, flow.render(0.))?;
        Ok(Self { flow, bitmap })
    }
}

#[derive(Default)]
pub(crate) struct Switcher {
    hook: Option<KeyHook>,
    owner: HWND,
    timer: usize,
    back: Option<Background>,
    icons: icons::IconCache,
    session: Option<Session>,
    retired: usize,
}
struct Session {
    id: usize,
    windows: Vec<isize>,
    selected: usize,
    view: Option<View>,
    opened: Instant,
    changed: Instant,
    slots: Vec<deck::Slot>,
    closing: bool,
}
struct Card {
    index: usize,
    name: String,
    title: String,
    icon: Option<ID2D1Bitmap1>,
    thumb: Option<(Thumb, (f32, f32))>,
    pose: deck::Pose,
    density: f32,
    handle: isize,
    last_rect: Option<(RECT, u8)>,
    face: Option<(bool, ID2D1Bitmap1)>,
    from: f32,
    lift: f32,
}
impl Card {
    fn new(index: usize, handle: isize, active: bool, icons: &mut icons::IconCache) -> Self {
        let hwnd = HWND(handle as *mut _);
        let mut title = win_facts::window_title(hwnd);
        if title.is_empty() {
            title = tr("Untitled window").into();
        }
        let cached = icons.lookup(handle);
        let (name, icon) = match cached {
            Some((Some(n), ic)) => (n, ic),
            Some((None, ic)) => (title.rsplit(" - ").next().unwrap_or(&title).to_owned(), ic),
            None => (title.rsplit(" - ").next().unwrap_or(&title).to_owned(), None),
        };
        let lift = if active { 1. } else { 0. };
        Self { index, name, title, icon, handle, thumb: None, last_rect: None, face: None, pose: deck::Pose::default(), density: 1., from: lift, lift }
    }
}

impl Switcher {
    pub(crate) fn sync(&mut self, cfg: &Config, paused: bool, owner: HWND, timer: usize, dev: &RenderDevice) {
        if !enabled(cfg, paused) {
            self.stop();
            return;
        }
        self.owner = owner;
        self.timer = timer;
        self.icons.set_owner(owner);
        // Install the Alt+Tab hook first so startup or transient GPU/surface
        // allocation delays cannot leave Alt+Tab falling back to Windows.
        if self.hook.is_none() {
            self.retired = keys::watermark();
            match keys::start(owner) {
                Ok(h) => self.hook = Some(h),
                Err(e) => {
                    log::debug(&e);
                    return;
                }
            }
        }
        // The ~3 MB flow-field background is built by the first gesture's
        // `frame()` (inside the 65 ms reveal grace), not at every start.
        let _ = dev;
    }

    pub(crate) fn stop(&mut self) {
        self.hook = None;
        self.clear();
        self.icons.stop();
        self.back = None;
    }

    /// Cancels any visible or pending Alt+Tab session without committing focus
    /// (for display topology, DPI, lock, or sleep transitions).
    pub(crate) fn cancel(&mut self) {
        self.clear();
    }

    fn retire(&mut self, id: usize) {
        self.retired = self.retired.max(id);
        keys::retire(id);
    }

    /// Retire input before transferring focus. The outgoing window is only
    /// decoration and can never apply the selection a second time.
    fn close(&mut self, choose: bool, animate: bool) {
        let Some(s) = self.session.as_ref() else { return };
        if s.closing {
            return;
        }
        let id = s.id;
        let target = s.windows[s.selected];
        self.retire(id);
        let mut gather = false;
        if animate
            && crate::window::motion::enabled()
            && let Some(s) = &mut self.session
            && let Some(v) = &mut s.view
            && v.progress > 0.
        {
            s.closing = true;
            v.last = Instant::now();
            clear_interaction();
            crate::window::overlay::set_click_through(v.window.0, true);
            gather = self.arm(FRAME_MS);
        }
        if !gather {
            self.clear();
        }
        if choose && win_facts::counts_as_task(&win_facts::window_facts(HWND(target as *mut _))) {
            let _ = win_facts::focus_window(HWND(target as *mut _));
        }
    }

    fn clear(&mut self) {
        if let Some(s) = self.session.take() {
            self.retire(s.id);
            unsafe {
                let _ = KillTimer(Some(self.owner), self.timer);
            }
        }
    }

    fn arm(&mut self, ms: u32) -> bool {
        let ok = unsafe { SetTimer(Some(self.owner), self.timer, ms.max(1), None) } != 0;
        if ok && let Some(v) = self.session.as_mut().and_then(|s| s.view.as_mut()) {
            v.interval = ms.max(1);
        }
        ok
    }

    fn begin(&mut self, id: usize, reverse: bool) {
        let windows = win_facts::task_window_handles();
        let front = win_facts::foreground_root_hwnd().map(|h| h.0 as isize);
        let current = windows.iter().position(|h| Some(*h) == front);
        let Some(selected) = advance(current, windows.len(), reverse) else {
            self.clear();
            self.retire(id);
            return;
        };
        self.icons.request_for(&windows);
        // Switching focus changes Z order. Keep each visible window in its
        // previous slot when reversing a gather, but take the new MRU target.
        if let Some(s) = &mut self.session
            && s.closing
            && let Some(v) = &mut s.view
            && Some(v.screen) == screen()
            && same_windows(&s.windows, &windows)
            && let Some(i) = s.windows.iter().position(|&h| h == windows[selected])
        {
            s.id = id;
            s.closing = false;
            v.last = Instant::now();
            v.settled = false;
            crate::window::overlay::set_click_through(v.window.0, false);
            unsafe {
                let _ = SetWindowPos(v.window.0, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            v.publish_hits(self.owner, id, i);
            s.select(i);
            return;
        }
        self.clear();
        let slots = deck::layout(windows.len(), (1400., 788.));
        let now = Instant::now();
        self.session = Some(Session { id, windows, slots, selected, view: None, opened: now, changed: now, closing: false });
        if !self.arm(SHOW_MS) {
            self.close(true, false);
        }
    }

    pub(crate) fn input(&mut self, wp: WPARAM, lp: LPARAM, dev: &RenderDevice, cfg: &Config) {
        let Some(action) = Action::decode(wp.0 & 255) else { return };
        if action == Action::Icons {
            let updates = self.icons.drain(dev);
            if updates.is_empty() {
                return;
            }
            if let Some(s) = &mut self.session
                && !s.closing
                && let Some(v) = &mut s.view
            {
                let mut touched = false;
                for (hwnd, name, icon) in updates {
                    for c in &mut v.cards {
                        if c.handle == hwnd {
                            if let Some(n) = &name {
                                c.name = n.clone();
                            }
                            if icon.is_some() {
                                c.icon = icon.clone();
                            }
                            c.face = None;
                            touched = true;
                        }
                    }
                }
                if touched {
                    v.settled = false;
                    if !crate::window::motion::enabled() || v.interval == WATCH_MS {
                        self.frame(dev, cfg);
                    }
                }
            }
            return;
        }
        let id = lp.0 as usize;
        if self.hook.is_none() || id <= self.retired || id > keys::watermark() {
            return;
        }
        if self.session.as_ref().is_none_or(|s| s.id != id) {
            if self.session.as_ref().is_some_and(|s| s.id > id) || !matches!(action, Action::Next | Action::Previous) {
                return;
            }
            self.begin(id, action == Action::Previous);
            return;
        }
        let Some(s) = self.session.as_mut() else { return };
        match action {
            Action::Choose | Action::Cancel => self.close(action == Action::Choose, true),
            Action::Click => {
                let idx = keys::unpack_click(wp);
                if s.view.as_ref().is_some_and(|v| idx < v.cards.len()) {
                    s.select(idx);
                    self.close(true, true);
                } else {
                    self.close(false, true);
                }
            }
            Action::Next | Action::Previous | Action::Up | Action::Down => {
                let selected = match action {
                    Action::Up | Action::Down => deck::vertical(&s.slots, s.selected, action == Action::Up),
                    _ => advance(Some(s.selected), s.windows.len(), action == Action::Previous).unwrap_or(0),
                };
                s.select(selected);
                if s.view.is_some() {
                    self.frame(dev, cfg);
                }
            }
            Action::Icons => {}
        }
    }

    pub(crate) fn frame(&mut self, dev: &RenderDevice, cfg: &Config) {
        let Some(s) = self.session.as_mut() else { return };
        if !s.closing && !keys::down(VK_MENU) && s.opened.elapsed().as_millis() > 100 {
            self.clear();
            return;
        }
        if self.back.is_none() {
            match Background::new(dev) {
                Ok(b) => self.back = Some(b),
                Err(e) => {
                    self.fail(e);
                    return;
                }
            }
        }
        let Some(back) = self.back.as_mut() else { return };
        if s.view.is_none() {
            let elapsed = s.opened.elapsed().as_millis();
            if elapsed + 2 < u128::from(SHOW_MS) {
                let remain = (u128::from(SHOW_MS) - elapsed).max(1) as u32;
                let _ = self.arm(remain);
                return;
            }
            if !s.closing && !keys::down(VK_MENU) {
                self.clear();
                return;
            }
            match View::new(dev, self.owner, s.id) {
                Ok(mut v) => {
                    s.slots = deck::layout(s.windows.len(), v.size());
                    v.prepare(&s.windows, s.selected, &mut self.icons);
                    s.changed = Instant::now();
                    s.view = Some(v);
                }
                Err(e) => {
                    self.fail(e);
                    return;
                }
            }
        }
        let Some(v) = s.view.as_mut() else { return };
        let now = Instant::now();
        let pace = cfg.taskbar.speed.pace();
        let motion = crate::window::motion::enabled();
        let dt = now.duration_since(v.last).as_secs_f32();
        v.last = now;
        let p = deck::progress(v.progress, s.closing, dt, pace, motion);
        if s.closing && p == 0. {
            self.clear();
            return;
        }
        let t = if motion { now.duration_since(s.changed).as_secs_f32() / (0.245 * pace) } else { 1. };
        // A held Alt keeps the small underlay moving, without repainting
        // the full-size deck or touching its DWM thumbnails after settling.
        if let Err(e) = v.background(dev, cfg, back, now, motion) {
            self.fail(e);
            return;
        }
        if !v.settled || s.closing || t < 1. || v.cards.get(s.selected).is_some_and(|c| c.lift != 1.) {
            if let Err(e) = v.draw(dev, cfg, &s.slots, s.selected, p, t) {
                self.fail(e);
                return;
            }
            if !s.closing {
                v.publish_hits(self.owner, s.id, s.selected);
            }
            v.settled = p >= 1. && t >= 1. && v.registered == v.cards.len() && !s.closing;
        }
        let interval = if v.settled && !motion { WATCH_MS } else { FRAME_MS };
        if v.interval != interval && !self.arm(interval) {
            self.clear();
        }
    }

    fn fail(&mut self, e: windows::core::Error) {
        log::debug(&format!("Alt+Tab unavailable: {e}"));
        self.close(true, false);
        self.back = None;
    }
}

fn same_windows(old: &[isize], new: &[isize]) -> bool {
    if old.len() != new.len() {
        return false;
    }
    let ids: std::collections::HashSet<_> = old.iter().copied().collect();
    new.iter().all(|h| ids.contains(h))
}

fn select_screen_rect(foreground: Option<RectI>, monitors: &[crate::monitors::MonitorInfo]) -> Option<RectI> {
    foreground.or_else(|| monitors.iter().find(|m| m.primary).or_else(|| monitors.first()).map(|m| m.rect))
}

fn screen() -> Option<RectI> {
    let fg = unsafe { GetForegroundWindow() };
    let monitor = unsafe {
        if fg.is_invalid() {
            MonitorFromWindow(HWND::default(), MONITOR_DEFAULTTOPRIMARY)
        } else {
            MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)
        }
    };
    let fg_rect = crate::monitors::info_for(monitor).map(|m| m.rect);
    if fg_rect.is_some() {
        return fg_rect;
    }
    select_screen_rect(None, &crate::monitors::enumerate())
}

impl Session {
    fn select(&mut self, i: usize) {
        self.selected = i;
        if let Some(v) = &mut self.view {
            self.changed = Instant::now();
            v.settled = false;
            for card in &mut v.cards {
                card.from = card.lift;
            }
        }
    }
}

struct HitState {
    owner: isize,
    id: usize,
    width: f32,
    height: f32,
    scale: f32,
    selected: usize,
    poses: Vec<deck::Pose>,
    click_through: bool,
}

impl Default for HitState {
    fn default() -> Self {
        Self { owner: 0, id: 0, width: 0., height: 0., scale: 1., selected: 0, poses: Vec::new(), click_through: true }
    }
}

impl HitState {
    fn hit(&self, lp: LPARAM) -> Option<usize> {
        if self.click_through || self.scale <= 0. {
            return None;
        }
        let x = ((lp.0 as u32 as i16) as f32 - self.width / 2.) / self.scale;
        let y = (((lp.0 as u32 >> 16) as i16) as f32 - self.height / 2.) / self.scale;
        self.poses
            .iter()
            .enumerate()
            .filter(|(_, p)| p.contains(x, y))
            .max_by_key(|(i, _)| *i == self.selected)
            .map(|(i, _)| i)
    }
}

thread_local! {
    static HITS: RefCell<HitState> = RefCell::new(HitState::default());
    static PRESS: Cell<Option<Option<usize>>> = const { Cell::new(None) };
}

fn clear_interaction() {
    PRESS.set(None);
    HITS.with_borrow_mut(|h| {
        h.owner = 0;
        h.id = 0;
        h.click_through = true;
        h.poses.clear();
    });
}

fn post_action(owner: isize, wp: WPARAM, id: usize) {
    if owner != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(owner as *mut _)), WM_APP_ALT_TAB, wp, LPARAM(id as isize));
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if crate::window::cursor::handle(hwnd, msg, wp, lp) {
        return LRESULT(1);
    }
    match msg {
        WM_NCHITTEST => {
            if HITS.with_borrow(|h| h.click_through) {
                LRESULT(HTTRANSPARENT as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let on_card = HITS.with_borrow(|h| h.hit(lp).is_some());
            crate::window::cursor::hover(hwnd, crate::window::cursor::Target::button(on_card));
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (active, hit) = HITS.with_borrow(|h| (!h.click_through, h.hit(lp)));
            if active {
                unsafe {
                    SetCapture(hwnd);
                }
                PRESS.set(Some(hit));
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let pressed = PRESS.take();
            if unsafe { GetCapture() } == hwnd {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            let (owner, id, released, ct) = HITS.with_borrow(|h| (h.owner, h.id, h.hit(lp), h.click_through));
            if !ct {
                match match_press_release(pressed, released) {
                    ClickOutcome::Card(idx) => post_action(owner, keys::pack_click(idx), id),
                    ClickOutcome::Background => post_action(owner, WPARAM(Action::Cancel as usize), id),
                    ClickOutcome::Ignore => {}
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            PRESS.set(None);
            if unsafe { GetCapture() } == hwnd {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            let (owner, id, ct) = HITS.with_borrow(|h| (h.owner, h.id, h.click_through));
            if !ct {
                post_action(owner, WPARAM(Action::Cancel as usize), id);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            PRESS.set(None);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

struct Popup(HWND);
impl Drop for Popup {
    fn drop(&mut self) {
        clear_interaction();
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct View {
    cards: Vec<Card>,
    visual: IslandVisual,
    text: TextCache,
    window: Popup,
    screen: RectI,
    scale: f32,
    interval: u32,
    underlay: windows::UI::Composition::CompositionDrawingSurface,
    origin: Instant,
    painted: Option<Instant>,
    settled: bool,
    print: art::Print,
    progress: f32,
    opacity: f32,
    last: Instant,
    registered: usize,
}
impl View {
    fn new(dev: &RenderDevice, owner: HWND, id: usize) -> Result<Self> {
        let screen = screen().ok_or_else(windows::core::Error::from_thread)?;
        let (width, height) = (screen.width(), screen.height());
        let scale = (width as f32 / 1400.).min(height as f32 / 788.);
        let class = w!("DeskmateAltTab");
        let instance = unsafe { GetModuleHandleW(None)? };
        static ONCE: std::sync::Once = std::sync::Once::new();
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
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED;
        let window =
            Popup(unsafe { CreateWindowExW(ex, class, w!("Deskmate Alt+Tab"), WS_POPUP, screen.left, screen.top, width, height, None, None, Some(instance.into()), None)? });
        unsafe {
            SetLayeredWindowAttributes(window.0, COLORREF(0), 255, LWA_ALPHA)?;
        }
        let mut visual = IslandVisual::beneath(dev, window.0)?;
        visual.resize_content(dev, width as f32, height as f32)?;
        visual.set_shape(Vector2 { x: width as f32, y: height as f32 }, Vector2 { x: 0., y: 0. }, 0., None, 0., false)?;
        let underlay = dev.create_surface(flow::W as f32, flow::H as f32)?;
        visual.pixel_backdrop(&underlay)?;
        visual.snap_pop(true)?;
        HITS.with_borrow_mut(|h| {
            h.owner = owner.0 as isize;
            h.id = id;
            h.width = width as f32;
            h.height = height as f32;
            h.scale = scale;
            h.click_through = false;
            h.poses.clear();
        });
        Ok(Self {
            cards: Vec::new(),
            visual,
            text: TextCache::default(),
            window,
            screen,
            scale,
            interval: 0,
            underlay,
            origin: Instant::now(),
            painted: None,
            settled: false,
            print: art::Print::default(),
            progress: 0.,
            opacity: 1.,
            last: Instant::now(),
            registered: 0,
        })
    }

    fn publish_hits(&self, owner: HWND, id: usize, selected: usize) {
        HITS.with_borrow_mut(|h| {
            h.owner = owner.0 as isize;
            h.id = id;
            h.width = self.screen.width() as f32;
            h.height = self.screen.height() as f32;
            h.scale = self.scale;
            h.selected = selected;
            h.click_through = false;
            h.poses.clear();
            h.poses.extend(self.cards.iter().map(|c| c.pose));
        });
    }

    #[cfg(test)]
    fn hit(&self, x_px: f32, y_px: f32, selected: usize) -> Option<usize> {
        let x = (x_px - self.screen.width() as f32 / 2.) / self.scale;
        let y = (y_px - self.screen.height() as f32 / 2.) / self.scale;
        self.cards.iter().filter(|c| c.pose.contains(x, y)).max_by_key(|c| c.index == selected).map(|c| c.index)
    }

    fn size(&self) -> (f32, f32) {
        (self.screen.width() as f32 / self.scale, self.screen.height() as f32 / self.scale)
    }

    fn prepare(&mut self, windows: &[isize], selected: usize, icons: &mut icons::IconCache) {
        self.cards = windows.iter().enumerate().map(|(i, h)| Card::new(i, *h, i == selected, icons)).collect();
        self.last = Instant::now();
    }

    fn background(&mut self, dev: &RenderDevice, cfg: &Config, back: &mut Background, now: Instant, motion: bool) -> Result<()> {
        if let Some(last) = self.painted
            && (!motion || now.duration_since(last).as_millis() < 14)
        {
            return Ok(());
        }
        // Normal speed follows real elapsed time, independently of card pace.
        let time = if motion { now.duration_since(self.origin).as_secs_f64() } else { 0. };
        let data = back.flow.render(time);
        // The reusable buffer is exactly H rows of W opaque BGRA pixels.
        unsafe {
            back.bitmap.CopyFromMemory(None, data.as_ptr().cast(), flow::W * 4)?;
        }
        draw_on(&self.underlay, &dev.dwrite, &self.text, cfg.active_theme(), 1., |p| {
            p.pixel_image(&back.bitmap, crate::layout::RectF { x: 0., y: 0., w: flow::W as f32, h: flow::H as f32 });
        })?;
        self.painted = Some(now);
        Ok(())
    }

    fn draw(&mut self, dev: &RenderDevice, cfg: &Config, slots: &[deck::Slot], selected: usize, progress: f32, t: f32) -> Result<()> {
        let scale = self.scale;
        let (w, h) = self.size();
        self.progress = progress;
        // Limit DWM work on any one frame. Every card has a labelled face
        // immediately, including windows with no live image.
        let end = (self.registered + 8).min(self.cards.len());
        for c in &mut self.cards[self.registered..end] {
            c.thumb = Thumb::new(self.window.0, HWND(c.handle as *mut _)).and_then(|thumb| {
                let size = thumb.source_size()?;
                Some((thumb, size))
            });
        }
        self.registered = end;
        for (c, slot) in self.cards.iter_mut().zip(slots) {
            c.lift = tween(c.from, c.index == selected, t);
            c.density = slot.scale;
            c.pose = slot.pose(progress, c.lift);
            let Some((thumb, size)) = &c.thumb else { continue };
            let alpha = c.pose.opacity;
            if alpha == 0 && c.last_rect.is_none() {
                continue;
            }
            let r = fitted(*size, c.pose.picture());
            let x = |v: f32| ((v + w * 0.5) * scale).round() as i32;
            let y = |v: f32| ((v + h * 0.5) * scale).round() as i32;
            let dest = RECT { left: x(r.x), top: y(r.y), right: x(r.x + r.w), bottom: y(r.y + r.h) };
            if c.last_rect == Some((dest, alpha)) {
                continue;
            }
            if thumb.place_faded(dest, alpha).is_err() {
                c.thumb = None;
            }
            c.last_rect = (alpha != 0).then_some((dest, alpha));
        }
        let opacity = deck::smooth(progress * 1.8);
        if self.opacity != opacity {
            self.visual.set_content_opacity(opacity)?;
            self.visual.set_backdrop_opacity(opacity)?;
            self.opacity = opacity;
        }
        draw_on(self.visual.content_surface(), &dev.dwrite, &self.text, cfg.active_theme(), scale, |p| {
            self.print.paint(p, (w, h), &mut self.cards, selected, progress, scale)
        })?;
        if self.interval == 0 {
            unsafe {
                SetWindowPos(self.window.0, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_builtin_theme_owns_alt_tab() {
        for (name, expected) in [("balatro", true), ("graphite", true), ("glass", false), ("light", false), ("black", false), ("unknown", false)] {
            let c = crate::config::parse(&format!("theme = \"{name}\"")).unwrap();
            assert_eq!(enabled(&c, false), expected, "{name}");
            assert!(!enabled(&c, true));
        }
        let custom = crate::config::parse("theme='balatro'\n[themes.balatro]\nbackdrop='glass'\ntint='#31425AA0'\naccent='#CCAA99'").unwrap();
        assert!(!enabled(&custom, false));
    }

    #[test]
    fn cycle_wraps_and_skips_the_foreground_only_if_present() {
        assert_eq!(advance(None, 0, false), None);
        assert_eq!(advance(Some(0), 1, true), Some(0));
        assert_eq!(advance(Some(0), 7, true), Some(6));
        assert_eq!(advance(Some(6), 7, false), Some(0));
        assert_eq!(advance(None, 7, false), Some(0));
        assert_eq!(advance(None, 7, true), Some(6));
        assert_eq!(advance(Some(4), 7, false), Some(5));
    }

    #[test]
    fn press_and_release_must_match_target() {
        assert_eq!(match_press_release(Some(Some(2)), Some(2)), ClickOutcome::Card(2));
        assert_eq!(match_press_release(Some(Some(2)), Some(3)), ClickOutcome::Ignore);
        assert_eq!(match_press_release(Some(Some(2)), None), ClickOutcome::Ignore);
        assert_eq!(match_press_release(Some(None), Some(2)), ClickOutcome::Ignore);
        assert_eq!(match_press_release(Some(None), None), ClickOutcome::Background);
        assert_eq!(match_press_release(None, Some(2)), ClickOutcome::Ignore);
    }

    #[test]
    fn rapid_reversals_start_at_the_last_drawn_position_and_snap_without_motion() {
        let lift = tween(0., true, 0.25);
        assert!(lift > 0. && lift < 1.);
        assert!((tween(lift, false, 0.) - lift).abs() < 0.0001);
        assert_eq!(tween(lift, false, 1.), 0.);
        assert_eq!(tween(lift, true, 1.), 1.);
        for count in 1..=32 {
            for slot in 0..count {
                let pose = deck::layout(count, (1400., 788.))[slot].pose(1., lift);
                let r = pose.picture();
                assert!(pose.contains(r.x + r.w / 2., r.y + r.h / 2.));
                assert!(!pose.contains(-680., -350.));
            }
        }
    }

    #[test]
    #[ignore = "synthetic Direct2D picture"]
    fn picture_alt_tab() {
        use crate::ui::painter::shot;
        let cfg = crate::config::parse("theme='balatro'").unwrap();
        for (name, progress) in [("alt-tab", 1.), ("alt-tab-deal", 0.35), ("alt-tab-gather", 0.16)] {
            shot::themed_at(name, 1400, 788, 1., cfg.active_theme(), |p| {
                let back = shot::synthetic_pbgra(p, flow::W, flow::H, flow::Flow::new().render(progress as f64));
                p.pixel_image(&back, crate::layout::RectF { x: 0., y: 0., w: 1400., h: 788. });
                let slots = deck::layout(12, (1400., 788.));
                let mut cards: Vec<_> = ["File Explorer", "Browser", "VS Code", "Spotify", "Terminal", "Photos", "Notes", "Calendar", "Mail", "Design", "Music", "Analytics"]
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        let lift = if i == 2 { 1. } else { 0. };
                        Card {
                            index: i,
                            name: name.to_string(),
                            title: [
                                "Projects",
                                "Alpine Journal",
                                "main.rs — Deskmate",
                                "Night Drive",
                                "PowerShell",
                                "Golden hour",
                                "Ideas",
                                "December",
                                "Inbox",
                                "Deskmate UI",
                                "Lo-fi Beats",
                                "Weekly",
                            ][i]
                                .into(),
                            icon: Some(shot::app_icon(p, 32, ['\u{E8B7}', '\u{E774}', '\u{E943}', '\u{E8D6}', '\u{E756}'][i % 5], crate::config::Rgba(46, 98, 142, 255))),
                            thumb: None,
                            handle: 0,
                            last_rect: None,
                            face: None,
                            pose: slots[i].pose(progress, lift),
                            density: slots[i].scale,
                            from: 0.,
                            lift,
                        }
                    })
                    .collect();
                let mut print = art::Print::default();
                print.paint(p, (1400., 788.), &mut cards, 2, progress, 1.);
                for card in &cards {
                    if card.pose.opacity < 255 {
                        continue;
                    }
                    let picture = shot::landscape(p, 368, 216, card.index);
                    p.moved(700., 394., |p| p.scaled_image(&picture, card.pose.picture()));
                }
            });
        }
    }

    #[test]
    #[ignore = "creates a native non-activating switcher with synthetic windows"]
    fn native_alt_tab_fixture() {
        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let owner = Popup(crate::window::overlay::create().unwrap());
        let cfg = crate::config::parse("theme='balatro'").unwrap();
        let mut back = Background::new(&dev).unwrap();
        let before = unsafe { GetForegroundWindow() };
        let mut v = View::new(&dev, owner.0, 1).unwrap();
        let windows = [owner.0.0 as isize; 32];
        let slots = deck::layout(windows.len(), v.size());
        let mut icons = icons::IconCache::default();
        v.prepare(&windows, 1, &mut icons);
        let start = Instant::now();
        v.background(&dev, &cfg, &mut back, start, false).unwrap();
        v.background(&dev, &cfg, &mut back, start + std::time::Duration::from_millis(17), false).unwrap();
        assert_eq!(v.painted, Some(start));
        let next = start + std::time::Duration::from_millis(34);
        v.background(&dev, &cfg, &mut back, next, true).unwrap();
        assert_eq!(v.painted, Some(next));
        v.background(&dev, &cfg, &mut back, next + std::time::Duration::from_millis(2), true).unwrap();
        assert_eq!(v.painted, Some(next));
        for (selected, t) in [(1, 0.), (1, 0.45), (1, 1.), (2, 1.), (31, 1.), (31, 0.7), (31, 0.3), (31, 0.15)] {
            v.draw(&dev, &cfg, &slots, selected, t, 1.).unwrap();
            assert_eq!(v.cards.len(), 32);
            assert_eq!(v.cards[selected].index, selected);
            assert_eq!(unsafe { GetForegroundWindow() }, before);
            if selected == 31 && t == 1. {
                let r = v.cards[2].pose.picture();
                let (hx, hy) = ((r.x + r.w / 2.) * v.scale + v.screen.width() as f32 / 2., (r.y + r.h / 2.) * v.scale + v.screen.height() as f32 / 2.);
                assert_eq!(v.hit(hx, hy, 31), Some(2));
            }
        }
        assert!(v.cards.iter().all(|c| c.face.is_some()));
        assert_eq!(v.registered, 32);
        let r = v.cards[2].pose.picture();
        let (hx, hy) = ((r.x + r.w / 2.) * v.scale + v.screen.width() as f32 / 2., (r.y + r.h / 2.) * v.scale + v.screen.height() as f32 / 2.);
        assert_eq!(v.hit(hx, hy, 31), None);
        let h = v.window.0;
        let now = Instant::now();
        let mut switcher = Switcher {
            owner: owner.0,
            timer: 35,
            back: Some(back),
            session: Some(Session { id: 1, slots, closing: false, windows: windows.to_vec(), selected: 6, view: Some(v), opened: now, changed: now }),
            ..Default::default()
        };
        keys::set_live_for_test(1);
        switcher.close(false, true);
        assert_eq!(keys::live_id(), 0);
        if let Some(s) = &switcher.session {
            assert!(s.closing);
            assert!(HITS.with_borrow(|h| h.click_through));
            assert_eq!(s.view.as_ref().unwrap().interval, FRAME_MS);
            switcher.frame(&dev, &cfg);
        }
        let light = crate::config::parse("theme='light'").unwrap();
        switcher.sync(&light, false, owner.0, 35, &dev);
        assert!(switcher.session.is_none());
        assert_eq!(keys::live_id(), 0);
        assert_eq!(unsafe { GetForegroundWindow() }, before);
        assert!(!unsafe { IsWindow(Some(h)) }.as_bool());
    }

    #[test]
    fn select_screen_rect_prefers_foreground_and_falls_back_to_primary() {
        use crate::monitors::MonitorInfo;
        let primary = MonitorInfo {
            id: "DISPLAY1".into(),
            rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 },
            scale: 1.0,
            primary: true,
        };
        let secondary = MonitorInfo {
            id: "DISPLAY2".into(),
            rect: RectI { left: 1920, top: 0, right: 3840, bottom: 1080 },
            scale: 1.0,
            primary: false,
        };
        assert_eq!(select_screen_rect(Some(secondary.rect), &[primary.clone(), secondary.clone()]), Some(secondary.rect));
        assert_eq!(select_screen_rect(None, &[secondary.clone(), primary.clone()]), Some(primary.rect));
        assert_eq!(select_screen_rect(None, &[secondary.clone()]), Some(secondary.rect));
        assert_eq!(select_screen_rect(None, &[]), None);
    }
}
