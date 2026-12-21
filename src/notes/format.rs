//! Notes formatting is a deliberately small Markdown subset. This module
//! describes edits to the existing text; it has no I/O or migration path.

use std::ops::Range;

const MAX_NUMBER: u32 = 999_999_999;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FormatKind {
    Heading,
    Bullet,
    Numbered,
    Checklist,
    Bold,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LineKind {
    Plain,
    Heading(u8),
    Bullet,
    Numbered(u32),
    Checklist { checked: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Line<'a> {
    pub(crate) kind: LineKind,
    pub(crate) content: &'a str,
    pub(crate) prefix_len: usize,
    indent: usize,
    check_at: Option<usize>,
}

fn separator(byte: Option<&u8>) -> bool {
    matches!(byte, Some(b' ' | b'\t'))
}

/// Parses one logical source line, without its line ending. Prefix lengths
/// are UTF-8 byte offsets into that line, never visual or DirectWrite offsets.
pub(crate) fn parse_line(line: &str) -> Line<'_> {
    let spaces = line.bytes().take_while(|byte| *byte == b' ').take(4).count();
    let indent = if spaces < 4 { spaces } else { 0 };
    let plain = Line { kind: LineKind::Plain, content: line, prefix_len: indent, indent, check_at: None };
    if spaces == 4 {
        return plain;
    }
    let bytes = &line.as_bytes()[indent..];
    let styled = |kind, count, check_at| Line { kind, content: &line[indent + count..], prefix_len: indent + count, indent, check_at };
    let offset = usize::from(bytes.starts_with(b"- [")) * 2;
    let task = &bytes[offset..];
    if let [b'[', state @ (b' ' | b'x' | b'X'), b']', ..] = task
        && (task.len() == 3 || separator(task.get(3)))
    {
        return styled(LineKind::Checklist { checked: *state != b' ' }, offset + if task.len() == 3 { 3 } else { 4 }, Some(indent + offset + 1));
    }
    if bytes.first() == Some(&b'-') && separator(bytes.get(1)) {
        return styled(LineKind::Bullet, 2, None);
    }
    let hashes = bytes.iter().take_while(|&&b| b == b'#').take(4).count();
    if (1..=3).contains(&hashes) && separator(bytes.get(hashes)) {
        return styled(LineKind::Heading(hashes as u8), hashes + 1, None);
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).take(10).count();
    if (1..=9).contains(&digits)
        && bytes.get(digits) == Some(&b'.')
        && separator(bytes.get(digits + 1))
        && let Ok(number) = line[indent..indent + digits].parse()
    {
        return styled(LineKind::Numbered(number), digits + 2, None);
    }
    plain
}

#[derive(Debug)]
pub(crate) struct Edit {
    pub(crate) range: Range<usize>,
    pub(crate) replacement: String,
    pub(crate) caret: usize,
    pub(crate) anchor: usize,
}

fn point_edit(range: Range<usize>, replacement: String) -> Edit {
    let caret = range.start + replacement.len();
    Edit { range, replacement, caret, anchor: caret }
}

fn at_line(text: &str, at: usize) -> Option<Range<usize>> {
    if !text.is_char_boundary(at) {
        return None;
    }
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let newline = text[at..].find('\n').map(|i| at + i);
    let end = newline.map_or(text.len(), |i| i - usize::from(i > start && text.as_bytes()[i - 1] == b'\r'));
    Some(start..end)
}

fn is_list(kind: LineKind) -> bool {
    matches!(kind, LineKind::Bullet | LineKind::Numbered(_) | LineKind::Checklist { .. })
}

fn newline_after(text: &str, line: &Range<usize>) -> &'static str {
    if text[line.end..].starts_with("\r\n") || (line.end == text.len() && text[..line.start].ends_with("\r\n")) { "\r\n" } else { "\n" }
}

