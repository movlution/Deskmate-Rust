//! The dock's Quick Controls flyout: compact radio and system buttons,
//! levels, device selection, and the shared per-app audio mixer.

use windows::Win32::System::SystemInformation::GetTickCount64;

use crate::config::Rgba;
use crate::controls::mixer::MixerId;
use crate::controls::panel::{draw_level_rail, draw_switch, draw_tile as paint_control_tile, paint_mixer, paint_sound_actions};
use crate::i18n::tr;
use crate::ui::hit::{Action, HitRegion};
use crate::controls::tiles::{
    CtlAction, DetailRow, RowControl, Slider, TILES_PER_PAGE, TileId, battery_color, battery_glyph, detail_empty, detail_help, detail_kind_of, detail_link, detail_rows,
    detail_title, merged, pages, percent, requested_toggle, should_send, tiles, volume_glyph,
};
use crate::controls::service::{ControlAction, ControlsState, DetailKind, PendingService, Service};
use crate::controls::system::KEYS_CAST;
use crate::events::EventSender;
use crate::layout::RectF;
use crate::popups::volume_keys::next_level;
use crate::ui::painter::{Align, Painter, TextStyle};

mod draw;

pub const WIDTH: f32 = 344.0;
const PAD: f32 = 14.0;
const GAP: f32 = 8.0;
const TILE_BTN_H: f32 = 44.0;
const TILE_LABEL_H: f32 = 20.0;
const TILE_CELL_H: f32 = TILE_BTN_H + TILE_LABEL_H;
const TILE_GAP: f32 = 6.0;
const DOTS_H: f32 = 28.0;
const PAGE_TARGET_W: f32 = 36.0;
const SLIDER_ROW_H: f32 = 40.0;
const SLIDER_BTN: f32 = 28.0;
const AUDIO_ACTION_H: f32 = 26.0;
const FOOTER_H: f32 = 26.0;
const HEAD_H: f32 = 32.0;
const DETAIL_FOOT_H: f32 = 26.0;
const DETAIL_ROW_H: f32 = 42.0;
const OUTPUT_ROW_H: f32 = 36.0;
const WHEEL_STEP: f32 = 42.0;
const WHEEL_DELTA: i32 = 120;

const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const GLYPH_SUN: char = '\u{E706}';
const GLYPH_BACK: char = '\u{E72B}';
const GLYPH_CHECK: char = '\u{E73E}';
const GLYPH_GEAR: char = '\u{E713}';
const GLYPH_REFRESH: char = '\u{E72C}';
const GLYPH_SPEAKERS: char = '\u{E7F5}';

/// Cached values from the dock so the first frame paints instantly.
#[derive(Clone, Debug, Default)]
pub struct QuickSeed {
    pub volume: Option<(f32, bool)>,
    pub mic_muted: Option<bool>,
    pub wifi: Option<bool>,
    pub wifi_name: Option<String>,
    pub battery: Option<(u8, bool)>,
    pub brightness: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickPage {
    Main,
    Detail(DetailKind),
    Outputs,
}

#[derive(Clone, Debug, PartialEq)]
pub enum QuickAction {
    Toggle(TileId),
    More(TileId),
    Page(usize),
    SpeakerMute,
    CycleScreen(u64),
    ShowOutputs,
    PickOutput(String),
    Slider(Slider, RectF),
    OpenMixer,
    MixerSlider(MixerId, RectF),
    MixerMute(MixerId),
    ScrollMixer(i32),
    Settings,
    Back,
    Rescan,
    MoreSettings,
    Help,
    DetailAction(CtlAction),
}

#[derive(Clone, Debug)]
pub struct QuickHit {
    pub rect: RectF,
    pub hover: Option<RectF>,
    pub action: QuickAction,
}

#[derive(Clone, Copy)]
struct MixerDrag {
    id: MixerId,
    track: RectF,
    level: f32,
    last_send: Option<u64>,
}

pub struct QuickState {
    service: Service,
    start: Option<PendingService>,
    pub state: ControlsState,
    pub page: QuickPage,
    pub tile_page: usize,
    pub dragging: Option<(Slider, RectF)>,
    mixer_drag: Option<MixerDrag>,
    mixer_scroll: f32,
    mixer_page_rows: usize,
    last_send: Option<u64>,
    wheel_slider: Option<(Slider, i32)>,
    wheel_tiles: i32,
    pub scroll: f32,
    pending: Option<String>,
    /// Discrete OS commands in flight; selected/checked always reflects the
    /// last authoritative observation. No timers or animation while idle.
    waiting: Vec<(QuickAction,u64)>,
    pub hits: Vec<QuickHit>,
    pointer: Option<(f32, f32)>,
    pressed: Option<QuickAction>,
    keyboard: Option<QuickAction>,
}

fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

const TILES_H: f32 = 2.0 * TILE_CELL_H + TILE_GAP;
const LEVELS_H: f32 = 2.0 * SLIDER_ROW_H + AUDIO_ACTION_H + TILE_GAP;
// Keep the same footprint when switching subpages, regardless of live devices.
const HEIGHT: f32 = 2.0 * PAD + TILES_H + GAP + LEVELS_H + 6.0 + FOOTER_H;

/// Slider fraction 0..=1 at pointer `x` inside `track`.
pub fn slider_frac(track: RectF, x: f32) -> f32 {
    if track.w <= 0.0 { 0.0 } else { ((x - track.x) / track.w).clamp(0.0, 1.0) }
}

impl QuickState {
    pub fn open(tx: EventSender, seed: QuickSeed) -> Self {
        let (service, start) = Service::prepare(tx);
        let state = ControlsState {
            volume: seed.volume,
            mic_muted: seed.mic_muted,
            wifi: seed.wifi,
            wifi_name: seed.wifi_name,
            battery: seed.battery,
            brightness: seed.brightness,
            ..ControlsState::default()
        };
        QuickState {
            service,
            start: Some(start),
            state,
            page: QuickPage::Main,
            tile_page: 0,
            dragging: None,
            mixer_drag: None,
            mixer_scroll: 0.0,
            mixer_page_rows: 1,
            last_send: None,
            wheel_slider: None,
            wheel_tiles: 0,
            scroll: 0.0,
            pending: None,
            waiting: Vec::new(),
            hits: Vec::new(),
            pointer: None,
            pressed: None,
            keyboard: None,
        }
    }

    pub fn start_refresh(&mut self) {
        if let Some(start) = self.start.take() {
            start.start();
        }
    }

    pub fn size_dip(&self) -> (f32, f32) {
        (WIDTH, HEIGHT)
    }

    pub fn on_controls(&mut self, mut incoming: ControlsState) -> bool {
        if !self.service.accepts(&incoming) {
            return false;
        }
        self.pending = None;
        self.waiting.clear(); // source and answered sequence already validated
        let drag = self.dragging.map(|(s, _)| {
            let v = match s {
                Slider::Volume => self.state.volume.map_or(0.0, |(v, _)| v),
                Slider::Brightness => self.state.brightness.unwrap_or(0.0),
            };
            (s, v)
        });
        if self.page != QuickPage::Detail(DetailKind::Mixer) {
            incoming.mixer = None;
            self.mixer_drag = None;
        } else if let Some(drag) = self.mixer_drag {
            if let Some(row) = incoming.mixer.as_mut().filter(|m| !m.unavailable).and_then(|m| m.rows.iter_mut().find(|r| r.id == drag.id)) {
                row.level = drag.level;
                row.mixed_level = false;
            } else {
                self.mixer_drag = None;
                self.reset_pointer();
            }
        }
        let mut next = merged(incoming, drag);
        if matches!(drag,Some((Slider::Brightness,_))) { next.monitor = self.state.monitor; }
        self.state = next;
        true
    }

