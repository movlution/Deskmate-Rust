//! A one-line text field in the island: what is typed, and the keyboard,
//! which it takes when clicked and hands back when done.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

use crate::layout::RectF;
use crate::ui::painter::{Painter, TextStyle};

pub const MAX_TEXT: usize = 64;
const CARET_H: f32 = 14.0;

/// The keyboard while something in the island is typed into.
#[derive(Default)]
pub struct Keyboard {
    active: bool,
    /// The window that had the keyboard before, and the island's own.
    prev: Option<isize>,
    own: isize,
}

#[cfg(test)]
thread_local! {
    static OWNED_FIXTURE_KEYBOARD: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// Test-only keyboard ownership for one Notes HWND on an already verified
/// inactive fixture desktop. Never changes the OS foreground or an input queue.
#[cfg(test)]
pub(crate) fn owned_notes_fixture_keyboard(hwnd: HWND) -> impl Drop {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    assert!(!hwnd.is_invalid() && (crate::window::notes::owns(hwnd) || crate::window::notes::todo_owns(hwnd)));
    assert_eq!(unsafe { GetWindowThreadProcessId(hwnd, None) }, unsafe { GetCurrentThreadId() });
    assert!(std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").is_ok_and(|name| name.starts_with("DotDeskmateQa-Notes-")));
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            OWNED_FIXTURE_KEYBOARD.set(0);
        }
    }
    assert_eq!(OWNED_FIXTURE_KEYBOARD.replace(hwnd.0 as isize), 0);
    Restore
}

impl Keyboard {
    /// For a picture of an active editor without taking the keyboard.
    #[cfg(test)]
    pub fn for_picture() -> Self {
        Self { active: true, ..Self::default() }
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// Takes the keyboard for the island's window.
    pub fn focus(&mut self, hwnd: HWND) {
        if self.has_keyboard() {
            return;
        }
        self.active = true;
        self.own = hwnd.0 as isize;
        #[cfg(test)]
        if OWNED_FIXTURE_KEYBOARD.get() == self.own && self.own != 0 {
            self.prev = None;
            return;
        }
        let prev = unsafe { GetForegroundWindow() };
        if prev != hwnd {
            self.prev = Some(prev.0 as isize);
        }
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
    }

    /// Whether what is typed comes here: the user may have clicked into
    /// another window since.
    pub fn has_keyboard(&self) -> bool {
        #[cfg(test)]
        if OWNED_FIXTURE_KEYBOARD.get() == self.own && self.own != 0 {
            return self.active;
        }
        self.active && unsafe { GetForegroundWindow() }.0 as isize == self.own
    }

    /// Done, with the keyboard about to go elsewhere by itself.
    pub fn let_go(&mut self) {
        self.active = false;
        self.prev = None;
    }

    /// Gives the keyboard back to the window that had it, unless the user
    /// has already moved on to another.
    pub fn release(&mut self) {
        let ours = self.has_keyboard();
        self.active = false;
        if let Some(h) = self.prev.take().filter(|_| ours) {
            unsafe {
                let _ = SetForegroundWindow(HWND(h as *mut _));
            }
        }
    }
}

#[derive(Default)]
pub struct Field {
    pub text: String,
    keys: Keyboard,
}

impl Field {
    /// Being typed into, for a picture: without a window.
    #[cfg(test)]
    pub fn typed(text: &str) -> Field {
        Field { text: text.into(), keys: Keyboard::for_picture() }
    }

    pub fn active(&self) -> bool {
        self.keys.active()
    }

    pub fn focus(&mut self, hwnd: HWND) {
        self.keys.focus(hwnd);
    }

    pub fn has_keyboard(&self) -> bool {
        self.keys.has_keyboard()
    }

    pub fn let_go(&mut self) {
        self.keys.let_go();
    }

    pub fn release(&mut self) {
        self.keys.release();
    }

    pub fn type_char(&mut self, c: char) {
        self.text = edited(&self.text, c);
    }
    pub fn type_char_bounded(&mut self, c: char, limit: usize) {
        self.text = edited_limit(&self.text, c, limit);
    }

