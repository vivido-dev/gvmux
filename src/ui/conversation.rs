//! The scrolling part of a chat.
//!
//! The position is kept as an entry and an offset into it rather than as a distance from the top.
//! New output, older messages and changed heights therefore never move what is being read, and
//! only entries near the window have to be laid out.

// Rust guideline compliant 2026-10-07

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use vello::kurbo::{Point, Rect, Vec2};

use super::Action;
use super::markdown::{self, Block};
use super::paint::{Emphasis, Icon, Painter, RADIUS, SMALL, TEXT};
use super::text::{self, Change, Ink, Shaped, Span, Style};
use super::theme::Theme;
use crate::chat::{Body, Item, Outcome, Tool};

/// Widest a line of prose gets. Longer lines are hard to follow.
pub const MAX_WIDTH: f64 = 760.0;
/// Space between a conversation and the edges of its area.
pub const MARGIN: f64 = 24.0;
/// Text size of messages.
const BODY: f32 = 14.0;
/// Space between two messages.
const GAP: f64 = 18.0;
/// Space between two tool uses, which read as a list.
const TOOL_GAP: f64 = 4.0;
/// Height of a folded tool use.
const TOOL_HEIGHT: f64 = 28.0;
/// Indentation of one list level.
const INDENT: f64 = 22.0;
/// Padding inside a card.
const PADDING: f64 = 12.0;
/// Space above the first message, with room for the button that loads more.
const TOP: f64 = 52.0;
/// Most entries kept laid out. A window shows a few dozen; the rest makes scrolling back cheap.
const MAX_LAID: usize = 300;

/// Where the view is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Anchor {
    /// At the end, following new output.
    End,
    /// `offset` pixels below the top of an entry.
    Item { id: u64, offset: f64 },
}

/// The scroll position, unfolded entries and layouts of one conversation.
#[derive(Debug)]
pub struct Conversation {
    anchor: Anchor,
    /// Scrolling not applied yet, because applying it needs the layout.
    pending: f64,
    /// The first entry in view when last drawn, and how far it was scrolled.
    first: Option<(u64, f64)>,
    unfolded: HashSet<u64>,
    laid: HashMap<u64, Laid>,
}

impl Default for Conversation {
    fn default() -> Self {
        Self {
            anchor: Anchor::End,
            pending: 0.0,
            first: None,
            unfolded: HashSet::new(),
            laid: HashMap::new(),
        }
    }
}

/// An entry ready to draw, relative to its own top left corner.
struct Laid {
    item: Arc<Item>,
    width: f64,
    theme: Theme,
    unfolded: bool,
    height: f64,
    parts: Vec<Part>,
}

impl std::fmt::Debug for Laid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Laid")
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

enum Part {
    /// A filled area.
    Fill { area: Rect, radius: f64, ink: Ink },
    /// Text at a position.
    Text { shaped: Box<Shaped>, at: Point },
    /// An icon.
    Icon { icon: Icon, at: Point, ink: Ink },
    /// Preformatted text that can be copied on its own.
    Copyable { area: Rect, text: String },
    /// The line that folds and unfolds the entry.
    Fold(Rect),
}

impl Conversation {
    /// Scroll by a distance; positive values move towards the end.
    pub fn scroll(&mut self, distance: f64) {
        self.pending += distance;
    }

    /// Go to the end and follow new output.
    pub fn follow(&mut self) {
        self.anchor = Anchor::End;
        self.pending = 0.0;
    }

    /// Whether the end is in view.
    #[must_use]
    pub fn follows(&self) -> bool {
        self.anchor == Anchor::End
    }

    /// Show or hide an entry's details.
    pub fn fold(&mut self, id: u64) {
        if !self.unfolded.remove(&id) {
            self.unfolded.insert(id);
            // Following the end would push the entry's own first line out of view.
            if let (Anchor::End, Some((id, offset))) = (self.anchor, self.first) {
                self.anchor = Anchor::Item { id, offset };
            }
        }
    }

