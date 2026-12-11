//! Drawing the dock's Quick Settings: the tiles and sliders, a detail list
//! and the sound outputs.

use super::*;

fn draw_tile(p: &mut Painter, cell: RectF, t: &TileSpec, hits: &mut Vec<QuickHit>) {
    let theme = p.theme.clone();
    let btn = RectF { h: TILE_BTN_H, ..cell };
    let (bg, fg) = match t.state {
        TileState::On => (theme.accent, ON_ICON),
        TileState::Off => (fade(theme.text, 0x16), theme.text),
        TileState::Missing => (fade(theme.text, 0x08), fade(theme.subtext, 0x70)),
    };
    p.round_rect(btn, TILE_RADIUS, bg);
    let live = t.state != TileState::Missing;
    match t.kind {
        TileKind::Split => {
            let split_x = btn.x + (btn.w * 0.58).round();
            let left = RectF { w: split_x - btn.x, ..btn };
            let right = RectF { x: split_x, w: btn.x + btn.w - split_x, ..btn };
            p.icon(t.glyph, left, 14.0, fg);
            p.round_rect(RectF { x: split_x, y: btn.y + 8.0, w: 1.0, h: btn.h - 16.0 }, 0.5, fade(fg, 0x40));
            p.icon(GLYPH_CHEVRON, right, 11.0, fg);
            if live {
                hits.push(QuickHit { rect: left, hover: Some(left), action: QuickAction::Toggle(t.id) });
                hits.push(QuickHit { rect: right, hover: Some(right), action: QuickAction::More(t.id) });
            }
        }
        TileKind::Open(chevron) => {
            if chevron {
                p.icon(t.glyph, RectF { x: btn.x - 9.0, ..btn }, 14.0, fg);
                p.icon(GLYPH_CHEVRON, RectF { x: btn.x + 13.0, ..btn }, 10.0, fg);
            } else {
                p.icon(t.glyph, btn, 14.0, fg);
            }
            hits.push(QuickHit { rect: btn, hover: Some(btn), action: QuickAction::More(t.id) });
        }
        TileKind::Switch => {
            p.icon(t.glyph, btn, 14.0, fg);
            if live {
                hits.push(QuickHit { rect: btn, hover: Some(btn), action: QuickAction::Toggle(t.id) });
            }
        }
    }
    let label = TextStyle { size: 11.0, color: if live { theme.text } else { fade(theme.subtext, 0x90) }, align: Align::Center, ..TextStyle::default() };
    p.text(&t.label, RectF { y: btn.y + btn.h + 2.0, h: TILE_LABEL_H - 2.0, ..cell }, &label);
}

impl QuickState {
    pub fn draw(&mut self, p: &mut Painter) {
        self.hits.clear();
        let (w, h) = self.size_dip();
        let area = RectF { x: PAD, y: PAD, w: w - 2.0 * PAD, h: h - 2.0 * PAD };
        match self.page {
            QuickPage::Main => self.draw_main(p, area),
            QuickPage::Detail(kind) => self.draw_detail(p, area, kind),
            QuickPage::Outputs => self.draw_outputs(p, area),
        }
        if let Some(rect) = self.hovered_rect() {
            p.round_rect(rect, 8.0, fade(p.theme.text, 0x24));
        }
    }

