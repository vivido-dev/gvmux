//! What the operating system has to do for the window and the terminal inside it.

// Rust guideline compliant 2026-10-07

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
pub use macos::*;
