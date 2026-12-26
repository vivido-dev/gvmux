//! gvmux: a desktop session browser and agent chat for vvmux.
//!
//! The layers build on each other: [`client`] talks to the `vvmux` program, [`chat`] reads
//! agents' conversations, [`model`] decides, [`ui`] draws and takes input. None of them needs a
//! window. The rest puts them into one, which so far works on macOS only.

// Rust guideline compliant 2026-10-07

#[doc(inline)]
pub use gvmux_core::{chat, client};
pub mod model;
pub mod state;
pub mod ui;
pub mod worker;

#[cfg(target_os = "macos")]
pub mod app;
#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "macos")]
mod platform;
#[cfg(target_os = "macos")]
mod redraw;