    /// Draw the entries in `area`.
    pub fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        area: Rect,
        items: &[Arc<Item>],
        earlier: bool,
    ) {
        if items.is_empty() {
            painter.centered(
                "Nothing has been said yet.",
                Style::plain(BODY, painter.theme.muted),
                area.inset(-MARGIN),
                area.center().y - 10.0,
            );
            return;
        }
        let width = (area.width() - 2.0 * MARGIN).clamp(1.0, MAX_WIDTH);
        let left = area.x0 + (area.width() - width) / 2.0;
        let (mut index, mut top) = self.place(painter, items, area.height(), width);
        self.first = Some((items[index].id, -top));

        painter.clip(area);
        if index == 0 && earlier {
            let label = "Load earlier messages";
            let button = painter.button_width(label);
            painter.button(
                label,
                Emphasis::Plain,
                area.center().x - button / 2.0,
                area.y0 + top - 40.0,
                Action::EarlierMessages,
            );
        }
        while top < area.height() && index < items.len() {
            let item = &items[index];
            self.lay_out(painter, item, width);
            let laid = &self.laid[&item.id];
            laid.paint(painter, Vec2::new(left, area.y0 + top), width);
            top += laid.height;
            index += 1;
            if index < items.len() {
                top += gap(&items[index - 1], &items[index]);
            }
        }
        if !self.follows() {
            let label = "Jump to latest";
            let button = painter.button_width(label);
            painter.button(
                label,
                Emphasis::Main,
                area.center().x - button / 2.0,
                area.y1 - 38.0,
                Action::LatestMessages,
            );
        }
        painter.unclip();
        if self.laid.len() > MAX_LAID {
            // Whatever is needed again is laid out again.
            self.laid.clear();
        }
    }

    /// Decide which entry is first in view and where its top is, applying pending scrolling.
    fn place(
        &mut self,
        painter: &mut Painter<'_>,
        items: &[Arc<Item>],
        height: f64,
        width: f64,
    ) -> (usize, f64) {
        let moved = std::mem::take(&mut self.pending);
        let anchored = match self.anchor {
            Anchor::End => None,
            Anchor::Item { id, offset } => items
                .iter()
                .position(|item| item.id == id)
                .map(|index| (index, -offset)),
        };
        let (mut index, mut top) = match anchored {
            Some(place) => place,
            // The entry is gone when the agent rewound, and then the end is what is new.
            None => self.end(painter, items, height, width),
        };
        if anchored.is_none() && moved >= 0.0 {
            self.anchor = Anchor::End;
            return (index, top);
        }
        top -= moved;
        // Find the entry that crosses the top edge now.
        while top > 0.0 && index > 0 {
            top -= gap(&items[index - 1], &items[index]);
            index -= 1;
            top -= self.lay_out(painter, &items[index], width);
        }
        if index == 0 {
            top = top.min(TOP);
        }
        while index + 1 < items.len() {
            let space =
                self.lay_out(painter, &items[index], width) + gap(&items[index], &items[index + 1]);
            if top + space > 0.0 {
                break;
            }
            top += space;
            index += 1;
        }
        // Reaching the end means following it from here on.
        let mut bottom = top;
        for (place, item) in items.iter().enumerate().skip(index) {
            let below = items.get(place + 1).map_or(MARGIN, |next| gap(item, next));
            bottom += self.lay_out(painter, item, width) + below;
            if bottom > height {
                break;
            }
        }
        if bottom <= height && moved >= 0.0 {
            self.anchor = Anchor::End;
            return self.end(painter, items, height, width);
        }
        self.anchor = Anchor::Item {
            id: items[index].id,
            offset: -top,
        };
        (index, top)
    }

    /// The first visible entry and its top when the end is in view.
    fn end(
        &mut self,
        painter: &mut Painter<'_>,
        items: &[Arc<Item>],
        height: f64,
        width: f64,
    ) -> (usize, f64) {
        let mut index = items.len() - 1;
        let mut top = height - MARGIN - self.lay_out(painter, &items[index], width);
        while top > 0.0 && index > 0 {
            top -= gap(&items[index - 1], &items[index]);
            index -= 1;
            top -= self.lay_out(painter, &items[index], width);
        }
        // A short conversation starts at the top instead of hanging from the bottom.
        if index == 0 {
            top = top.min(TOP);
        }
        (index, top)
    }

    /// Lay out an entry unless that has been done, returning its height.
    fn lay_out(&mut self, painter: &mut Painter<'_>, item: &Arc<Item>, width: f64) -> f64 {
        let unfolded = self.unfolded.contains(&item.id);
        if let Some(laid) = self.laid.get(&item.id)
            && Arc::ptr_eq(&laid.item, item)
            && (laid.width - width).abs() < 0.5
            && laid.theme == painter.theme
            && laid.unfolded == unfolded
        {
            return laid.height;
        }
        let mut builder = Builder {
            painter,
            parts: Vec::new(),
            y: 0.0,
        };
        match &item.body {
            Body::User(text) => builder.user(text, width),
            Body::Agent(text) => builder.agent(text, width),
            Body::Tool(tool) => builder.tool(tool, unfolded, width),
            Body::Notice(text) => builder.notice(text, width),
        }
        let laid = Laid {
            item: Arc::clone(item),
            width,
            unfolded,
            height: builder.y,
            parts: builder.parts,
            theme: painter.theme,
        };
        let height = laid.height;
        self.laid.insert(item.id, laid);
        height
    }
}

