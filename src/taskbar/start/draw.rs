//! Drawing the Start menu: its search box, the recent tiles, the list of
//! apps or results, the foot and the power choices. In the casino the tiles
//! are a row of playing cards, the marks are gold and power is a coin.

use super::*;
use super::hand::{self, HandSet};
use crate::taskbar::gold::{CARD_FACE, CARD_GOLD, COIN_TEXT, GOLD, GOLD_LIGHT, SUIT_BLACK, SUIT_RED};
pub(super) use crate::ui::scroll::{THUMB_W, thumb as scroll_thumb};

/// The suits the cards take in turn: the sign, and whether it is red.
const SUITS: [(&str, bool); 4] = [("\u{2660}", false), ("\u{2665}", true), ("\u{2666}", true), ("\u{2663}", false)];
/// The table under the casino's menu, on dark glass and on light.
const FELT_DARK: Rgba = Rgba(0x13, 0x3A, 0x2B, 0xF0);
const FELT_LIGHT: Rgba = Rgba(0xCF, 0xE3, 0xD3, 0xF2);
const ACE_NAVY: Rgba = Rgba(0x17, 0x1A, 0x29, 0xE8);
const ACE_CHERRY: Rgba = Rgba(0x85, 0x37, 0x4B, 0xFF);
const ACE_INDIGO: Rgba = Rgba(0x43, 0x52, 0x78, 0xFF);
const ACE_GOLD: Rgba = Rgba(0xD2, 0xAB, 0x6A, 0xFF);
const ACE_PAPER: Rgba = Rgba(0xF4, 0xE8, 0xCC, 0xFF);
const ACE_INK: Rgba = Rgba(0x24, 0x30, 0x4A, 0xFF);
const EMPTY_HAND: &str = k!("No cards to deal");

/// Keep the outline and corner stamps inside the *clipped* hit. A thin
/// visible sliver may keep the outline but not the larger check mark.
fn press_geometry(r: RectF) -> Option<(RectF, Option<[RectF; 2]>)> {
    if r.w < 8.0 || r.h < 8.0 { return None; }
    let edge = RectF { x: r.x + 1.0, y: r.y + 1.0, w: r.w - 2.0, h: r.h - 2.0 };
    let stamp = (r.w >= 12.0 && r.h >= 10.0).then(|| {
        let x = edge.x + edge.w - 6.0;
        let y = edge.y + edge.h - 5.0;
        [RectF { x: x - 4.0, y, w: 5.0, h: 2.0 }, RectF { x: x - 1.0, y: y - 3.0, w: 2.0, h: 3.0 }]
    });
    Some((edge, stamp))
}

/// A printed outline rather than a flash. Keep the cue on its target.
fn press_print(p: &mut Painter, r: RectF) {
    let Some((edge, stamp)) = press_geometry(r) else { return };
    p.round_rect_stroke(edge, 4.0, 1.5, ACE_GOLD);
    for tick in stamp.into_iter().flatten() { p.round_rect(tick, 0.0, ACE_GOLD); }
}

#[cfg(test)]
#[test]
fn arcade_press_geometry_keeps_corner_ink_inside_every_clipped_hit() {
    // Include sub-DIP clip edges and exact threshold sizes.
    for wi in 0..=40 {
        for hi in 0..=40 {
            let hit=RectF{x:0.25,y:7.75,w:wi as f32*0.5,h:hi as f32*0.5};
            if let Some((edge, stamp))=press_geometry(hit) {
                let inside=|r:RectF| r.w>0.0 && r.h>0.0 && r.x>=hit.x && r.y>=hit.y
                    && r.x+r.w<=hit.x+hit.w && r.y+r.h<=hit.y+hit.h;
                assert!(inside(edge),"{hit:?} outline {edge:?}");
                assert_eq!(stamp.is_some(),hit.w>=12.0 && hit.h>=10.0);
                for tick in stamp.into_iter().flatten() { assert!(inside(tick),"{hit:?} stamp {tick:?}"); }
            } else { assert!(hit.w<8.0 || hit.h<8.0); }
        }
    }
}

