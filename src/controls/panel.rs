//! Quick Controls: audio and brightness cards beside two pages of action
//! buttons. The service thread runs only while the notch tab is open.

use windows::Win32::System::SystemInformation::GetTickCount64;

use super::access::AccessItem;
use super::service::{ControlAction, ControlsState, DetailKind, Service};
use super::system::KEYS_CAST;
use super::tiles::*;
use crate::i18n::tr;
use crate::config::Rgba;
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::ui::tabs::arcade_notch as ace;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

mod mixer_ui;
pub(crate) use mixer_ui::{paint_mixer, paint_sound_actions};

const GAP: f32 = 8.0;
const CONTROL_RADIUS: f32 = 8.0;
const CARD_RADIUS: f32 = 14.0;
const TILE_RADIUS: f32 = 10.0;
const LABEL_H: f32 = 20.0;
const FOOT_H: f32 = 24.0;
/// The button under an empty page's text.
const HELP_W: f32 = 120.0;
const HELP_H: f32 = 28.0;
const DOTS_W: f32 = 24.0;
const ROW_H: f32 = 28.0;
const DETAIL_ROW_H: f32 = 42.0;
const HEAD_H: f32 = 30.0;
const WHEEL_STEP: f32 = 42.0;
const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const ON_ICON: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);
const GLYPH_SUN: char = '\u{E706}';
const GLYPH_SPEAKERS: char = '\u{E7F5}';
const GLYPH_CHEVRON: char = '\u{E76C}';
const GLYPH_BACK: char = '\u{E72B}';
const GLYPH_CHECK: char = '\u{E73E}';
const GLYPH_GEAR: char = '\u{E713}';
const GLYPH_REFRESH: char = '\u{E72C}';

fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

pub struct ControlsPanel {
    service: Option<Service>,
    state: Option<ControlsState>,
    dragging: Option<(Slider, f32)>,
    last_send: Option<u64>,
    outputs_open: bool,
    outputs_scroll: f32,
    page: usize,
    detail: Option<DetailKind>,
    detail_scroll: f32,
    mixer_scroll: f32,
    mixer_page_rows: usize,
    mixer_drag: Option<mixer_ui::Drag>,
    /// A network or device being connected (cleared by the next state).
    pending: Option<String>,
    // Public tile ids only; stale service replies cannot resolve the pending request.
    pending_tiles: Vec<(TileId, u64)>,
}