fn gap(before: &Item, after: &Item) -> f64 {
    if matches!((&before.body, &after.body), (Body::Tool(_), Body::Tool(_))) {
        TOOL_GAP
    } else {
        GAP
    }
}

impl Laid {
    fn paint(&self, painter: &mut Painter<'_>, origin: Vec2, width: f64) {
        for part in &self.parts {
            match part {
                Part::Fill { area, radius, ink } => painter.fill(*area + origin, *radius, *ink),
                Part::Text { shaped, at } => {
                    text::draw(painter.scene, shaped, at.x + origin.x, at.y + origin.y);
                }
                Part::Icon { icon, at, ink } => painter.icon(*icon, *at + origin, *ink),
                Part::Copyable { area, text } => {
                    let area = *area + origin;
                    if painter.hovers(area) {
                        copy_button(painter, area, text);
                    }
                }
                Part::Fold(area) => {
                    let area = *area + origin;
                    if painter.hovers(area) {
                        painter.outline(area, RADIUS, 1.0, painter.theme.border);
                    }
                    painter.hit(area, Action::Fold(self.item.id));
                }
            }
        }
        let (Body::User(text) | Body::Agent(text)) = &self.item.body else {
            return;
        };
        // Beside the message where there is room, so that it never covers the text.
        let row = Rect::from_origin_size(origin.to_point(), (width, self.height));
        if painter.hovers(row.inflate(MARGIN, 0.0)) {
            let center = Point::new(row.x1 + MARGIN / 2.0, row.y0 + 12.0);
            painter.icon_button(
                Icon::Copy,
                center,
                painter.theme.muted,
                Action::Copy(text.clone()),
            );
        }
    }
}

fn copy_button(painter: &mut Painter<'_>, area: Rect, text: &str) {
    let center = Point::new(area.x1 - 17.0, area.y0 + 17.0);
    let ground = Rect::from_center_size(center, (26.0, 26.0));
    painter.fill(ground, RADIUS, painter.theme.raised);
    painter.icon_button(
        Icon::Copy,
        center,
        painter.theme.muted,
        Action::Copy(text.to_owned()),
    );
}

