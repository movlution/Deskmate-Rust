//! Drawing the Start menu: its search box, the recent tiles, the list of
//! apps or results, the foot and the power choices. In the casino the tiles
//! are cards held in a loose hand, the marks are gold and power is a coin.

use super::*;
use super::hand::{self, HandSet};
use crate::taskbar::gold::{CARD_BACK, CARD_FACE, CARD_GOLD, COIN_TEXT, GOLD, GOLD_LIGHT, SUIT_BLACK, SUIT_RED};

/// The suits the cards take in turn: the sign, and whether it is red.
const SUITS: [(&str, bool); 4] = [("\u{2660}", false), ("\u{2665}", true), ("\u{2666}", true), ("\u{2663}", false)];
/// The table under the casino's menu, on dark glass and on light.
const FELT_DARK: Rgba = Rgba(0x13, 0x3A, 0x2B, 0xF0);
const FELT_LIGHT: Rgba = Rgba(0xCF, 0xE3, 0xD3, 0xF2);
const EMPTY_HAND: &str = k!("No cards to deal");
const PINS_INSTEAD: &str = k!("No recent apps yet \u{00B7} dealing your pinned apps");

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

/// An app as a playing card standing at `pose`: its face, a suit in two
/// corners, its picture and name. The picked one is edged in gold.
fn draw_card(p: &mut Painter, pose: hand::Pose, k: usize, f: &Found, icon: Option<&ID2D1Bitmap1>, here: bool, failed: bool) {
    let card = RectF { x: pose.cx - hand::CARD_W / 2.0, y: pose.cy - hand::CARD_H / 2.0, w: hand::CARD_W, h: hand::CARD_H };
    let a = |c: Rgba| Rgba(c.0, c.1, c.2, (f32::from(c.3) * pose.alpha) as u8);
    let (suit, red) = SUITS[k % SUITS.len()];
    p.rotated(pose.cx, pose.cy, pose.angle, |p| {
        p.round_rect(RectF { y: card.y + 3.0, ..card }, 8.0, a(Rgba(0, 0, 0, if here { 0x60 } else { 0x40 })));
        p.round_rect(card, 8.0, a(CARD_FACE));
        p.round_rect_stroke(card, 8.0, if here { 2.0 } else { 1.0 }, a(if here { GOLD } else { Rgba(0, 0, 0, 0x26) }));
        let pip = TextStyle { size: 11.0, color: a(if red { SUIT_RED } else { SUIT_BLACK }), align: Align::Center, ..TextStyle::default() };
        p.text(suit, RectF { x: card.x + 3.0, y: card.y + 3.0, w: 13.0, h: 14.0 }, &pip);
        p.rotated(card.x + card.w - 9.5, card.y + card.h - 10.0, 180.0, |p| p.text(suit, RectF { x: card.x + card.w - 16.0, y: card.y + card.h - 17.0, w: 13.0, h: 14.0 }, &pip));
        let i = RectF { x: pose.cx - 15.0, y: card.y + 17.0, w: 30.0, h: 30.0 };
        match icon {
            Some(b) => p.faded_image(b, i, pose.alpha),
            None => p.icon(GLYPH_APP, i, 18.0, a(SUIT_BLACK)),
        }
        let name = if failed { "Couldn't open" } else { f.name.as_str() };
        let st = TextStyle { size: 10.5, weight: 500, color: a(if failed { SUIT_RED } else { SUIT_BLACK }), align: Align::Center, ..TextStyle::default() };
        p.text(name, RectF { x: card.x + 5.0, y: card.y + 52.0, w: card.w - 10.0, h: 16.0 }, &st);
    });
}

/// The deck the hand is dealt from: three backs, a little apart.
fn draw_deck(p: &mut Painter, r: RectF) {
    for k in (0..3).rev() {
        let o = k as f32 * 2.0;
        let back = RectF { x: r.x + o, y: r.y + o, ..r };
        p.round_rect(RectF { y: back.y + 2.0, ..back }, 6.0, Rgba(0, 0, 0, 0x40));
        p.round_rect(back, 6.0, CARD_BACK);
        p.round_rect_stroke(back, 6.0, 2.0, CARD_GOLD);
    }
    let d = 13.0;
    let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    p.rotated(cx, cy, 45.0, |p| p.round_rect(RectF { x: cx - d / 2.0, y: cy - d / 2.0, w: d, h: d }, 2.0, CARD_GOLD));
}

