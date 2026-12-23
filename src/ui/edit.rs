//! Text being written: typing, selecting, undoing (pure; `textbox` draws it).

use std::ops::Range;
use windows::Win32::Globalization::{UBRK_CHARACTER, U_ZERO_ERROR, ubrk_close, ubrk_following, ubrk_isBoundary, ubrk_open, ubrk_preceding};
use windows::core::PCSTR;

/// Characters a text can have.
pub const MAX_TEXT: usize = 20_000;
/// Steps that can be undone.
const MAX_UNDO: usize = 100;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    text: String,
    /// Where the next character goes, and where the selection began (bytes).
    caret: usize,
    anchor: usize,
    /// Text and selection before/after each undoable step.
    before: Vec<State>,
    after: Vec<State>,
    /// The last step was typing a word's letter: the next one joins it.
    in_word: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct State {
    text: String,
    caret: usize,
    anchor: usize,
}

impl Text {
    pub fn new(text: &str) -> Text {
        Text { text: text.into(), caret: text.len(), anchor: text.len(), ..Text::default() }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    pub(crate) fn positions(&self) -> (usize, usize) {
        (self.caret, self.anchor)
    }

    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn selected(&self) -> &str {
        &self.text[self.selection()]
    }

    /// Puts the caret at `at` (moved back to a full grapheme); `select`:
    /// from where the selection began.
    pub fn go_to(&mut self, at: usize, select: bool) {
        self.caret = whole(&self.text, at);
        if !select {
            self.anchor = self.caret;
        }
        self.in_word = false;
    }

    pub fn select_all(&mut self) {
        self.go_to(0, false);
        self.go_to(self.text.len(), true);
    }

    pub fn type_char(&mut self, c: char) {
        let joins = self.in_word && self.selection().is_empty() && !c.is_whitespace();
        self.in_word = self.replace(self.selection(), c.encode_utf8(&mut [0; 4]), joins) && !c.is_whitespace();
    }

    /// Pasted text: line ends as ours, and nothing that can't be seen.
    pub fn insert(&mut self, s: &str) {
        let s: String = s.replace("\r\n", "\n").replace('\r', "\n").chars().filter(|c| matches!(c, '\n' | '\t') || !c.is_control()).collect();
        // Empty/filtered clipboard text is not a delete command.
        if !s.is_empty() {
            self.replace(self.selection(), &s, false);
        }
    }

    /// Takes the selection away, or the character (or word) before the caret.
    pub fn backspace(&mut self, word: bool) {
        let from = if word { previous_word(&self.text, self.caret) } else { previous_grapheme(&self.text, self.caret) };
        self.remove(from..self.caret);
    }

    /// The same after the caret.
    pub fn delete(&mut self, word: bool) {
        let to = if word { cluster_edge(&self.text, word_end(&self.text, self.caret), Edge::Ceil) } else { after(&self.text, self.caret) };
        self.remove(self.caret..to);
    }

    pub fn left(&mut self, word: bool, select: bool) {
        let s = self.selection();
        let to = match (s.is_empty() || select, word) {
            (false, _) => s.start,
            (_, true) => word_start(&self.text, self.caret),
            _ => previous_grapheme(&self.text, self.caret),
        };
        self.go_to(to, select);
    }

    pub fn right(&mut self, word: bool, select: bool) {
        let s = self.selection();
        let to = match (s.is_empty() || select, word) {
            (false, _) => s.end,
            (_, true) => word_end(&self.text, self.caret),
            _ => after(&self.text, self.caret),
        };
        self.go_to(to, select);
    }

    /// False when there is nothing left to undo.
    pub fn undo(&mut self) -> bool {
        let Some(state) = self.before.pop() else { return false };
        self.after.push(self.snapshot());
        self.restore(state);
        true
    }

    /// False when there is nothing left to redo. A new edit clears redo.
    pub fn redo(&mut self) -> bool {
        let Some(state) = self.after.pop() else { return false };
        self.before.push(self.snapshot());
        self.restore(state);
        true
    }

    fn snapshot(&self) -> State {
        State { text: self.text.clone(), caret: self.caret, anchor: self.anchor }
    }

    fn restore(&mut self, state: State) {
        self.text = state.text;
        self.caret = state.caret;
        self.anchor = state.anchor;
        self.in_word = false;
    }

    fn begin_edit(&mut self, joins: bool) {
        if !joins {
            self.before.push(self.snapshot());
            if self.before.len() > MAX_UNDO {
                self.before.remove(0);
            }
        }
        self.after.clear();
    }

    /// One undo step, with the resulting selection. A format edit is never
    /// truncated: that could leave half a marker; allow existing long notes
    /// to shrink or change without requiring a destructive truncation.
    pub(crate) fn edit_transaction(&mut self, gone: Range<usize>, with: &str, caret: usize, anchor: usize) -> bool {
        let Some(previous) = self.text.get(gone.clone()) else { return false };
        if previous == with {
            return false;
        }
        let old_count = self.text.chars().count();
        let new_count = old_count - previous.chars().count() + with.chars().count();
        let new_len = self.text.len() - previous.len() + with.len();
        if new_count > MAX_TEXT.max(old_count) || caret > new_len || anchor > new_len {
            return false;
        }
        self.begin_edit(false);
        self.text.replace_range(gone, with);
        self.caret = whole(&self.text, caret);
        self.anchor = whole(&self.text, anchor);
        self.in_word = false;
        true
    }

    fn remove(&mut self, else_this: Range<usize>) {
        let s = self.selection();
        let gone = if s.is_empty() { else_this } else { s };
        if !gone.is_empty() {
            self.replace(gone, "", false);
        }
    }

    /// `joins`: part of the step before. Text past the limit is left out.
    fn replace(&mut self, gone: Range<usize>, with: &str, joins: bool) -> bool {
        let room = MAX_TEXT.saturating_sub(self.text.chars().count() - self.text[gone.clone()].chars().count());
        // A rejected paste/keystroke in a legacy oversize note must not
        // turn into a deletion. Explicit deletion remains possible.
        if room == 0 && !with.is_empty() {
            return false;
        }
        let with: String = with.chars().take(room).collect();
        if with == self.text[gone.clone()] {
            return false;
        }
        self.begin_edit(joins);
        self.text.replace_range(gone.clone(), &with);
        let at = cluster_edge(&self.text, gone.start + with.len(), Edge::Ceil);
        self.go_to(at, false);
        true
    }
}

/// B05: Windows ICU's extended-grapheme boundaries use the same UTF-16
/// offsets as DirectWrite. Keep storage in UTF-8 and translate only the edge.
#[derive(Clone, Copy)]
enum Edge {
    Previous,
    Floor,
    Ceil,
    Next,
}

fn scalar_floor(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn cluster_edge(text: &str, at: usize, edge: Edge) -> usize {
    let at = scalar_floor(text, at);
    if text.is_ascii() && !text.contains("\r\n") {
        return match edge {
            Edge::Previous => at.saturating_sub(1),
            Edge::Next => at.saturating_add(1).min(text.len()),
            _ => at,
        };
    }
    if text.is_empty() {
        return 0;
    }
    let wide: Vec<_> = text.encode_utf16().collect();
    let Ok(len) = i32::try_from(wide.len()) else { return at };
    let offset = to_utf16(text, at) as i32;
    let mut error = U_ZERO_ERROR;
    // ICU borrows UTF-16 until close; its iterator stays within this block.
    let index = unsafe {
        let iter = ubrk_open(UBRK_CHARACTER, PCSTR::null(), wide.as_ptr(), len, &mut error);
        if iter.is_null() {
            return at;
        }
        let result = if error.0 > 0 {
            offset
        } else {
            match edge {
                Edge::Floor | Edge::Ceil if ubrk_isBoundary(iter, offset) != 0 => offset,
                Edge::Previous | Edge::Floor => ubrk_preceding(iter, offset),
                Edge::Next | Edge::Ceil => ubrk_following(iter, offset),
            }
        };
        ubrk_close(iter);
        result
    };
    if index < 0 { if matches!(edge, Edge::Previous | Edge::Floor) { 0 } else { text.len() } } else { from_utf16(text, index as u32) }
}

fn whole(text: &str, at: usize) -> usize {
    cluster_edge(text, at, Edge::Floor)
}

pub(super) fn previous_grapheme(text: &str, at: usize) -> usize {
    cluster_edge(text, at, Edge::Previous)
}

fn after(text: &str, at: usize) -> usize {
    cluster_edge(text, at, Edge::Next)
}

/// Same boundary for Ctrl+Backspace in single- and multiline editors.
pub(super) fn previous_word(text: &str, at: usize) -> usize {
    whole(text, word_start(text, at))
}

fn word_start(text: &str, at: usize) -> usize {
    let words = text[..at].trim_end_matches(char::is_whitespace);
    words.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8())
}

fn word_end(text: &str, at: usize) -> usize {
    let rest = &text[at..];
    let blank = rest.len() - rest.trim_start_matches(char::is_whitespace).len();
    rest[blank..].find(char::is_whitespace).map_or(text.len(), |i| at + blank + i)
}

/// Windows counts in UTF-16 units.
pub fn to_utf16(text: &str, at: usize) -> u32 {
    text[..scalar_floor(text, at)].encode_utf16().count() as u32
}

pub fn from_utf16(text: &str, at: u32) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        if units >= at {
            return i;
        }
        units += c.len_utf16() as u32;
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(s: &str) -> Text {
        let mut t = Text::default();
        s.chars().for_each(|c| t.type_char(c));
        t
    }