impl ControlsPanel {
    pub fn new() -> Self {
        ControlsPanel {
            service: None,
            state: None,
            dragging: None,
            last_send: None,
            outputs_open: false,
            outputs_scroll: 0.0,
            page: 0,
            detail: None,
            detail_scroll: 0.0,
            mixer_scroll: 0.0,
            mixer_page_rows: 1,
            mixer_drag: None,
            pending: None,
            pending_tiles: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tile_feedback_picture() -> Self {
        let mut panel = Self::new();
        panel.state = Some(ControlsState {
            volume: Some((0.42, false)),
            brightness: Some(0.78),
            wifi: Some(true),
            wifi_name: Some("Studio Guest Wi-Fi".into()),
            bluetooth: Some(false),
            airplane: Some(false),
            energy_saver: Some(false),
            live_captions: Some(false),
            night_light: Some(false),
            hotspot: Some(false),
            nearby: Some(false),
            outputs: vec![crate::controls::audio::Output { id: "test-1".into(), name: "Speakers".into(), default: true }],
            ..ControlsState::default()
        });
        panel
    }

    #[cfg(test)]
    pub(crate) fn arcade_impact_fixture() -> Self {
        let mut panel = Self::for_tile_feedback_picture();
        // Bluetooth is still off. This marker is pending, not actuated.
        panel.pending_tiles.push((TileId::Bluetooth, tick_ms()));
        panel
    }

    fn act(&self, a: ControlAction) {
        if let Some(s) = &self.service {
            s.act(a);
        }
    }

    // Existing open-panel redraw timer only, scheduled at the next visible
    // expiry. A missing worker reply cannot leave a permanent pending mark.
    fn pending_redraw_in(&self,now:u64)->Option<u32> {
        self.pending_tiles.iter().filter_map(|(_,start)| {
            let left=5000_u64.saturating_sub(now.saturating_sub(*start));
            (left>0).then_some(left as u32)
        }).min()
    }
    fn tile_pending(&self,id:TileId,now:u64)->bool{
        self.pending_tiles.iter().any(|(tile,start)| *tile==id && now.saturating_sub(*start)<5000)
    }

    fn request_tile(&mut self,id:TileId,now:u64)->bool{
        if self.tile_pending(id,now) || self.service.is_none(){return false;}
        let Some(cmd)=self.state.as_ref().and_then(|st| requested_toggle(st,id)) else {return false};
        self.pending_tiles.retain(|(tile,start)| *tile!=id && now.saturating_sub(*start)<5000);
        self.pending_tiles.push((id,now));
        self.act(cmd);
        true
    }

    fn slide(&mut self, s: Slider, f: f32, done: bool) -> bool {
        let Some(st) = &mut self.state else { return false };
        match s {
            Slider::Volume => match st.volume {
                Some((_, muted)) => st.volume = Some((f, muted && f <= 0.0)),
                None => return false,
            },
            Slider::Brightness if st.brightness.is_none() => return false,
            Slider::Brightness => st.brightness = Some(f),
        }
        let epoch = st.monitor.epoch;
        self.dragging = (!done).then_some((s, f));
        let now = tick_ms();
        if should_send(self.last_send, now, done) {
            self.act(match s {
                Slider::Volume => ControlAction::Volume(f),
                Slider::Brightness => ControlAction::Brightness(epoch, f),
            });
            self.last_send = if done { None } else { Some(now) };
        }
        true
    }

    fn pick_output(&mut self, i: usize) -> bool {
        self.outputs_open = false;
        self.outputs_scroll = 0.0;
        let Some(st) = &mut self.state else { return true };
        let Some(id) = st.outputs.get(i).map(|o| o.id.clone()) else { return true };
        for (n, o) in st.outputs.iter_mut().enumerate() {
            o.default = n == i;
        }
        self.act(ControlAction::OutputDevice(id));
        true
    }

    fn draw_volume(&self, p: &mut Painter, r: RectF, compact: bool, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        level_card(p, r);
        let (level, muted) = st.volume.unwrap_or((0.0, false));
        let has = st.volume.is_some();
        let btn = RectF { x: r.x + 10.0, y: r.y + if compact { 5.0 } else { 10.0 }, w: 28.0, h: 28.0 };
        let danger = crate::config::readable_ink(DANGER, theme.ink_surface());
        let (bg, fg) = if muted { (fade(danger, 0x26), danger) } else { (fade(theme.text, 0x18), theme.text) };
        p.round_rect(btn, 14.0, bg);
        p.icon(volume_glyph(level, muted), btn, 13.0, fg);
        if has {
            hits.push(HitRegion { rect: btn, action: Action::Ctl(CtlAction::SpeakerMute), drag: false });
        }
        let value = has.then(|| percent(level));
        let bar = if compact {
            let row = RectF { x: r.x + 44.0, y: r.y + 3.0, w: r.w - 56.0, h: 18.0 };
            heading_row(p, row, tr("Volume"), value.as_deref());
            RectF { y: r.y + 24.0, h: 16.0, ..row }
        } else {
            heading(p, r, btn, tr("Volume"), value.as_deref());
            RectF { x: r.x + 14.0, y: btn.y + btn.h + 6.0, w: r.w - 28.0, h: 16.0 }
        };
        draw_slider(p, bar, level, has && !muted, Slider::Volume, has, hits);
        let chip = RectF { x: r.x + 10.0, y: bar.y + bar.h + 6.0, w: r.w - 20.0, h: 24.0 };
        if chip.y + chip.h > r.y + r.h {
            return;
        }
        self.draw_sound_actions(p, chip, st, hits);
    }

    fn draw_brightness(&self, p: &mut Painter, r: RectF, compact: bool, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        level_card(p, r);
        let has = st.brightness.is_some();
        let level = st.brightness.unwrap_or(0.0);
        let ico = RectF { x: r.x + 10.0, y: r.y + if compact { 6.0 } else { 10.0 }, w: 28.0, h: 28.0 };
        p.round_rect(ico, 14.0, fade(theme.text, 0x18));
        p.icon(GLYPH_SUN, ico, 13.0, if has { theme.text } else { theme.subtext });
        let screen = st.monitor.label();
        if screen.is_some() {
            hits.push(HitRegion { rect: ico, action: Action::Ctl(CtlAction::CycleScreen(st.monitor.epoch)), drag: false });
            p.icon('\u{E76C}', RectF { x:ico.x+18.0, y:ico.y+16.0, w:12.0, h:12.0 }, 8.0, theme.accent_ink());
        }
        let label = screen.as_deref().unwrap_or_else(|| tr("Brightness"));
        let value = has.then(|| percent(level));
        let bar = if compact {
            let row = RectF { x: r.x + 44.0, y: r.y + 1.0, w: r.w - 56.0, h: 18.0 };
            heading_row(p, row, label, value.as_deref());
            RectF { y: r.y + 18.0, h: 16.0, ..row }
        } else {
            heading(p, r, ico, label, value.as_deref());
            RectF { x: r.x + 14.0, y: ico.y + ico.h + 6.0, w: r.w - 28.0, h: 16.0 }
        };
        if has {
            draw_slider(p, bar, level, true, Slider::Brightness, true, hits);
        } else {
            let t = TextStyle { size: 11.5, color: theme.subtext, ..TextStyle::default() };
            p.text(tr("Not adjustable on this screen"), bar, &t);
        }
    }

    fn draw_outputs(&mut self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let stride = ROW_H + 2.0;
        let len = (st.outputs.len() as f32 * stride - 2.0).max(0.0);
        let room = (r.h - 40.0).max(0.0);
        let rows = ((room + 2.0) / stride).floor();
        let viewport_h = if rows > 0.0 { rows * stride - 2.0 } else { room };
        let overflow = len > viewport_h;
        let head = RectF { x: r.x, y: r.y, w: r.w - if overflow { 56.0 } else { 0.0 }, h: HEAD_H };
        p.icon(GLYPH_BACK, RectF { w: 24.0, ..head }, 11.0, theme.text);
        let t = TextStyle { size: 13.5, weight: 600, color: theme.text, ..TextStyle::default() };
        p.text(tr("Sound output"), RectF { x: head.x + 30.0, w: head.w - 30.0, ..head }, &t);
        hits.push(HitRegion { rect: head, action: Action::Ctl(CtlAction::ShowOutputs), drag: false });
        hairline(p, r.x, head.y + head.h + 1.0, r.w);
        let top = head.y + head.h + 6.0;
        let bottom = top + viewport_h;
        let list = RectF { x: r.x, y: top, w: r.w - 8.0, h: viewport_h };
        let max_scroll = (len - list.h).max(0.0);
        self.outputs_scroll = self.outputs_scroll.clamp(0.0, max_scroll);
        // Preserve fractional wheel steps but only present whole device rows.
        let shown = ((self.outputs_scroll / stride).round() * stride).min(max_scroll);
        if overflow {
            for (i, (direction, glyph, enabled)) in [(-1, '\u{E70E}', shown > 0.0), (1, '\u{E70D}', shown < max_scroll)].into_iter().enumerate() {
                let button = RectF { x: head.x + head.w + 2.0 + i as f32 * 28.0, y: head.y + 2.0, w: 24.0, h: 26.0 };
                if enabled {
                    p.round_rect(button, CONTROL_RADIUS, fade(theme.text, 0x12));
                }
                p.icon(glyph, button, 10.0, if enabled { theme.text } else { fade(theme.text, 0x55) });
                if enabled {
                    hits.push(HitRegion { rect: button, action: Action::Ctl(CtlAction::ScrollOutputs(direction)), drag: false });
                }
            }
        }
        p.push_clip(list);
        for (i, o) in st.outputs.iter().enumerate() {
            let y = top + i as f32 * stride - shown;
            if y + ROW_H <= top {
                continue;
            }
            if y >= bottom {
                break;
            }
            let row = RectF { y, h: ROW_H, ..list };
            if o.default {
                mark_selected(p, row.inset(1.0));
            }
            if i > 0 && y > top {
                hairline(p, list.x + 10.0, y - 1.0, list.w - 20.0);
            }
            let s = TextStyle { size: 12.0, weight: if o.default { 600 } else { 400 }, color: theme.text, ..TextStyle::default() };
            p.text(&o.name, RectF { x: row.x + 10.0, w: row.w - 40.0, ..row }, &s);
            if o.default {
                p.icon(GLYPH_CHECK, RectF { x: row.x + row.w - 28.0, w: 24.0, ..row }, 11.0, theme.accent_ink());
            }
            if let Some(rect) = visible_hit(row, list) {
                hits.push(HitRegion { rect, action: Action::Ctl(CtlAction::PickOutput(i)), drag: false });
            }
        }
        p.pop_clip();
        if len > list.h && list.h > 0.0 {
            let h = (list.h * list.h / len).max(8.0);
            let y = list.y + (list.h - h) * shown / (len - list.h);
            p.round_rect(RectF { x: r.x + r.w - 5.0, y, w: 2.0, h }, 1.0, p.theme.subtext);
        }
    }

    fn draw_footer(&self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        hairline(p, r.x, r.y - 1.0, r.w);
        let mut x = r.x;
        if let Some((pct, charging)) = st.battery {
            p.icon(battery_glyph(pct, charging), RectF { x, w: 22.0, ..r }, 13.0, battery_color(charging, &theme));
            let t = TextStyle { size: 12.0, weight: 600, color: theme.text, mono: true, ..TextStyle::default() };
            p.text(&format!("{pct}%"), RectF { x: x + 26.0, w: 44.0, ..r }, &t);
            x += 74.0;
        }
        if let Some(e) = &st.error {
            let t = TextStyle { size: 11.0, color: DANGER, ..TextStyle::default() };
            p.text(tr(e), RectF { x, w: r.x + r.w - x - 30.0, ..r }, &t);
        }
        let gear = RectF { x: r.x + r.w - 26.0, w: 26.0, ..r };
        p.icon(GLYPH_GEAR, gear, 13.0, theme.subtext);
        hits.push(HitRegion { rect: gear, action: Action::Ctl(CtlAction::Settings), drag: false });
    }

    fn open_detail(&mut self, kind: DetailKind) -> bool {
        if kind == DetailKind::Mixer {
            self.reset_mixer_view();
            self.outputs_open = false;
        }
        self.detail = Some(kind);
        self.detail_scroll = 0.0;
        self.pending = None;
        self.act(ControlAction::Detail(Some(kind)));
        true
    }

    fn close_detail(&mut self) -> bool {
        if self.detail == Some(DetailKind::Mixer) {
            self.reset_mixer_view();
        }
        self.detail = None;
        self.pending = None;
        self.act(ControlAction::Detail(None));
        true
    }

    /// A row click on an in-island page.
    fn row_action(&mut self, a: &CtlAction) -> bool {
        let Some(st) = &mut self.state else { return false };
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
                let a = &mut st.access;
                let slot = match item {
                    AccessItem::Magnifier => &mut a.magnifier,
                    AccessItem::ColorFilters => &mut a.color_filters,
                    AccessItem::Narrator => &mut a.narrator,
                    AccessItem::MonoAudio => &mut a.mono_audio,
                    AccessItem::LiveCaptions => &mut a.live_captions,
                    AccessItem::StickyKeys => &mut a.sticky_keys,
                    AccessItem::VoiceAccess => &mut a.voice_access,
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
        match out {
            Some(c) => {
                self.act(c);
                true
            }
            None => false,
        }
    }

    fn draw_detail(&mut self, p: &mut Painter, area: RectF, kind: DetailKind, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let head = RectF { h: HEAD_H, ..area };
        let back = RectF { w: 30.0, ..head };
        p.icon(GLYPH_BACK, back, 11.0, theme.text);
        hits.push(HitRegion { rect: back, action: Action::Ctl(CtlAction::Back), drag: false });
        let t = TextStyle { size: 13.5, weight: 600, color: theme.text, ..TextStyle::default() };
        p.text(detail_title(kind), RectF { x: head.x + 32.0, w: head.w - 94.0, ..head }, &t);
        hairline(p, head.x, head.y + head.h + 1.0, head.w);
        let radio = match kind {
            DetailKind::Wifi => Some((TileId::Wifi, st.wifi)),
            DetailKind::Bluetooth => Some((TileId::Bluetooth, st.bluetooth)),
            _ => None,
        };
        if let Some((id, Some(on))) = radio {
            let sw = RectF { x: head.x + head.w - 44.0, y: head.y + 5.0, w: 40.0, h: 20.0 };
            notch_switch(p, sw, on);
            if self.tile_pending(id,tick_ms()) {pending_tile_mark(p,sw.x-13.0,sw.y+sw.h*0.5);}
            let click = RectF { x: sw.x - 4.0, y: head.y, w: sw.w + 8.0, h: head.h };
            hits.push(HitRegion { rect: click, action: Action::Ctl(CtlAction::Toggle(id)), drag: false });
        }

        let foot = RectF { y: area.y + area.h - FOOT_H, h: FOOT_H, ..area };
        let (link, _) = detail_link(kind);
        let lt = TextStyle { size: 12.0, color: theme.text, ..TextStyle::default() };
        let lr = RectF { x: foot.x + 4.0, w: (p.text_width(link, &lt).ceil() + 4.0).min(foot.w * 0.6), ..foot };
        p.text(link, lr, &lt);
        hits.push(HitRegion { rect: lr, action: Action::Ctl(CtlAction::MoreSettings), drag: false });
        if let Some(e) = &st.error {
            let et = TextStyle { size: 11.0, color: DANGER, align: Align::Right, ..TextStyle::default() };
            let x = lr.x + lr.w + 12.0;
            p.text(tr(e), RectF { x, w: foot.x + foot.w - 36.0 - x, ..foot }, &et);
        }
        if matches!(kind, DetailKind::Wifi | DetailKind::Bluetooth | DetailKind::Cast) {
            let rr = RectF { x: foot.x + foot.w - 26.0, w: 26.0, ..foot };
            p.icon(GLYPH_REFRESH, rr, 12.0, theme.subtext);
            hits.push(HitRegion { rect: rr, action: Action::Ctl(CtlAction::Rescan), drag: false });
        }

        let list = RectF { y: head.y + head.h + 8.0, h: foot.y - head.y - head.h - 14.0, ..area };
        let rows = detail_rows(kind, st, self.pending.as_deref());
        if rows.is_empty() {
            let et = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ellipsis: false, ..TextStyle::default() };
            let Some((label, _)) = detail_help(kind, st) else { return p.text(detail_empty(kind, st), list, &et) };
            let words = RectF { x: list.x + 24.0, w: list.w - 48.0, h: list.h - HELP_H - 8.0, ..list };
            p.text(detail_empty(kind, st), words, &et);
            let help = TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
            let w = (p.text_width(label, &help).ceil() + 32.0).clamp(HELP_W, list.w);
            let b = RectF { x: list.x + (list.w - w) / 2.0, y: words.y + words.h, w, h: HELP_H };
            p.round_rect(b, HELP_H / 2.0, fade(theme.text, 0x18));
            p.text(label, b, &help);
            hits.push(HitRegion { rect: b, action: Action::Ctl(CtlAction::Help), drag: false });
            return;
        }
        let total = rows.len() as f32 * (DETAIL_ROW_H + 4.0);
        self.detail_scroll = self.detail_scroll.clamp(0.0, (total - list.h).max(0.0));
        let first_hit = hits.len();
        p.push_clip(list);
        let mut y = list.y - self.detail_scroll;
        for r in &rows {
            let rr = RectF { x: list.x, y, w: list.w, h: DETAIL_ROW_H };
            if rr.y + rr.h >= list.y && rr.y <= list.y + list.h {
                draw_row(p, rr, r, hits);
            }
            y += DETAIL_ROW_H + 4.0;
        }
        p.pop_clip();
        // Rows scrolled out of view must not take clicks.
        let tail: Vec<HitRegion> = hits.split_off(first_hit);
        hits.extend(tail.into_iter().filter_map(|mut hit| {
            hit.rect = visible_hit(hit.rect, list)?;
            Some(hit)
        }));
    }

    fn draw_tiles(&self, p: &mut Painter, r: RectF, gap: f32, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let all = present_first(tiles(st));
        let n_pages = pages(all.len());
        let page = self.page.min(n_pages - 1);
        let grid = RectF { w: r.w - DOTS_W, ..r };
        let w = (grid.w - 2.0 * gap) / 3.0;
        let h = (grid.h - gap) / 2.0;
        for (i, t) in all.iter().skip(page * TILES_PER_PAGE).take(TILES_PER_PAGE).enumerate() {
            let cell = RectF { x: grid.x + (i % 3) as f32 * (w + gap), y: grid.y + (i / 3) as f32 * (h + gap), w, h };
            draw_tile(p, cell, t, hits);
            if self.tile_pending(t.id,tick_ms()) {
                pending_tile_mark(p, cell.x+8.0, cell.y+6.0);
            }
        }
        if n_pages > 1 {
            let theme = p.theme.clone();
            let cx = r.x + r.w - DOTS_W / 2.0;
            let top = r.y + (r.h - n_pages as f32 * DOTS_W) / 2.0;
            for i in 0..n_pages {
                let cy = top + (i as f32 + 0.5) * DOTS_W;
                let c = if i == page { theme.text } else { fade(theme.subtext, 0x66) };
                p.circle(cx, cy, if i == page { 3.5 } else { 3.0 }, c);
                let hit = RectF { x: cx - DOTS_W / 2.0, y: cy - DOTS_W / 2.0, w: DOTS_W, h: DOTS_W };
                hits.push(HitRegion { rect: hit, action: Action::Ctl(CtlAction::Page(i)), drag: false });
            }
        }
    }
}

/// An on/off switch like Windows' (accent pill with a dark knob when on).
pub(crate) fn draw_switch(p: &mut Painter, r: RectF, on: bool) {
    let theme = p.theme.clone();
    let knob_r = r.h / 2.0 - 4.0;
    if on {
        p.round_rect(r, r.h / 2.0, theme.accent);
        p.circle(r.x + r.w - r.h / 2.0, r.y + r.h / 2.0, knob_r, ON_ICON);
    } else {
        p.round_rect(r, r.h / 2.0, fade(theme.text, 0x30));
        p.circle(r.x + r.h / 2.0, r.y + r.h / 2.0, knob_r, theme.text);
    }
}

fn draw_row(p: &mut Painter, r: RectF, row: &DetailRow, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    if row.selected {
        mark_selected(p, r.inset(1.0));
    } else {
        hairline(p, r.x + 10.0, r.y + r.h + 1.0, r.w - 20.0);
    }
    p.icon(row.glyph, RectF { x: r.x + 8.0, w: 30.0, ..r }, 14.0, theme.text);
    let right_w = match row.control {
        RowControl::None => 0.0,
        RowControl::Switch(_) => 52.0,
        RowControl::Button(label) => button_w(p, label, r) + 8.0,
    };
    let text_x = r.x + 44.0;
    let text_w = r.w - 44.0 - right_w - 8.0;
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
        p.icon(GLYPH_CHECK, RectF { x: r.x + r.w - 30.0, w: 24.0, ..r }, 11.0, theme.accent_ink());
    }
    let Some(action) = &row.action else { return };
    let hit = match row.control {
        RowControl::None => r,
        RowControl::Switch(on) => {
            let sw = RectF { x: r.x + r.w - 50.0, y: r.y + r.h / 2.0 - 10.0, w: 40.0, h: 20.0 };
            notch_switch(p, sw, on);
            r
        }
        RowControl::Button(label) => {
            let w = button_w(p, label, r);
            let b = RectF { x: r.x + r.w - w - 8.0, y: r.y + r.h / 2.0 - 13.0, w, h: 26.0 };
            p.round_rect(b, CONTROL_RADIUS, fade(theme.text, 0x16));
            let bt = button_style(theme.text);
            p.text(label, b, &bt);
            b
        }
    };
    hits.push(HitRegion { rect: hit, action: Action::Ctl(action.clone()), drag: false });
}

fn hairline(p: &mut Painter, x: f32, y: f32, w: f32) {
    p.round_rect(RectF { x, y, w, h: 1.0 }, 0.0, if p.notch_arcade() { ace::EDGE } else { fade(p.theme.text, 0x18) });
}

fn mark_selected(p: &mut Painter, r: RectF) {
    if p.notch_arcade() {
        let edge = fade(p.theme.accent_ink(), 0xA8);
        ace::stock(p, r, CONTROL_RADIUS, ace::SELECTED, edge);
        return;
    }
    p.round_rect(r, CONTROL_RADIUS, fade(p.theme.accent, 0x16));
    p.round_rect_stroke(r, CONTROL_RADIUS, 1.0, fade(p.theme.accent_ink(), 0x86));
}

fn notch_switch(p: &mut Painter, r: RectF, on: bool) {
    let (color, x) = if on { (p.theme.accent_ink(), r.x + r.w - r.h / 2.0) } else { (p.theme.subtext, r.x + r.h / 2.0) };
    let radius = r.h / 2.0;
    let fill = if on && p.notch_arcade() { ace::CHERRY } else { fade(if on { p.theme.accent } else { p.theme.text }, if on { 0x20 } else { 0x12 }) };
    p.round_rect(r, radius, fill);
    p.round_rect_stroke(r, radius, 1.0, fade(color, 0x88));
    p.circle(x, r.y + radius, radius - 4.0, color);
}

fn visible_hit(hit: RectF, viewport: RectF) -> Option<RectF> {
    let x = hit.x.max(viewport.x);
    let y = hit.y.max(viewport.y);
    let right = (hit.x + hit.w).min(viewport.x + viewport.w);
    let bottom = (hit.y + hit.h).min(viewport.y + viewport.h);
    (right > x && bottom > y).then_some(RectF { x, y, w: right - x, h: bottom - y })
}

/// "Volume ............ 40%" beside a card's round icon.
fn button_style(c: Rgba) -> TextStyle {
    TextStyle { size: 11.5, weight: 600, color: c, align: Align::Center, ..TextStyle::default() }
}

/// A row's button: wide enough for its word, at least 88.
fn button_w(p: &Painter, label: &str, r: RectF) -> f32 {
    (p.text_width(label, &button_style(p.theme.text)).ceil() + 24.0).clamp(88.0, (r.w * 0.4).max(88.0))
}

fn level_card(p: &mut Painter, r: RectF) {
    if p.notch_arcade() {
        ace::stock(p, r, CARD_RADIUS, ace::SURFACE, ace::EDGE);
    } else {
        p.round_rect(r, CARD_RADIUS, fade(p.theme.text, 0x12));
    }
}

fn heading(p: &mut Painter, card: RectF, icon: RectF, label: &str, value: Option<&str>) {
    let row = RectF { x: icon.x + icon.w + 8.0, w: card.x + card.w - icon.x - icon.w - 22.0, ..icon };
    heading_row(p, row, label, value);
}

fn heading_row(p: &mut Painter, row: RectF, label: &str, value: Option<&str>) {
    let t = TextStyle { size: 12.5, weight: 600, color: p.theme.text, ..TextStyle::default() };
    let reserve = if let Some(v) = value {
        let s = TextStyle { size: 12.0, color: if p.notch_arcade() { p.theme.accent_ink() } else { p.theme.subtext }, align: Align::Right, mono: true, ..TextStyle::default() };
        let w = p.text_width(v, &s).ceil();
        p.text(v, RectF { x: row.x + row.w - w, w, ..row }, &s);
        w + 6.0
    } else {
        0.0
    };
    p.text(label, RectF { w: (row.w - reserve).max(0.0), ..row }, &t);
}

pub(crate) fn draw_level_rail(p: &mut Painter, bar: RectF, value: f32, live: bool, enabled: bool) {
    // Same visual vocabulary as Music; a thin rail and vertical thumb, not a
    // Windows flyout slider. Keep the 28-DIP grab that maps onto the full rail.
    let (left, right) = (bar.x + 1.5, bar.x + bar.w - 1.5);
    let thumb = left + (right - left) * value.clamp(0.0, 1.0);
    let y = bar.y + bar.h / 2.0;
    p.round_rect(RectF { x: left, y: y - 1.5, w: right - left, h: 3.0 }, 1.5, fade(p.theme.text, 0x2E));
    if live && thumb > left {
        p.round_rect(RectF { x: left, y: y - 1.5, w: thumb - left, h: 3.0 }, 1.5, fade(p.theme.accent_ink(), 0xC8));
    }
    if enabled {
        let ink = if live { p.theme.text } else { p.theme.subtext };
        p.round_rect(RectF { x: thumb - 2.0, y: y - 7.0, w: 4.0, h: 14.0 }, 2.0, ink);
    }
}

fn slider_grab(bar: RectF) -> RectF {
    RectF { y: bar.y - 6.0, h: bar.h + 12.0, ..bar }
}

fn draw_slider(p: &mut Painter, bar: RectF, value: f32, live: bool, which: Slider, enabled: bool, hits: &mut Vec<HitRegion>) {
    draw_level_rail(p, bar, value, live, enabled);
    if enabled {
        hits.push(HitRegion { rect: slider_grab(bar), action: Action::Ctl(CtlAction::Slider(which)), drag: true });
    }
}

/// A compact action face with its label underneath, retaining separate
/// switch and detail targets for Wi-Fi and Bluetooth.
fn pending_tile_mark(p:&mut Painter,x:f32,y:f32) {
    let ink=if p.notch_arcade() {
        // Quiet, bounded and visibly distinct from the cherry "on" face.
        // The underlying tile still shows the last observed Windows state.
        let mark = RectF { x: x - 3.0, y: y - 2.0, w: 16.0, h: 6.0 };
        ace::stock(p, mark, 3.0, ace::INDIGO, ace::EDGE);
        p.theme.text
    } else { p.theme.subtext };
    for i in 0..3 {p.round_rect(RectF{x:x+i as f32*3.1,y,w:1.8,h:1.8},0.9,ink);}
}

pub(crate) fn draw_tile(p: &mut Painter, cell: RectF, t: &TileSpec, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let btn = RectF { h: cell.h - LABEL_H, ..cell };
    let arcade = p.notch_arcade();
    let (bg, fg) = match t.state {
        TileState::On if arcade => (ace::CHERRY, theme.text),
        TileState::Off if arcade => (ace::alpha(ace::INDIGO, 140), theme.text),
        TileState::Missing if arcade => (ace::alpha(ace::INDIGO, 58), theme.subtext),
        TileState::On => (fade(theme.accent, 0x2A), theme.accent_ink()),
        TileState::Off => (fade(theme.text, 0x16), theme.text),
        TileState::Missing => (fade(theme.text, 0x08), fade(theme.subtext, 0x70)),
    };
    if arcade {
        let on = t.state == TileState::On;
        let edge = if on { fade(ace::GOLD, 0xB0) } else { ace::EDGE };
        ace::stock(p, cell, TILE_RADIUS, if on { ace::SELECTED } else { ace::SURFACE }, edge);
        // The glyph's printed inset is decoration, not a second hit. Keep
        // the original split target and center, including the separate arrow.
        let glyph_w = match t.kind {
            TileKind::Split => (btn.w - (btn.w * 0.42).round().max(36.0)).max(0.0),
            TileKind::Open(true) => (btn.w - 18.0).max(0.0),
            _ => btn.w,
        };
        let side = (btn.h - 5.0).min(glyph_w - 3.0).clamp(0.0, 30.0);
        if side > 1.0 {
            p.round_rect(RectF { x: btn.x + (glyph_w - side) * 0.5, y: btn.y + (btn.h - side) * 0.5, w: side, h: side }, 7.0, bg);
        }
        if on && cell.w > 20.0 {
            p.round_rect(RectF { x: cell.x + 7.0, y: cell.y + cell.h - 2.5, w: cell.w - 14.0, h: 1.0 }, 0.0, fade(theme.accent_ink(), 0xBA));
        }
    } else {
        p.round_rect(btn, TILE_RADIUS, bg);
        if t.state == TileState::On {
            p.round_rect_stroke(btn.inset(0.5), TILE_RADIUS - 0.5, 1.0, fade(fg, 0x86));
        }
    }
    let live = t.state != TileState::Missing;
    match t.kind {
        TileKind::Split => {
            let route_w = (btn.w * 0.42).round().max(36.0);
            let split_x = btn.x + btn.w - route_w;
            let left = RectF { w: split_x - btn.x, ..btn };
            let right = RectF { x: split_x, w: btn.x + btn.w - split_x, ..btn };
            p.icon(t.glyph, left, 14.0, fg);
            p.round_rect(RectF { x: split_x, y: btn.y + 8.0, w: 1.0, h: btn.h - 16.0 }, 0.5, fade(fg, 0x40));
            p.icon(GLYPH_CHEVRON, right, 10.0, if live { theme.text } else { fg });
            if live {
                hits.push(HitRegion { rect: left, action: Action::Ctl(CtlAction::Toggle(t.id)), drag: false });
                hits.push(HitRegion { rect: right, action: Action::Ctl(CtlAction::More(t.id)), drag: false });
            }
        }
        TileKind::Open(chevron) => {
            if chevron {
                p.icon(t.glyph, RectF { x: btn.x - 9.0, ..btn }, 14.0, fg);
                p.icon(GLYPH_CHEVRON, RectF { x: btn.x + 13.0, ..btn }, 10.0, fg);
            } else {
                p.icon(t.glyph, btn, 14.0, fg);
            }
            hits.push(HitRegion { rect: btn, action: Action::Ctl(CtlAction::More(t.id)), drag: false });
        }
        TileKind::Switch => {
            p.icon(t.glyph, btn, 14.0, fg);
            if live {
                hits.push(HitRegion { rect: btn, action: Action::Ctl(CtlAction::Toggle(t.id)), drag: false });
            }
        }
    }
    let label = TextStyle { size: 11.5, color: if live { theme.text } else { fade(theme.subtext, 0x90) }, align: Align::Center, ..TextStyle::default() };
    let text = if t.id == TileId::Hotspot && p.text_width(&t.label, &label).ceil() > cell.w { tr("Hotspot") } else { &t.label };
    p.text(text, RectF { y: btn.y + btn.h + 2.0, h: LABEL_H - 2.0, ..cell }, &label);
}

impl Panel for ControlsPanel {
    fn working(&self) -> bool { self.state.is_none() || self.pending.is_some() || self.pending_redraw_in(tick_ms()).is_some() }

