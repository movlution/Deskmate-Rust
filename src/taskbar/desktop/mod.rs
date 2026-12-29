//! Primary-monitor desktop surface. Never parent into Explorer or change the wallpaper.
mod model;
mod worker;
mod art;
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
    config::{Config, Theme, IconStyle},
    i18n::tr,
    layout::{RectI, RectF},
    render::{device::RenderDevice, image::upload_pbgra, island::IslandVisual},
    ui::painter::{TextCache, draw_on},
};
use worker::{Worker, Job, Reply};

const READY: u32 = WM_APP + 1;
const NOTICE: usize = 3;
const FRAME: usize = 1;
const CLOCK: usize = 2;
thread_local! {static HOST:RefCell<Option<Desktop>>=const{RefCell::new(None)};}
pub(crate) fn stop() {
    HOST.with(|slot| {
        if let Ok(mut s) = slot.try_borrow_mut() {
            s.take();
        }
    })
}
fn enabled(c: &Config, paused: bool) -> bool {
    !paused && c.taskbar.enabled && !c.taskbar.preview && c.taskbar.desktop_launcher && c.is_stock_balatro()
}
pub(crate) fn sync(c: &Config, paused: bool, dev: &RenderDevice) {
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
            match Desktop::new(dev, r, c) {
                Ok(h) => *s = Some(h),
                Err(e) => {
                    crate::log::debug(&format!("desktop launcher: {e}"));
                    return;
                }
            }
        }
        if let Some(h) = s.as_mut() {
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
    Sound,
    Refresh,
    Fold,
}
struct Desktop {
    dev: RenderDevice,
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
    folded: bool,
    sound: bool,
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
}
impl Desktop {
    fn new(dev: &RenderDevice, r: RectI, c: &Config) -> Result<Self> {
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

        let mut this = Self {
            dev: dev.clone(),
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
            folded: false,
            sound: false,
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
        };
        this.clock();
        this.draw()?;
        unsafe {
            SetWindowPos(hwnd, Some(HWND_BOTTOM), r.left, r.top, w, h, SWP_SHOWWINDOW | SWP_NOACTIVATE)?;
        }
        Ok(this)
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
        if self.sound {
            worker::sound(false)
        }
    }
    fn impact(&self, i: usize) -> f32 {
        self.hit.filter(|(k, _)| *k == i).map_or(1., |(_, t)| (self.age(t) / 530.).min(1.))
    }
    fn pose(&self, i: usize) -> model::Pose {
        let slots = self.order.len().min(5);
        let tilt = if self.motion && self.hover == Some(Hit::Card(i)) { ((self.point.0 - 720. - 184. * (i as f32 - (slots as f32 - 1.) / 2.)) / 26.).clamp(-4., 4.) } else { 0. };
        model::pose(i, slots, self.elapsed(self.deal), self.lift(i), tilt, self.pressed == Some(Hit::Card(i)), self.impact(i))
    }
    fn pick(&self, x: f32, y: f32) -> Option<Hit> {
        if self.folded {
            return Some(Hit::Fold);
        }
        if let Some((action, _)) = art::controls(self).into_iter().find(|(_, r)| r.contains(x, y)) {
            return Some(action);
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
    fn activate(&mut self, h: Hit) {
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
            Hit::Search => self.focus = true,
            Hit::Sound => self.sound = !self.sound,
            Hit::Refresh => {
                self.query.clear();
                self.rebuild();
                let _ = self.worker.tx.try_send(Job::Scan);
            }
            Hit::Fold => {
                self.folded = !self.folded;
                self.reset();
                let (w, h) = if self.folded { ((195. * self.scale) as i32, (52. * self.scale) as i32) } else { (self.r.width(), self.r.height()) };
                unsafe {
                    let _ = SetWindowPos(self.window.0, Some(HWND_BOTTOM), self.r.left, self.r.top, w, h, SWP_NOACTIVATE);
                }
            }
        }
        if self.sound {
            worker::sound(true)
        }
    }
    fn key(&mut self, k: VIRTUAL_KEY, repeat: bool) {
        if self.folded {
            if k == VK_RETURN {
                self.activate(Hit::Fold)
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
                self.query.pop();
                self.rebuild()
            }
            VK_LEFT | VK_RIGHT if n > 0 => self.choose((self.sel + if k == VK_LEFT { n - 1 } else { 1 }) % n),
            VK_NEXT | VK_DOWN => self.activate(Hit::Next),
            VK_PRIOR | VK_UP => self.activate(Hit::Prev),
            VK_TAB => self.activate(Hit::Tab((self.tab + 1) % 3)),
            VK_K if unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 => {
                self.query.clear();
                self.rebuild()
            }
            _ => (),
        }
    }
    fn clock(&mut self) {
        self.date = crate::platform::clock::long_date().to_uppercase();
        unsafe {
            SetTimer(Some(self.window.0), CLOCK, crate::platform::clock::delay_now(), None);
        }
        self.minute = chrono::Local::now().format("%H:%M").to_string();
    }
    fn draw(&mut self) -> Result<()> {
        crate::window::cursor::working(self.window.0, !self.loaded || self.pending.is_some());
        draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &self.theme, self.scale, |p| art::paint(self, p))
    }
    fn paint(&mut self) {
        if let Some((_, t)) = &self.message {
            let ms = 1600u32.saturating_sub(t.elapsed().as_millis() as u32);
            if ms == 0 {
                self.message = None
            } else {
                unsafe {
                    SetTimer(Some(self.window.0), NOTICE, ms, None);
                }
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
    fn event(&mut self, m: u32, w: usize, l: isize) -> bool {
        match m {
            READY => self.news(),
            WM_TIMER if w == FRAME => (),
            WM_TIMER if w == CLOCK => self.clock(),
            WM_TIMER if w == NOTICE => {
                self.message = None;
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
                cursor::hover(self.window.0, if h == Some(Hit::Search) { Target::Text } else { Target::button(h.is_some()) });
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
                    if let Some(a) = down
                        && (h == down || matches!(a, Hit::Card(_)) && (x - self.press_point.0).hypot(y - self.press_point.1) < 6.)
                    {
                        self.activate(a)
                    }
                }
            }
            WM_MOUSEWHEEL => {
                if self.order.len() > 5 {
                    self.activate(if (w >> 16) as i16 > 0 { Hit::Prev } else { Hit::Next })
                }
            }
            WM_KEYDOWN => self.key(VIRTUAL_KEY(w as u16), l & (1 << 30) != 0),
            WM_CHAR if !self.folded => {
                let ch = w as u16;
                if (0xd800..=0xdbff).contains(&ch) {
                    self.high = Some(ch);
                    return true;
                }
                if let Some(Ok(c)) = char::decode_utf16(self.high.take().into_iter().chain([ch])).next()
                    && !c.is_control()
                    && self.query.len() < 120
                {
                    self.query.push(c);
                    self.rebuild()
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
    if m == WM_WINDOWPOSCHANGING && l.0 != 0 {
        // Activation must never raise this surface over another app.
        let pos = unsafe { &mut *(l.0 as *mut WINDOWPOS) };
        if !pos.flags.contains(SWP_NOZORDER) {
            pos.hwndInsertAfter = HWND_BOTTOM;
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
        let mut h = Desktop::new(&dev, RectI { left: -30000, top: -30000, right: -29040, bottom: -29460 }, &cfg).unwrap();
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
        h.activate(Hit::Refresh);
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
