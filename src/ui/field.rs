//! A text field, from one line of a filter to a multi-line prompt.

// Rust guideline compliant 2026-10-07

use vello::Scene;
use vello::kurbo::{Affine, Rect};
use vello::peniko::{Color, Fill};
use vivid_sdk::vector_renderer::parley::{PlainEditor, PlainEditorDriver};
use winit::event::Ime;
use winit::keyboard::{Key, ModifiersState, NamedKey};

use super::text::{self, Ink, Style, Text};
use super::theme::Theme;

/// Caret thickness.
const CARET_WIDTH: f32 = 1.5;
/// Longest text accepted, in bytes. A prompt is sent as part of a plan, which `vvmux` limits to a
/// mebibyte; this leaves ample room for escaping.
const MAX_TEXT_BYTES: usize = 128 * 1024;
/// How many visible lines a multi-line field grows to before it scrolls.
const MAX_LINES: f64 = 8.0;

/// What a key did to a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reaction {
    /// The field used it.
    Used,
    /// The user is done with the text.
    Submit,
    /// The field has no use for it.
    Ignored,
}

/// Editable text.
pub struct Field {
    editor: PlainEditor<Ink>,
    style: Style,
    multiline: bool,
    /// How far the text is scrolled, so that the caret stays visible.
    scroll: (f64, f64),
}

// The content can be an unsent prompt, so debug output shows only its size.
impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Field")
            .field("bytes", &self.editor.raw_text().len())
            .field("multiline", &self.multiline)
            .finish_non_exhaustive()
    }
}

#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "the driver borrows the editor, and its methods by name are not general enough"
)]
impl Field {
    /// An empty field. Only a multi-line field accepts line breaks.
    #[must_use]
    pub fn new(size: f32, multiline: bool) -> Self {
        let mut field = Self {
            editor: PlainEditor::new(size),
            style: Style::plain(size, Ink::default()),
            multiline,
            scroll: (0.0, 0.0),
        };
        field.dress(Ink::default());
        field
    }

    fn dress(&mut self, ink: Ink) {
        self.style.ink = ink;
        for property in text::properties(self.style) {
            self.editor.edit_styles().insert(property);
        }
    }

    /// The text, without anything still being composed.
    #[must_use]
    pub fn text(&self) -> String {
        self.editor.text().to_string()
    }

