//! Entry point for the unified `display-inspector` binary (CLI + TUI + optional GUI).

mod cli;
#[cfg(feature = "gui")]
mod gui;

use std::process::ExitCode;

use display_inspector_core::Language;

fn main() -> ExitCode {
    let lang = Language::detect();
    let args: Vec<String> = std::env::args().skip(1).collect();
    cli::run(&args, lang)
}
