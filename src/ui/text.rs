//! Shaping and drawing text.

// Rust guideline compliant 2026-10-07

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use vello::kurbo::{Affine, Line, Stroke};
use vello::peniko::{Color, Fill};
use vello::{Glyph, Scene};
use vivid_sdk::vector_renderer::parley::{
    self, Alignment, AlignmentOptions, FontContext, FontFamily, FontStyle, FontWeight,
    GenericFamily, LayoutContext, LineHeight, OverflowWrap, PositionedLayoutItem, StyleProperty,
};

/// Most shaped lines kept. A full window shows about a hundred; the rest covers scrolling. The
/// whole cache is dropped at the limit, which costs one slower frame.
const MAX_CACHED_LINES: usize = 2_000;

/// A color, as text and shapes use it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Ink(pub [u8; 4]);

impl Ink {
    /// An opaque color.
    #[must_use]
    pub const fn rgb(red: u8, green: u8, blue: u8) -> Self {
        Self([red, green, blue, 0xff])
    }

    /// The same color, partly transparent.
    #[must_use]
    pub const fn faded(self, alpha: u8) -> Self {
        let [red, green, blue, _] = self.0;
        Self([red, green, blue, alpha])
    }
}

impl From<Ink> for Color {
    fn from(ink: Ink) -> Self {
        let [red, green, blue, alpha] = ink.0;
        Self::from_rgba8(red, green, blue, alpha)
    }
}

/// How a run of text looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// Size in logical pixels.
    pub size: f32,
    /// Whether it is heavier than body text.
    pub strong: bool,
    /// Whether it is slanted.
    pub slanted: bool,
    /// Whether every character is equally wide.
    pub mono: bool,
    /// Its color.
    pub ink: Ink,
}

impl Style {
    /// Ordinary interface text.
    #[must_use]
    pub const fn plain(size: f32, ink: Ink) -> Self {
        Self {
            size,
            strong: false,
            slanted: false,
            mono: false,
            ink,
        }
    }

    /// The same, heavier.
    #[must_use]
    pub const fn strong(self) -> Self {
        Self {
            strong: true,
            ..self
        }
    }

    /// The same, equally spaced.
    #[must_use]
    pub const fn mono(self) -> Self {
        Self { mono: true, ..self }
    }
}

/// A difference from the surrounding style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// The bytes it covers.
    pub range: Range<usize>,
    /// What is different.
    pub change: Change,
}

/// What a [`Span`] changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Heavier.
    Strong,
    /// Slanted.
    Slanted,
    /// Equally spaced.
    Mono,
    /// Crossed out.
    Struck,
    /// Another color.
    Ink(Ink),
}

/// Text ready to draw.
pub type Shaped = parley::Layout<Ink>;

/// Fonts and shaping caches for the interface.
pub struct Text {
    fonts: FontContext,
    layouts: LayoutContext<Ink>,
    lines: HashMap<LineKey, Rc<Shaped>>,
}

impl std::fmt::Debug for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Text")
            .field("cached_lines", &self.lines.len())
            .finish_non_exhaustive()
    }
}

#[derive(PartialEq, Eq, Hash)]
struct LineKey {
    text: String,
    size: u32,
    strong: bool,
    slanted: bool,
    mono: bool,
    ink: Ink,
    width: u64,
}

impl Default for Text {
    fn default() -> Self {
        Self::new()
    }
}

impl Text {
    /// Load the system's fonts.
    #[must_use]
    pub fn new() -> Self {
        Self {
            fonts: FontContext::new(),
            layouts: LayoutContext::new(),
            lines: HashMap::new(),
        }
    }

    /// Shape one line, shortened with an ellipsis to fit `width`.
    pub fn line(&mut self, text: &str, style: Style, width: f64) -> Rc<Shaped> {
        let key = LineKey {
            text: text.to_owned(),
            size: style.size.to_bits(),
            strong: style.strong,
            slanted: style.slanted,
            mono: style.mono,
            ink: style.ink,
            width: width.to_bits(),
        };
        if let Some(shaped) = self.lines.get(&key) {
            return Rc::clone(shaped);
        }
        let mut shaped = self.shape(text, &[], style, None);
        if f64::from(shaped.full_width()) > width {
            shaped = self.shorten(text, style, width);
        }
        if self.lines.len() >= MAX_CACHED_LINES {
            self.lines.clear();
        }
        let shaped = Rc::new(shaped);
        self.lines.insert(key, Rc::clone(&shaped));
        shaped
    }

    /// The longest beginning of `text` that fits with an ellipsis.
    fn shorten(&mut self, text: &str, style: Style, width: f64) -> Shaped {
        let ends = text
            .char_indices()
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let (mut fits, mut too_long) = (0, ends.len());
        while fits + 1 < too_long {
            let middle = usize::midpoint(fits, too_long);
            let candidate = format!("{}…", text[..ends[middle]].trim_end());
            if f64::from(self.shape(&candidate, &[], style, None).full_width()) <= width {
                fits = middle;
            } else {
                too_long = middle;
            }
        }
        let end = ends.get(fits).copied().unwrap_or(0);
        self.shape(&format!("{}…", text[..end].trim_end()), &[], style, None)
    }

    /// Shape a paragraph, wrapped at `width`.
    pub fn paragraph(&mut self, text: &str, spans: &[Span], style: Style, width: f64) -> Shaped {
        self.shape(text, spans, style, Some(width as f32))
    }

    /// The width of a line.
    pub fn measure(&mut self, text: &str, style: Style) -> f64 {
        f64::from(self.line(text, style, f64::INFINITY).full_width())
    }