    pub fn on_volume_event(&mut self, level: f32, muted: bool) -> bool {
        self.on_volume_state(Some((level, muted)))
    }

    pub fn on_volume_state(&mut self, volume: Option<(f32, bool)>) -> bool {
        if matches!(self.dragging, Some((Slider::Volume, _))) {
            return false;
        }
        self.state.volume = volume;
        true
    }

    pub fn on_output_changed(&mut self, volume: Option<(f32, bool)>) -> bool {
        self.cancel_drag();
        self.wheel_slider = None;
        self.state.volume = volume;
        if self.page == QuickPage::Detail(DetailKind::Mixer) {
            self.keyboard = None;
            self.mixer_scroll = 0.0;
            self.state.mixer = None;
            self.state.error = None;
            self.service.act(ControlAction::RefreshAudio);
        }
        true
    }

    pub fn on_mic_event(&mut self, muted: bool) -> bool {
        self.state.mic_muted = Some(muted);
        true
    }

    pub fn on_brightness_event(&mut self, pct: u8) -> bool {
        if self.state.monitor.is_external() { return false; }
        if matches!(self.dragging, Some((Slider::Brightness, _))) {
            return false;
        }
        self.state.brightness = Some(f32::from(pct) / 100.0);
        true
    }

    pub fn hit_at(&self, x: f32, y: f32) -> Option<&QuickHit> {
        self.hits.iter().rev().find(|h| h.rect.contains(x, y))
    }

    fn keyboard_hit(&self) -> Option<&QuickHit> {
        let target = self.keyboard.as_ref()?;
        self.hits.iter().find(|hit| match (&hit.action, target) {
            (QuickAction::MixerSlider(a, _), QuickAction::MixerSlider(b, _)) => a == b,
            (QuickAction::Slider(a, _), QuickAction::Slider(b, _)) => a == b,
            (a, b) => a == b,
        })
    }

    pub fn on_key(&mut self, key: u16, shift: bool) -> Option<(bool, Option<(f32, bool)>)> {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP};
        if self.has_drag() {
            return None;
        }
        let key = VIRTUAL_KEY(key);
        if key == VK_TAB {
            let n = self.hits.len();
            if n == 0 {
                return Some((false, None));
            }
            let before = self.keyboard_hit().and_then(|hit| self.hits.iter().position(|h| std::ptr::eq(h, hit)));
            let next = match (before, shift) {
                (Some(i), true) => (i + n - 1) % n,
                (Some(i), false) => (i + 1) % n,
                (None, true) => n - 1,
                (None, false) => 0,
            };
            self.keyboard = Some(self.hits[next].action.clone());
            self.move_pointer(None);
            return Some((true, None));
        }
        if self.page == QuickPage::Detail(DetailKind::Mixer) && matches!(key, VK_PRIOR | VK_NEXT) {
            let direction = if key == VK_NEXT { 1.0 } else { -1.0 };
            let changed = self.scroll_mixer(direction * self.mixer_page_rows as f32);
            if changed {
                self.keyboard = Some(QuickAction::Back);
            }
            return Some((changed, None));
        }
        let hit = self.keyboard_hit()?.clone();
        if matches!(key, VK_RETURN | VK_SPACE) {
            if matches!(hit.action, QuickAction::Slider(..) | QuickAction::MixerSlider(..)) {
                return Some((false, None));
            }
            let from = self.page;
            let result = self.click(&hit.action);
            if result.0 {
                self.keyboard = match (from, self.page, &hit.action) {
                    (QuickPage::Detail(DetailKind::Mixer), QuickPage::Main, QuickAction::Back) => Some(QuickAction::OpenMixer),
                    (QuickPage::Outputs, QuickPage::Main, QuickAction::Back | QuickAction::PickOutput(_)) => Some(QuickAction::ShowOutputs),
                    (_, QuickPage::Detail(_) | QuickPage::Outputs, QuickAction::OpenMixer | QuickAction::More(_) | QuickAction::ShowOutputs) => Some(QuickAction::Back),
                    (_, _, QuickAction::ScrollMixer(_)) => Some(QuickAction::Back),
                    _ => Some(hit.action),
                };
            }
            return Some(result);
        }
        if !matches!(key, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END) {
            return None;
        }
        let frac = |now: f32| match key {
            VK_HOME => 0.0,
            VK_END => 1.0,
            VK_LEFT | VK_DOWN => (now - 0.05).clamp(0.0, 1.0),
            _ => (now + 0.05).clamp(0.0, 1.0),
        };
        let track_x = |track: RectF, f: f32| {
            // At the endpoints go just outside the rail, so physical-coordinate
            // rounding can never turn Home/End into 0.00001 or 0.99999.
            if f <= 0.0 {
                track.x - 1.0
            } else if f >= 1.0 {
                track.x + track.w + 1.0
            } else {
                track.x + track.w * f
            }
        };
        match hit.action {
            QuickAction::Slider(slider, track) => {
                let current = match slider {
                    Slider::Volume => self.state.volume.map(|(v, _)| v),
                    Slider::Brightness => self.state.brightness,
                }?;
                self.dragging = Some((slider, track));
                let dock_volume = self.drag_to(track_x(track, frac(current)), true);
                Some((true, dock_volume))
            }
            QuickAction::MixerSlider(id, track) => {
                let now = self.state.mixer.as_ref()?.rows.iter().find(|r| r.id == id)?.level;
                if !self.begin_mixer_drag(id, track) {
                    return Some((false, None));
                }
                let dock_volume = self.drag_to(track_x(track, frac(now)), true);
                Some((true, dock_volume))
            }
            _ => None,
        }
    }

    fn hovered_rect(&self) -> Option<RectF> {
        if self.has_drag() {
            return None;
        }
        let (x, y) = self.pointer?;
        self.hit_at(x, y)?.hover
    }

    /// A press is tactility, not success. Split Wi-Fi/BT tiles use their own
    /// half's short underline; rows and switches stay inside their hit face.
    pub(super) fn held_rect(&self) -> Option<RectF> {
        if self.has_drag() { return None; }
        let (x,y) = self.pointer?;
        let hit = self.hit_at(x,y)?;
        let held = self.pressed.as_ref()?;
        if &hit.action != held || matches!(held, QuickAction::Slider(..) | QuickAction::MixerSlider(..)) { return None; }
        hit.hover.or_else(|| Some(hit.rect.inset(2.0)))
    }

    pub fn move_pointer(&mut self, point: Option<(f32, f32)>) -> bool {
        let before = (self.hovered_rect(),self.held_rect());
        self.pointer = point;
        if point.is_none() && !self.has_drag() { self.pressed = None; }
        (self.hovered_rect(),self.held_rect()) != before
    }

    pub fn press_at(&mut self, x: f32, y: f32) -> Option<QuickAction> {
        let action = self.hit_at(x, y).map(|h| h.action.clone());
        self.keyboard = None;
        self.pointer = Some((x,y));
        self.pressed = action.clone();
        action
    }

    pub fn release_at(&mut self, x: f32, y: f32) -> Option<QuickAction> {
        let action = self.pressed.take()?;
        (self.hit_at(x, y)?.action == action).then_some(action)
    }

