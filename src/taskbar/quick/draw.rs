//! Drawing the dock's Quick Settings: the tiles and sliders, a detail list
//! and the sound outputs.

use super::*;

fn quick_audio_hit(hit: HitRegion) -> Option<QuickHit> {
    let Action::Ctl(action) = hit.action else { return None };
    let track = RectF { y: hit.rect.y + 6.0, h: hit.rect.h - 12.0, ..hit.rect };
    let action = match action {
        CtlAction::Slider(s) => QuickAction::Slider(s, track),
        CtlAction::SpeakerMute => QuickAction::SpeakerMute,
        CtlAction::ShowOutputs => QuickAction::ShowOutputs,
        CtlAction::OpenMixer => QuickAction::OpenMixer,
        CtlAction::CloseMixer => QuickAction::Back,
        CtlAction::MixerSlider(id) => QuickAction::MixerSlider(id, track),
        CtlAction::MixerMute(id) => QuickAction::MixerMute(id),
        CtlAction::ScrollMixer(by) => QuickAction::ScrollMixer(by),
        _ => return None,
    };
    Some(QuickHit { rect: hit.rect, hover: (!hit.drag).then_some(hit.rect.inset(1.0)), action })
}

/// Match the Notch's compact card face and keep the hover mark well inside
/// either half of a split tile, rather than painting another whole plate.
fn tile_hit(hit: HitRegion) -> Option<QuickHit> {
    let action = match hit.action {
        Action::Ctl(CtlAction::Toggle(id)) => QuickAction::Toggle(id),
        Action::Ctl(CtlAction::More(id)) => QuickAction::More(id),
        _ => return None,
    };
    let rect = hit.rect;
    let w = (rect.w - 8.0).clamp(0.0, 18.0);
    let mark = RectF { x: rect.x + (rect.w - w) / 2.0, y: rect.y + rect.h - 8.0, w, h: 2.0 };
    Some(QuickHit { rect, hover: Some(mark), action })
}

fn draw_home_level(p: &mut Painter, row: RectF, slider: Slider, st: &ControlsState, hits: &mut Vec<QuickHit>) {
    let theme = p.theme.clone();
    let (title, value) = match slider {
        Slider::Volume => (tr("Volume"), st.volume),
        Slider::Brightness => (tr("Brightness"), st.brightness.map(|v| (v, false))),
    };
    let icon = RectF { x: row.x + 8.0, y: row.y + 5.0, w: SLIDER_BTN, h: SLIDER_BTN };
    let screen = matches!(slider,Slider::Brightness).then(|| st.monitor.label()).flatten();
    let title=screen.as_deref().unwrap_or(title);
    let (level, muted) = value.unwrap_or_default();
    let ink = if muted {
        crate::config::readable_ink(DANGER, theme.ink_surface())
    } else if value.is_some() {
        theme.text
    } else {
        theme.subtext
    };
    p.round_rect(icon, SLIDER_BTN / 2.0, fade(ink, if muted { 0x26 } else { 0x18 }));
    let glyph = match slider {
        Slider::Volume => volume_glyph(level, muted),
        Slider::Brightness => GLYPH_SUN,
    };
    p.icon(glyph, icon, 13.0, ink);
    if screen.is_some() {
        p.icon('\u{E76C}',RectF { x:icon.x+18.0, y:icon.y+16.0, w:12.0, h:12.0 },8.0,theme.accent_ink());
        hits.push(QuickHit { rect:icon, hover:Some(icon), action:QuickAction::CycleScreen(st.monitor.epoch) });
    }
    if matches!(slider, Slider::Volume) && value.is_some() {
        hits.push(QuickHit { rect: icon, hover: Some(icon), action: QuickAction::SpeakerMute });
    }
    let header = RectF { x: row.x + 46.0, y: row.y + 2.0, w: row.w - 57.0, h: 16.0 };
    let label = TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() };
    p.text(title, RectF { w: header.w - 44.0, ..header }, &label);
    let number = TextStyle { size: 11.5, color: theme.subtext, mono: true, align: Align::Right, ..TextStyle::default() };
    let percent = value.map(|(v, _)| percent(v));
    p.text(percent.as_deref().unwrap_or("−"), RectF { x: header.x + header.w - 42.0, w: 42.0, ..header }, &number);
    let track = RectF { y: row.y + 18.0, h: 16.0, ..header };
    draw_level_rail(p, track, level, value.is_some() && !muted, value.is_some());
    if value.is_some() {
        let rect = RectF { y: track.y - 6.0, h: track.h + 12.0, ..track };
        hits.push(QuickHit { rect, hover: None, action: QuickAction::Slider(slider, track) });
    }
}