/// Power as a gold coin, brighter while its choices show.
fn draw_coin(p: &mut Painter, b: RectF, open: bool) {
    let (cx, cy, r) = (b.x + b.w / 2.0, b.y + b.h / 2.0, b.h / 2.0 - 2.0);
    p.circle(cx, cy + 1.5, r, Rgba(0, 0, 0, 0x40));
    p.circle(cx, cy, r, GOLD);
    p.circle(cx, cy, r - 3.0, if open { GOLD_LIGHT } else { Rgba(0xEE, 0xC6, 0x62, 0xFF) });
    p.icon(GLYPH_POWER, b, 14.0, COIN_TEXT);
}

impl StartMenu {
    /// What marks the selection and the focus: gold in the casino.
    fn mark(&self, theme: &Theme) -> Rgba {
        if self.casino { gold::on_glass(theme) } else { theme.accent }
    }

    /// A dividing line: gold in the casino.
    fn rule(&self, theme: &Theme, a: u8) -> Rgba {
        if self.casino { fade(gold::on_glass(theme), a + 0x10) } else { fade(theme.subtext, a) }
    }

    pub fn draw(&mut self, p: &mut Painter, cat: &mut Catalog) {
        self.hits.clear();
        let theme = p.theme.clone();
        if self.casino {
            // The table: green felt in a thin gold edge.
            let all = RectF { x: 0.0, y: 0.0, w: WIDTH, h: self.height };
            p.round_rect(all, 12.0, if gold::light_text(&theme) { FELT_DARK } else { FELT_LIGHT });
            p.round_rect_stroke(all, 12.0, 1.0, fade(CARD_GOLD, 0xB0));
        }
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
        if self.casino {
            let x = head.x + p.text_width(tr("Start"), &title).ceil() + 10.0;
            let st = TextStyle { size: 12.0, color: gold::on_glass(theme), ..TextStyle::default() };
            p.text("\u{2660} \u{2665} \u{2666} \u{2663}", RectF { x, w: 70.0, ..head }, &st);
        }
        if !cat.apps.is_empty() && (self.typed() || self.casino || !cat.recent_apps().is_empty()) {
            let st = TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
            let label = tr("All apps");
            let w = (p.text_width(label, &st).ceil() + 18.0).clamp(64.0, 120.0);
            let r = RectF { x: WIDTH - PAD - w, w, ..head };
            p.round_rect(r, 8.0, fade(theme.text, 0x16));
            if self.casino {
                p.round_rect_stroke(r, 8.0, 1.0, fade(gold::on_glass(theme), 0x99));
            }
            p.text(label, r, &st);
            self.hits.push(StartHit { rect: r, hover: Some(r), action: StartAction::AllApps });
        }
    }

    fn draw_box(&mut self, p: &mut Painter, theme: &Theme) {
        let r = RectF { x: PAD, y: PAD + HEAD_TOP, w: WIDTH - 2.0 * PAD, h: BOX_H };
        p.round_rect(r, 10.0, fade(theme.text, if self.field.active() { 0x20 } else { 0x15 }));
        if self.field.active() {
            p.round_rect(RectF { x: r.x + 10.0, y: r.y + r.h - 2.0, w: r.w - 20.0, h: 1.5 }, 0.75, self.mark(theme));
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
        let recent = self.tiles(cat);
        let laid = self.lay(recent.len(), cat);
        self.scroll = self.scroll.clamp(0.0, (laid.height() - list.h).max(0.0));
        let scroll = self.scroll;
        let line = if self.casino { self.rule(theme, 0x30) } else { fade(theme.text, 0x25) };
        p.round_rect(RectF { x: PAD, y: list.y - 2.0, w: WIDTH - 2.0 * PAD, h: 1.0 }, 0.5, line);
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
                Line::Letter(c) => {
                    let color = if self.casino { gold::on_glass(theme) } else { theme.text };
                    p.text(&c.to_string(), r, &TextStyle { size: 13.0, weight: 600, color, ..TextStyle::default() })
                }
                Line::Note(t) => p.text(t, r, &TextStyle { size: 12.5, color: theme.subtext, ..TextStyle::default() }),
                Line::Tiles(_) | Line::Hand | Line::App(_) | Line::Found(_) => {}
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
            if tile && self.casino {
                // The hand is drawn as a whole, below.
                continue;
            }
            if tile || here {
                let back = if tile { RectF { x: r.x + 2.0, y: r.y + 3.0, w: r.w - 4.0, h: r.h - 6.0 } } else { r };
                p.round_rect(back, 8.0, fade(theme.text, if here { 0x25 } else { 0x0D }));
            }
            if here && self.casino && !tile {
                // A chip beside the selected row.
                p.circle(r.x + 5.0, r.y + r.h / 2.0, 3.5, self.mark(theme));
            } else if here {
                p.round_rect(RectF { x: r.x + 3.0, y: r.y + (r.h - 14.0) / 2.0, w: 2.0, h: 14.0 }, 1.0, theme.accent);
            }
            let icon = cat.icon(&f.target);
            if tile {
                draw_tile(p, r, &f, icon.as_ref(), here && self.failed, theme);
            } else {
                draw_row(p, r, &f, icon.as_ref(), typed, here && self.failed, theme);
            }
            let hit = clip(r, list);
            self.hits.push(StartHit { rect: hit, hover: Some(hit), action: StartAction::Open(f) });
        }
        self.hand_rect = None;
        if self.casino
            && !typed
            && let Some((y, _)) = laid.lines.iter().find(|(_, l)| *l == Line::Hand)
        {
            let r = RectF { x: list.x + INDENT, y: list.y + y - scroll, w: list.w - 2.0 * INDENT, h: HAND_H };
            if shows(&r) {
                self.draw_hand(p, cat, r, list, theme, &recent);
            }
        }
        p.pop_clip();
        if let Some((y, h)) = scroll_thumb(list.h, laid.height(), scroll) {
            let thumb = if self.casino { fade(gold::on_glass(theme), 0x99) } else { fade(theme.text, 0x66) };
            p.round_rect(RectF { x: WIDTH - 7.0, y: list.y + y, w: 2.5, h }, 1.25, thumb);
        }
    }

