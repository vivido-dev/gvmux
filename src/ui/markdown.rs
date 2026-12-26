//! Turning an agent's Markdown into blocks to draw.

// Rust guideline compliant 2026-10-07

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use super::text::{Change, Span};

/// Deepest indentation drawn. Deeper content stays readable at this level.
const MAX_DEPTH: u8 = 6;

/// One block of content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// Flowing text.
    Text(Passage),
    /// Preformatted text.
    Code {
        /// The text, without a trailing line break.
        text: String,
        /// How far it is indented.
        depth: u8,
    },
    /// A dividing line.
    Rule,
}

/// Flowing text with its place in the document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Passage {
    /// The text.
    pub text: String,
    /// Styled parts of it.
    pub spans: Vec<Span>,
    /// Heading level from 1, or 0 for body text.
    pub heading: u8,
    /// How far it is indented.
    pub depth: u8,
    /// A bullet or number to hang in the indentation.
    pub marker: Option<String>,
    /// Whether it is quoted.
    pub quoted: bool,
}

/// Read a document. Anything unusual degrades to plain text rather than disappearing.
#[must_use]
pub fn parse(source: &str) -> Vec<Block> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut builder = Builder::default();
    for event in Parser::new_ext(source, options) {
        builder.event(event);
    }
    builder.finish()
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    passage: Passage,
    /// Where each open inline style began.
    open: Vec<(Change, usize)>,
    /// The next number of each enclosing list, or `None` for bullets.
    lists: Vec<Option<u64>>,
    marker: Option<String>,
    quotes: u8,
    heading: u8,
    code: Option<String>,
    table: Option<Vec<Vec<String>>>,
}

impl Builder {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(&tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                if let Some(code) = &mut self.code {
                    code.push_str(&text);
                } else {
                    self.passage.text.push_str(&text);
                }
            }
            Event::Code(code) => {
                let begin = self.passage.text.len();
                self.passage.text.push_str(&code);
                self.style(Change::Mono, begin);
            }
            // Agents write HTML to talk about HTML, so it is shown as it was written.
            Event::Html(html) | Event::InlineHtml(html) => self.passage.text.push_str(&html),
            Event::SoftBreak => self.passage.text.push(' '),
            Event::HardBreak => self.passage.text.push('\n'),
            Event::Rule => {
                self.flush();
                self.blocks.push(Block::Rule);
            }
            Event::TaskListMarker(done) => {
                self.marker = Some(if done { "☑" } else { "☐" }.to_owned());
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: &Tag<'_>) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.flush(),
            Tag::Heading { level, .. } => {
                self.flush();
                self.heading = *level as u8;
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quotes = self.quotes.saturating_add(1);
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                // The language is not used, but naming it here documents that it is dropped.
                let (CodeBlockKind::Fenced(_) | CodeBlockKind::Indented) = kind;
                self.code = Some(String::new());
            }
            Tag::List(first) => {
                self.flush();
                self.lists.push(*first);
            }
            Tag::Item => {
                self.flush();
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}.");
                        *number = number.saturating_add(1);
                        marker
                    }
                    _ => "•".to_owned(),
                });
            }
            Tag::Emphasis => self.begin(Change::Slanted),
            Tag::Strong => self.begin(Change::Strong),
            Tag::Strikethrough => self.begin(Change::Struck),
            Tag::Table(_) => {
                self.flush();
                self.table = Some(Vec::new());
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(rows) = &mut self.table {
                    rows.push(Vec::new());
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock | TagEnd::Item => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.heading = 0;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quotes = self.quotes.saturating_sub(1);
            }
            TagEnd::CodeBlock => {
                if let Some(code) = self.code.take() {
                    self.push_code(code.trim_end_matches('\n'));
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                if let Some((change, begin)) = self.open.pop() {
                    self.style(change, begin);
                }
            }
            TagEnd::TableCell => {
                let text = std::mem::take(&mut self.passage.text);
                self.passage.spans.clear();
                if let Some(row) = self.table.as_mut().and_then(|rows| rows.last_mut()) {
                    row.push(text.trim().to_owned());
                }
            }
            TagEnd::Table => {
                if let Some(rows) = self.table.take() {
                    self.push_code(&align(&rows));
                }
            }
            _ => {}
        }
    }

    fn begin(&mut self, change: Change) {
        self.open.push((change, self.passage.text.len()));
    }

    fn style(&mut self, change: Change, begin: usize) {
        let range = begin..self.passage.text.len();
        if !range.is_empty() {
            self.passage.spans.push(Span { range, change });
        }
    }

    fn depth(&self) -> u8 {
        u8::try_from(self.lists.len())
            .unwrap_or(MAX_DEPTH)
            .min(MAX_DEPTH)
    }

    fn push_code(&mut self, text: &str) {
        let depth = self.depth();
        self.blocks.push(Block::Code {
            // A tab has no width of its own once the text is shaped.
            text: text.replace('\t', "    "),
            depth,
        });
    }

    fn flush(&mut self) {
        let mut passage = std::mem::take(&mut self.passage);
        self.open.clear();
        let kept = passage.text.trim_end().len();
        passage.text.truncate(kept);
        passage.spans.retain_mut(|span| {
            span.range.end = span.range.end.min(kept);
            span.range.start < span.range.end
        });
        if passage.text.is_empty() {
            return;
        }
        passage.heading = self.heading;
        passage.depth = self.depth();
        passage.marker = self.marker.take();
        passage.quoted = self.quotes > 0;
        self.blocks.push(Block::Text(passage));
    }

    fn finish(mut self) -> Vec<Block> {
        if let Some(code) = self.code.take() {
            self.push_code(code.trim_end_matches('\n'));
        }
        self.flush();
        self.blocks
    }
}