    /// Whether there is no text.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.editor.raw_text().is_empty()
    }

    /// Replace the text and select it, ready to be overwritten.
    pub fn set_text(&mut self, text: &mut Text, value: &str) {
        self.editor.set_text(value);
        self.drive(text, |driver| driver.select_all());
    }

    /// Remove the text.
    pub fn clear(&mut self, text: &mut Text) {
        self.editor.set_text("");
        self.drive(text, |driver| driver.move_to_text_start());
        self.scroll = (0.0, 0.0);
    }

    /// Whether an input method is composing text.
    #[must_use]
    pub fn is_composing(&self) -> bool {
        self.editor.is_composing()
    }

    fn drive(&mut self, text: &mut Text, act: impl FnOnce(&mut PlainEditorDriver<'_, Ink>)) {
        let (fonts, layouts) = text.editing();
        act(&mut self.editor.driver(fonts, layouts));
    }

    /// Insert text at the caret, as typing or pasting does.
    pub fn insert(&mut self, text: &mut Text, value: &str) {
        let room = MAX_TEXT_BYTES.saturating_sub(self.editor.raw_text().len());
        let value = value
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .map(|character| {
                if self.multiline || character != '\n' {
                    character
                } else {
                    ' '
                }
            })
            .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
            .scan(0, |used, character| {
                *used += character.len_utf8();
                (*used <= room).then_some(character)
            })
            .collect::<String>();
        if !value.is_empty() {
            self.drive(text, |driver| driver.insert_or_replace_selection(&value));
        }
    }

    /// The selected text, if any.
    #[must_use]
    pub fn selection(&self) -> Option<String> {
        self.editor.selected_text().map(str::to_owned)
    }

    /// Remove and return the selected text.
    pub fn cut(&mut self, text: &mut Text) -> Option<String> {
        let selection = self.selection()?;
        self.drive(text, |driver| driver.delete_selection());
        Some(selection)
    }

    /// Select everything.
    pub fn select_all(&mut self, text: &mut Text) {
        self.drive(text, |driver| driver.select_all());
    }

    /// React to a key press. `typed` is the text it produces, if any.
    pub fn key(
        &mut self,
        text: &mut Text,
        key: &Key,
        typed: Option<&str>,
        modifiers: ModifiersState,
    ) -> Reaction {
        if self.is_composing() {
            // The input method decides what every key means until it commits.
            return Reaction::Used;
        }
        let shift = modifiers.shift_key();
        let line = modifiers.super_key();
        let word = modifiers.alt_key();
        match key {
            Key::Named(NamedKey::Enter) if self.multiline && (shift || word) => {
                self.insert(text, "\n");
            }
            Key::Named(NamedKey::Enter) => return Reaction::Submit,
            Key::Named(NamedKey::Backspace) => self.drive(text, |driver| {
                if line {
                    driver.select_to_line_start();
                    driver.delete_selection();
                } else if word {
                    driver.backdelete_word();
                } else {
                    driver.backdelete();
                }
            }),
            Key::Named(NamedKey::Delete) => self.drive(text, |driver| {
                if word {
                    driver.delete_word();
                } else {
                    driver.delete();
                }
            }),
            Key::Named(NamedKey::ArrowLeft) => {
                self.drive(text, |driver| match (line, word, shift) {
                    (true, _, true) => driver.select_to_line_start(),
                    (true, _, false) => driver.move_to_line_start(),
                    (_, true, true) => driver.select_word_left(),
                    (_, true, false) => driver.move_word_left(),
                    (_, _, true) => driver.select_left(),
                    (_, _, false) => driver.move_left(),
                });
            }
            Key::Named(NamedKey::ArrowRight) => {
                self.drive(text, |driver| match (line, word, shift) {
                    (true, _, true) => driver.select_to_line_end(),
                    (true, _, false) => driver.move_to_line_end(),
                    (_, true, true) => driver.select_word_right(),
                    (_, true, false) => driver.move_word_right(),
                    (_, _, true) => driver.select_right(),
                    (_, _, false) => driver.move_right(),
                });
            }
            Key::Named(NamedKey::ArrowUp) if self.multiline => {
                self.drive(text, |driver| match (line, shift) {
                    (true, true) => driver.select_to_text_start(),
                    (true, false) => driver.move_to_text_start(),
                    (false, true) => driver.select_up(),
                    (false, false) => driver.move_up(),
                });
            }
            Key::Named(NamedKey::ArrowDown) if self.multiline => {
                self.drive(text, |driver| match (line, shift) {
                    (true, true) => driver.select_to_text_end(),
                    (true, false) => driver.move_to_text_end(),
                    (false, true) => driver.select_down(),
                    (false, false) => driver.move_down(),
                });
            }
            Key::Named(NamedKey::Home) => self.drive(text, |driver| {
                if shift {
                    driver.select_to_line_start();
                } else {
                    driver.move_to_line_start();
                }
            }),
            Key::Named(NamedKey::End) => self.drive(text, |driver| {
                if shift {
                    driver.select_to_line_end();
                } else {
                    driver.move_to_line_end();
                }
            }),
            _ => {
                let Some(typed) = typed.filter(|_| !line && !modifiers.control_key()) else {
                    return Reaction::Ignored;
                };
                if typed.chars().all(char::is_control) {
                    return Reaction::Ignored;
                }
                self.insert(text, typed);
            }
        }
        Reaction::Used
    }

    /// React to an input method.
    pub fn ime(&mut self, text: &mut Text, ime: &Ime) {
        match ime {
            Ime::Preedit(value, _) if value.is_empty() => {
                self.drive(text, |driver| driver.clear_compose());
            }
            Ime::Preedit(value, cursor) => {
                self.drive(text, |driver| driver.set_compose(value, *cursor));
            }
            Ime::Commit(value) => {
                self.drive(text, |driver| driver.clear_compose());
                self.insert(text, value);
            }
            Ime::Enabled => {}
            Ime::Disabled => self.drive(text, |driver| driver.clear_compose()),
        }
    }

    /// Place the caret at a point relative to the field, or extend the selection to it.
    pub fn point(&mut self, text: &mut Text, x: f64, y: f64, extend: bool) {
        let (x, y) = ((x + self.scroll.0) as f32, (y + self.scroll.1) as f32);
        self.drive(text, |driver| {
            if extend {
                driver.extend_selection_to_point(x, y);
            } else {
                driver.move_to_point(x, y);
            }
        });
    }

    /// Select the word at a point relative to the field.
    pub fn point_word(&mut self, text: &mut Text, x: f64, y: f64) {
        let (x, y) = ((x + self.scroll.0) as f32, (y + self.scroll.1) as f32);
        self.drive(text, |driver| driver.select_word_at_point(x, y));
    }

    /// The height the text needs at `width`, up to the limit where it starts to scroll.
    pub fn height(&mut self, text: &mut Text, width: f64) -> f64 {
        let line = f64::from((self.style.size * 1.45).round());
        if !self.multiline {
            return line;
        }
        self.editor.set_width(Some(width as f32));
        let (fonts, layouts) = text.editing();
        let height = f64::from(self.editor.layout(fonts, layouts).height());
        height.clamp(line, line * MAX_LINES)
    }

    /// Draw the text in `area`, with a placeholder when it is empty.
    ///
    /// Returns where the caret is, for placing an input method's window.
    pub fn paint(
        &mut self,
        scene: &mut Scene,
        text: &mut Text,
        theme: &Theme,
        area: Rect,
        focused: bool,
        placeholder: &str,
    ) -> Rect {
        if self.style.ink != theme.text {
            self.dress(theme.text);
        }
        self.editor
            .set_width(self.multiline.then_some(area.width() as f32));
        let (fonts, layouts) = text.editing();
        self.editor.refresh_layout(fonts, layouts);
        scene.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &area.inflate(2.0, 1.0));
        if self.is_empty() {
            let hint = text.line(
                placeholder,
                Style {
                    ink: theme.muted,
                    ..self.style
                },
                area.width(),
            );
            text::draw(scene, &hint, area.x0, area.y0);
        }
        let caret = self.editor.cursor_geometry(CARET_WIDTH);
        if let Some(caret) = caret {
            let reveal = |scroll: f64, start: f64, end: f64, room: f64| {
                scroll.min(start).max(end - room).max(0.0)
            };
            self.scroll = (
                reveal(self.scroll.0, caret.x0, caret.x1, area.width()),
                reveal(self.scroll.1, caret.y0, caret.y1, area.height()),
            );
        }
        let origin = (area.x0 - self.scroll.0, area.y0 - self.scroll.1);
        let place = Affine::translate(origin);
        if focused {
            for (part, _) in self.editor.selection_geometry() {
                scene.fill(
                    Fill::NonZero,
                    place,
                    Color::from(theme.accent.faded(0x55)),
                    None,
                    &Rect::new(part.x0, part.y0, part.x1, part.y1),
                );
            }
        }
        if let Some(shaped) = self.editor.try_layout() {
            text::draw(scene, shaped, origin.0, origin.1);
        }
        if focused && let Some(caret) = caret {
            scene.fill(
                Fill::NonZero,
                place,
                Color::from(theme.accent),
                None,
                &Rect::new(caret.x0, caret.y0, caret.x1, caret.y1),
            );
        }
        scene.pop_layer();
        let near = self.editor.ime_cursor_area();
        Rect::new(near.x0, near.y0, near.x1, near.y1) + vello::kurbo::Vec2::new(origin.0, origin.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(
        field: &mut Field,
        text: &mut Text,
        key: NamedKey,
        modifiers: ModifiersState,
    ) -> Reaction {
        field.key(text, &Key::Named(key), None, modifiers)
    }

    #[test]
    fn typing_editing_and_submitting() {
        let mut text = Text::new();
        let mut field = Field::new(13.0, true);
        for letter in ["h", "i", " ", "é"] {
            let key = Key::Character(letter.into());
            assert_eq!(
                field.key(&mut text, &key, Some(letter), ModifiersState::empty()),
                Reaction::Used
            );
        }
        press(
            &mut field,
            &mut text,
            NamedKey::Backspace,
            ModifiersState::empty(),
        );
        press(
            &mut field,
            &mut text,
            NamedKey::Enter,
            ModifiersState::SHIFT,
        );
        field.insert(&mut text, "there\r\nyou");
        assert_eq!(field.text(), "hi \nthere\nyou");
        press(
            &mut field,
            &mut text,
            NamedKey::Backspace,
            ModifiersState::ALT,
        );
        assert_eq!(field.text(), "hi \nthere\n");
        assert_eq!(
            press(
                &mut field,
                &mut text,
                NamedKey::Enter,
                ModifiersState::empty()
            ),
            Reaction::Submit
        );
        field.select_all(&mut text);
        assert_eq!(field.cut(&mut text).as_deref(), Some("hi \nthere\n"));
        assert!(field.is_empty());
    }

    #[test]
    fn a_command_key_is_left_for_shortcuts() {
        let mut text = Text::new();
        let mut field = Field::new(13.0, false);
        let key = Key::Character("n".into());
        assert_eq!(
            field.key(&mut text, &key, Some("n"), ModifiersState::SUPER),
            Reaction::Ignored
        );
        assert!(field.is_empty());
    }

    #[test]
    fn enter_while_composing_belongs_to_the_input_method() {
        let mut text = Text::new();
        let mut field = Field::new(13.0, true);
        field.ime(&mut text, &Ime::Preedit("ni hao".into(), Some((6, 6))));
        assert_eq!(field.text(), "", "nothing is typed until it is committed");
        assert_eq!(
            press(
                &mut field,
                &mut text,
                NamedKey::Enter,
                ModifiersState::empty()
            ),
            Reaction::Used
        );
        field.ime(&mut text, &Ime::Preedit(String::new(), None));
        field.ime(&mut text, &Ime::Commit("你好".into()));
        assert_eq!(field.text(), "你好");
    }

    #[test]
    fn a_single_line_stays_one_and_a_paste_stays_bounded() {
        let mut text = Text::new();
        let mut field = Field::new(13.0, false);
        field.insert(&mut text, "one\ntwo\u{1b}[31m");
        assert_eq!(field.text(), "one two[31m");
        field.clear(&mut text);
        field.insert(&mut text, &"é".repeat(MAX_TEXT_BYTES));
        assert!(field.text().len() <= MAX_TEXT_BYTES);
    }
}
