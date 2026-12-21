//! Native measured layout for Notes Markdown Preview. Source editing and all
//! caret/selection geometry stay in the separate TextBox; this is not HTML.

use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STYLE_ITALIC, DWRITE_FONT_WEIGHT_BOLD, DWRITE_HIT_TEST_METRICS, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, IDWriteTextLayout,
};
use windows::core::w;

use super::format_ui::Surface;
use super::media_ui::{MediaView, VISIBLE_IMAGE_LIMIT};
use super::*;
use crate::i18n::{Lang, current};
use crate::notes::attachments::AttachmentId;
use crate::notes::markdown::{self, BlockKind, ColumnAlign, Inline, Marker};

const MAX_LAYOUTS: usize = 2048;
const TARGET: f32 = 24.0;
const MIN_COL: f32 = 61.0;
const CELL_X: f32 = 7.0;
const CELL_Y: f32 = 5.0;
const CHECK: char = '\u{E73E}';

#[derive(Default)]
pub(super) struct FormatView {
    pub(super) showing: bool,
    scroll: f32,
    book: Option<Book>,
}

pub(super) struct Source<'a> {
    pub(super) text: &'a str,
    pub(super) note: usize,
    pub(super) revision: u64,
    pub(super) surface: Surface,
}

type BookKey = (usize, u64, u32, Surface, Lang);

impl FormatView {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
    pub(super) fn toggle(&mut self, preview: bool) {
        if self.showing != preview {
            self.showing = preview;
            self.scroll = 0.0;
            self.book = None;
        }
    }

    pub(super) fn wheel(&mut self, delta: i32) {
        self.scroll = (self.scroll - delta as f32 / 120.0 * 38.0).max(0.0);
    }

