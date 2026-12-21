//! The Notch's per-app volume mixer. Windows sessions are owned by the
//! Controls service; this module only displays its snapshots and sends IDs.

use super::*;
use crate::controls::mixer::{MixerId, MixerRow};
use crate::i18n::trf;

const MIX_HEAD: f32 = 30.0;
const MIX_ROW: f32 = 34.0;
const MIX_MUTE: f32 = 34.0;
const MIX_ERROR: f32 = 18.0;

pub(super) struct Drag {
    id: MixerId,
    level: f32,
    last_send: Option<u64>,
}

impl ControlsPanel {
    /// Fits both actions on the existing 24-DIP volume-card slot. The
    /// device and mixer remain adjacent, non-overlapping click targets.
    pub(super) fn draw_sound_actions(&self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        paint_sound_actions(p, r, st, st.outputs.len() > 1, hits);
    }

    pub(super) fn reset_mixer_view(&mut self) {
        self.mixer_scroll = 0.0;
        self.mixer_page_rows = 1;
        self.mixer_drag = None;
        if let Some(state) = &mut self.state {
            state.mixer = None;
        }
    }

    pub(super) fn mixer_row(&self, id: &MixerId) -> Option<&MixerRow> {
        if self.detail != Some(DetailKind::Mixer) {
            return None;
        }
        let mix = self.state.as_ref()?.mixer.as_ref()?;
        (!mix.unavailable).then_some(())?;
        mix.rows.iter().find(|r| &r.id == id)
    }

    fn mixer_row_mut(&mut self, id: &MixerId) -> Option<&mut MixerRow> {
        if self.detail != Some(DetailKind::Mixer) {
            return None;
        }
        let mix = self.state.as_mut()?.mixer.as_mut()?;
        (!mix.unavailable).then_some(())?;
        mix.rows.iter_mut().find(|r| &r.id == id)
    }

    pub(super) fn merge_mixer_preview(&mut self, next: &mut ControlsState) {
        if self.detail != Some(DetailKind::Mixer) {
            next.mixer = None;
            self.mixer_drag = None;
            return;
        }
        if let Some(drag) = &self.mixer_drag {
            let row = next.mixer.as_mut().filter(|mix| !mix.unavailable).and_then(|mix| mix.rows.iter_mut().find(|row| row.id == drag.id));
            if let Some(row) = row {
                row.level = drag.level;
                row.mixed_level = false;
            } else {
                // A switched endpoint or a vanished app must not inherit a drag.
                self.mixer_drag = None;
            }
        }
    }

    pub(super) fn slide_mixer(&mut self, id: &MixerId, f: f32, done: bool) -> bool {
        if !f.is_finite() {
            return false;
        }
        let Some(row) = self.mixer_row_mut(id) else { return false };
        let f = f.clamp(0.0, 1.0);
        row.level = f;
        row.mixed_level = false;
        let now = tick_ms();
        let last_send = self.mixer_drag.as_ref().filter(|d| &d.id == id).and_then(|d| d.last_send);
        let send = should_send(last_send, now, done);
        if send {
            self.act(ControlAction::MixerLevel(*id, f));
        }
        self.mixer_drag = (!done).then(|| Drag { id: *id, level: f, last_send: if send { Some(now) } else { last_send } });
        true
    }

    pub(super) fn mute_mixer(&mut self, id: &MixerId) -> bool {
        let Some(row) = self.mixer_row_mut(id) else { return false };
        let mute = row.mixed_mute || !row.muted;
        row.muted = mute;
        row.mixed_mute = false;
        self.act(ControlAction::MixerMute(*id, mute));
        true
    }

    pub(super) fn mixer_accessibility_name(&self, action: &Action) -> Option<String> {
        if self.detail != Some(DetailKind::Mixer) {
            return None;
        }
        let master = tr("Master volume");
        let label_mute = |name: &str, muted: bool| {
            if muted { trf("Unmute {}", &[&name]) } else { trf("Mute {}", &[&name]) }
        };
        match action {
            Action::Ctl(CtlAction::Slider(Slider::Volume)) => Some(master.to_owned()),
            Action::Ctl(CtlAction::SpeakerMute) => Some(label_mute(master, self.state.as_ref()?.volume?.1)),
            Action::Ctl(CtlAction::MixerSlider(id)) => {
                let row = self.mixer_row(id)?;
                let label = trf("{} volume", &[&row.name]);
                Some(if row.mixed_level { format!("{label} ({})", tr("Mixed volumes")) } else { label })
            }
            Action::Ctl(CtlAction::MixerMute(id)) => {
                let row = self.mixer_row(id)?;
                let label = label_mute(&row.name, row.muted && !row.mixed_mute);
                Some(if row.mixed_mute { format!("{label} ({})", tr("Partly muted")) } else { label })
            }
            _ => None,
        }
    }

