//! Drawing the Start menu: its search box, the recent tiles, the list of
//! apps or results, the foot and the power choices.

use super::*;

pub(super) fn scroll_thumb(view: f32, content: f32, scroll: f32) -> Option<(f32, f32)> {
    let track = (view - 6.0).max(0.0);
    if track < 24.0 || content <= view {
        return None;
    }
    let h = (track * view / content).clamp(24.0, track);
    Some((3.0 + (track - h) * (scroll / (content - view)).clamp(0.0, 1.0), h))
}

fn draw_tile(p: &mut Painter, r: RectF, f: &Found, icon: Option<&ID2D1Bitmap1>, failed: bool, theme: &Theme) {
    let i = RectF { x: r.x + (r.w - ICON) / 2.0, y: r.y + 8.0, w: ICON, h: ICON };
    match icon {
        Some(b) => p.scaled_image(b, i),
        None => p.icon(GLYPH_APP, i, 20.0, theme.subtext),
    }
    let name = if failed { "Couldn't open" } else { f.name.as_str() };
    let st = TextStyle { size: 11.5, color: theme.text, align: Align::Center, ..TextStyle::default() };
    p.text(name, RectF { x: r.x + 6.0, y: r.y + 44.0, w: r.w - 12.0, h: 20.0 }, &st);
}

impl StartMenu {
    pub fn draw(&mut self, p: &mut Painter, cat: &mut Catalog) {
        self.hits.clear();
        let theme = p.theme.clone();
        self.draw_header(p, cat, &theme);
        self.draw_box(p, &theme);
        self.draw_list(p, cat, &theme);
        self.draw_foot(p, &theme);
        self.draw_power(p, &theme);
    }

    fn draw_header(&mut self, p: &mut Painter, cat: &Catalog, theme: &Theme) {
        let head = RectF { x: PAD + 2.0, y: PAD - 3.0, w: WIDTH - 2.0 * PAD, h: 26.0 };
        let title = TextStyle { size: 18.0, weight: 600, color: theme.text, ..TextStyle::default() };
        p.text(tr("Start"), RectF { w: head.w - 125.0, ..head }, &title);
        if !cat.apps.is_empty() && (self.typed() || !cat.recent_apps().is_empty()) {
            let st = TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
            let label = tr("All apps");
            let w = (p.text_width(label, &st).ceil() + 18.0).clamp(64.0, 120.0);
            let r = RectF { x: WIDTH - PAD - w, w, ..head };
            p.round_rect(r, 8.0, fade(theme.text, 0x16));
            p.text(label, r, &st);
            self.hits.push(StartHit { rect: r, hover: Some(r), action: StartAction::AllApps });
        }
    }

    fn draw_box(&mut self, p: &mut Painter, theme: &Theme) {
        let r = RectF { x: PAD, y: PAD + HEAD_TOP, w: WIDTH - 2.0 * PAD, h: BOX_H };
        p.round_rect(r, 10.0, fade(theme.text, if self.field.active() { 0x20 } else { 0x15 }));
        if self.field.active() {
            p.round_rect(RectF { x: r.x + 10.0, y: r.y + r.h - 2.0, w: r.w - 20.0, h: 1.5 }, 0.75, theme.accent);
        }
        p.icon(GLYPH_SEARCH, RectF { x: r.x + 8.0, w: 30.0, ..r }, 14.0, theme.subtext);
        let text = RectF { x: r.x + 42.0, w: r.w - 56.0, ..r };
        if self.field.text.is_empty() {
            p.text(HINT, text, &TextStyle { size: 14.0, color: theme.subtext, ..TextStyle::default() });
        }
        self.field.draw(p, text, "", 14.0);
        self.hits.push(StartHit { rect: r, hover: None, action: StartAction::Focus });
    }

