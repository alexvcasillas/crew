//! Reads the Markdown agents write into a small model of blocks and styled
//! text that the views draw. Anything outside that model reads as plain
//! text.

use std::ops::Range;

/// A parsed message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Doc {
    pub blocks: Vec<Block>,
}

/// One block of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Paragraph(Text),
    Heading(Text),
    /// `start` is the first number of a numbered list, `None` for bullets.
    List {
        start: Option<u64>,
        items: Vec<Vec<Block>>,
    },
    /// A fenced or indented code block, without its last newline.
    Code(String),
    /// A table. Every row has one cell per column.
    Table {
        aligns: Vec<Align>,
        head: Vec<Text>,
        rows: Vec<Vec<Text>>,
    },
}

/// How a table column lines up its text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    None,
    Left,
    Center,
    Right,
}

impl From<pulldown_cmark::Alignment> for Align {
    fn from(a: pulldown_cmark::Alignment) -> Self {
        use pulldown_cmark::Alignment;
        match a {
            Alignment::None => Align::None,
            Alignment::Left => Align::Left,
            Alignment::Center => Align::Center,
            Alignment::Right => Align::Right,
        }
    }
}

/// Text and how each stretch of it looks. The spans cover all of `text`
/// in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Text {
    pub text: String,
    pub spans: Vec<Span>,
}

/// A stretch of text in one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub style: Style,
}

/// How a stretch of text looks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub mention: bool,
    /// Where a link goes.
    pub link: Option<String>,
}

impl Text {
    /// Adds `s` in `style`, joining the last span when it looks the same.
    fn push(&mut self, s: &str, style: Style) {
        if s.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(s);
        let end = self.text.len();
        match self.spans.last_mut() {
            Some(last) if last.style == style && last.range.end == start => last.range.end = end,
            _ => self.spans.push(Span {
                range: start..end,
                style,
            }),
        }
    }
}

/// What kind of block the text being read belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    Paragraph,
    Heading,
}

/// A list or list item still being read.
enum Frame {
    List {
        start: Option<u64>,
        items: Vec<Vec<Block>>,
    },
    Item(Vec<Block>),
}

/// A table still being read.
#[derive(Default)]
struct TableFrame {
    aligns: Vec<Align>,
    head: Vec<Text>,
    rows: Vec<Vec<Text>>,
    row: Vec<Text>,
    cell: Option<Text>,
}

/// The state of a parse: open containers, open text and inline styles.
#[derive(Default)]
struct Reader {
    blocks: Vec<Block>,
    frames: Vec<Frame>,
    text: Option<(Open, Text)>,
    code: Option<String>,
    table: Option<TableFrame>,
    bold: usize,
    italic: usize,
    links: Vec<String>,
}

impl Reader {
    fn style(&self) -> Style {
        Style {
            bold: self.bold > 0,
            italic: self.italic > 0,
            link: self.links.last().cloned(),
            ..Style::default()
        }
    }

    fn add_text(&mut self, s: &str, style: Style) {
        if let Some(code) = &mut self.code {
            code.push_str(s);
            return;
        }
        if let Some(table) = &mut self.table {
            if let Some(cell) = &mut table.cell {
                cell.push(s, style);
            }
            return;
        }
        // A tight list item's text comes without a paragraph around it.
        let (_, text) = self
            .text
            .get_or_insert_with(|| (Open::Paragraph, Text::default()));
        text.push(s, style);
    }

    fn open(&mut self, kind: Open) {
        self.close();
        self.text = Some((kind, Text::default()));
    }

    /// Ends the open text, if any, as a block.
    fn close(&mut self) {
        if let Some((kind, text)) = self.text.take()
            && !text.text.is_empty()
        {
            self.push(match kind {
                Open::Paragraph => Block::Paragraph(text),
                Open::Heading => Block::Heading(text),
            });
        }
    }

    fn push(&mut self, block: Block) {
        match self.frames.last_mut() {
            Some(Frame::Item(blocks)) => blocks.push(block),
            _ => self.blocks.push(block),
        }
    }