/// Lay out a table as equally spaced text.
fn align(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths = (0..columns)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect::<Vec<_>>();
    let mut lines = Vec::with_capacity(rows.len() + 1);
    for (index, row) in rows.iter().enumerate() {
        let cells = widths
            .iter()
            .enumerate()
            .map(|(column, width)| {
                let cell = row.get(column).map_or("", String::as_str);
                format!("{cell:<width$}")
            })
            .collect::<Vec<_>>();
        lines.push(cells.join("  ").trim_end().to_owned());
        if index == 0 {
            let rule = widths
                .iter()
                .map(|width| "─".repeat(*width))
                .collect::<Vec<_>>();
            lines.push(rule.join("  "));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passages(source: &str) -> Vec<Passage> {
        parse(source)
            .into_iter()
            .filter_map(|block| match block {
                Block::Text(passage) => Some(passage),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn inline_styles_cover_exactly_their_text() {
        let passage = &passages("Run **`cargo test`** and *wait*, ~~not~~ now")[0];
        assert_eq!(passage.text, "Run cargo test and wait, not now");
        let styled = passage
            .spans
            .iter()
            .map(|span| (&passage.text[span.range.clone()], span.change))
            .collect::<Vec<_>>();
        assert_eq!(
            styled,
            [
                ("cargo test", Change::Mono),
                ("cargo test", Change::Strong),
                ("wait", Change::Slanted),
                ("not", Change::Struck)
            ]
        );
    }

    #[test]
    fn lists_keep_their_numbers_and_nesting() {
        let passages = passages("3. first\n4. second\n   - inner\n     more\n\n- [x] done");
        let shape = passages
            .iter()
            .map(|passage| {
                (
                    passage.marker.as_deref(),
                    passage.depth,
                    passage.text.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            shape,
            [
                (Some("3."), 1, "first"),
                (Some("4."), 1, "second"),
                (Some("•"), 2, "inner more"),
                (Some("☑"), 1, "done")
            ]
        );
    }

    #[test]
    fn code_is_kept_verbatim() {
        let blocks = parse("Before\n\n```rust\nfn main() {\n\tx();\n}\n```\n# Title");
        assert_eq!(
            blocks[1],
            Block::Code {
                text: "fn main() {\n    x();\n}".into(),
                depth: 0
            }
        );
        assert!(matches!(&blocks[2], Block::Text(passage) if passage.heading == 1));
        // A reply that is still being written has no closing fence yet.
        assert_eq!(
            parse("```\nhalf"),
            [Block::Code {
                text: "half".into(),
                depth: 0
            }]
        );
    }

    #[test]
    fn tables_line_up() {
        assert_eq!(
            parse("| Name | N |\n|---|---|\n| a | 10 |\n| longer | 2 |"),
            [Block::Code {
                text: "Name    N\n──────  ──\na       10\nlonger  2".into(),
                depth: 0
            }]
        );
    }

    #[test]
    fn html_and_links_stay_readable() {
        assert_eq!(
            passages("Use <b>bold</b> or [docs](https://example.com)")[0].text,
            "Use <b>bold</b> or docs"
        );
        assert!(passages("> quoted")[0].quoted);
        assert!(parse("").is_empty());
    }
}
