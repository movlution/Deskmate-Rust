//! Bounded and inert CommonMark/GFM projection. The stored source is never
//! edited by parsing, and the app does not use an HTML renderer.

use std::net::Ipv6Addr;

use comrak::nodes::{LineColumn, ListType, Node, NodeTaskItem, NodeValue, Sourcepos, TableAlignment};
use comrak::{Arena, Options, parse_document};

use super::attachments::AttachmentId;
use super::format::{self, LineKind};

const MAX_BYTES: usize = 96 * 1024;
const MAX_BLOCKS: usize = 2048;
const MAX_DEPTH: usize = 48;
const MAX_TABLE_COLUMNS: usize = 32;
const MAX_TABLE_ROWS: usize = 256;

#[derive(Debug, Default)]
pub(crate) struct Document {
    pub(crate) blocks: Vec<Block>,
    pub(crate) truncated: bool,
}

#[derive(Debug)]
pub(crate) struct Block {
    pub(crate) quote_depth: usize,
    pub(crate) list_depth: usize,
    pub(crate) marker: Option<Marker>,
    pub(crate) kind: BlockKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Marker {
    Bullet,
    Numbered(u64),
    /// UTF-8 byte offset of the source checkbox state character.
    Task {
        source_at: usize,
        checked: bool,
    },
}

#[derive(Debug)]
pub(crate) enum BlockKind {
    Paragraph(Vec<Inline>),
    Heading(u8, Vec<Inline>),
    Code(String),
    Rule,
    Table { align: Vec<ColumnAlign>, header: Vec<Vec<Inline>>, rows: Vec<Vec<Vec<Inline>>> },
    Image(AttachmentId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ColumnAlign {
    None,
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Inline {
    pub(crate) text: String,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) code: bool,
    pub(crate) strike: bool,
    pub(crate) link: Option<Link>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Link {
    /// UTF-8 offset in the original note. The painter counts UTF-16 units
    /// in its separate rendered text, not at this offset.
    pub(crate) source_at: usize,
    pub(crate) url: String,
}

/// Preserve the existing conservative explicit-preview link policy.
pub(crate) fn safe_web_url(raw: &str) -> bool {
    if raw.len() > 2048
        || !raw.is_ascii()
        || raw.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || matches!(b, b'\\' | b'<' | b'>' | b'"' | b'\'' | b'|' | b'\x60'))
    {
        return false;
    }
    let rest = if raw.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        &raw[8..]
    } else if raw.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
        &raw[7..]
    } else {
        return false;
    };
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host_port.is_empty() || host_port.contains('@') {
        return false;
    }
    let port_ok = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|p| p > 0);
    if let Some(rest) = host_port.strip_prefix('[') {
        let Some((host, port)) = rest.split_once(']') else { return false };
        return host.parse::<Ipv6Addr>().is_ok() && (port.is_empty() || port.strip_prefix(':').is_some_and(port_ok));
    }
    let (host, port) = host_port.split_once(':').map_or((host_port, None), |(host, p)| (host, Some(p)));
    let host = host.strip_suffix('.').unwrap_or(host);
    !host.is_empty()
        && host.len() <= 253
        && port.is_none_or(port_ok)
        && host.split('.').all(|label| {
            !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-') && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

struct Source<'a> {
    text: &'a str,
    lines: Vec<usize>,
}

impl<'a> Source<'a> {
    fn new(text: &'a str) -> Self {
        let b = text.as_bytes();
        let mut lines = vec![0];
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'\r' if b.get(i + 1) == Some(&b'\n') => {
                    i += 2;
                    lines.push(i);
                }
                b'\r' | b'\n' => {
                    i += 1;
                    lines.push(i);
                }
                _ => i += 1,
            }
        }
        Self { text, lines }
    }

    fn at(&self, p: LineColumn) -> Option<usize> {
        // Comrak defaults to one-based byte columns, including tabs as bytes.
        let base = *self.lines.get(p.line.checked_sub(1)?)?;
        let end = self.lines.get(p.line).copied().unwrap_or(self.text.len());
        let i = base.checked_add(p.column.checked_sub(1)?)?;
        (i < end && self.text.is_char_boundary(i)).then_some(i)
    }

