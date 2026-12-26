//! Drawing primitives, and the areas that react to the pointer.

// Rust guideline compliant 2026-10-07

use std::f64::consts::FRAC_PI_4;

use vello::Scene;
use vello::kurbo::{
    Affine, Arc, BezPath, Circle, Line, Point, Rect, RoundedRect, Shape, Stroke, Vec2,
};
use vello::peniko::{Color, Fill};

use super::Action;
use super::text::{self, Ink, Style, Text};
use super::theme::Theme;

/// Text size of the interface.
pub const TEXT: f32 = 13.0;
/// Text size of supporting details.
pub const SMALL: f32 = 11.5;
/// Height of a button.
pub const BUTTON_HEIGHT: f64 = 26.0;
/// Corner rounding of rows, fields and buttons.
pub const RADIUS: f64 = 6.0;

/// An area that reacts to the pointer.
#[derive(Clone, Debug)]
pub struct Hit {
    /// Where.
    pub area: Rect,
    /// What pressing it does.
    pub action: Action,
}

/// A small picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    /// Something new.
    Plus,
    /// Dismiss or clear.
    Cross,
    /// Unfolded.
    Down,
    /// Folded.
    Right,
    /// The session list.
    Sidebar,
    /// Look again.
    Refresh,
    /// A conversation.
    Chat,
    /// Find.
    Search,
    /// Finished.
    Check,
    /// Copy.
    Copy,
    /// Light colors.
    Sun,
    /// Dark colors.
    Moon,
    /// The system's colors.
    Display,
}

/// How a button looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emphasis {
    /// The expected next step.
    Main,
    /// Any other step.
    Plain,
    /// Not possible now.
    Disabled,
}

/// Draws one frame and records what can be pressed in it.
pub struct Painter<'a> {
    /// The drawing.
    pub scene: &'a mut Scene,
    /// Fonts.
    pub text: &'a mut Text,
    /// Colors.
    pub theme: Theme,
    /// Where the pointer is, if it is over the window.
    pub pointer: Option<Point>,
    hits: Vec<Hit>,
    clips: Vec<Rect>,
}

impl std::fmt::Debug for Painter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Painter")
            .field("hits", &self.hits.len())
            .finish_non_exhaustive()
    }
}

impl<'a> Painter<'a> {
    /// Start a frame.
    pub fn new(
        scene: &'a mut Scene,
        text: &'a mut Text,
        theme: Theme,
        pointer: Option<Point>,
    ) -> Self {
        Self {
            scene,
            text,
            theme,
            pointer,
            hits: Vec::new(),
            clips: Vec::new(),
        }
    }

    /// Finish the frame, returning what can be pressed, topmost last.
    #[must_use]
    pub fn finish(self) -> Vec<Hit> {
        self.hits
    }

    /// Fill a rectangle.
    pub fn fill(&mut self, area: Rect, radius: f64, ink: Ink) {
        self.shape(&RoundedRect::from_rect(area, radius), ink);
    }

    /// Outline a rectangle, just inside its edge.
    pub fn outline(&mut self, area: Rect, radius: f64, width: f64, ink: Ink) {
        self.scene.stroke(
            &Stroke::new(width),
            Affine::IDENTITY,
            Color::from(ink),
            None,
            &RoundedRect::from_rect(area.inset(-width / 2.0), radius),
        );
    }