    fn start(&mut self, tag: pulldown_cmark::Tag<'_>) {
        use pulldown_cmark::Tag;
        match tag {
            Tag::Paragraph => self.open(Open::Paragraph),
            Tag::Heading { .. } => self.open(Open::Heading),
            Tag::CodeBlock(_) => {
                self.close();
                self.code = Some(String::new());
            }
            Tag::List(start) => {
                self.close();
                self.frames.push(Frame::List {
                    start,
                    items: Vec::new(),
                });
            }
            Tag::Item => {
                self.close();
                self.frames.push(Frame::Item(Vec::new()));
            }
            Tag::Table(aligns) => {
                self.close();
                self.table = Some(TableFrame {
                    aligns: aligns.into_iter().map(Align::from).collect(),
                    ..TableFrame::default()
                });
            }
            Tag::TableCell => {
                if let Some(table) = &mut self.table {
                    table.cell = Some(Text::default());
                }
            }
            Tag::Strong => self.bold += 1,
            Tag::Emphasis => self.italic += 1,
            Tag::Link { dest_url, .. } => self.links.push(dest_url.into_string()),
            Tag::BlockQuote(_) | Tag::HtmlBlock => self.close(),
            _ => {}
        }
    }

    fn end(&mut self, tag: pulldown_cmark::TagEnd) {
        use pulldown_cmark::TagEnd;
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::BlockQuote(_) => self.close(),
            TagEnd::HtmlBlock => {
                if let Some((_, text)) = &mut self.text {
                    trim_end(text);
                }
                self.close();
            }
            TagEnd::CodeBlock => {
                let mut code = self.code.take().unwrap_or_default();
                if code.ends_with('\n') {
                    code.pop();
                }
                self.push(Block::Code(code));
            }
            TagEnd::Item => {
                self.close();
                if let Some(Frame::Item(blocks)) = self.frames.pop()
                    && let Some(Frame::List { items, .. }) = self.frames.last_mut()
                {
                    items.push(blocks);
                }
            }
            TagEnd::List(_) => {
                self.close();
                if let Some(Frame::List { start, items }) = self.frames.pop() {
                    self.push(Block::List { start, items });
                }
            }
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table {
                    let cell = table.cell.take().unwrap_or_default();
                    table.row.push(cell);
                }
            }
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.head = std::mem::take(&mut table.row);
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    let width = t.head.len();
                    let rows = t
                        .rows
                        .into_iter()
                        .map(|mut row| {
                            row.resize_with(width, Text::default);
                            row
                        })
                        .collect();
                    let mut aligns = t.aligns;
                    aligns.resize(width, Align::None);
                    self.push(Block::Table {
                        aligns,
                        head: t.head,
                        rows,
                    });
                }
            }
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Link => {
                self.links.pop();
            }
            _ => {}
        }
    }
}

/// Drops trailing newlines from the end of `text`.
fn trim_end(text: &mut Text) {
    let len = text.text.trim_end_matches('\n').len();
    text.text.truncate(len);
    text.spans.retain_mut(|s| {
        s.range.end = s.range.end.min(len);
        s.range.start < s.range.end
    });
}

/// Reads `source` as Markdown.
pub fn parse(source: &str) -> Doc {
    use pulldown_cmark::{Event, Options, Parser, TextMergeStream};
    let mut reader = Reader::default();
    let events = TextMergeStream::new(Parser::new_ext(source, Options::ENABLE_TABLES));
    for event in events {
        match event {
            Event::Start(tag) => reader.start(tag),
            Event::End(tag) => reader.end(tag),
            // Bare web addresses link too, as on GitHub.
            Event::Text(s) if reader.links.is_empty() && reader.code.is_none() => {
                let style = reader.style();
                let mut at = 0;
                for url in bare_urls(&s) {
                    reader.add_text(&s[at..url.start], style.clone());
                    let link = Style {
                        link: Some(s[url.clone()].to_string()),
                        ..style.clone()
                    };
                    reader.add_text(&s[url.clone()], link);
                    at = url.end;
                }
                reader.add_text(&s[at..], style);
            }
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => {
                let style = reader.style();
                reader.add_text(&s, style);
            }
            Event::Code(s) => {
                let style = Style {
                    code: true,
                    ..reader.style()
                };
                reader.add_text(&s, style);
            }
            Event::SoftBreak | Event::HardBreak => {
                let style = reader.style();
                reader.add_text("\n", style);
            }
            Event::Rule => {
                reader.open(Open::Paragraph);
                reader.add_text("---", Style::default());
                reader.close();
            }
            _ => {}
        }
    }
    reader.close();
    Doc {
        blocks: reader.blocks,
    }
}