    fn raw(&self, p: Sourcepos) -> Option<&str> {
        let start = self.at(p.start)?;
        let line = *self.lines.get(p.end.line.checked_sub(1)?)?;
        let mut end = line.checked_add(p.end.column)?;
        if start >= end || end > self.text.len() {
            return None;
        }
        while !self.text.is_char_boundary(end) {
            end += 1;
        }
        self.text.get(start..end)
    }
}

#[derive(Clone, Copy, Default)]
struct Depth {
    list: usize,
    quote: usize,
}

struct Project<'a> {
    doc: Document,
    source: Source<'a>,
}

impl Project<'_> {
    fn emit(&mut self, depth: Depth, marker: &mut Option<Marker>, kind: BlockKind) {
        if self.doc.blocks.len() >= MAX_BLOCKS {
            self.doc.truncated = true;
            return;
        }
        self.doc.blocks.push(Block { quote_depth: depth.quote, list_depth: depth.list, marker: marker.take(), kind });
    }

    fn task(&self, task: &NodeTaskItem) -> Option<Marker> {
        let source_at = self.source.at(task.symbol_sourcepos.start)?;
        let mark = self.source.text.as_bytes().get(source_at.checked_sub(1)?..=source_at + 1)?;
        let checked = task.symbol.is_some();
        if !matches!(mark, [b'[', b' ' | b'x' | b'X', b']']) || checked != (mark[1] != b' ') {
            return None;
        }
        Some(Marker::Task { source_at, checked })
    }

    fn inlines(&mut self, node: Node<'_>) -> Vec<Inline> {
        let mut out = Vec::new();
        self.inline(node, &Inline::default(), &mut out, 0, true);
        out
    }

    fn plain_with_localhost(&self, raw: &str, position: Sourcepos, style: &Inline, out: &mut Vec<Inline>) -> bool {
        // Compatibility with the old literal URL preview, restricted to a
        // verified original plain-text run and its single-label local host.
        let Some(at) = self.source.at(position.start) else { return false };
        if self.source.raw(position) != Some(raw) {
            return false;
        }
        let mut end_of_last_link = 0;
        let mut offset = 0;
        for piece in raw.split_inclusive(char::is_whitespace) {
            let raw_url = piece.trim_end();
            let candidate = raw_url.trim_end_matches(['.', ',', ';', '!', '?']);
            let name = candidate.split_once("://").map(|(_, rest)| rest).unwrap_or_default();
            let authority = name.split(['/', '?', '#']).next().unwrap_or_default();
            let host = authority.split(':').next().unwrap_or_default();
            if host.eq_ignore_ascii_case("localhost") && safe_web_url(candidate) {
                if end_of_last_link < offset {
                    out.push(Inline { text: raw[end_of_last_link..offset].into(), ..style.clone() });
                }
                out.push(Inline { text: candidate.into(), link: Some(Link { source_at: at + offset, url: candidate.into() }), ..style.clone() });
                end_of_last_link = offset + candidate.len();
            }
            offset += piece.len();
        }
        if end_of_last_link == 0 {
            return false;
        }
        if end_of_last_link < raw.len() {
            out.push(Inline { text: raw[end_of_last_link..].into(), ..style.clone() });
        }
        true
    }

    fn inline(&mut self, node: Node<'_>, style: &Inline, out: &mut Vec<Inline>, level: usize, links: bool) {
        if level > MAX_DEPTH {
            self.doc.truncated = true;
            return;
        }
        let data = node.data();
        let mut next = style.clone();
        let mut child_links = links;
        let mut literal: Option<&str> = None;
        match &data.value {
            NodeValue::Text(text) => {
                if links && next.link.is_none() && self.plain_with_localhost(text, data.sourcepos, &next, out) {
                    return;
                }
                literal = Some(text.as_ref());
            }
            NodeValue::Code(code) => {
                next.code = true;
                literal = Some(&code.literal);
            }
            NodeValue::HtmlInline(html) => {
                next.code = true;
                next.link = None;
                literal = Some(html);
            }
            NodeValue::Emph(_) => next.italic = true,
            NodeValue::Strong(_) => next.bold = true,
            NodeValue::Strikethrough(_) => next.strike = true,
            NodeValue::SoftBreak => literal = Some(" "),
            NodeValue::LineBreak => literal = Some("\n"),
            NodeValue::Link(link) => {
                next.link = self.source.at(data.sourcepos.start).filter(|_| links && safe_web_url(&link.url)).map(|source_at| Link { source_at, url: link.url.clone() });
            }
            NodeValue::Image(_) => {
                // Keep alt text inert. Standalone exact owned tokens are
                // the only image form ever supplied to the renderer.
                next.link = None;
                child_links = false;
                if node.first_child().is_none() {
                    literal = self.source.raw(data.sourcepos);
                }
            }
            _ => {}
        }
        if let Some(raw) = literal {
            if !raw.is_empty() {
                next.text.push_str(raw);
                out.push(next);
            }
        } else {
            for child in node.children() {
                self.inline(child, &next, out, level + 1, child_links);
            }
        }
    }

    fn local_image(&self, node: Node<'_>) -> Option<AttachmentId> {
        let mut children = node.children();
        let image = children.next()?;
        if children.next().is_some() {
            return None;
        }
        let data = image.data();
        let NodeValue::Image(link) = &data.value else { return None };
        let raw = self.source.raw(data.sourcepos)?;
        let id = raw.strip_prefix("![](deskmate-attachment:")?.strip_suffix(')')?;
        if link.url != format!("deskmate-attachment:{id}") {
            return None;
        }
        AttachmentId::parse(id)
    }

    fn legacy_bare_task(&self, node: Node<'_>, spans: &mut [Inline]) -> Option<Marker> {
        let data = node.data();
        if data.sourcepos.start.line != data.sourcepos.end.line {
            return None;
        }
        let raw = self.source.raw(data.sourcepos)?;
        if !raw.starts_with('[') {
            return None;
        }
        let line = format::parse_line(raw);
        let LineKind::Checklist { checked } = line.kind else { return None };
        let span = spans.first_mut()?;
        if span.link.is_some() || !span.text.starts_with(&raw[..line.prefix_len]) {
            return None;
        }
        span.text.drain(..line.prefix_len);
        Some(Marker::Task { source_at: self.source.at(data.sourcepos.start)? + 1, checked })
    }

    fn table(&mut self, node: Node<'_>, alignments: &[TableAlignment], declared_rows: usize) -> BlockKind {
        self.doc.truncated |= alignments.len() > MAX_TABLE_COLUMNS || declared_rows > MAX_TABLE_ROWS + 1;
        let align: Vec<_> = alignments
            .iter()
            .take(MAX_TABLE_COLUMNS)
            .map(|a| match a {
                TableAlignment::Left => ColumnAlign::Left,
                TableAlignment::Center => ColumnAlign::Center,
                TableAlignment::Right => ColumnAlign::Right,
                TableAlignment::None => ColumnAlign::None,
            })
            .collect();
        let mut header = Vec::new();
        let mut rows = Vec::new();
        for row in node.children().take(MAX_TABLE_ROWS + 1) {
            let is_header = matches!(&row.data().value, NodeValue::TableRow(r) if r.header);
            let cells = row.children().take(align.len()).map(|cell| self.inlines(cell)).collect();
            if is_header {
                header = cells;
            } else {
                rows.push(cells);
            }
        }
        BlockKind::Table { align, header, rows }
    }

    fn walk(&mut self, node: Node<'_>, depth: Depth, marker: &mut Option<Marker>, level: usize) {
        if level > MAX_DEPTH || self.doc.blocks.len() >= MAX_BLOCKS {
            self.doc.truncated = true;
            return;
        }
        let data = node.data();
        let kind = match &data.value {
            NodeValue::Document | NodeValue::BlockQuote => {
                let depth = Depth { quote: depth.quote + usize::from(matches!(&data.value, NodeValue::BlockQuote)), ..depth };
                for child in node.children() {
                    self.walk(child, depth, marker, level + 1);
                }
                return;
            }
            NodeValue::List(list) => {
                if marker.is_some() {
                    self.emit(depth, marker, BlockKind::Paragraph(Vec::new()));
                }
                let child_depth = Depth { list: depth.list + 1, ..depth };
                for (i, item) in node.children().enumerate() {
                    if self.doc.blocks.len() >= MAX_BLOCKS {
                        self.doc.truncated = true;
                        break;
                    }
                    let fallback = if list.list_type == ListType::Ordered { Marker::Numbered((list.start as u64).saturating_add(i as u64)) } else { Marker::Bullet };
                    let mut mark = Some(match &item.data().value {
                        NodeValue::TaskItem(task) => self.task(task).unwrap_or(fallback),
                        _ => fallback,
                    });
                    for child in item.children() {
                        self.walk(child, child_depth, &mut mark, level + 1);
                    }
                    if mark.is_some() {
                        self.emit(child_depth, &mut mark, BlockKind::Paragraph(Vec::new()));
                    }
                }
                return;
            }
            NodeValue::Paragraph => {
                if let Some(id) = self.local_image(node) {
                    BlockKind::Image(id)
                } else {
                    let mut spans = self.inlines(node);
                    if marker.is_none() {
                        *marker = self.legacy_bare_task(node, &mut spans);
                    }
                    BlockKind::Paragraph(spans)
                }
            }
            NodeValue::Heading(h) => BlockKind::Heading(h.level, self.inlines(node)),
            NodeValue::CodeBlock(c) => BlockKind::Code(c.literal.clone()),
            NodeValue::HtmlBlock(h) => BlockKind::Code(h.literal.clone()),
            NodeValue::ThematicBreak(_) => BlockKind::Rule,
            NodeValue::Table(layout) => self.table(node, &layout.alignments, layout.num_rows),
            NodeValue::LinkReferenceDefinition(_) => return,
            _ => {
                let Some(raw) = self.source.raw(data.sourcepos) else { return };
                BlockKind::Code(raw.to_owned())
            }
        };
        self.emit(depth, marker, kind);
    }
}

