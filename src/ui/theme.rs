//! Colors, following the system's light or dark appearance or the user's choice.

// Rust guideline compliant 2026-10-07

use serde::{Deserialize, Serialize};

use super::text::Ink;

/// Which colors the user wants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// Always [`Theme::LIGHT`].
    Light,
    /// Always [`Theme::DARK`].
    Dark,
    /// Whatever the system uses.
    ///
    /// A value this version does not know counts as this one. Failing instead would make the state
    /// file unreadable, and with it the user's servers.
    #[default]
    #[serde(other)]
    System,
}

impl Appearance {
    /// The one that the toggle goes to next.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }
}

/// The colors of one appearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    /// Behind the terminal, chat and messages.
    pub canvas: Ink,
    /// Behind the session list.
    pub sidebar: Ink,
    /// Behind cards, code and text fields.
    pub raised: Ink,
    /// Behind the row under the pointer.
    pub hover: Ink,
    /// Behind the open session's current row.
    pub selected: Ink,
    /// Lines between areas.
    pub border: Ink,
    /// Main text.
    pub text: Ink,
    /// Supporting text.
    pub muted: Ink,
    /// Links, the caret, focus rings and the main button.
    pub accent: Ink,
    /// Text on the accent color.
    pub on_accent: Ink,
    /// Something waits for the user.
    pub warning: Ink,
    /// Something failed.
    pub danger: Ink,
    /// Something finished.
    pub success: Ink,
}

impl Theme {
    /// Light text on dark surfaces.
    pub const DARK: Self = Self {
        canvas: Ink::rgb(0x17, 0x18, 0x1c),
        sidebar: Ink::rgb(0x1e, 0x1f, 0x25),
        raised: Ink::rgb(0x26, 0x28, 0x2f),
        hover: Ink::rgb(0x2b, 0x2d, 0x36),
        selected: Ink::rgb(0x36, 0x3a, 0x4d),
        border: Ink::rgb(0x35, 0x37, 0x40),
        text: Ink::rgb(0xe6, 0xe7, 0xeb),
        muted: Ink::rgb(0xa9, 0xac, 0xb8),
        accent: Ink::rgb(0x9f, 0xb0, 0xff),
        on_accent: Ink::rgb(0x12, 0x14, 0x22),
        warning: Ink::rgb(0xf2, 0xc0, 0x5e),
        danger: Ink::rgb(0xf5, 0x9a, 0xa0),
        success: Ink::rgb(0x84, 0xcf, 0x9a),
    };

    /// Dark text on light surfaces.
    pub const LIGHT: Self = Self {
        canvas: Ink::rgb(0xff, 0xff, 0xff),
        sidebar: Ink::rgb(0xf4, 0xf4, 0xf6),
        raised: Ink::rgb(0xf1, 0xf2, 0xf5),
        hover: Ink::rgb(0xe8, 0xe9, 0xee),
        selected: Ink::rgb(0xdf, 0xe3, 0xfa),
        border: Ink::rgb(0xdc, 0xdd, 0xe3),
        text: Ink::rgb(0x1f, 0x20, 0x27),
        muted: Ink::rgb(0x56, 0x59, 0x66),
        accent: Ink::rgb(0x34, 0x49, 0xc8),
        on_accent: Ink::rgb(0xff, 0xff, 0xff),
        warning: Ink::rgb(0x7d, 0x4f, 0x00),
        danger: Ink::rgb(0xa8, 0x23, 0x2f),
        success: Ink::rgb(0x18, 0x65, 0x32),
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Relative luminance per WCAG 2.
    fn luminance(ink: Ink) -> f64 {
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        let [red, green, blue, _] = ink.0;
        0.2126 * channel(red) + 0.7152 * channel(green) + 0.0722 * channel(blue)
    }

    #[test]
    fn text_is_readable_on_every_surface_it_appears_on() {
        for theme in [Theme::DARK, Theme::LIGHT] {
            let surfaces = [
                theme.canvas,
                theme.sidebar,
                theme.raised,
                theme.hover,
                theme.selected,
            ];
            let inks = [
                theme.text,
                theme.muted,
                theme.accent,
                theme.warning,
                theme.danger,
                theme.success,
            ];
            for surface in surfaces {
                for ink in inks {
                    let (one, two) = (luminance(surface), luminance(ink));
                    let contrast = (one.max(two) + 0.05) / (one.min(two) + 0.05);
                    // WCAG AA for ordinary text.
                    assert!(contrast >= 4.5, "{ink:?} on {surface:?} is {contrast:.2}");
                }
            }
        }
    }
}
