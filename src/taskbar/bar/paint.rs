//! Drawing a bar's picture: the app buttons with their pills and badges,
//! the Windows logo, the tray buttons, the hover and the highlight.

use super::*;

/// How the dock is drawn; `hair` is one physical pixel (DIP).
pub(super) struct Look<'a> {
    pub(super) theme: &'a Theme,
    pub(super) side: Side,
    pub(super) lens: Lens,
    pub(super) hair: f32,
    /// Cells in motion, and how each is drawn just now.
    pub(super) poses: Vec<(RectF, Pose)>,
    /// The app icons and the Windows logo are drawn elsewhere (`paint_lifted`),
    /// where they can stand out of the dock.
    pub(super) lifted: bool,
    pub(super) style: Style,
}

impl Look<'_> {
    /// An icon may extend outside its cell only on the *published* detached
    /// layer. The main surface is clipped to the panel, so always paint the
    /// complete resting artwork there, including on a failed overlay upload.
    pub(super) fn contain_icons(&mut self) {
        self.lifted = false;
        self.lens = Lens::default();
        self.poses.clear();
    }

    /// How much an icon in `cell` has grown: its size, and the pointer.
    fn zoom(&self, cell: RectF) -> f32 {
        let (centre, len) = if self.side.is_vertical() { (cell.y + cell.h / 2.0, cell.h) } else { (cell.x + cell.w / 2.0, cell.w) };
        let pose = self.pose(cell);
        super::super::ripple::zoom(self.lens.scale(centre, len) * pose.scale, pose.ripple)
    }

    /// How the icon in `cell` moves just now.
    fn pose(&self, cell: RectF) -> Pose {
        self.poses.iter().filter(|(r, _)| *r == cell).fold(Pose::REST, |a, (_, p)| a.with(*p))
    }

    /// The cell's middle along the dock, and its length.
    fn along(&self, cell: RectF) -> (f32, f32) {
        if self.side.is_vertical() { (cell.y + cell.h / 2.0, cell.h) } else { (cell.x + cell.w / 2.0, cell.w) }
    }

    /// How far the lens has lifted the icon in `cell` (0..1).
    fn hovered(&self, cell: RectF) -> f32 {
        let (centre, len) = self.along(cell);
        if self.lens.growth <= 0.0 { 0.0 } else { ((self.lens.scale(centre, len) - 1.0) / self.lens.growth).clamp(0.0, 1.0) }
    }

    /// How far the icon in `cell` leans away from the pointer (degrees,
    /// clockwise), fanned out like cards in a hand; none unless `cards`.
    fn tilt(&self, cell: RectF) -> f32 {
        if !self.style.cards || self.lens.strength <= 0.0 {
            return 0.0;
        }
        let (centre, len) = self.along(cell);
        let off = (centre - self.lens.at) / len;
        // Fanning out: the foot stays, so the far sides of the docks turn the other way.
        let sign = if matches!(self.side, Side::Top | Side::Right) { -1.0 } else { 1.0 };
        let fade = 1.0 - (off.abs() - FAN_REACH).clamp(0.0, 1.0);
        sign * off.clamp(-FAN_REACH, FAN_REACH) * FAN_DEG * self.lens.eased() * fade
    }
}

/// How far the cards fan out, in buttons either side, and how much each leans.
const FAN_REACH: f32 = 2.0;
const FAN_DEG: f32 = 5.0;
/// How much higher a card under the pointer is lifted (DIP).
const CARD_RISE: f32 = 4.0;
/// A card's white edge round a lifted icon (DIP), and the shadow under it.
const CARD_EDGE: f32 = 1.5;
const CARD_SHADOW: Rgba = Rgba(0, 0, 0, 0x50);
use crate::taskbar::gold::{CARD_BACK, CARD_GOLD, COIN_TEXT, GOLD, GOLD_LIGHT};
/// A running app's chip (DIP across), and the colours they come in.
const CHIP: f32 = 6.0;
const CHIPS: [Rgba; 5] = [Rgba(0xD6, 0x45, 0x45, 0xFF), Rgba(0x2F, 0x7D, 0xE1, 0xFF), Rgba(0x1C, 0x9C, 0x5A, 0xFF), Rgba(0x8B, 0x5C, 0xF6, 0xFF), Rgba(0xE0, 0x7B, 0x1A, 0xFF)];

/// Towards the middle of the screen from `side`, and along the dock.
fn ways(side: Side) -> ((f32, f32), (f32, f32)) {
    match side {
        Side::Bottom => ((0.0, -1.0), (1.0, 0.0)),
        Side::Top => ((0.0, 1.0), (1.0, 0.0)),
        Side::Left => ((1.0, 0.0), (0.0, 1.0)),
        Side::Right => ((-1.0, 0.0), (0.0, 1.0)),
    }
}