pub(crate) fn parse(text: &str) -> Document {
    let mut limit = text.len().min(MAX_BYTES);
    while !text.is_char_boundary(limit) {
        limit -= 1;
    }
    let source = &text[..limit];
    let mut options = Options::default();
    options.extension.table = true;
    options.extension.tasklist = true;
    options.extension.strikethrough = true;
    options.extension.autolink = true;
    let arena = Arena::new();
    let tree = parse_document(&arena, source, &options);
    let mut project = Project { doc: Document { truncated: limit != text.len(), ..Document::default() }, source: Source::new(source) };
    project.walk(tree, Depth::default(), &mut None, 0);
    project.doc
}

fn runs(block: &BlockKind) -> impl Iterator<Item = &Inline> {
    let simple = match block {
        BlockKind::Paragraph(runs) | BlockKind::Heading(_, runs) => Some(runs),
        _ => None,
    };
    let table = match block {
        BlockKind::Table { header, rows, .. } => Some((header, rows)),
        _ => None,
    };
    simple.into_iter().flatten().chain(table.into_iter().flat_map(|(head, rows)| head.iter().chain(rows.iter().flatten())).flatten())
}

pub(crate) fn link_at(text: &str, at: usize) -> Option<String> {
    let document = parse(text);
    let mut matching = document.blocks.iter().flat_map(|b| runs(&b.kind)).filter_map(|r| r.link.as_ref()).filter(|l| l.source_at == at);
    let aim = matching.next()?;
    // Multiple runs in a single styled link may share one exact target.
    // Ambiguous distinct targets never get opened.
    matching.all(|l| l.url == aim.url).then(|| aim.url.clone())
}

