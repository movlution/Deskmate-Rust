//! A slash command is a transient view of literal text already being
//! edited. No action looks for commands when a note is opened or pasted.

use super::format::Edit;

const MAX_QUERY_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SlashCommand {
    Text,
    Heading1,
    Heading2,
    Heading3,
    Bullet,
    Numbered,
    Checklist,
    Table,
}

const COMMANDS: [SlashCommand; 8] = [
    SlashCommand::Text,
    SlashCommand::Heading1,
    SlashCommand::Heading2,
    SlashCommand::Heading3,
    SlashCommand::Bullet,
    SlashCommand::Numbered,
    SlashCommand::Checklist,
    SlashCommand::Table,
];

impl SlashCommand {
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Heading1 => k!("Heading 1"),
            Self::Heading2 => k!("Heading 2"),
            Self::Heading3 => k!("Heading 3"),
            Self::Bullet => "Bulleted list",
            Self::Numbered => "Numbered list",
            Self::Checklist => "Checklist",
            Self::Table => k!("Table"),
        }
    }

    /// First alias is the concise example shown in the menu.
    pub(crate) fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::Text => &["text", "plain", "paragraph"],
            Self::Heading1 => &["h1", "heading", "heading 1", "title"],
            Self::Heading2 => &["h2", "heading 2", "subheading"],
            Self::Heading3 => &["h3", "heading 3"],
            Self::Bullet => &["bullet", "bulleted list", "unordered", "list"],
            Self::Numbered => &["num", "number", "numbered", "ordered", "list"],
            Self::Checklist => &["todo", "to-do", "task", "check", "checkbox", "checklist"],
            Self::Table => &["table", "grid"],
        }
    }

    fn marker(self) -> &'static str {
        match self {
            Self::Text => "",
            Self::Heading1 => "# ",
            Self::Heading2 => "## ",
            Self::Heading3 => "### ",
            Self::Bullet => "- ",
            Self::Numbered => "1. ",
            Self::Checklist => "- [ ] ",
            Self::Table => "",
        }
    }
}

pub(crate) struct Snapshot {
    pub(crate) token: u64,
    pub(crate) items: Vec<SlashCommand>,
    pub(crate) selected: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Cursor {
    pub(crate) note: usize,
    pub(crate) revision: u64,
    pub(crate) host: isize,
    pub(crate) caret: usize,
    pub(crate) anchor: usize,
}

pub(crate) struct Session {
    pub(crate) token: u64,
    pub(crate) start: usize,
    pub(crate) position: Cursor,
    pub(crate) selected: usize,
}

fn blank_tails(text: &str, start: usize, end: usize) -> bool {
    let Some(before) = text.get(..start) else { return false };
    let Some(after) = text.get(end..) else { return false };
    before.rsplit(['\r', '\n']).next().is_some_and(|p| p.chars().all(char::is_whitespace)) && after.split(['\r', '\n']).next().is_some_and(|p| p.chars().all(char::is_whitespace))
}

pub(crate) fn can_trigger(text: &str, caret: usize, anchor: usize) -> bool {
    caret == anchor && blank_tails(text, caret, caret)
}

pub(crate) fn query_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, ' ' | '-') || (!c.is_ascii() && !c.is_control() && !c.is_whitespace())
}

pub(crate) fn query(text: &str, start: usize, caret: usize, anchor: usize) -> Option<&str> {
    if caret != anchor || !blank_tails(text, start, caret) {
        return None;
    }
    let q = text.get(start..caret)?.strip_prefix('/')?;
    (q.len() <= MAX_QUERY_BYTES && q.chars().all(query_char)).then_some(q)
}

fn score(key: &str, q: &str) -> Option<u8> {
    if key == q {
        Some(0)
    } else if key.starts_with(q) {
        Some(1)
    } else if key.contains(q) {
        Some(2)
    } else {
        None
    }
}