struct Builder<'b, 'a> {
    painter: &'b mut Painter<'a>,
    parts: Vec<Part>,
    y: f64,
}

impl Builder<'_, '_> {
    /// Add wrapped text at the current height, returning its size.
    fn text(
        &mut self,
        value: &str,
        spans: &[Span],
        style: Style,
        x: f64,
        width: f64,
    ) -> (f64, f64) {
        let shaped = self
            .painter
            .text
            .paragraph(value, spans, style, width.max(1.0));
        let size = (f64::from(shaped.width()), f64::from(shaped.height()));
        self.parts.push(Part::Text {
            shaped: Box::new(shaped),
            at: Point::new(x, self.y),
        });
        self.y += size.1;
        size
    }

    fn user(&mut self, value: &str, width: f64) {
        let theme = self.painter.theme;
        let style = Style::plain(BODY, theme.text);
        let limit = (width * 0.85 - 2.0 * PADDING).max(1.0);
        self.y = PADDING - 2.0;
        let (used, _) = self.text(value, &[], style, 0.0, limit);
        self.y += PADDING - 2.0;
        // Only now is it known how wide the card has to be.
        let left = width - used - 2.0 * PADDING;
        if let Some(Part::Text { at, .. }) = self.parts.last_mut() {
            at.x = left + PADDING;
        }
        self.parts.insert(
            0,
            Part::Fill {
                area: Rect::new(left, 0.0, width, self.y),
                radius: 10.0,
                ink: theme.selected,
            },
        );
    }

    fn agent(&mut self, source: &str, width: f64) {
        let theme = self.painter.theme;
        for (index, block) in markdown::parse(source).into_iter().enumerate() {
            let space = match &block {
                _ if index == 0 => 0.0,
                Block::Text(passage) if passage.heading > 0 => 16.0,
                Block::Text(passage) if passage.marker.is_some() => 5.0,
                _ => 10.0,
            };
            self.y += space;
            match block {
                Block::Rule => {
                    self.parts.push(Part::Fill {
                        area: Rect::new(0.0, self.y + 4.0, width, self.y + 5.0),
                        radius: 0.0,
                        ink: theme.border,
                    });
                    self.y += 9.0;
                }
                Block::Code { text, depth } => {
                    self.code(&text, f64::from(depth) * INDENT, width);
                }
                Block::Text(mut passage) => {
                    let indent = f64::from(passage.depth) * INDENT
                        + if passage.quoted { PADDING } else { 0.0 };
                    let mut style = Style::plain(BODY, theme.text);
                    if passage.heading > 0 {
                        style.strong = true;
                        style.size = match passage.heading {
                            1 => BODY + 5.0,
                            2 => BODY + 3.0,
                            _ => BODY + 1.0,
                        };
                    }
                    if passage.quoted {
                        style.ink = theme.muted;
                    }
                    // Color tells code apart where a change of typeface alone is easy to miss.
                    let code = passage
                        .spans
                        .iter()
                        .filter(|span| span.change == Change::Mono)
                        .map(|span| Span {
                            range: span.range.clone(),
                            change: Change::Ink(theme.accent),
                        })
                        .collect::<Vec<_>>();
                    passage.spans.extend(code);
                    if let Some(marker) = &passage.marker {
                        let style = Style {
                            ink: theme.muted,
                            strong: false,
                            ..style
                        };
                        let shaped = self
                            .painter
                            .text
                            .paragraph(marker, &[], style, INDENT * 2.0);
                        let x = (indent - 7.0 - f64::from(shaped.width())).max(0.0);
                        self.parts.push(Part::Text {
                            shaped: Box::new(shaped),
                            at: Point::new(x, self.y),
                        });
                    }
                    let begin = self.y;
                    self.text(&passage.text, &passage.spans, style, indent, width - indent);
                    if passage.quoted {
                        let x = indent - PADDING;
                        self.parts.push(Part::Fill {
                            area: Rect::new(x, begin, x + 3.0, self.y),
                            radius: 1.5,
                            ink: theme.border,
                        });
                    }
                }
            }
        }
    }