/// The middle of `r`'s side towards the screen's edge: where a card stands.
fn foot(r: RectF, side: Side) -> (f32, f32) {
    match side {
        Side::Bottom => (r.x + r.w / 2.0, r.y + r.h),
        Side::Top => (r.x + r.w / 2.0, r.y),
        Side::Left => (r.x, r.y + r.h / 2.0),
        Side::Right => (r.x + r.w, r.y + r.h / 2.0),
    }
}

/// Where an icon `size` large in `cell` is drawn: grown, lifted like a card
/// under the pointer and moved by its motion; and how far it leans about
/// its foot (degrees).
fn placed(cell: RectF, size: f32, look: &Look, pose: &Pose) -> (RectF, f32) {
    let r = lifted(cell, look.side, size, look.zoom(cell));
    let rise = if look.style.cards { CARD_RISE * look.hovered(cell) } else { 0.0 };
    let ((ix, iy), (ax, ay)) = ways(look.side);
    let (dx, dy) = (ix * (rise + pose.lift) + ax * pose.shift, iy * (rise + pose.lift) + ay * pose.shift);
    (RectF { x: r.x + dx, y: r.y + dy, ..r }, look.tilt(cell))
}

/// Draws `f` for something at `r` leaning `tilt` about its foot, turned
/// `pose.turn` about its middle and narrowed as it flips.
fn posed(p: &mut Painter, r: RectF, tilt: f32, pose: &Pose, side: Side, f: impl FnOnce(&mut Painter)) {
    let (fx, fy) = foot(r, side);
    let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    p.rotated(fx, fy, tilt, |p| p.rotated(cx, cy, pose.turn, |p| p.scaled(cx, cy, pose.width(), 1.0, f)));
}

/// A card's back filling `r`, `fade` of it showing.
fn card_back(p: &mut Painter, r: RectF, fade: f32) {
    let a = |c: Rgba| Rgba(c.0, c.1, c.2, (c.3 as f32 * fade) as u8);
    let radius = r.w * 0.18;
    p.round_rect(r, radius, a(CARD_BACK));
    let edge = (r.w * 0.06).max(1.0);
    p.round_rect_stroke(RectF { x: r.x + edge / 2.0, y: r.y + edge / 2.0, w: r.w - edge, h: r.h - edge }, radius, edge, a(CARD_GOLD));
    let d = r.w * 0.28;
    let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    p.rotated(cx, cy, 45.0, |p| p.round_rect(RectF { x: cx - d / 2.0, y: cy - d / 2.0, w: d, h: d }, d * 0.15, a(CARD_GOLD)));
}

/// An app's picture at `icon`, as a card when the casino lifts it: a white
/// edge and a shadow, `k` of them; its back when `face_down`.
fn card_mount(p: &mut Painter, icon: RectF, pose: &Pose, k: f32, look: &Look) -> bool {
    if pose.face_down() {
        card_back(p, grown(icon, icon.w * 0.08), pose.fade);
        return false;
    }
    if k > 0.0 {
        let ((ix, iy), _) = ways(look.side);
        let edge = CARD_EDGE * icon.w / ICON;
        let card = grown(icon, edge);
        let radius = icon.w * 0.25 + edge;
        let shadow = RectF { x: card.x - ix * 2.0 * k, y: card.y - iy * 2.0 * k, ..card };
        p.round_rect(shadow, radius, Rgba(0, 0, 0, (CARD_SHADOW.3 as f32 * k) as u8));
        p.round_rect(card, radius, Rgba(0xFB, 0xF7, 0xED, (0xF0 as f32 * k) as u8));
    }
    true
}

fn card_face(p: &mut Painter, icon: RectF, bmp: Option<&ID2D1Bitmap1>, pose: &Pose, k: f32, look: &Look) {
    if !card_mount(p, icon, pose, k, look) { return; }
    match bmp {
        Some(bmp) => p.scaled_image(bmp, icon),
        None => p.icon(GLYPH_APP, icon, icon.w * 0.8, look.theme.subtext),
    }
}

/// `r` made `by` larger on every side.
fn grown(r: RectF, by: f32) -> RectF {
    RectF { x: r.x - by, y: r.y - by, w: r.w + 2.0 * by, h: r.h + 2.0 * by }
}