    #[test]
    fn filtered_pastes_preserve_selection_and_redo() {
        let s = "a\u{301} \u{1f682}";
        let mut t = Text::new(s);
        t.go_to(s.len(), false);
        t.go_to(0, true);
        t.insert("valid");
        assert!(t.undo());
        let before = t.clone();
        for paste in ["", "\u{0}\u{7}\u{1b}"] {
            t.insert(paste);
            assert_eq!(t, before);
        }
        assert!(t.redo());
        assert_eq!(t.as_str(), "valid");
    }

    #[test]
    fn rejected_replacements_in_oversized_notes_are_not_deletions() {
        let old = "a".repeat(MAX_TEXT + 1);
        let mut t = Text::new(&old);
        t.go_to(1, false);
        t.go_to(0, true);
        let before = t.clone();
        t.insert("b");
        t.type_char('c');
        assert_eq!(t, before);
        // Explicit delete can recover the oversize note; undo preserves selection.
        t.delete(false);
        assert_eq!(t.as_str().len(), MAX_TEXT);
        assert!(t.undo());
        assert_eq!(t.positions(), before.positions());
        assert_eq!(t.as_str(), old.as_str());
        t.go_to(0, false);
        t.go_to(2, true);
        t.insert("b");
        assert!(t.as_str().starts_with("ba"));
        assert_eq!(t.as_str().len(), MAX_TEXT);
    }