    pub(super) fn draw(&mut self, p: &mut Painter, area: RectF, source: Source<'_>, media: &mut MediaView, hits: &mut Vec<HitRegion>) {
        if area.w < 1.0 || area.h < 1.0 {
            return;
        }
        let note = (source.note, source.revision);
        let key = (source.note, source.revision, area.w.to_bits(), source.surface, current());
        if self.book.as_ref().is_none_or(|book| book.key != key) {
            self.book = Some(Book::build(p, area.w, source.text, key));
        }
        let Some(book) = self.book.as_ref() else { return };
        if book.units.is_empty() {
            p.text(tr("Write something down…"), area, &TextStyle { size: 12.5, color: p.theme.subtext, ellipsis: false, ..Default::default() });
            return;
        }
        self.scroll = self.scroll.min((book.height - area.h).max(0.0));
        let bottom = self.scroll + area.h;
        let from = book.units.partition_point(|unit| unit.y + unit.h <= self.scroll);
        let mut images = 0;
        p.push_clip(area);
        for unit in book.units.iter().skip(from).take_while(|u| u.y < bottom) {
            // Don't reveal a few dots of a new text row over the footer.
            // Partially scrolled long blocks still use the true viewport.
            if unit.y >= self.scroll && bottom - unit.y < 9.0 {
                break;
            }
            let y = area.y + unit.y - self.scroll;
            let body = RectF { x: area.x + unit.x, y, w: (area.w - unit.x).max(1.0), h: unit.h };
            for depth in 0..unit.quotes {
                let rail = RectF { x: area.x + depth as f32 * 10.0 + 1.0, y, w: 2.0, h: unit.h };
                p.round_rect(rail, 1.0, faint(p.theme.accent_ink(), if depth == 0 { 0x7A } else { 0x48 }));
            }
            if let Some(marker) = &unit.marker {
                let r = RectF { x: body.x - unit.marker_w, y, w: unit.marker_w, h: TARGET };
                draw_marker(p, marker, r, area, book.base, note, hits);
            }
            match &unit.kind {
                UnitKind::Text { rich, pad, look } => {
                    let text = match look {
                        TextLook::Normal => p.theme.text,
                        TextLook::Quiet => p.theme.subtext,
                        TextLook::Code => {
                            let plate = RectF { h: (body.h - 5.0).max(0.0), ..body };
                            p.round_rect(plate, 8.0, faint(p.theme.text, 0x13));
                            p.theme.text
                        }
                    };
                    let content = RectF { x: body.x + pad.0, y: body.y + pad.1, w: body.w - 2.0 * pad.0, ..body };
                    rich.paint(p, content, area, text, note, hits);
                }
                UnitKind::Rule => {
                    p.round_rect(RectF { y: y + 8.0, h: 1.0, ..body }, 0.5, faint(p.theme.text, 0x39));
                }
                UnitKind::Image(id) => {
                    let tile = RectF { y: y + 2.0, w: body.w.min(420.0), h: unit.h - 6.0, ..body };
                    media.paint(p, *id, tile, images < VISIBLE_IMAGE_LIMIT);
                    images += 1;
                }
                UnitKind::TableRow { cells, header, stripe, stacked } => {
                    let tint = if *header {
                        0x19
                    } else if *stripe {
                        0x0A
                    } else {
                        0x04
                    };
                    p.round_rect(body, if *stacked { 6.0 } else { 0.0 }, faint(p.theme.text, tint));
                    if *header {
                        p.round_rect(RectF { h: 2.0, ..body }, 0.0, faint(p.theme.accent_ink(), 0xB0));
                    }
                    if !*stacked {
                        let line = faint(p.theme.text, 0x20);
                        p.round_rect(RectF { y: y + unit.h - 1.0, h: 1.0, ..body }, 0.0, line);
                        for cell in cells.iter().skip(1) {
                            p.round_rect(RectF { x: body.x + cell.x - CELL_X, y, w: 1.0, h: unit.h }, 0.0, line);
                        }
                    }
                    for cell in cells {
                        let content = RectF { x: body.x + cell.x, y: body.y + cell.y, w: cell.w, h: cell.rich.height };
                        if content.y + content.h <= area.y || content.y >= area.y + area.h {
                            continue;
                        }
                        let ink = if cell.label { p.theme.subtext } else { p.theme.text };
                        cell.rich.paint(p, content, area, ink, note, hits);
                    }
                }
            }
        }
        p.pop_clip();
        if book.height > area.h && area.h >= 22.0 {
            let h = (area.h * area.h / book.height).max(18.0);
            let y = area.y + (area.h - h) * self.scroll / (book.height - area.h);
            p.round_rect(RectF { x: area.x + area.w + 5.0, y, w: 2.5, h }, 1.25, faint(p.theme.text, 0x77));
        }
    }
}

fn intersection(a: RectF, b: RectF) -> Option<RectF> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let w = (a.x + a.w).min(b.x + b.w) - x;
    let h = (a.y + a.h).min(b.y + b.h) - y;
    (w >= 1.0 && h >= 1.0).then_some(RectF { x, y, w, h })
}

fn draw_marker(p: &mut Painter, marker: &Marker, r: RectF, clip: RectF, base: f32, note: (usize, u64), hits: &mut Vec<HitRegion>) {
    let accent = p.theme.accent_ink();
    match marker {
        Marker::Bullet => p.circle(r.x + 8.0, r.y + 12.0, 2.0, p.theme.text),
        Marker::Numbered(n) => {
            p.text(&format!("{n}."), RectF { w: (r.w - 5.0).max(1.0), ..r }, &TextStyle { size: base - 0.5, color: p.theme.subtext, align: Align::Right, ..Default::default() })
        }
        Marker::Task { source_at, checked } => {
            let target = RectF { w: TARGET, ..r };
            let face = RectF { x: target.x + 5.0, y: target.y + 5.0, w: 14.0, h: 14.0 };
            if *checked {
                p.round_rect(face, 3.0, accent);
                p.icon(CHECK, face, 10.0, crate::config::readable_ink(p.theme.tint, accent));
            } else {
                p.round_rect_stroke(face, 3.0, 1.2, p.theme.subtext);
            }
            if target.x >= clip.x && target.y >= clip.y && target.x + target.w <= clip.x + clip.w && target.y + target.h <= clip.y + clip.h {
                hits.push(HitRegion {
                    rect: target,
                    action: Action::Note(NoteAction::MarkdownTask { note: note.0, revision: note.1, at: *source_at, checked: *checked }),
                    drag: false,
                });
            }
        }
    }
}