    /// The parts an editor needs to shape its own text.
    pub fn editing(&mut self) -> (&mut FontContext, &mut LayoutContext<Ink>) {
        (&mut self.fonts, &mut self.layouts)
    }

    fn shape(&mut self, text: &str, spans: &[Span], style: Style, width: Option<f32>) -> Shaped {
        // Quantized positions keep text sharp on displays without extra density.
        let mut builder = self
            .layouts
            .ranged_builder(&mut self.fonts, text, 1.0, true);
        for property in properties(style) {
            builder.push_default(property);
        }
        for span in spans {
            let property = match span.change {
                Change::Strong => StyleProperty::FontWeight(FontWeight::SEMI_BOLD),
                Change::Slanted => StyleProperty::FontStyle(FontStyle::Italic),
                Change::Mono => StyleProperty::FontFamily(family(true)),
                Change::Struck => StyleProperty::Strikethrough(true),
                Change::Ink(ink) => StyleProperty::Brush(ink),
            };
            builder.push(property, span.range.clone());
        }
        let mut shaped = builder.build(text);
        shaped.break_all_lines(width);
        shaped.align(Alignment::Start, AlignmentOptions::default());
        shaped
    }
}

/// The complete set of properties behind a [`Style`].
#[must_use]
pub fn properties(style: Style) -> [StyleProperty<'static, Ink>; 7] {
    [
        StyleProperty::FontFamily(family(style.mono)),
        // Equally spaced letters look larger than proportional ones of the same size.
        StyleProperty::FontSize(if style.mono {
            style.size * 0.93
        } else {
            style.size
        }),
        StyleProperty::FontWeight(if style.strong {
            FontWeight::SEMI_BOLD
        } else {
            FontWeight::NORMAL
        }),
        StyleProperty::FontStyle(if style.slanted {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        }),
        StyleProperty::LineHeight(LineHeight::Absolute((style.size * 1.45).round())),
        StyleProperty::Brush(style.ink),
        // Paths and hashes have no spaces to wrap at.
        StyleProperty::OverflowWrap(OverflowWrap::Anywhere),
    ]
}

fn family(mono: bool) -> FontFamily<'static> {
    if mono {
        // The generic names do not lead to an equally spaced font on every macOS version.
        FontFamily::Source("'SF Mono', Menlo, ui-monospace, monospace".into())
    } else {
        GenericFamily::SystemUi.into()
    }
}

/// Draw shaped text with its top left corner at `(x, y)`.
pub fn draw(scene: &mut Scene, shaped: &Shaped, x: f64, y: f64) {
    let transform = Affine::translate((x, y));
    for line in shaped.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(positioned) = item else {
                continue;
            };
            let run = positioned.run();
            let style = positioned.style();
            let baseline = positioned.baseline();
            let mut pen = positioned.offset();
            let slant = run
                .synthesis()
                .skew()
                .map(|degrees| Affine::skew(f64::from(degrees.to_radians().tan()), 0.0));
            scene
                .draw_glyphs(run.font())
                .brush(Color::from(style.brush))
                .hint(false)
                .transform(transform)
                .glyph_transform(slant)
                .font_size(run.font_size())
                .normalized_coords(bytemuck::cast_slice(run.normalized_coords()))
                .draw(
                    Fill::NonZero,
                    positioned.glyphs().map(|glyph| {
                        let placed = Glyph {
                            id: glyph.id,
                            x: pen + glyph.x,
                            y: baseline - glyph.y,
                        };
                        pen += glyph.advance;
                        placed
                    }),
                );
            if style.strikethrough.is_some() {
                let metrics = run.font_metrics();
                let height = f64::from(baseline - metrics.strikethrough_offset);
                let begin = f64::from(positioned.offset());
                let end = begin + f64::from(positioned.advance());
                scene.stroke(
                    &Stroke::new(f64::from(metrics.strikethrough_size).max(1.0)),
                    transform,
                    Color::from(style.brush),
                    None,
                    &Line::new((begin, height), (end, height)),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STYLE: Style = Style::plain(13.0, Ink::rgb(0, 0, 0));

    #[test]
    fn a_long_line_is_shortened_to_fit() {
        let mut text = Text::new();
        let long = "review/feature-branch-with-a-long-name 🎉 日本語";
        let full = text.measure(long, STYLE);
        for width in [20.0, 80.0, 200.0, full - 1.0] {
            let shaped = text.line(long, STYLE, width);
            assert!(f64::from(shaped.full_width()) <= width, "{width}");
            assert_eq!(shaped.lines().count(), 1);
        }
        assert!((f64::from(text.line(long, STYLE, full).full_width()) - full).abs() < 0.01);
        // Too narrow for anything still yields something drawable.
        text.line(long, STYLE, 1.0);
    }

    #[test]
    fn a_word_without_spaces_wraps() {
        let mut text = Text::new();
        let shaped = text.paragraph(&"a1b2".repeat(100), &[], STYLE, 200.0);
        assert!(shaped.lines().count() > 5);
        assert!(f64::from(shaped.width()) <= 201.0);
    }

    #[test]
    fn equally_spaced_text_lines_up() {
        let mut text = Text::new();
        let widths = ["iiii", "WWWW", "────"].map(|value| text.measure(value, STYLE.mono()));
        assert!((widths[0] - widths[1]).abs() < 0.01, "{widths:?}");
        assert!((widths[0] - widths[2]).abs() < 0.01, "{widths:?}");
    }

    #[test]
    fn the_line_cache_stays_bounded() {
        let mut text = Text::new();
        for number in 0..MAX_CACHED_LINES + 10 {
            text.line(&number.to_string(), STYLE, 100.0);
        }
        assert!(text.lines.len() <= MAX_CACHED_LINES);
    }
}