/// A glint of gold running over `icon`, `at` of the way across.
fn glint(p: &mut Painter, icon: RectF, at: f32) {
    p.push_clip(icon);
    let w = icon.w * 0.22;
    let x = icon.x - icon.w * 0.4 + at * icon.w * 1.8;
    let cy = icon.y + icon.h / 2.0;
    p.rotated(x, cy, 25.0, |p| {
        p.round_rect(RectF { x: x - w, y: cy - icon.h, w: 2.0 * w, h: 2.0 * icon.h }, w, Rgba(0xFF, 0xF0, 0xBE, 0x46));
        p.round_rect(RectF { x: x - w / 3.0, y: cy - icon.h, w: w * 2.0 / 3.0, h: 2.0 * icon.h }, w / 3.0, Rgba(0xFF, 0xF4, 0xD0, 0xC8));
    });
    p.pop_clip();
}

/// One poker chip, `d` across, centred on (`x`, `y`); gold ones glow.
fn chip(p: &mut Painter, x: f32, y: f32, d: f32, c: Rgba, gold: bool) {
    let r = d / 2.0;
    if gold {
        p.glow(x, y, r * 2.2, Rgba(GOLD.0, GOLD.1, GOLD.2, 0x60));
    }
    p.circle(x, y, r, c);
    p.circle(x, y, r * 0.74, if gold { GOLD_LIGHT } else { Rgba(0xFF, 0xFF, 0xFF, 0xE6) });
    p.circle(x, y, r * 0.52, c);
}

/// Where a running app's chips go: their middles, the last on top. One for
/// a window, three stacked for more; inside the cell.
pub(super) fn chip_spots(cell: RectF, side: Side, grouped: bool) -> Vec<(f32, f32)> {
    let mark = pill_rect(cell, side, false, 1.0);
    let (mut x, mut y) = (mark.x + mark.w / 2.0, mark.y + mark.h / 2.0);
    let room = CHIP / 2.0 + 0.5;
    x = x.clamp(cell.x + room, cell.x + cell.w - room);
    y = y.clamp(cell.y + room, cell.y + cell.h - room);
    let n = if grouped { 3 } else { 1 };
    let (_, (ax, ay)) = ways(side);
    (0..n)
        .map(|j| {
            let off = (j as f32 - (n - 1) as f32 / 2.0) * CHIP * 0.75;
            (x + ax * off, y + ay * off)
        })
        .collect()
}

/// A chip colour of its own for each app.
fn chip_colour(key: &str) -> Rgba {
    let h = key.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    CHIPS[h as usize % CHIPS.len()]
}