/// Enter continues only an unselected list item. An empty item exits the
/// list in place. Existing lines elsewhere are never renumbered.
pub(crate) fn enter(text: &str, caret: usize, anchor: usize) -> Option<Edit> {
    if caret != anchor {
        return None;
    }
    let line = at_line(text, caret)?;
    let source = &text[line.clone()];
    let parsed = parse_line(source);
    if !is_list(parsed.kind) || !(line.start + parsed.prefix_len..=line.end).contains(&caret) {
        return None;
    }
    if parsed.content.trim().is_empty() {
        return Some(point_edit(line.start + parsed.indent..line.end, String::new()));
    }
    let next = match parsed.kind {
        LineKind::Bullet => "- ".to_owned(),
        LineKind::Numbered(number) if number < MAX_NUMBER => {
            let width = parsed.prefix_len - parsed.indent - 2;
            format!("{:0width$}. ", number + 1)
        }
        LineKind::Checklist { .. } => "- [ ] ".to_owned(),
        _ => return None,
    };
    Some(point_edit(caret..caret, format!("{}{}{next}", newline_after(text, &line), &source[..parsed.indent])))
}

/// Backspace at the beginning of a list's content removes the marker, not
/// the first grapheme of the item or the line above it.
pub(crate) fn backspace(text: &str, caret: usize, anchor: usize) -> Option<Edit> {
    if caret != anchor {
        return None;
    }
    let line = at_line(text, caret)?;
    let parsed = parse_line(&text[line.clone()]);
    (is_list(parsed.kind) && caret == line.start + parsed.prefix_len).then(|| point_edit(line.start + parsed.indent..caret, String::new()))
}

/// Only the state character changes; source indentation, content and the
/// current edit selection remain byte-for-byte intact. 'at' is a line start.
pub(crate) fn toggle_checklist(text: &str, at: usize, checked: bool, caret: usize, anchor: usize) -> Option<Edit> {
    let line = at_line(text, at)?;
    if line.start != at {
        return None;
    }
    let p = parse_line(&text[line]);
    if p.kind != (LineKind::Checklist { checked }) {
        return None;
    }
    let check = at + p.check_at?;
    Some(Edit { range: check..check + 1, replacement: if checked { " " } else { "x" }.into(), caret, anchor })
}

struct Change {
    range: Range<usize>,
    text: String,
}

impl Change {
    fn new(range: Range<usize>, text: impl Into<String>) -> Self {
        Self { range, text: text.into() }
    }
}

fn mapped(mut at: usize, original: usize, changes: &[Change], right: bool) -> usize {
    for c in changes {
        if original < c.range.start || (!right && c.range.is_empty() && original == c.range.start) {
            break;
        }
        let removed_before = original.min(c.range.end) - c.range.start;
        at = at - removed_before + c.text.len();
        if original < c.range.end {
            break;
        }
    }
    at
}

fn combine(text: &str, changes: &[Change], caret: usize, anchor: usize, inline: bool) -> Option<Edit> {
    let from = changes.first()?.range.start;
    let to = changes.last()?.range.end;
    let mut replacement = String::new();
    let mut start = from;
    for c in changes {
        replacement.push_str(&text[start..c.range.start]);
        replacement.push_str(&c.text);
        start = c.range.end;
    }
    replacement.push_str(&text[start..to]);
    let forward = caret >= anchor;
    let caret = mapped(caret, caret, changes, !inline || !forward);
    let anchor = mapped(anchor, anchor, changes, !inline || forward);
    Some(Edit { range: from..to, replacement, caret, anchor })
}

fn in_format(line: LineKind, format: FormatKind) -> bool {
    matches!(
        (line, format),
        (LineKind::Heading(_), FormatKind::Heading)
            | (LineKind::Bullet, FormatKind::Bullet)
            | (LineKind::Numbered(_), FormatKind::Numbered)
            | (LineKind::Checklist { .. }, FormatKind::Checklist)
    )
}

fn selected_lines(text: &str, lo: usize, hi: usize) -> Option<Range<usize>> {
    let first = at_line(text, lo)?;
    let last = at_line(text, if hi > lo && text.as_bytes().get(hi - 1) == Some(&b'\n') { hi - 1 } else { hi })?;
    Some(first.start..last.end)
}