/// The spans of `text` with known `@Agent` mentions cut out and marked,
/// outside code and links.
pub fn with_mentions(text: &Text, names: &[String]) -> Vec<Span> {
    let mentions = mention_spans(&text.text, names);
    let mut spans = Vec::new();
    for span in &text.spans {
        if span.style.code || span.style.link.is_some() {
            spans.push(span.clone());
            continue;
        }
        let mut at = span.range.start;
        for m in mentions
            .iter()
            .filter(|m| span.range.start <= m.start && m.end <= span.range.end)
        {
            if at < m.start {
                spans.push(Span {
                    range: at..m.start,
                    style: span.style.clone(),
                });
            }
            spans.push(Span {
                range: m.clone(),
                style: Style {
                    mention: true,
                    ..span.style.clone()
                },
            });
            at = m.end;
        }
        if at < span.range.end {
            spans.push(Span {
                range: at..span.range.end,
                style: span.style.clone(),
            });
        }
    }
    spans
}

/// `spans` of `text` with the whitespace right next to inline code split
/// off and marked `true`. Views draw it in the code font: the interface
/// font's space is so narrow beside a code background that it reads as
/// no space at all.
pub fn with_code_gaps(text: &str, spans: Vec<Span>) -> Vec<(Span, bool)> {
    let code: Vec<bool> = spans.iter().map(|s| s.style.code).collect();
    let mut out = Vec::new();
    for (ix, span) in spans.into_iter().enumerate() {
        if span.style.code {
            out.push((span, false));
            continue;
        }
        let part = &text[span.range.clone()];
        let after_code = ix > 0 && code[ix - 1];
        let before_code = code.get(ix + 1).copied().unwrap_or(false);
        let lead = if after_code {
            part.len() - part.trim_start_matches(' ').len()
        } else {
            0
        };
        let trail = if before_code {
            part.len() - part.trim_end_matches(' ').len()
        } else {
            0
        };
        let (start, end) = (span.range.start, span.range.end);
        if lead + trail >= part.len() {
            // Only spaces between two code runs.
            let gap = lead > 0 || trail > 0;
            out.push((span, gap));
            continue;
        }
        let piece = |range: std::ops::Range<usize>, gap: bool| {
            (
                Span {
                    range,
                    style: span.style.clone(),
                },
                gap,
            )
        };
        if lead > 0 {
            out.push(piece(start..start + lead, true));
        }
        out.push(piece(start + lead..end - trail, false));
        if trail > 0 {
            out.push(piece(end - trail..end, true));
        }
    }
    out
}

/// Byte ranges of `@Name` for known agent names.
pub fn mention_spans(body: &str, names: &[String]) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    for (at, _) in body.match_indices('@') {
        let starts = body[..at]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || c == '(');
        let word_len = body[at + 1..]
            .find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(body.len() - at - 1);
        let word = &body[at + 1..at + 1 + word_len];
        if starts && names.iter().any(|n| n.eq_ignore_ascii_case(word)) {
            spans.push(at..at + 1 + word_len);
        }
    }
    spans
}

/// Where `text` holds bare `http` and `https` addresses. An address ends
/// at a space or a quote, and leaves out the punctuation after it and a
/// closing bracket it didn't open.
fn bare_urls(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(rel) = ["https://", "http://"]
        .iter()
        .filter_map(|p| lower[from..].find(p))
        .min()
    {
        let start = from + rel;
        let glued = text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '/');
        let len = text[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
            .unwrap_or(text.len() - start);
        let mut end = start + len;
        loop {
            let url = &text[start..end];
            let Some(last) = url.chars().next_back() else {
                break;
            };
            let unopened = |open: char| url.matches(open).count() < url.matches(last).count();
            let trim = match last {
                '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '_' => true,
                ')' => unopened('('),
                ']' => unopened('['),
                _ => false,
            };
            if !trim {
                break;
            }
            end -= last.len_utf8();
        }
        let scheme = if lower[start..].starts_with("https://") {
            8
        } else {
            7
        };
        if !glued && end > start + scheme {
            found.push(start..end);
        }
        from = end.max(start + scheme);
    }
    found
}

