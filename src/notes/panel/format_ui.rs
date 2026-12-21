//! Notes keeps the literal editor and formatted preview deliberately separate.
//! All editing/hit testing of text still uses TextBox's own DirectWrite layout.

use windows::Win32::Graphics::DirectWrite::{DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE};

use super::*;
use super::media_ui::{image_id, web_ranges};
#[cfg(test)]
use crate::notes::attachments::AttachmentId;
use crate::notes::format::{parse_line, FormatKind};

const TOOL: f32 = 26.0;
const TOOL_GAP: f32 = 3.0;
const SWITCH_GAP: f32 = 6.0;

const EDIT_GLYPH: char = '\u{E70F}';
const PREVIEW_GLYPH: char = '\u{E890}';
const DETACH_GLYPH: char = '\u{E8A7}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Surface {
    Compact,
    Detached,
}

impl Surface {
    fn body_size(self) -> f32 {
        match self {
            Self::Compact => TEXT,
            Self::Detached => 15.0,
        }
    }
}

pub(crate) fn format_label(kind: FormatKind) -> &'static str {
    match kind {
        FormatKind::Heading => tr("Heading"),
        FormatKind::Bullet => tr("Bulleted list"),
        FormatKind::Numbered => tr("Numbered list"),
        FormatKind::Checklist => tr("Checklist"),
        FormatKind::Bold => tr("Bold"),
    }
}

const TOOLS: [(FormatKind, &str); 5] =
    [(FormatKind::Heading, "H"), (FormatKind::Bullet, "•≡"), (FormatKind::Numbered, "1."), (FormatKind::Checklist, "☑"), (FormatKind::Bold, "B")];

/// Use whole reference lines at the compact editor's resting top, rather
/// than showing a fragment of the next glyph row above the footer. The same
/// viewport applies with or without keyboard focus. TextBox still measures
/// the real note, follows the caret, and keeps all of its normal scroll.
pub(super) fn compact_edit_height(p: &Painter, area: RectF) -> f32 {
    let Some(line) = p.lines("Ag", area.w, &TextStyle { size: TEXT, ..TextStyle::default() }) else { return area.h };
    let mut m = DWRITE_TEXT_METRICS::default();
    if unsafe { line.GetMetrics(&mut m) }.is_err() || !m.height.is_finite() || m.height <= 0.0 || area.h < m.height {
        return area.h;
    }
    ((area.h / m.height).floor() * m.height + 0.25).min(area.h)
}

