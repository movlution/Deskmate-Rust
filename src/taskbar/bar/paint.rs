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
}

impl Look<'_> {
    /// How much an icon in `cell` has grown: its size, and the pointer.
    fn zoom(&self, cell: RectF) -> f32 {
        let (centre, len) = if self.side.is_vertical() { (cell.y + cell.h / 2.0, cell.h) } else { (cell.x + cell.w / 2.0, cell.w) };
        self.lens.scale(centre, len) * self.pose(cell).scale
    }

    /// How the icon in `cell` moves just now.
    fn pose(&self, cell: RectF) -> Pose {
        self.poses.iter().filter(|(r, _)| *r == cell).fold(Pose::REST, |a, (_, p)| a.with(*p))
    }
}

pub(super) fn paint(p: &mut Painter, parts: &DockParts, body: RectF, scene: &BarScene, look: &Look) {
    let (theme, side, hair) = (look.theme, look.side, look.hair);
    // The glass catches the light on the side facing the middle of the
    // screen; the light follows the corners round and dies away there.
    let (lit, dark) = (rim_point(body, 0.0, 0.0, side), rim_point(body, DOCK_RADIUS, 0.0, side));
    p.fading_stroke(&rim_path(body, DOCK_RADIUS, hair / 2.0, side), hair, RIM, lit, dark);
    let start_zoom = look.zoom(parts.start);
    if scene.start_open {
        let back = Rgba(theme.text.0, theme.text.1, theme.text.2, ACTIVE_ALPHA);
        p.round_rect(highlight_rect(parts.start, side, start_zoom), HIGHLIGHT_RADIUS, back);
        let mark = pill_rect(parts.start, side, true, start_zoom);
        p.round_rect(mark, PILL_THICK / 2.0, scene.accent);
    }
    if !look.lifted {
        windows_logo(p, parts.start, scene.accent, start_zoom, side);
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
        if let Some(bmp) = bmp {
            p.crisp_image(bmp, centred(*cell, TRAY_ICON));
        }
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
    windows_logo(p, parts.start, scene.accent, look.zoom(parts.start), look.side);
    for (cell, t) in parts.tasks.iter().zip(&scene.tasks) {
        task_icon(p, *cell, t, look);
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
    let back = if t.flashing {
        Some(Rgba(accent.0, accent.1, accent.2, FLASH_ALPHA))
    } else if t.active {
        Some(Rgba(theme.text.0, theme.text.1, theme.text.2, ACTIVE_ALPHA))
    } else {
        None
    };
    let zoom = look.zoom(cell);
    if let Some(c) = back {
        p.round_rect(highlight_rect(cell, side, zoom), HIGHLIGHT_RADIUS * zoom, c);
    }
    if !look.lifted {
        task_icon(p, cell, t, look);
    }
    if t.running {
        let c = if t.active { accent } else { Rgba(theme.text.0, theme.text.1, theme.text.2, 0xAD) };
        let (first, second) = indicators(cell, side, t.active, t.grouped, zoom);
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
    let icon = lifted(cell, look.side, ICON, zoom);
    let (cx, cy) = (icon.x + icon.w / 2.0, icon.y + icon.h / 2.0);
    p.rotated(cx, cy, pose.turn, |p| match &t.icon {
        Some(bmp) => p.scaled_image(bmp, icon),
        None => p.icon(GLYPH_APP, icon, ICON * 0.8 * zoom, look.theme.subtext),
    });
    if pose.gleam > 0.0 {
        let gleam = Rgba(0xFF, 0xFF, 0xFF, (pose.gleam * GLEAM_ALPHA) as u8);
        // The highlight's square, round the icon wherever it has grown to.
        let size = highlight_rect(cell, look.side, 1.0).w * zoom;
        p.round_rect(centred(icon, size), HIGHLIGHT_RADIUS * zoom, gleam);
    }
    if let Some(n) = &t.badge {
        let st = TextStyle { size: BADGE_TEXT, weight: 700, color: Rgba(0xFF, 0xFF, 0xFF, 0xFF), align: Align::Center, ..TextStyle::default() };
        let r = badge_rect(icon, p.text_width(n, &st));
        // A new badge drops in from above, larger, and settles.
        let k = pose.badge_scale;
        let r = RectF { x: r.x + r.w * (1.0 - k) / 2.0, y: r.y - pose.badge_lift + r.h * (1.0 - k) / 2.0, w: r.w * k, h: r.h * k };
        p.round_rect(r, r.h / 2.0, BADGE_COLOR);
        p.text(n, r, &TextStyle { size: BADGE_TEXT * k, ..st });
    }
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
    let h = if side.is_vertical() { thick - 2.0 * WIDE_INSET } else { HIGHLIGHT };
    Some(wide_highlight(joined, side, h))
}

pub(super) fn hover_for(parts: &DockParts, cell: RectF, hit: BarHit, side: Side, thick: f32, lens: &Lens) -> RectF {
    if matches!(hit, BarHit::Wifi | BarHit::Volume | BarHit::Battery)
        && let Some(pill) = quick_pill(parts, side, thick)
    {
        return pill;
    }
    hover_rect(cell, hit, side, thick, lens)
}

/// The hover highlight rectangle (DIP) for `hit` in `cell`, staying
/// centred on the cell as the dock swells and the icon grows.
pub(super) fn hover_rect(cell: RectF, hit: BarHit, side: Side, thick: f32, lens: &Lens) -> RectF {
    let vertical = side.is_vertical();
    let zoom = 1.0 + lens.growth * lens.eased();
    let app = matches!(hit, BarHit::Start | BarHit::Task(_));
    match hit {
        BarHit::Battery | BarHit::Desktop if !vertical => wide_highlight(cell, side, HIGHLIGHT),
        BarHit::Clock if !vertical => wide_highlight(cell, side, (thick - 2.0 * WIDE_INSET).max(2.0 * LINE_H + 2.0).min(cell.h - 2.0 * WIDE_INSET)),
        BarHit::Battery | BarHit::Clock | BarHit::Desktop => wide_highlight(cell, side, thick - 2.0 * WIDE_INSET),
        _ => highlight_rect(cell, side, if app { zoom } else { 1.0 }),
    }
}

/// The square behind an icon (hovered, or its app in front): centred on it,
/// with room for the running pill beside it. It grows with its icon.
pub(super) fn highlight_rect(cell: RectF, side: Side, zoom: f32) -> RectF {
    let (across, along) = if side.is_vertical() { (cell.w, cell.h) } else { (cell.h, cell.w) };
    let size = HIGHLIGHT.min(along - HIGHLIGHT_APART) * zoom;
    centred(cell, size.min(across - 2.0 * HIGHLIGHT_EDGE))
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
    let inset = ((across - highlight_rect(cell, side, zoom).w) / 2.0 - PILL_THICK) / 2.0;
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

/// Four squares in the Start cell, grown as an app icon is.
fn windows_logo(p: &mut Painter, cell: RectF, c: Rgba, zoom: f32, side: Side) {
    let at = lifted(cell, side, LOGO, zoom);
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