impl QuickState {
    pub fn draw(&mut self, p: &mut Painter) {
        self.hits.clear();
        let (w, h) = self.size_dip();
        let area = RectF { x: PAD, y: PAD, w: w - 2.0 * PAD, h: h - 2.0 * PAD };
        match self.page {
            QuickPage::Main => self.draw_main(p, area),
            QuickPage::Detail(DetailKind::Mixer) => {
                let mut shared = Vec::new();
                paint_mixer(p, area, &self.state, &mut self.mixer_scroll, &mut self.mixer_page_rows, &mut shared);
                self.hits.extend(shared.into_iter().filter_map(quick_audio_hit));
            }
            QuickPage::Detail(kind) => self.draw_detail(p, area, kind),
            QuickPage::Outputs => self.draw_outputs(p, area),
        }
        if let Some(rect) = self.hovered_rect() {
            if rect.h <= 2.0 {
                p.round_rect(rect, 1.0, fade(p.theme.accent_ink(), 0xDC));
            } else {
                p.round_rect(rect, 8.0, fade(p.theme.text, 0x1C));
            }
        }
        for (action,_) in &self.waiting {
            if let Some(hit) = self.hits.iter().find(|h| &h.action == action ||
                (matches!(action,QuickAction::PickOutput(_)) && h.action == QuickAction::ShowOutputs)) {
                // Three quiet dots, not a check or a toggle. Stay inside the
                // actionable half, including split Wi-Fi/Bluetooth rows.
                let face = hit.rect;
                let cx = face.x + face.w * 0.5;
                let cy = face.y + face.h - 4.0;
                for offset in [-3.8,0.0,3.8] { p.circle(cx + offset,cy,1.15,p.theme.accent_ink()); }
            }
        }
        if let Some(face) = self.held_rect() {
            let ink = p.theme.accent_ink();
            if face.h <= 2.0 {
                // Thicken inward, never into the neighboring tile/chevron.
                p.round_rect(RectF { y: face.y - 1.5, h: face.h + 1.5, ..face }, 1.75, ink);
            } else {
                let face = face.inset(0.8);
                p.round_rect(face, 6.0, fade(ink,0x24));
                p.round_rect_stroke(face, 6.0, 1.5, fade(ink,0xB8));
            }
        }
        if let Some(hit) = self.keyboard_hit() {
            let face = hit.rect.inset(1.0);
            p.round_rect_stroke(face, 6.0, 2.0, p.theme.text);
        }
    }

