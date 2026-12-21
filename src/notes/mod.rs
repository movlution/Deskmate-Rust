//! The Notes tab: short notes, kept in `data\notes.json` by themselves.

pub(crate) mod attachments;
pub mod format;
mod media_input;
pub(crate) mod markdown;
pub mod panel;
pub mod slash;
mod storage;

use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The most notes there are.
pub const MOST: usize = 100;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    // Snapshots share immutable note bodies; saving another draft does not
    // clone every unchanged note's text. The JSON remains a plain string.
    #[serde(serialize_with = "write_text", deserialize_with = "read_text")]
    pub text: Arc<str>,
    /// When it was last written in (ms since 1970).
    pub at_ms: i64,
}

fn write_text<S: serde::Serializer>(text: &Arc<str>, serializer: S) -> Result<S::Ok, S::Error> {
    text.as_ref().serialize(serializer)
}

fn read_text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Arc<str>, D::Error> {
    String::deserialize(deserializer).map(Arc::from)
}

impl Note {
    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Its first line with something in it.
    pub fn title(&self) -> &str {
        self.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(crate::i18n::tr("New note"))
    }
}

/// Without the blank ones, the last written in first.
pub fn tidy(notes: &mut Vec<Note>) {
    notes.retain(|note| !note.is_blank());
    notes.sort_by_key(|note| std::cmp::Reverse(note.at_ms));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(text: &str, at_ms: i64) -> Note {
        Note { text: text.into(), at_ms }
    }

    #[test]
    fn a_note_is_called_by_its_first_words() {
        assert_eq!(note("\n  Shopping \nmilk", 0).title(), "Shopping");
        assert_eq!(note(" \n", 0).title(), "New note");
    }

    #[test]
    fn the_last_written_comes_first_and_blank_ones_go() {
        let mut n = vec![note("old", 1), note("  ", 9), note("new", 5)];
        tidy(&mut n);
        assert_eq!(n, [note("new", 5), note("old", 1)]);
    }
}