    pub fn reset_pointer(&mut self) {
        self.pointer = None;
        self.pressed = None;
    }

    pub fn has_drag(&self) -> bool {
        self.dragging.is_some() || self.mixer_drag.is_some()
    }

    pub fn begin_mixer_drag(&mut self, id: MixerId, track: RectF) -> bool {
        if self.page != QuickPage::Detail(DetailKind::Mixer) || self.has_drag() || track.w <= 0.0 {
            return false;
        }
        let Some(row) = self.state.mixer.as_ref().filter(|m| !m.unavailable).and_then(|m| m.rows.iter().find(|r| r.id == id)) else {
            return false;
        };
        self.mixer_drag = Some(MixerDrag { id, track, level: row.level, last_send: None });
        true
    }

    pub fn cancel_drag(&mut self) {
        self.dragging = None;
        self.mixer_drag = None;
        self.last_send = None;
        self.reset_pointer();
    }

    /// Reports a quick-bar volume update only for the master slider, never for an app.
    pub fn drag_to(&mut self, x: f32, done: bool) -> Option<(f32, bool)> {
        if let Some(mut drag) = self.mixer_drag.take() {
            if self.page == QuickPage::Detail(DetailKind::Mixer) && x.is_finite() {
                let row = self.state.mixer.as_mut().filter(|m| !m.unavailable).and_then(|m| m.rows.iter_mut().find(|r| r.id == drag.id));
                if let Some(row) = row {
                    drag.level = slider_frac(drag.track, x);
                    row.level = drag.level;
                    row.mixed_level = false;
                    let now = tick_ms();
                    if should_send(drag.last_send, now, done) {
                        self.service.act(ControlAction::MixerLevel(drag.id, drag.level));
                        drag.last_send = Some(now);
                    }
                    self.mixer_drag = (!done).then_some(drag);
                }
            }
            return None;
        }
        let (slider, track) = self.dragging?;
        let f = slider_frac(track, x);
        if done {
            self.dragging = None;
        }
        let mut dock_vol = None;
        match slider {
            Slider::Volume => {
                if let Some((_, muted)) = self.state.volume {
                    let m = muted && f <= 0.0;
                    self.state.volume = Some((f, m));
                    dock_vol = Some((f, m));
                }
            }
            Slider::Brightness => {
                if self.state.brightness.is_some() {
                    self.state.brightness = Some(f);
                }
            }
        }
        let now = tick_ms();
        if should_send(self.last_send, now, done) {
            self.service.act(match slider {
                Slider::Volume => ControlAction::Volume(f),
                Slider::Brightness => ControlAction::Brightness(self.state.monitor.epoch, f),
            });
            self.last_send = if done { None } else { Some(now) };
        }
        dock_vol
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        if delta == 0 || self.has_drag() {
            return false;
        }
        match self.page {
            QuickPage::Main => {
                let last = pages(tiles(&self.state).len()) - 1;
                if (delta > 0 && self.tile_page == 0) || (delta < 0 && self.tile_page == last) {
                    self.wheel_tiles = 0;
                    return false;
                }
                self.wheel_tiles += delta;
                let steps = self.wheel_tiles / WHEEL_DELTA;
                self.wheel_tiles %= WHEEL_DELTA;
                let next = self.tile_page.saturating_add_signed(-(steps as isize)).min(last);
                self.select_tile_page(next)
            }
            QuickPage::Detail(DetailKind::Mixer) => self.scroll_mixer(-delta as f32 / WHEEL_DELTA as f32),
            QuickPage::Detail(_) | QuickPage::Outputs => {
                let next = (self.scroll - delta as f32 / WHEEL_DELTA as f32 * WHEEL_STEP).max(0.0);
                if next == self.scroll {
                    return false;
                }
                self.reset_pointer();
                self.scroll = next;
                true
            }
        }
    }

    fn select_tile_page(&mut self, page: usize) -> bool {
        if self.page != QuickPage::Main || page >= pages(tiles(&self.state).len()) || page == self.tile_page {
            return false;
        }
        self.reset_pointer();
        self.tile_page = page;
        self.wheel_tiles = 0;
        true
    }