    #[test]
    fn utf16_stale_partial_offsets_do_not_panic_or_reenter_icu() {
        let s = "\u{e9}\u{1f682}x";
        assert_eq!(to_utf16(s, 1), 0);
        assert_eq!(to_utf16(s, 4), 1);
        assert_eq!(to_utf16(s, usize::MAX), 4);
        assert_eq!(to_utf16("", usize::MAX), 0);
        let mut t = Text::new("e\u{301}\u{1f682}");
        t.go_to(1, false);
        assert_eq!(t.caret(), 0);
        t.go_to(usize::MAX, false);
        assert_eq!(t.caret(), t.as_str().len());
    }

    #[test]
    fn typing_goes_in_at_the_caret_and_over_a_selection() {
        let mut t = typed("helo");
        t.left(false, false);
        t.type_char('l');
        assert_eq!(t.as_str(), "hello");
        t.go_to(0, false);
        t.go_to(4, true);
        assert_eq!(t.selected(), "hell");
        t.type_char('J');
        assert_eq!((t.as_str(), t.caret()), ("Jo", 1));
    }

    #[test]
    fn deleting_takes_whole_characters_and_words() {
        let mut t = typed("চা 👍");
        t.backspace(false);
        assert_eq!(t.as_str(), "চা ");
        t.backspace(true);
        assert_eq!(t.as_str(), "");
        t.backspace(false);
        let mut t = Text::new("one two  three");
        t.backspace(true);
        assert_eq!(t.as_str(), "one two  ");
        t.go_to(0, false);
        t.delete(false);
        t.delete(true);
        assert_eq!(t.as_str(), " two  ");
    }

