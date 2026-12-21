//! Notes slash palette. The caret belongs to the document's actual
//! DirectWrite layout; this module only places and paints result hits.

use super::format_ui::Surface;
use super::*;

const GAP: f32 = 5.0;
const SIDE_PAD: f32 = 5.0;
const HEADER: f32 = 24.0;
const FOOTER: f32 = 19.0;
const ROW: f32 = 26.0;
const VERTICAL_CHROME: f32 = HEADER + FOOTER + 2.0 * SIDE_PAD;
const MIN_WIDTH: f32 = 164.0;

#[derive(Clone, Copy, Debug)]
struct Placed {
    rect: RectF,
    count: usize,
}

fn rows_in(height: f32) -> usize {
    ((height - VERTICAL_CHROME) / ROW).floor().max(0.0) as usize
}

fn place(bounds: RectF, caret: RectF, surface: Surface, wanted: usize) -> Option<Placed> {
    let inside = bounds.inset(3.0);
    let width = inside.w.min(if surface == Surface::Detached { 270.0 } else { 220.0 });
    let maximum = wanted.max(1).min(rows_in(inside.h));
    if width < MIN_WIDTH || maximum == 0 || caret.h <= 0.0 || !caret.x.is_finite() || !caret.y.is_finite() {
        return None;
    }
    let edge = |x, y, w, h| RectF { x, y, w, h };
    let h = |count| VERTICAL_CHROME + count as f32 * ROW;
    let end_x = inside.x + inside.w;
    let end_y = inside.y + inside.h;
    let start = caret.x.clamp(inside.x, end_x - width);
    let below = caret.y + caret.h + GAP;
    let above = caret.y - GAP;
    let down = rows_in(end_y - below).min(maximum);
    let up = rows_in(above - inside.y).min(maximum);

    // Prefer the familiar pull-down (then pull-up) if every result fits.
    if down == maximum && maximum == wanted.max(1) {
        return Some(Placed { rect: edge(start, below, width, h(down)), count: down });
    }
    if up == maximum && maximum == wanted.max(1) {
        return Some(Placed { rect: edge(start, above - h(up), width, h(up)), count: up });
    }

    // A shallow Notch still has horizontal room beside the caret. Use it
    // rather than covering the current line or offering only one result.
    let right = caret.x + caret.w + GAP;
    let left = caret.x - GAP;
    let right_w = (end_x - right).min(width);
    let left_w = (left - inside.x).min(width);
    if maximum > down.max(up) && right_w.max(left_w) >= MIN_WIDTH {
        let (x, w) = if right_w >= left_w { (right, right_w) } else { (left - left_w, left_w) };
        let y = (caret.y - 17.0).clamp(inside.y, end_y - h(maximum));
        return Some(Placed { rect: edge(x, y, w, h(maximum)), count: maximum });
    }
    if down == 0 && up == 0 {
        return None;
    }
    if down >= up { Some(Placed { rect: edge(start, below, width, h(down)), count: down }) } else { Some(Placed { rect: edge(start, above - h(up), width, h(up)), count: up }) }
}

fn first_row(selected: usize, cap: usize, count: usize) -> usize {
    if count <= cap || cap == 0 {
        return 0;
    }
    let selected = selected.min(count - 1);
    (selected / cap * cap).min(count - cap)
}

use crate::config::{over, readable_ink};
use crate::notes::slash::{SlashCommand, Snapshot};

fn glyph(command: SlashCommand) -> &'static str {
    match command {
        SlashCommand::Text => "¶",
        SlashCommand::Heading1 => "H1",
        SlashCommand::Heading2 => "H2",
        SlashCommand::Heading3 => "H3",
        SlashCommand::Bullet => "•",
        SlashCommand::Numbered => "1.",
        SlashCommand::Checklist => "✓",
        SlashCommand::Table => "▦",
    }
}