    /// Shared detached-window search. Return the clear target only when drawn.
    pub(crate) fn draw_search(&self, p: &mut Painter, r: RectF) -> Option<RectF> {
        use crate::config::Rgba;
        use crate::ui::painter::Align;
        let theme = p.theme.clone();
        let Rgba(red, green, blue, _) = theme.text;
        p.round_rect(r, 9.0, Rgba(red, green, blue, if self.active() { 0x24 } else { 0x13 }));
        if self.active() {
            p.round_rect_stroke(r.inset(0.5), 9.0, 1.0, theme.accent_ink());
        }
        p.icon('\u{E721}', RectF { w: 30.0, ..r }, 13.0, theme.subtext);
        let end = |w| RectF { x: r.x + r.w - w, w, ..r };
        let right = if !self.text.is_empty() {
            p.icon('\u{E711}', end(28.0), 10.0, theme.text);
            28.0
        } else if !self.active() && r.w >= 170.0 {
            p.text("Ctrl+F", end(52.0), &TextStyle { size: 11.0, align: Align::Center, color: theme.subtext, ..Default::default() });
            52.0
        } else { 8.0 };
        self.draw(p, RectF { x: r.x + 30.0, w: (r.w - 30.0 - right).max(0.0), ..r }, crate::i18n::tr("Search"), 13.0);
        (!self.text.is_empty()).then(|| end(right))
    }

    /// The text (or `hint` while empty and unused) in `r`, with a caret.
    pub fn draw(&self, p: &mut Painter, r: RectF, hint: &str, size: f32) {
        let hinting = self.text.is_empty() && !self.active();
        let (text, color) = if hinting { (hint, p.theme.subtext) } else { (self.text.as_str(), p.theme.text) };
        let st = TextStyle { size, color, ..TextStyle::default() };
        let tw = p.text_width(text, &st).ceil();
        // Too long while typing: its end shows, where the typing is.
        let over = if self.active() { (tw + 3.0 - r.w).max(0.0) } else { 0.0 };
        if over > 0.0 {
            p.push_clip(r);
            p.text(text, RectF { x: r.x - over, w: tw + 2.0, ..r }, &st);
            p.pop_clip();
        } else {
            p.text(text, r, &st);
        }
        if self.active() {
            // A drawn caret, centred in the box (a typed "|" sits low).
            let x = caret_x(r.x, r.w, tw);
            let caret = RectF { x, y: r.y + (r.h - CARET_H) / 2.0, w: 1.5, h: CARET_H };
            let c = p.theme.text;
            p.round_rect(caret, 0.75, c);
        }
    }
}

/// `text` after typing `c` (Backspace deletes, Esc clears; other control
/// characters are ignored). At most `MAX_TEXT` characters.
fn edited(text: &str, c: char) -> String { edited_limit(text, c, MAX_TEXT) }
fn edited_limit(text: &str, c: char, limit: usize) -> String {
    match c {
        '\u{8}' => text[..super::edit::previous_grapheme(text, text.len())].to_owned(),
        '\u{7f}' => text[..super::edit::previous_word(text, text.len())].to_owned(),
        '\u{1b}' => String::new(),
        c if c.is_control() || text.chars().count() >= limit => text.to_string(),
        c => format!("{text}{c}"),
    }
}

/// Where the caret goes: just after the typed text, never past the field's end.
fn caret_x(field_x: f32, field_w: f32, text_w: f32) -> f32 {
    field_x + text_w.min(field_w - 2.0) + 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caret_sits_after_the_text_and_never_past_the_field() {
        assert_eq!(caret_x(100.0, 80.0, 0.0), 101.0);
        assert_eq!(caret_x(100.0, 80.0, 30.0), 131.0);
        assert_eq!(caret_x(100.0, 80.0, 500.0), 179.0);
    }

    #[test]
    fn ctrl_backspace_removes_one_word_at_the_same_grapheme_boundary_as_notes() {
        for (s, want) in [
            ("open google chrome", "open google "), ("hello   world  ", "hello   "),
            ("été à Genève", "été à "), ("ok e\u{301}", "ok "), ("", ""),
            // A combining mark attached to the space may not be split off it.
            ("ab \u{301}cd", "ab"),
        ] {
            let mut f = Field::typed(s);
            f.type_char('\u{7f}');
            assert_eq!(f.text, want, "{s:?}");
        }
        assert_eq!(edited("e\u{301}", '\u{8}'), "");
    }

    #[test]
    fn typing_edits_the_text() {
        assert_eq!(edited("ab", 'c'), "abc");
        assert_eq!(edited("abc", '\u{8}'), "ab");
        assert_eq!(edited("", '\u{8}'), "");
        assert_eq!(edited("abc", '\u{1b}'), "");
        assert_eq!(edited("ab", '\r'), "ab");
        assert_eq!(edited("ab", 'é'), "abé");
        let long = "x".repeat(MAX_TEXT);
        assert_eq!(edited(&long, 'y'), long);
    }
}