pub(super) fn paint(p: &mut Painter, parts: &DockParts, body: RectF, scene: &BarScene, look: &Look) {
    let (theme, side, hair) = (look.theme, look.side, look.hair);
    // The background shares the painted frame with its icons. Glass blur
    // and themed shoulders can fill in above the same composition target.
    p.round_rect(body, 0.0, panel_underlay(theme.tint));
    // The glass catches the light on the side facing the middle of the
    // screen; the light follows the corners round and dies away there.
    let (lit, dark) = (rim_point(body, 0.0, 0.0, side), rim_point(body, DOCK_RADIUS, 0.0, side));
    p.fading_stroke(&rim_path(body, DOCK_RADIUS, hair / 2.0, side), hair, RIM, lit, dark);
    let start_zoom = look.zoom(parts.start);
    if scene.start_open {
        let back = Rgba(theme.text.0, theme.text.1, theme.text.2, ACTIVE_ALPHA);
        p.round_rect(highlight_rect(parts.start, side, start_zoom), HIGHLIGHT_RADIUS, back);
        if look.style.chips {
            let (x, y) = chip_spots(parts.start, side, false)[0];
            chip(p, x, y, CHIP, GOLD, true);
        } else {
            let mark = pill_rect(parts.start, side, true, start_zoom);
            p.round_rect(mark, PILL_THICK / 2.0, scene.accent);
        }
    }
    if !look.lifted {
        start_logo(p, parts.start, scene.accent, look);
    }
    if let (Some(cell), Some(mark @ (NotesMark::Active | NotesMark::Background))) = (parts.notes, scene.notes) {
        let active = mark == NotesMark::Active;
        // The real window owns the marker. Only artwork receives the landing wave.
        let (centre, len) = look.along(cell);
        let zoom = look.lens.scale(centre, len) * look.pose(cell).scale;
        if active {
            let back = Rgba(theme.text.0, theme.text.1, theme.text.2, ACTIVE_ALPHA);
            p.round_rect(highlight_rect(cell, side, zoom), HIGHLIGHT_RADIUS * zoom, back);
        }
        running_mark(p, cell, "Deskmate.Notes", active, false, scene.accent, look, zoom);
    }
    if !look.lifted && let Some(cell) = parts.notes {
        notes_icon(p, cell, scene, look);
    }
    if let (Some(cell), Some(mark @ (NotesMark::Active | NotesMark::Background))) = (parts.todo, scene.todo) {
        let active = mark == NotesMark::Active;
        let zoom = look.zoom(cell);
        if active {
            p.round_rect(highlight_rect(cell, side, zoom), HIGHLIGHT_RADIUS * zoom, Rgba(theme.text.0, theme.text.1, theme.text.2, ACTIVE_ALPHA));
        }
        running_mark(p, cell, "Deskmate.Todo", active, false, scene.accent, look, zoom);
    }
    if !look.lifted && let Some(cell) = parts.todo {
        todo_icon(p, cell, scene, look);
    }
    for (cell, t) in parts.tasks.iter().zip(&scene.tasks) {
        task(p, *cell, t, scene.accent, look);
    }
    if let Some(more) = parts.more {
        p.icon(GLYPH_MORE, more, ICON * 0.75, theme.text);
    }
    let faint = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, 0x50);
    let d = parts.divider;
    let line = if side.is_vertical() {
        RectF { x: d.x + d.w * 0.3, y: d.y + d.h / 2.0, w: d.w * 0.4, h: 1.0 }
    } else {
        RectF { x: d.x + d.w / 2.0, y: d.y + d.h * 0.3, w: 1.0, h: d.h * 0.4 }
    };
    if d.w > 0.0 && d.h > 0.0 {
        p.round_rect(line, 0.5, faint);
    }
    if let (Some(cell), Some(open)) = (parts.chevron, scene.chevron) {
        p.icon(chevron_glyph(side, open), cell, CHEVRON, theme.text);
    }
    for (cell, bmp) in parts.tray.iter().zip(&scene.tray) {
        super::super::traybar::paint_cell(p, *cell, bmp.as_ref(), theme.subtext);
    }
    if let (Some(cell), Some(m)) = (parts.mic, scene.mic) {
        let (glyph, color) = mic_look(m, scene.accent, theme);
        p.icon(glyph, cell, MIC_ICON, color);
    }
    if let (Some(cell), Some(net)) = (parts.wifi, scene.wifi) {
        let (glyph, color) = net_look(net, theme);
        p.icon(glyph, cell, STATUS_ICON, color);
    }
    if let (Some(cell), Some((level, muted))) = (parts.sound, scene.volume) {
        let color = if muted { theme.subtext } else { theme.text };
        p.icon(volume_glyph(level, muted), cell, STATUS_ICON, color);
    }
    if let (Some(cell), Some(level)) = (parts.battery, scene.battery) {
        battery(p, cell, level, theme, side.is_vertical());
    }
    if let (Some(cell), Some(now)) = (parts.clock, &scene.clock) {
        clock(p, cell, theme, now);
    }
    if let Some(cell) = parts.desktop.filter(|_| scene.desktop_line) {
        p.round_rect(desktop_mark(cell, side), 1.0, faint);
    }
}

/// The "Show desktop" strip's short line across the dock, like the divider.
fn desktop_mark(cell: RectF, side: Side) -> RectF {
    const W: f32 = 2.0;
    if side.is_vertical() {
        RectF { x: cell.x + cell.w * 0.35, y: cell.y + (cell.h - W) / 2.0, w: cell.w * 0.3, h: W }
    } else {
        RectF { x: cell.x + (cell.w - W) / 2.0, y: cell.y + cell.h * 0.35, w: W, h: cell.h * 0.3 }
    }
}

/// The app icons and the Windows logo on their own, for drawing above the
/// dock (see `Look::lifted`).
pub(super) fn paint_lifted(p: &mut Painter, parts: &DockParts, scene: &BarScene, look: &Look) {
    start_logo(p, parts.start, scene.accent, look);
    if let Some(cell) = parts.notes {
        notes_icon(p, cell, scene, look);
    }
    if let Some(cell) = parts.todo { todo_icon(p, cell, scene, look); }
    for (cell, t) in parts.tasks.iter().zip(&scene.tasks) {
        task_icon(p, *cell, t, look);
    }
}