    fn draw_main(&mut self, p: &mut Painter, area: RectF) {
        let theme = p.theme.clone();
        let st = &self.state;
        // Unlike the Notch, the Dock's status seed is usually incomplete:
        // keep the tile positions stable while its device replies arrive.
        let all = tiles(st);
        let n_pages = pages(all.len());
        let page = self.tile_page.min(n_pages - 1);
        let pager_w = if n_pages > 1 { PAGE_TARGET_W } else { 0.0 };
        let tile_w = (area.w - pager_w - 2.0 * TILE_GAP) / 3.0;
        let mut tiles = Vec::with_capacity(8);
        for (i, t) in all.iter().skip(page * TILES_PER_PAGE).take(TILES_PER_PAGE).enumerate() {
            let cell = RectF { x: area.x + (i % 3) as f32 * (tile_w + TILE_GAP), y: area.y + (i / 3) as f32 * (TILE_CELL_H + TILE_GAP), w: tile_w, h: TILE_CELL_H };
            paint_control_tile(p, cell, t, &mut tiles);
        }
        self.hits.extend(tiles.into_iter().filter_map(tile_hit));
        if n_pages > 1 {
            let top = area.y + (TILES_H - n_pages as f32 * DOTS_H) / 2.0;
            for i in 0..n_pages {
                let hit = RectF { x: area.x + area.w - pager_w, y: top + i as f32 * DOTS_H, w: pager_w, h: DOTS_H };
                let cx = hit.x + hit.w / 2.0;
                let cy = hit.y + hit.h / 2.0;
                if i == page {
                    p.round_rect(RectF { x: cx - 1.5, y: cy - 4.0, w: 3.0, h: 8.0 }, 1.5, theme.accent_ink());
                } else {
                    p.circle(cx, cy, 2.5, theme.subtext);
                }
                self.hits.push(QuickHit { rect: hit, hover: Some(hit.inset(4.0)), action: QuickAction::Page(i) });
            }
        }

        let volume = RectF { y: area.y + TILES_H + GAP, h: SLIDER_ROW_H + AUDIO_ACTION_H, ..area };
        p.round_rect(volume, 14.0, fade(theme.text, 0x12));
        draw_home_level(p, volume, Slider::Volume, st, &mut self.hits);
        let audio = RectF { x: volume.x + 9.0, y: volume.y + SLIDER_ROW_H, w: volume.w - 18.0, h: AUDIO_ACTION_H - 2.0 };
        let mut shared = Vec::with_capacity(2);
        // The Dock has always offered the Output picker even with one endpoint.
        paint_sound_actions(p, audio, st, !st.outputs.is_empty(), &mut shared);
        self.hits.extend(shared.into_iter().filter_map(quick_audio_hit));

        let brightness = RectF { y: volume.y + volume.h + TILE_GAP, h: SLIDER_ROW_H, ..area };
        p.round_rect(brightness, 14.0, fade(theme.text, 0x12));
        draw_home_level(p, brightness, Slider::Brightness, st, &mut self.hits);

        let foot = RectF { y: brightness.y + brightness.h + 6.0, h: FOOTER_H, ..area };
        p.round_rect(RectF { y: foot.y - 2.0, h: 1.0, ..foot }, 0.0, fade(theme.text, 0x18));
        let mut fx = foot.x;
        if let Some((pct, charging)) = st.battery {
            p.icon(battery_glyph(pct, charging), RectF { x: fx, w: 22.0, ..foot }, 13.0, battery_color(charging, &theme));
            let bt = TextStyle { size: 12.0, weight: 600, color: theme.text, mono: true, ..TextStyle::default() };
            p.text(&format!("{pct}%"), RectF { x: fx + 24.0, w: 46.0, ..foot }, &bt);
            fx += 74.0;
        }
        if let Some(err) = &st.error {
            let color = crate::config::readable_ink(DANGER, theme.ink_surface());
            let et = TextStyle { size: 11.0, color, ..TextStyle::default() };
            p.text(tr(err), RectF { x: fx, w: (foot.x + foot.w - fx - 34.0).max(0.0), ..foot }, &et);
        }
        let gear = RectF { x: foot.x + foot.w - 28.0, w: 28.0, ..foot };
        p.icon(GLYPH_GEAR, gear, 13.0, theme.subtext);
        self.hits.push(QuickHit { rect: gear, hover: Some(gear), action: QuickAction::Settings });
    }

