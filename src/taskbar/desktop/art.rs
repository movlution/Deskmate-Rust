use super::*;
use crate::{
    config::Rgba as C,
    ui::painter::{Painter, TextStyle, Align},
};
const PAPER: C = C(248, 237, 207, 255);
const INK: C = C(28, 31, 50, 255);
const GOLD: C = C(255, 204, 107, 255);
const RED: C = C(173, 48, 71, 255);
const EDGE: C = C(84, 88, 110, 255);
fn r(x: f32, y: f32, w: f32, h: f32) -> RectF {
    RectF { x, y, w, h }
}
fn label(p: &mut Painter, s: &str, b: RectF, size: f32, color: C) {
    p.text(s, b, &TextStyle { size, weight: 700, align: Align::Center, color, ..Default::default() })
}
pub(super) fn wall(dev: &RenderDevice) -> Result<ID2D1Bitmap1> {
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
    upload_pbgra(dev, 600, 338, &px)
}
pub(super) fn controls(h: &Desktop) -> Vec<(Hit, RectF)> {
    let mut v =
        vec![(Hit::Fold, r(28., 20., 186., 45.)), (Hit::Search, r(455., 261., 530., 56.)), (Hit::Sound, r(1100., 696., 155., 40.)), (Hit::Refresh, r(1266., 696., 136., 40.))];
    for i in 0..3 {
        v.push((Hit::Tab(i), r(470. + i as f32 * 168., 644., 162., 48.)))
    }
    if h.order.len() > 5 {
        v.extend([(Hit::Prev, r(155., 465., 52., 60.)), (Hit::Next, r(1233., 465., 52., 60.))]);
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
                        p.round_rect(r(x + (if id == 10 { 1 } else { 4 } - j) as f32 * 11., 108. + dy + y as f32 * 11., 11.2, 11.2), 0., c)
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
        p.scaled_image_alpha(icon, r(-40., y, 80., 80.), alpha)
    } else {
        label(p, &a.0.chars().take(1).collect::<String>(), r(-40., y, 80., 80.), 50., color)
    }
    label(p, &a.0, r(-72., 31., 144., 36.), if a.0.len() > 12 { 15. } else { 18. }, color);
}
fn card(h: &Desktop, p: &mut Painter, i: usize, blend: f32) {
    let index = h.shown()[i];
    let b = h.pose(i);
    let hot = i == h.sel;
    let punch = h.impact(i);
    let face = r(-83., -113., 166., 226.);
    p.moved(b.x, b.y, |p| {
        p.rotated(0., 0., b.angle, |p| {
            p.scaled(0., 0., b.w, b.h, |p| {
                p.round_rect(r(-85., -105., 170., 233.), 13., C(8, 10, 24, 210));
                p.round_rect(r(-83., -106., 166., 226.), 11., if hot { RED } else { C(155, 137, 111, 255) });
                if hot {
                    p.round_rect(face.inset(-5.), 15., GOLD)
                }
                p.round_rect(face, 11., INK);
                p.round_rect(face.inset(4.), 8., if b.back { C(52, 66, 110, 255) } else { PAPER });
                p.round_rect_stroke(face.inset(9.), 6., 2., C(204, 169, 112, 255));
                if b.back {
                    for x in -3..=3 {
                        for y in -5..=5 {
                            label(p, "♦", r(x as f32 * 19. - 9., y as f32 * 17. - 9., 18., 18.), 15., C(95, 113, 162, 255));
                        }
                    }
                    label(p, "♠", face, 87., GOLD);
                    return;
                }
                for j in 0..49 {
                    p.round_rect(r(-72., -96. + j as f32 * 4., 144., 1.), 0., C(95, 52, 26, 16))
                }
                let c = if i % 2 == 0 { INK } else { RED };
                for angle in [0., 180.] {
                    p.rotated(0., 0., angle, |p| {
                        label(p, ["A", "K", "Q", "J", "10"][i], r(-71., -100., 30., 23.), 20., c);
                        label(p, ["♠", "♥", "♣", "♦", "♠"][i], r(-71., -79., 30., 21.), 20., c);
                    })
                }
                let y = -55. - 12. * (punch * std::f32::consts::PI).sin();
                let old = h.fade.as_ref().and_then(|(_, v)| v.get(i)).copied();
                if let Some(prev) = old
                    && prev != index
                {
                    ink(h, p, prev, y, 1. - blend);
                }
                ink(h, p, index, y, if old == Some(index) { 1. } else { blend });
                let shine = h.elapsed(h.change) / 445.;
                if hot && shine < 1. {
                    p.push_clip(face.inset(6.));
                    p.rotated(0., 0., 24., |p| p.round_rect(r(-149. + shine * 298., -150., 27., 300.), 0., C(255, 255, 255, 90)));
                    p.pop_clip()
                }
            })
        })
    });
    if punch < 1. {
        let fade = (255. * (1. - punch)) as u8;
        let ring = r(b.x - 90., b.y - 122., 180., 244.).inset(-punch * 30.);
        p.round_rect_stroke(ring, 16., 3., C(255, 210, 106, fade));
        for j in 0..20 {
            let (s, c) = (j as f32 * 2.4).sin_cos();
            let d = (punch * 1.5).min(1.) * (68. + (j % 5) as f32 * 9.);
            let mut color = [GOLD, PAPER, C(99, 239, 220, 255), C(255, 112, 143, 255)][j % 4];
            color.3 = fade;
            label(p, ["✦", "♦", "▪", "✧"][j % 4], r(b.x + c * (84. + d) - 17., b.y + s * (112. + d) - 17. + punch * 23., 34., 34.), 25. - punch * 10., color);
        }
    }
}
pub(super) fn paint(h: &Desktop, p: &mut Painter) {
    if h.folded {
        p.round_rect(r(0., 0., 195., 52.), 9., INK);
        label(p, "♠  DESKMATE   +", r(0., 0., 195., 52.), 17., GOLD);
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
                if j % 6 == 0 { label(p, "✦", r(x, y, 18., 18.), 14., GOLD) } else { p.circle(x, y, 1.3, C(255, 223, 178, 139)) }
            }
        }
        clock(p, &h.minute);
        let date = &h.date;
        label(p, &format!("✦    {date}    ✦"), r(400., 202., 640., 38.), 17., PAPER);
        label(p, "♦  ARCADE ACE", r(26., 696., 180., 40.), 16., PAPER);
        for (action, rect) in controls(h) {
            let active = matches!(action,Hit::Tab(i) if i==h.tab&&h.query.is_empty());
            let over = h.hover == Some(action);
            let down = h.pressed == Some(action);
            let rect = if down { rect.inset(3.) } else { rect };
            p.round_rect(rect, 10., if active || down { RED } else { INK });
            p.round_rect_stroke(rect, 10., 2., if over || down || action == Hit::Search && h.focus { GOLD } else { EDGE });
            let name = match action {
                Hit::Fold => "♠  DESKMATE   −".to_owned(),
                Hit::Tab(i) => format!("{}  {}", ["♥", "♠", "♦"][i], [tr("Favorites"), tr("Work"), tr("Entertainment")][i]),
                Hit::Search => {
                    label(p, "Ctrl K", r(906., rect.y, 72., rect.h), 15., PAPER);
                    let text = if h.query.is_empty() { format!("⌕   {}…", tr("Search")) } else { h.query.clone() };
                    p.text(&text, r(477., rect.y, 420., rect.h), &TextStyle { size: 18., weight: 600, color: PAPER, ..Default::default() });
                    continue;
                }
                Hit::Sound => format!("♪ {} · {}", tr("Sound"), tr(if h.sound { "On" } else { "Off" })),
                Hit::Refresh => format!("↻  {}", tr("Refresh")),
                Hit::Prev => "‹".into(),
                Hit::Next => "›".into(),
                Hit::Card(_) => continue,
            };
            label(p, &name, rect.inset(3.), if matches!(action, Hit::Prev | Hit::Next) { 35. } else { 16. }, if over || action == Hit::Fold { GOLD } else { PAPER });
        }
        if h.order.is_empty() {
            label(p, if h.loaded { tr("No matching apps") } else { tr("One moment") }, r(350., 423., 740., 80.), 22., PAPER)
        } else {
            let blend = h.blend();
            for i in 0..h.shown().len() {
                if i != h.sel {
                    card(h, p, i, blend)
                }
            }
            card(h, p, h.sel, blend);
            if h.order.len() > 5 {
                label(p, &format!("{} / {}", h.page + 1, h.order.len().div_ceil(5)), r(610., 695., 220., 30.), 15., PAPER)
            }
        }
        let msg = if h.pending.is_some() { Some(tr("Opening…")) } else { h.message.as_ref().map(|a| a.0.as_str()) };
        if let Some(msg) = msg {
            let b = r(1000., 205., 390., 42.);
            p.round_rect(b, 9., INK);
            p.round_rect_stroke(b, 9., 2., GOLD);
            label(p, msg, b.inset(5.), 16., PAPER)
        }
    })
}