/// Whether a link may be opened: only `http` and `https` ones.
pub fn opens(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::{
        Align, Block, Doc, Span, Style, Text, mention_spans, opens, parse, with_code_gaps,
        with_mentions,
    };

    /// Each stretch of `text` with a short tag for its style.
    fn styled(text: &Text) -> Vec<(&str, &'static str)> {
        text.spans
            .iter()
            .map(|s| (&text.text[s.range.clone()], tag(&s.style)))
            .collect()
    }

    fn tag(style: &Style) -> &'static str {
        match style {
            Style { mention: true, .. } => "mention",
            Style { link: Some(_), .. } => "link",
            Style { code: true, .. } => "code",
            Style {
                bold: true,
                italic: true,
                ..
            } => "bold italic",
            Style { bold: true, .. } => "bold",
            Style { italic: true, .. } => "italic",
            _ => "plain",
        }
    }

    fn paragraph(doc: &Doc, ix: usize) -> &Text {
        match &doc.blocks[ix] {
            Block::Paragraph(text) => text,
            other => panic!("a paragraph, got {other:?}"),
        }
    }

    #[test]
    fn plain_text_is_one_plain_paragraph() {
        let doc = parse("just words");
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(styled(paragraph(&doc, 0)), [("just words", "plain")]);
        assert_eq!(parse(""), Doc::default());
    }

    #[test]
    fn inline_styles_are_read() {
        let doc = parse("**The change:** made *it* `fast` and ***both***");
        assert_eq!(
            styled(paragraph(&doc, 0)),
            [
                ("The change:", "bold"),
                (" made ", "plain"),
                ("it", "italic"),
                (" ", "plain"),
                ("fast", "code"),
                (" and ", "plain"),
                ("both", "bold italic"),
            ]
        );
    }

    #[test]
    fn spaces_between_code_runs_stay() {
        for source in [
            "- Returns `(total, percent)` to `cart.py`.",
            "Returns `(total, percent)` to `cart.py`.",
        ] {
            let doc = parse(source);
            let text = match &doc.blocks[0] {
                Block::Paragraph(text) => text,
                Block::List { items, .. } => match &items[0][0] {
                    Block::Paragraph(text) => text,
                    other => panic!("item text, got {other:?}"),
                },
                other => panic!("{other:?}"),
            };
            assert_eq!(
                text.text, "Returns (total, percent) to cart.py.",
                "{source}"
            );
            assert_eq!(
                styled(text),
                [
                    ("Returns ", "plain"),
                    ("(total, percent)", "code"),
                    (" to ", "plain"),
                    ("cart.py", "code"),
                    (".", "plain"),
                ]
            );
        }
    }

    #[test]
    fn spaces_next_to_code_are_marked() {
        let doc = parse("Returns `(total, percent)` to `cart.py`. and `a` `b`");
        let text = paragraph(&doc, 0);
        let parts: Vec<(&str, bool)> = with_code_gaps(&text.text, text.spans.clone())
            .into_iter()
            .map(|(s, gap)| (&text.text[s.range], gap))
            .collect();
        assert_eq!(
            parts,
            [
                ("Returns", false),
                (" ", true),
                ("(total, percent)", false),
                (" ", true),
                ("to", false),
                (" ", true),
                ("cart.py", false),
                (". and", false),
                (" ", true),
                ("a", false),
                (" ", true),
                ("b", false),
            ]
        );
    }

    #[test]
    fn blank_lines_split_paragraphs_and_single_newlines_stay() {
        let doc = parse("one\ntwo\n\nthree");
        assert_eq!(doc.blocks.len(), 2);
        assert_eq!(paragraph(&doc, 0).text, "one\ntwo");
        assert_eq!(paragraph(&doc, 1).text, "three");
    }

    #[test]
    fn headings_are_read_at_any_level() {
        let doc = parse("# Big\n\n### **Small**");
        let Block::Heading(big) = &doc.blocks[0] else {
            panic!("a heading")
        };
        assert_eq!(styled(big), [("Big", "plain")]);
        let Block::Heading(small) = &doc.blocks[1] else {
            panic!("a heading")
        };
        assert_eq!(styled(small), [("Small", "bold")]);
    }

    #[test]
    fn lists_hold_items_and_one_nested_level() {
        let doc = parse("- one **bold**\n- two\n  1. inner\n  2. more\n\n3. three\n4. four");
        let Block::List { start, items } = &doc.blocks[0] else {
            panic!("a list")
        };
        assert_eq!(*start, None);
        assert_eq!(items.len(), 2);
        let Block::Paragraph(first) = &items[0][0] else {
            panic!("item text")
        };
        assert_eq!(styled(first), [("one ", "plain"), ("bold", "bold")]);
        let Block::List {
            start: Some(1),
            items: inner,
        } = &items[1][1]
        else {
            panic!("a nested numbered list, got {:?}", items[1])
        };
        assert_eq!(inner.len(), 2);
        assert_eq!(items[1][0], Block::Paragraph(plain("two")));
        let Block::List {
            start: Some(3),
            items: numbered,
        } = &doc.blocks[1]
        else {
            panic!("a numbered list from 3, got {:?}", doc.blocks[1])
        };
        assert_eq!(numbered[1], vec![Block::Paragraph(plain("four"))]);
    }

    #[test]
    fn fenced_code_keeps_its_text() {
        let doc = parse("Run:\n\n```sh\ncargo test\n  --all\n```\nafter");
        assert_eq!(doc.blocks[1], Block::Code("cargo test\n  --all".into()));
        assert_eq!(paragraph(&doc, 2).text, "after");
    }

    #[test]
    fn links_keep_where_they_go() {
        let doc = parse("see [the docs](https://example.com/a) now");
        let text = paragraph(&doc, 0);
        assert_eq!(
            styled(text),
            [("see ", "plain"), ("the docs", "link"), (" now", "plain")]
        );
        assert_eq!(
            text.spans[1].style.link.as_deref(),
            Some("https://example.com/a")
        );
        assert!(opens("https://example.com"));
        assert!(opens("HTTP://example.com"));
        assert!(!opens("file:///etc/passwd"));
        assert!(!opens("javascript:alert(1)"));
    }

    #[test]
    fn bare_urls_are_links() {
        let doc = parse(
            "- https://github.com/o/r/pull/1761 (fix(x): y)\n- see https://a.com/b_c_d. Then (https://e.com/f) and `https://no.com` and [t](https://g.com) end",
        );
        let Block::List { items, .. } = &doc.blocks[0] else {
            panic!("a list: {:?}", doc.blocks[0]);
        };
        let Block::Paragraph(first) = &items[0][0] else {
            panic!("item text")
        };
        assert_eq!(
            styled(first),
            [
                ("https://github.com/o/r/pull/1761", "link"),
                (" (fix(x): y)", "plain")
            ]
        );
        assert_eq!(
            first.spans[0].style.link.as_deref(),
            Some("https://github.com/o/r/pull/1761")
        );
        let Block::Paragraph(second) = &items[1][0] else {
            panic!("item text")
        };
        assert_eq!(
            styled(second),
            [
                ("see ", "plain"),
                ("https://a.com/b_c_d", "link"),
                (". Then (", "plain"),
                ("https://e.com/f", "link"),
                (") and ", "plain"),
                ("https://no.com", "code"),
                (" and ", "plain"),
                ("t", "link"),
                (" end", "plain"),
            ]
        );
        assert_eq!(
            second.spans[1].style.link.as_deref(),
            Some("https://a.com/b_c_d")
        );
        assert_eq!(
            second.spans[3].style.link.as_deref(),
            Some("https://e.com/f")
        );
    }

    #[test]
    fn other_markdown_reads_as_plain_text() {
        let doc = parse("> quoted\n\n---\n\n<b>html</b>\n\n![alt](x.png)");
        let texts: Vec<String> = doc
            .blocks
            .iter()
            .map(|b| match b {
                Block::Paragraph(t) => t.text.clone(),
                other => panic!("plain text, got {other:?}"),
            })
            .collect();
        assert_eq!(texts, ["quoted", "---", "<b>html</b>", "alt"]);
    }

    #[test]
    fn mentions_are_marked_outside_code_and_links() {
        let names = ["Forge".to_string()];
        let doc = parse("ask **@Forge** or @forge, not `@Forge` or @nobody");
        let text = paragraph(&doc, 0);
        let spans = with_mentions(text, &names);
        let tagged: Vec<(&str, &str)> = spans
            .iter()
            .map(|s| (&text.text[s.range.clone()], tag(&s.style)))
            .collect();
        assert_eq!(
            tagged,
            [
                ("ask ", "plain"),
                ("@Forge", "mention"),
                (" or ", "plain"),
                ("@forge", "mention"),
                (", not ", "plain"),
                ("@Forge", "code"),
                (" or @nobody", "plain"),
            ]
        );
        assert!(spans[1].style.bold, "a mention keeps its emphasis");
    }

    #[test]
    fn known_mentions_are_found() {
        let names = ["Forge".to_string()];
        let body = "@forge read a.txt, not @nobody or me@forge";
        assert_eq!(mention_spans(body, &names), vec![0..6_usize]);
    }

    fn table(doc: &Doc, ix: usize) -> (&[Align], &[Text], &[Vec<Text>]) {
        match &doc.blocks[ix] {
            Block::Table { aligns, head, rows } => (aligns, head, rows),
            other => panic!("a table, got {other:?}"),
        }
    }

    fn words(cells: &[Text]) -> Vec<&str> {
        cells.iter().map(|c| c.text.as_str()).collect()
    }

    #[test]
    fn tables_hold_a_header_and_rows() {
        let doc = parse(
            "Open MRs:\n\n| MR | Author | Status |\n|---|---|---|\n| !12 | sam | open |\n| !13 | kim | merged |\n\nafter",
        );
        assert_eq!(doc.blocks.len(), 3);
        assert_eq!(paragraph(&doc, 0).text, "Open MRs:");
        let (aligns, head, rows) = table(&doc, 1);
        assert_eq!(aligns, [Align::None; 3]);
        assert_eq!(words(head), ["MR", "Author", "Status"]);
        assert_eq!(rows.len(), 2);
        assert_eq!(words(&rows[0]), ["!12", "sam", "open"]);
        assert_eq!(words(&rows[1]), ["!13", "kim", "merged"]);
        assert_eq!(paragraph(&doc, 2).text, "after");
    }

    #[test]
    fn table_cells_keep_inline_styles() {
        let doc = parse(
            "| File | Note |\n|---|---|\n| `a.rs` | see [docs](https://example.com) **now** |",
        );
        let (_, _, rows) = table(&doc, 0);
        assert_eq!(styled(&rows[0][0]), [("a.rs", "code")]);
        assert_eq!(
            styled(&rows[0][1]),
            [
                ("see ", "plain"),
                ("docs", "link"),
                (" ", "plain"),
                ("now", "bold")
            ]
        );
        assert_eq!(
            rows[0][1].spans[1].style.link.as_deref(),
            Some("https://example.com")
        );
    }

    #[test]
    fn short_table_rows_are_padded() {
        let doc = parse("| a | b | c |\n|---|---|---|\n| 1 |\n| 1 | 2 | 3 | 4 |");
        let (_, head, rows) = table(&doc, 0);
        assert_eq!(head.len(), 3);
        assert_eq!(words(&rows[0]), ["1", "", ""]);
        assert_eq!(words(&rows[1]), ["1", "2", "3"]);
    }

    #[test]
    fn table_columns_keep_their_alignment() {
        let doc = parse("| a | b | c | d |\n|:--|:-:|--:|---|\n| 1 | 2 | 3 | 4 |");
        let (aligns, _, _) = table(&doc, 0);
        assert_eq!(
            aligns,
            [Align::Left, Align::Center, Align::Right, Align::None]
        );
    }

    fn plain(text: &str) -> Text {
        Text {
            text: text.into(),
            spans: vec![Span {
                range: 0..text.len(),
                style: Style::default(),
            }],
        }
    }
}