pub(super) fn draw_tools(p: &mut Painter, r: RectF, preview: bool, surface: Surface, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let surf = faint(theme.text, 0x13);
    let text = TextStyle { size: 11.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
    let add = |hits: &mut Vec<HitRegion>, rect, action| {
        hits.push(HitRegion { rect, action: Action::Note(action), drag: false });
    };
    let ext = if surface == Surface::Compact { TOOL + SWITCH_GAP } else { 0.0 };
    let left = if preview { 0.0 } else { (TOOLS.len() as f32) * (TOOL + TOOL_GAP) + SWITCH_GAP };
    let w = (p.text_width(if preview { tr("Edit") } else { tr("Preview") }, &text).ceil() + 20.0).clamp(52.0, 130.0);
    let labeled = w + left + ext <= r.w;
    let w = if labeled { w } else { TOOL };
    if w + ext > r.w {
        return;
    }
    if ext > 0.0 {
        let full = RectF { x: r.x + r.w - TOOL, w: TOOL, ..r };
        p.round_rect(full, 7.0, surf);
        p.icon(DETACH_GLYPH, full, 12.0, theme.text);
        add(hits, full, NoteAction::OpenFull);
    }

    if !preview && left + w + ext <= r.w {
        for (i, (kind, glyph)) in TOOLS.into_iter().enumerate() {
            let face = RectF { x: r.x + i as f32 * (TOOL + TOOL_GAP), w: TOOL, ..r };
            p.round_rect(face, 7.0, surf);
            p.text(glyph, face, &TextStyle { size: 13.0, weight: if kind == FormatKind::Bold { 800 } else { 600 }, ..text });
            add(hits, face, NoteAction::Format(kind));
        }
    }
    let mode = RectF { x: r.x + r.w - ext - w, w, ..r };
    let accent = theme.accent_ink();
    if preview {
        let label = RectF { w: (mode.x - r.x - 5.0).max(0.0), ..r };
        p.text(tr("Preview"), label, &TextStyle { color: theme.subtext, align: Align::Left, ..text });
    }
    p.round_rect(mode, 7.0, if preview { faint(accent, 0x29) } else { surf });
    if labeled {
        p.text(if preview { tr("Edit") } else { tr("Preview") }, mode, &TextStyle { color: if preview { accent } else { theme.text }, ..text });
    } else {
        p.icon(if preview { EDIT_GLYPH } else { PREVIEW_GLYPH }, mode, 12.0, if preview { accent } else { theme.text });
    }
    add(hits, mode, if preview { NoteAction::ShowEditor } else { NoteAction::ShowPreview });
    p.round_rect(RectF { y: r.y + r.h + 4.0, h: 1.0, ..r }, 0.0, faint(theme.text, 0x21));
}

pub(super) use super::markdown_ui::{FormatView, Source};

/// Resolve the same literal source that produced a preview link at click
/// time. Nothing leaves Notes based on a cached or hidden URL alone.
pub(super) fn preview_link_at(text: &str, at: usize, link: usize) -> Option<String> {
    if at > 0 && text.as_bytes().get(at - 1) != Some(&b'\n') {
        return None;
    }
    let line = text.get(at..)?.lines().next()?;
    if image_id(line).is_some() {
        return None;
    }
    let shown = inline_bold(parse_line(line).content).0;
    let token = web_ranges(&shown).into_iter().nth(link)?;
    Some(shown[token].to_owned())
}

// This is deliberately small Markdown, not a full parser. Unpaired or escaped
// ** stays literal, so preview never drops unexplained source text.
fn inline_bold(line: &str) -> (String, Vec<DWRITE_TEXT_RANGE>) {
    let mut shown = String::with_capacity(line.len());
    let mut ranges = Vec::new();
    let mut rest = line;
    let mut cursor = 0;
    while let Some(i) = rest.find("**") {
        let head = &rest[..i];
        if head.ends_with('\\') || rest[i + 2..].starts_with('*') {
            shown.push_str(&rest[..i + 2]);
            cursor += rest[..i + 2].encode_utf16().count() as u32;
            rest = &rest[i + 2..];
            continue;
        }
        let tail = &rest[i + 2..];
        let close = tail.match_indices("**").find(|(j, _)| !tail[..*j].ends_with('\\') && !tail[*j + 2..].starts_with('*') && !tail[..*j].ends_with('*'));
        let Some((j, _)) = close else { break };
        let emphasized = &tail[..j];
        if emphasized.trim().is_empty() {
            shown.push_str(&rest[..i + 2]);
            cursor += rest[..i + 2].encode_utf16().count() as u32;
            rest = tail;
            continue;
        }
        shown.push_str(head);
        cursor += head.encode_utf16().count() as u32;
        shown.push_str(emphasized);
        let length = emphasized.encode_utf16().count() as u32;
        ranges.push(DWRITE_TEXT_RANGE { startPosition: cursor, length });
        cursor += length;
        rest = &tail[j + 2..];
    }
    shown.push_str(rest);
    (shown, ranges)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_inline_bold_uses_utf16_and_preserves_unpaired_markers() {
        let (shown, ranges) = inline_bold("😀 **你好** and **café**. **unfinished");
        assert_eq!(shown, "😀 你好 and café. **unfinished");
        assert_eq!((ranges[0].startPosition, ranges[0].length), (3, 2));
        assert_eq!((ranges[1].startPosition, ranges[1].length), (10, 4));
        assert_eq!(inline_bold(r"Escaped \** and unchanged").0, r"Escaped \** and unchanged");
        assert_eq!(inline_bold("a ****** b").0, "a ****** b");
    }

    #[test]
    #[ignore = "synthetic Windows WARP frames; no visible windows, installed app, or saved notes"]
    fn picture_note_formatting_modes() {
        use crate::config::Config;
        use crate::layout::{SizeClass, shoulder_snapped_dip};
        use crate::panels::panel_order;
        use crate::render::device::RenderDevice;
        use crate::ui::hit::hit_test;
        use crate::ui::painter::shot;
        use crate::ui::tabs::draw_tabs;
        use windows::Win32::Foundation::HWND;

        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let hwnd = HWND::default();
        let (tx, _rx) = EventSender::new(hwnd);
        let mut cfg = Config::default();
        let order = panel_order(&cfg.panels);
        let sample = "# Studio notebook\n- [ ] **Review** the layout\n- Warm palette and clear labels\n1. Try the compact panel\n2. Try the window\n- [x] Sketch the header\n\n## Longer note\nKeep the beautifully wrapped line with **consistent spacing and a few extra words** on the same note.\n- [ ] End-of-note task";

        for (layout, w, h, scale) in [("compact", 520, 200, 2.0), ("compact", 560, 260, 2.0), ("full", 560, 340, 1.25), ("full", 920, 640, 1.25)] {
            cfg.island.expanded_w = w as f32;
            cfg.island.expanded_h = h as f32;
            for skin in ["glass", "light"] {
                let mut ctx = Ctx { cfg: &cfg, tx: &tx, hwnd, dev: &dev };
                let mut panel = NotesPanel::new();
                panel.notes = [sample, "Foyer lighting", "Ideas for next week"].into_iter().map(|text| Note { text: text.into(), at_ms: now_unix_ms() }).collect();
                panel.open_note(0);
                let full = layout == "full";
                let draw = |slug: &str, panel: &mut NotesPanel| -> Vec<HitRegion> {
                    let mut hits = Vec::new();
                    shot::themed_at(&format!("notes-format-{layout}-{skin}-{w}-{slug}"), w, h, scale, &cfg.themes[skin], |p| {
                        if full {
                            panel.draw_detached(p, RectF { x: 0.0, y: 0.0, w: w as f32, h: h as f32 }, &mut hits);
                        } else {
                            let sh = shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, 1.0);
                            let area = RectF { x: sh, y: 0.0, w: w as f32 - sh * 2.0, h: h as f32 };
                            let body = draw_tabs(p, area, &order, PanelId::Notes, &mut hits);
                            panel.draw(p, body, &mut hits);
                        }
                    });
                    hits
                };
                let action_hit = |hits: &[HitRegion], action: NoteAction| {
                    let h = hits.iter().find(|hit| hit.action == Action::Note(action.clone())).expect("drawn real action");
                    let (x, y) = (h.rect.x + h.rect.w / 2.0, h.rect.y + h.rect.h / 2.0);
                    assert_eq!(hit_test(hits, x, y).unwrap().action, Action::Note(action));
                    h.rect
                };
                let hit_source = draw("edit", &mut panel);
                let source = action_hit(&hit_source, NoteAction::FocusEdit);
                let toggle = action_hit(&hit_source, NoteAction::ShowPreview);
                assert!(source.y >= toggle.y + toggle.h);
                let mut prior = None;
                for (kind, _) in TOOLS {
                    let hit = action_hit(&hit_source, NoteAction::Format(kind));
                    assert!(hit.w >= 24.0 && hit.h >= 24.0 && hit.y + hit.h <= source.y);
                    assert!(prior.is_none_or(|r: RectF| r.x + r.w < hit.x));
                    prior = Some(hit);
                }
                assert!(prior.unwrap().x + prior.unwrap().w < toggle.x);
                let detached = hit_source.iter().find(|hit| hit.action == Action::Note(NoteAction::OpenFull));
                assert_eq!(detached.is_none(), full);
                let caret = panel.text.positions();
                let rev = panel.revision;
                assert!(panel.on_action(&Action::Note(NoteAction::ShowPreview), &mut ctx));
                assert_eq!(panel.text.text(), sample);
                assert_eq!(panel.revision, rev);

                let mut preview = draw("preview", &mut panel);
                assert!(!preview.iter().any(|hit| matches!(hit.action, Action::Note(NoteAction::FocusEdit | NoteAction::Format(_)))));
                action_hit(&preview, NoteAction::ShowEditor);
                assert!(!panel.on_press(source.x + 6.0, source.y + 12.0, &mut ctx));
                let expected_at = sample.find("[ ]").unwrap() + 1;
                let task = NoteAction::MarkdownTask { note: 0, revision: rev, at: expected_at, checked: false };
                if !preview.iter().any(|hit| hit.action == Action::Note(task.clone())) {
                    panel.on_hover(source.x + 8.0, source.y + 8.0);
                    panel.on_wheel(-100);
                    preview = draw("task-scrolled", &mut panel);
                }
                let task_rect = action_hit(&preview, task.clone());
                let footer = action_hit(&preview, NoteAction::Delete);
                assert!(task_rect.h >= 24.0 && task_rect.y >= source.y && task_rect.y + task_rect.h <= footer.y);
                assert!(panel.on_action(&Action::Note(task.clone()), &mut ctx));
                assert!(panel.text.text().contains("- [x] **Review**"));
                assert!(!panel.on_action(&Action::Note(task), &mut ctx), "old hit cannot toggle the new revision");
                assert_eq!(panel.revision, rev + 1);
                draw("checked", &mut panel);
                assert!(panel.on_action(&Action::Note(NoteAction::ShowEditor), &mut ctx));
                assert_eq!(panel.text.positions(), caret);
                draw("edit-return", &mut panel);
            }
        }
    }

    #[test]
    #[ignore = "offscreen WARP with generated pixels and example.invalid URLs; never opens a browser"]
    fn picture_notes_media_preview() {
        use crate::config::Config;
        use crate::layout::{shoulder_snapped_dip, SizeClass};
        use crate::panels::panel_order;
        use crate::render::device::RenderDevice;
        use crate::ui::hit::hit_test;
        use crate::ui::painter::shot;
        use crate::ui::tabs::draw_tabs;
        use windows::Win32::Foundation::HWND;

        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let hwnd = HWND::default();
        let (tx, _rx) = EventSender::new(hwnd);
        let mut cfg = Config::default();
        let order = panel_order(&cfg.panels);
        const KEY: &str = "0123456789abcdef0123456789abcdef";
        let photo = AttachmentId::parse(KEY).unwrap();
        let sample = format!(
            "# Expedition notes\n- [ ] Read https://example.invalid/field-guide\n\n![](deskmate-attachment:{KEY})\n\nThis is a generated local image.\nA second link: https://example.invalid/a/path/that/wraps/when/read/in/the/compact/notes/panel"
        );
        let (pw, ph) = (320u32, 168u32);
        let pixels: Vec<u8> = (0..ph)
            .flat_map(|y| {
                (0..pw).flat_map(move |x| {
                    let sky = y < 95 + (x / 10 % 11);
                    if (x as i32 - 242).pow(2) + (y as i32 - 47).pow(2) < 19 * 19 {
                        [110u8, 190, 238, 255]
                    } else if sky {
                        [119 + (y / 4) as u8, 111 + (y / 2) as u8, 66, 255]
                    } else if y < 121 + (x / 10 % 8) {
                        [93, 132, 64, 255]
                    } else {
                        [91, 77 + (x / 6 % 20) as u8, 32, 255]
                    }
                })
            })
            .collect();

        for (surface, w, h, scale) in [(Surface::Compact, 520, 200, 2.0), (Surface::Detached, 920, 640, 1.25)] {
            cfg.island.expanded_w = w as f32;
            cfg.island.expanded_h = h as f32;
            let title = if surface == Surface::Compact { "compact" } else { "full" };
            for skin in ["glass", "light"] {
                let mut ctx = Ctx { cfg: &cfg, tx: &tx, hwnd, dev: &dev };
                let mut panel = NotesPanel::new();
                panel.notes.push(Note { text: sample.clone().into(), at_ms: now_unix_ms() });
                panel.open_note(0);
                let draw = |part: &str, panel: &mut NotesPanel| {
                    let mut hits = Vec::new();
                    shot::themed_at(&format!("notes-media-{title}-{skin}-{w}-{part}"), w, h, scale, &cfg.themes[skin], |p| {
                        if panel.format_view.showing {
                            panel.media_view.inject_bitmap(photo, shot::synthetic_pbgra(p, pw, ph, &pixels), pw, ph);
                        }
                        let full = RectF { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
                        if surface == Surface::Detached {
                            panel.draw_detached(p, full, &mut hits);
                        } else {
                            let sh = shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, 1.0);
                            let area = draw_tabs(p, RectF { x: sh, w: full.w - sh * 2.0, ..full }, &order, PanelId::Notes, &mut hits);
                            panel.draw(p, area, &mut hits);
                        }
                    });
                    hits
                };
                let edit = draw("source", &mut panel);
                assert!(!edit.iter().any(|h| matches!(h.action, Action::Note(NoteAction::MarkdownLink { .. }))));
                let source_area = panel.painted_editor.unwrap();
                assert!(panel.on_action(&Action::Note(NoteAction::ShowPreview), &mut ctx));
                let hits = draw("preview", &mut panel);
                let row = hits.iter().find(|h| matches!(h.action, Action::Note(NoteAction::MarkdownTask { .. }))).unwrap();
                let link = hits.iter().find(|h| matches!(h.action, Action::Note(NoteAction::MarkdownLink { .. }))).unwrap();
                assert!(row.rect.x + row.rect.w <= link.rect.x, "checkbox and URL must be distinct targets");
                let center = (link.rect.x + link.rect.w / 2.0, link.rect.y + link.rect.h / 2.0);
                let hit = hit_test(&hits, center.0, center.1).unwrap();
                assert_eq!(hit.action, link.action);
                let Action::Note(NoteAction::MarkdownLink { at, .. }) = hit.action else { panic!("exact link action") };
                assert_eq!(crate::notes::markdown::link_at(panel.text.text(), at).as_deref(), Some("https://example.invalid/field-guide"));
                assert!(!panel.on_action(&hit.action, &mut ctx), "null test HWND must never launch a browser");
                if surface == Surface::Compact {
                    panel.on_hover(source_area.x + 8.0, source_area.y + 5.0);
                    assert!(panel.on_wheel(-120));
                    draw("image", &mut panel);
                }
                assert_eq!(panel.text.text(), sample);
            }
        }
    }
}
