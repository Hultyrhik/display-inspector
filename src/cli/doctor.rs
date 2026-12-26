//! CLI runner for `display-inspector doctor` (task 021).

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use display_inspector_core::{
    format_doctor_json, format_doctor_text, run_environment_doctor, DoctorOptions,
    DoctorOverallStatus, Language,
};

use super::args::{DoctorArgs, DoctorFormatArg};
use super::terminal::{
    resolve_ascii_from_env, resolve_color_from_env, write_stdout_safe, ColorMode,
};

/// Executes `display-inspector doctor` without opening a GUI window or waking XWayland.
pub fn run_doctor_subcommand(
    sub: &DoctorArgs,
    display: Option<String>,
    xauthority: Option<PathBuf>,
    global_ascii: bool,
    color_mode: ColorMode,
    lang: Language,
) -> ExitCode {
    let opts = DoctorOptions {
        display,
        xauthority,
        lang,
        probe_server: !sub.no_probe,
    };
    let report = run_environment_doctor(&opts);

    match sub.format {
        DoctorFormatArg::Json => {
            let _ = write_stdout_safe(&format_doctor_json(&report));
        }
        DoctorFormatArg::Text => {
            let ascii = resolve_ascii_from_env(sub.ascii || global_ascii);
            let is_tty = std::io::stdout().is_terminal();
            let use_color = !ascii && resolve_color_from_env(color_mode, is_tty);
            let _ = write_stdout_safe(&format_doctor_text(&report, lang, use_color, ascii));
        }
    }

    match report.overall_status {
        DoctorOverallStatus::ActionRequired => ExitCode::FAILURE,
        DoctorOverallStatus::Ready | DoctorOverallStatus::ReadyWithWarnings => ExitCode::SUCCESS,
    }
}