    /// Handles mouse-wheel at (`x`, `y`) DIP: adjusts a hovered slider on the
    /// main page, otherwise flips tile pages or scrolls the list.
    pub fn on_wheel_at(&mut self, x: f32, y: f32, delta: i32) -> (bool, Option<(f32, bool)>) {
        if delta == 0 || self.has_drag() {
            return (false, None);
        }
        let (w, h) = self.size_dip();
        if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
            self.wheel_slider = None;
            self.wheel_tiles = 0;
            return (false, None);
        }
        if self.page == QuickPage::Main
            && let Some(QuickAction::Slider(slider, _)) = self.hit_at(x, y).map(|h| h.action.clone())
        {
            self.wheel_tiles = 0;
            let remainder = self.wheel_slider.filter(|(previous, _)| *previous == slider).map_or(0, |(_, rest)| rest);
            let total = remainder + delta;
            let steps = total / WHEEL_DELTA;
            self.wheel_slider = Some((slider, total % WHEEL_DELTA));
            if steps == 0 {
                return (false, None);
            }
            return match slider {
                Slider::Volume => {
                    let Some((level, muted)) = self.state.volume else { return (false, None) };
                    let mut next = level;
                    for _ in 0..steps.abs() {
                        next = next_level(next, steps > 0);
                    }
                    let next_muted = muted && next <= 0.0;
                    self.state.volume = Some((next, next_muted));
                    self.service.act(ControlAction::Volume(next));
                    (true, Some((next, next_muted)))
                }
                Slider::Brightness => {
                    let Some(b) = self.state.brightness else { return (false, None) };
                    let next = (b + steps as f32 * 0.05).clamp(0.0, 1.0);
                    self.state.brightness = Some(next);
                    self.service.act(ControlAction::Brightness(self.state.monitor.epoch, next));
                    (true, None)
                }
            };
        }
        self.wheel_slider = None;
        (self.on_wheel(delta), None)
    }

    fn show_page(&mut self, page: QuickPage) {
        self.cancel_drag();
        self.keyboard = None;
        self.mixer_scroll = 0.0;
        self.mixer_page_rows = 1;
        self.state.mixer = None;
        self.page = page;
        self.scroll = 0.0;
        self.pending = None;
        self.state.error = None;
        if matches!(page, QuickPage::Detail(_)) {
            self.state.list_ready = false;
            self.state.list_slow = false;
        }
    }

    pub(super) fn pending_delay(&mut self, now: u64) -> Option<u32> {
        self.waiting.retain(|(_, due)| *due > now);
        self.waiting.iter().map(|(_, due)| due.saturating_sub(now) as u32).min()
    }

    fn request(&mut self, action: &QuickAction, cmd: ControlAction) -> bool {
        let now = tick_ms();
        self.pending_delay(now);
        if self.waiting.iter().any(|(a,_)| a == action) || self.waiting.len() >= 32 { return false; }
        self.waiting.push((action.clone(), now.saturating_add(4500)));
        self.service.act(cmd);
        true
    }
    pub fn click(&mut self, action: &QuickAction) -> (bool, Option<(f32, bool)>) {
        self.wheel_tiles = 0;
        self.wheel_slider = None;
        match action {
            QuickAction::Slider(_, _) | QuickAction::MixerSlider(_, _) => (false, None),
            QuickAction::OpenMixer if self.page == QuickPage::Main => {
                self.show_page(QuickPage::Detail(DetailKind::Mixer));
                self.service.act(ControlAction::Detail(Some(DetailKind::Mixer)));
                (true, None)
            }
            QuickAction::OpenMixer => (false, None),
            QuickAction::MixerMute(id) => (self.mute_mixer(*id), None),
            QuickAction::ScrollMixer(by) => (self.scroll_mixer(*by as f32 * self.mixer_page_rows as f32), None),
            QuickAction::Toggle(id) => {
                let Some(a) = requested_toggle(&self.state,*id) else { return (false,None) };
                (self.request(action,a), None)
            }
            QuickAction::More(id) => match detail_kind_of(*id) {
                Some(kind) => {
                    self.show_page(QuickPage::Detail(kind));
                    self.service.act(ControlAction::Detail(Some(kind)));
                    (true, None)
                }
                None => (false, None),
            },
            QuickAction::Page(i) => (self.select_tile_page(*i), None),
            QuickAction::SpeakerMute => {
                let Some((_,muted)) = self.state.volume else { return (false,None) };
                (self.request(action, ControlAction::SpeakerMute(!muted)), None)
            }
            QuickAction::CycleScreen(epoch) => {
                if self.state.monitor.count < 2 || self.state.monitor.epoch != *epoch { return (false,None); }
                (self.request(action, ControlAction::CycleScreen(*epoch)),None)
            }
            QuickAction::ShowOutputs => {
                self.show_page(QuickPage::Outputs);
                (true, None)
            }
            QuickAction::PickOutput(id) => {
                if self.page != QuickPage::Outputs || !self.state.outputs.iter().any(|o| &o.id == id) {
                    return (false, None);
                }
                if !self.request(action,ControlAction::OutputDevice(id.clone())) { return (false,None); }
                self.show_page(QuickPage::Main);
                (true, None)
            }
            QuickAction::Back => {
                let was_detail = matches!(self.page, QuickPage::Detail(_));
                self.show_page(QuickPage::Main);
                if was_detail {
                    self.service.act(ControlAction::Detail(None));
                }
                (true, None)
            }
            QuickAction::Rescan => {
                self.service.act(ControlAction::Rescan);
                (false, None)
            }
            QuickAction::MoreSettings => {
                let url = match self.page {
                    QuickPage::Detail(kind) => detail_link(kind).1,
                    QuickPage::Outputs => "ms-settings:sound",
                    QuickPage::Main => "ms-settings:",
                };
                self.service.act(ControlAction::Open(url));
                (false, None)
            }
            QuickAction::Help => {
                if let QuickPage::Detail(kind) = self.page
                    && let Some((_, page)) = detail_help(kind, &self.state)
                {
                    self.service.act(ControlAction::Open(page));
                }
                (false, None)
            }
            QuickAction::Settings => {
                self.service.act(ControlAction::Open("ms-settings:"));
                (false, None)
            }
            QuickAction::DetailAction(a) => (self.apply_detail_action(a), None),
        }
    }

    fn scroll_mixer(&mut self, by: f32) -> bool {
        if self.page != QuickPage::Detail(DetailKind::Mixer) || !by.is_finite() {
            return false;
        }
        let n = self.state.mixer.as_ref().filter(|mix| !mix.unavailable).map_or(0, |mix| mix.rows.len());
        let next = (self.mixer_scroll + by).clamp(0.0, n.saturating_sub(self.mixer_page_rows) as f32);
        if next == self.mixer_scroll {
            return false;
        }
        self.reset_pointer();
        self.mixer_scroll = next;
        true
    }

    fn mute_mixer(&mut self, id: MixerId) -> bool {
        if self.page != QuickPage::Detail(DetailKind::Mixer) {
            return false;
        }
        let Some(row) = self.state.mixer.as_mut().filter(|m| !m.unavailable).and_then(|m| m.rows.iter_mut().find(|r| r.id == id)) else {
            return false;
        };
        let mute = row.mixed_mute || !row.muted;
        self.request(&QuickAction::MixerMute(id), ControlAction::MixerMute(id,mute))
    }

    fn apply_detail_action(&mut self, a: &CtlAction) -> bool {
        let st = &mut self.state;
        let out = match a {
            CtlAction::WifiRow(i) => st.networks.get(*i).map(|n| {
                self.pending = Some(n.ssid.clone());
                if n.connected { ControlAction::WifiDisconnect } else { ControlAction::WifiConnect(n.clone()) }
            }),
            CtlAction::BtRow(i) => st.bt_devices.get(*i).filter(|d| d.audio).map(|d| {
                self.pending = Some(d.address.clone());
                ControlAction::BtConnect(d.address.clone(), !d.connected)
            }),
            CtlAction::AccessRow(item) => {
                use crate::controls::access::AccessItem;
                let ac = &mut st.access;
                let slot = match item {
                    AccessItem::Magnifier => &mut ac.magnifier,
                    AccessItem::ColorFilters => &mut ac.color_filters,
                    AccessItem::Narrator => &mut ac.narrator,
                    AccessItem::MonoAudio => &mut ac.mono_audio,
                    AccessItem::LiveCaptions => &mut ac.live_captions,
                    AccessItem::StickyKeys => &mut ac.sticky_keys,
                    AccessItem::VoiceAccess => &mut ac.voice_access,
                };
                slot.map(|on| {
                    *slot = Some(!on);
                    ControlAction::Access(*item, !on)
                })
            }
            CtlAction::ProjectRow(m) => {
                st.project = Some(*m);
                Some(ControlAction::Project(*m))
            }
            CtlAction::CastRow => Some(ControlAction::Keys(KEYS_CAST)),
            _ => None,
        };
        if let Some(c) = out {
            self.service.act(c);
            true
        } else {
            false
        }
    }
}