#[derive(Default)]
struct Rich {
    layout: Option<IDWriteTextLayout>,
    height: f32,
    codes: Vec<DWRITE_TEXT_RANGE>,
    links: Vec<(DWRITE_TEXT_RANGE, usize)>,
}

#[derive(Clone, Copy)]
struct RichStyle {
    size: f32,
    weight: u16,
    align: ColumnAlign,
    strike: bool,
    mono: bool,
}

impl RichStyle {
    fn new(size: f32) -> Self {
        Self { size, weight: 400, align: ColumnAlign::None, strike: false, mono: false }
    }
}

impl Rich {
    fn literal(p: &Painter, w: f32, text: &str, st: RichStyle) -> Self {
        let Some(layout) = p.lines(text, w.max(1.0), &TextStyle { size: st.size, weight: st.weight, ..Default::default() }) else {
            return Self::default();
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe {
            let _ = layout.SetTextAlignment(match st.align {
                ColumnAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                ColumnAlign::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
                _ => DWRITE_TEXT_ALIGNMENT_LEADING,
            });
            if st.mono {
                let range = DWRITE_TEXT_RANGE { startPosition: 0, length: text.encode_utf16().count() as u32 };
                let _ = layout.SetFontFamilyName(w!("Consolas"), range);
            }
            let _ = layout.GetMetrics(&mut metrics);
        }
        Self { layout: Some(layout), height: metrics.height, ..Self::default() }
    }

    fn runs(p: &Painter, w: f32, runs: &[Inline], st: RichStyle) -> Self {
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut at = 0;
        for run in runs {
            if run.text.is_empty() {
                continue;
            }
            let len = run.text.encode_utf16().count() as u32;
            spans.push((DWRITE_TEXT_RANGE { startPosition: at, length: len }, run));
            text.push_str(&run.text);
            at += len;
        }
        let mut rich = Self::literal(p, w, &text, st);
        let Some(layout) = &rich.layout else { return rich };
        for (range, run) in spans {
            unsafe {
                if run.bold {
                    let _ = layout.SetFontWeight(DWRITE_FONT_WEIGHT_BOLD, range);
                }
                if run.italic {
                    let _ = layout.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, range);
                }
                if st.strike || run.strike {
                    let _ = layout.SetStrikethrough(true, range);
                }
                if run.code {
                    let _ = layout.SetFontFamilyName(w!("Consolas"), range);
                    rich.codes.push(range);
                }
                if let Some(link) = run.link.as_ref().filter(|link| super::media_ui::safe_web_url(&link.url)) {
                    let _ = layout.SetUnderline(true, range);
                    rich.links.push((range, link.source_at));
                }
            }
        }
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = unsafe { layout.GetMetrics(&mut m) };
        rich.height = m.height;
        rich
    }

    fn paint(&self, p: &mut Painter, body: RectF, outer: RectF, ink: Rgba, note: (usize, u64), hits: &mut Vec<HitRegion>) {
        let Some(layout) = &self.layout else { return };
        let Some(clip) = intersection(body, outer) else { return };
        p.push_clip(clip);
        let accent = p.theme.accent_ink();
        let tone = faint(p.theme.text, 0x19);
        for range in &self.codes {
            each_rect(layout, *range, body, clip, |r| p.round_rect(r, 3.0, tone));
        }
        p.draw_lines(layout, body.x, body.y, ink);
        for &(range, at) in &self.links {
            each_rect(layout, range, body, clip, |rect| {
                p.push_clip(rect);
                p.draw_lines(layout, body.x, body.y, accent);
                p.pop_clip();
                if rect.h >= 4.0 {
                    hits.push(HitRegion { rect, action: Action::Note(NoteAction::MarkdownLink { note: note.0, revision: note.1, at }), drag: false });
                }
            });
        }
        p.pop_clip();
    }
}