/// The back of Start's original printed cards: fixed-cost ink stamps and
/// stepped lozenge. No individual bitmap allocation or borrowed game art.
fn ace_back(p: &mut Painter, r: RectF, k: usize) {
    let inset = RectF { x: r.x + 3.0, y: r.y + 3.0, w: r.w - 6.0, h: r.h - 6.0 };
    let ink = if k % 2 == 0 { ACE_INDIGO } else { ACE_CHERRY };
    p.round_rect(r, 3.0, ACE_GOLD);
    p.round_rect(inset, 1.0, ACE_INK);
    let unit = 8.0;
    let (x0, y0) = (r.x + (r.w - 5.0*unit)*0.5, r.y + (r.h - 7.0*unit)*0.5);
    for j in 0..7 {
        for i in 0..5 {
            if (i+j)%2 == 0 {
                p.round_rect(RectF { x: x0+i as f32*unit, y: y0+j as f32*unit, w: unit, h: unit }, 0.0, fade(ink, 0xC0));
            }
        }
    }
    let (x,y) = (r.x+r.w/2.0, r.y+r.h/2.0);
    let u = 3.0;
    for (dy, dx) in [(0., 3.),(1.,2.),(2.,1.),(3.,0.)] {
        for sign in [-1., 1.] {
            let yy = y + dy*u*sign;
            let xx = dx*u;
            p.round_rect(RectF { x: x-xx-u*0.5, y: yy-u*0.5, w: u, h: u }, 0.0, ACE_GOLD);
            p.round_rect(RectF { x: x+xx-u*0.5, y: yy-u*0.5, w: u, h: u }, 0.0, ACE_GOLD);
        }
    }
    p.round_rect(RectF { x: x-u*0.5, y: y-u*0.5, w: u, h: u }, 0.0, ACE_PAPER);
}
const PINS_INSTEAD: &str = k!("No recent apps yet \u{00B7} dealing your pinned apps");
const OPEN_HINT: &str = k!("Enter to open");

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

