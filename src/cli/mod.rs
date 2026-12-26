//! Minimal CLI shell for task 003 (full `clap` + `ratatui` TUI arrives in task 006).

use std::path::PathBuf;
use std::process::ExitCode;

use display_inspector_core::{
    app_version, init_logging, t, InspectorError, Language, LogLevel, SystemDisplayProfile,
    TextKey, DEFAULT_LOG_CAPACITY,
};

#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedArgs {
    show_help: bool,
    show_version: bool,
    gui: bool,
    system_info: bool,
    debug: bool,
    log_file: Option<PathBuf>,
}

fn parse_args(args: &[String]) -> Result<ParsedArgs, InspectorError> {
    let mut parsed = ParsedArgs::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => parsed.show_help = true,
            "-V" | "--version" => parsed.show_version = true,
            "--gui" => parsed.gui = true,
            "--system-info" => parsed.system_info = true,
            "--debug" => parsed.debug = true,
            "--log-file" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing path after --log-file".to_owned(),
                })?;
                parsed.log_file = Some(PathBuf::from(value));
            }
            other => {
                return Err(InspectorError::Config {
                    detail: format!("unknown argument: {other}"),
                });
            }
        }
    }
    Ok(parsed)
}

/// Runs the CLI command router and returns the process exit code.
pub fn run(args: &[String], lang: Language) -> ExitCode {
    let parsed = match parse_args(args) {
        Ok(value) => value,
        Err(err) => {
            let report = err.to_report(lang);
            eprint!("{}", report.format_human(lang, false));
            return ExitCode::from(2);
        }
    };

    if parsed.show_version {
        println!("display-inspector {}", app_version());
        return ExitCode::SUCCESS;
    }

    if parsed.show_help {
        println!(
            "display-inspector {} — {}",
            app_version(),
            t(lang, TextKey::AppDescription)
        );
        println!("{}", t(lang, TextKey::UsageHint));
        return ExitCode::SUCCESS;
    }

    let level = if parsed.debug {
        LogLevel::Debug
    } else {
        LogLevel::Info
    };
    let log_buffer = match init_logging(DEFAULT_LOG_CAPACITY, parsed.log_file.as_deref(), level) {
        Ok(buf) => buf,
        Err(err) => {
            let report = err.to_report(lang);
            eprint!("{}", report.format_human(lang, parsed.debug));
            return ExitCode::FAILURE;
        }
    };

    tracing::info!(
        version = app_version(),
        lang = lang.code(),
        "display-inspector initialized"
    );

    if parsed.gui {
        #[cfg(feature = "gui")]
        {
            return crate::gui::run(lang, &log_buffer);
        }
        #[cfg(not(feature = "gui"))]
        {
            let err = InspectorError::Config {
                detail: t(lang, TextKey::GuiFeatureDisabled).to_owned(),
            };
            let report = err.to_report(lang);
            eprint!("{}", report.format_human(lang, true));
            return ExitCode::FAILURE;
        }
    }

    if parsed.system_info {
        let profile = SystemDisplayProfile::collect();
        print!("{}", profile.format_human(lang, parsed.debug));
        if parsed.debug {
            println!("--- {} ---", t(lang, TextKey::DebugPanelTitle));
            for entry in log_buffer.snapshot_newest_first() {
                println!("{}", entry.format_line());
            }
        }
        return ExitCode::SUCCESS;
    }

    println!("{}", t(lang, TextKey::CliScaffoldReady));
    if parsed.debug {
        println!("--- {} ---", t(lang, TextKey::DebugPanelTitle));
        for entry in log_buffer.snapshot_newest_first() {
            println!("{}", entry.format_line());
        }
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn parses_supported_flags() {
        let parsed = parse_args(&s(&[
            "--gui",
            "--system-info",
            "--debug",
            "--log-file",
            "/tmp/di.log",
        ]))
        .unwrap();
        assert!(parsed.gui);
        assert!(parsed.system_info);
        assert!(parsed.debug);
        assert_eq!(parsed.log_file, Some(PathBuf::from("/tmp/di.log")));
    }

    #[test]
    fn rejects_missing_log_file_value_and_unknown_flags() {
        assert!(parse_args(&s(&["--log-file"])).is_err());
        assert!(parse_args(&s(&["--nope"])).is_err());
    }
}