    pub(super) fn scroll_mixer(&mut self, rows: f32) -> bool {
        if self.detail != Some(DetailKind::Mixer) || !rows.is_finite() {
            return false;
        }
        let n = self.state.as_ref().and_then(|st| st.mixer.as_ref()).filter(|m| !m.unavailable).map_or(0, |m| m.rows.len());
        let limit = n.saturating_sub(self.mixer_page_rows) as f32;
        let next = (self.mixer_scroll + rows).clamp(0.0, limit);
        let changed = next != self.mixer_scroll;
        self.mixer_scroll = next;
        changed
    }

    pub(super) fn page_mixer(&mut self, by: i32) -> bool {
        self.scroll_mixer(by as f32 * self.mixer_page_rows as f32)
    }

    pub(super) fn draw_mixer(&mut self, p: &mut Painter, area: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        paint_mixer(p, area, st, &mut self.mixer_scroll, &mut self.mixer_page_rows, hits);
    }
}

// In both compact controls surfaces these are the real master, app, mute
// and pager faces. Each surface maps the actions to its own input host.
pub(crate) fn paint_sound_actions(p: &mut Painter, r: RectF, st: &ControlsState, can_pick: bool, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let label = tr("Mixer");
    let style = TextStyle { size: 11.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
    let measured = p.text_width(label, &style).ceil();
    let w = (measured + 16.0).clamp(48.0, (r.w * 0.44).max(48.0));
    let mixer = RectF { x: r.x + r.w - w, w, ..r };
    let out = RectF { w: (mixer.x - r.x - 4.0).max(0.0), ..r };
    let name = st.outputs.iter().find(|o| o.default).map_or(tr("No output device"), |o| o.name.as_str());
    p.round_rect(out, 9.0, fade(theme.text, 0x10));
    p.icon(GLYPH_SPEAKERS, RectF { w: 23.0, ..out }, 11.0, theme.subtext);
    let device = TextStyle { size: 11.5, color: theme.subtext, ..TextStyle::default() };
    p.text(name, RectF { x: out.x + 23.0, w: (out.w - if can_pick { 43.0 } else { 29.0 }).max(0.0), ..out }, &device);
    if can_pick {
        p.icon(GLYPH_CHEVRON, RectF { x: out.x + out.w - 20.0, w: 20.0, ..out }, 9.0, theme.subtext);
        hits.push(HitRegion { rect: out, action: Action::Ctl(CtlAction::ShowOutputs), drag: false });
    }
    p.round_rect(mixer, 9.0, fade(theme.text, 0x1B));
    if measured <= mixer.w - 10.0 {
        p.text(label, mixer, &style);
    } else {
        draw_faders(p, mixer, theme.text);
    }
    hits.push(HitRegion { rect: mixer, action: Action::Ctl(CtlAction::OpenMixer), drag: false });
}

pub(crate) fn paint_mixer(p: &mut Painter, area: RectF, st: &ControlsState, scroll: &mut f32, page_rows: &mut usize, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let head = RectF { h: MIX_HEAD, ..area };
    let back = RectF { w: 30.0, ..head };
    p.icon(GLYPH_BACK, back, 11.0, theme.text);
    hits.push(HitRegion { rect: back, action: Action::Ctl(CtlAction::CloseMixer), drag: false });
    let title = TextStyle { size: 13.5, weight: 600, color: theme.text, ..TextStyle::default() };
    p.text(tr("Volume mixer"), RectF { x: head.x + 34.0, w: head.w - 162.0, ..head }, &title);
    hairline(p, area.x, area.y + MIX_HEAD + 1.0, area.w);

    let master = RectF { x: area.x, y: head.y + head.h + 4.0, w: area.w - 6.0, h: MIX_ROW };
    draw_line(p, master, tr("Master volume"), None, st.volume, CtlAction::Slider(Slider::Volume), CtlAction::SpeakerMute, hits);
    hairline(p, area.x, master.y + master.h + 1.0, area.w);

    let footer = st.error.as_deref().map_or(0.0, |_| MIX_ERROR);
    let top = master.y + master.h + 6.0;
    let avail = (area.y + area.h - top - footer).max(0.0);
    *page_rows = ((avail / MIX_ROW).floor() as usize).max(1);
    let viewport = RectF { x: area.x, y: top, w: area.w - 6.0, h: avail };
    if let Some(e) = st.error.as_deref() {
        let color = crate::config::readable_ink(DANGER, theme.ink_surface());
        let style = TextStyle { size: 11.0, color, ..TextStyle::default() };
        p.text(tr(e), RectF { y: area.y + area.h - MIX_ERROR, h: MIX_ERROR, ..area }, &style);
    }
    let Some(mix) = st.mixer.as_ref() else {
        return mixer_status(p, viewport, tr("Looking for audio apps."));
    };
    if mix.unavailable {
        return mixer_status(p, viewport, tr("The app volume mixer is unavailable."));
    }
    if mix.rows.is_empty() {
        *scroll = 0.0;
        return mixer_status(p, viewport, tr("No apps have audio sessions yet."));
    }
    if avail < MIX_ROW {
        return;
    }
    let limit = mix.rows.len().saturating_sub(*page_rows);
    *scroll = scroll.clamp(0.0, limit as f32);
    let first = (scroll.round() as usize).min(limit);
    let end = (first + *page_rows).min(mix.rows.len());
    if limit > 0 {
        for (i, (by, glyph, enabled)) in [(-1, '\u{E70E}', first > 0), (1, '\u{E70D}', first < limit)].into_iter().enumerate() {
            let r = RectF { x: head.x + head.w - 55.0 + i as f32 * 28.0, y: head.y + 1.0, w: 26.0, h: 28.0 };
            if enabled {
                p.round_rect(r.inset(1.0), CONTROL_RADIUS, fade(theme.text, 0x14));
                hits.push(HitRegion { rect: r, action: Action::Ctl(CtlAction::ScrollMixer(by)), drag: false });
            }
            p.icon(glyph, r, 10.0, if enabled { theme.text } else { fade(theme.text, 0x51) });
        }
    }
    let count = TextStyle { size: 11.5, mono: true, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
    p.text(&format!("{}–{} / {}", first + 1, end, mix.rows.len()), RectF { x: head.x + head.w - 123.0, w: 62.0, ..head }, &count);

    let list = RectF { h: (end - first) as f32 * MIX_ROW, ..viewport };
    p.push_clip(list);
    for (i, app) in mix.rows[first..end].iter().enumerate() {
        let r = RectF { y: list.y + i as f32 * MIX_ROW, h: MIX_ROW, ..list };
        if i > 0 {
            hairline(p, r.x + 4.0, r.y, r.w - 8.0);
        }
        let status = if app.mixed_mute {
            Some(tr("Partly muted"))
        } else if app.mixed_level {
            Some(tr("Mixed volumes"))
        } else {
            None
        };
        draw_line(p, r, &app.name, status, Some((app.level, app.muted)), CtlAction::MixerSlider(app.id), CtlAction::MixerMute(app.id), hits);
    }
    p.pop_clip();
    if limit > 0 {
        let h = (list.h * *page_rows as f32 / mix.rows.len() as f32).max(8.0);
        let y = list.y + (list.h - h) * first as f32 / limit as f32;
        p.round_rect(RectF { x: area.x + area.w - 2.0, y, w: 2.0, h }, 1.0, fade(theme.text, 0x53));
    }
}

fn mixer_status(p: &mut Painter, rect: RectF, text: &str) {
    let style = TextStyle { size: 12.0, color: p.theme.subtext, align: Align::Center, ellipsis: false, ..TextStyle::default() };
    p.text(text, rect.inset(3.0), &style);
}

fn draw_faders(p: &mut Painter, r: RectF, ink: Rgba) {
    let x = r.x + r.w / 2.0 - 7.0;
    let y = r.y + r.h / 2.0;
    for (i, knob) in [4.0, 9.0, 6.0].into_iter().enumerate() {
        let y = y + (i as f32 - 1.0) * 4.0;
        p.round_rect(RectF { x, y: y - 0.5, w: 14.0, h: 1.0 }, 0.5, ink);
        p.round_rect(RectF { x: x + knob, y: y - 1.5, w: 2.0, h: 3.0 }, 1.0, ink);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_line(p: &mut Painter, r: RectF, title: &str, note: Option<&str>, value: Option<(f32, bool)>, slider: CtlAction, mute: CtlAction, hits: &mut Vec<HitRegion>) {
    let label_w = (r.w * 0.34).clamp(100.0, 205.0);
    let label = RectF { x: r.x + 7.0, w: label_w - 10.0, ..r };
    let text = TextStyle { size: 12.0, weight: 600, color: p.theme.text, ..TextStyle::default() };
    if let Some(note) = note {
        p.text(title, RectF { y: label.y + 1.0, h: 17.0, ..label }, &text);
        let hint = TextStyle { size: 10.5, color: p.theme.subtext, ..TextStyle::default() };
        p.text(note, RectF { y: label.y + 17.0, h: 16.0, ..label }, &hint);
    } else {
        p.text(title, label, &text);
    }
    let button = RectF { x: r.x + r.w - MIX_MUTE - 2.0, y: r.y + 2.0, w: MIX_MUTE, h: r.h - 4.0 };
    let number = RectF { x: button.x - 49.0, w: 39.0, ..r };
    let x = r.x + label_w + 7.0;
    let rail = RectF { x, y: r.y + 9.0, w: (number.x - x - 7.0).max(0.0), h: 16.0 };
    let (level, muted) = value.unwrap_or_default();
    draw_level_rail(p, rail, level, value.is_some() && !muted, value.is_some());
    let number_style = TextStyle { size: 12.0, mono: true, color: p.theme.subtext, align: Align::Right, ..TextStyle::default() };
    if value.is_some() {
        p.text(&percent(level), number, &number_style);
    } else {
        p.text("–", number, &number_style);
    }
    let icon_ink = if muted {
        p.theme.accent_ink()
    } else if value.is_some() {
        p.theme.text
    } else {
        p.theme.subtext
    };
    p.round_rect(button.inset(2.0), CONTROL_RADIUS, fade(icon_ink, if muted { 0x22 } else { 0x0E }));
    p.icon(volume_glyph(level, muted), button, 13.0, icon_ink);
    if value.is_some() {
        hits.push(HitRegion { rect: slider_grab(rail), action: Action::Ctl(slider), drag: true });
        hits.push(HitRegion { rect: button, action: Action::Ctl(mute), drag: false });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::controls::{audio::Output, mixer::MixerState};
    use crate::layout::{SizeClass, shoulder_snapped_dip};
    use crate::panels::panel_order;
    use crate::ui::{
        hit::{drag_action, hit_test},
        painter::shot,
        tabs::draw_tabs_with_update,
    };

    fn group(id: u64, name: &str, level: f32, muted: bool) -> MixerRow {
        MixerRow { id: MixerId::synthetic(id), name: name.into(), level, muted, mixed_level: false, mixed_mute: false }
    }

    fn home() -> ControlsState {
        ControlsState {
            volume: Some((0.42, false)),
            brightness: Some(0.78),
            wifi: Some(true),
            wifi_name: Some("Demo Wi-Fi".into()),
            bluetooth: Some(false),
            airplane: Some(false),
            energy_saver: Some(false),
            outputs: vec![Output { id: "one".into(), name: "Speakers".into(), default: true }, Output { id: "two".into(), name: "Headphones".into(), default: false }],
            ..ControlsState::default()
        }
    }

    fn state(rows: Vec<MixerRow>, unavailable: bool) -> ControlsState {
        ControlsState { mixer: Some(MixerState { rows, unavailable }), ..home() }
    }

    #[test]
    fn mixer_actions_keep_their_application_and_never_set_master() {
        let (service, rx) = Service::mock();
        let mut panel = ControlsPanel::new();
        panel.state = Some(home());
        panel.service = Some(service);
        let exec = |panel: &mut ControlsPanel, action| panel.control_action(&Action::Ctl(action));
        assert!(exec(&mut panel, CtlAction::ShowOutputs) && panel.outputs_open);
        assert!(exec(&mut panel, CtlAction::PickOutput(1)) && !panel.outputs_open);
        assert_eq!(rx.try_recv().unwrap(), ControlAction::OutputDevice("two".into()));
        assert!(exec(&mut panel, CtlAction::OpenMixer));
        assert_eq!(panel.detail, Some(DetailKind::Mixer));
        assert!(panel.state.as_ref().unwrap().mixer.is_none());
        assert_eq!(rx.try_recv().unwrap(), ControlAction::Detail(Some(DetailKind::Mixer)));

        let a = group(1, "Demo Browser", 0.15, false);
        let mut b = group(2, "Demo Talk", 0.65, false);
        b.mixed_mute = true;
        let a_id = a.id;
        let b_id = b.id;
        let mut update = state(vec![a.clone(), b.clone()], false);
        update.answered = 2;
        assert!(panel.control_event(&AppEvent::Controls(panel.service.as_ref().unwrap().stamp(update))));

        let slider = Action::Ctl(CtlAction::MixerSlider(a_id));
        assert_eq!(panel.slider_value(&slider), Some(0.15));
        assert_eq!(panel.accessibility_name(&slider).as_deref(), Some("Demo Browser volume"));
        assert!(panel.control_action(&drag_action(&slider, 0.81, false)));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::MixerLevel(a_id, 0.81));

        let mut update = state(vec![b.clone(), a], false);
        update.answered = 3;
        assert!(panel.control_event(&AppEvent::Controls(panel.service.as_ref().unwrap().stamp(update))));
        assert_eq!(panel.slider_value(&slider), Some(0.81), "reordering a reply must not redirect or revert the drag");
        assert!(panel.control_action(&drag_action(&slider, 0.87, true)));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::MixerLevel(a_id, 0.87));
        assert!(exec(&mut panel, CtlAction::MixerMute(b_id)));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::MixerMute(b_id, true));
        assert_eq!(panel.accessibility_name(&Action::Ctl(CtlAction::MixerMute(b_id))).as_deref(), Some("Unmute Demo Talk"));
        assert_eq!(panel.state.as_ref().unwrap().volume, Some((0.42, false)));
        assert!(exec(&mut panel, CtlAction::Slide(Slider::Volume, 0.6, true)));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::Volume(0.6));
        assert_eq!(panel.slider_value(&slider), Some(0.87));

        let mut update = state(vec![b], false);
        update.answered = 6;
        assert!(panel.control_event(&AppEvent::Controls(panel.service.as_ref().unwrap().stamp(update))));
        assert!(!panel.control_action(&drag_action(&slider, 0.9, true)), "removed app IDs must not touch any other session");
        assert!(!exec(&mut panel, CtlAction::MixerMute(a_id)));
        assert!(exec(&mut panel, CtlAction::CloseMixer));
        assert_eq!(rx.try_recv().unwrap(), ControlAction::Detail(None));
        assert!(rx.try_recv().is_err());
        assert!(panel.state.as_ref().unwrap().mixer.is_none());
        assert!(panel.detail.is_none());
    }

    #[test]
    #[ignore = "offscreen WARP screenshots with synthetic Core Audio snapshots"]
    fn picture_volume_mixer_and_routes() {
        let mut cfg = Config::default();
        let order = panel_order(&cfg.panels);
        let inside = |r: RectF, b: RectF| r.x >= b.x && r.y >= b.y && r.x + r.w <= b.x + b.w + 0.01 && r.y + r.h <= b.y + b.h + 0.01;
        let tap = |hits: &[HitRegion], action: CtlAction| {
            let exp = Action::Ctl(action);
            let hit = hits.iter().find(|h| h.action == exp).unwrap();
            assert_eq!(hit_test(hits, hit.rect.x + hit.rect.w * 0.5, hit.rect.y + hit.rect.h * 0.5).unwrap().action, exp);
            hit.rect
        };
        for (w, h) in [(520, 200), (560, 260)] {
            cfg.island.expanded_w = w as f32;
            cfg.island.expanded_h = h as f32;
            let sh = shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, 1.0);
            let full = RectF { x: sh, y: 0.0, w: w as f32 - sh * 2.0, h: h as f32 };
            for theme in ["glass", "light"] {
                let (svc, rx) = Service::mock();
                let mut panel = ControlsPanel::new();
                panel.service = Some(svc);
                panel.state = Some(home());
                let draw = |slug: &str, p: &mut ControlsPanel| {
                    let mut hits = Vec::new();
                    let mut body = full;
                    shot::themed(&format!("notch-mixer-{theme}-{w}-{slug}"), w, h, &cfg.themes[theme], |paint| {
                        body = draw_tabs_with_update(paint, full, &order, PanelId::Controls, false, &mut hits);
                        p.draw(paint, body, &mut hits);
                    });
                    (body, hits)
                };
                let (_, hits) = draw("home", &mut panel);
                let mixer = tap(&hits, CtlAction::OpenMixer);
                let out = tap(&hits, CtlAction::ShowOutputs);
                let master = tap(&hits, CtlAction::Slider(Slider::Volume));
                assert!(out.x + out.w <= mixer.x && mixer.w >= 48.0 && mixer.h >= 24.0);
                assert!(master.y + master.h <= mixer.y);
                assert!(panel.control_action(&Action::Ctl(CtlAction::ShowOutputs)));
                let (_, picker) = draw("outputs", &mut panel);
                tap(&picker, CtlAction::PickOutput(1));
                assert!(!picker.iter().any(|h| h.action == Action::Ctl(CtlAction::OpenMixer)));
                assert!(panel.control_action(&Action::Ctl(CtlAction::ShowOutputs)));

                assert!(panel.control_action(&Action::Ctl(CtlAction::OpenMixer)));
                assert_eq!(rx.try_recv().unwrap(), ControlAction::Detail(Some(DetailKind::Mixer)));
                let (_, state_hits) = draw("loading", &mut panel);
                tap(&state_hits, CtlAction::CloseMixer);
                panel.state = Some(state(Vec::new(), false));
                draw("empty", &mut panel);
                panel.state = Some(state(Vec::new(), true));
                draw("unavailable", &mut panel);

                let mut rows = vec![
                    group(1, "Demo Browser", 0.67, false),
                    group(2, "Demo Music", 0.45, false),
                    group(3, "Demo Call", 0.15, true),
                    group(4, "Demo Video Editor", 0.52, false),
                    group(5, "Demo Game", 0.22, false),
                    group(6, "Demo Player", 0.9, false),
                ];
                rows[1].mixed_level = true;
                rows[1].mixed_mute = true;
                panel.state = Some(state(rows, false));
                let (body, hits) = draw("apps-start", &mut panel);
                tap(&hits, CtlAction::Slider(Slider::Volume));
                tap(&hits, CtlAction::ScrollMixer(1));
                let id = MixerId::synthetic(1);
                let s = tap(&hits, CtlAction::MixerSlider(id));
                let m = tap(&hits, CtlAction::MixerMute(id));
                assert!(s.x + s.w < m.x && s.h == 28.0 && m.h >= 28.0);
                assert!(inside(s, body) && inside(m, body));
                let app_rows = hits.iter().filter(|h| matches!(h.action, Action::Ctl(CtlAction::MixerSlider(_)))).count();
                assert_eq!(app_rows, if w == 520 { 2 } else { 3 });
                assert!(panel.on_wheel(-60));
                let (_, wheel) = draw("apps-wheel", &mut panel);
                assert!(!wheel.iter().any(|h| h.action == Action::Ctl(CtlAction::MixerSlider(id))));
                assert!(panel.control_action(&Action::Ctl(CtlAction::ScrollMixer(1))));
                for _ in 0..6 {
                    if !panel.control_action(&Action::Ctl(CtlAction::ScrollMixer(1))) {
                        break;
                    }
                }
                let (_, end_hits) = draw("apps-end", &mut panel);
                let last = tap(&end_hits, CtlAction::MixerSlider(MixerId::synthetic(6)));
                assert!(inside(last, body) && last.h == 28.0);
                assert!(end_hits.iter().filter(|h| matches!(h.action, Action::Ctl(CtlAction::MixerSlider(_)))).all(|h| h.rect.h == 28.0));
                assert!(panel.control_action(&Action::Ctl(CtlAction::CloseMixer)));
                assert_eq!(rx.try_recv().unwrap(), ControlAction::Detail(None));
                let (_, back) = draw("back-home", &mut panel);
                assert_eq!(tap(&back, CtlAction::OpenMixer), mixer);
            }
        }
    }
}