    fn shape(&mut self, shape: &impl Shape, ink: Ink) {
        self.scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            Color::from(ink),
            None,
            shape,
        );
    }

    /// Draw one line of text, centered vertically on `middle`, returning its width.
    pub fn label(&mut self, value: &str, style: Style, x: f64, middle: f64, width: f64) -> f64 {
        if value.is_empty() || width <= 0.0 {
            return 0.0;
        }
        let shaped = self.text.line(value, style, width);
        let y = middle - f64::from(shaped.height()) / 2.0;
        text::draw(self.scene, &shaped, x, y);
        f64::from(shaped.full_width())
    }

    /// Draw one line of text that ends at `right`, returning its width.
    pub fn label_right(
        &mut self,
        value: &str,
        style: Style,
        right: f64,
        middle: f64,
        width: f64,
    ) -> f64 {
        if value.is_empty() || width <= 0.0 {
            return 0.0;
        }
        let used = f64::from(self.text.line(value, style, width).full_width());
        self.label(value, style, right - used, middle, width)
    }

    /// Draw wrapped text, centered in `area` horizontally, returning its height.
    pub fn centered(&mut self, value: &str, style: Style, area: Rect, y: f64) -> f64 {
        let mut height = 0.0;
        for line in value.lines() {
            let shaped = self.text.paragraph(line, &[], style, area.width());
            // Each wrapped line stays aligned with the others, which reads better than a ragged
            // center for more than two lines.
            let x = area.x0 + ((area.width() - f64::from(shaped.width())) / 2.0).max(0.0);
            text::draw(self.scene, &shaped, x, y + height);
            height += f64::from(shaped.height());
        }
        height
    }

    /// Restrict drawing and pressing to `area` until [`Self::unclip`].
    pub fn clip(&mut self, area: Rect) {
        let area = self
            .clips
            .last()
            .map_or(area, |outer| area.intersect(*outer));
        self.scene
            .push_clip_layer(Fill::NonZero, Affine::IDENTITY, &area);
        self.clips.push(area);
    }

    /// End the innermost [`Self::clip`].
    pub fn unclip(&mut self) {
        if self.clips.pop().is_some() {
            self.scene.pop_layer();
        }
    }

    fn visible(&self, area: Rect) -> Rect {
        self.clips.last().map_or(area, |clip| area.intersect(*clip))
    }

    /// Whether the pointer is over the visible part of `area`.
    #[must_use]
    pub fn hovers(&self, area: Rect) -> bool {
        self.pointer
            .is_some_and(|pointer| self.visible(area).contains(pointer))
    }

    /// Make an area react to being pressed.
    pub fn hit(&mut self, area: Rect, action: Action) {
        let area = self.visible(area);
        if area.width() > 0.0 && area.height() > 0.0 {
            self.hits.push(Hit { area, action });
        }
    }

    /// How wide a button needs to be.
    pub fn button_width(&mut self, label: &str) -> f64 {
        (self
            .text
            .measure(label, Style::plain(TEXT, self.theme.text))
            + 24.0)
            .ceil()
    }

    /// Draw a button with its top left corner at `(x, y)`, returning its area.
    pub fn button(
        &mut self,
        label: &str,
        emphasis: Emphasis,
        x: f64,
        y: f64,
        action: Action,
    ) -> Rect {
        let width = self.button_width(label);
        let area = Rect::new(x, y, x + width, y + BUTTON_HEIGHT);
        let hovered = self.hovers(area);
        let (ground, ink) = match emphasis {
            Emphasis::Main if hovered => (self.theme.accent.faded(0xdd), self.theme.on_accent),
            Emphasis::Main => (self.theme.accent, self.theme.on_accent),
            Emphasis::Plain if hovered => (self.theme.hover, self.theme.text),
            Emphasis::Plain => (self.theme.raised, self.theme.text),
            Emphasis::Disabled => (self.theme.raised, self.theme.muted),
        };
        self.fill(area, RADIUS, ground);
        if emphasis != Emphasis::Main {
            self.outline(area, RADIUS, 1.0, self.theme.border);
        }
        let style = Style::plain(TEXT, ink);
        self.label(label, style, x + 12.0, area.center().y, width);
        if emphasis != Emphasis::Disabled {
            self.hit(area, action);
        }
        area
    }

    /// Draw a square button with only an icon, centered at `center`.
    pub fn icon_button(&mut self, icon: Icon, center: Point, ink: Ink, action: Action) {
        let area = Rect::from_center_size(center, (BUTTON_HEIGHT, BUTTON_HEIGHT));
        if self.hovers(area) {
            self.fill(area, RADIUS, self.theme.hover);
        }
        self.icon(icon, center, ink);
        self.hit(area, action);
    }

    /// Draw an icon about 12 pixels wide.
    pub fn icon(&mut self, icon: Icon, center: Point, ink: Ink) {
        let mut path = BezPath::new();
        let mut line = |points: &[(f64, f64)]| {
            for (index, point) in points.iter().enumerate() {
                if index == 0 {
                    path.move_to(*point);
                } else {
                    path.line_to(*point);
                }
            }
        };
        match icon {
            Icon::Plus => {
                line(&[(-5.0, 0.0), (5.0, 0.0)]);
                line(&[(0.0, -5.0), (0.0, 5.0)]);
            }
            Icon::Cross => {
                line(&[(-3.5, -3.5), (3.5, 3.5)]);
                line(&[(3.5, -3.5), (-3.5, 3.5)]);
            }
            Icon::Down => line(&[(-3.5, -1.75), (0.0, 1.75), (3.5, -1.75)]),
            Icon::Right => line(&[(-1.75, -3.5), (1.75, 0.0), (-1.75, 3.5)]),
            Icon::Check => line(&[(-4.0, 0.5), (-1.0, 3.5), (4.0, -3.0)]),
            Icon::Sidebar => {
                line(&[(-2.0, -5.0), (-2.0, 5.0)]);
                let frame = RoundedRect::new(-6.5, -5.0, 6.5, 5.0, 2.0);
                path.extend(frame.path_elements(0.1));
            }
            Icon::Copy => {
                path.extend(RoundedRect::new(-2.0, -2.0, 5.0, 5.0, 1.5).path_elements(0.1));
                path.move_to((-3.5, 2.0));
                path.line_to((-5.0, 2.0));
                path.line_to((-5.0, -5.0));
                path.line_to((2.0, -5.0));
                path.line_to((2.0, -3.5));
            }
            Icon::Search => {
                path.extend(Circle::new((-1.0, -1.0), 4.0).path_elements(0.1));
                path.move_to((2.0, 2.0));
                path.line_to((5.0, 5.0));
            }
            Icon::Chat => {
                path.move_to((-3.0, -5.0));
                path.line_to((3.0, -5.0));
                path.quad_to((6.0, -5.0), (6.0, -2.0));
                path.line_to((6.0, 0.0));
                path.quad_to((6.0, 3.0), (3.0, 3.0));
                path.line_to((-1.0, 3.0));
                path.line_to((-4.0, 5.5));
                path.line_to((-4.0, 2.8));
                path.quad_to((-6.0, 2.0), (-6.0, 0.0));
                path.line_to((-6.0, -2.0));
                path.quad_to((-6.0, -5.0), (-3.0, -5.0));
            }
            Icon::Refresh => {
                let arc = Arc::new((0.0, 0.0), (4.5, 4.5), -0.6, 5.0, 0.0);
                path.extend(arc.path_elements(0.1));
                path.move_to((4.6, -5.6));
                path.line_to((4.2, -2.2));
                path.line_to((0.9, -3.2));
            }
            Icon::Sun => {
                for ray in 0..8 {
                    let ray = Vec2::from_angle(f64::from(ray) * FRAC_PI_4);
                    path.move_to((ray * 4.6).to_point());
                    path.line_to((ray * 6.4).to_point());
                }
                path.extend(Circle::new((0.0, 0.0), 2.6).path_elements(0.1));
            }
            Icon::Moon => {
                // A circle and the bite taken out of it, which meet in the two tips.
                path.extend(Arc::new((0.0, 0.0), (5.2, 5.2), 0.088, 4.538, 0.0).path_elements(0.1));
                path.extend(
                    Arc::new((2.8, -2.8), (4.04, 4.04), 3.778, -2.845, 0.0).append_iter(0.1),
                );
                path.close_path();
            }
            Icon::Display => {
                path.extend(RoundedRect::new(-6.0, -5.0, 6.0, 2.5, 1.5).path_elements(0.1));
                path.move_to((0.0, 2.5));
                path.line_to((0.0, 5.0));
                path.move_to((-3.0, 5.0));
                path.line_to((3.0, 5.0));
            }
        }
        self.scene.stroke(
            &Stroke::new(1.4),
            Affine::translate(center.to_vec2()),
            Color::from(ink),
            None,
            &path,
        );
    }

    /// Draw an agent's status, told apart by shape as well as color.
    pub fn status(&mut self, status: crate::client::wire::AgentStatus, center: Point) {
        use crate::client::wire::AgentStatus;
        match status {
            AgentStatus::Blocked => {
                self.shape(&Circle::new(center, 6.0), self.theme.warning);
                let ink = self.theme.sidebar;
                self.fill(
                    Rect::from_center_size(center - Vec2::new(0.0, 1.2), (1.8, 4.6)),
                    0.9,
                    ink,
                );
                self.shape(&Circle::new(center + Vec2::new(0.0, 3.2), 1.0), ink);
            }
            AgentStatus::Done => self.icon(Icon::Check, center, self.theme.success),
            AgentStatus::Working => {
                let ink = self.theme.accent;
                self.scene.stroke(
                    &Stroke::new(1.8),
                    Affine::IDENTITY,
                    Color::from(ink),
                    None,
                    &Arc::new(center, (4.2, 4.2), 0.0, 4.4, 0.0),
                );
            }
            AgentStatus::Idle => {
                let ink = self.theme.muted;
                self.scene.stroke(
                    &Stroke::new(1.4),
                    Affine::IDENTITY,
                    Color::from(ink),
                    None,
                    &Circle::new(center, 3.2),
                );
            }
            AgentStatus::Unknown => {
                let ink = self.theme.muted;
                self.scene.stroke(
                    &Stroke::new(1.6),
                    Affine::IDENTITY,
                    Color::from(ink),
                    None,
                    &Line::new(center - Vec2::new(3.0, 0.0), center + Vec2::new(3.0, 0.0)),
                );
            }
        }
    }
}
