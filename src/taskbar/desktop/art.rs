use super::*;
use crate::{
    time::date::distance,
    config::Rgba as C,
    i18n::{tr, trf},
    notes::format::LineKind,
    todo::overdue,
    ui::painter::{Align, Painter, TextStyle},
    ui::scroll::{THUMB_W, thumb},
};

const PAPER: C = C(248, 237, 207, 255);
const INK: C = C(28, 31, 50, 255);
const CARD_BG: C = C(26, 30, 48, 234);
const ROW_BG: C = C(36, 42, 66, 224);
const ROW_HOT: C = C(54, 46, 68, 240);
const STEEL: C = C(176, 186, 203, 255);
const GOLD: C = C(255, 204, 107, 255);
const MATTE_GOLD: C = C(210, 171, 106, 255);
const RED: C = C(173, 48, 71, 255);
const CHERRY: C = C(133, 55, 75, 255);
const EDGE: C = C(84, 88, 110, 255);
const DANGER: C = C(255, 107, 98, 255);

const GLYPH_ADD: char = '\u{E710}';
const GLYPH_OPEN: char = '\u{E739}';
const GLYPH_TICKED: char = '\u{E73A}';
const GLYPH_REMOVE: char = '\u{E711}';
const GLYPH_BACK: char = '\u{E76B}';
const GLYPH_ON: char = '\u{E76C}';
const GLYPH_FOLDED: char = '\u{E76C}';
const GLYPH_UNFOLDED: char = '\u{E70D}';
const GLYPH_BELL: char = '\u{EA8F}';
const GLYPH_DONE: char = '\u{E73E}';
const GLYPH_FULL: char = '\u{E8A7}';

pub(super) const CAL_GRID_RECT: RectF = RectF { x: 34., y: 132., w: 254., h: 136. };
pub(super) const CAL_AGENDA_RECT: RectF = RectF { x: 34., y: 300., w: 254., h: 76. };
pub(super) const NOTES_BODY_RECT: RectF = RectF { x: 34., y: 474., w: 254., h: 196. };
pub(super) const TODO_LIST_RECT: RectF = RectF { x: 1152., y: 190., w: 254., h: 480. };

fn r(x: f32, y: f32, w: f32, h: f32) -> RectF {
    RectF { x, y, w, h }
}

fn fade(c: C, a: u8) -> C {
    C(c.0, c.1, c.2, a)
}

fn label(p: &mut Painter, s: &str, b: RectF, size: f32, color: C) {
    p.text(s, b, &TextStyle { size, weight: 700, align: Align::Center, color, ..Default::default() })
}

pub(super) fn wall_pixels() -> Vec<u8> {
    let mut px = Vec::with_capacity(600 * 338 * 4);
    for y in 0..338 {
        for x in 0..600 {
            let u = (x as f32 - 300.) / 170.;
            let v = (y as f32 - 169.) / 170.;
            let r = u.hypot(v);
            let a = v.atan2(u) + 2.6 * r + 0.18 * (5. * u + 3. * v).sin() + 0.13 * (6. * v - 2. * u).cos();
            let k = (3. * a + 1.7 * (r * 5.).sin()).sin() + 0.18 * (15. * a + 18. * r).sin() + 0.09 * (32. * a - 12. * r).cos();
            let rgb = if k > 0.92 {
                0xb83e50
            } else if k > 0.77 {
                0x8b3049
            } else if k > 0.57 {
                0x562844
            } else if k > -0.14 {
                0x242744
            } else if k > -0.55 {
                0x183553
            } else if k > -0.87 {
                0x175464
            } else {
                0x228088
            };
            let f = (0.06 + r.powi(2) * 0.21).min(0.8);
            for (j, base) in [42., 19., 16.].into_iter().enumerate() {
                px.push((base * (1. - f) + ((rgb >> (j * 8)) & 255) as f32 * f) as u8);
            }
            px.push(255);
        }
    }
    px
}

pub(super) fn wall(dev: &RenderDevice) -> Result<ID2D1Bitmap1> {
    upload_pbgra(dev, 600, 338, &wall_pixels())
}

fn static_controls(h: &Desktop) -> Vec<(Hit, RectF)> {
    let mut v = vec![(Hit::Fold, r(24., 20., 186., 44.)), (Hit::Search, r(475., 208., 490., 50.))];
    for i in 0..3 {
        v.push((Hit::Tab(i), r(481. + i as f32 * 162., 626., 154., 46.)));
    }
    if h.order.len() > 5 {
        v.extend([(Hit::Prev, r(312., 418., 38., 56.)), (Hit::Next, r(1090., 418., 38., 56.))]);
    }
    v
}

fn clock(p: &mut Painter, time: &str) {
    const BITS: [[u8; 7]; 11] = [
        [31, 27, 27, 27, 27, 27, 31],
        [6, 14, 6, 6, 6, 6, 15],
        [31, 3, 3, 31, 24, 24, 31],
        [31, 3, 3, 15, 3, 3, 31],
        [27, 27, 27, 31, 3, 3, 3],
        [31, 24, 24, 31, 3, 3, 31],
        [31, 24, 24, 31, 27, 27, 31],
        [31, 3, 3, 6, 6, 12, 12],
        [31, 27, 27, 31, 27, 27, 31],
        [31, 27, 27, 31, 3, 3, 31],
        [0, 3, 3, 0, 3, 3, 0],
    ];
    for (dy, c) in [(9., INK), (5., RED), (0., PAPER)] {
        let mut x = 577.;
        for b in time.bytes() {
            let id = if b == b':' { 10 } else { (b - b'0') as usize };
            for (y, row) in BITS[id].iter().enumerate() {
                for j in 0..5 {
                    if row & (1 << j) != 0 {
                        p.round_rect(r(x + (if id == 10 { 1 } else { 4 } - j) as f32 * 11., 76. + dy + y as f32 * 11., 11.2, 11.2), 0., c)
                    }
                }
            }
            x += if id == 10 { 33. } else { 66. };
        }
    }
}

fn ink(h: &Desktop, p: &mut Painter, index: usize, y: f32, alpha: f32) {
    if alpha <= 0. {
        return;
    }
    let a = &h.apps[index];
    let mut color = INK;
    color.3 = (255. * alpha).round() as u8;
    if let Some(Some(icon)) = h.icons.get(&a.1) {
        p.scaled_image_alpha(icon, r(-31., y, 62., 62.), alpha)
    } else {
        label(p, &a.0.chars().take(1).collect::<String>(), r(-31., y, 62., 62.), 38., color)
    }
    let size = if a.0.len() > 14 { 12.5 } else if a.0.len() > 10 { 13.5 } else { 15.5 };
    label(p, &a.0, r(-54., 15., 108., 32.), size, color);
}