pub(crate) fn task_at(text: &str, at: usize, checked: bool) -> bool {
    parse(text).blocks.iter().any(|b| b.marker == Some(Marker::Task { source_at: at, checked }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visible(doc: &Document) -> String {
        doc.blocks.iter().flat_map(|b| runs(&b.kind)).map(|r| r.text.as_str()).collect::<Vec<_>>().join("")
    }

    #[test]
    fn notes_markdown_gfm_table_alignment_escaped_pipe_and_reference() {
        let source = "| **Left** | Mid | Right |\r\n| :--- | :---: | ---: |\r\n| a\\|b | \x60x\x60 | [label][id] |\r\n\r\n[id]: https://example.test/page\r\n";
        let doc = parse(source);
        let BlockKind::Table { align, header, rows } = &doc.blocks[0].kind else { panic!("GFM table parsed") };
        assert_eq!(align, &[ColumnAlign::Left, ColumnAlign::Center, ColumnAlign::Right]);
        assert_eq!((header.len(), rows.len(), rows[0].len()), (3, 1, 3));
        assert!(header[0][0].bold);
        assert_eq!(rows[0][0].iter().map(|run| run.text.as_str()).collect::<String>(), "a|b");
        assert!(rows[0][1][0].code);
        let link = rows[0][2][0].link.as_ref().unwrap();
        assert_eq!(link.source_at, source.find("[label]").unwrap());
        assert_eq!(link_at(source, link.source_at).as_deref(), Some("https://example.test/page"));
    }

    #[test]
    fn notes_markdown_commonmark_quotes_nested_lists_headings_and_fences() {
        let source = "Setext\n======\n\n> 7. seven\n>    - nested *italics*\n>    - ~~gone~~\n>\n> \x60\x60\x60rs\n> https://example.test/code\n> \x60\x60\x60\n\n---\n";
        let doc = parse(source);
        assert!(matches!(doc.blocks[0].kind, BlockKind::Heading(1, _)));
        assert!(doc.blocks.iter().any(|b| b.quote_depth == 1 && b.list_depth == 1 && b.marker == Some(Marker::Numbered(7))));
        assert!(doc.blocks.iter().any(|b| b.quote_depth == 1 && b.list_depth == 2 && b.marker == Some(Marker::Bullet)));
        assert!(doc.blocks.iter().flat_map(|b| runs(&b.kind)).any(|r| r.italic));
        assert!(doc.blocks.iter().flat_map(|b| runs(&b.kind)).any(|r| r.strike));
        assert!(doc.blocks.iter().any(|b| matches!(&b.kind, BlockKind::Code(s) if s == "https://example.test/code\n")));
        assert!(doc.blocks.iter().any(|b| matches!(b.kind, BlockKind::Rule)));
        assert!(link_at(source, source.find("https://").unwrap()).is_none());
    }

    #[test]
    fn notes_markdown_task_offsets_follow_unicode_crlf_and_quotes() {
        let source = "\u{1f3ae}\r\n\r\n> 2. [x] done\r\n>    - [ ] nested\r\n\r\n[ ] legacy";
        for (token, checked) in [("[x]", true), ("[ ] nested", false), ("[ ] legacy", false)] {
            let at = source.find(token).unwrap() + 1;
            assert!(task_at(source, at, checked), "not mapped: {token}");
            assert!(!task_at(source, at, !checked));
        }
        assert!(!task_at("\x60[x]\x60", 2, true));
    }

    #[test]
    fn notes_markdown_bare_urls_emoji_and_inert_html_or_other_schemes() {
        let source = "\u{1f3ae} https://example.test/gfm https://example.test/second\n\n<https://example.test/angle>\n\n[x](javascript:alert%281%29) [f](file:///private)\n\n<script>https://example.test/script</script>\n";
        let doc = parse(source);
        let links = doc.blocks.iter().flat_map(|b| runs(&b.kind)).filter_map(|r| r.link.as_ref()).collect::<Vec<_>>();
        assert_eq!(links.len(), 3);
        for url in ["https://example.test/gfm", "https://example.test/second"] {
            assert_eq!(link_at(source, source.find(url).unwrap()).as_deref(), Some(url));
        }
        assert_eq!(link_at(source, source.find("<https").unwrap()).as_deref(), Some("https://example.test/angle"));
        assert!(doc.blocks.iter().any(|b| matches!(&b.kind, BlockKind::Code(s) if s.contains("<script>"))));
        assert!(visible(&doc).contains("x f"));
    }

    #[test]
    fn notes_markdown_never_links_external_image_alts_and_preserves_localhost() {
        let text = "plain http://localhost:8080/path.\n\n![alt [nested](https://example.test/alt)](https://example.test/image)\n\n\x60http://localhost:8080/code\x60";
        let doc = parse(text);
        let links: Vec<_> = doc.blocks.iter().flat_map(|block| runs(&block.kind)).filter_map(|run| run.link.as_ref()).collect();
        assert_eq!(links.len(), 1);
        let at = text.find("http://localhost").unwrap();
        assert_eq!(link_at(text, at).as_deref(), Some("http://localhost:8080/path"));
        assert!(visible(&doc).contains("alt nested"));
    }

    #[test]
    fn notes_markdown_only_exact_local_images_and_preview_bounds() {
        let id = "0123456789abcdef0123456789abcdef";
        let local = format!("![](deskmate-attachment:{id})");
        let source = format!("{local}\n\n![remote alt](https://example.test/image.png)\n\n![relative alt](../../private.png)");
        let doc = parse(&source);
        assert_eq!(doc.blocks.iter().filter(|b| matches!(b.kind, BlockKind::Image(_))).count(), 1);
        assert!(visible(&doc).contains("remote alt"));
        let huge = "\u{1f3ae}".repeat(MAX_BYTES / 4 + 1);
        assert!(parse(&huge).truncated);
    }
}
