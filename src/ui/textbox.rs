//! A place for text of several lines: the mouse, the keys, the clipboard and
//! how it looks. What the text is lives in `edit`.

use std::ops::Range;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::DirectWrite::{DWRITE_HIT_TEST_METRICS, IDWriteTextLayout};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VIRTUAL_KEY, VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_SHIFT, VK_UP};
use windows::core::BOOL;

use super::edit::{Text, from_utf16, to_utf16};
use super::field::Keyboard;
use super::scroll::{THUMB_W, into_view};
use crate::clipboard::watch::{self, Payload};
use crate::config::Rgba;
use crate::layout::RectF;
use crate::log;
use crate::ui::painter::{Painter, TextStyle};

const WHEEL_STEP: f32 = 48.0;
const CARET_W: f32 = 1.5;
/// Selections longer than this many lines are drawn up to there.
const MAX_LINES: usize = 64;

/// What Ctrl and a letter arrive as.
const CTRL_A: char = '\u{1}';
const CTRL_C: char = '\u{3}';
const CTRL_V: char = '\u{16}';
const CTRL_X: char = '\u{18}';
const CTRL_Y: char = '\u{19}';
const CTRL_Z: char = '\u{1a}';
const CTRL_BACKSPACE: char = '\u{7f}';

#[derive(Default)]
pub struct TextBox {
    text: Text,
    pub keys: Keyboard,
    /// As drawn last: where, and the lines.
    area: RectF,
    lines: Option<IDWriteTextLayout>,
    scroll: f32,
    /// The caret has moved since: bring it into view.
    follow: bool,
    /// Where up and down keep to.
    column: Option<f32>,
    clipboard_problem: bool,
}

/// Text in the Windows clipboard uses CRLF; notes loaded from older files
/// may already use it. Convert the copied text, not the original note.
fn clipboard_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
}

fn held(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(key.0.into()) < 0 }
}

/// A position marker in the right margin, outside the text and selection.
fn scroll_marker(area: RectF, height: f32, scroll: f32) -> Option<RectF> {
    if height <= area.h || area.h <= 18.0 {
        return None;
    }
    let h = (area.h * area.h / height).max(18.0);
    let y = area.y + (area.h - h) * (scroll / (height - area.h));
    Some(RectF { x: area.x + area.w + 5.0, y, w: THUMB_W, h })
}

impl TextBox {
    pub fn text(&self) -> &str {
        self.text.as_str()
    }

    /// Open at the first line. Only editing or moving the caret should scroll.
    pub fn set(&mut self, text: &str) {
        self.text = Text::new(text);
        self.text.go_to(0, false);
        self.lines = None;
        self.scroll = 0.0;
        self.follow = false;
        self.column = None;
        self.clipboard_problem = false;
    }

    pub(crate) fn positions(&self) -> (usize, usize) {
        self.text.positions()
    }

    pub(crate) fn edit_transaction(&mut self, range: Range<usize>, replacement: &str, caret: usize, anchor: usize) -> bool {
        if !self.text.edit_transaction(range, replacement, caret, anchor) {
            return false;
        }
        self.moved();
        true
    }

    pub fn clipboard_problem(&self) -> bool {
        self.clipboard_problem
    }

    fn moved(&mut self) {
        self.follow = true;
        self.column = None;
    }

    /// The caret's place in the lines (x, top, height).
    fn caret(&self) -> Option<(f32, f32, f32)> {
        let lines = self.lines.as_ref()?;
        let (mut x, mut y, mut m) = (0f32, 0f32, DWRITE_HIT_TEST_METRICS::default());
        unsafe { lines.HitTestTextPosition(to_utf16(self.text(), self.text.caret()), false, &mut x, &mut y, &mut m).ok()? };
        Some((x, y, m.height))
    }

    /// The actual painted caret in this surface's DIP coordinates. Never
    /// anchor a popup to a different layout or to a scrolled-off caret.
    pub(crate) fn caret_rect(&self) -> Option<RectF> {
        let (x, y, h) = self.caret()?;
        let view = self.area;
        let y = view.y + y - self.scroll;
        let bottom = (y + h).min(view.y + view.h);
        let top = y.max(view.y);
        if view.w < CARET_W || bottom <= top {
            return None;
        }
        Some(RectF { x: (view.x + x).clamp(view.x, view.x + view.w - CARET_W), y: top, w: CARET_W, h: bottom - top })
    }

    /// The place in the text nearest to a point in the lines.
    fn at(&self, x: f32, y: f32) -> Option<usize> {
        let lines = self.lines.as_ref()?;
        let (mut after, mut inside, mut m) = (BOOL(0), BOOL(0), DWRITE_HIT_TEST_METRICS::default());
        unsafe { lines.HitTestPoint(x, y, &mut after, &mut inside, &mut m).ok()? };
        Some(from_utf16(self.text(), m.textPosition + if after.as_bool() { m.length } else { 0 }))
    }