/// A local checklist, painted through the same lift/card transform as other app artwork.
fn todo_icon(p: &mut Painter, cell: RectF, scene: &BarScene, look: &Look) {
    let pose = look.pose(cell);
    let (r, tilt) = placed(cell, ICON, look, &pose);
    let k = if look.style.cards { look.hovered(cell) } else { 0.0 };
    posed(p, r, tilt, &pose, look.side, |p| {
        if !card_mount(p, r, &pose, k, look) { return; }
        if let Some(bitmap) = &scene.todo_icon { p.scaled_image(bitmap, r); }
        else {
            p.round_rect(r, r.w * 0.22, Rgba(29, 121, 109, 255));
            let sheet = RectF { x: r.x + r.w * 0.20, y: r.y + r.h * 0.14, w: r.w * 0.60, h: r.h * 0.72 };
            p.round_rect(sheet, r.w * 0.10, Rgba(250, 248, 239, 255));
            for (dy, glyph) in [(0.22, '\u{E73A}'), (0.50, '\u{E739}')] {
                let line = RectF { x: sheet.x + sheet.w * 0.07, y: sheet.y + sheet.h * dy, w: sheet.w * 0.42, h: sheet.h * 0.25 };
                p.icon(glyph, line, sheet.w * 0.38, Rgba(29, 121, 109, 255));
                p.round_rect(RectF { x: sheet.x + sheet.w * 0.53, y: line.y + line.h * 0.45, w: sheet.w * 0.37, h: sheet.h * 0.055 }, 1.0, Rgba(49, 82, 79, 220));
            }
        }
        if let Some(at) = pose.sweep { glint(p, r, at); }
    });
}

/// A paper note, distinct from ordinary packaged app icons.
fn notes_icon(p: &mut Painter, cell: RectF, scene: &BarScene, look: &Look) {
    let pose = look.pose(cell);
    let (r, tilt) = placed(cell, ICON, look, &pose);
    let k = if look.style.cards { look.hovered(cell) } else { 0.0 };
    posed(p, r, tilt, &pose, look.side, |p| {
        if !card_mount(p, r, &pose, k, look) { return; }
        if let Some(bitmap) = &scene.notes_icon { p.scaled_image(bitmap, r); }
        else { notes_paper(p, r, scene.accent); }
        if let Some(at) = pose.sweep { glint(p, r, at); }
    });
}

fn notes_paper(p: &mut Painter, r: RectF, accent: Rgba) {
    let tin = |c: Rgba, alpha: u8| Rgba(c.0, c.1, c.2, alpha);
    p.round_rect(r, r.w * 0.23, tin(accent, 0xe8));
    let sheet = RectF { x: r.x + r.w * 0.20, y: r.y + r.h * 0.14, w: r.w * 0.60, h: r.h * 0.71 };
    p.round_rect(sheet, r.w * 0.09, Rgba(249, 247, 240, 255));
    for (dy, length) in [(0.26, 0.60), (0.45, 0.60), (0.64, 0.40)] {
        p.round_rect(RectF { x: sheet.x + sheet.w * 0.19, y: sheet.y + sheet.h * dy, w: sheet.w * length, h: sheet.h * 0.075 }, 1.0, Rgba(68, 62, 55, 210));
    }
}

/// Something `size` large at rest in `cell`, grown by `zoom`: it stays in
/// the middle along the dock and on its foot on the screen-edge side, so
/// it grows into the screen, out of the dock if it is large enough.
pub(super) fn lifted(cell: RectF, side: Side, size: f32, zoom: f32) -> RectF {
    let rest = centred(cell, size);
    let grown = size * zoom;
    let (x, y) = (rest.x + (size - grown) / 2.0, rest.y + (size - grown) / 2.0);
    match side {
        Side::Bottom => RectF { x, y: rest.y + size - grown, w: grown, h: grown },
        Side::Top => RectF { x, y: rest.y, w: grown, h: grown },
        Side::Left => RectF { x: rest.x, y, w: grown, h: grown },
        Side::Right => RectF { x: rest.x + size - grown, y, w: grown, h: grown },
    }
}

/// One app's button: its background when in front or flashing, its icon
/// (or a plain app glyph), and the running pill.
pub(super) fn task(p: &mut Painter, cell: RectF, t: &TaskCell, accent: Rgba, look: &Look) {
    let (theme, side) = (look.theme, look.side);
    let back = if t.flashing && look.style.casino {
        Some(Rgba(GOLD.0, GOLD.1, GOLD.2, FLASH_ALPHA))
    } else if t.flashing {
        Some(Rgba(accent.0, accent.1, accent.2, FLASH_ALPHA))
    } else if t.active {
        Some(Rgba(theme.text.0, theme.text.1, theme.text.2, ACTIVE_ALPHA))
    } else {
        None
    };
    // The wave moves artwork, not a selection background or running mark.
    let (centre,len) = look.along(cell);
    let zoom = look.lens.scale(centre,len) * look.pose(cell).scale;
    if let Some(c) = back {
        p.round_rect(highlight_rect(cell, side, zoom), HIGHLIGHT_RADIUS * zoom, c);
    }
    if t.flashing && look.style.casino {
        p.round_rect_stroke(highlight_rect(cell, side, zoom), HIGHLIGHT_RADIUS * zoom, 1.2, GOLD);
    }
    if !look.lifted {
        task_icon(p, cell, t, look);
    }
    if t.running { running_mark(p, cell, &t.key, t.active, t.grouped, accent, look, zoom); }
}

