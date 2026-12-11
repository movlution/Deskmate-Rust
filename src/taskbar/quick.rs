//! The dock's Windows 11-style Quick Settings flyout: quick tiles (Wi-Fi,
//! Bluetooth, Airplane, Energy saver, Night light, …), brightness & volume
//! sliders, and sub-pages for Wi-Fi networks, Bluetooth devices and sound outputs.

use windows::Win32::System::SystemInformation::GetTickCount64;

use crate::config::Rgba;
use crate::controls::panel::draw_switch;
use crate::controls::tiles::{
    CtlAction, DetailRow, RowControl, Slider, TILES_PER_PAGE, TileId, TileKind, TileSpec, TileState, battery_color, battery_glyph, detail_empty, detail_help, detail_kind_of,
    detail_link, detail_rows, detail_title, flip, merged, pages, percent, should_send, tiles, volume_glyph,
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
const TILE_LABEL_H: f32 = 18.0;
const TILE_CELL_H: f32 = TILE_BTN_H + TILE_LABEL_H;
const TILE_RADIUS: f32 = 10.0;
const DOTS_H: f32 = 28.0;
const PAGE_TARGET_W: f32 = 36.0;
const SLIDER_ROW_H: f32 = 34.0;
const SLIDER_BTN: f32 = 28.0;
const FOOTER_H: f32 = 32.0;
const HEAD_H: f32 = 32.0;
const DETAIL_FOOT_H: f32 = 26.0;
const DETAIL_ROW_H: f32 = 42.0;
const OUTPUT_ROW_H: f32 = 36.0;
const WHEEL_STEP: f32 = 42.0;
const WHEEL_DELTA: i32 = 120;

const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const ON_ICON: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);
const GLYPH_SUN: char = '\u{E706}';
const GLYPH_CHEVRON: char = '\u{E76C}';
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
    ShowOutputs,
    PickOutput(usize),
    Slider(Slider, RectF),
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

pub struct QuickState {
    service: Service,
    start: Option<PendingService>,
    pub state: ControlsState,
    pub page: QuickPage,
    pub tile_page: usize,
    pub dragging: Option<(Slider, RectF)>,
    last_send: Option<u64>,
    wheel_slider: Option<(Slider, i32)>,
    wheel_tiles: i32,
    pub scroll: f32,
    pending: Option<String>,
    pub hits: Vec<QuickHit>,
    pointer: Option<(f32, f32)>,
    pressed: Option<QuickAction>,
}

fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

const TILES_H: f32 = 2.0 * TILE_CELL_H + GAP + DOTS_H + 4.0;
const SLIDERS_H: f32 = 2.0 * SLIDER_ROW_H + 6.0;
// Resizing a visible HWND can move it before the compositor shows its new content.
const HEIGHT: f32 = PAD + TILES_H + 10.0 + SLIDERS_H + 12.0 + 1.0 + 6.0 + FOOTER_H + 10.0;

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
            last_send: None,
            wheel_slider: None,
            wheel_tiles: 0,
            scroll: 0.0,
            pending: None,
            hits: Vec::new(),
            pointer: None,
            pressed: None,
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

    pub fn on_controls(&mut self, incoming: ControlsState) -> bool {
        if !self.service.accepts(&incoming) {
            return false;
        }
        self.pending = None;
        let drag = self.dragging.map(|(s, _)| {
            let v = match s {
                Slider::Volume => self.state.volume.map_or(0.0, |(v, _)| v),
                Slider::Brightness => self.state.brightness.unwrap_or(0.0),
            };
            (s, v)
        });
        self.state = merged(incoming, drag);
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

    pub fn on_mic_event(&mut self, muted: bool) -> bool {
        self.state.mic_muted = Some(muted);
        true
    }

    pub fn on_brightness_event(&mut self, pct: u8) -> bool {
        if matches!(self.dragging, Some((Slider::Brightness, _))) {
            return false;
        }
        self.state.brightness = Some(f32::from(pct) / 100.0);
        true
    }

    pub fn hit_at(&self, x: f32, y: f32) -> Option<&QuickHit> {
        self.hits.iter().rev().find(|h| h.rect.contains(x, y))
    }

    fn hovered_rect(&self) -> Option<RectF> {
        if self.dragging.is_some() {
            return None;
        }
        let (x, y) = self.pointer?;
        self.hit_at(x, y)?.hover
    }

    pub fn move_pointer(&mut self, point: Option<(f32, f32)>) -> bool {
        let before = self.hovered_rect();
        self.pointer = point;
        self.hovered_rect() != before
    }

    pub fn press_at(&mut self, x: f32, y: f32) -> Option<QuickAction> {
        let action = self.hit_at(x, y).map(|h| h.action.clone());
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

    /// Updates a dragged slider; returns `Some((level, muted))` when volume changed.
    pub fn drag_to(&mut self, x: f32, done: bool) -> Option<(f32, bool)> {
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
                Slider::Brightness => ControlAction::Brightness(f),
            });
            self.last_send = if done { None } else { Some(now) };
        }
        dock_vol
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        if delta == 0 || self.dragging.is_some() {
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
        if delta == 0 || self.dragging.is_some() {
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
                    self.service.act(ControlAction::Brightness(next));
                    (true, None)
                }
            };
        }
        self.wheel_slider = None;
        (self.on_wheel(delta), None)
    }

    fn show_page(&mut self, page: QuickPage) {
        self.reset_pointer();
        self.page = page;
        self.scroll = 0.0;
        self.pending = None;
        self.state.error = None;
        if matches!(page, QuickPage::Detail(_)) {
            self.state.list_ready = false;
            self.state.list_slow = false;
        }
    }

    pub fn click(&mut self, action: &QuickAction) -> (bool, Option<(f32, bool)>) {
        self.wheel_tiles = 0;
        self.wheel_slider = None;
        match action {
            QuickAction::Slider(_, _) => (false, None),
            QuickAction::Toggle(id) => {
                let Some(a) = flip(&mut self.state, *id) else { return (false, None) };
                self.service.act(a);
                (true, None)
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
                let Some(v) = self.state.volume.as_mut() else { return (false, None) };
                v.1 = !v.1;
                let res = *v;
                self.service.act(ControlAction::SpeakerMute(v.1));
                (true, Some(res))
            }
            QuickAction::ShowOutputs => {
                self.show_page(QuickPage::Outputs);
                (true, None)
            }
            QuickAction::PickOutput(i) => {
                if let Some(id) = self.state.outputs.get(*i).map(|o| o.id.clone()) {
                    for (n, o) in self.state.outputs.iter_mut().enumerate() {
                        o.default = n == *i;
                    }
                    self.service.act(ControlAction::OutputDevice(id));
                }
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
            hits: Vec::new(),
            pointer: None,
            pressed: None,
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
        assert!(redraw && q.state.wifi == Some(false));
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
        assert!(redraw && dock_vol == Some((0.5, true)));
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
