//! A place for text of several lines: the mouse, the keys, the clipboard and
//! how it looks. What the text is lives in `edit`.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::DirectWrite::{DWRITE_HIT_TEST_METRICS, IDWriteTextLayout};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_SHIFT, VK_UP};
use windows::core::BOOL;

use super::edit::{Text, from_utf16, to_utf16};
use super::field::Keyboard;
use super::scroll::{self, into_view};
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
}

fn held(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(key.0.into()) < 0 }
}

impl TextBox {
    pub fn text(&self) -> &str {
        self.text.as_str()
    }

    /// Another text, shown from its top with the caret at its start, as a
    /// page is read: a long note opens at its first lines, not its last.
    pub fn set(&mut self, text: &str) {
        self.text = Text::new(text);
        self.text.go_to(0, false);
        self.lines = None;
        self.scroll = 0.0;
        self.moved();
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
        self.scroll += if down { by } else { -by };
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

    /// The marker of a text longer than its area, as drawn last: its top
    /// below the area's and its height. None when all of it shows.
    pub fn thumb(&self) -> Option<(f32, f32)> {
        scroll::thumb(self.area.h, self.height()?, self.scroll)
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
    pub fn on_key(&mut self, key: VIRTUAL_KEY) -> bool {
        let (word, select) = (held(VK_CONTROL), held(VK_SHIFT));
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

    /// A typed character, or Ctrl and a letter.
    pub fn on_char(&mut self, c: char, hwnd: HWND) {
        match c {
            '\r' | '\n' => self.text.type_char('\n'),
            '\u{8}' => self.text.backspace(false),
            CTRL_BACKSPACE => self.text.backspace(true),
            CTRL_A => self.text.select_all(),
            CTRL_C => self.copy(hwnd),
            CTRL_X => {
                self.copy(hwnd);
                if !self.text.selection().is_empty() {
                    self.text.backspace(false);
                }
            }
            CTRL_V => {
                if let Some(t) = watch::read_text(hwnd) {
                    self.text.insert(&t);
                }
            }
            CTRL_Z => {
                self.text.undo();
            }
            '\t' => self.text.type_char('\t'),
            c if c.is_control() => return,
            c => self.text.type_char(c),
        }
        self.moved();
    }

    fn copy(&self, hwnd: HWND) {
        if self.text.selection().is_empty() {
            return;
        }
        if let Err(e) = watch::write(hwnd, Payload::Text(&self.text.selected().replace('\n', "\r\n"))) {
            log::debug(&format!("copying from a note failed: {e}"));
        }
    }

    pub fn on_wheel(&mut self, delta: i32) {
        self.scroll -= delta as f32 / 120.0 * WHEEL_STEP;
    }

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
        self.scroll = self.scroll.min(self.height().unwrap_or(0.0) - r.h).max(0.0);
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
    use crate::ui::painter::shot;

    const AREA: RectF = RectF { x: 10.0, y: 10.0, w: 120.0, h: 60.0 };

    fn drawn(b: &mut TextBox) {
        shot::drawn(&shot::device(), (200, 100), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| b.draw(p, AREA, "", 13.0));
    }

    fn with(text: &str) -> TextBox {
        let mut b = TextBox::default();
        b.set(text);
        drawn(&mut b);
        b
    }

    /// With the caret moved to the end, as after Ctrl+End.
    fn at_end(text: &str) -> TextBox {
        let mut b = with(text);
        b.text.go_to(b.text().len(), false);
        b.moved();
        drawn(&mut b);
        b
    }

    #[test]
    fn a_click_puts_the_caret_there_and_dragging_selects() {
        let mut b = with("one\ntwo\nthree");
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
        let mut b = at_end("long line\nx\nlong line");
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
        let mut b = at_end("one\n");
        let (x, y, h) = b.caret().unwrap();
        assert!(x < 1.0 && y >= h * 0.9, "{x} {y} {h}");
        b.on_char('\r', HWND::default());
        drawn(&mut b);
        assert!(b.caret().unwrap().1 > y);
    }

    #[test]
    fn home_and_end_go_by_the_lines_on_show() {
        let mut b = at_end("a sentence that needs several lines here");
        b.line_end(false, false);
        let start = b.text.caret();
        assert!(start > 0);
        b.step(false, false);
        b.line_end(true, false);
        assert!(b.text.caret() <= start && b.text.caret() > 0);
    }

    #[test]
    fn a_long_text_opens_at_its_top_with_a_marker_that_says_there_is_more() {
        let b = with(&"line\n".repeat(40));
        assert_eq!((b.scroll, b.text.caret()), (0.0, 0));
        let (y, h) = b.thumb().expect("a marker");
        assert!(y == 3.0 && h < AREA.h - 6.0, "{y} {h}");
        assert!(with("one\ntwo").thumb().is_none());
    }

    #[test]
    fn long_texts_scroll_to_where_one_writes() {
        let b = at_end(&"line\n".repeat(40));
        assert!(b.scroll > 400.0);
        let (y, h) = b.thumb().unwrap();
        assert!(y + h > AREA.h - 3.5, "{y} {h}");
    }

    #[test]
    fn page_keys_go_by_what_shows_and_keep_the_caret_in_view() {
        let mut b = with(&"line\n".repeat(40));
        b.page(true, false);
        drawn(&mut b);
        let (_, y, h) = b.caret().unwrap();
        assert!(y > 1.5 * h && b.scroll > 0.0, "{y} {h} {}", b.scroll);
        assert!(y >= b.scroll && y + h <= b.scroll + AREA.h, "{y} {h} {}", b.scroll);
        b.page(false, false);
        drawn(&mut b);
        assert_eq!((b.text.caret(), b.scroll), (0, 0.0));
        let end = b.text().len();
        (0..20).for_each(|_| b.page(true, false));
        drawn(&mut b);
        assert_eq!(b.text.caret(), end);
    }
}