fn line_parts<'a>(text: &'a str, range: Range<usize>) -> impl Iterator<Item = (usize, &'a str)> + 'a {
    let mut at = range.start;
    text[range].split('\n').map(move |line| {
        let start = at;
        at += line.len() + 1;
        (start, line.strip_suffix('\r').unwrap_or(line))
    })
}

fn block(text: &str, caret: usize, anchor: usize, format: FormatKind) -> Option<Edit> {
    let range = selected_lines(text, caret.min(anchor), caret.max(anchor))?;
    let lines = line_parts(text, range).map(|(at, line)| (at, parse_line(line))).collect::<Vec<_>>();
    let all_same = lines.iter().all(|(_, l)| in_format(l.kind, format));
    let mut number = match lines.first()?.1.kind {
        LineKind::Numbered(n) => n,
        _ => 1,
    };
    let changes = lines
        .iter()
        .filter_map(|(at, l)| {
            let start = at + l.indent;
            let end = at + l.prefix_len;
            let value = if all_same {
                String::new()
            } else {
                if format == FormatKind::Numbered
                    && let LineKind::Numbered(existing) = l.kind
                {
                    // Do not renumber an item that the person already numbered.
                    number = existing + 1;
                    return None;
                }
                match format {
                    FormatKind::Heading => "# ".into(),
                    FormatKind::Bullet => "- ".into(),
                    FormatKind::Numbered if number <= MAX_NUMBER => {
                        let label = format!("{number}. ");
                        number += 1;
                        label
                    }
                    FormatKind::Numbered => return None,
                    FormatKind::Checklist if l.kind == (LineKind::Checklist { checked: true }) => "- [x] ".into(),
                    FormatKind::Checklist => "- [ ] ".into(),
                    FormatKind::Bold => return None,
                }
            };
            (text[start..end] != value).then(|| Change::new(start..end, value))
        })
        .collect::<Vec<_>>();
    combine(text, &changes, caret, anchor, false)
}

fn bold(text: &str, caret: usize, anchor: usize) -> Option<Edit> {
    if caret == anchor {
        if caret >= 2 && text.get(caret - 2..caret + 2) == Some("****") {
            return Some(point_edit(caret - 2..caret + 2, String::new()));
        }
        return Some(Edit { range: caret..caret, replacement: "****".into(), caret: caret + 2, anchor: caret + 2 });
    }
    let (lo, hi) = (caret.min(anchor), caret.max(anchor));
    let lines = selected_lines(text, lo, hi)?;
    let spans = line_parts(text, lines)
        .filter_map(|(at, line)| {
            let left = at + parse_line(line).prefix_len;
            let right = at + line.len();
            let begin = lo.max(left);
            let end = hi.min(right);
            let segment = text.get(begin..end)?;
            let trimmed = segment.trim();
            if trimmed.is_empty() {
                return None;
            }
            let start = begin + segment.len() - segment.trim_start().len();
            let end = start + trimmed.len();
            let mut marks = text[left..right].match_indices("**").map(|(i, _)| left + i);
            let mut wrap = None;
            while let (Some(from), Some(close)) = (marks.next(), marks.next()) {
                let to = close + 2;
                if (start == from || start == from + 2) && (end == close || end == to) {
                    wrap = Some((from, to));
                    break;
                }
                if start < to && from < end {
                    // Do not create nested/broken delimiters around just part
                    // of an already-bold span. A whole span can be toggled.
                    return None;
                }
            }
            if wrap.is_none() && trimmed.contains("**") {
                return None;
            }
            Some((start, end, wrap))
        })
        .collect::<Vec<_>>();
    let clear = spans.iter().all(|(_, _, wrap)| wrap.is_some());
    let mut changes = Vec::new();
    for (start, end, wrap) in spans {
        if clear {
            let (from, to) = wrap?;
            changes.push(Change::new(from..from + 2, ""));
            changes.push(Change::new(to - 2..to, ""));
        } else if wrap.is_none() {
            changes.push(Change::new(start..start, "**"));
            changes.push(Change::new(end..end, "**"));
        }
    }
    combine(text, &changes, caret, anchor, true)
}

/// Insert an already committed, opaque local attachment as its own line.
/// The existing note data and line endings on either side stay unchanged.
pub(crate) fn image_block(text: &str, caret: usize, anchor: usize, id: &str) -> Option<Edit> {
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    let (start, end) = (caret.min(anchor), caret.max(anchor));
    let first = at_line(text, start)?;
    let last = at_line(text, end)?;
    if start > first.end || end > last.end {
        return None;
    }
    let newline = newline_after(text, &first);
    let before = if text[first.start..start].chars().any(|c| !c.is_whitespace()) { newline } else { "" };
    let after = &text[end..];
    let existing_break = if after.starts_with("\r\n") { 2 } else { usize::from(after.starts_with('\n')) };
    let suffix = if existing_break == 0 { newline } else { "" };
    let replacement = format!("{before}![](deskmate-attachment:{id}){suffix}");
    let caret = start + replacement.len() + existing_break;
    Some(Edit { range: start..end, replacement, caret, anchor: caret })
}

pub(crate) fn apply(text: &str, caret: usize, anchor: usize, kind: FormatKind) -> Option<Edit> {
    if !text.is_char_boundary(caret) || !text.is_char_boundary(anchor) {
        return None;
    }
    match kind {
        FormatKind::Bold => bold(text, caret, anchor),
        _ => block(text, caret, anchor, kind),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_media_token_inserts_a_block_without_touching_surrounding_text() {
        let id = "0123456789abcdef0123456789abcdef";
        let text = "left \u{1f3ae} selected right\r\nlater";
        let start = "left \u{1f3ae} ".len();
        let end = "left \u{1f3ae} selected".len();
        let (updated, caret, anchor) = edited(text, image_block(text, end, start, id).unwrap());
        assert_eq!(updated, format!("left \u{1f3ae} \r\n![](deskmate-attachment:{id})\r\n right\r\nlater"));
        assert_eq!(caret, anchor);
        assert_eq!(&updated[caret..], " right\r\nlater");
        let e = image_block("first\r\nlater", 5, 5, id).unwrap();
        let (updated, caret, _) = edited("first\r\nlater", e);
        assert_eq!(updated, format!("first\r\n![](deskmate-attachment:{id})\r\nlater"));
        assert_eq!(&updated[caret..], "later");
        assert!(image_block("plain", 5, 5, "../file.png").is_none());
    }

    fn edited(text: &str, edit: Edit) -> (String, usize, usize) {
        let mut text = text.to_owned();
        text.replace_range(edit.range, &edit.replacement);
        assert!(text.is_char_boundary(edit.caret) && text.is_char_boundary(edit.anchor));
        (text, edit.caret, edit.anchor)
    }

    #[test]
    fn notes_format_prefixes_are_anchored_and_have_byte_offsets() {
        for (source, kind, content) in [
            ("# é", LineKind::Heading(1), "é"),
            ("   ### 中", LineKind::Heading(3), "中"),
            ("- task", LineKind::Bullet, "task"),
            ("007. 例", LineKind::Numbered(7), "例"),
            ("- [X]\t🎮", LineKind::Checklist { checked: true }, "🎮"),
            ("[ ]", LineKind::Checklist { checked: false }, ""),
        ] {
            let p = parse_line(source);
            assert_eq!((p.kind, p.content, &source[p.prefix_len..]), (kind, content, content));
        }
        for s in ["1.2 release", "version 4. x", "not a [ ] task", "#### heading", "    - indented code", "1234567890. x"] {
            assert_eq!(parse_line(s).kind, LineKind::Plain, "{s}");
        }
    }

    #[test]
    fn notes_format_enter_continues_locally_and_exits_empty_items() {
        for (source, expect) in [
            ("7. task", "7. task\n8. "),
            ("  007. task", "  007. task\n  008. "),
            ("- items\r\n- rice", "- items\r\n- rice\r\n- "),
            ("[x] done", "[x] done\n- [ ] "),
            ("- full\n- ", "- full\n"),
            ("- [ ]", ""),
        ] {
            let e = enter(source, source.len(), source.len()).unwrap();
            assert_eq!(edited(source, e).0, expect);
        }
        let text = "9. αb\n11. keep";
        let at = "9. α".len();
        assert_eq!(edited(text, enter(text, at, at).unwrap()).0, "9. α\n10. b\n11. keep");
        assert!(enter("999999999. x", 12, 12).is_none());
        assert!(enter("# title", 7, 7).is_none());
        assert!(enter("- selected", 4, 2).is_none());
    }

    #[test]
    fn notes_format_backspace_and_checkbox_touch_only_the_current_marker() {
        assert_eq!(edited("  - tea", backspace("  - tea", 4, 4).unwrap()).0, "  tea");
        assert!(backspace("- 👩🏽‍💻", "- 👩🏽‍💻".len(), "- 👩🏽‍💻".len()).is_none());
        let text = "🎮\r\n- [X] tea";
        let start = "🎮\r\n".len();
        assert_eq!(edited(text, toggle_checklist(text, start, true, 0, 0).unwrap()).0, "🎮\r\n- [ ] tea");
        assert!(toggle_checklist(text, start, false, 0, 0).is_none());
        assert!(toggle_checklist(text, start + 2, true, 0, 0).is_none());
    }

    #[test]
    fn notes_format_commands_preserve_unselected_lines_and_selection_direction() {
        let source = "4. tea\r\ncoffee\r\nUntouched";
        let last = "4. tea\r\ncoffee\r\n".len();
        let (updated, caret, anchor) = edited(source, apply(source, 0, last, FormatKind::Numbered).unwrap());
        assert_eq!(updated, "4. tea\r\n5. coffee\r\nUntouched");
        assert_eq!(&updated[caret..anchor], "4. tea\r\n5. coffee\r\n");
        let (cleared, _, _) = edited(&updated, apply(&updated, caret, anchor, FormatKind::Numbered).unwrap());
        assert_eq!(cleared, "tea\r\ncoffee\r\nUntouched");
    }

    #[test]
    fn notes_format_mixed_numbered_command_preserves_existing_manual_starts() {
        let source = "intro\n22. kept\nnext\n90. kept\nlast";
        let edit = apply(source, source.len(), 0, FormatKind::Numbered).unwrap();
        assert_eq!(edited(source, edit).0, "1. intro\n22. kept\n23. next\n90. kept\n91. last");
    }

    #[test]
    fn notes_format_partial_existing_bold_is_not_nested() {
        let source = "**hello world**";
        assert!(apply(source, 2, 7, FormatKind::Bold).is_none());
        assert!(apply(source, 1, 10, FormatKind::Bold).is_none());
        assert_eq!(edited(source, apply(source, 2, 13, FormatKind::Bold).unwrap()).0, "hello world");
    }

    #[test]
    fn notes_format_bold_is_one_unicode_safe_action_per_selection() {
        let source = "- á\n👩🏽‍💻 tail";
        let start = "- ".len();
        let end = source.find(" tail").unwrap();
        let (text, caret, anchor) = edited(source, apply(source, start, end, FormatKind::Bold).unwrap());
        assert_eq!(text, "- **á**\n**👩🏽‍💻** tail");
        assert_eq!(&text[caret..anchor], "á**\n**👩🏽‍💻");
        let (plain, caret, anchor) = edited(&text, apply(&text, caret, anchor, FormatKind::Bold).unwrap());
        assert_eq!((plain.as_str(), caret, anchor), (source, start, end));
        let (pending, cursor, _) = edited("é", apply("é", 2, 2, FormatKind::Bold).unwrap());
        assert_eq!((&pending[..], cursor), ("é****", 4));
        assert_eq!(edited(&pending, apply(&pending, cursor, cursor, FormatKind::Bold).unwrap()).0, "é");
    }
}