pub(crate) fn choices(q: &str, label: impl Fn(SlashCommand) -> &'static str) -> Vec<SlashCommand> {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return COMMANDS.to_vec();
    }
    let mut ranked: Vec<_> = COMMANDS
        .iter()
        .enumerate()
        .filter_map(|(i, &command)| {
            let localized = label(command).to_lowercase();
            let rank = command.aliases().iter().filter_map(|alias| score(alias, &q)).chain(score(&localized, &q)).min()?;
            Some((rank, i, command))
        })
        .collect();
    ranked.sort_by_key(|&(rank, i, _)| (rank, i));
    ranked.into_iter().map(|(_, _, command)| command).collect()
}

fn table_indent(text: &str, start: usize) -> Option<&str> {
    let indent = text.get(..start)?.rsplit(['\r', '\n']).next()?;
    (indent.len() <= 3 && indent.bytes().all(|b| b == b' ')).then_some(indent)
}

fn table_edit(text: &str, start: usize, end: usize) -> Option<Edit> {
    let indent = table_indent(text, start)?;
    let before = &text[..start - indent.len()];
    let suffix = text.get(end..)?.trim_start_matches([' ', '\t']);
    let newline = if suffix.starts_with("\r\n") || before.ends_with("\r\n") { "\r\n" } else { "\n" };
    let without_break =
        |s: &str| s.strip_suffix("\r\n").or_else(|| s.strip_suffix(['\r', '\n'])).is_some_and(|s| s.rsplit(['\r', '\n']).next().is_some_and(|line| !line.trim().is_empty()));
    let next_has_text =
        suffix.strip_prefix("\r\n").or_else(|| suffix.strip_prefix(['\r', '\n'])).is_some_and(|s| s.split(['\r', '\n']).next().is_some_and(|line| !line.trim().is_empty()));
    // Separate the new block so adjacent prose cannot become a table row.
    let leading = if without_break(before) { format!("{newline}{indent}") } else { String::new() };
    let trailing = if next_has_text { newline } else { "" };
    let replacement = format!("{leading}|  |  |{newline}{indent}| --- | --- |{newline}{indent}|  |  |{trailing}");
    let caret = start + leading.len() + 2;
    Some(Edit { range: start..end, replacement, caret, anchor: caret })
}