fn each_rect(layout: &IDWriteTextLayout, range: DWRITE_TEXT_RANGE, body: RectF, clip: RectF, mut show: impl FnMut(RectF)) {
    let mut first = [DWRITE_HIT_TEST_METRICS::default(); 24];
    let mut n = 0;
    let mut draw = |metrics: &[DWRITE_HIT_TEST_METRICS], n: u32| {
        for m in metrics.iter().take(n as usize) {
            if let Some(r) = intersection(RectF { x: m.left, y: m.top, w: m.width, h: m.height }, clip) {
                show(r);
            }
        }
    };
    if unsafe { layout.HitTestTextRange(range.startPosition, range.length, body.x, body.y, Some(&mut first), &mut n) }.is_ok() {
        draw(&first, n);
    } else if n > first.len() as u32 && n <= 256 {
        let mut wrapped = vec![DWRITE_HIT_TEST_METRICS::default(); n as usize];
        if unsafe { layout.HitTestTextRange(range.startPosition, range.length, body.x, body.y, Some(&mut wrapped), &mut n) }.is_ok() {
            draw(&wrapped, n);
        }
    }
}

struct Book {
    key: BookKey,
    height: f32,
    base: f32,
    units: Vec<Unit>,
}

struct Unit {
    y: f32,
    h: f32,
    x: f32,
    quotes: usize,
    marker: Option<Marker>,
    marker_w: f32,
    kind: UnitKind,
}

enum TextLook {
    Normal,
    Quiet,
    Code,
}

enum UnitKind {
    Text { rich: Rich, pad: (f32, f32), look: TextLook },
    Rule,
    Image(AttachmentId),
    TableRow { header: bool, stripe: bool, stacked: bool, cells: Vec<Cell> },
}

struct Cell {
    x: f32,
    y: f32,
    w: f32,
    label: bool,
    rich: Rich,
}

#[derive(Clone, Copy, Default)]
struct Indent {
    x: f32,
    quote_depth: usize,
    marker_w: f32,
}

impl Book {
    fn push(&mut self, h: f32, indent: Indent, marker: Option<Marker>, kind: UnitKind) {
        self.units.push(Unit { y: self.height, h, x: indent.x, quotes: indent.quote_depth, marker, marker_w: indent.marker_w, kind });
        self.height += h;
    }

    fn build(p: &Painter, width: f32, source: &str, key: BookKey) -> Self {
        let base = if key.3 == Surface::Compact { TEXT } else { 15.0 };
        let mut book = Self { key, height: 0.0, base, units: Vec::new() };
        let doc = markdown::parse(source);
        let mut count = 0usize;
        for block in doc.blocks {
            let layouts = match &block.kind {
                BlockKind::Table { header, rows, .. } => (rows.len() + 1).saturating_mul(header.len()).saturating_mul(2),
                BlockKind::Rule | BlockKind::Image(_) => 0,
                _ => 1,
            };
            if count.saturating_add(layouts) > MAX_LAYOUTS {
                book.limit_notice(p, width);
                return book;
            }
            count += layouts;
            let quotes = block.quote_depth.min(6);
            let nesting = block.list_depth.saturating_sub(1).min(7);
            let parent = (quotes as f32 * 10.0 + nesting as f32 * 17.0).min(width * 0.36);
            let marker_w = match block.marker.as_ref() {
                Some(Marker::Numbered(n)) => (p.text_width(&format!("{n}."), &TextStyle { size: base, ..Default::default() }) + 10.0).clamp(24.0, 90.0),
                Some(Marker::Bullet | Marker::Task { .. }) => 25.0,
                None if block.list_depth > 0 => 25.0,
                None => 0.0,
            };
            let indent = Indent { x: (parent + marker_w).min((width - 24.0).max(0.0)), quote_depth: quotes, marker_w };
            let usable = (width - indent.x).max(1.0);
            match block.kind {
                BlockKind::Paragraph(runs) => book.text_block(p, usable, indent, block.marker, &runs, None),
                BlockKind::Heading(level, runs) => book.text_block(p, usable, indent, block.marker, &runs, Some(level)),
                BlockKind::Code(code) => {
                    let code = code.strip_suffix('\n').unwrap_or(&code);
                    let rich = Rich::literal(p, usable - 18.0, code, RichStyle { mono: true, ..RichStyle::new(base - 0.5) });
                    let height = (rich.height + 21.0).max(30.0);
                    book.push(height, indent, block.marker, UnitKind::Text { rich, pad: (9.0, 7.0), look: TextLook::Code });
                }
                BlockKind::Rule => book.push(18.0, indent, block.marker, UnitKind::Rule),
                BlockKind::Image(id) => {
                    let h = if key.3 == Surface::Compact { 58.0 } else { 181.0 };
                    book.push(h, indent, block.marker, UnitKind::Image(id));
                }
                BlockKind::Table { align, header, rows } => book.table(p, usable, indent, align, header, rows),
            }
        }
        if doc.truncated {
            book.limit_notice(p, width);
        }
        book
    }