    fn draw_detail(&mut self, p: &mut Painter, area: RectF, kind: DetailKind) {
        let theme = p.theme.clone();
        let st = &self.state;
        let head = RectF { h: HEAD_H, ..area };
        let back = RectF { w: 30.0, h: HEAD_H, ..head };
        p.round_rect(back, 9.0, fade(theme.text, 0x10));
        p.icon(GLYPH_BACK, back, 11.0, theme.text);
        self.hits.push(QuickHit { rect: back, hover: Some(back), action: QuickAction::Back });
        let tt = TextStyle { size: 14.0, weight: 700, color: theme.text, ..TextStyle::default() };
        p.text(detail_title(kind), RectF { x: head.x + 38.0, w: 180.0, ..head }, &tt);
        let radio = match kind {
            DetailKind::Wifi => Some((TileId::Wifi, st.wifi)),
            DetailKind::Bluetooth => Some((TileId::Bluetooth, st.bluetooth)),
            _ => None,
        };
        if let Some((id, value)) = radio {
            let sw = RectF { x: head.x + head.w - 44.0, y: head.y + 6.0, w: 40.0, h: 20.0 };
            if let Some(on) = value {
                draw_switch(p, sw, on);
                self.hits.push(QuickHit { rect: sw, hover: None, action: QuickAction::Toggle(id) });
            } else {
                p.round_rect(sw, sw.h / 2.0, fade(theme.subtext, 0x24));
            }
        }

        let foot = RectF { y: area.y + area.h - DETAIL_FOOT_H, h: DETAIL_FOOT_H, ..area };
        let (link, _) = detail_link(kind);
        let lr = RectF { x: foot.x + 2.0, w: if st.error.is_some() { 154.0 } else { 200.0 }, ..foot };
        p.text(link, lr, &TextStyle { size: 12.0, color: theme.text, ..TextStyle::default() });
        self.hits.push(QuickHit { rect: lr, hover: Some(lr), action: QuickAction::MoreSettings });
        if let Some(e) = &st.error {
            let et = TextStyle { size: 10.5, color: DANGER, align: Align::Right, ..TextStyle::default() };
            let start = lr.x + lr.w + GAP;
            let end = foot.x + foot.w - 34.0;
            p.text(e, RectF { x: start, w: end - start, ..foot }, &et);
        }
        if matches!(kind, DetailKind::Wifi | DetailKind::Bluetooth | DetailKind::Cast) {
            let rr = RectF { x: foot.x + foot.w - 28.0, y: foot.y, w: 28.0, h: DETAIL_FOOT_H };
            p.icon(GLYPH_REFRESH, rr, 12.0, theme.subtext);
            self.hits.push(QuickHit { rect: rr, hover: Some(rr), action: QuickAction::Rescan });
        }

        let list = RectF { y: head.y + head.h + 8.0, h: foot.y - head.y - head.h - 14.0, ..area };
        let rows = detail_rows(kind, st, self.pending.as_deref());
        if rows.is_empty() {
            let et = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ellipsis: false, ..TextStyle::default() };
            let Some((label, _)) = detail_help(kind, st) else {
                p.text(detail_empty(kind, st), list, &et);
                return;
            };
            let words = RectF { x: list.x + 16.0, w: list.w - 32.0, h: list.h - 36.0, ..list };
            p.text(detail_empty(kind, st), words, &et);
            let b = RectF { x: list.x + (list.w - 120.0) / 2.0, y: words.y + words.h, w: 120.0, h: 28.0 };
            p.round_rect(b, 14.0, fade(theme.text, 0x18));
            p.text(label, b, &TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() });
            self.hits.push(QuickHit { rect: b, hover: Some(b), action: QuickAction::Help });
            return;
        }
        let total = rows.len() as f32 * (DETAIL_ROW_H + 4.0);
        self.scroll = self.scroll.clamp(0.0, (total - list.h).max(0.0));
        let first_hit = self.hits.len();
        p.push_clip(list);
        let mut y = list.y - self.scroll;
        for r in &rows {
            let rr = RectF { x: list.x, y, w: list.w, h: DETAIL_ROW_H };
            if rr.y + rr.h >= list.y && rr.y <= list.y + list.h {
                draw_detail_row(p, rr, r, &mut self.hits);
            }
            y += DETAIL_ROW_H + 4.0;
        }
        p.pop_clip();
        self.clip_list_hits(first_hit, list);
    }

    fn clip_list_hits(&mut self, first: usize, list: RectF) {
        let clip = |r: RectF| {
            let y = r.y.max(list.y);
            let h = (r.y + r.h).min(list.y + list.h) - y;
            (h > 0.0).then_some(RectF { y, h, ..r })
        };
        let tail = self.hits.split_off(first);
        self.hits.extend(tail.into_iter().filter_map(|mut hit| {
            hit.rect = clip(hit.rect)?;
            hit.hover = hit.hover.and_then(clip);
            Some(hit)
        }));
    }

    fn draw_outputs(&mut self, p: &mut Painter, area: RectF) {
        let theme = p.theme.clone();
        let st = &self.state;
        let head = RectF { h: HEAD_H, ..area };
        let back = RectF { w: 30.0, h: HEAD_H, ..head };
        p.round_rect(back, 9.0, fade(theme.text, 0x10));
        p.icon(GLYPH_BACK, back, 11.0, theme.text);
        self.hits.push(QuickHit { rect: back, hover: Some(back), action: QuickAction::Back });
        p.text(tr("Sound output"), RectF { x: head.x + 38.0, w: head.w - 40.0, ..head }, &TextStyle { size: 14.0, weight: 700, color: theme.text, ..TextStyle::default() });

        let foot = RectF { y: area.y + area.h - DETAIL_FOOT_H, h: DETAIL_FOOT_H, ..area };
        let lr = RectF { x: foot.x + 2.0, w: 200.0, ..foot };
        p.text("More sound settings", lr, &TextStyle { size: 12.0, color: theme.text, ..TextStyle::default() });
        self.hits.push(QuickHit { rect: lr, hover: Some(lr), action: QuickAction::MoreSettings });

        let list = RectF { y: head.y + head.h + 8.0, h: foot.y - head.y - head.h - 14.0, ..area };
        if st.outputs.is_empty() {
            let et = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(tr("No output device"), list, &et);
            return;
        }
        let total = st.outputs.len() as f32 * (OUTPUT_ROW_H + 4.0);
        self.scroll = self.scroll.clamp(0.0, (total - list.h).max(0.0));
        let first_hit = self.hits.len();
        p.push_clip(list);
        let mut y = list.y - self.scroll;
        for o in &st.outputs {
            let row = RectF { x: list.x, y, w: list.w, h: OUTPUT_ROW_H };
            if row.y + row.h >= list.y && row.y <= list.y + list.h {
                let bg = if o.default { fade(theme.accent, 0x28) } else { fade(theme.text, 0x0C) };
                p.round_rect(row, 10.0, bg);
                if o.default {
                    p.round_rect(RectF { x: row.x + 2.0, y: row.y + 8.0, w: 3.0, h: row.h - 16.0 }, 1.5, theme.accent);
                }
                p.icon(GLYPH_SPEAKERS, RectF { x: row.x + 8.0, w: 26.0, ..row }, 13.0, theme.text);
                let ts = TextStyle { size: 12.5, weight: if o.default { 600 } else { 400 }, color: theme.text, ..TextStyle::default() };
                p.text(&o.name, RectF { x: row.x + 38.0, w: row.w - 68.0, ..row }, &ts);
                if o.default {
                    p.icon(GLYPH_CHECK, RectF { x: row.x + row.w - 28.0, w: 24.0, ..row }, 11.0, theme.accent_ink());
                }
                self.hits.push(QuickHit { rect: row, hover: Some(row), action: QuickAction::PickOutput(o.id.clone()) });
            }
            y += OUTPUT_ROW_H + 4.0;
        }
        p.pop_clip();
        self.clip_list_hits(first_hit, list);
    }
}