    /// The button went down at a point of the island; whether it was in here.
    pub fn press(&mut self, x: f32, y: f32) -> bool {
        if !self.area.contains(x, y) {
            return false;
        }
        self.point(x, y, held(VK_SHIFT) && self.keys.has_keyboard());
        true
    }

    /// It is still down and has moved: select up to there.
    pub fn drag(&mut self, x: f32, y: f32) {
        self.point(x, y, true);
    }

    fn point(&mut self, x: f32, y: f32, select: bool) {
        if let Some(at) = self.at(x - self.area.x, y - self.area.y + self.scroll) {
            self.text.go_to(at, select);
            self.moved();
        }
    }

    /// Up or down by a line.
    fn step(&mut self, down: bool, select: bool) {
        let Some((_, _, h)) = self.caret() else { return };
        self.go_by(down, h, select);
    }

    /// Up or down by what shows less a line, as in Notepad. The view goes
    /// along, so the caret keeps its place on the screen.
    fn page(&mut self, down: bool, select: bool) {
        let Some((_, _, h)) = self.caret() else { return };
        let by = (self.area.h - h).max(h);
        self.go_by(down, by, select);
        let limit = (self.height().unwrap_or(0.0) - self.area.h).max(0.0);
        self.scroll = (self.scroll + if down { by } else { -by }).clamp(0.0, limit);
    }

    /// To the line `by` below the caret's, or above it, in the same column;
    /// past the first or the last line, to that end.
    fn go_by(&mut self, down: bool, by: f32, select: bool) {
        let Some((x, y, h)) = self.caret() else { return };
        let column = self.column.unwrap_or(x);
        let middle = y + h / 2.0;
        let to = if down { middle + by } else { middle - by };
        let edge = if down { self.text().len() } else { 0 };
        let at = if to < 0.0 { Some(edge) } else { self.at(column, to) };
        // On the last line there is nothing below it: to its end.
        let last = down && self.height().is_some_and(|all| to > all);
        self.text.go_to(if last { edge } else { at.unwrap_or(edge) }, select);
        self.follow = true;
        self.column = Some(column);
    }

    fn height(&self) -> Option<f32> {
        let mut m = Default::default();
        unsafe { self.lines.as_ref()?.GetMetrics(&mut m).ok()? };
        Some(m.height)
    }

    /// The start or the end of the line the caret is in, as it is drawn.
    fn line_end(&mut self, end: bool, select: bool) {
        let Some((_, y, h)) = self.caret() else { return };
        if let Some(at) = self.at(if end { self.area.w * 4.0 } else { -1.0 }, y + h / 2.0) {
            self.text.go_to(at, select);
            self.moved();
        }
    }

    /// Whether the key meant something here.
    pub fn on_key(&mut self, key: VIRTUAL_KEY, select: bool, word: bool) -> bool {
        match key {
            VK_LEFT => self.text.left(word, select),
            VK_RIGHT => self.text.right(word, select),
            VK_DELETE => self.text.delete(word),
            VK_HOME if word => self.text.go_to(0, select),
            VK_END if word => self.text.go_to(self.text().len(), select),
            VK_UP | VK_DOWN => {
                self.step(key == VK_DOWN, select);
                return true;
            }
            VK_PRIOR | VK_NEXT => {
                self.page(key == VK_NEXT, select);
                return true;
            }
            VK_HOME | VK_END => {
                self.line_end(key == VK_END, select);
                return true;
            }
            _ => return false,
        }
        self.moved();
        true
    }

    /// A typed character, or Ctrl and a letter, with the message's captured Shift state.
    pub fn on_char(&mut self, c: char, hwnd: HWND, shift: bool) {
        match c {
            '\r' | '\n' => self.text.type_char('\n'),
            '\u{8}' => self.text.backspace(false),
            CTRL_BACKSPACE => self.text.backspace(true),
            CTRL_A => self.text.select_all(),
            CTRL_C | CTRL_X => self.copy_selection(c == CTRL_X, |selected| {
                watch::write(hwnd, Payload::Text(&clipboard_text(selected))).inspect_err(|e| log::debug(&format!("copying from a note failed: {e}"))).is_ok()
            }),
            CTRL_V => {
                if let Some(t) = watch::read_text(hwnd) {
                    self.text.insert(&t);
                }
            }
            CTRL_Y => {
                self.text.redo();
            }
            CTRL_Z => {
                if shift {
                    self.text.redo();
                } else {
                    self.text.undo();
                }
            }
            '\t' => self.text.type_char('\t'),
            c if c.is_control() => return,
            c => self.text.type_char(c),
        }
        self.moved();
    }