#[allow(clippy::too_many_arguments)]
fn running_mark(p: &mut Painter, cell: RectF, key: &str, active: bool, grouped: bool, accent: Rgba, look: &Look, zoom: f32) {
    let (theme, side) = (look.theme, look.side);
    if look.style.chips {
        // The chips stay put while the icon above them grows.
        for (x, y) in chip_spots(cell, side, grouped) {
            chip(p, x, y, CHIP, if active { GOLD } else { chip_colour(key) }, active);
        }
    } else {
        let c = if active { accent } else { Rgba(theme.text.0, theme.text.1, theme.text.2, 0xAD) };
        let (first, second) = indicators(cell, side, active, grouped, zoom);
        p.round_rect(first, PILL_THICK / 2.0, c);
        if let Some(second) = second {
            p.round_rect(second, PILL_THICK / 2.0, c);
        }
    }
}

/// An app's icon, its gleam and its badge.
fn task_icon(p: &mut Painter, cell: RectF, t: &TaskCell, look: &Look) {
    let zoom = look.zoom(cell);
    let pose = look.pose(cell);
    let (icon, tilt) = placed(cell, ICON, look, &pose);
    let k = if look.style.cards { look.hovered(cell) } else { 0.0 };
    posed(p, icon, tilt, &pose, look.side, |p| {
        card_face(p, icon, t.icon.as_ref(), &pose, k, look);
        if let Some(at) = pose.sweep.filter(|_| !pose.face_down()) {
            glint(p, icon, at);
        }
    });
    if pose.gleam > 0.0 {
        let gleam = Rgba(0xFF, 0xFF, 0xFF, (pose.gleam * GLEAM_ALPHA) as u8);
        // The highlight's square, round the icon wherever it has grown to.
        let size = highlight_rect(cell, look.side, 1.0).w * zoom;
        p.round_rect(centred(icon, size), HIGHLIGHT_RADIUS * zoom, gleam);
    }
    // A card's badge turns with it, and is hidden while its back shows.
    if let Some(n) = t.badge.as_ref().filter(|_| !pose.face_down()) {
        let coin = look.style.casino;
        let text = if coin { COIN_TEXT } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) };
        let st = TextStyle { size: BADGE_TEXT, weight: 700, color: text, align: Align::Center, ..TextStyle::default() };
        let r = badge_rect(icon, p.text_width(n, &st));
        // A new badge drops in from above, larger, and settles; a coin spins as it falls.
        let k = pose.badge_scale;
        let r = RectF { x: r.x + r.w * (1.0 - k) / 2.0, y: r.y - pose.badge_lift + r.h * (1.0 - k) / 2.0, w: r.w * k, h: r.h * k };
        let spin = if coin { (pose.badge_spin * 3.0 * std::f32::consts::PI).cos().abs().max(0.05) } else { 1.0 };
        let (cx, cy) = (icon.x + icon.w / 2.0, r.y + r.h / 2.0);
        let bx = r.x + r.w / 2.0;
        // It leans with its card too.
        let (fx, fy) = foot(icon, look.side);
        p.rotated(fx, fy, tilt, |p| {
            p.scaled(cx, cy, pose.width(), 1.0, |p| {
                p.scaled(bx, cy, spin, 1.0, |p| {
                    if coin {
                        p.round_rect(r, r.h / 2.0, GOLD_LIGHT);
                        p.round_rect(grown(r, -1.0), r.h / 2.0 - 1.0, GOLD);
                    } else {
                        p.round_rect(r, r.h / 2.0, BADGE_COLOR);
                    }
                    p.text(n, r, &TextStyle { size: BADGE_TEXT * k, ..st });
                })
            })
        });
    }
}

/// An unpinned app's card leaving the dock from `cell`.
pub(super) fn leaving(p: &mut Painter, cell: RectF, bmp: Option<&ID2D1Bitmap1>, pose: &Pose, look: &Look) {
    let r = centred(cell, ICON);
    let ((ix, iy), (ax, ay)) = ways(look.side);
    let icon = RectF { x: r.x + ix * pose.lift + ax * pose.shift, y: r.y + iy * pose.lift + ay * pose.shift, ..r };
    posed(p, icon, 0.0, pose, look.side, |p| card_face(p, icon, bmp, pose, 0.0, look));
}

/// The Windows logo in the Start cell, grown and lifted as an app icon is.
fn start_logo(p: &mut Painter, cell: RectF, c: Rgba, look: &Look) {
    let pose = look.pose(cell);
    let (at, tilt) = placed(cell, LOGO, look, &pose);
    posed(p, at, tilt, &pose, look.side, |p| windows_logo(p, at, c));
}