    fn id(&self) -> PanelId {
        PanelId::Controls
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        if self.service.is_none() {
            self.service = Some(Service::start(ctx.tx.clone()));
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        // Dropping the service ends its thread.
        self.service = None;
        self.pending_tiles.clear();
        self.dragging = None;
        self.last_send = None;
        self.outputs_open = false;
        self.outputs_scroll = 0.0;
        self.reset_mixer_view();
        self.detail = None;
        self.pending = None;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let Some(st) = self.state.clone() else {
            let t = TextStyle { size: 12.5, color: p.theme.subtext, align: Align::Center, ..TextStyle::default() };
            return p.text(tr("Loading controls…"), area, &t);
        };
        if self.detail == Some(DetailKind::Mixer) {
            return self.draw_mixer(p, area, &st, hits);
        }
        if let Some(kind) = self.detail {
            return self.draw_detail(p, area, kind, &st, hits);
        }
        if self.outputs_open {
            return self.draw_outputs(p, area, &st, hits);
        }
        let compact = area.h <= 202.0 || area.w < 480.0;
        let area = if compact {
            let h = area.h.min(156.0);
            RectF { y: area.y + (area.h - h) * 0.5, h, ..area }
        } else {
            area
        };
        let gap = if compact { 3.0 } else { GAP };
        let foot_h = if compact { 24.0 } else { FOOT_H };
        let left_w = (area.w * 0.42).floor();
        let left = RectF { w: left_w, h: area.h - foot_h - gap, ..area };
        let right = RectF { x: area.x + left_w + gap + 4.0, w: area.w - left_w - gap - 4.0, ..area };
        let vol_h = if compact { 72.0 } else { (left.h * 0.6).floor() };
        self.draw_volume(p, RectF { h: vol_h, ..left }, compact, &st, hits);
        self.draw_brightness(p, RectF { y: left.y + vol_h + gap, h: left.h - vol_h - gap, ..left }, compact, &st, hits);
        self.draw_footer(p, RectF { y: area.y + area.h - foot_h, h: foot_h, w: left_w, ..area }, &st, hits);
        self.draw_tiles(p, right, gap, &st, hits);
    }

    fn tick_ms(&self) -> Option<u32> { self.pending_redraw_in(tick_ms()) }

    fn slider_value(&self, action: &Action) -> Option<f32> {
        let state = self.state.as_ref()?;
        match action {
            Action::Ctl(CtlAction::Slider(Slider::Volume)) => state.volume.map(|(value, _)| value),
            Action::Ctl(CtlAction::Slider(Slider::Brightness)) => state.brightness,
            Action::Ctl(CtlAction::MixerSlider(id)) => self.mixer_row(id).map(|row| row.level),
            _ => None,
        }
    }

    fn accessibility_name(&self, action: &Action) -> Option<String> {
        self.mixer_accessibility_name(action)
    }

    fn on_action(&mut self, a: &Action, _ctx: &mut Ctx) -> bool {
        self.control_action(a)
    }

    fn on_key(&mut self, key: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY, _ctx: &mut Ctx) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_NEXT, VK_PRIOR};
        if self.detail != Some(DetailKind::Mixer) {
            return false;
        }
        match key {
            VK_PRIOR => self.page_mixer(-1),
            VK_NEXT => self.page_mixer(1),
            _ => false,
        }
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        if self.detail == Some(DetailKind::Mixer) {
            return self.scroll_mixer(-delta as f32 / 120.0);
        }
        if self.detail.is_some() {
            self.detail_scroll = (self.detail_scroll - delta as f32 / 120.0 * WHEEL_STEP).max(0.0);
            return true;
        }
        if self.outputs_open {
            self.outputs_scroll = (self.outputs_scroll - delta as f32 / 120.0 * WHEEL_STEP).max(0.0);
            return true;
        }
        let n = self.state.as_ref().map_or(1, |st| pages(tiles(st).len()));
        let page = if delta < 0 { (self.page + 1).min(n - 1) } else { self.page.saturating_sub(1) };
        let changed = page != self.page;
        self.page = page;
        changed
    }