fn card(h: &Desktop, p: &mut Painter, i: usize, blend: f32) {
    let index = h.shown()[i];
    let b = h.pose(i);
    let hot = i == h.sel;
    let punch = h.impact(i);
    let face = r(-70., -96., 140., 192.);
    p.moved(b.x, b.y, |p| {
        p.rotated(0., 0., b.angle, |p| {
            p.scaled(0., 0., b.w, b.h, |p| {
                p.round_rect(r(-72., -89., 144., 198.), 12., C(8, 10, 24, 210));
                p.round_rect(r(-70., -90., 140., 192.), 10., if hot { RED } else { C(155, 137, 111, 255) });
                if hot {
                    p.round_rect(face.inset(-4.), 13., GOLD)
                }
                p.round_rect(face, 10., INK);
                p.round_rect(face.inset(3.5), 7., if b.back { C(52, 66, 110, 255) } else { PAPER });
                p.round_rect_stroke(face.inset(8.), 5., 1.8, C(204, 169, 112, 255));
                if b.back {
                    for x in -2..=2 {
                        for y in -4..=4 {
                            label(p, "♦", r(x as f32 * 20. - 9., y as f32 * 18. - 9., 18., 18.), 14., C(95, 113, 162, 255));
                        }
                    }
                    label(p, "♠", face, 72., GOLD);
                    return;
                }
                for j in 0..41 {
                    p.round_rect(r(-60., -81. + j as f32 * 4., 120., 1.), 0., C(95, 52, 26, 15))
                }
                let c = if i % 2 == 0 { INK } else { RED };
                for angle in [0., 180.] {
                    p.rotated(0., 0., angle, |p| {
                        label(p, ["A", "K", "Q", "J", "10"][i], r(-61., -86., 26., 20.), 17., c);
                        label(p, ["♠", "♥", "♣", "♦", "♠"][i], r(-61., -68., 26., 18.), 17., c);
                    })
                }
                let y = -52. - 10. * (punch * std::f32::consts::PI).sin();
                let old = h.fade.as_ref().and_then(|(_, v)| v.get(i)).copied();
                if let Some(prev) = old
                    && prev != index
                {
                    ink(h, p, prev, y, 1. - blend);
                }
                ink(h, p, index, y, if old == Some(index) { 1. } else { blend });
                let shine = h.elapsed(h.change) / 445.;
                if hot && shine < 1. {
                    p.push_clip(face.inset(5.));
                    p.rotated(0., 0., 24., |p| p.round_rect(r(-128. + shine * 256., -130., 24., 260.), 0., C(255, 255, 255, 90)));
                    p.pop_clip()
                }
            })
        })
    });
    if punch < 1. {
        let fade_a = (255. * (1. - punch)) as u8;
        let ring = r(b.x - 76., b.y - 104., 152., 208.).inset(-punch * 26.);
        p.round_rect_stroke(ring, 14., 2.8, C(255, 210, 106, fade_a));
        for j in 0..20 {
            let (s, c) = (j as f32 * 2.4).sin_cos();
            let d = (punch * 1.5).min(1.) * (58. + (j % 5) as f32 * 8.);
            let mut color = [GOLD, PAPER, C(99, 239, 220, 255), C(255, 112, 143, 255)][j % 4];
            color.3 = fade_a;
            label(p, ["✦", "♦", "▪", "✧"][j % 4], r(b.x + c * (72. + d) - 16., b.y + s * (96. + d) - 16. + punch * 20., 32., 32.), 22. - punch * 9., color);
        }
    }
}

fn draw_panel_shell(p: &mut Painter, box_rect: RectF, accent_top: C) {
    p.round_rect(r(box_rect.x + 2., box_rect.y + 4., box_rect.w, box_rect.h), 14., C(8, 10, 24, 150));
    p.round_rect(box_rect, 14., CARD_BG);
    p.round_rect_stroke(box_rect, 14., 1.5, fade(EDGE, 200));
    p.round_rect(r(box_rect.x + 18., box_rect.y + 2., box_rect.w - 36., 2.5), 1.25, fade(accent_top, 210));
}

fn draw_icon_btn(h: &Desktop, p: &mut Painter, box_rect: RectF, hit: Hit, glyph: char, size: f32, hits: &mut Vec<(Hit, RectF)>) {
    let over = h.hover == Some(hit);
    let down = h.pressed == Some(hit);
    let rect = if down { box_rect.inset(1.5) } else { box_rect };
    if over || down {
        p.round_rect(rect, 6., if down { fade(RED, 220) } else { ROW_HOT });
        p.round_rect_stroke(rect, 6., 1., GOLD);
    } else {
        p.round_rect(rect, 6., fade(ROW_BG, 140));
    }
    p.icon(glyph, rect, size, if over || down { GOLD } else { STEEL });
    hits.push((hit, box_rect));
}

fn draw_input(
    h: &Desktop,
    p: &mut Painter,
    box_rect: RectF,
    hit: Hit,
    target: model::InputTarget,
    text: &str,
    hint: &str,
    right_badge: Option<(&str, C)>,
    hits: &mut Vec<(Hit, RectF)>,
) {
    let active = h.input == target;
    let focused = active && h.focus;
    let over = h.hover == Some(hit);
    let down = h.pressed == Some(hit);
    let rect = if down { box_rect.inset(1.) } else { box_rect };
    p.round_rect(rect, 9., if active { C(34, 39, 60, 245) } else { INK });
    p.round_rect_stroke(rect, 9., 1.5, if focused || over || down { GOLD } else if active { MATTE_GOLD } else { EDGE });

    p.icon(GLYPH_ADD, r(rect.x + 8., rect.y, 14., rect.h), 10.5, if active { GOLD } else { STEEL });

    let badge_st = TextStyle { size: 10.5, weight: 600, color: GOLD, align: Align::Right, ..Default::default() };
    let badge_w = right_badge.map_or(0., |(b, _)| p.text_width(b, &badge_st).ceil().min(96.) + 8.);
    if let Some((badge, col)) = right_badge {
        p.text(badge, r(rect.x + rect.w - badge_w - 6., rect.y, badge_w, rect.h), &TextStyle { color: col, ..badge_st });
    }

    let text_rect = r(rect.x + 26., rect.y, (rect.w - 34. - badge_w).max(0.), rect.h);
    let showing_hint = text.is_empty();
    let display = if showing_hint { hint } else { text };
    let st = TextStyle { size: 12., weight: 500, color: if showing_hint { STEEL } else { PAPER }, ..Default::default() };
    let tw = p.text_width(display, &st).ceil();
    let over_w = if !showing_hint && focused { (tw + 3. - text_rect.w).max(0.) } else { 0. };
    if over_w > 0. {
        p.push_clip(text_rect);
        p.text(display, r(text_rect.x - over_w, text_rect.y, tw + 2., text_rect.h), &st);
        p.pop_clip();
    } else {
        p.text(display, text_rect, &st);
    }
    if focused {
        let caret_offset = if showing_hint { 0. } else { tw.min((text_rect.w - 2.).max(0.)) };
        p.round_rect(r(text_rect.x + caret_offset + 1., text_rect.y + (text_rect.h - 13.) / 2., 1.5, 13.), 0.75, GOLD);
    }
    hits.push((hit, box_rect));
}