/// A badge with text `w` wide, on the top right corner of `icon`.
fn badge_rect(icon: RectF, w: f32) -> RectF {
    let w = (w + 6.0).max(BADGE_H);
    RectF { x: icon.x + icon.w + BADGE_OVER - w, y: icon.y - BADGE_OVER, w, h: BADGE_H }
}

/// Bounding box of non-empty `rects`.
pub(super) fn union_rects(rects: &[RectF]) -> Option<RectF> {
    let first = *rects.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x + first.w, first.y + first.h);
    for r in &rects[1..] {
        x0 = x0.min(r.x);
        y0 = y0.min(r.y);
        x1 = x1.max(r.x + r.w);
        y1 = y1.max(r.y + r.h);
    }
    Some(RectF { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
}

/// Unified Windows 11-style pill highlight for Wi-Fi, Volume, and Battery when
/// at least two of them sit together in the Quick Settings cluster.
fn quick_pill(parts: &DockParts, side: Side, thick: f32) -> Option<RectF> {
    let cells: Vec<RectF> = [parts.wifi, parts.sound, parts.battery].into_iter().flatten().collect();
    if cells.len() < 2 {
        return None;
    }
    let joined = union_rects(&cells)?;
    let across = if side.is_vertical() { joined.w } else { joined.h };
    Some(wide_highlight(joined, side, HIGHLIGHT.min(across - 2.0 * WIDE_INSET).min(thick)))
}

pub(super) fn hover_for(parts: &DockParts, cell: RectF, hit: BarHit, side: Side, thick: f32, lens: &Lens) -> RectF {
    if matches!(hit, BarHit::Wifi | BarHit::Volume | BarHit::Battery)
        && let Some(pill) = quick_pill(parts, side, thick)
    {
        return pill;
    }
    hover_rect(cell, hit, side, lens)
}

/// The hover highlight rectangle (DIP) for `hit` in `cell`, staying
/// centred on the cell as the dock swells and the icon grows.
pub(super) fn hover_rect(cell: RectF, hit: BarHit, side: Side, lens: &Lens) -> RectF {
    let vertical = side.is_vertical();
    let zoom = 1.0 + lens.growth * lens.eased();
    let app = matches!(hit, BarHit::Start | BarHit::Notes | BarHit::Todo | BarHit::Task(_));
    match hit {
        BarHit::Battery | BarHit::Desktop if !vertical => wide_highlight(cell, side, HIGHLIGHT),
        BarHit::Clock if !vertical => wide_highlight(cell, side, HIGHLIGHT.max(2.0 * LINE_H + 2.0).min(cell.h - 2.0 * WIDE_INSET)),
        BarHit::Battery | BarHit::Clock | BarHit::Desktop => wide_highlight(cell, side, HIGHLIGHT.min(cell.w - 2.0 * WIDE_INSET)),
        _ => highlight_rect(cell, side, if app { zoom } else { 1.0 }),
    }
}

/// What lies behind an icon (hovered, or its app in front): centred on it,
/// with room for the running pill beside it, and as tall across the dock as
/// every other highlight; square on an app, narrower on a tray icon. It
/// grows with its icon.
pub(super) fn highlight_rect(cell: RectF, side: Side, zoom: f32) -> RectF {
    let (across, along) = if side.is_vertical() { (cell.w, cell.h) } else { (cell.h, cell.w) };
    let a = (HIGHLIGHT * zoom).min(across - 2.0 * HIGHLIGHT_EDGE);
    let b = (HIGHLIGHT.min(along - HIGHLIGHT_APART) * zoom).min(a);
    let (w, h) = if side.is_vertical() { (a, b) } else { (b, a) };
    RectF { x: cell.x + (cell.w - w) / 2.0, y: cell.y + (cell.h - h) / 2.0, w, h }
}

/// The highlight of a part that is longer than its neighbours: nearly the
/// cell's whole length, but only `thick` across, however much the dock swells.
pub(super) fn wide_highlight(cell: RectF, side: Side, thick: f32) -> RectF {
    if side.is_vertical() {
        RectF { x: cell.x + (cell.w - thick) / 2.0, y: cell.y + WIDE_INSET, w: thick, h: cell.h - 2.0 * WIDE_INSET }
    } else {
        RectF { x: cell.x + WIDE_INSET, y: cell.y + (cell.h - thick) / 2.0, w: cell.w - 2.0 * WIDE_INSET, h: thick }
    }
}

/// The battery's icon and the start of its percentage, centred together.
pub(super) fn battery_spots(cell: RectF, text_w: f32) -> (RectF, f32) {
    let x = cell.x + (cell.w - BATTERY_ICON - BATTERY_GAP - text_w) / 2.0;
    (RectF { x, w: BATTERY_ICON, ..cell }, x + BATTERY_ICON + BATTERY_GAP)
}

/// The running pill: centred along the cell, midway between the screen-edge
/// side and the highlight; longer for the app in front.
pub(super) fn pill_rect(cell: RectF, side: Side, active: bool, zoom: f32) -> RectF {
    let len = if active { PILL_ACTIVE } else { PILL_RUNNING };
    let across = if side.is_vertical() { cell.w } else { cell.h };
    let hl = highlight_rect(cell, side, zoom);
    let inset = ((across - if side.is_vertical() { hl.w } else { hl.h }) / 2.0 - PILL_THICK) / 2.0;
    if side.is_vertical() {
        let x = if side == Side::Left { cell.x + inset } else { cell.x + cell.w - inset - PILL_THICK };
        RectF { x, y: cell.y + (cell.h - len) / 2.0, w: PILL_THICK, h: len }
    } else {
        let y = if side == Side::Top { cell.y + inset } else { cell.y + cell.h - inset - PILL_THICK };
        RectF { x: cell.x + (cell.w - len) / 2.0, y, w: len, h: PILL_THICK }
    }
}

pub(super) fn indicators(cell: RectF, side: Side, active: bool, grouped: bool, zoom: f32) -> (RectF, Option<RectF>) {
    let mark = pill_rect(cell, side, active, zoom);
    if !grouped {
        return (mark, None);
    }
    let len = if active { PILL_ACTIVE } else { PILL_GROUP };
    let n = (len - PILL_GAP) / 2.0;
    if side.is_vertical() {
        let y = cell.y + (cell.h - len) / 2.0;
        (RectF { y, h: n, ..mark }, Some(RectF { y: y + n + PILL_GAP, h: n, ..mark }))
    } else {
        let x = cell.x + (cell.w - len) / 2.0;
        (RectF { x, w: n, ..mark }, Some(RectF { x: x + n + PILL_GAP, w: n, ..mark }))
    }
}

/// Four squares filling `at`.
fn windows_logo(p: &mut Painter, at: RectF, c: Rgba) {
    let size = at.w;
    let sq = (size - LOGO_GAP) / 2.0;
    let (x0, y0) = (at.x, at.y);
    for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
        let r = RectF { x: x0 + dx * (sq + LOGO_GAP), y: y0 + dy * (sq + LOGO_GAP), w: sq, h: sq };
        p.round_rect(r, 1.5, c);
    }
}