    fn code(&mut self, value: &str, left: f64, width: f64) {
        let theme = self.painter.theme;
        let begin = self.y;
        let place = self.parts.len();
        self.y += PADDING - 2.0;
        self.text(
            value,
            &[],
            Style::plain(TEXT, theme.text).mono(),
            left + PADDING,
            width - left - 2.0 * PADDING,
        );
        self.y += PADDING - 2.0;
        let area = Rect::new(left, begin, width, self.y);
        self.parts.insert(
            place,
            Part::Fill {
                area,
                radius: RADIUS,
                ink: theme.raised,
            },
        );
        self.parts.push(Part::Copyable {
            area,
            text: value.to_owned(),
        });
    }

    fn tool(&mut self, tool: &Tool, unfolded: bool, width: f64) {
        let theme = self.painter.theme;
        let details = !tool.detail.is_empty() || !tool.output.is_empty();
        let row = Rect::new(0.0, 0.0, width, TOOL_HEIGHT);
        if details {
            self.parts.push(Part::Fold(row));
        }
        let middle = row.center().y;
        let (icon, ink) = match tool.outcome {
            Outcome::Finished => (Some(Icon::Check), theme.success),
            Outcome::Failed => (Some(Icon::Cross), theme.danger),
            Outcome::Pending => (None, theme.muted),
        };
        match icon {
            Some(icon) => self.parts.push(Part::Icon {
                icon,
                at: Point::new(12.0, middle),
                ink,
            }),
            None => self.parts.push(Part::Fill {
                area: Rect::from_center_size((12.0, middle), (5.0, 5.0)),
                radius: 2.5,
                ink,
            }),
        }
        let line = |builder: &mut Self, value: &str, style: Style, x: f64, room: f64| {
            let shaped = (*builder.painter.text.line(value, style, room.max(1.0))).clone();
            let used = f64::from(shaped.full_width());
            let y = middle - f64::from(shaped.height()) / 2.0;
            builder.parts.push(Part::Text {
                shaped: Box::new(shaped),
                at: Point::new(x, y),
            });
            used
        };
        let name = Style::plain(TEXT, theme.text).strong();
        let end = 26.0 + line(self, &tool.name, name, 26.0, width * 0.4) + 10.0;
        let summary = Style::plain(TEXT, theme.muted).mono();
        let room = width - end - 28.0;
        if !tool.summary.is_empty() && room > 20.0 {
            line(self, &tool.summary, summary, end, room);
        }
        self.y = TOOL_HEIGHT;
        if !details {
            return;
        }
        self.parts.push(Part::Icon {
            icon: if unfolded { Icon::Down } else { Icon::Right },
            at: Point::new(width - 14.0, middle),
            ink: theme.muted,
        });
        if !unfolded {
            return;
        }
        for text in [&tool.detail, &tool.output] {
            if !text.is_empty() {
                self.y += 4.0;
                self.code(&text.replace('\t', "    "), 26.0, width);
            }
        }
    }