fn draw_calendar_card(h: &Desktop, p: &mut Painter, hits: &mut Vec<(Hit, RectF)>) {
    let box_rect = r(24., 78., 274., 344.);
    draw_panel_shell(p, box_rect, RED);

    // Header
    let picked = h.cal_marks.picked();
    let month_title = clock::format_day(h.cal_month.first(), "MMMM yyyy");
    p.text(&format!("♦  {month_title}"), r(36., 86., 130., 28.), &TextStyle { size: 13.5, weight: 700, color: PAPER, ..Default::default() });
    if h.cal_month != crate::time::date::Month::of(h.cal_today) || picked != h.cal_today || !h.cal_marks.is_empty() {
        let tb = r(164., 89., 44., 22.);
        let over = h.hover == Some(Hit::CalToday);
        let down = h.pressed == Some(Hit::CalToday);
        p.round_rect(tb, 11., if down || over { RED } else { ROW_BG });
        p.round_rect_stroke(tb, 11., 1., if over { GOLD } else { EDGE });
        label(p, tr("Today"), tb, 10.5, if over { GOLD } else { PAPER });
        hits.push((Hit::CalToday, tb));
    }
    draw_icon_btn(h, p, r(212., 88., 24., 24.), Hit::CalPrev, GLYPH_BACK, 10., hits);
    draw_icon_btn(h, p, r(238., 88., 24., 24.), Hit::CalNext, GLYPH_ON, 10., hits);
    draw_icon_btn(h, p, r(264., 88., 24., 24.), Hit::CalOpen, GLYPH_FULL, 11., hits);

    // Weekday headers
    let cw = CAL_GRID_RECT.w / 7.;
    let ch = CAL_GRID_RECT.h / 6.;
    let day_name_st = TextStyle { size: 10., weight: 600, color: STEEL, align: Align::Center, ..Default::default() };
    for (i, d) in h.cal_days[..7].iter().enumerate() {
        p.text(&clock::format_day(*d, "ddd"), r(CAL_GRID_RECT.x + i as f32 * cw, 117., cw, 16.), &day_name_st);
    }

    // Marked-date contiguous horizontal runs
    for run in crate::calendar::marks::run_rects(&h.cal_days, &h.cal_marks, CAL_GRID_RECT, (24., 22.)) {
        p.round_rect(run, 6., fade(CHERRY, 185));
        p.round_rect_stroke(run, 6., 1.1, MATTE_GOLD);
    }

    // Month grid
    for (i, d) in h.cal_days.iter().enumerate() {
        let cell = r(CAL_GRID_RECT.x + (i % 7) as f32 * cw, CAL_GRID_RECT.y + (i / 7) as f32 * ch, cw, ch);
        let mark = r(cell.x + (cw - 24.) / 2., cell.y + (ch - 22.) / 2., 24., 22.);
        let is_today = *d == h.cal_today;
        let is_picked = *d == picked;
        let is_marked = h.cal_marks.is_marked(*d);
        let over = h.hover == Some(Hit::CalDay(i));
        let in_month = crate::time::date::Month::of(*d) == h.cal_month;

        if is_today {
            p.round_rect(mark, 6., RED);
            p.round_rect_stroke(mark, 6., 1.2, GOLD);
            if is_marked {
                p.round_rect_stroke(mark.inset(1.8), 4.5, 1.0, PAPER);
            }
        } else if is_picked {
            p.round_rect(mark, 6., CHERRY);
            p.round_rect_stroke(mark, 6., 1., GOLD);
        } else if over && !is_marked {
            p.round_rect(mark, 6., ROW_HOT);
            p.round_rect_stroke(mark, 6., 1., fade(GOLD, 180));
        } else if over {
            p.round_rect_stroke(mark, 6., 1.2, GOLD);
        }

        let color = if is_today || is_picked || is_marked || in_month { PAPER } else { fade(STEEL, 120) };
        let weight = if is_today || is_picked || is_marked { 700 } else { 500 };
        p.text(&d.day.to_string(), r(cell.x, cell.y - 2., cw, ch - 4.), &TextStyle { size: 11., weight, color, align: Align::Center, ..Default::default() });

        let dots = &h.cal_dots[i];
        let count = dots.len().min(3);
        for (k, c) in dots.iter().take(3).enumerate() {
            let cx = cell.x + cw / 2. + (k as f32 - (count as f32 - 1.) / 2.) * 4.2;
            p.circle(cx, mark.y + mark.h - 2., 1.3, if is_today { GOLD } else { *c });
        }
        hits.push((Hit::CalDay(i), cell));
    }

    p.round_rect(r(36., 272., 250., 1.), 0.5, fade(EDGE, 180));

    // Agenda subheader (or live parsed reminder preview while typing in CalInput)
    let now = crate::calendar::remind::now();
    let has_marks = !h.cal_marks.is_empty();
    let can_submit = if has_marks {
        !h.cal_input.trim().is_empty() && crate::calendar::words::plan_for_days(&h.cal_input, &h.cal_marks.days(), now).is_ok()
    } else {
        !h.cal_input.trim().is_empty() && crate::calendar::words::read(&h.cal_input, picked, now).is_ok()
    };
    let rem_preview = if h.input == model::InputTarget::Cal && (!h.cal_input.trim().is_empty() || h.cal_error.is_some()) {
        if let Some(err) = h.cal_error {
            Some((tr(err).to_owned(), DANGER))
        } else if has_marks {
            match crate::calendar::words::plan_for_days(&h.cal_input, &h.cal_marks.days(), now) {
                Ok(plan) => Some((crate::calendar::remind::plan_preview(&plan, now), GOLD)),
                Err(crate::calendar::words::MarkedWhy::Empty) => None,
                Err(crate::calendar::words::MarkedWhy::NoTitle) => Some((tr("Type an event title").into(), STEEL)),
                Err(crate::calendar::words::MarkedWhy::NoTime) => Some((tr("Add a time, like 6pm or tomorrow").into(), STEEL)),
                Err(crate::calendar::words::MarkedWhy::Past) => Some((tr("That time is over").into(), DANGER)),
            }
        } else {
            match crate::calendar::words::read(&h.cal_input, picked, now) {
                Ok((_, at)) => Some((format!("{}  ·  Enter", crate::calendar::remind::when_text(at, now)), GOLD)),
                Err(crate::calendar::words::Why::NoTime) => Some((tr("Add a time, like 6pm or tomorrow").into(), STEEL)),
                Err(crate::calendar::words::Why::Past) => Some((tr("That time is over").into(), DANGER)),
            }
        }
    } else {
        None
    };

    if let Some((msg, col)) = rem_preview {
        p.text(&msg, r(36., 275., 250., 20.), &TextStyle { size: 11., weight: 600, color: col, ellipsis: true, ..Default::default() });
    } else if has_marks {
        let lbl = h.cal_marks.count_label();
        p.text(&lbl, r(36., 275., 224., 20.), &TextStyle { size: 12., weight: 700, color: GOLD, ellipsis: true, ..Default::default() });
        draw_icon_btn(h, p, r(264., 274., 22., 20.), Hit::CalClearMarks, GLYPH_REMOVE, 9., hits);
    } else if let Some((msg, _)) = &h.cal_notice {
        p.text(&format!("\u{2713}  {msg}"), r(36., 275., 250., 20.), &TextStyle { size: 11.5, weight: 700, color: GOLD, ellipsis: true, ..Default::default() });
    } else {
        let day_lbl = if (picked.number() - h.cal_today.number()).abs() <= 1 {
            distance(picked, h.cal_today)
        } else {
            clock::format_day(picked, "ddd, d MMM")
        };
        p.text(&day_lbl, r(36., 275., 164., 20.), &TextStyle { size: 12., weight: 700, color: GOLD, ..Default::default() });
        if !h.cal_agenda.is_empty() {
            let count_lbl = if h.cal_agenda.len() == 1 { tr("1 event").into() } else { trf("{} events", &[&h.cal_agenda.len()]) };
            p.text(&count_lbl, r(198., 275., 88., 20.), &TextStyle { size: 10.5, color: STEEL, align: Align::Right, ..Default::default() });
        }
    }

    // Agenda list
    let list = CAL_AGENDA_RECT;
    if h.cal_agenda.is_empty() {
        if has_marks {
            p.text(&h.cal_marks.summary(), r(list.x + 2., list.y + 2., list.w - 4., 20.), &TextStyle { size: 11.5, weight: 600, color: PAPER, ellipsis: true, ..Default::default() });
            p.text(tr("Type event below to add"), r(list.x + 2., list.y + 24., list.w - 4., 18.), &TextStyle { size: 11., color: STEEL, ellipsis: true, ..Default::default() });
        } else {
            p.text(tr("Nothing on this day"), r(list.x + 2., list.y + 2., list.w - 4., 20.), &TextStyle { size: 11.5, color: STEEL, ..Default::default() });
            if let Some((when, what)) = &h.cal_next {
                p.text(&trf("Next: {}", &[when]), r(list.x + 2., list.y + 26., list.w - 4., 18.), &TextStyle { size: 11., weight: 600, color: MATTE_GOLD, ..Default::default() });
                p.text(what, r(list.x + 2., list.y + 44., list.w - 4., 18.), &TextStyle { size: 11.5, color: PAPER, ..Default::default() });
            }
        }
    } else {
        const ROW_H: f32 = 24.;
        const ROW_GAP: f32 = 2.;
        let total = h.cal_agenda.len() as f32 * (ROW_H + ROW_GAP) - ROW_GAP;
        let scroll = model::clamp_scroll(h.cal_scroll, total, list.h);
        p.push_clip(list);
        for (idx, item) in h.cal_agenda.iter().enumerate() {
            let row = r(list.x, list.y + idx as f32 * (ROW_H + ROW_GAP) - scroll, list.w - 6., ROW_H);
            if row.y + row.h <= list.y || row.y >= list.y + list.h {
                continue;
            }
            p.round_rect(row, 6., fade(ROW_BG, 175));
            match item {
                model::AgendaItem::Event { color, title, when, .. } => {
                    p.round_rect(r(row.x + 4., row.y + 4., 3., ROW_H - 8.), 1.5, *color);
                    let w_st = TextStyle { size: 10.5, weight: 600, color: MATTE_GOLD, ..Default::default() };
                    let ww = p.text_width(when, &w_st).ceil().min(86.) + 4.;
                    p.text(when, r(row.x + 11., row.y, ww, row.h), &w_st);
                    p.text(title, r(row.x + 11. + ww + 4., row.y, (row.w - 16. - ww).max(0.), row.h), &TextStyle { size: 11.5, color: PAPER, ..Default::default() });
                }
                model::AgendaItem::Reminder { title, when, all_day, said, .. } => {
                    let (g, col) = if *said {
                        (GLYPH_DONE, STEEL)
                    } else if *all_day {
                        ('\u{E787}', GOLD)
                    } else {
                        (GLYPH_BELL, GOLD)
                    };
                    p.icon(g, r(row.x + 3., row.y, 16., row.h), 10., col);
                    let w_st = TextStyle { size: 10.5, weight: 600, color: if *said { STEEL } else { MATTE_GOLD }, ..Default::default() };
                    let ww = p.text_width(when, &w_st).ceil().min(72.) + 4.;
                    p.text(when, r(row.x + 21., row.y, ww, row.h), &w_st);
                    let rm_w = 20.;
                    p.text(
                        title,
                        r(row.x + 21. + ww + 4., row.y, (row.w - 26. - ww - rm_w).max(0.), row.h),
                        &TextStyle { size: 11.5, color: if *said { STEEL } else { PAPER }, ..Default::default() },
                    );
                    let rm = r(row.x + row.w - rm_w, row.y, rm_w, row.h);
                    let over_rm = h.hover == Some(Hit::CalRemoveRem(idx));
                    p.icon(GLYPH_REMOVE, rm, 9., if over_rm { DANGER } else { STEEL });
                    let top = rm.y.max(list.y);
                    let bot = (rm.y + rm.h).min(list.y + list.h);
                    if bot > top {
                        hits.push((Hit::CalRemoveRem(idx), r(rm.x, top, rm.w, bot - top)));
                    }
                }
            }
        }
        p.pop_clip();
        if let Some((ty, th)) = thumb(list.h, total, scroll) {
            p.round_rect(r(list.x + list.w - THUMB_W, list.y + ty, THUMB_W, th), THUMB_W / 2., fade(STEEL, 130));
        }
    }

    let hint = if has_marks { tr("Add event, e.g. 9am") } else { tr("Remind, e.g. Call 6pm") };
    let input_w = if can_submit { 226. } else { 254. };
    draw_input(h, p, r(34., 382., input_w, 30.), Hit::CalInput, model::InputTarget::Cal, &h.cal_input, hint, None, hits);
    if can_submit {
        let btn = r(264., 383., 24., 28.);
        let over = h.hover == Some(Hit::CalSubmit);
        let down = h.pressed == Some(Hit::CalSubmit);
        let btn_r = if down { btn.inset(1.) } else { btn };
        p.round_rect(btn_r, 8., if over { GOLD } else { RED });
        p.round_rect_stroke(btn_r, 8., 1., GOLD);
        p.icon(GLYPH_DONE, btn_r, 11., if over { INK } else { PAPER });
        hits.push((Hit::CalSubmit, btn));
    }
}