/// Red while muted, the accent while an app listens.
pub(super) fn mic_look(m: Mic, accent: Rgba, theme: &Theme) -> (char, Rgba) {
    match m {
        Mic { muted: true, .. } => (GLYPH_MIC_OFF, MUTED),
        Mic { in_use: true, .. } => (GLYPH_MIC, accent),
        _ => (GLYPH_MIC, theme.text),
    }
}

/// Network glyph and tint for the dock's network button.
pub(super) fn net_look(n: NetLook, theme: &Theme) -> (char, Rgba) {
    let color = if n.internet { theme.text } else { theme.subtext };
    let glyph = match n.icon {
        NetIcon::Wifi(bars) => WIFI_BARS[usize::from(bars.min(4))],
        NetIcon::Ethernet => GLYPH_ETHERNET,
        NetIcon::Airplane => GLYPH_AIRPLANE,
        NetIcon::Offline => GLYPH_GLOBE,
    };
    (glyph, color)
}

/// The battery icon (green while charging) and its percentage: side by side,
/// or the icon over the percentage on a narrow dock.
fn battery(p: &mut Painter, cell: RectF, (pct, charging): (u8, bool), theme: &Theme, narrow: bool) {
    let (glyph, color) = (battery_glyph(pct, charging), battery_color(charging, theme));
    let label = format!("{pct}%");
    let mid = cell.y + cell.h / 2.0;
    if narrow {
        let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Center, ..TextStyle::default() };
        p.icon(glyph, RectF { y: mid - LINE_H, h: LINE_H, ..cell }, BATTERY_ICON, color);
        p.text(&label, RectF { y: mid, h: LINE_H, ..cell }, &st);
    } else {
        let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Left, ..TextStyle::default() };
        let (icon, x) = battery_spots(cell, p.text_width(&label, &st));
        p.icon(glyph, icon, BATTERY_ICON, color);
        p.text(&label, RectF { x, y: mid - LINE_H / 2.0, w: cell.x + cell.w - x, h: LINE_H }, &st);
    }
}