fn draw_detail_row(p: &mut Painter, r: RectF, row: &DetailRow, hits: &mut Vec<QuickHit>) {
    let theme = p.theme.clone();
    let bg = if row.selected { fade(theme.text, 0x18) } else { fade(theme.text, 0x0C) };
    p.round_rect(r, 10.0, bg);
    if row.selected {
        p.round_rect(RectF { x: r.x + 2.0, y: r.y + 8.0, w: 3.0, h: r.h - 16.0 }, 1.5, theme.accent);
    }
    p.icon(row.glyph, RectF { x: r.x + 8.0, w: 28.0, ..r }, 14.0, theme.text);
    let right_w = match row.control {
        RowControl::None => 0.0,
        RowControl::Switch(_) => 50.0,
        RowControl::Button(_) => 90.0,
    };
    let text_x = r.x + 40.0;
    let text_w = r.w - 40.0 - right_w - 8.0;
    let title = TextStyle { size: 12.5, weight: if row.selected { 700 } else { 600 }, color: theme.text, ..TextStyle::default() };
    match &row.sub {
        Some(sub) => {
            p.text(&row.title, RectF { x: text_x, y: r.y + 4.0, w: text_w, h: 18.0 }, &title);
            let st = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
            p.text(sub, RectF { x: text_x, y: r.y + 21.0, w: text_w, h: 16.0 }, &st);
        }
        None => p.text(&row.title, RectF { x: text_x, w: text_w, ..r }, &title),
    }
    if row.selected && row.control == RowControl::None {
        p.icon(GLYPH_CHECK, RectF { x: r.x + r.w - 28.0, w: 24.0, ..r }, 11.0, theme.accent);
    }
    let Some(action) = &row.action else { return };
    let hit = match row.control {
        RowControl::None => r,
        RowControl::Switch(on) => {
            let sw = RectF { x: r.x + r.w - 48.0, y: r.y + r.h / 2.0 - 10.0, w: 40.0, h: 20.0 };
            draw_switch(p, sw, on);
            r
        }
        RowControl::Button(label) => {
            let b = RectF { x: r.x + r.w - 90.0, y: r.y + r.h / 2.0 - 13.0, w: 82.0, h: 26.0 };
            p.round_rect(b, 8.0, fade(theme.text, 0x1C));
            let bt = TextStyle { size: 11.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
            p.text(label, b, &bt);
            b
        }
    };
    hits.push(QuickHit { rect: hit, hover: Some(hit), action: QuickAction::DetailAction(action.clone()) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_fraction_clamps_to_zero_and_one() {
        let track = RectF { x: 50.0, y: 10.0, w: 200.0, h: 16.0 };
        assert_eq!(slider_frac(track, 0.0), 0.0);
        assert_eq!(slider_frac(track, 50.0), 0.0);
        assert_eq!(slider_frac(track, 150.0), 0.5);
        assert_eq!(slider_frac(track, 300.0), 1.0);
    }

    #[test]
    fn device_updates_do_not_move_controls_in_the_open_panel() {
        use crate::ui::painter::shot;
        use windows::Win32::Foundation::HWND;
        let (tx, _) = EventSender::new(HWND::default());
        let mut q = QuickState::open(tx, QuickSeed { volume: Some((0.6, false)), ..QuickSeed::default() });
        let dev = shot::device();
        let paint = |q: &mut QuickState| {
            let (w, h) = q.size_dip();
            shot::drawn(&dev, (w as u32, h as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| q.draw(p));
            let locate = |test: fn(&QuickAction) -> bool| {
                let r = q.hits.iter().find(|h| test(&h.action)).unwrap().rect;
                (r.x, r.y, r.w, r.h)
            };
            (
                (w, h),
                locate(|a| matches!(a, QuickAction::Slider(Slider::Volume, _))),
                locate(|a| matches!(a, QuickAction::More(TileId::Accessibility))),
                locate(|a| matches!(a, QuickAction::Settings)),
            )
        };
        let initial = paint(&mut q);
        assert!(!q.hits.iter().any(|h| matches!(h.action, QuickAction::Slider(Slider::Brightness, _) | QuickAction::ShowOutputs)));
        assert!(q.on_controls(q.service.stamp(ControlsState {
            brightness: Some(0.7),
            volume: Some((0.6, false)),
            wifi: Some(true),
            bluetooth: Some(false),
            airplane: Some(false),
            outputs: vec![crate::controls::audio::Output { id: "1".into(), name: "Speakers".into(), default: true }],
            ..ControlsState::default()
        })));
        assert_eq!(paint(&mut q), initial);
        assert!(q.hits.iter().any(|h| matches!(h.action, QuickAction::Slider(Slider::Brightness, _))));
        assert!(q.hits.iter().any(|h| matches!(h.action, QuickAction::ShowOutputs)));
    }

    #[test]
    fn clicking_either_dot_repaints_the_corresponding_tiles_and_hits() {
        use crate::ui::painter::shot;
        use windows::Win32::Foundation::HWND;
        let (tx, _) = EventSender::new(HWND::default());
        let mut q = QuickState::open(tx, QuickSeed { wifi: Some(true), ..QuickSeed::default() });
        let dev = shot::device();
        let render = |q: &mut QuickState| {
            let (w, h) = q.size_dip();
            shot::drawn(&dev, (w as u32, h as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| q.draw(p))
        };
        let click_dot = |q: &mut QuickState, index| {
            let hit = q.hits.iter().find(|h| h.action == QuickAction::Page(index)).unwrap().rect;
            assert!(hit.w >= 32.0 && hit.h >= 24.0);
            let action = q.hit_at(hit.x + 3.0, hit.y + 3.0).unwrap().action.clone();
            assert_eq!(action, QuickAction::Page(index));
            assert_eq!(q.click(&action), (true, None));
        };
        let first = render(&mut q);
        assert!(q.hits.iter().any(|h| h.action == QuickAction::More(TileId::Wifi)));
        assert!(!q.hits.iter().any(|h| h.action == QuickAction::More(TileId::Cast)));
        click_dot(&mut q, 1);
        let second = render(&mut q);
        assert_eq!(q.tile_page, 1);
        assert_eq!(first.len(), second.len());
        let tile_pixels = WIDTH as usize * (PAD + 2.0 * TILE_CELL_H + GAP) as usize * 4;
        assert_ne!(&first[..tile_pixels], &second[..tile_pixels]);
        assert!(q.hits.iter().any(|h| h.action == QuickAction::More(TileId::Cast)));
        assert!(!q.hits.iter().any(|h| h.action == QuickAction::More(TileId::Wifi)));
        assert_eq!(q.click(&QuickAction::Page(99)), (false, None));
        assert_eq!(q.tile_page, 1);
        click_dot(&mut q, 0);
        assert_eq!(render(&mut q), first);
        assert_eq!(q.tile_page, 0);
    }

    #[test]
    fn scrolling_quick_tiles_matches_complete_click_frames_in_both_directions() {
        use crate::ui::painter::shot;
        use windows::Win32::Foundation::HWND;
        let (tx, _) = EventSender::new(HWND::default());
        let mut q = QuickState::open(tx, QuickSeed { wifi: Some(true), ..QuickSeed::default() });
        let dev = shot::device();
        let render = |q: &mut QuickState| {
            let (w, h) = q.size_dip();
            shot::drawn(&dev, (w as u32, h as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| q.draw(p))
        };
        let first = render(&mut q);
        assert!(q.click(&QuickAction::Page(1)).0);
        let second = render(&mut q);
        assert_ne!(first, second);
        assert!(q.click(&QuickAction::Page(0)).0);
        assert_eq!(render(&mut q), first);

        let more = q.hits.iter().find(|h| h.action == QuickAction::More(TileId::Wifi)).unwrap().rect;
        let (x, y) = (more.x + more.w / 2.0, more.y + more.h / 2.0);
        assert_eq!(q.on_wheel_at(x, y, 0), (false, None));
        assert_eq!(q.on_wheel_at(-1.0, y, -120), (false, None));
        assert_eq!(q.on_wheel_at(x, HEIGHT, -120), (false, None));
        assert_eq!(q.tile_page, 0);
        assert_eq!(q.on_wheel_at(x, y, -40), (false, None));
        assert_eq!(q.on_wheel_at(x, y, -40), (false, None));
        assert_eq!(q.tile_page, 0);
        assert_eq!(q.on_wheel_at(x, y, -40), (true, None));
        assert_eq!(render(&mut q), second);
        assert!(!q.hits.iter().any(|h| h.action == QuickAction::More(TileId::Wifi)));
        assert!(q.hits.iter().any(|h| h.action == QuickAction::More(TileId::Cast)));
        assert_eq!(q.on_wheel_at(x, y, -240), (false, None));
        assert_eq!(q.on_wheel_at(x, y, 120), (true, None));
        assert_eq!(render(&mut q), first);
        assert_eq!(q.hit_at(x, y).unwrap().action, QuickAction::More(TileId::Wifi));

        for _ in 0..3 {
            assert_eq!(q.on_wheel_at(x, y, -120), (true, None));
            assert_eq!(render(&mut q), second);
            assert_eq!(q.on_wheel_at(x, y, 120), (true, None));
            assert_eq!(render(&mut q), first);
        }
    }

    #[test]
    fn old_hover_and_press_are_discarded_when_wheel_changes_page() {
        use crate::ui::painter::shot;
        use windows::Win32::Foundation::HWND;
        let (tx, _) = EventSender::new(HWND::default());
        let mut q = QuickState::open(tx, QuickSeed { wifi: Some(true), ..QuickSeed::default() });
        let dev = shot::device();
        let render = |q: &mut QuickState| {
            let (w, h) = q.size_dip();
            let scale = 1.25;
            shot::drawn(&dev, ((w * scale).round() as u32, (h * scale).round() as u32), scale, (8, 5), Rgba(0, 0, 0, 0), |p| q.draw(p))
        };
        let first = render(&mut q);
        assert!(q.click(&QuickAction::Page(1)).0);
        let second = render(&mut q);
        assert!(q.click(&QuickAction::Page(0)).0);
        assert_eq!(render(&mut q), first);
        let hit = q.hits.iter().find(|h| h.action == QuickAction::More(TileId::Wifi)).unwrap().rect;
        let (x, y) = (hit.x + hit.w / 2.0, hit.y + hit.h / 2.0);
        assert!(q.move_pointer(Some((x, y))));
        assert_ne!(render(&mut q), first);
        assert_eq!(q.press_at(x, y), Some(QuickAction::More(TileId::Wifi)));

        assert_eq!(q.on_wheel_at(x, y, -120), (true, None));
        assert_eq!(render(&mut q), second);
        assert_eq!(q.release_at(x, y), None);
        assert_eq!(q.on_wheel_at(x, y, 120), (true, None));
        assert_eq!(render(&mut q), first);
    }

    fn mock_audio() -> (QuickState, std::sync::mpsc::Receiver<ControlAction>) {
        use crate::controls::audio::Output;
        use windows::Win32::Foundation::HWND;
        let (tx, _) = EventSender::new(HWND::default());
        let mut q = QuickState::open(tx, QuickSeed::default());
        let (service, rx) = Service::mock();
        q.service = service;
        q.start = None;
        q.state = ControlsState {
            volume: Some((0.42, false)),
            brightness: Some(0.78),
            wifi: Some(true),
            wifi_name: Some("Demo Wi-Fi".into()),
            bluetooth: Some(false),
            airplane: Some(false),
            energy_saver: Some(false),
            live_captions: Some(false),
            night_light: Some(false),
            hotspot: Some(false),
            nearby: Some(false),
            battery: Some((84, false)),
            outputs: vec![Output { id: "speakers".into(), name: "Speakers".into(), default: true }, Output { id: "headphones".into(), name: "Headphones".into(), default: false }],
            ..ControlsState::default()
        };
        (q, rx)
    }

    fn sample_rows() -> Vec<crate::controls::mixer::MixerRow> {
        use crate::controls::mixer::MixerRow;
        ["Demo Browser", "Demo Music", "Demo Call", "Demo Game", "Demo Notes", "Demo Audio", "Demo Video", "Demo Editor", "Demo Player"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| MixerRow {
                id: MixerId::synthetic(i as u64 + 1),
                name: name.into(),
                level: 0.35 + 0.06 * i as f32,
                muted: i == 2,
                mixed_mute: i == 1,
                mixed_level: i == 1,
            })
            .collect()
    }

    #[test]
    fn dock_quick_press_pixels_are_local_and_radio_is_only_changed_by_ack() {
        use crate::ui::painter::shot;
        let (mut q,rx) = mock_audio();
        let dev = shot::device();
        let draw = |q: &mut QuickState| {
            let (w,h) = q.size_dip();
            shot::drawn(&dev,(w as u32,h as u32),1.0,(0,0),Rgba(0,0,0,0),|p| q.draw(p))
        };
        let idle = draw(&mut q);
        let action = QuickAction::Toggle(TileId::Wifi);
        let face = q.hits.iter().find(|h| h.action == action).unwrap().rect;
        let pt = (face.x+face.w*0.5,face.y+face.h*0.5);
        q.move_pointer(Some(pt)); let hover = draw(&mut q);
        q.press_at(pt.0,pt.1); let down = draw(&mut q);
        let width = WIDTH as usize;
        let diffs: Vec<_> = down.chunks_exact(4).zip(hover.chunks_exact(4)).enumerate()
            .filter_map(|(i,(a,b))| (a!=b).then_some((i%width,i/width))).collect();
        assert!(!diffs.is_empty() && diffs.iter().all(|(x,y)| face.contains(*x as f32+0.5,*y as f32+0.5)));
        assert!(q.move_pointer(None)); assert_eq!(draw(&mut q),idle);
        assert!(q.release_at(pt.0,pt.1).is_none());
        q.press_at(pt.0,pt.1); assert_eq!(q.release_at(pt.0,pt.1),Some(action.clone()));
        assert_eq!(q.click(&action),(true,None)); assert_eq!(q.state.wifi,Some(true));
        assert_eq!(rx.try_recv().unwrap(),ControlAction::Wifi(false));
        assert_eq!(q.click(&action),(false,None)); assert!(rx.try_recv().is_err());
        let pending = draw(&mut q); assert_ne!(pending,hover);
        let stale = q.service.stamp(q.state.clone()); assert!(!q.on_controls(stale));
        assert_eq!(q.waiting.len(),1);
        let mut confirmed = q.state.clone(); confirmed.answered=1; confirmed.wifi=Some(false);
        assert!(q.on_controls(q.service.stamp(confirmed))); assert_eq!(q.state.wifi,Some(false)); assert!(q.waiting.is_empty());
        assert_ne!(draw(&mut q),pending);
        assert_eq!(q.click(&action),(true,None)); assert!(q.pending_delay(u64::MAX).is_none());
        assert_eq!(q.state.wifi,Some(false)); // timeout is not an invented success
    }

    #[test]
    fn reordered_dock_outputs_do_not_redirect_an_in_progress_click() {
        use crate::ui::painter::shot;
        let (mut q, rx) = mock_audio();
        let device = shot::device();
        let paint = |q: &mut QuickState| {
            let (w, h) = q.size_dip();
            shot::drawn(&device, (w as u32, h as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| q.draw(p));
        };
        assert_eq!(q.click(&QuickAction::ShowOutputs), (true, None));
        paint(&mut q);
        let desired = QuickAction::PickOutput("headphones".into());
        let r = q.hits.iter().find(|h| h.action == desired).unwrap().rect;
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        assert_eq!(q.press_at(x, y), Some(desired.clone()));
        q.state.outputs.swap(0, 1);
        paint(&mut q);
        assert_eq!(q.release_at(x, y), None);
        assert!(rx.try_recv().is_err());
        q.state.outputs.retain(|o| o.id != "headphones");
        assert_eq!(q.click(&desired), (false, None));
        assert_eq!(q.page, QuickPage::Outputs);
        assert!(rx.try_recv().is_err());
        assert_eq!(q.click(&QuickAction::PickOutput("speakers".into())), (true, None));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::OutputDevice("speakers".into()));
    }

    #[test]
    fn dock_mixer_app_replies_and_endpoint_changes_do_not_change_master_or_target_the_next_app() {
        use crate::controls::mixer::MixerState;
        let (mut q, rx) = mock_audio();
        assert_eq!(q.click(&QuickAction::OpenMixer), (true, None));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::Detail(Some(DetailKind::Mixer)));
        assert!(q.state.mixer.is_none());

        let mut reply = q.state.clone();
        reply.mixer = Some(MixerState { rows: sample_rows(), unavailable: false });
        reply.answered = 1;
        assert!(q.on_controls(q.service.stamp(reply.clone())));
        let id = MixerId::synthetic(1);
        let track = RectF { x: 40.0, y: 62.0, w: 100.0, h: 16.0 };
        assert!(q.begin_mixer_drag(id, track));
        assert!(q.has_drag());
        assert_eq!(q.drag_to(103.0, false), None);
        assert_eq!(rx.try_recv().unwrap(), ControlAction::MixerLevel(id, 0.63));
        reply.mixer.as_mut().unwrap().rows.swap(0, 1);
        reply.answered = 2;
        assert!(q.on_controls(q.service.stamp(reply.clone())));
        assert_eq!(q.state.mixer.as_ref().unwrap().rows[1].level, 0.63);
        assert_eq!(q.state.volume, Some((0.42, false)));
        assert_eq!(q.drag_to(120.0, true), None);
        assert_eq!(rx.try_recv().unwrap(), ControlAction::MixerLevel(id, 0.8));
        assert!(!q.has_drag());

        let other = MixerId::synthetic(2);
        assert_eq!(q.click(&QuickAction::MixerMute(other)), (true, None));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::MixerMute(other, true));
        assert!(q.begin_mixer_drag(id, track));
        assert!(q.on_output_changed(Some((0.2, false))));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::RefreshAudio);
        assert!(!q.has_drag());
        assert!(q.state.mixer.is_none());
        assert!(!q.begin_mixer_drag(id, track));
        assert_eq!(q.click(&QuickAction::MixerMute(id)), (false, None));
        assert_eq!(q.state.volume, Some((0.2, false)));
        assert_eq!(q.click(&QuickAction::Back), (true, None));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::Detail(None));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn keyboard_enters_and_leaves_the_dock_mixer_and_adjusts_only_the_focused_range() {
        use crate::controls::mixer::MixerState;
        use crate::ui::painter::shot;
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_HOME, VK_RETURN, VK_TAB};
        let (mut q, rx) = mock_audio();
        let device = shot::device();
        let repaint = |q: &mut QuickState| {
            let (w, h) = q.size_dip();
            shot::drawn(&device, (w as u32, h as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| q.draw(p));
        };
        let tab_to = |q: &mut QuickState, want: fn(&QuickAction) -> bool| {
            for _ in 0..=q.hits.len() {
                if q.keyboard_hit().is_some_and(|h| want(&h.action)) {
                    return;
                }
                assert_eq!(q.on_key(VK_TAB.0, false), Some((true, None)));
            }
            panic!("keyboard could not reach the control");
        };
        repaint(&mut q);
        assert_eq!(q.on_key(VK_TAB.0, true), Some((true, None)));
        assert!(matches!(q.keyboard_hit().unwrap().action, QuickAction::Settings));
        tab_to(&mut q, |a| matches!(a, QuickAction::OpenMixer));
        assert_eq!(q.on_key(VK_RETURN.0, false), Some((true, None)));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::Detail(Some(DetailKind::Mixer)));
        q.state.mixer = Some(MixerState { rows: sample_rows(), unavailable: false });
        repaint(&mut q);
        assert!(matches!(q.keyboard_hit().unwrap().action, QuickAction::Back));
        tab_to(&mut q, |a| matches!(a, QuickAction::Slider(Slider::Volume, _)));
        assert_eq!(q.on_key(VK_HOME.0, false), Some((true, Some((0.0, false)))));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::Volume(0.0));

        tab_to(&mut q, |a| matches!(a, QuickAction::MixerSlider(id, _) if *id == MixerId::synthetic(1)));
        assert_eq!(q.on_key(VK_END.0, false), Some((true, None)));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::MixerLevel(MixerId::synthetic(1), 1.0));
        assert_eq!(q.state.volume, Some((0.0, false)));
        tab_to(&mut q, |a| matches!(a, QuickAction::Back));
        assert_eq!(q.on_key(VK_RETURN.0, false), Some((true, None)));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::Detail(None));
        repaint(&mut q);
        assert!(matches!(q.keyboard_hit().unwrap().action, QuickAction::OpenMixer));
    }

    #[test]
    #[ignore = "WARP Dock proof uses synthetic session snapshots and DPI; never opens the live flyout"]
    fn picture_dock_quick_mixer_parity() {
        use crate::{config::Config, controls::mixer::MixerState, ui::painter::shot};
        let cfg = Config::default();
        let inside = |a: RectF, b: RectF| a.x >= b.x && a.y >= b.y && a.x + a.w <= b.x + b.w + 0.01 && a.y + a.h <= b.y + b.h + 0.01;
        let midpoint = |r: RectF| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let click_at_hit = |q: &mut QuickState, action: QuickAction| {
            let rect = q.hits.iter().find(|hit| hit.action == action).unwrap().rect;
            let (x, y) = midpoint(rect);
            assert_eq!(q.press_at(x, y), Some(action.clone()));
            assert_eq!(q.release_at(x, y), Some(action.clone()));
            assert_eq!(q.click(&action), (true, None));
        };
        for theme_name in ["glass", "light"] {
            for (dpi, scale) in [(100, 1.0), (125, 1.25)] {
                let (mut q, rx) = mock_audio();
                let fixed = q.size_dip();
                let bounds = RectF { x: 0.0, y: 0.0, w: fixed.0, h: fixed.1 };
                let draw = |q: &mut QuickState, slug: &str| {
                    assert_eq!(q.size_dip(), fixed, "no flyout reposition while switching or hovering");
                    shot::themed_at(&format!("dock-quick-parity-{theme_name}-{dpi}-{slug}"), fixed.0 as u32, fixed.1 as u32, scale, &cfg.themes[theme_name], |p| q.draw(p))
                };
                let home = draw(&mut q, "home");
                let (wifi_hit, mark) = q.hits.iter().find(|p| p.action == QuickAction::More(TileId::Wifi)).map(|h| (h.rect, h.hover.unwrap())).unwrap();
                assert!(wifi_hit.h >= 44.0 && wifi_hit.w >= 36.0 && mark.h <= 2.0 && inside(mark, wifi_hit));
                assert!(q.move_pointer(Some(midpoint(wifi_hit))));
                assert_ne!(draw(&mut q, "wifi-details-hover"), home);
                assert!(q.move_pointer(None));
                assert_eq!(draw(&mut q, "leave"), home);

                let mixer = q.hits.iter().find(|h| h.action == QuickAction::OpenMixer).unwrap().rect;
                let outputs = q.hits.iter().find(|h| h.action == QuickAction::ShowOutputs).unwrap().rect;
                assert!(outputs.x + outputs.w < mixer.x && mixer.h >= 24.0 && outputs.h >= 24.0);
                click_at_hit(&mut q, QuickAction::ShowOutputs);
                draw(&mut q, "outputs");
                assert!(q.hits.iter().any(|h| matches!(&h.action, QuickAction::PickOutput(id) if id == "headphones")));
                assert!(!q.hits.iter().any(|h| h.action == QuickAction::OpenMixer));
                click_at_hit(&mut q, QuickAction::Back);
                draw(&mut q, "home-return");

                click_at_hit(&mut q, QuickAction::OpenMixer);
                assert_eq!(rx.try_recv().unwrap(), ControlAction::Detail(Some(DetailKind::Mixer)));
                draw(&mut q, "mixer-loading");
                q.state.mixer = Some(MixerState { rows: Vec::new(), unavailable: false });
                draw(&mut q, "mixer-empty");
                q.state.mixer = Some(MixerState { rows: Vec::new(), unavailable: true });
                draw(&mut q, "mixer-unavailable");
                q.state.mixer = Some(MixerState { rows: sample_rows(), unavailable: false });
                draw(&mut q, "mixer-apps");

                let app = MixerId::synthetic(1);
                for _ in 0..q.hits.len() {
                    if q.keyboard_hit().is_some_and(|hit| matches!(hit.action, QuickAction::MixerSlider(id, _) if id == app)) {
                        break;
                    }
                    assert_eq!(q.on_key(windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB.0, false), Some((true, None)));
                }
                assert!(q.keyboard_hit().is_some_and(|hit| matches!(hit.action, QuickAction::MixerSlider(id, _) if id == app)));
                draw(&mut q, "mixer-keyboard");
                let first = q.hits.iter().find(|h| matches!(h.action, QuickAction::MixerSlider(id, _) if id == app)).unwrap();
                let r = first.rect;
                let (x, y) = midpoint(r);
                let Some(QuickAction::MixerSlider(id, track)) = q.press_at(x, y) else { panic!("wrong per-app drag target") };
                assert_eq!(id, app);
                assert!(q.begin_mixer_drag(id, track));
                assert_eq!(q.drag_to(track.x + track.w * 0.75, true), None);
                let ControlAction::MixerLevel(changed, level) = rx.try_recv().unwrap() else { panic!("wrong audio write") };
                assert_eq!(changed, app);
                assert!((level - 0.75).abs() < 0.0001);
                assert_eq!(q.state.volume, Some((0.42, false)));
                click_at_hit(&mut q, QuickAction::MixerMute(app));
                assert_eq!(rx.try_recv().unwrap(), ControlAction::MixerMute(app, true));
                draw(&mut q, "mixer-apps-muted");

                let next = q.hits.iter().find(|hit| hit.action == QuickAction::ScrollMixer(1)).unwrap().rect;
                assert!(inside(next, bounds) && next.w >= 24.0);
                click_at_hit(&mut q, QuickAction::ScrollMixer(1));
                draw(&mut q, "mixer-last");
                assert!(q.hits.iter().any(|h| matches!(h.action, QuickAction::MixerSlider(id, _) if id == MixerId::synthetic(9))));
                for h in q.hits.iter().filter(|h| matches!(h.action, QuickAction::MixerSlider(..) | QuickAction::MixerMute(_))) {
                    assert!(inside(h.rect, bounds) && h.rect.h >= 28.0);
                }
                click_at_hit(&mut q, QuickAction::Back);
                assert_eq!(rx.try_recv().unwrap(), ControlAction::Detail(None));
                draw(&mut q, "back");
                assert!(q.hits.iter().any(|h| h.action == QuickAction::OpenMixer));
            }
        }
    }

    #[test]
    fn quick_settings_draws_hits_for_tiles_sliders_and_settings() {
        let (service, rx) = Service::mock();
        let seed =
            QuickSeed { volume: Some((0.5, false)), mic_muted: Some(false), wifi: Some(true), wifi_name: Some("Home".into()), battery: Some((80, false)), brightness: Some(0.6) };
        let mut q = QuickState {
            service,
            start: None,
            state: ControlsState {
                volume: seed.volume,
                mic_muted: seed.mic_muted,
                wifi: seed.wifi,
                wifi_name: seed.wifi_name,
                battery: seed.battery,
                brightness: seed.brightness,
                ..ControlsState::default()
            },
            page: QuickPage::Main,
            tile_page: 0,
            dragging: None,
            last_send: None,
            wheel_slider: None,
            wheel_tiles: 0,
            scroll: 0.0,
            pending: None,
            waiting: Vec::new(),
            hits: Vec::new(),
            pointer: None,
            pressed: None,
            mixer_drag: None,
            mixer_scroll: 0.0,
            mixer_page_rows: 1,
            keyboard: None,
        };
        q.state.outputs = vec![crate::controls::audio::Output { id: "1".into(), name: "Speakers".into(), default: true }];
        let (w, h) = q.size_dip();
        crate::ui::painter::shot::drawn(&crate::ui::painter::shot::device(), (w as u32, h as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            q.draw(p);
        });
        assert!(q.hits.iter().any(|h| matches!(h.action, QuickAction::Toggle(TileId::Wifi))));
        assert!(q.hits.iter().any(|h| matches!(h.action, QuickAction::More(TileId::Wifi))));
        assert!(q.hits.iter().any(|h| matches!(h.action, QuickAction::Slider(Slider::Volume, _))));
        assert!(q.hits.iter().any(|h| matches!(h.action, QuickAction::Slider(Slider::Brightness, _))));
        assert!(q.hits.iter().any(|h| matches!(h.action, QuickAction::ShowOutputs)));
        assert!(q.hits.iter().any(|h| matches!(h.action, QuickAction::Settings)));

        let (redraw, _) = q.click(&QuickAction::Toggle(TileId::Wifi));
        assert!(redraw && q.state.wifi == Some(true)); // keep confirmed state until reply
        q.state.list_ready = true;
        q.state.list_slow = true;
        q.state.error = Some("Previous page error".into());
        let (redraw, _) = q.click(&QuickAction::More(TileId::Wifi));
        assert!(redraw && q.page == QuickPage::Detail(DetailKind::Wifi));
        assert!(!q.state.list_ready && !q.state.list_slow && q.state.error.is_none());
        assert_eq!(q.size_dip(), (w, h));
        let (redraw, _) = q.click(&QuickAction::Back);
        assert!(redraw && q.page == QuickPage::Main);
        assert!(q.click(&QuickAction::ShowOutputs).0);
        assert_eq!(q.size_dip(), (w, h));
        assert!(q.click(&QuickAction::Back).0);
        // Speaker mute updates dock volume immediately.
        let (redraw, dock_vol) = q.click(&QuickAction::SpeakerMute);
        assert!(redraw && dock_vol.is_none() && q.state.volume == Some((0.5,false)));
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            vec![ControlAction::Wifi(false), ControlAction::Detail(Some(DetailKind::Wifi)), ControlAction::Detail(None), ControlAction::SpeakerMute(true)]
        );

        // Scrolling over the volume slider steps volume without hitting live OS devices.
        let vol_rect = q.hits.iter().find(|h| matches!(h.action, QuickAction::Slider(Slider::Volume, _))).unwrap().rect;
        let bright = q.hits.iter().find(|h| matches!(h.action, QuickAction::Slider(Slider::Brightness, _))).unwrap().rect;
        let (bx, by) = (bright.x + 10.0, bright.y + 4.0);
        let (vx, vy) = (vol_rect.x + 10.0, vol_rect.y + 4.0);
        assert_eq!(q.on_wheel_at(bx, by, 60), (false, None));
        assert_eq!(q.on_wheel_at(vx, vy, 60), (false, None));
        assert_eq!(q.on_wheel_at(vx, vy, 60), (true, Some((0.52, false))));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![ControlAction::Volume(0.52)]);
    }
}
