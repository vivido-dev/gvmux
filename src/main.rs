//! Starts gvmux.

// Rust guideline compliant 2026-10-07

use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    // SAFETY: this is the first statement of the program, so no other thread exists.
    unsafe { gvmux::client::exe::prepare_environment() };
    if std::env::args().any(|argument| argument == "--version") {
        println!("gvmux {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    gvmux::app::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("gvmux runs on macOS only for now")
}