pub(super) fn draw(p: &mut Painter, bounds: RectF, caret: RectF, surface: Surface, snapshot: &Snapshot, hits: &mut Vec<HitRegion>) -> Option<RectF> {
    let Placed { rect, count } = place(bounds, caret, surface, snapshot.items.len())?;
    let theme = p.theme.clone();
    // Menus cover content. Paint an opaque surface instead of letting
    // note text show through a second layer of glass.
    let plate = over(faint(theme.text, 0x13), theme.ink_surface());
    let ink = readable_ink(theme.text, plate);
    let secondary = readable_ink(theme.subtext, plate);
    let accent = readable_ink(theme.accent, plate);
    p.push_clip(bounds);
    p.round_rect(RectF { y: rect.y + 2.0, ..rect }, 11.0, Rgba(12, 15, 20, 0x65));
    p.round_rect(rect, 10.0, plate);
    p.round_rect_stroke(rect, 10.0, 1.0, faint(ink, 0x44));

    let header = RectF { x: rect.x + 10.0, y: rect.y + 3.0, w: rect.w - 20.0, h: HEADER };
    p.text(tr("Formatting commands"), header, &TextStyle { size: 11.5, weight: 600, color: secondary, ..TextStyle::default() });
    let list_y = rect.y + SIDE_PAD + HEADER;
    p.round_rect(RectF { y: list_y - 2.0, h: 1.0, ..header }, 0.0, faint(ink, 0x22));

    // The topmost hit always belongs to the palette, including the gaps
    // and status rows. Only the exact command rows dispatch an action.
    hits.push(HitRegion { rect, action: Action::Note(NoteAction::SlashPopup), drag: false });
    let first = first_row(snapshot.selected, count, snapshot.items.len());
    let mut listed = 0;
    for (j, &command) in snapshot.items.iter().skip(first).take(count).enumerate() {
        let row = RectF { x: rect.x + SIDE_PAD, y: list_y + j as f32 * ROW, w: rect.w - 2.0 * SIDE_PAD, h: ROW };
        let selected = first + j == snapshot.selected;
        let bg = if selected { over(faint(accent, 0x2C), plate) } else { plate };
        if selected {
            p.round_rect(row.inset(1.0), 6.0, bg);
            p.round_rect(RectF { x: row.x + 3.0, y: row.y + 6.0, w: 2.0, h: row.h - 12.0 }, 1.0, readable_ink(accent, bg));
        }
        let row_ink = readable_ink(ink, bg);
        let hint_ink = readable_ink(secondary, bg);
        let icon = RectF { x: row.x + 8.0, y: row.y + 4.0, w: 22.0, h: 18.0 };
        p.round_rect(icon, 4.0, over(faint(row_ink, 0x13), bg));
        p.text(glyph(command), icon, &TextStyle { size: 11.0, weight: 700, align: Align::Center, color: row_ink, ..TextStyle::default() });
        let label = tr(command.label_key());
        let label_style = TextStyle { size: 12.5, weight: if selected { 650 } else { 500 }, color: row_ink, ..TextStyle::default() };
        let hint_style = TextStyle { size: 10.5, color: hint_ink, align: Align::Right, ..TextStyle::default() };
        let mut words = RectF { x: row.x + 37.0, w: row.w - 45.0, ..row };
        if let Some(alias) = command.aliases().first() {
            let alias = format!("/{}", alias.trim_start_matches('/'));
            let w = p.text_width(&alias, &hint_style).ceil();
            if p.text_width(label, &label_style) + w + 12.0 <= words.w {
                let hint = RectF { x: words.x + words.w - w, w, ..words };
                p.text(&alias, hint, &hint_style);
                words.w -= w + 12.0;
            }
        }
        p.text(label, words, &label_style);
        hits.push(HitRegion { rect: row, action: Action::Note(NoteAction::SlashSelect { token: snapshot.token, command }), drag: false });
        listed += 1;
    }
    if listed == 0 {
        p.text(tr("No matches"), RectF { x: header.x, y: list_y, w: header.w, h: ROW }, &TextStyle { size: 12.0, color: secondary, ..TextStyle::default() });
    }
    let foot = RectF { x: header.x, y: rect.y + rect.h - FOOTER - 2.0, w: header.w, h: FOOTER };
    p.round_rect(RectF { y: foot.y - 1.0, h: 1.0, ..foot }, 0.0, faint(ink, 0x22));
    let hint = format!("↑ ↓   {}   {}", tr("Enter"), tr("Esc"));
    let style = TextStyle { size: 10.0, color: secondary, ..TextStyle::default() };
    if listed < snapshot.items.len() {
        let count = format!("{}–{} / {}", first + 1, first + listed, snapshot.items.len());
        let w = p.text_width(&count, &style).ceil();
        p.text(&count, RectF { x: foot.x + foot.w - w - 2.0, w: w + 2.0, ..foot }, &style);
        p.text(&hint, RectF { w: (foot.w - w - 8.0).max(0.0), ..foot }, &style);
    } else {
        p.text(&hint, foot, &style);
    }
    p.pop_clip();
    Some(rect)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains(a: RectF, b: RectF) -> bool {
        b.x >= a.x && b.y >= a.y && b.x + b.w <= a.x + a.w && b.y + b.h <= a.y + a.h
    }

    fn overlaps(a: RectF, b: RectF) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    #[test]
    fn command_palette_flips_or_fits_beside_the_live_caret() {
        let compact = RectF { x: 27.0, y: 46.0, w: 466.0, h: 142.0 };
        for caret in [RectF { x: 222.0, y: 93.0, w: 1.5, h: 17.0 }, RectF { x: 477.0, y: 139.0, w: 1.5, h: 17.0 }] {
            let pop = place(compact, caret, Surface::Compact, 7).unwrap();
            assert!(contains(compact, pop.rect) && !overlaps(pop.rect, caret));
            assert_eq!(pop.count, 3);
        }
        let warning = RectF { y: 94.0, h: 94.0, ..compact };
        let tight_caret = RectF { x: 340.0, y: 147.0, w: 1.5, h: 16.0 };
        let compact_warning = place(warning, tight_caret, Surface::Compact, 7).unwrap();
        assert!(contains(warning, compact_warning.rect) && !overlaps(compact_warning.rect, tight_caret));
        assert_eq!(compact_warning.count, 1);
        assert!(place(RectF { h: 58.0, ..warning }, tight_caret, Surface::Compact, 7).is_none());
        let full = RectF { x: 17.0, y: 17.0, w: 886.0, h: 606.0 };
        let top = RectF { x: 320.0, y: 83.0, w: 1.5, h: 20.0 };
        let bottom = RectF { y: 589.0, ..top };
        let down = place(full, top, Surface::Detached, 7).unwrap();
        let up = place(full, bottom, Surface::Detached, 7).unwrap();
        assert!(down.rect.y > top.y + top.h);
        assert!(up.rect.y + up.rect.h < bottom.y);
        assert_eq!(down.count, 7);
        assert_eq!(up.count, 7);
        assert!(contains(full, down.rect) && contains(full, up.rect));
    }

    #[test]
    fn palette_visible_window_contains_every_keyboard_result_when_selected() {
        for total in 1..=8 {
            for cap in 1..=8 {
                for selected in 0..total {
                    let start = first_row(selected, cap, total);
                    assert!(start <= selected && selected < start + cap, "{start}: {cap}/{total} @ {selected}");
                }
            }
        }
    }

    #[test]
    #[ignore = "offscreen Windows WARP, fake note and keyboard messages only"]
    fn picture_notes_slash_menu() {
        use crate::config::Config;
        use crate::layout::{shoulder_snapped_dip, SizeClass};
        use crate::panels::{panel_order, TextInput};
        use crate::render::device::RenderDevice;
        use crate::ui::field::Keyboard;
        use crate::ui::hit::hit_test;
        use crate::ui::painter::shot;
        use crate::ui::tabs::draw_tabs;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_OEM_2};

        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let hwnd = HWND::default();
        let (tx, _rx) = EventSender::new(hwnd);
        let mut cfg = Config::default();
        let order = panel_order(&cfg.panels);
        const SAMPLE: &str = "Design journal\nSynthetic note for the formatting palette.";

        let fake = || {
            let mut n = NotesPanel::new();
            n.notes.push(Note { text: SAMPLE.into(), at_ms: now_unix_ms() });
            n.open_note(0);
            let len = SAMPLE.len();
            assert!(n.text.edit_transaction(len..len, "\n", len + 1, len + 1));
            n.written();
            n.text.keys = Keyboard::for_picture();
            n
        };

        let input = |n: &mut NotesPanel, c: char, ctx: &mut Ctx| {
            let key = if c == '/' { VK_OEM_2 } else { VIRTUAL_KEY(c.to_ascii_uppercase() as u16) };
            let _ = n.on_key_with_modifiers(key, false, false, ctx);
            assert!(n.on_text_input(c, TextInput { physical: true, ..TextInput::default() }, ctx));
        };
        for (surface, w, h, scale) in [(Surface::Compact, 520, 200, 2.0), (Surface::Compact, 560, 260, 2.0), (Surface::Detached, 920, 640, 1.25)] {
            cfg.island.expanded_w = w as f32;
            cfg.island.expanded_h = h as f32;
            let label = if surface == Surface::Compact { "compact" } else { "full" };
            for skin in ["glass", "light"] {
                let mut ctx = Ctx { cfg: &cfg, tx: &tx, hwnd, dev: &dev };
                let draw = |slug: &str, n: &mut NotesPanel| {
                    let mut hits = Vec::new();
                    let mut bounds = RectF { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
                    shot::themed_at(&format!("notes-slash-{label}-{skin}-{w}-{slug}"), w, h, scale, &cfg.themes[skin], |p| {
                        if surface == Surface::Detached {
                            n.draw_detached(p, bounds, &mut hits);
                        } else {
                            let sh = shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, 1.0);
                            let area = RectF { x: sh, w: w as f32 - sh * 2.0, ..bounds };
                            bounds = draw_tabs(p, area, &order, PanelId::Notes, &mut hits);
                            n.draw(p, bounds, &mut hits);
                        }
                    });
                    (bounds, hits)
                };

                let mut panel = fake();
                draw("ready", &mut panel);
                input(&mut panel, '/', &mut ctx);
                let (bounds, hits) = draw("open", &mut panel);
                let menu = panel.painted_slash.expect("the live caret anchors a real popup");
                let caret = panel.text.caret_rect().expect("caret stays on the source slash");
                assert!(contains(bounds, menu) && !overlaps(menu, caret));
                let (x, y) = (menu.x + 7.0, menu.y + 10.0);
                assert_eq!(hit_test(&hits, x, y).unwrap().action, Action::Note(NoteAction::SlashPopup));
                assert!(!panel.on_press(x, y, &mut ctx), "the menu header must not become a text selection");
                let open = panel.slash_snapshot().unwrap();
                assert!(open.items.len() >= 5);

                input(&mut panel, 'h', &mut ctx);
                let (_, filtered) = draw("heading", &mut panel);
                let state = panel.slash_snapshot().unwrap();
                assert!(state.items.len() < open.items.len());
                assert!(state.items.contains(&SlashCommand::Heading2));
                let first = filtered.iter().find(|h| matches!(h.action, Action::Note(NoteAction::SlashSelect { .. }))).unwrap();
                assert!(first.rect.h >= 24.0);
                assert!(panel.on_key_with_modifiers(VK_DOWN, false, false, &mut ctx));
                assert_ne!(panel.slash_snapshot().unwrap().selected, state.selected);
                let (_, changed) = draw("keyboard", &mut panel);
                let result = changed.iter().find(|h| matches!(h.action, Action::Note(NoteAction::SlashSelect { command: SlashCommand::Heading2, .. }))).unwrap();
                let action = hit_test(&changed, result.rect.x + 10.0, result.rect.y + 8.0).unwrap().action.clone();
                assert_eq!(result.action, action);
                assert!(panel.on_action(&action, &mut ctx));
                assert_eq!(panel.text.text(), format!("{SAMPLE}\n## "));
                assert!(!panel.on_action(&action, &mut ctx), "a stale row cannot apply twice");
                assert!(panel.slash_snapshot().is_none());

                let mut second = fake();
                draw("ready", &mut second);
                for c in "/zz".chars() {
                    input(&mut second, c, &mut ctx);
                    if c == '/' {
                        draw("open", &mut second);
                    }
                }
                let (_, none) = draw("no-matches", &mut second);
                assert!(second.painted_slash.is_some());
                assert!(!none.iter().any(|h| matches!(h.action, Action::Note(NoteAction::SlashSelect { .. }))));
                assert!(second.on_char('\u{1b}', &mut ctx));
                let (_, dismissed) = draw("dismissed", &mut second);
                assert_eq!(second.text.text(), format!("{SAMPLE}\n/zz"));
                assert!(!dismissed.iter().any(|h| matches!(h.action, Action::Note(NoteAction::SlashPopup))));
            }
        }
    }
}