    fn draw_main(&mut self, p: &mut Painter, area: RectF) {
        let theme = p.theme.clone();
        let st = &self.state;
        // Device replies may enable a tile, but must not move it.
        let all = tiles(st);
        let n_pages = pages(all.len());
        let page = self.tile_page.min(n_pages - 1);
        let tile_w = (area.w - 2.0 * GAP) / 3.0;
        let mut y = area.y;
        for (i, t) in all.iter().skip(page * TILES_PER_PAGE).take(TILES_PER_PAGE).enumerate() {
            let cell = RectF { x: area.x + (i % 3) as f32 * (tile_w + GAP), y: y + (i / 3) as f32 * (TILE_CELL_H + GAP), w: tile_w, h: TILE_CELL_H };
            draw_tile(p, cell, t, &mut self.hits);
        }
        y += 2.0 * TILE_CELL_H + GAP;
        if n_pages > 1 {
            y += 4.0;
            let total_w = n_pages as f32 * PAGE_TARGET_W;
            let x0 = area.x + (area.w - total_w) / 2.0;
            for i in 0..n_pages {
                let hit = RectF { x: x0 + i as f32 * PAGE_TARGET_W, y, w: PAGE_TARGET_W, h: DOTS_H };
                let cx = hit.x + hit.w / 2.0;
                let cy = hit.y + hit.h / 2.0;
                if i == page {
                    p.round_rect(RectF { x: cx - 7.0, y: cy - 3.0, w: 14.0, h: 6.0 }, 3.0, theme.text);
                } else {
                    p.circle(cx, cy, 3.0, theme.subtext);
                }
                let hover = RectF { x: hit.x + 4.0, y: hit.y + 4.0, w: hit.w - 8.0, h: hit.h - 8.0 };
                self.hits.push(QuickHit { rect: hit, hover: Some(hover), action: QuickAction::Page(i) });
            }
            y += DOTS_H;
        }
        y += 10.0;

        {
            let row = RectF { x: area.x, y, w: area.w, h: SLIDER_ROW_H };
            let ico = RectF { x: row.x, y: row.y + (row.h - SLIDER_BTN) / 2.0, w: SLIDER_BTN, h: SLIDER_BTN };
            p.round_rect(ico, SLIDER_BTN / 2.0, fade(theme.text, 0x14));
            let fg = if st.brightness.is_some() { theme.text } else { fade(theme.subtext, 0x90) };
            p.icon(GLYPH_SUN, ico, 13.0, fg);
            let pct_w = 34.0;
            let track = RectF { x: ico.x + ico.w + 10.0, y: row.y + (row.h - 16.0) / 2.0, w: row.w - ico.w - 10.0 - pct_w - 6.0, h: 16.0 };
            let pt = TextStyle { size: 11.5, color: theme.subtext, align: Align::Right, mono: true, ..TextStyle::default() };
            let label = st.brightness.map(percent);
            if let Some(b) = st.brightness {
                p.slider(track, b, theme.accent);
                let grab = RectF { y: track.y - 6.0, h: track.h + 12.0, ..track };
                self.hits.push(QuickHit { rect: grab, hover: None, action: QuickAction::Slider(Slider::Brightness, track) });
            } else {
                let rail = RectF { y: track.y + track.h / 2.0 - 2.0, h: 4.0, ..track };
                p.round_rect(rail, 2.0, fade(theme.subtext, 0x40));
            }
            p.text(label.as_deref().unwrap_or("—"), RectF { x: row.x + row.w - pct_w, y: row.y, w: pct_w, h: row.h }, &pt);
            y += SLIDER_ROW_H + 6.0;
        }

        // Volume row
        {
            let row = RectF { x: area.x, y, w: area.w, h: SLIDER_ROW_H };
            let has = st.volume.is_some();
            let (level, muted) = st.volume.unwrap_or((0.0, false));
            let mute_btn = RectF { x: row.x, y: row.y + (row.h - SLIDER_BTN) / 2.0, w: SLIDER_BTN, h: SLIDER_BTN };
            let (bg, fg) = if muted { (fade(DANGER, 0x38), DANGER) } else { (fade(theme.text, 0x14), theme.text) };
            p.round_rect(mute_btn, SLIDER_BTN / 2.0, bg);
            p.icon(volume_glyph(level, muted), mute_btn, 13.0, fg);
            if has {
                self.hits.push(QuickHit { rect: mute_btn, hover: Some(mute_btn), action: QuickAction::SpeakerMute });
            }
            let out_btn_w = SLIDER_BTN + 4.0;
            let pct_w = 34.0;
            let track = RectF { x: mute_btn.x + mute_btn.w + 10.0, y: row.y + (row.h - 16.0) / 2.0, w: row.w - mute_btn.w - 10.0 - pct_w - 6.0 - out_btn_w, h: 16.0 };
            let col = if has && !muted { theme.accent } else { theme.subtext };
            p.slider(track, level, col);
            if has {
                let grab = RectF { y: track.y - 6.0, h: track.h + 12.0, ..track };
                self.hits.push(QuickHit { rect: grab, hover: None, action: QuickAction::Slider(Slider::Volume, track) });
            }
            let pt = TextStyle { size: 11.5, color: theme.subtext, align: Align::Right, mono: true, ..TextStyle::default() };
            let pct_x = row.x + row.w - out_btn_w - pct_w;
            let pct_label = has.then(|| percent(level));
            p.text(pct_label.as_deref().unwrap_or("—"), RectF { x: pct_x, y: row.y, w: pct_w, h: row.h }, &pt);
            let ob = RectF { x: row.x + row.w - SLIDER_BTN, y: row.y + (row.h - SLIDER_BTN) / 2.0, w: SLIDER_BTN, h: SLIDER_BTN };
            let has_outputs = !st.outputs.is_empty();
            p.round_rect(ob, SLIDER_BTN / 2.0, fade(theme.text, if has_outputs { 0x10 } else { 0x08 }));
            p.icon(GLYPH_CHEVRON, ob, 10.0, if has_outputs { theme.text } else { fade(theme.subtext, 0x90) });
            if has_outputs {
                self.hits.push(QuickHit { rect: ob, hover: Some(ob), action: QuickAction::ShowOutputs });
            }
            y += SLIDER_ROW_H + 12.0;
        }

        // Divider + Footer
        p.round_rect(RectF { x: area.x, y, w: area.w, h: 1.0 }, 0.5, fade(theme.subtext, 0x35));
        let foot = RectF { x: area.x, y: y + 7.0, w: area.w, h: FOOTER_H };
        let mut fx = foot.x;
        if let Some((pct, charging)) = st.battery {
            p.icon(battery_glyph(pct, charging), RectF { x: fx, y: foot.y, w: 22.0, h: foot.h }, 13.5, battery_color(charging, &theme));
            let bt = TextStyle { size: 12.0, weight: 600, color: theme.text, mono: true, ..TextStyle::default() };
            p.text(&format!("{pct}%"), RectF { x: fx + 24.0, y: foot.y, w: 46.0, h: foot.h }, &bt);
            fx += 74.0;
        }
        if let Some(err) = &st.error {
            let et = TextStyle { size: 11.0, color: DANGER, ..TextStyle::default() };
            p.text(err, RectF { x: fx, y: foot.y, w: foot.x + foot.w - fx - 34.0, h: foot.h }, &et);
        }
        let gear = RectF { x: foot.x + foot.w - 30.0, y: foot.y + (foot.h - 28.0) / 2.0, w: 28.0, h: 28.0 };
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
        p.text("Sound output", RectF { x: head.x + 38.0, w: head.w - 40.0, ..head }, &TextStyle { size: 14.0, weight: 700, color: theme.text, ..TextStyle::default() });

        let foot = RectF { y: area.y + area.h - DETAIL_FOOT_H, h: DETAIL_FOOT_H, ..area };
        let lr = RectF { x: foot.x + 2.0, w: 200.0, ..foot };
        p.text("More sound settings", lr, &TextStyle { size: 12.0, color: theme.text, ..TextStyle::default() });
        self.hits.push(QuickHit { rect: lr, hover: Some(lr), action: QuickAction::MoreSettings });

        let list = RectF { y: head.y + head.h + 8.0, h: foot.y - head.y - head.h - 14.0, ..area };
        if st.outputs.is_empty() {
            let et = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text("No output devices found", list, &et);
            return;
        }
        let total = st.outputs.len() as f32 * (OUTPUT_ROW_H + 4.0);
        self.scroll = self.scroll.clamp(0.0, (total - list.h).max(0.0));
        let first_hit = self.hits.len();
        p.push_clip(list);
        let mut y = list.y - self.scroll;
        for (i, o) in st.outputs.iter().enumerate() {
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
                    p.icon(GLYPH_CHECK, RectF { x: row.x + row.w - 28.0, w: 24.0, ..row }, 11.0, theme.accent);
                }
                self.hits.push(QuickHit { rect: row, hover: Some(row), action: QuickAction::PickOutput(i) });
            }
            y += OUTPUT_ROW_H + 4.0;
        }
        p.pop_clip();
        self.clip_list_hits(first_hit, list);
    }
}