    fn on_event(&mut self, e: &AppEvent, _ctx: &mut Ctx) -> bool {
        self.control_event(e)
    }
}

impl ControlsPanel {
    fn control_action(&mut self, a: &Action) -> bool {
        let Action::Ctl(a) = a else { return false };
        match a {
            CtlAction::Slider(_) | CtlAction::MixerSlider(_) => false,
            CtlAction::Slide(s, f, done) => self.slide(*s, *f, *done),
            CtlAction::OpenMixer => self.open_detail(DetailKind::Mixer),
            CtlAction::CloseMixer if self.detail == Some(DetailKind::Mixer) => self.close_detail(),
            CtlAction::CloseMixer => false,
            CtlAction::MixerSlide(id, level, done) => self.slide_mixer(id, *level, *done),
            CtlAction::MixerMute(id) => self.mute_mixer(id),
            CtlAction::ScrollMixer(by) => self.page_mixer(*by),
            CtlAction::CycleScreen(epoch) => {
                if self.state.as_ref().is_none_or(|s| s.monitor.epoch != *epoch || s.monitor.count < 2) { return false; }
                self.act(ControlAction::CycleScreen(*epoch));
                true
            }
            CtlAction::ShowOutputs => {
                self.outputs_open = !self.outputs_open;
                self.outputs_scroll = 0.0;
                true
            }
            CtlAction::PickOutput(i) => self.pick_output(*i),
            CtlAction::ScrollOutputs(step) => {
                self.outputs_scroll = (self.outputs_scroll + *step as f32 * (ROW_H + 2.0)).max(0.0);
                true
            }
            CtlAction::SpeakerMute => {
                let Some(st) = &mut self.state else { return false };
                let Some(v) = st.volume.as_mut() else { return false };
                v.1 = !v.1;
                let a = ControlAction::SpeakerMute(v.1);
                self.act(a);
                true
            }
            CtlAction::Toggle(id) => self.request_tile(*id,tick_ms()),
            CtlAction::More(id) => match detail_kind_of(*id) {
                Some(kind) => self.open_detail(kind),
                None => false,
            },
            CtlAction::Back => self.close_detail(),
            CtlAction::Rescan => {
                self.act(ControlAction::Rescan);
                false
            }
            CtlAction::MoreSettings => {
                if let Some(kind) = self.detail {
                    self.act(ControlAction::Open(detail_link(kind).1));
                }
                false
            }
            CtlAction::Help => {
                let help = self.detail.zip(self.state.as_ref()).and_then(|(kind, st)| detail_help(kind, st));
                if let Some((_, page)) = help {
                    self.act(ControlAction::Open(page));
                }
                false
            }
            CtlAction::WifiRow(_) | CtlAction::BtRow(_) | CtlAction::AccessRow(_) | CtlAction::ProjectRow(_) | CtlAction::CastRow => self.row_action(a),
            CtlAction::Page(i) => {
                self.page = *i;
                true
            }
            CtlAction::Settings => {
                self.act(ControlAction::Open("ms-settings:"));
                false
            }
        }
    }