    fn text_block(&mut self, p: &Painter, usable: f32, indent: Indent, marker: Option<Marker>, runs: &[Inline], heading: Option<u8>) {
        let strike = matches!(marker, Some(Marker::Task { checked: true, .. }));
        let (weight, size, top, gap) = match heading {
            Some(n) => (
                700,
                self.base
                    + match n {
                        1 => 7.5,
                        2 => 4.5,
                        3 => 2.5,
                        _ => 1.0,
                    },
                2.0,
                4.0,
            ),
            None if marker.is_some() => (400, self.base, 3.0, 2.0),
            None => (400, self.base, 1.0, 5.0),
        };
        let rich = Rich::runs(p, usable, runs, RichStyle { weight, strike, ..RichStyle::new(size) });
        let height = (rich.height + top + gap).max(if marker.is_some() { TARGET } else { size });
        self.push(height, indent, marker, UnitKind::Text { rich, pad: (0.0, top), look: if strike { TextLook::Quiet } else { TextLook::Normal } });
    }

    fn limit_notice(&mut self, p: &Painter, width: f32) {
        let rich = Rich::literal(p, width, tr("This note is too long to preview. Select Edit to read all of it."), RichStyle::new(12.5));
        self.push((rich.height + 10.0).max(20.0), Indent::default(), None, UnitKind::Text { rich, pad: (0.0, 4.0), look: TextLook::Quiet });
    }