/// An app as an upright playing card in `card`, turned `turn` of the way
/// face up (1 is flat): its face, a suit in two corners, its picture and
/// name. The picked one is edged in gold.
fn draw_card(p: &mut Painter, card: RectF, turn: f32, k: usize, f: &Found, icon: Option<&ID2D1Bitmap1>, here: bool, failed: bool, arcade: bool, revealing: bool) {
    let (suit, red) = SUITS[k % SUITS.len()];
    let cx = card.x + card.w / 2.0;
    let width = if arcade { hand::arcade_width(turn) } else { turn };
    p.squeezed(cx, width, |p| {
        if arcade && turn <= 0.5 {
            ace_back(p, card, k);
            return;
        }
        p.round_rect(RectF { y: card.y + if here { 4.0 } else { 3.0 }, ..card }, 8.0, Rgba(0, 0, 0, if here { 0x58 } else { 0x48 }));
        p.round_rect(card, if arcade { 3.0 } else { 8.0 }, if arcade { ACE_PAPER } else { CARD_FACE });
        p.round_rect_stroke(card, if arcade { 3.0 } else { 8.0 }, if here { 2.0 } else { 1.0 },
            if arcade { if here { ACE_CHERRY } else { ACE_GOLD } } else if here { GOLD } else { Rgba(0, 0, 0, 0x26) });
        if arcade {
            let alpha = if here { 0xFF } else if revealing { (hand::arcade_reveal(turn) * 0xA0 as f32) as u8 } else { 0 };
            if alpha > 0 {
                let y = card.y + card.h - 5.0;
                let x = cx - 5.0;
                p.round_rect(RectF { x, y, w: 10.0, h: 2.0 }, 0.0, fade(ACE_CHERRY, alpha));
                p.round_rect(RectF { x: x-3.0, y, w: 2.0, h: 2.0 }, 0.0, fade(ACE_GOLD, alpha));
                p.round_rect(RectF { x: x+11.0, y, w: 2.0, h: 2.0 }, 0.0, fade(ACE_GOLD, alpha));
            }
        }
        let pip = TextStyle { size: 11.0, color: if arcade { if red { ACE_CHERRY } else { ACE_INK } } else if red { SUIT_RED } else { SUIT_BLACK }, align: Align::Center, ..TextStyle::default() };
        p.text(suit, RectF { x: card.x + 3.0, y: card.y + 3.0, w: 13.0, h: 14.0 }, &pip);
        p.rotated(card.x + card.w - 9.5, card.y + card.h - 10.0, 180.0, |p| p.text(suit, RectF { x: card.x + card.w - 16.0, y: card.y + card.h - 17.0, w: 13.0, h: 14.0 }, &pip));
        let i = RectF { x: cx - 16.0, y: card.y + 17.0, w: 32.0, h: 32.0 };
        match icon {
            Some(b) => p.scaled_image(b, i),
            None => p.icon(GLYPH_APP, i, 18.0, if arcade { ACE_INK } else { SUIT_BLACK }),
        }
        let name = if failed { "Couldn't open" } else { f.name.as_str() };
        let st = TextStyle { size: 10.5, weight: 600, color: if failed { SUIT_RED } else if arcade { ACE_INK } else { SUIT_BLACK }, align: Align::Center, ..TextStyle::default() };
        p.text(name, RectF { x: card.x + 4.0, y: card.y + 56.0, w: card.w - 8.0, h: 16.0 }, &st);
    });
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
        if self.arcade_feedback() { ACE_GOLD } else if self.casino { gold::on_glass(theme) } else { theme.accent }
    }

    /// A dividing line: gold in the casino.
    fn rule(&self, theme: &Theme, a: u8) -> Rgba {
        if self.casino { fade(self.mark(theme), a.saturating_add(0x10)) } else { fade(theme.subtext, a) }
    }

    pub fn draw(&mut self, p: &mut Painter, cat: &mut Catalog) {
        self.hits.clear();
        let theme = p.theme.clone();
        if self.casino {
            // The table: green felt in a thin gold edge.
            let all = RectF { x: 0.0, y: 0.0, w: WIDTH, h: self.height };
            if self.arcade_feedback() {
                // Same panel, title, list and footer. No layout or glass
                // changes; a subdued navy print field with a fine rim.
                p.round_rect(all, 12.0, ACE_NAVY);
                p.round_rect_stroke(all, 12.0, 1.0, fade(ACE_INDIGO, 0xE4));
                let rule = RectF { x: 15.0, y: 3.0, w: WIDTH-30.0, h: 1.0 };
                p.round_rect(RectF { w: rule.w*0.31, ..rule }, 0.0, fade(ACE_CHERRY, 0xC8));
                p.round_rect(RectF { x: rule.x+rule.w*0.31, w: rule.w*0.69, ..rule }, 0.0, fade(ACE_INDIGO, 0xC8));
            } else {
                p.round_rect(all, 12.0, if gold::light_text(&theme) { FELT_DARK } else { FELT_LIGHT });
                p.round_rect_stroke(all, 12.0, 1.0, fade(CARD_GOLD, 0xB0));
            }
        }
        self.draw_header(p, cat, &theme);
        self.draw_box(p, &theme);
        self.draw_list(p, cat, &theme);
        self.draw_foot(p, &theme);
        self.draw_power(p, &theme);
        if let Some(rect) = self.pressed_at() { press_print(p, rect); }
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
                p.round_rect(back, 8.0, if here && self.arcade_feedback() { fade(ACE_CHERRY, 0x69) }
                    else { fade(theme.text, if here { 0x25 } else { 0x0D }) });
            }
            if here && self.casino && !tile {
                // A chip beside the selected row.
                if self.arcade_feedback() {
                    p.round_rect(RectF { x: r.x+3.0, y: r.y+(r.h-14.0)/2.0, w:2.0, h:14.0 }, 0., self.mark(theme));
                } else {
                    p.circle(r.x + 5.0, r.y + r.h / 2.0, 3.5, self.mark(theme));
                }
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
            p.round_rect(RectF { x: WIDTH - 7.0, y: list.y + y, w: THUMB_W, h }, THUMB_W / 2.0, thumb);
        }
    }

    /// The casino's hand at `r`: the sets to choose from with their counts,
    /// the row of cards, turning over or at rest, the arrows at its ends and
    /// the line naming the picked card. The list clips it to `list`.
    fn draw_hand(&mut self, p: &mut Painter, cat: &mut Catalog, r: RectF, list: RectF, theme: &Theme, cards: &[Found]) {
        self.hand_rect = Some(clip(r, list));
        self.card_hits.clear();
        let n = cards.len();
        let recent = cat.recent_apps().len();
        let fell = self.hand_set == HandSet::Recent && recent == 0;
        let gold = self.mark(theme);
        // The sets, side by side in one bar, each with how many cards it holds.
        let bar = RectF { x: r.x, y: r.y, w: r.w, h: hand::TABS_H };
        p.round_rect(bar, 9.0, fade(theme.text, 0x12));
        let seg_w = (bar.w - 6.0 - 8.0) / 3.0;
        for (k, set) in HandSet::EVERY.into_iter().enumerate() {
            let on = set == self.hand_set;
            let b = RectF { x: bar.x + 3.0 + k as f32 * (seg_w + 4.0), y: bar.y + 3.0, w: seg_w, h: bar.h - 6.0 };
            if on {
                if self.arcade_feedback() {
                    p.round_rect(b, 7.0, ACE_CHERRY);
                    p.round_rect_stroke(b, 7.0, 1.0, gold);
                    p.round_rect(RectF { x: b.x+6.0, y:b.y+b.h-3.0, w:8.0, h:1.0 }, 0.0, gold);
                } else {
                    p.round_rect(b, 7.0, gold);
                }
            }
            let ink = if on && self.arcade_feedback() { ACE_PAPER } else if on { COIN_TEXT } else { theme.text };
            let count = hand::hand_count(set, recent, &self.pins, &cat.apps);
            let st = TextStyle { size: 12.0, weight: 600, color: ink, ..TextStyle::default() };
            let small = TextStyle { size: 10.5, color: fade(ink, 0xCC), ..TextStyle::default() };
            let (label, count) = (tr(set.label()), count.to_string());
            let lw = p.text_width(label, &st).ceil();
            let cw = p.text_width(&count, &small).ceil();
            let x = b.x + ((b.w - lw - 5.0 - cw) / 2.0).max(6.0);
            p.text(label, RectF { x, w: (b.x + b.w - x - cw - 8.0).max(0.0), ..b }, &st);
            p.text(&count, RectF { x: (x + lw + 5.0).min(b.x + b.w - cw - 6.0), w: cw + 1.0, ..b }, &small);
            let hit = clip(b, list);
            self.hits.push(StartHit { rect: hit, hover: Some(hit), action: StartAction::Hand(set) });
        }
        // The row slides to keep the picked card in view.
        let (now, moving) = (self.now, self.moving);
        let flip_pace = self.flip_pace;
        let since = move |t: u64| paced_elapsed(now, t, flip_pace);
        let picked = self.sel.filter(|s| *s < n);
        let focus = picked.unwrap_or(self.hand_focus).min(n.saturating_sub(1));
        let target = hand::first_shown(focus, n, r.w) as f32;
        let place = |s: (f32, f32, u64), pace: f32| if moving { hand::slid(s.0, s.1, paced_elapsed(now, s.2, pace)) } else { s.1 };
        if target != self.slide.1 {
            self.slide = (place(self.slide, self.slide_pace), target, self.now);
            self.slide_pace = self.pace;
        }
        let first = place(self.slide, self.slide_pace);
        // Turning over: the old set face down first, then the new face up.
        let seen = hand::seen(r.w);
        let down = if self.going.is_empty() { 0.0 } else { hand::flip_ms(seen) };
        if self.flip_at.is_some_and(|t| since(t) >= down + hand::flip_ms(seen)) {
            (self.flip_at, self.going) = (None, Vec::new());
        }
        let flipping = self.flip_at.map(since);
        let row = clip(RectF { x: r.x, y: r.y + hand::TABS_H + 2.0, w: r.w, h: hand::CAPTION_Y - hand::TABS_H - 2.0 }, list);
        p.push_clip(row);
        let wave = |i: usize, first: f32| (i as f32 - first.floor()).clamp(0.0, seen as f32) as usize;
        let span = |first: f32, m: usize| first.floor().max(1.0) as usize - 1..m.min(first.ceil() as usize + seen + 1);
        if let Some(ms) = flipping.filter(|ms| *ms < down) {
            let going = std::mem::take(&mut self.going);
            for i in span(self.going_first, going.len()) {
                let turn = 1.0 - hand::flip_progress(wave(i, self.going_first), ms);
                let c = hand::card_rect(i, self.going_first, r.w, false);
                let icon = cat.icon(&going[i].target);
                draw_card(p, RectF { x: r.x + c.x, y: r.y + c.y, ..c }, turn, i, &going[i], icon.as_ref(), false, false, self.arcade_feedback(), false);
            }
            self.going = going;
        } else {
            let lifted = self.hover_card.filter(|h| *h < n).or(picked);
            for i in span(first, n) {
                let turn = flipping.map_or(1.0, |ms| hand::flip_progress(wave(i, first), ms - down));
                if turn <= 0.0 && !self.arcade_feedback() {
                    continue;
                }
                let c = hand::card_rect(i, first, r.w, Some(i) == lifted);
                let card = RectF { x: r.x + c.x, y: r.y + c.y, ..c };
                let here = picked == Some(i);
                let icon = cat.icon(&cards[i].target);
                draw_card(p, card, turn, i, &cards[i], icon.as_ref(), here, here && self.failed, self.arcade_feedback(), flipping.is_some());
                if turn > 0.5 {
                    // From where it stands up to where it rests, so the
                    // pointer doesn't slip off the card it lifted.
                    let top = r.y + hand::card_rect(i, first, r.w, true).y;
                    let hit = clip(RectF { y: top, h: hand::CARD_H + hand::LIFT, ..card }, row);
                    self.hits.push(StartHit { rect: hit, hover: None, action: StartAction::Open(cards[i].clone()) });
                    self.card_hits.push((hit, i));
                }
            }
        }
        if n == 0 {
            let st = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(tr(EMPTY_HAND), RectF { x: r.x, y: r.y + hand::TABS_H + 40.0, w: r.w, h: 18.0 }, &st);
        }
        p.pop_clip();
        // Below: which card is picked, where the row is with arrows on
        // either side (beside the cards, so no name is covered), and Clear.
        let line = RectF { x: r.x + 2.0, y: r.y + hand::CAPTION_Y, w: r.w - 4.0, h: hand::CAPTION_H };
        let mut right = line.x + line.w;
        if self.hand_set == HandSet::Recent && !fell && n > 0 {
            // As in the Search tab: what was opened can be forgotten.
            let st = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            let w = p.text_width(CLEAR, &st).ceil() + 16.0;
            let b = RectF { x: right - w + 8.0, y: line.y - 3.0, w, h: line.h + 6.0 };
            p.text(CLEAR, b, &st);
            let hit = clip(b, list);
            self.hits.push(StartHit { rect: hit, hover: Some(hit), action: StartAction::ClearRecent });
            right = b.x - 6.0;
        }
        if n > seen {
            let pages = (n - seen + 1).min(8);
            let at = (first.round() as usize).min(pages - 1);
            let dots = pages as f32 * 10.0 + 8.0 - 4.0;
            let arrow = |x: f32| RectF { x, y: line.y - 4.0, w: 24.0, h: line.h + 8.0 };
            let on = arrow(right - 24.0);
            let back = arrow(on.x - 4.0 - dots - 4.0 - 24.0);
            let mut x = back.x + 24.0 + 4.0;
            for k in 0..pages {
                let dw = if k == at { 14.0 } else { 6.0 };
                p.round_rect(RectF { x, y: line.y + (line.h - 6.0) / 2.0, w: dw, h: 6.0 }, 3.0, if k == at { gold } else { fade(theme.text, 0x50) });
                x += dw + 4.0;
            }
            for (b, forward, sign) in [(back, false, "\u{2039}"), (on, true, "\u{203A}")] {
                let can = if forward { focus + 1 < n } else { focus > 0 };
                p.round_rect(b, 7.0, fade(theme.text, if can { 0x18 } else { 0x08 }));
                let st = TextStyle { size: 17.0, weight: 600, color: fade(theme.text, if can { 0xFF } else { 0x50 }), align: Align::Center, ..TextStyle::default() };
                p.text(sign, RectF { y: b.y - 1.5, ..b }, &st);
                let hit = clip(b, list);
                self.hits.push(StartHit { rect: hit, hover: Some(hit), action: StartAction::Slide(forward) });
            }
            right = back.x - 8.0;
        }
        let text = RectF { w: (right - line.x).max(0.0), ..line };
        let shown = self.hover_card.filter(|h| *h < n).or(picked);
        if let Some(i) = shown.or(if fell || n == 0 { None } else { Some(focus) }) {
            let st = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };
            p.text(&cards[i].name, text, &st);
            let used = p.text_width(&cards[i].name, &st).ceil();
            if picked == Some(i) && used + 20.0 < text.w {
                let hint = format!("\u{00B7}  {}", tr(OPEN_HINT));
                p.text(&hint, RectF { x: text.x + used + 8.0, w: text.w - used - 8.0, ..text }, &TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() });
            }
        } else if fell && n > 0 {
            p.text(tr(PINS_INSTEAD), text, &TextStyle { size: 11.5, color: gold, ..TextStyle::default() });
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