    /// The casino's hand at `r`: the sets to choose from, the deck, and the
    /// cards, dealt or on their way. The list clips it to `list`.
    fn draw_hand(&mut self, p: &mut Painter, cat: &mut Catalog, r: RectF, list: RectF, theme: &Theme, cards: &[Found]) {
        self.hand_rect = Some(clip(r, list));
        self.card_hits.clear();
        let n = cards.len();
        let fell = hand::hand_apps(self.hand_set, cat.recent_apps(), &self.pins, &cat.apps).1;
        let gold = gold::on_glass(theme);
        let mut x = r.x;
        for set in HandSet::EVERY {
            let on = set == self.hand_set;
            let st = TextStyle { size: 12.0, weight: 600, color: if on { gold } else { theme.text }, align: Align::Center, ..TextStyle::default() };
            let label = tr(set.label());
            let b = RectF { x, y: r.y, w: p.text_width(label, &st).ceil() + 24.0, h: hand::CHIPS_H };
            p.round_rect(b, b.h / 2.0, if on { fade(gold, 0x30) } else { fade(theme.text, 0x10) });
            p.round_rect_stroke(b, b.h / 2.0, 1.0, if on { gold } else { fade(gold, 0x60) });
            p.text(label, b, &st);
            let hit = clip(b, list);
            self.hits.push(StartHit { rect: hit, hover: Some(hit), action: StartAction::Hand(set) });
            x += b.w + 6.0;
        }
        let right = RectF { x: r.x + r.w - 90.0, y: r.y, w: 90.0, h: hand::CHIPS_H };
        if self.hand_set == HandSet::Recent && !fell && n > 0 {
            // As in the Search tab: what was opened can be forgotten.
            let st = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            let w = p.text_width(CLEAR, &st).ceil() + 16.0;
            let b = RectF { x: right.x + right.w - w, w, ..right };
            p.text(CLEAR, b, &st);
            let hit = clip(b, list);
            self.hits.push(StartHit { rect: hit, hover: Some(hit), action: StartAction::ClearRecent });
        } else {
            let st = TextStyle { size: 11.5, color: gold, align: Align::Right, ..TextStyle::default() };
            let count = if n == 1 { tr("1 card").to_string() } else { trf("{} cards", &[&n]) };
            p.text(&count, right, &st);
        }
        let deck = hand::deck_rect(r.w);
        draw_deck(p, RectF { x: r.x + deck.x, y: r.y + deck.y, ..deck });
        let note = match () {
            _ if n == 0 => Some(EMPTY_HAND),
            _ if fell => Some(PINS_INSTEAD),
            _ => None,
        };
        if let Some(t) = note {
            let st = TextStyle { size: 11.5, color: if n == 0 { theme.subtext } else { gold }, align: Align::Center, ..TextStyle::default() };
            p.text(tr(t), RectF { x: r.x, y: r.y + r.h - 20.0, w: r.w, h: 16.0 }, &st);
        }
        // The fan turns to keep the picked card in it.
        let (now, moving) = (self.now, self.moving);
        let since = move |t: u64| now.saturating_sub(t) as f32;
        let picked = self.sel.filter(|s| *s < n);
        let target = hand::fan_centre(picked.unwrap_or(self.hand_focus), n);
        let now_centre = move |turn: (f32, f32, u64)| if moving { hand::turned(turn.0, turn.1, since(turn.2)) } else { turn.1 };
        if target != self.turn.1 {
            self.turn = (now_centre(self.turn), target, self.now);
        }
        let centre = now_centre(self.turn);
        // Dealing: the old set goes back to the deck first.
        let dealing = self.dealt_at.map(since);
        let back = hand::back_ms(self.going.len());
        if let Some(ms) = dealing
            && ms >= back + hand::deal_ms(n)
        {
            (self.dealt_at, self.going) = (None, Vec::new());
        }
        let dealing = self.dealt_at.map(since);
        let to_deck = hand::deck_pose(r.w);
        let at = |pose: hand::Pose| hand::Pose { cx: pose.cx + r.x, cy: pose.cy + r.y, ..pose };
        if let Some(ms) = dealing {
            let m = self.going.len();
            let going: Vec<(usize, Found)> = self.going.iter().cloned().enumerate().collect();
            for (j, f) in going {
                let k = hand::back_progress(j, m, ms);
                let from = hand::fan_pose(j, self.going_centre, r.w, false);
                if k >= 1.0 || from.alpha <= 0.0 {
                    continue;
                }
                let icon = cat.icon(&f.target);
                draw_card(p, at(hand::between(from, to_deck, k)), j, &f, icon.as_ref(), false, false);
            }
        }
        let lifted = self.hover_card.filter(|h| *h < n).or(picked);
        let first = (centre - 4.0).floor().max(0.0) as usize;
        let mut order: Vec<usize> = (first..n.min(centre.ceil() as usize + 5)).collect();
        // Far cards first, so the middle lies on top; the lifted one last.
        order.sort_by(|a, b| {
            let far = |i: usize| ((i as f32 - centre).abs() * 100.0) as i32;
            (Some(*a) == lifted).cmp(&(Some(*b) == lifted)).then(far(*b).cmp(&far(*a)))
        });
        for i in order {
            let rest = hand::fan_pose(i, centre, r.w, Some(i) == lifted);
            if rest.alpha <= 0.0 {
                continue;
            }
            let k = dealing.map_or(1.0, |ms| hand::deal_progress(i - first, ms - back));
            if k <= 0.0 {
                continue;
            }
            let pose = at(if k < 1.0 { hand::between(to_deck, rest, k) } else { rest });
            let here = picked == Some(i);
            let icon = cat.icon(&cards[i].target);
            draw_card(p, pose, i, &cards[i], icon.as_ref(), here, here && self.failed);
            if pose.alpha > 0.3 {
                let card = RectF { x: pose.cx - hand::CARD_W / 2.0, y: pose.cy - hand::CARD_H / 2.0, w: hand::CARD_W, h: hand::CARD_H };
                let hit = clip(card, list);
                self.hits.push(StartHit { rect: hit, hover: None, action: StartAction::Open(cards[i].clone()) });
                self.card_hits.push((hit, i));
            }
        }
    }