    fn control_event(&mut self, e: &AppEvent) -> bool {
        match e {
            AppEvent::Controls(s) => {
                if !self.service.as_ref().is_some_and(|v| v.accepts(s)) {
                    return false;
                }
                self.pending = None;
                self.pending_tiles.clear();
                let mut next = merged(s.clone(), self.dragging);
                if matches!(self.dragging, Some((Slider::Brightness,_))) && let Some(old)=self.state.as_ref() {
                    next.monitor=old.monitor; // held gestures remain tied to their original target until up
                }
                self.merge_mixer_preview(&mut next);
                self.state = Some(next);
                true
            }
            AppEvent::Volume { level, muted } => {
                let Some(st) = &mut self.state else { return false };
                if !matches!(self.dragging, Some((Slider::Volume, _))) {
                    st.volume = Some((*level, *muted));
                }
                true
            }
            AppEvent::MicMuted(m) => {
                let Some(st) = &mut self.state else { return false };
                st.mic_muted = Some(*m);
                true
            }
            AppEvent::Brightness(b) => {
                let Some(st) = &mut self.state else { return false };
                if st.monitor.is_external() { return false; }
                if !matches!(self.dragging, Some((Slider::Brightness, _))) {
                    st.brightness = Some(f32::from(*b) / 100.0);
                }
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::project::ProjectMode;

    #[test]
    fn a_bluetooth_list_windows_never_gives_offers_its_troubleshooter() {
        let asked = ControlsState { list_ready: false, ..state() };
        assert_eq!(detail_empty(DetailKind::Bluetooth, &asked), "Looking…");
        assert_eq!(detail_help(DetailKind::Bluetooth, &asked), None);
        let slow = ControlsState { list_slow: true, ..asked.clone() };
        assert!(detail_empty(DetailKind::Bluetooth, &slow).starts_with("Windows hasn't found"));
        assert_eq!(detail_help(DetailKind::Bluetooth, &slow), Some(("Troubleshoot", "ms-settings:troubleshoot")));
        // Wi-Fi waits for the location question instead.
        assert_eq!(detail_help(DetailKind::Wifi, &slow), None);
        // A late list replaces it.
        let late = ControlsState { list_ready: true, ..slow };
        assert_eq!(detail_help(DetailKind::Bluetooth, &late), None);
    }

    fn state() -> ControlsState {
        ControlsState {
            volume: Some((0.2, false)),
            mic_muted: Some(false),
            brightness: Some(0.5),
            wifi: Some(true),
            wifi_name: Some("Home".into()),
            bluetooth: Some(false),
            ..ControlsState::default()
        }
    }

    #[test]
    fn radio_waits_for_confirmed_snapshot_and_rejects_duplicate_or_stale_updates() {
        let mut panel=ControlsPanel::new();
        let (service,rx)=Service::mock();
        let mut st=ControlsState{wifi:Some(false),..Default::default()};
        panel.state=Some(st.clone());panel.service=Some(service);
        assert!(panel.request_tile(TileId::Wifi,10));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::Wifi(true));
        assert_eq!(panel.state.as_ref().unwrap().wifi,Some(false));
        assert!(!panel.request_tile(TileId::Wifi,11));
        assert!(panel.tile_pending(TileId::Wifi,11));
        assert_eq!(panel.pending_redraw_in(11),Some(4999));
        assert_eq!(panel.pending_redraw_in(5009),Some(1));
        assert_eq!(panel.pending_redraw_in(5010),None);
        let stale=panel.service.as_ref().unwrap().stamp(st.clone());
        assert!(!panel.control_event(&AppEvent::Controls(stale)));
        assert!(panel.tile_pending(TileId::Wifi,12));
        st.answered=1;st.wifi=Some(true);
        let done=panel.service.as_ref().unwrap().stamp(st);
        assert!(panel.control_event(&AppEvent::Controls(done)));
        assert!(!panel.tile_pending(TileId::Wifi,13));
        assert_eq!(panel.pending_redraw_in(13),None);
        assert_eq!(panel.state.as_ref().unwrap().wifi,Some(true));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn slider_values_go_out_at_most_every_33ms_but_always_on_release() {
        assert!(should_send(None, 1000, false));
        assert!(!should_send(Some(1000), 1020, false));
        assert!(should_send(Some(1000), 1033, false));
        assert!(should_send(Some(1000), 1001, true));
    }

    #[test]
    fn incoming_state_keeps_the_value_being_dragged() {
        let got = merged(state(), Some((Slider::Volume, 0.8)));
        assert_eq!(got.volume, Some((0.8, false)));
        assert_eq!(got.brightness, Some(0.5));
        let got = merged(state(), Some((Slider::Brightness, 0.1)));
        assert_eq!(got.brightness, Some(0.1));
        assert_eq!(merged(state(), None), state());
    }

    #[test]
    fn volume_icon_follows_level_and_mute() {
        assert_eq!(volume_glyph(0.5, true), GLYPH_MUTE);
        assert_eq!(volume_glyph(0.0, false), GLYPH_MUTE);
        assert_eq!(volume_glyph(0.1, false), GLYPH_VOLUME[1]);
        assert_eq!(volume_glyph(1.0, false), GLYPH_VOLUME[3]);
    }

    #[test]
    fn tiles_follow_windows_order_on_two_pages_without_power_mode() {
        let t = tiles(&state());
        let ids: Vec<TileId> = t.iter().map(|t| t.id).collect();
        assert_eq!(
            ids,
            [
                TileId::Wifi,
                TileId::Bluetooth,
                TileId::Airplane,
                TileId::Accessibility,
                TileId::EnergySaver,
                TileId::LiveCaptions,
                TileId::NightLight,
                TileId::Hotspot,
                TileId::Nearby,
                TileId::Cast,
                TileId::Project,
                TileId::Mic,
            ]
        );
        assert_eq!(pages(t.len()), 2);
    }

    #[test]
    fn wifi_tile_shows_the_network_name_only_while_on() {
        assert_eq!(tiles(&state())[0].label, "Home");
        let off = ControlsState { wifi: Some(false), ..state() };
        assert_eq!(tiles(&off)[0].label, "Wi-Fi");
        assert_eq!(tiles(&off)[0].state, TileState::Off);
    }

    #[test]
    fn missing_hardware_is_greyed_and_a_flip_does_nothing() {
        let mut st = state();
        assert_eq!(tiles(&st)[7].state, TileState::Missing);
        assert_eq!(flip(&mut st, TileId::Hotspot), None);
        assert_eq!(flip(&mut st, TileId::Bluetooth), Some(ControlAction::Bluetooth(true)));
        assert_eq!(st.bluetooth, Some(true));
        assert_eq!(flip(&mut st, TileId::Mic), Some(ControlAction::MicMute(true)));
    }

    #[test]
    fn wifi_page_puts_the_connected_network_first_with_disconnect() {
        use super::super::wifi::WifiNet;
        let st = ControlsState {
            networks: vec![WifiNet { ssid: "Home".into(), bars: 4, secure: true, connected: true }, WifiNet { ssid: "Cafe".into(), bars: 2, secure: false, connected: false }],
            ..state()
        };
        let rows = detail_rows(DetailKind::Wifi, &st, Some("Cafe"));
        assert_eq!(rows[0].control, RowControl::Button("Disconnect"));
        assert_eq!(rows[0].sub.as_deref(), Some("Connected, secured"));
        assert!(rows[0].selected);
        assert_eq!(rows[1].control, RowControl::Button("Connect"));
        assert_eq!(rows[1].sub.as_deref(), Some("Working on it…"));
        assert_eq!(rows[1].action, Some(CtlAction::WifiRow(1)));
    }

    #[test]
    fn project_page_lists_four_modes_and_marks_the_current_one() {
        let st = ControlsState { project: Some(ProjectMode::Extend), ..state() };
        let rows = detail_rows(DetailKind::Project, &st, None);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows.iter().filter(|r| r.selected).map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Extend"]);
    }

    #[test]
    fn accessibility_page_has_switches_and_skips_missing_items() {
        let mut st = state();
        st.access.magnifier = Some(true);
        st.access.sticky_keys = Some(false);
        let rows = detail_rows(DetailKind::Accessibility, &st, None);
        let got: Vec<(&str, RowControl)> = rows.iter().map(|r| (r.title.as_str(), r.control.clone())).collect();
        assert_eq!(got, [("Magnifier", RowControl::Switch(true)), ("Sticky keys", RowControl::Switch(false))]);
    }

    #[test]
    fn the_more_arrow_opens_a_page_for_wifi_bluetooth_accessibility_cast_and_project() {
        for id in [TileId::Wifi, TileId::Bluetooth, TileId::Accessibility, TileId::Cast, TileId::Project] {
            assert!(detail_kind_of(id).is_some(), "{id:?}");
        }
        assert_eq!(detail_kind_of(TileId::EnergySaver), None);
    }

    #[test]
    fn energy_saver_is_a_switch_that_flips_in_place_not_a_settings_link() {
        let mut st = ControlsState { energy_saver: Some(false), ..state() };
        assert_eq!(tiles(&st)[4].kind, TileKind::Switch);
        assert_eq!(flip(&mut st, TileId::EnergySaver), Some(ControlAction::EnergySaver(true)));
        assert_eq!(st.energy_saver, Some(true));
    }

    #[test]
    fn battery_icon_tracks_level_and_charging() {
        assert_eq!(battery_glyph(100, false), GLYPH_BATTERY_FULL);
        assert_eq!(battery_glyph(83, true), char::from_u32(GLYPH_CHARGING_0 + 8).unwrap());
        assert_eq!(battery_glyph(4, false), char::from_u32(GLYPH_BATTERY_0).unwrap());
    }

    #[test]
    fn a_charging_battery_is_green_on_every_theme() {
        let cfg = crate::config::Config::default();
        for (name, theme) in &cfg.themes {
            assert_eq!(battery_color(false, theme), theme.text, "{name}");
            let want = if name == "light" { CHARGING_ON_LIGHT } else { CHARGING };
            assert_eq!(battery_color(true, theme), want, "{name}");
        }
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_controls() {
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState {
            volume: Some((0.62, false)),
            brightness: Some(0.8),
            bluetooth: Some(true),
            airplane: Some(false),
            energy_saver: Some(false),
            night_light: Some(true),
            hotspot: Some(false),
            nearby: Some(false),
            battery: Some((84, false)),
            outputs: vec![crate::controls::audio::Output { id: String::new(), name: "Speakers".into(), default: true }],
            ..state()
        });
        crate::ui::painter::shot::tab(PanelId::Controls, |p, area, hits| c.draw(p, area, hits));
    }

    #[test]
    #[ignore = "offscreen WARP settings comparison"]
    fn picture_controls_compact() {
        use crate::{
            config::Config,
            layout::{SizeClass, island_size_dip, shoulder_snapped_dip},
            panels::panel_order,
        };
        use crate::ui::{
            painter::shot,
            tabs::{draw_controls_title_tip, draw_tabs_with_update, draw_update},
        };
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState {
            volume: Some((0.62, false)),
            brightness: Some(0.80),
            bluetooth: Some(true),
            airplane: Some(false),
            energy_saver: Some(false),
            night_light: Some(true),
            hotspot: Some(false),
            nearby: Some(false),
            battery: Some((84, false)),
            outputs: (0..9)
                .map(|i| crate::controls::audio::Output { id: i.to_string(), name: if i == 0 { "Speakers".into() } else { format!("Output {}", i + 1) }, default: i == 0 })
                .collect(),
            ..state()
        });
        let mut cfg = Config::default();
        cfg.island.expanded_w = 520.0;
        cfg.island.expanded_h = 200.0;
        let (w, h) = island_size_dip(&cfg.island, SizeClass::Expanded);
        let shoulder = shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, 1.0);
        let full = RectF { x: shoulder, y: 0.0, w: w - 2.0 * shoulder, h };
        let order = panel_order(&cfg.panels);
        assert_eq!(order.len(), 14);
        let inside = |r: RectF, limit: RectF| r.x >= limit.x && r.y >= limit.y && r.x + r.w <= limit.x + limit.w + 0.01 && r.y + r.h <= limit.y + limit.h + 0.01;
        for (name, update, page, theme) in [("page1", false, 0, "glass"), ("page2-update-light", true, 1, "light")] {
            let mut hits = Vec::new();
            let mut body = full;
            c.page = page;
            shot::themed(&format!("controls-compact-{name}"), w as u32, h as u32, &cfg.themes[theme], |p| {
                body = draw_tabs_with_update(p, full, &order, PanelId::Controls, update, &mut hits);
                if update {
                    draw_update(p, full, order.len(), &mut hits);
                }
                c.draw(p, body, &mut hits);
            });
            let selected = |a: CtlAction| hits.iter().find(|s| matches!(&s.action, Action::Ctl(b) if *b == a)).unwrap().rect;
            assert_eq!(hits.iter().filter(|s| matches!(s.action, Action::SelectTab(_))).count(), 14);
            assert_eq!(hits.iter().filter(|s| matches!(s.action, Action::Update)).count(), usize::from(update));
            for (target, min_w, min_h) in [
                (CtlAction::Slider(Slider::Volume), 24.0, 28.0),
                (CtlAction::Slider(Slider::Brightness), 24.0, 28.0),
                (CtlAction::SpeakerMute, 28.0, 28.0),
                (CtlAction::ShowOutputs, 24.0, 24.0),
                (CtlAction::Settings, 24.0, 24.0),
                (CtlAction::Page(0), 24.0, 24.0),
                (CtlAction::Page(1), 24.0, 24.0),
            ] {
                let r = selected(target.clone());
                assert!(inside(r, body) && r.w >= min_w && r.h >= min_h, "{target:?} in {body:?}: {r:?}");
            }
            let tile_action = if page == 0 { CtlAction::More(TileId::Bluetooth) } else { CtlAction::More(TileId::Project) };
            assert!(inside(selected(tile_action), body));
            if page == 0 {
                for id in [TileId::Wifi, TileId::Bluetooth] {
                    let main = selected(CtlAction::Toggle(id));
                    let details = selected(CtlAction::More(id));
                    assert!(inside(main, body) && inside(details, body));
                    assert!(main.w >= 40.0 && main.h >= 45.0 && details.w >= 36.0 && details.h >= 45.0);
                    assert!(visible_hit(main, details).is_none(), "separate radio and details buttons");
                }
            }
        }
        shot::themed("controls-compact-keyboard-focus", w as u32, h as u32, &cfg.themes["glass"], |p| {
            c.page = 0;
            let mut hits = Vec::new();
            let body = draw_tabs_with_update(p, full, &order, PanelId::Controls, true, &mut hits);
            draw_update(p, full, order.len(), &mut hits);
            c.draw(p, body, &mut hits);
            let tab = hits.iter().find(|h| matches!(h.action, Action::SelectTab(PanelId::Controls))).unwrap();
            p.round_rect_stroke(tab.rect.inset(1.0), 6.0, 2.0, p.theme.text);
            // Pointer or focus may request the same tooltip. In this 520-DIP
            // case the full header still fits, so no label may mask Volume.
            assert!(!draw_controls_title_tip(p, full, body, PanelId::Controls, hits.first().map(|h| h.rect.x)));
        });
        let default_island = crate::config::IslandCfg::default();
        let (w_default, h_default) = island_size_dip(&default_island, SizeClass::Expanded);
        shot::themed("controls-compact-default", w_default as u32, h_default as u32, &cfg.themes["glass"], |p| {
            c.page = 0;
            let sh = shoulder_snapped_dip(&default_island, SizeClass::Expanded, 1.0);
            let full = RectF { x: sh, y: 0.0, w: w_default - 2.0 * sh, h: h_default };
            let mut hits = Vec::new();
            let body = draw_tabs_with_update(p, full, &order, PanelId::Controls, false, &mut hits);
            c.draw(p, body, &mut hits);
            let mute = hits.iter().find(|s| matches!(s.action, Action::Ctl(CtlAction::SpeakerMute))).unwrap();
            assert_eq!((mute.rect.w, mute.rect.h), (28.0, 28.0));
            assert!(mute.rect.y >= body.y && mute.rect.y - body.y < 30.0);
        });
        c.outputs_open = true;
        for (slug, scroll) in [("top", 0.0), ("end", 2000.0)] {
            c.outputs_scroll = scroll;
            let mut hits = Vec::new();
            shot::take(&format!("controls-compact-outputs-{slug}"), w as u32, h as u32, |p| {
                let body = draw_tabs_with_update(p, full, &order, PanelId::Controls, false, &mut hits);
                c.draw(p, body, &mut hits);
            });
            let index = if scroll == 0.0 { 0 } else { 8 };
            let last = hits.iter().find(|s| matches!(&s.action, Action::Ctl(CtlAction::PickOutput(i)) if *i == index)).unwrap();
            assert_eq!(last.rect.h, ROW_H);
            let step = if scroll == 0.0 { 1 } else { -1 };
            assert!(hits.iter().any(|s| matches!(s.action, Action::Ctl(CtlAction::ScrollOutputs(dir)) if dir == step)));
            assert!(hits.iter().filter(|s| matches!(s.action, Action::Ctl(CtlAction::PickOutput(_)))).all(|s| inside(s.rect, full) && s.rect.h == ROW_H));
        }
    }

    #[test]
    fn detail_actions_are_clipped_to_the_painted_list() {
        use crate::controls::bluetooth::BtDevice;
        let mut c = ControlsPanel::new();
        c.detail = Some(DetailKind::Bluetooth);
        c.detail_scroll = 25.0;
        c.state = Some(ControlsState {
            list_ready: true,
            bt_devices: (0..7).map(|i| BtDevice { name: format!("Headphones {}", i + 1), address: format!("AA:00:00:00:00:{i:02X}"), connected: i == 1, audio: true, battery: None }).collect(),
            ..state()
        });
        let p = RectF { x: 16.0, y: 0.0, w: 464.0, h: 142.0 };
        let top = HEAD_H + 8.0;
        let bottom = p.h - FOOT_H - 6.0;
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("controls-bluetooth-clipped", 496, 142, |paint| c.draw(paint, p, &mut hits));
        let rows: Vec<_> = hits.iter().filter(|hit| matches!(hit.action, Action::Ctl(CtlAction::BtRow(_)))).collect();
        assert!(rows.len() >= 2);
        assert!(rows.iter().all(|h| h.rect.y >= top && h.rect.y + h.rect.h <= bottom && h.rect.h > 0.0));
        assert!(rows.first().unwrap().rect.h < 26.0, "the first action straddles the clip edge");
    }

    /// A desktop PC on a cable: no radios, battery, microphone or brightness.
    #[test]
    fn a_pc_without_any_of_it_shows_grey_tiles_that_do_nothing() {
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState { volume: Some((0.4, false)), ..ControlsState::default() });
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("controls-bare", 528, 202, |p| c.draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 }, &mut hits));
        let has = |a: CtlAction| hits.iter().any(|h| matches!(&h.action, Action::Ctl(b) if *b == a));
        // Nor Live captions, as on Windows 10.
        for id in [TileId::Wifi, TileId::Bluetooth, TileId::Airplane, TileId::EnergySaver, TileId::LiveCaptions] {
            assert!(!has(CtlAction::Toggle(id)) && !has(CtlAction::More(id)), "{id:?}");
        }
        // What there is fills the first places.
        let order = present_first(tiles(c.state.as_ref().unwrap()));
        let ids: Vec<TileId> = order.iter().take(4).map(|t| t.id).collect();
        assert_eq!(ids, [TileId::Accessibility, TileId::Cast, TileId::Project, TileId::Wifi]);
    }
}