    fn table(&mut self, p: &Painter, width: f32, indent: Indent, align: Vec<ColumnAlign>, header: Vec<Vec<Inline>>, rows: Vec<Vec<Vec<Inline>>>) {
        let cols = header.len();
        if cols == 0 {
            return;
        }
        let size = (self.base - 0.5).max(12.0);
        if width < MIN_COL * cols as f32 {
            // Narrow views retain every cell without illegible tiny text or
            // a hidden horizontal gesture. Repeat each column name above its value.
            let notice = Rich::literal(p, width, tr("Table shown as rows"), RichStyle { weight: 600, ..RichStyle::new(11.5) });
            self.push((notice.height + 7.0).max(20.0), indent, None, UnitKind::Text { rich: notice, pad: (0.0, 3.0), look: TextLook::Quiet });
            let mut make = |values: &[Vec<Inline>], index: usize| {
                let mut y = CELL_Y;
                let mut cells = Vec::new();
                let w = (width - 2.0 * CELL_X).max(1.0);
                for (i, label) in header.iter().enumerate() {
                    let rich = Rich::runs(p, w, label, RichStyle { weight: 600, ..RichStyle::new(size - 1.0) });
                    y += 2.0;
                    let next = rich.height;
                    cells.push(Cell { x: CELL_X, y, w, label: true, rich });
                    y += next;
                    if let Some(value) = values.get(i) {
                        let st = RichStyle { align: align.get(i).copied().unwrap_or(ColumnAlign::None), ..RichStyle::new(size) };
                        let rich = Rich::runs(p, w, value, st);
                        let h = rich.height;
                        cells.push(Cell { x: CELL_X, y, w, label: false, rich });
                        y += h + 5.0;
                    }
                }
                self.push(y + CELL_Y, indent, None, UnitKind::TableRow { cells, header: false, stripe: index % 2 == 0, stacked: true });
                self.push(5.0, indent, None, UnitKind::Text { rich: Rich::default(), pad: (0.0, 0.0), look: TextLook::Normal });
            };
            if rows.is_empty() {
                make(&[], 0);
            }
            for (i, row) in rows.iter().enumerate() {
                make(row, i);
            }
            return;
        }

        let widths = column_widths(width, &header, &rows);
        for (index, row) in std::iter::once(&header).chain(rows.iter()).enumerate() {
            let title = index == 0;
            let mut x = 0.0;
            let mut h: f32 = 24.0;
            let mut cells = Vec::with_capacity(cols);
            for (i, &col) in widths.iter().enumerate() {
                let w = (col - 2.0 * CELL_X).max(1.0);
                let runs = row.get(i).map_or(&[][..], Vec::as_slice);
                let rich =
                    Rich::runs(p, w, runs, RichStyle { align: align.get(i).copied().unwrap_or(ColumnAlign::None), weight: if title { 650 } else { 400 }, ..RichStyle::new(size) });
                h = h.max(rich.height + 2.0 * CELL_Y + 1.0);
                cells.push(Cell { x: x + CELL_X, y: CELL_Y, w, label: false, rich });
                x += col;
            }
            self.push(h, indent, None, UnitKind::TableRow { cells, header: title, stripe: index % 2 != 0, stacked: false });
        }
        self.push(6.0, indent, None, UnitKind::Text { rich: Rich::default(), pad: (0.0, 0.0), look: TextLook::Normal });
    }
}