    fn power_button(&self) -> RectF {
        let y = self.height - FOOT_H + (FOOT_H - BUTTON_H) / 2.0;
        RectF { x: WIDTH - PAD + 6.0 - BUTTON_H, y, w: BUTTON_H, h: BUTTON_H }
    }

    fn draw_foot(&mut self, p: &mut Painter, theme: &Theme) {
        let top = self.height - FOOT_H;
        p.round_rect(RectF { x: PAD, y: top, w: WIDTH - 2.0 * PAD, h: 1.0 }, 0.5, self.rule(theme, 0x30));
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
        if self.casino {
            draw_coin(p, b, self.power.is_some());
        } else {
            p.round_rect(b, 8.0, fade(theme.text, if self.power.is_some() { 0x28 } else { 0x15 }));
            p.icon(GLYPH_POWER, b, 15.0, theme.text);
        }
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
        let edge = if self.casino { fade(gold::on_glass(theme), 0x88) } else { fade(theme.text, 0x26) };
        p.round_rect(RectF { x: panel.x - 1.0, y: panel.y - 1.0, w: panel.w + 2.0, h: panel.h + 2.0 }, 11.0, edge);
        p.round_rect(panel, 10.0, solid(theme));
        for s in seps {
            p.round_rect(RectF { x: panel.x + 12.0, y: panel.y + s - 0.5, w: panel.w - 24.0, h: 1.0 }, 0.5, self.rule(theme, 0x38));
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
