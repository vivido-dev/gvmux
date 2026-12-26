//! What the app remembers between runs.
//!
//! Only the shape of the window, addresses the user entered, and names they can see anyway. Conversations, prompts and
//! anything that identifies an agent's session never get here.

// Rust guideline compliant 2026-10-07

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ui::theme::Appearance;

/// Largest file read. A real one is well under a kilobyte.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// The remembered state. Anything missing or invalid falls back to its default.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The `vvmux` program the user chose, if they ever had to.
    pub vvmux: Option<PathBuf>,
    /// How to reach the other computers, as the user would type it into a terminal.
    pub servers: Vec<String>,
    /// The session that was open last.
    pub last_session: Option<String>,
    /// The one of `servers` that it was on, if it was not on this computer.
    pub last_server: Option<String>,
    /// The sidebar's width in logical pixels.
    pub sidebar_width: Option<f64>,
    /// Whether the sidebar was hidden.
    pub sidebar_hidden: bool,
    /// Light, dark, or like the system.
    pub appearance: Appearance,
    /// Where the window was.
    pub window: Option<Bounds>,
}

/// A window's position and size in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bounds {
    /// Distance from the left edge of the main display.
    pub x: f64,
    /// Distance from the top edge of the main display.
    pub y: f64,
    /// Width of the content.
    pub width: f64,
    /// Height of the content.
    pub height: f64,
}

impl Bounds {
    /// Whether enough of the title bar is on one of these displays to grab it.
    #[must_use]
    pub fn is_reachable(&self, displays: &[Self]) -> bool {
        let sound = [self.x, self.y, self.width, self.height]
            .iter()
            .all(|value| value.is_finite());
        let (x, y) = (self.x + self.width / 2.0, self.y + 10.0);
        sound
            && displays.iter().any(|display| {
                (display.x..display.x + display.width).contains(&x)
                    && (display.y..display.y + display.height).contains(&y)
            })
    }
}

/// The file the state is kept in, or `None` when there is no home directory.
#[must_use]
pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home::home_dir().map(|home| home.join(".local/state")))?;
    Some(base.join("gvmux/state.toml"))
}

/// Read the state. A missing or damaged file counts as a first run.
#[must_use]
pub fn load(path: &Path) -> State {
    let small = path
        .metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_FILE_BYTES);
    if !small {
        return State::default();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

/// Write the state, replacing the previous file in one step.
///
/// # Errors
///
/// Returns an error when the file cannot be written. The previous one is then intact.
pub fn save(path: &Path, state: &State) -> io::Result<()> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700)
    };
    builder.create(directory)?;
    let text = toml::to_string(state).map_err(io::Error::other)?;
    // The temporary file is created readable by its owner only.
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(text.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISPLAY: Bounds = Bounds {
        x: 0.0,
        y: 0.0,
        width: 1440.0,
        height: 900.0,
    };

    #[test]
    fn state_survives_a_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("new/state.toml");
        let state = State {
            vvmux: Some("/opt/vvmux".into()),
            servers: vec!["vvssh -p 2222 me@build".into()],
            last_session: Some("api".into()),
            last_server: Some("vvssh -p 2222 me@build".into()),
            sidebar_width: Some(300.0),
            sidebar_hidden: true,
            appearance: Appearance::Light,
            window: Some(DISPLAY),
        };
        save(&path, &state).unwrap();
        assert_eq!(load(&path), state);
        save(&path, &State::default()).unwrap();
        assert_eq!(load(&path), State::default());
    }

    #[test]
    fn damage_counts_as_a_first_run() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.toml");
        assert_eq!(load(&path), State::default());
        for damaged in ["= broken", "sidebar_width = \"wide\"", "\u{0}"] {
            std::fs::write(&path, damaged).unwrap();
            assert_eq!(load(&path), State::default());
        }
        // Settings of a newer version are ignored rather than a reason to forget the rest.
        for newer in ["future = 1", "appearance = \"sepia\""] {
            std::fs::write(&path, format!("last_session = \"api\"\n{newer}")).unwrap();
            let state = load(&path);
            assert_eq!(state.last_session.as_deref(), Some("api"));
            assert_eq!(state.appearance, Appearance::System);
        }
    }

    #[test]
    fn a_window_on_a_missing_display_is_not_restored() {
        let there = Bounds {
            x: 100.0,
            y: 50.0,
            width: 900.0,
            height: 600.0,
        };
        assert!(there.is_reachable(&[DISPLAY]));
        assert!(
            !Bounds {
                x: 3_000.0,
                ..there
            }
            .is_reachable(&[DISPLAY])
        );
        assert!(!Bounds { y: -500.0, ..there }.is_reachable(&[DISPLAY]));
        assert!(
            !Bounds {
                width: f64::NAN,
                ..there
            }
            .is_reachable(&[DISPLAY])
        );
        assert!(!there.is_reachable(&[]));
    }
}