fn column_widths(width: f32, header: &[Vec<Inline>], rows: &[Vec<Vec<Inline>>]) -> Vec<f32> {
    let mut weights = Vec::with_capacity(header.len());
    let len = |spans: &[Inline]| spans.iter().map(|span| span.text.chars().take(32).count()).sum::<usize>();
    for (i, title) in header.iter().enumerate() {
        let count = rows.iter().take(12).filter_map(|row| row.get(i)).map(|spans| len(spans)).fold(len(title), usize::max);
        weights.push((count.clamp(5, 40) as f32).sqrt());
    }
    let extra = (width - MIN_COL * header.len() as f32).max(0.0);
    let sum: f32 = weights.iter().sum();
    weights.into_iter().map(|w| MIN_COL + (extra * w / sum)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::layout::{SizeClass, shoulder_snapped_dip};
    use crate::panels::panel_order;
    use crate::render::device::RenderDevice;
    use crate::ui::{hit::hit_test, painter::shot, tabs::draw_tabs};
    use windows::Win32::Foundation::HWND;

    const TABLE: &str = r#"## Release board

| Workstream | Owner | Done |
| :-- | :--: | --: |
| **Review** the wide message and verify it wraps instead of overlapping the owner | QA | 2 / 3 |
| Regression \| limits | Engineering | 12 / 12 |
| [Read checklist](https://example.invalid/guide) | Studio | `ready` |

Continue below the table.
"#;

    const WIDE: &str = r#"| Item | Owner | Status | Priority | Limit | Evidence |
| :-- | :--: | --: | -- | -- | -- |
| **Release** | Studio | Ready | High | 8 | Verified |
"#;

    const TEXT_SAMPLE: &str = r#"# Field guide

Some **bold**, *italic*, ~~retired~~ and `exact_code()` share a line.

> **Notes.** Track only what you can verify.
>
> - [ ] Visit [the checklist](https://example.invalid/check)
>   - Nested detail

1. Phase one
   1. Nested phase
2. Phase two

---

~~~rust
fn sample() {
    status("local only");
}
~~~

    indented_code()

<div onclick="ignored()">inert HTML</div>

![Remote image remains inert](https://example.invalid/never-fetch.png)
"#;

    fn fake(s: &str) -> NotesPanel {
        let mut panel = NotesPanel::new();
        panel.notes.push(Note { text: s.into(), at_ms: now_unix_ms() });
        panel.open_note(0);
        panel
    }

    fn intersects(a: RectF, b: RectF) -> bool {
        intersection(a, b).is_some()
    }

    #[test]
    fn column_widths_preserve_space_and_reserve_readable_cells() {
        let cell = |s: &str| vec![Inline { text: s.into(), bold: false, italic: false, code: false, strike: false, link: None }];
        let header = [cell("Item"), cell("Owner"), cell("Status")];
        let rows = [vec![cell("A longer description that must receive more space"), cell("QA"), cell("Done")]];
        for w in [183.0, 240.0, 350.0, 750.0] {
            let cols = column_widths(w, &header, &rows);
            assert!(cols.iter().all(|c| *c >= MIN_COL));
            assert!((cols.iter().sum::<f32>() - w).abs() < 0.02);
            assert!(cols[0] >= cols[1]);
        }
    }

    #[test]
    #[ignore = "offscreen Windows renderer with synthetic Markdown; no personal notes, browser or active desktop"]
    fn picture_notes_markdown_document() {
        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let hwnd = HWND::default();
        let (tx, _rx) = EventSender::new(hwnd);
        let mut cfg = Config::default();
        let order = panel_order(&cfg.panels);
        for (surface, w, h, scale) in [(Surface::Compact, 520, 200, 2.0), (Surface::Compact, 560, 260, 2.0), (Surface::Detached, 920, 640, 1.25)] {
            cfg.island.expanded_w = w as f32;
            cfg.island.expanded_h = h as f32;
            let tag = if surface == Surface::Compact { "compact" } else { "full" };
            for theme in ["glass", "light"] {
                let mut ctx = Ctx { cfg: &cfg, tx: &tx, hwnd, dev: &dev };
                let draw = |part: &str, n: &mut NotesPanel| {
                    let mut hits = Vec::new();
                    let mut bounds = RectF { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
                    shot::themed_at(&format!("notes-markdown-{tag}-{theme}-{w}-{part}"), w, h, scale, &cfg.themes[theme], |p| {
                        if surface == Surface::Detached {
                            n.draw_detached(p, bounds, &mut hits);
                        } else {
                            let sh = shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, 1.0);
                            let full = RectF { x: sh, w: bounds.w - sh * 2.0, ..bounds };
                            bounds = draw_tabs(p, full, &order, PanelId::Notes, &mut hits);
                            n.draw(p, bounds, &mut hits);
                        }
                    });
                    (bounds, hits)
                };
                let mut n = fake(TABLE);
                let (_, edit) = draw("edit", &mut n);
                assert!(edit.iter().any(|hit| hit.action == Action::Note(NoteAction::FocusEdit)));
                assert!(!edit.iter().any(|hit| matches!(hit.action, Action::Note(NoteAction::MarkdownLink { .. }))));
                assert!(n.on_action(&Action::Note(NoteAction::ShowPreview), &mut ctx));
                let (_, first) = draw("table", &mut n);
                let book = n.format_view.book.as_ref().unwrap();
                let header = book.units.iter().find(|u| matches!(u.kind, UnitKind::TableRow { header: true, .. })).unwrap();
                let UnitKind::TableRow { cells, stacked: false, .. } = &header.kind else { panic!("three columns stay grid") };
                let actual: Vec<_> = cells.iter().map(|c| unsafe { c.rich.layout.as_ref().unwrap().GetTextAlignment() }).collect();
                assert_eq!(actual, [DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING]);
                let wrapped = book.units.iter().find(|u| matches!(u.kind, UnitKind::TableRow { header: false, .. })).unwrap();
                // The compact measurement wraps the long cell and raises its row.
                if surface == Surface::Compact {
                    assert!(wrapped.h >= header.h + 10.0);
                }
                let header_y = header.y;
                n.format_view.scroll = header_y;
                let (bounds, second) = draw("table-scroll", &mut n);
                n.format_view.scroll = n.format_view.book.as_ref().unwrap().height;
                let (_, last) = draw("table-last", &mut n);
                for h in first.iter().chain(&second).chain(&last).filter(|h| matches!(h.action, Action::Note(NoteAction::MarkdownLink { .. }))) {
                    assert!(h.rect.x >= bounds.x && h.rect.y >= bounds.y && h.rect.x + h.rect.w <= bounds.x + bounds.w + 0.01 && h.rect.y + h.rect.h <= bounds.y + bounds.h + 0.01);
                    assert!(!second.iter().any(|b| b.action == Action::Note(NoteAction::Delete) && intersects(h.rect, b.rect)));
                }
                assert_eq!(n.text.text(), TABLE);

                let mut wide = fake(WIDE);
                assert!(wide.on_action(&Action::Note(NoteAction::ShowPreview), &mut ctx));
                draw("table-wide", &mut wide);
                let wide_book = wide.format_view.book.as_ref().unwrap();
                let row = wide_book
                    .units
                    .iter()
                    .find_map(|u| match &u.kind {
                        UnitKind::TableRow { cells, stacked, .. } => Some((cells, *stacked)),
                        _ => None,
                    })
                    .unwrap();
                if surface == Surface::Compact {
                    assert!(row.1 && row.0.len() == 12, "all six pairs are present in stacked table");
                }

                let mut doc = fake(TEXT_SAMPLE);
                assert!(doc.on_action(&Action::Note(NoteAction::ShowPreview), &mut ctx));
                let (_, initial) = draw("prose", &mut doc);
                let task_y = doc.format_view.book.as_ref().unwrap().units.iter().find(|u| matches!(u.marker, Some(Marker::Task { .. }))).unwrap().y;
                doc.format_view.scroll = task_y;
                let (_, task_hits) = draw("task", &mut doc);
                let task = task_hits.iter().find(|hit| matches!(hit.action, Action::Note(NoteAction::MarkdownTask { checked: false, .. }))).unwrap();
                let action = hit_test(&task_hits, task.rect.x + 7.0, task.rect.y + 8.0).unwrap().action.clone();
                assert_eq!(task.action, action);
                assert!(doc.on_action(&action, &mut ctx));
                assert!(doc.text.text().contains("> - [x] Visit [the checklist]"));
                assert!(!doc.on_action(&action, &mut ctx), "a stale checkbox cannot toggle again");
                draw("checked", &mut doc);

                let code_y = doc.format_view.book.as_ref().unwrap().units.iter().find(|u| matches!(u.kind, UnitKind::Text { look: TextLook::Code, .. })).unwrap().y;
                doc.format_view.scroll = code_y;
                let (_, code_hits) = draw("code", &mut doc);
                doc.format_view.scroll = doc.format_view.book.as_ref().unwrap().height;
                let (_, end) = draw("end", &mut doc);
                // The initial compact viewport can hide the legitimate quote
                // link. Validate the exact current source of each painted
                // link, regardless of when its clipped glyphs become visible.
                let expected_at = TEXT_SAMPLE.find("[the checklist]").unwrap();
                let mut seen = false;
                for hit in initial.iter().chain(&task_hits).chain(&code_hits).chain(&end) {
                    if let Action::Note(NoteAction::MarkdownLink { at, .. }) = &hit.action {
                        assert_eq!(*at, expected_at, "only the authored quote link is interactive");
                        assert_eq!(markdown::link_at(doc.text.text(), *at).as_deref(), Some("https://example.invalid/check"));
                        seen = true;
                    }
                }
                assert!(seen, "one viewport must expose the authored quote link");
                assert!(code_hits.iter().all(|h| h.rect.h > 0.0));
                assert!(doc.text.text().contains("<div onclick=\"ignored()\">inert HTML</div>"));
            }
        }
    }
}