impl Session {
    pub(crate) fn query<'a>(&self, text: &'a str, at: Cursor) -> Option<&'a str> {
        if self.position != at {
            return None;
        }
        query(text, self.start, at.caret, at.anchor)
    }

    pub(crate) fn snapshot(&self, text: &str, at: Cursor, label: impl Fn(SlashCommand) -> &'static str) -> Option<Snapshot> {
        let mut items = choices(self.query(text, at)?, label);
        items.retain(|&command| command != SlashCommand::Table || table_indent(text, self.start).is_some());
        let selected = self.selected.min(items.len().saturating_sub(1));
        Some(Snapshot { token: self.token, items, selected })
    }

    pub(crate) fn apply(&self, token: u64, command: SlashCommand, text: &str, at: Cursor, label: impl Fn(SlashCommand) -> &'static str) -> Option<Edit> {
        if token != self.token || !self.snapshot(text, at, label)?.items.contains(&command) {
            return None;
        }
        if command == SlashCommand::Table {
            return table_edit(text, self.start, at.caret);
        }
        let replacement = command.marker().to_owned();
        let caret = self.start + replacement.len();
        Some(Edit { range: self.start..at.caret, replacement, caret, anchor: caret })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_slash_context_is_a_blank_current_line_and_collapsed_caret() {
        assert!(can_trigger("other\n \t ", 9, 9));
        assert!(can_trigger("other\r\n \t\r\nlater", 9, 9));
        assert!(!can_trigger("https:", 6, 6));
        assert!(!can_trigger("  selected", 2, 2));
        assert!(!can_trigger("    ", 3, 0));
        assert!(!can_trigger("\u{1f469}", 1, 1));
        assert_eq!(query("other\n  /h2\nmore", 8, 11, 11), Some("h2"));
        assert_eq!(query("//server", 0, 8, 8), None);
        assert_eq!(query("https://abc", 6, 11, 11), None);
        assert_eq!(query("/", 0, 0, 0), None);
    }

    #[test]
    fn notes_slash_search_ranks_aliases_and_local_titles() {
        use SlashCommand::*;
        assert_eq!(choices("", SlashCommand::label_key), COMMANDS);
        for (word, command) in [("text", Text), (" h1 ", Heading1), ("h2", Heading2), ("H3", Heading3), ("num", Numbered), ("TODO", Checklist), ("bullet", Bullet)] {
            assert_eq!(choices(word, SlashCommand::label_key).first().copied(), Some(command), "{word}");
        }
        assert_eq!(choices("judul dua", |c| if c == Heading2 { "Judul Dua" } else { c.label_key() }), [Heading2]);
        assert!(choices("video", SlashCommand::label_key).is_empty());
    }

    #[test]
    fn notes_markdown_slash_table_is_an_editable_gfm_block_between_paragraphs() {
        let text = "old\r\n  /table\r\nlater";
        let start = text.find('/').unwrap();
        let at = Cursor { note: 0, revision: 4, host: 0, caret: start + 6, anchor: start + 6 };
        let menu = Session { token: 11, start, position: at, selected: 0 };
        let edit = menu.apply(11, SlashCommand::Table, text, at, SlashCommand::label_key).unwrap();
        assert_eq!(edit.replacement, "\r\n  |  |  |\r\n  | --- | --- |\r\n  |  |  |\r\n");
        assert_eq!((edit.caret, edit.anchor), (start + 6, start + 6));
        let mut result = text.to_owned();
        result.replace_range(edit.range, &edit.replacement);
        let doc = super::super::markdown::parse(&result);
        assert_eq!(doc.blocks.len(), 3);
        assert!(matches!(&doc.blocks[1].kind, super::super::markdown::BlockKind::Table { header, rows, .. } if header.len() == 2 && rows.len() == 1));
        let text = "    /table";
        let at = Cursor { caret: text.len(), anchor: text.len(), ..at };
        let menu = Session { token: 12, start: 4, position: at, selected: 0 };
        assert!(menu.snapshot(text, at, SlashCommand::label_key).unwrap().items.is_empty());
        assert!(menu.apply(12, SlashCommand::Table, text, at, SlashCommand::label_key).is_none());
    }

    #[test]
    fn notes_slash_commit_checks_session_identity_and_only_replaces_trigger() {
        let text = "\u{1f3ae}\r\n  /num\r\nkeep";
        let start = "\u{1f3ae}\r\n  ".len();
        let at = Cursor { note: 4, revision: 9, host: 12, caret: start + 4, anchor: start + 4 };
        let menu = Session { token: 7, start, position: at, selected: 0 };
        let edit = menu.apply(7, SlashCommand::Numbered, text, at, SlashCommand::label_key).unwrap();
        let mut changed = text.to_owned();
        changed.replace_range(edit.range, &edit.replacement);
        assert_eq!(changed, "\u{1f3ae}\r\n  1. \r\nkeep");
        assert_eq!((edit.caret, edit.anchor), (start + 3, start + 3));
        for changed in [Cursor { note: 8, ..at }, Cursor { revision: 10, ..at }, Cursor { host: 20, ..at }, Cursor { anchor: at.anchor - 1, ..at }] {
            assert!(menu.apply(7, SlashCommand::Numbered, text, changed, SlashCommand::label_key).is_none());
        }
        assert!(menu.apply(8, SlashCommand::Numbered, text, at, SlashCommand::label_key).is_none());
        assert!(menu.apply(7, SlashCommand::Checklist, text, at, SlashCommand::label_key).is_none());
    }
}