fn draw_notes_card(h: &Desktop, p: &mut Painter, hits: &mut Vec<(Hit, RectF)>) {
    let box_rect = r(24., 434., 274., 246.);
    draw_panel_shell(p, box_rect, MATTE_GOLD);

    if let Some(open_idx) = h.note_open
        && let Some((_, note)) = h.prod.notes.iter().find(|(idx, _)| *idx == open_idx)
    {
        draw_icon_btn(h, p, r(34., 442., 24., 24.), Hit::NoteBack, GLYPH_BACK, 10., hits);
        let title = model::note_title(note);
        p.text(&title, r(62., 442., 196., 24.), &TextStyle { size: 13., weight: 700, color: PAPER, ..Default::default() });
        draw_icon_btn(h, p, r(264., 442., 24., 24.), Hit::NoteOpenFull, GLYPH_FULL, 11., hits);

        let body = NOTES_BODY_RECT;
        let lines = model::parse_note_lines(&note.text);
        if lines.is_empty() {
            p.text(tr("Write something down…"), r(body.x + 2., body.y + 8., body.w - 4., 24.), &TextStyle { size: 12., color: STEEL, ..Default::default() });
        } else {
            const LINE_H: f32 = 22.;
            let total = lines.len() as f32 * LINE_H;
            let scroll = model::clamp_scroll(h.note_scroll, total, body.h);
            p.push_clip(body);
            for (li, line) in lines.iter().enumerate() {
                let row = r(body.x, body.y + li as f32 * LINE_H - scroll, body.w - 6., LINE_H);
                if row.y + row.h <= body.y || row.y >= body.y + body.h {
                    continue;
                }
                match line.kind {
                    LineKind::Heading(_) => {
                        p.text(&line.content, r(row.x + 2., row.y, row.w - 4., row.h), &TextStyle { size: 13., weight: 700, color: GOLD, ..Default::default() });
                    }
                    LineKind::Checklist { checked } => {
                        let hit = Hit::NoteCheck(li);
                        let over = h.hover == Some(hit);
                        if over {
                            p.round_rect(row, 6., ROW_HOT);
                        }
                        p.icon(if checked { GLYPH_TICKED } else { GLYPH_OPEN }, r(row.x + 2., row.y, 18., row.h), 12., if checked { GOLD } else { PAPER });
                        p.text(
                            &line.content,
                            r(row.x + 24., row.y, (row.w - 26.).max(0.), row.h),
                            &TextStyle { size: 12., color: if checked { STEEL } else { PAPER }, ..Default::default() },
                        );
                        let top = row.y.max(body.y);
                        let bot = (row.y + row.h).min(body.y + body.h);
                        if bot > top {
                            hits.push((hit, r(row.x, top, row.w, bot - top)));
                        }
                    }
                    LineKind::Bullet => {
                        p.text("•", r(row.x + 4., row.y, 12., row.h), &TextStyle { size: 12., weight: 700, color: MATTE_GOLD, ..Default::default() });
                        p.text(&line.content, r(row.x + 18., row.y, (row.w - 20.).max(0.), row.h), &TextStyle { size: 12., color: PAPER, ..Default::default() });
                    }
                    LineKind::Numbered(n) => {
                        p.text(&format!("{n}."), r(row.x + 2., row.y, 20., row.h), &TextStyle { size: 11.5, weight: 600, color: MATTE_GOLD, ..Default::default() });
                        p.text(&line.content, r(row.x + 24., row.y, (row.w - 26.).max(0.), row.h), &TextStyle { size: 12., color: PAPER, ..Default::default() });
                    }
                    LineKind::Plain => {
                        if !line.content.trim().is_empty() {
                            p.text(&line.content, r(row.x + 2., row.y, row.w - 4., row.h), &TextStyle { size: 12., color: PAPER, ..Default::default() });
                        }
                    }
                }
            }
            p.pop_clip();
            if let Some((ty, th)) = thumb(body.h, total, scroll) {
                p.round_rect(r(body.x + body.w - THUMB_W, body.y + ty, THUMB_W, th), THUMB_W / 2., fade(STEEL, 130));
            }
        }
        return;
    }

    // List header
    p.text(&format!("♣  {}", tr("Notes")), r(36., 442., 164., 26.), &TextStyle { size: 14., weight: 700, color: PAPER, ..Default::default() });
    if !h.prod.notes.is_empty() {
        p.text(&h.prod.notes.len().to_string(), r(204., 444., 54., 22.), &TextStyle { size: 11.5, weight: 600, color: STEEL, align: Align::Right, ..Default::default() });
    }
    draw_icon_btn(h, p, r(264., 442., 24., 24.), Hit::NoteOpenFull, GLYPH_FULL, 11., hits);

    let note_badge = if h.input == model::InputTarget::Note && !h.note_input.trim().is_empty() { Some((tr("Enter"), GOLD)) } else { None };
    draw_input(h, p, r(34., 474., 254., 30.), Hit::NoteInput, model::InputTarget::Note, &h.note_input, tr("Quick note…"), note_badge, hits);

    let list = r(34., 510., 254., 160.);
    if h.prod.notes_loading {
        p.text(tr("Loading notes…"), r(list.x + 2., list.y + 8., list.w - 4., 24.), &TextStyle { size: 12., color: STEEL, ..Default::default() });
        return;
    }
    if h.prod.notes_problem {
        p.round_rect(r(list.x, list.y + 4., list.w, 60.), 9., fade(DANGER, 36));
        p.text(
            tr("Notes could not be read. The original file has not been changed."),
            r(list.x + 8., list.y + 8., list.w - 16., 30.),
            &TextStyle { size: 11., color: PAPER, ellipsis: false, ..Default::default() },
        );
        let retry = r(list.x + list.w - 72., list.y + 38., 64., 22.);
        p.round_rect(retry, 6., ROW_HOT);
        p.round_rect_stroke(retry, 6., 1., GOLD);
        label(p, tr("Retry"), retry, 11., PAPER);
        hits.push((Hit::NoteRetry, retry));
        return;
    }
    if let Some(err) = h.note_error {
        p.text(tr(err), r(list.x + 2., list.y, list.w - 4., 18.), &TextStyle { size: 11., color: DANGER, ..Default::default() });
    }
    if h.prod.notes.is_empty() {
        p.text(tr("Write something down…"), r(list.x + 2., list.y + 8., list.w - 4., 24.), &TextStyle { size: 12., color: STEEL, ..Default::default() });
        return;
    }

    const ROW_H: f32 = 38.;
    const ROW_GAP: f32 = 3.;
    let total = h.prod.notes.len() as f32 * (ROW_H + ROW_GAP) - ROW_GAP;
    let scroll = model::clamp_scroll(h.note_scroll, total, list.h);
    let now_ms = crate::time::now_unix_ms();
    p.push_clip(list);
    for (idx, (_, note)) in h.prod.notes.iter().enumerate() {
        let row = r(list.x, list.y + idx as f32 * (ROW_H + ROW_GAP) - scroll, list.w - 6., ROW_H);
        if row.y + row.h <= list.y || row.y >= list.y + list.h {
            continue;
        }
        let hit = Hit::NoteSelect(idx);
        let over = h.hover == Some(hit);
        let down = h.pressed == Some(hit);
        let card_r = if down { row.inset(1.) } else { row };
        p.round_rect(card_r, 8., if over || down { ROW_HOT } else { ROW_BG });
        if over || down {
            p.round_rect_stroke(card_r, 8., 1., GOLD);
        }
        let (title, snippet, checks) = model::note_summary(note);
        let age = if now_ms - note.at_ms < 60_000 { tr("now").into() } else { crate::time::relative_time(now_ms, note.at_ms) };
        let age_st = TextStyle { size: 10.5, color: STEEL, align: Align::Right, ..Default::default() };
        let aw = p.text_width(&age, &age_st).ceil().min(48.) + 4.;
        p.text(&title, r(card_r.x + 8., card_r.y + 3., (card_r.w - 16. - aw).max(0.), 17.), &TextStyle { size: 12., weight: 600, color: PAPER, ..Default::default() });
        p.text(&age, r(card_r.x + card_r.w - aw - 8., card_r.y + 3., aw, 17.), &age_st);

        if let Some((done, total)) = checks {
            p.icon(GLYPH_TICKED, r(card_r.x + 8., card_r.y + 19., 12., 15.), 10., MATTE_GOLD);
            let sub = if snippet.is_empty() { format!("{done}/{total}") } else { format!("{done}/{total} · {snippet}") };
            p.text(&sub, r(card_r.x + 23., card_r.y + 19., (card_r.w - 31.).max(0.), 15.), &TextStyle { size: 10.5, color: STEEL, ..Default::default() });
        } else {
            let sub = if snippet.is_empty() { tr("Saved just now").into() } else { snippet };
            p.text(&sub, r(card_r.x + 8., card_r.y + 19., card_r.w - 16., 15.), &TextStyle { size: 10.5, color: STEEL, ..Default::default() });
        }
        let top = row.y.max(list.y);
        let bot = (row.y + row.h).min(list.y + list.h);
        if bot > top {
            hits.push((hit, r(row.x, top, row.w, bot - top)));
        }
    }
    p.pop_clip();
    if let Some((ty, th)) = thumb(list.h, total, scroll) {
        p.round_rect(r(list.x + list.w - THUMB_W, list.y + ty, THUMB_W, th), THUMB_W / 2., fade(STEEL, 130));
    }
}