    #[test]
    fn the_arrows_leave_a_selection_on_their_side() {
        let mut t = Text::new("abcd");
        t.go_to(1, false);
        t.go_to(3, true);
        t.left(false, false);
        assert_eq!(t.caret(), 1);
        t.go_to(3, true);
        t.right(false, false);
        assert_eq!((t.caret(), t.selection().is_empty()), (3, true));
        t.right(false, true);
        t.right(false, true);
        assert_eq!(t.selected(), "d");
    }

    #[test]
    fn b05_caret_and_delete_follow_extended_grapheme_boundaries() {
        for cluster in ["a\u{0301}", "\u{1f469}\u{1f3fd}\u{200d}\u{1f4bb}", "\u{1f1ee}\u{1f1e9}", "1\u{fe0f}\u{20e3}", "\u{1100}\u{1161}\u{11a8}", "\r\n"] {
            let line = format!("{cluster}x");
            let mut t = Text::new(&line);
            t.left(false, false);
            assert_eq!(t.caret(), cluster.len(), "{line:?}");
            assert_eq!(to_utf16(&line, t.caret()), cluster.encode_utf16().count() as u32);
            t.backspace(false);
            assert_eq!(t.as_str(), "x");
            t = Text::new(&line);
            t.go_to(0, false);
            t.delete(false);
            assert_eq!(t.as_str(), "x");
        }
        let flags = "\u{1f1ee}\u{1f1e9}\u{1f1fa}";
        assert_eq!(to_utf16(flags, previous_grapheme(flags, flags.len())), 4);
    }

    #[test]
    fn notes_format_history_restores_direction_and_undo_redo_with_unicode() {
        let mut t = Text::new("a👩🏽‍💻b");
        let end = "a👩🏽‍💻".len();
        t.go_to(end, false);
        t.go_to(1, true);
        assert!(t.edit_transaction(1..end, "**👩🏽‍💻**", 3, end + 2));
        assert_eq!((t.as_str(), t.caret(), t.selected()), ("a**👩🏽‍💻**b", 3, "👩🏽‍💻"));
        assert!(t.undo());
        assert_eq!((t.as_str(), t.caret(), t.selected()), ("a👩🏽‍💻b", 1, "👩🏽‍💻"));
        assert!(t.redo());
        assert_eq!((t.as_str(), t.caret(), t.selected()), ("a**👩🏽‍💻**b", 3, "👩🏽‍💻"));
        assert!(t.undo());
        t.insert("x");
        assert!(!t.redo());
        assert_eq!(t.as_str(), "axb");
    }

    #[test]
    fn notes_format_at_limit_is_not_partially_applied() {
        let full = "a".repeat(MAX_TEXT - 1);
        let mut t = Text::new(&full);
        assert!(!t.edit_transaction(0..0, "- ", 2, 2));
        assert_eq!(t.as_str(), full);
        assert!(!t.undo());
    }

    #[test]
    fn undo_takes_back_a_word_at_a_time() {
        let mut t = typed("milk and");
        assert!(t.undo());
        assert_eq!(t.as_str(), "milk ");
        t.select_all();
        t.backspace(false);
        assert!(t.undo());
        assert_eq!(t.as_str(), "milk ");
        while t.undo() {}
        assert_eq!(t.as_str(), "");
    }

    #[test]
    fn pasted_text_is_cleaned_and_kept_within_the_limit() {
        let mut t = Text::default();
        t.insert("a\r\nb\u{0}\tc\rd");
        assert_eq!(t.as_str(), "a\nb\tc\nd");
        t.insert(&"é".repeat(MAX_TEXT));
        assert_eq!(t.as_str().chars().count(), MAX_TEXT);
        t.type_char('x');
        assert_eq!(t.as_str().chars().count(), MAX_TEXT);
        t.select_all();
        t.insert("x");
        assert_eq!(t.as_str(), "x");
    }

    #[test]
    fn places_are_the_same_in_windows_counting() {
        let s = "a👍চb";
        for (i, _) in s.char_indices().chain([(s.len(), ' ')]) {
            assert_eq!(from_utf16(s, to_utf16(s, i)), i);
        }
        assert_eq!(to_utf16(s, 5), 3);
        let mut t = Text::new(s);
        t.go_to(3, false);
        assert_eq!(t.caret(), 1);
    }
}