    fn notice(&mut self, value: &str, width: f64) {
        let theme = self.painter.theme;
        let style = Style::plain(SMALL, theme.muted);
        let (used, height) = self.text(value, &[], style, 0.0, width * 0.7);
        let left = (width - used) / 2.0;
        if let Some(Part::Text { at, .. }) = self.parts.last_mut() {
            at.x = left;
        }
        for (from, to) in [(0.0, left - 12.0), (left + used + 12.0, width)] {
            if to > from {
                self.parts.push(Part::Fill {
                    area: Rect::new(from, height / 2.0, to, height / 2.0 + 1.0),
                    radius: 0.0,
                    ink: theme.border,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use vello::Scene;

    use super::*;
    use crate::ui::paint::Hit;
    use crate::ui::text::Text;

    const AREA: Rect = Rect::new(0.0, 0.0, 600.0, 400.0);

    fn said(id: u64) -> Arc<Item> {
        Arc::new(Item {
            id,
            body: Body::Agent(format!("Message {id}\n\nwith a second paragraph")),
        })
    }

    fn draw(view: &mut Conversation, text: &mut Text, items: &[Arc<Item>]) -> Vec<Hit> {
        let mut scene = Scene::new();
        let mut painter = Painter::new(&mut scene, text, Theme::DARK, None);
        view.paint(&mut painter, AREA, items, true);
        painter.finish()
    }

    #[test]
    fn reading_back_is_not_disturbed_by_either_end_growing() {
        let mut text = Text::new();
        let mut view = Conversation::default();
        let mut items = (100..160).map(said).collect::<Vec<_>>();
        draw(&mut view, &mut text, &items);
        assert!(view.follows());
        view.scroll(-1_000.0);
        draw(&mut view, &mut text, &items);
        let place = view.anchor;
        assert!(!view.follows());

        items.push(said(160));
        items.splice(0..0, (0..100).map(said));
        draw(&mut view, &mut text, &items);
        assert_eq!(view.anchor, place);

        view.scroll(100_000.0);
        draw(&mut view, &mut text, &items);
        assert!(view.follows(), "the end is reached and followed again");
    }

    #[test]
    fn scrolling_stops_at_the_beginning_and_offers_more_there() {
        let mut text = Text::new();
        let mut view = Conversation::default();
        let items = (0..60).map(said).collect::<Vec<_>>();
        view.scroll(-1_000_000.0);
        let hits = draw(&mut view, &mut text, &items);
        assert_eq!(
            view.anchor,
            Anchor::Item {
                id: 0,
                offset: -TOP
            }
        );
        assert!(
            hits.iter()
                .any(|hit| matches!(hit.action, Action::EarlierMessages))
        );
        // Only what is near the window was needed on the way there.
        view.scroll(10.0);
        draw(&mut view, &mut text, &items);
        assert_eq!(
            view.anchor,
            Anchor::Item {
                id: 0,
                offset: 10.0 - TOP
            }
        );
    }

    #[test]
    fn opening_lays_out_only_what_is_near_the_end() {
        let mut text = Text::new();
        let mut view = Conversation::default();
        let items = (0..5_000).map(said).collect::<Vec<_>>();
        draw(&mut view, &mut text, &items);
        assert!(view.laid.len() < 20, "{}", view.laid.len());
    }

    #[test]
    fn a_vanished_entry_leads_to_the_end() {
        let mut text = Text::new();
        let mut view = Conversation::default();
        let items = (0..60).map(said).collect::<Vec<_>>();
        view.scroll(-500.0);
        draw(&mut view, &mut text, &items);
        draw(&mut view, &mut text, &items[..3]);
        assert!(view.follows());
    }

    #[test]
    fn unfolding_shows_the_output_and_keeps_the_line_in_view() {
        let mut text = Text::new();
        let mut view = Conversation::default();
        let mut items = (0..20).map(said).collect::<Vec<_>>();
        items.push(Arc::new(Item {
            id: 99,
            body: Body::Tool(Tool {
                name: "Bash".into(),
                summary: "ls".into(),
                detail: String::new(),
                output: "line\n".repeat(200),
                outcome: Outcome::Finished,
            }),
        }));
        let row = |hits: &[Hit]| {
            hits.iter()
                .find(|hit| matches!(hit.action, Action::Fold(99)))
                .map(|hit| hit.area.y0)
        };
        let before = row(&draw(&mut view, &mut text, &items)).unwrap();
        view.fold(99);
        let after = row(&draw(&mut view, &mut text, &items)).unwrap();
        assert!((before - after).abs() < 1.0, "{before} {after}");
        assert!(view.laid[&99].height > 1_000.0);
    }
}