fn draw_todo_card(h: &Desktop, p: &mut Painter, hits: &mut Vec<(Hit, RectF)>) {
    let box_rect = r(1142., 78., 274., 602.);
    draw_panel_shell(p, box_rect, CHERRY);

    let (rows, open_count, done_count) = model::todo_rows(&h.prod.todos, h.todo_filter, h.todo_show_done);
    let total_count = h.prod.todos.len();

    // Header
    p.text(&format!("♥  {}", tr("Todo")), r(1154., 86., 104., 26.), &TextStyle { size: 14., weight: 700, color: PAPER, ..Default::default() });
    p.text(&format!("{done_count} / {total_count}"), r(1258., 88., 48., 22.), &TextStyle { size: 11.5, weight: 600, color: STEEL, align: Align::Right, ..Default::default() });

    let filter_rect = r(1312., 88., 60., 24.);
    let over_f = h.hover == Some(Hit::TodoFilter);
    let down_f = h.pressed == Some(Hit::TodoFilter);
    p.round_rect(filter_rect, 7., if h.todo_filter == model::TodoFilter::All { CHERRY } else { ROW_BG });
    p.round_rect_stroke(filter_rect, 7., 1., if over_f || down_f { GOLD } else { EDGE });
    label(p, tr(if h.todo_filter == model::TodoFilter::Open { "Open" } else { "All" }), filter_rect, 11., PAPER);
    hits.push((Hit::TodoFilter, filter_rect));

    draw_icon_btn(h, p, r(1378., 88., 24., 24.), Hit::TodoOpenFull, GLYPH_FULL, 11., hits);

    // Progress meter
    let meter = r(1154., 118., 250., 4.);
    p.round_rect(meter, 2., fade(EDGE, 160));
    if total_count > 0 && done_count > 0 {
        p.round_rect(r(meter.x, meter.y, meter.w * (done_count as f32 / total_count as f32), meter.h), 2., GOLD);
    }

    let now = crate::calendar::remind::now();
    let todo_badge = if h.input == model::InputTarget::Todo && !h.todo_input.trim().is_empty() { Some((tr("Enter"), GOLD)) } else { None };
    draw_input(
        h,
        p,
        r(1152., 130., 254., 32.),
        Hit::TodoInput,
        model::InputTarget::Todo,
        &h.todo_input,
        tr("Add a task, e.g. Pay rent friday"),
        todo_badge,
        hits,
    );

    // Fixed sub-hint / summary strip (never shifts task list)
    let sub_rect = r(1156., 164., 246., 18.);
    if let Some(err) = h.todo_error {
        p.text(tr(err), sub_rect, &TextStyle { size: 11., weight: 600, color: DANGER, ..Default::default() });
    } else if h.input == model::InputTarget::Todo && !h.todo_input.trim().is_empty() {
        if let Some((_, Some(due))) = crate::todo::parse(&h.todo_input, now) {
            p.text(&crate::calendar::remind::when_text(due, now), sub_rect, &TextStyle { size: 11., weight: 600, color: GOLD, ..Default::default() });
        } else {
            p.text(tr("Enter"), sub_rect, &TextStyle { size: 11., color: STEEL, ..Default::default() });
        }
    } else {
        let (late, today_due) = model::todo_summary(&h.prod.todos, now);
        if late > 0 {
            p.text(&format!("{} · {late}", tr("Overdue")), sub_rect, &TextStyle { size: 11., weight: 600, color: DANGER, ..Default::default() });
        } else if today_due > 0 {
            p.text(&format!("{} · {today_due}", tr("Today")), sub_rect, &TextStyle { size: 11., weight: 600, color: GOLD, ..Default::default() });
        } else if open_count > 0 {
            p.text(&format!("{} · {open_count}", tr("Open")), sub_rect, &TextStyle { size: 11., color: STEEL, ..Default::default() });
        }
    }

    p.round_rect(r(1154., 184., 250., 1.), 0.5, fade(EDGE, 180));

    let list = TODO_LIST_RECT;
    if let Some(problem) = h.prod.todo_problem {
        p.round_rect(r(list.x, list.y + 4., list.w, 56.), 9., fade(DANGER, 36));
        p.text(tr(problem), r(list.x + 8., list.y + 8., list.w - 86., 48.), &TextStyle { size: 11.5, color: PAPER, ellipsis: false, ..Default::default() });
        let retry = r(list.x + list.w - 72., list.y + 18., 64., 26.);
        p.round_rect(retry, 7., ROW_HOT);
        p.round_rect_stroke(retry, 7., 1., GOLD);
        label(p, tr("Retry"), retry, 11.5, PAPER);
        hits.push((Hit::TodoRetry, retry));
        return;
    }

    if rows.is_empty() {
        p.text(tr("Nothing to do"), r(list.x + 4., list.y + 12., list.w - 8., 24.), &TextStyle { size: 12.5, color: STEEL, align: Align::Center, ..Default::default() });
        return;
    }

    let row_h = |row: &model::TodoRow| -> f32 {
        match row {
            model::TodoRow::DoneToggle => 30.,
            model::TodoRow::Task(i) => {
                let t = &h.prod.todos[*i];
                if !t.done && t.due.is_some() { 42. } else { 32. }
            }
        }
    };
    const ROW_GAP: f32 = 4.;
    let total_h: f32 = rows.iter().map(row_h).sum::<f32>() + (rows.len().saturating_sub(1)) as f32 * ROW_GAP;
    let scroll = model::clamp_scroll(h.todo_scroll, total_h, list.h);

    p.push_clip(list);
    let mut y = list.y - scroll;
    for row_kind in &rows {
        let rh = row_h(row_kind);
        let row = r(list.x, y, list.w - 6., rh);
        y += rh + ROW_GAP;
        if row.y + row.h <= list.y || row.y >= list.y + list.h {
            continue;
        }
        let top = row.y.max(list.y);
        let bot = (row.y + row.h).min(list.y + list.h);
        match *row_kind {
            model::TodoRow::DoneToggle => {
                let fold_w = if h.todo_show_done { row.w - 72. } else { row.w };
                let over_fold = h.hover == Some(Hit::TodoShowDone);
                p.round_rect(r(row.x, row.y, fold_w, row.h), 7., if over_fold { ROW_HOT } else { fade(ROW_BG, 140) });
                p.icon(if h.todo_show_done { GLYPH_UNFOLDED } else { GLYPH_FOLDED }, r(row.x + 4., row.y, 20., row.h), 10., STEEL);
                p.text(&trf("{} done", &[&done_count]), r(row.x + 26., row.y, (fold_w - 30.).max(0.), row.h), &TextStyle { size: 11.5, weight: 600, color: STEEL, ..Default::default() });
                hits.push((Hit::TodoShowDone, r(row.x, top, fold_w, bot - top)));

                if h.todo_show_done {
                    let clr = r(row.x + row.w - 66., row.y + 3., 66., row.h - 6.);
                    let over_c = h.hover == Some(Hit::TodoClearDone);
                    p.round_rect(clr, 7., if h.todo_confirm_clear { RED } else if over_c { ROW_HOT } else { ROW_BG });
                    p.round_rect_stroke(clr, 7., 1., if h.todo_confirm_clear || over_c { GOLD } else { EDGE });
                    label(p, if h.todo_confirm_clear { tr("Clear?") } else { tr("Clear") }, clr, 11., PAPER);
                    let ctop = clr.y.max(list.y);
                    let cbot = (clr.y + clr.h).min(list.y + list.h);
                    if cbot > ctop {
                        hits.push((Hit::TodoClearDone, r(clr.x, ctop, clr.w, cbot - ctop)));
                    }
                }
            }
            model::TodoRow::Task(idx) => {
                let t = &h.prod.todos[idx];
                let tog = Hit::TodoToggle(idx);
                let rem = Hit::TodoRemove(idx);
                let over_row = h.hover == Some(tog) || h.hover == Some(rem);
                let down = h.pressed == Some(tog);
                let card_r = if down { row.inset(1.) } else { row };
                p.round_rect(card_r, 8., if over_row || down { ROW_HOT } else if t.done { fade(ROW_BG, 130) } else { ROW_BG });
                if over_row || down {
                    p.round_rect_stroke(card_r, 8., 1., fade(GOLD, 210));
                } else if t.done {
                    p.round_rect(r(card_r.x + 1., card_r.y + 6., 2., (card_r.h - 12.).max(0.)), 1., MATTE_GOLD);
                }

                let tick = r(card_r.x + 4., card_r.y, 24., if !t.done && t.due.is_some() { 24. } else { card_r.h });
                p.icon(if t.done { GLYPH_TICKED } else { GLYPH_OPEN }, tick, 13., if t.done { GOLD } else { PAPER });

                let rm_w = 24.;
                let text_x = card_r.x + 30.;
                let text_w = (card_r.w - 34. - rm_w).max(0.);
                let has_due = !t.done && t.due.is_some();
                p.text(
                    &t.text,
                    r(text_x, card_r.y + if has_due { 3. } else { 0. }, text_w, if has_due { 19. } else { card_r.h }),
                    &TextStyle { size: 12.5, weight: if t.done { 400 } else { 500 }, color: if t.done { STEEL } else { PAPER }, ..Default::default() },
                );
                if let Some(due) = t.due.filter(|_| !t.done) {
                    let late = overdue(t, now);
                    let due_day = due.div_euclid(crate::calendar::words::DAY_MIN);
                    let is_today = due_day == now.div_euclid(crate::calendar::words::DAY_MIN);
                    let col = if late { DANGER } else if is_today { GOLD } else { STEEL };
                    let due_str = crate::calendar::remind::when_text(due, now);
                    p.text(&due_str, r(text_x, card_r.y + 21., text_w, 16.), &TextStyle { size: 10.5, weight: if late || is_today { 600 } else { 400 }, color: col, ..Default::default() });
                }

                let rm_rect = r(card_r.x + card_r.w - rm_w, card_r.y, rm_w, card_r.h);
                let over_rm = h.hover == Some(rem);
                p.icon(GLYPH_REMOVE, rm_rect, 9.5, if over_rm { DANGER } else { fade(STEEL, if over_row { 220 } else { 110 }) });

                hits.push((tog, r(row.x, top, row.w - rm_w, bot - top)));
                hits.push((rem, r(rm_rect.x, top, rm_w, bot - top)));
            }
        }
    }
    p.pop_clip();
    if let Some((ty, th)) = thumb(list.h, total_h, scroll) {
        p.round_rect(r(list.x + list.w - THUMB_W, list.y + ty, THUMB_W, th), THUMB_W / 2., fade(STEEL, 130));
    }
}

