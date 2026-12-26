//! Minimal GUI shell gated by the default `gui` feature (full `eframe`/`egui` arrives in task 007).

use std::process::ExitCode;

use display_inspector_core::{t, DebugLogBuffer, Language, TextKey};

/// Starts the GUI frontend scaffold.
pub fn run(lang: Language, _log_buffer: &DebugLogBuffer) -> ExitCode {
    tracing::info!("GUI scaffold invoked");
    println!("{}", t(lang, TextKey::GuiScaffoldReady));
    ExitCode::SUCCESS
}