    fn draw_list(&mut self, p: &mut Painter, cat: &mut Catalog, theme: &Theme) {
        let list = self.list_rect();
        let recent = cat.recent_apps();
        let laid = self.lay(recent.len(), cat);
        self.scroll = self.scroll.clamp(0.0, (laid.height() - list.h).max(0.0));
        let scroll = self.scroll;
        p.round_rect(RectF { x: PAD, y: list.y - 2.0, w: WIDTH - 2.0 * PAD, h: 1.0 }, 0.5, fade(theme.text, 0x25));
        let shows = |r: &RectF| r.y + r.h > list.y && r.y < list.y + list.h;
        p.push_clip(list);
        for (y, line) in &laid.lines {
            let r = RectF { x: list.x + INDENT, y: list.y + y - scroll, w: list.w - 2.0 * INDENT, h: line.height() };
            if !shows(&r) {
                continue;
            }
            match line {
                Line::Head(t) => {
                    let head = RectF { y: r.y + 4.0, h: r.h - 4.0, ..r };
                    p.text(t, head, &TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() });
                    if *t == RECENT_HEAD {
                        // As in the Search tab: what was opened can be forgotten.
                        let st = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
                        let w = p.text_width(CLEAR, &st).ceil() + 16.0;
                        let b = RectF { x: head.x + head.w + 8.0 - w, y: head.y + (head.h - 24.0) / 2.0, w, h: 24.0 };
                        p.text(CLEAR, b, &st);
                        let hit = clip(b, list);
                        self.hits.push(StartHit { rect: hit, hover: Some(hit), action: StartAction::ClearRecent });
                    }
                }
                Line::Letter(c) => p.text(&c.to_string(), r, &TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() }),
                Line::Note(t) => p.text(t, r, &TextStyle { size: 12.5, color: theme.subtext, ..TextStyle::default() }),
                Line::Tiles(_) | Line::App(_) | Line::Found(_) => {}
            }
        }
        let typed = self.typed();
        for (k, (place, _)) in laid.items.iter().enumerate() {
            let r = RectF { x: list.x + place.x, y: list.y + place.y - scroll, ..*place };
            if !shows(&r) {
                continue;
            }
            let found = match k {
                _ if typed => self.found.get(k).cloned(),
                _ if k < laid.tiles => recent.get(k).cloned(),
                _ => cat.apps.get(k - laid.tiles).map(app_found),
            };
            let Some(f) = found else { continue };
            let here = self.sel == Some(k);
            let tile = k < laid.tiles;
            if tile || here {
                let back = if tile { RectF { x: r.x + 2.0, y: r.y + 3.0, w: r.w - 4.0, h: r.h - 6.0 } } else { r };
                p.round_rect(back, 8.0, fade(theme.text, if here { 0x25 } else { 0x0D }));
            }
            if here {
                p.round_rect(RectF { x: r.x + 3.0, y: r.y + (r.h - 14.0) / 2.0, w: 2.0, h: 14.0 }, 1.0, theme.accent);
            }
            let icon = cat.icon(&f.target);
            if k < laid.tiles {
                draw_tile(p, r, &f, icon.as_ref(), here && self.failed, theme);
            } else {
                draw_row(p, r, &f, icon.as_ref(), typed, here && self.failed, theme);
            }
            let hit = clip(r, list);
            self.hits.push(StartHit { rect: hit, hover: Some(hit), action: StartAction::Open(f) });
        }
        p.pop_clip();
        if let Some((y, h)) = scroll_thumb(list.h, laid.height(), scroll) {
            p.round_rect(RectF { x: WIDTH - 7.0, y: list.y + y, w: 2.5, h }, 1.25, fade(theme.text, 0x66));
        }
    }

    fn power_button(&self) -> RectF {
        let y = self.height - FOOT_H + (FOOT_H - BUTTON_H) / 2.0;
        RectF { x: WIDTH - PAD + 6.0 - BUTTON_H, y, w: BUTTON_H, h: BUTTON_H }
    }

    fn draw_foot(&mut self, p: &mut Painter, theme: &Theme) {
        let top = self.height - FOOT_H;
        p.round_rect(RectF { x: PAD, y: top, w: WIDTH - 2.0 * PAD, h: 1.0 }, 0.5, fade(theme.subtext, 0x30));
        let y = top + (FOOT_H - BUTTON_H) / 2.0;
        let st = TextStyle { size: 12.5, color: theme.text, ..TextStyle::default() };
        let mut x = PAD - 6.0;
        for (glyph, label, action) in [(GLYPH_SETTINGS, tr("Settings"), StartAction::Settings), (GLYPH_FOLDER, tr("File Explorer"), StartAction::Explorer)] {
            let b = RectF { x, y, w: (38.0 + p.text_width(label, &st).ceil() + 14.0).min(155.0), h: BUTTON_H };
            p.icon(glyph, RectF { x: b.x + 10.0, w: 20.0, ..b }, 14.0, theme.text);
            p.text(label, RectF { x: b.x + 38.0, w: b.w - 42.0, ..b }, &st);
            self.hits.push(StartHit { rect: b, hover: Some(b), action });
            x += b.w + 4.0;
        }
        let b = self.power_button();
        p.round_rect(b, 8.0, fade(theme.text, if self.power.is_some() { 0x28 } else { 0x15 }));
        p.icon(GLYPH_POWER, b, 15.0, theme.text);
        self.hits.push(StartHit { rect: b, hover: Some(b), action: StartAction::Power });
    }

    /// The power choices over the rest, when they show. Their highlight is
    /// drawn here: the pointer's would be under them.
    fn draw_power(&mut self, p: &mut Painter, theme: &Theme) {
        let Some((choices, picked)) = self.power.clone() else { return };
        self.hits.push(StartHit { rect: RectF { x: 0.0, y: 0.0, w: WIDTH, h: self.height }, hover: None, action: StartAction::Dismiss });
        let (rows, seps, h) = power_layout(&choices);
        let b = self.power_button();
        let panel = RectF { x: b.x + b.w - POWER_W, y: b.y - 6.0 - h, w: POWER_W, h };
        p.round_rect(RectF { x: panel.x - 1.0, y: panel.y - 1.0, w: panel.w + 2.0, h: panel.h + 2.0 }, 11.0, fade(theme.text, 0x26));
        p.round_rect(panel, 10.0, solid(theme));
        for s in seps {
            p.round_rect(RectF { x: panel.x + 12.0, y: panel.y + s - 0.5, w: panel.w - 24.0, h: 1.0 }, 0.5, fade(theme.subtext, 0x38));
        }
        let st = TextStyle { size: 13.0, color: theme.text, ..TextStyle::default() };
        for (k, (row, c)) in rows.iter().zip(&choices).enumerate() {
            let r = RectF { x: panel.x + row.x, y: panel.y + row.y, ..*row };
            if picked == Some(k) {
                p.round_rect(r, 8.0, fade(theme.text, 0x1C));
            }
            p.icon(c.glyph(), RectF { x: r.x + 8.0, w: 22.0, ..r }, 14.0, theme.text);
            p.text(c.label(), RectF { x: r.x + 38.0, w: r.w - 44.0, ..r }, &st);
            self.hits.push(StartHit { rect: r, hover: None, action: StartAction::Do(*c) });
        }
    }
}