pub(super) fn paint(h: &Desktop, p: &mut Painter, hits: &mut Vec<(Hit, RectF)>) {
    if h.folded {
        let fold = r(0., 0., 195., 52.);
        p.round_rect(fold, 9., INK);
        label(p, "♠  DESKMATE   +", fold, 17., GOLD);
        hits.push((Hit::Fold, fold));
        return;
    }
    let (ox, oy) = h.offset;
    let (dx, dy) = if h.motion { ((720. - h.point.0).clamp(-720., 720.) / 45., (405. - h.point.1).clamp(-405., 405.) / 36.) } else { (0., 0.) };
    p.scaled_image(&h.wall, r(-20. + dx, -18. + dy, 1480. + 2. * ox, 846. + 2. * oy));
    p.moved(ox, oy, |p| {
        for j in 1..115 {
            let x = 720. + 698. * (j as f32 * 341.).sin() + dx;
            if (x - 720.).abs() > 510. {
                let y = 405. + 390. * (j as f32 * 197.).cos() + dy;
                if j % 6 == 0 {
                    label(p, "✦", r(x, y, 18., 18.), 14., GOLD)
                } else {
                    p.circle(x, y, 1.3, C(255, 223, 178, 139))
                }
            }
        }

        // Productivity side wings
        draw_calendar_card(h, p, hits);
        draw_notes_card(h, p, hits);
        draw_todo_card(h, p, hits);

        // Center clock & date
        clock(p, &h.minute);
        let date = &h.date;
        label(p, &format!("✦    {date}    ✦"), r(340., 162., 760., 32.), 15.5, PAPER);
        label(p, "♦  ARCADE ACE", r(24., 696., 180., 40.), 16., PAPER);

        // Center & global static controls
        for (action, rect) in static_controls(h) {
            let active = matches!(action, Hit::Tab(i) if i == h.tab && h.query.is_empty());
            let over = h.hover == Some(action);
            let down = h.pressed == Some(action);
            let rect_drawn = if down { rect.inset(3.) } else { rect };
            if action == Hit::Search {
                let search_active = h.input == model::InputTarget::Search;
                let focused = search_active && h.focus;
                p.round_rect(rect_drawn, 10., if down { RED } else { INK });
                p.round_rect_stroke(rect_drawn, 10., 2., if over || down || focused { GOLD } else if search_active { MATTE_GOLD } else { EDGE });
                label(p, "Ctrl K", r(rect_drawn.x + rect_drawn.w - 78., rect_drawn.y, 70., rect_drawn.h), 14.5, STEEL);
                let text = if h.query.is_empty() { format!("⌕   {}…", tr("Search")) } else { h.query.clone() };
                let text_rect = r(rect_drawn.x + 20., rect_drawn.y, rect_drawn.w - 102., rect_drawn.h);
                let st = TextStyle { size: 17., weight: 600, color: if h.query.is_empty() { STEEL } else { PAPER }, ..Default::default() };
                p.text(&text, text_rect, &st);
                if focused {
                    let tw = if h.query.is_empty() { 0. } else { p.text_width(&h.query, &st).ceil().min(text_rect.w - 2.) };
                    if !h.query.is_empty() {
                        p.round_rect(r(text_rect.x + tw + 1., text_rect.y + (text_rect.h - 18.) / 2., 1.8, 18.), 0.9, GOLD);
                    }
                }
                hits.push((action, rect));
                continue;
            }
            p.round_rect(rect_drawn, 10., if active || down { RED } else { INK });
            p.round_rect_stroke(rect_drawn, 10., 2., if over || down { GOLD } else { EDGE });
            let name = match action {
                Hit::Fold => "♠  DESKMATE   −".to_owned(),
                Hit::Tab(i) => format!("{}  {}", ["♥", "♠", "♦"][i], [tr("Favorites"), tr("Work"), tr("Entertainment")][i]),
                Hit::Prev => "‹".into(),
                Hit::Next => "›".into(),
                _ => continue,
            };
            label(
                p,
                &name,
                rect_drawn.inset(3.),
                if matches!(action, Hit::Prev | Hit::Next) { 32. } else { 15.5 },
                if over || action == Hit::Fold { GOLD } else { PAPER },
            );
            hits.push((action, rect));
        }

        // Playing card app deck
        if h.order.is_empty() {
            label(p, if h.loaded { tr("No matching apps") } else { tr("One moment") }, r(360., 400., 720., 80.), 22., PAPER)
        } else {
            let blend = h.blend();
            for i in 0..h.shown().len() {
                if i != h.sel {
                    card(h, p, i, blend)
                }
            }
            card(h, p, h.sel, blend);
            if h.order.len() > 5 {
                label(p, &format!("{} / {}", h.page + 1, h.order.len().div_ceil(5)), r(610., 684., 220., 28.), 15., PAPER)
            }
        }

        // Top-right feedback toast
        let msg = if h.pending.is_some() { Some(tr("Opening…")) } else { h.message.as_ref().map(|a| a.0.as_str()) };
        if let Some(msg) = msg {
            let b = r(1080., 20., 336., 44.);
            p.round_rect(b, 9., INK);
            p.round_rect_stroke(b, 9., 2., GOLD);
            label(p, msg, b.inset(5.), 15.5, PAPER)
        }
    })
}