    fn copy_selection(&mut self, cut: bool, write: impl FnOnce(&str) -> bool) {
        if self.text.selection().is_empty() {
            return;
        }
        self.clipboard_problem = !write(self.text.selected());
        // A02: a locked or failing clipboard must never turn Cut into Delete.
        if cut && !self.clipboard_problem {
            self.text.backspace(false);
        }
    }

    pub fn on_wheel(&mut self, delta: i32) {
        self.scroll -= delta as f32 / 120.0 * WHEEL_STEP;
    }

    /// Leave 8 DIPs to the right of `r` for the scroll marker.
    pub fn draw(&mut self, p: &mut Painter, r: RectF, hint: &str, size: f32) {
        let theme = p.theme.clone();
        let st = TextStyle { size, color: theme.text, ..TextStyle::default() };
        self.area = r;
        self.lines = p.lines(self.text(), r.w, &st);
        let Some(lines) = self.lines.clone() else { return };
        let caret = self.caret();
        if let Some((_, y, h)) = caret.filter(|_| std::mem::take(&mut self.follow)) {
            self.scroll = into_view(self.scroll, y, y + h, r.h);
        }
        let height = self.height().unwrap_or(0.0);
        self.scroll = self.scroll.min(height - r.h).max(0.0);
        p.push_clip(r);
        let origin = (r.x, r.y - self.scroll);
        if self.keys.active() {
            for s in self.selected_lines(&lines, origin) {
                p.round_rect(s, 2.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x55));
            }
        }
        p.draw_lines(&lines, origin.0, origin.1, theme.text);
        if let Some((x, y, h)) = caret.filter(|_| self.keys.active()) {
            let x = (origin.0 + x).min(r.x + r.w - CARET_W);
            p.round_rect(RectF { x, y: origin.1 + y, w: CARET_W, h }, CARET_W / 2.0, theme.text);
        }
        p.pop_clip();
        if let Some(mark) = scroll_marker(r, height, self.scroll) {
            let c = theme.text;
            p.round_rect(mark, mark.w / 2.0, Rgba(c.0, c.1, c.2, 0x77));
        }
        if self.text().is_empty() && !self.keys.active() {
            p.text(hint, RectF { h: size * 1.4, ..r }, &TextStyle { color: theme.subtext, ..st });
        }
    }

    fn selected_lines(&self, lines: &IDWriteTextLayout, (x, y): (f32, f32)) -> Vec<RectF> {
        let s = self.text.selection();
        if s.is_empty() {
            return Vec::new();
        }
        let (from, to) = (to_utf16(self.text(), s.start), to_utf16(self.text(), s.end));
        let mut found = vec![DWRITE_HIT_TEST_METRICS::default(); MAX_LINES];
        let mut n = 0;
        // More than fit: the first ones are still filled in.
        let _ = unsafe { lines.HitTestTextRange(from, to - from, x, y, Some(&mut found), &mut n) };
        found.iter().take((n as usize).min(MAX_LINES)).map(|m| RectF { x: m.left, y: m.top, w: m.width.max(3.0), h: m.height }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_format_clipboard_exports_literal_markdown_without_doubling_crlf() {
        let source = "1. caf\u{e9}\r\n- [x] \u{1f3ae}\nlast\rrule";
        assert_eq!(clipboard_text(source), "1. caf\u{e9}\r\n- [x] \u{1f3ae}\r\nlast\r\nrule");
    }

    use crate::ui::painter::shot;

    const AREA: RectF = RectF { x: 10.0, y: 10.0, w: 120.0, h: 60.0 };

    fn drawn(b: &mut TextBox) {
        shot::drawn(&shot::device(), (200, 100), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| b.draw(p, AREA, "", 13.0));
    }

    fn typed(text: &str) -> TextBox {
        let mut b = TextBox::default();
        for c in text.chars() {
            b.on_char(c, HWND::default(), false);
        }
        drawn(&mut b);
        b
    }

    #[test]
    fn a02_cut_keeps_text_and_selection_when_the_clipboard_refuses() {
        let mut b = TextBox::default();
        b.set("keep this");
        b.text.go_to(4, true);
        b.copy_selection(true, |text| {
            assert_eq!(text, "keep");
            false
        });
        assert_eq!(b.text(), "keep this");
        assert_eq!(b.text.selected(), "keep");
        assert!(b.clipboard_problem());
        b.copy_selection(true, |text| text == "keep");
        assert_eq!(b.text(), " this");
        assert!(!b.clipboard_problem());
    }

    #[test]
    fn opening_long_text_starts_at_the_top_and_scrolling_stays_put() {
        let mut b = TextBox::default();
        for text in ["First line\n".repeat(40), "One long paragraph that wraps. ".repeat(40)] {
            b.set(&text);
            drawn(&mut b);
            assert!(b.height().unwrap() > AREA.h);
            assert_eq!(b.scroll, 0.0);
            assert_eq!(b.text.selection(), 0..0);

            b.on_wheel(-120);
            drawn(&mut b);
            drawn(&mut b);
            assert_eq!(b.scroll, WHEEL_STEP);

            b.on_char(CTRL_A, HWND::default(), false);
            drawn(&mut b);
            assert!(b.scroll > WHEEL_STEP);
        }
    }

    #[test]
    fn the_scroll_marker_tracks_overflow_without_covering_text() {
        assert!(scroll_marker(AREA, AREA.h, 0.0).is_none());
        let top = scroll_marker(AREA, 600.0, 0.0).unwrap();
        let bottom = scroll_marker(AREA, 600.0, 600.0 - AREA.h).unwrap();
        assert!(top.x >= AREA.x + AREA.w && top.x + top.w <= AREA.x + AREA.w + 8.0);
        assert_eq!(top.y, AREA.y);
        assert!(bottom.y > top.y && bottom.h == top.h);
        assert_eq!(bottom.y + bottom.h, AREA.y + AREA.h);
    }

    #[test]
    fn scrolling_shows_the_caret_and_no_more_than_needed() {
        assert_eq!(into_view(0.0, 10.0, 26.0, 60.0), 0.0);
        assert_eq!(into_view(0.0, 80.0, 96.0, 60.0), 36.0);
        assert_eq!(into_view(50.0, 10.0, 26.0, 60.0), 10.0);
    }

    #[test]
    fn a_click_puts_the_caret_there_and_dragging_selects() {
        let mut b = typed("one\ntwo\nthree");
        assert!(!b.press(5.0, 5.0));
        assert!(b.press(11.0, 12.0));
        assert_eq!(b.text.caret(), 0);
        b.drag(129.0, 30.0 + 2.0);
        assert_eq!(b.text.selected(), "one\ntwo");
        b.press(129.0, 69.0);
        assert_eq!(b.text.caret(), b.text().len());
    }

    #[test]
    fn up_and_down_keep_to_their_column() {
        let mut b = typed("long line\nx\nlong line");
        let end = b.text.caret();
        b.step(false, false);
        assert_eq!(b.text.caret(), "long line\nx".len());
        b.step(false, false);
        assert_eq!(b.text.caret(), "long line".len());
        b.step(true, false);
        b.step(true, false);
        assert_eq!(b.text.caret(), end);
        b.step(true, false);
        assert_eq!(b.text.caret(), end);
        b.text.go_to(2, false);
        b.step(false, false);
        assert_eq!(b.text.caret(), 0);
    }

    #[test]
    fn an_empty_last_line_has_the_caret() {
        let mut b = typed("one\n");
        let (x, y, h) = b.caret().unwrap();
        assert!(x < 1.0 && y >= h * 0.9, "{x} {y} {h}");
        b.on_char('\r', HWND::default(), false);
        drawn(&mut b);
        assert!(b.caret().unwrap().1 > y);
    }

    #[test]
    fn home_and_end_go_by_the_lines_on_show() {
        let mut b = typed("a sentence that needs several lines here");
        b.line_end(false, false);
        let start = b.text.caret();
        assert!(start > 0);
        b.step(false, false);
        b.line_end(true, false);
        assert!(b.text.caret() <= start && b.text.caret() > 0);
    }

    #[test]
    fn long_texts_scroll_to_where_one_writes() {
        let b = typed(&"line\n".repeat(40));
        assert!(b.scroll > 400.0);
    }

    #[test]
    fn page_keys_go_by_what_shows_and_keep_the_caret_in_view() {
        let mut b = TextBox::default();
        b.set(&"line\n".repeat(40));
        drawn(&mut b);
        assert!(b.on_key(VK_NEXT, false, false));
        drawn(&mut b);
        let (_, y, h) = b.caret().unwrap();
        assert!(y > 1.5 * h && b.scroll > 0.0, "{y} {h} {}", b.scroll);
        assert!(y >= b.scroll && y + h <= b.scroll + AREA.h, "{y} {h} {}", b.scroll);
        assert!(b.on_key(VK_PRIOR, false, false));
        drawn(&mut b);
        assert_eq!((b.text.caret(), b.scroll), (0, 0.0));
        let end = b.text().len();
        (0..20).for_each(|_| {
            assert!(b.on_key(VK_NEXT, true, false));
        });
        drawn(&mut b);
        assert_eq!(b.text.caret(), end);
        assert_eq!(b.text.selection(), 0..end);
    }
}
