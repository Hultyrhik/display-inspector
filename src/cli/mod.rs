//! CLI command router (minimal core + system-info + display probe + test-app fixtures;
//! full `clap` + interactive `ratatui` TUI arrives in task 006).

use std::path::PathBuf;
use std::process::ExitCode;

use display_inspector_core::{
    app_version, cleanup_retained_client, format_bytes_compact, format_client_id, init_logging,
    run_test_app, sanitize_display_text, t, ConnectionTarget, DisplayBackend, ElementLeakTracker,
    InspectorError, Language, LeakStatus, LogLevel, SystemDisplayProfile, TestAppConfig,
    TestAppScenario, TextKey, VisualCaptureConfig, X11Backend, DEFAULT_LOG_CAPACITY,
};

#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedArgs {
    show_help: bool,
    show_version: bool,
    gui: bool,
    system_info: bool,
    probe_display: bool,
    inspect_visual: bool,
    client_id: Option<u32>,
    dump_visual: Option<PathBuf>,
    only_leaking: bool,
    display: Option<String>,
    debug: bool,
    log_file: Option<PathBuf>,
    test_app: Option<TestAppCliArgs>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct TestAppCliArgs {
    list: bool,
    scenario: Option<String>,
    count: Option<u32>,
    hold_ms: Option<u64>,
    step_delay_ms: Option<u64>,
    pixmap_size: Option<(u16, u16)>,
    allow_large: bool,
    cleanup_xid: Option<u32>,
}

fn parse_u32_hex_or_dec(raw: &str) -> Result<u32, InspectorError> {
    let trimmed = raw.trim();
    let parsed = if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16)
    } else {
        trimmed.parse::<u32>()
    };
    parsed.map_err(|_| InspectorError::Config {
        detail: format!("invalid XID value '{raw}' (expected hex like 0x00400000 or decimal)"),
    })
}

fn parse_dimensions(raw: &str) -> Result<(u16, u16), InspectorError> {
    let Some((w_str, h_str)) = raw.split_once('x').or_else(|| raw.split_once('X')) else {
        return Err(InspectorError::Config {
            detail: format!("invalid --pixmap-size '{raw}' (expected WxH, e.g. 64x64)"),
        });
    };
    let w = w_str
        .trim()
        .parse::<u16>()
        .map_err(|_| InspectorError::Config {
            detail: format!("invalid width in --pixmap-size '{raw}'"),
        })?;
    let h = h_str
        .trim()
        .parse::<u16>()
        .map_err(|_| InspectorError::Config {
            detail: format!("invalid height in --pixmap-size '{raw}'"),
        })?;
    Ok((w, h))
}

fn parse_test_app_args(
    args: &[String],
    global_display: &mut Option<String>,
    debug: &mut bool,
) -> Result<TestAppCliArgs, InspectorError> {
    let mut out = TestAppCliArgs::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--list" => out.list = true,
            "--scenario" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing scenario name after --scenario".to_owned(),
                })?;
                out.scenario = Some(value.clone());
            }
            "--display" | "-D" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing display spec after --display".to_owned(),
                })?;
                *global_display = Some(value.clone());
            }
            "--count" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing integer after --count".to_owned(),
                })?;
                let parsed = value.parse::<u32>().map_err(|_| InspectorError::Config {
                    detail: format!("invalid --count value '{value}'"),
                })?;
                out.count = Some(parsed);
            }
            "--hold-ms" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing milliseconds after --hold-ms".to_owned(),
                })?;
                let parsed = value.parse::<u64>().map_err(|_| InspectorError::Config {
                    detail: format!("invalid --hold-ms value '{value}'"),
                })?;
                out.hold_ms = Some(parsed);
            }
            "--step-delay-ms" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing milliseconds after --step-delay-ms".to_owned(),
                })?;
                let parsed = value.parse::<u64>().map_err(|_| InspectorError::Config {
                    detail: format!("invalid --step-delay-ms value '{value}'"),
                })?;
                out.step_delay_ms = Some(parsed);
            }
            "--pixmap-size" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing WxH after --pixmap-size".to_owned(),
                })?;
                out.pixmap_size = Some(parse_dimensions(value)?);
            }
            "--cleanup-xid" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing XID after --cleanup-xid".to_owned(),
                })?;
                out.cleanup_xid = Some(parse_u32_hex_or_dec(value)?);
            }
            "--allow-large" => out.allow_large = true,
            "--debug" => *debug = true,
            other => {
                return Err(InspectorError::Config {
                    detail: format!("unknown test-app argument: {other}"),
                });
            }
        }
    }
    Ok(out)
}

fn parse_args(args: &[String]) -> Result<ParsedArgs, InspectorError> {
    let mut parsed = ParsedArgs::default();
    if let Some(first) = args.first() {
        if first == "test-app" {
            let sub = parse_test_app_args(&args[1..], &mut parsed.display, &mut parsed.debug)?;
            parsed.test_app = Some(sub);
            return Ok(parsed);
        }
    }

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => parsed.show_help = true,
            "-V" | "--version" => parsed.show_version = true,
            "--gui" => parsed.gui = true,
            "--system-info" => parsed.system_info = true,
            "--probe-display" => parsed.probe_display = true,
            "--inspect-visual" => parsed.inspect_visual = true,
            "--only-leaking" => parsed.only_leaking = true,
            "--client-id" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing client XID after --client-id".to_owned(),
                })?;
                parsed.client_id = Some(parse_u32_hex_or_dec(value)?);
            }
            "--dump-visual" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing directory path after --dump-visual".to_owned(),
                })?;
                parsed.dump_visual = Some(PathBuf::from(value));
            }
            "--display" | "-D" => {
                let value = iter.next().ok_or_else(|| InspectorError::Config {
                    detail: "missing display spec after --display".to_owned(),
                })?;
                parsed.display = Some(value.clone());
            }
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

fn run_test_app_subcommand(
    sub: &TestAppCliArgs,
    display: Option<String>,
    debug: bool,
    lang: Language,
) -> ExitCode {
    if sub.list {
        println!("Available test-app scenarios:");
        for &scenario in TestAppScenario::ALL {
            println!(
                "  {:<26} [{:<13}] {}",
                scenario.as_str(),
                scenario.category().as_str(),
                scenario.description()
            );
        }
        return ExitCode::SUCCESS;
    }

    if let Some(xid) = sub.cleanup_xid {
        match cleanup_retained_client(display.as_deref(), xid) {
            Ok(()) => {
                println!(
                    "Cleaned up retained client slot {} on display {}",
                    format_client_id(xid),
                    display.as_deref().unwrap_or("<env>")
                );
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                let report = err.to_report(lang);
                eprint!("{}", report.format_human(lang, debug));
                return ExitCode::FAILURE;
            }
        }
    }

    let Some(scenario_name) = sub.scenario.as_deref() else {
        let err = InspectorError::Config {
            detail: "missing --scenario <NAME> (or --list / --cleanup-xid <HEX>) for test-app"
                .to_owned(),
        };
        let report = err.to_report(lang);
        eprint!("{}", report.format_human(lang, debug));
        return ExitCode::from(2);
    };

    let Some(scenario) = TestAppScenario::parse(scenario_name) else {
        let err = InspectorError::Config {
            detail: format!(
                "unknown test-app scenario '{scenario_name}' (run 'display-inspector test-app --list')"
            ),
        };
        let report = err.to_report(lang);
        eprint!("{}", report.format_human(lang, debug));
        return ExitCode::from(2);
    };

    let mut cfg = TestAppConfig::for_scenario(scenario);
    cfg.display = display;
    if let Some(c) = sub.count {
        cfg.count = c;
    }
    if let Some(h) = sub.hold_ms {
        cfg.hold_ms = h;
    }
    if let Some(d) = sub.step_delay_ms {
        cfg.step_delay_ms = d;
    }
    if let Some((w, h)) = sub.pixmap_size {
        cfg.pixmap_width = w;
        cfg.pixmap_height = h;
    }
    cfg.allow_large = sub.allow_large;

    match run_test_app(&cfg) {
        Ok(summary) => {
            print!("{}", summary.format_human());
            ExitCode::SUCCESS
        }
        Err(err) => {
            let report = err.to_report(lang);
            eprint!("{}", report.format_human(lang, debug));
            ExitCode::FAILURE
        }
    }
}

fn run_probe_display(
    display: Option<String>,
    debug: bool,
    lang: Language,
    log_buffer: &display_inspector_core::DebugLogBuffer,
) -> ExitCode {
    let target = match display {
        Some(spec) => ConnectionTarget::for_display(spec),
        None => ConnectionTarget::default(),
    };
    let mut backend = match X11Backend::connect(target) {
        Ok(b) => b,
        Err(err) => {
            let report = err.to_report(lang);
            eprint!("{}", report.format_human(lang, debug));
            return ExitCode::FAILURE;
        }
    };

    let snapshot = match backend.poll_clients() {
        Ok(s) => s,
        Err(err) => {
            let report = err.to_report(lang);
            eprint!("{}", report.format_human(lang, debug));
            return ExitCode::FAILURE;
        }
    };

    let total_objects: u64 = snapshot.clients.iter().map(|c| c.total_objects).sum();
    let total_pixmap_bytes: u64 = snapshot.clients.iter().map(|c| c.pixmap_bytes).sum();
    let leak_count = snapshot
        .clients
        .iter()
        .filter(|c| c.leak_status != LeakStatus::Ok)
        .count();

    println!(
        "[{}] Display Probe: {} ({}) | Clients: {} | Objects: {} | Pixmap Mem: {} | Leaks: {} | Poll: {} ms",
        snapshot.server.timestamp,
        snapshot.server.display.as_deref().unwrap_or("<unset>"),
        snapshot.server.kind.as_str(),
        snapshot.clients.len(),
        total_objects,
        format_bytes_compact(total_pixmap_bytes),
        leak_count,
        snapshot.server.poll_duration_ms,
    );
    println!(
        "{:<10} {:<8} {:<26} {:<14} {:>8} {:>10} {:<15}",
        "CLIENT_ID", "PID", "APP_NAME", "STATUS", "OBJECTS", "PIXMAP_MEM", "LEAK_VERDICT"
    );
    for client in &snapshot.clients {
        let pid_str = client.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
        let name = sanitize_display_text(&client.display_name());
        println!(
            "{:<10} {:<8} {:<26} {:<14} {:>8} {:>10} {:<15}",
            format_client_id(client.client_id),
            pid_str,
            name,
            client.process_status.as_str(),
            client.total_objects,
            format_bytes_compact(client.pixmap_bytes),
            client.leak_status.as_str(),
        );
    }

    if debug {
        println!(
            "--- Server Extensions ---\n  XRes: {:?} | RECORD: {} | RandR: {} | SHM: {} | XFixes: {} | Render: {}",
            snapshot.server.extensions.xres_version,
            snapshot.server.extensions.has_record,
            snapshot.server.extensions.has_randr,
            snapshot.server.extensions.has_shm,
            snapshot.server.extensions.has_xfixes,
            snapshot.server.extensions.has_render,
        );
        for warning in &snapshot.server.warnings {
            println!("  warning: {warning}");
        }
        println!("--- {} ---", t(lang, TextKey::DebugPanelTitle));
        for entry in log_buffer.snapshot_newest_first() {
            println!("{}", entry.format_line());
        }
    }

    ExitCode::SUCCESS
}

fn run_inspect_visual(
    display: Option<String>,
    client_id: Option<u32>,
    dump_dir: Option<&std::path::Path>,
    only_leaking: bool,
    debug: bool,
    lang: Language,
) -> ExitCode {
    let target = match display {
        Some(spec) => ConnectionTarget::for_display(spec),
        None => ConnectionTarget::default(),
    };
    let mut backend = match X11Backend::connect(target) {
        Ok(b) => b,
        Err(err) => {
            let report = err.to_report(lang);
            eprint!("{}", report.format_human(lang, debug));
            return ExitCode::FAILURE;
        }
    };

    let selected_id = match client_id {
        Some(id) => id,
        None => match backend.poll_clients() {
            Ok(snap) => match snap
                .clients
                .iter()
                .find(|c| !c.is_self)
                .or_else(|| snap.clients.first())
            {
                Some(c) => c.client_id,
                None => {
                    eprintln!("No active display clients found to inspect visually.");
                    return ExitCode::FAILURE;
                }
            },
            Err(err) => {
                let report = err.to_report(lang);
                eprint!("{}", report.format_human(lang, debug));
                return ExitCode::FAILURE;
            }
        },
    };

    let cfg = VisualCaptureConfig {
        only_leaking,
        ..VisualCaptureConfig::default()
    };
    let mut tracker = ElementLeakTracker::new();

    match backend.capture_client_visuals(selected_id, &cfg, &mut tracker) {
        Ok(Some(snapshot)) => {
            print!("{}", snapshot.format_human(debug));
            if let Some(dir) = dump_dir {
                if let Err(err) = std::fs::create_dir_all(dir) {
                    let report = InspectorError::io(
                        "create --dump-visual directory",
                        Some(dir.to_path_buf()),
                        err,
                    )
                    .to_report(lang);
                    eprint!("{}", report.format_human(lang, debug));
                    return ExitCode::FAILURE;
                }
                let mut saved = 0usize;
                for el in &snapshot.elements {
                    if let Some(img) = &el.image {
                        if let Ok(png) = img.to_png() {
                            let filename = format!(
                                "{}_{}_{}x{}.png",
                                el.resource_kind.as_str().to_ascii_lowercase(),
                                format_client_id(el.xid),
                                img.width,
                                img.height
                            );
                            let path = dir.join(filename);
                            if std::fs::write(&path, png).is_ok() {
                                saved += 1;
                            }
                        }
                    }
                }
                println!("Saved {saved} captured PNG image(s) to {}", dir.display());
            }
            ExitCode::SUCCESS
        }
        Ok(None) => {
            eprintln!(
                "Client {} was not found on the display server.",
                format_client_id(selected_id)
            );
            ExitCode::FAILURE
        }
        Err(err) => {
            let report = err.to_report(lang);
            eprint!("{}", report.format_human(lang, debug));
            ExitCode::FAILURE
        }
    }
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
        println!(
            "  --probe-display [--display <SPEC>] [--debug]   Single-shot X11 client & leak probe"
        );
        println!("  --inspect-visual [--client-id <HEX>] [--dump-visual <DIR>] [--only-leaking]");
        println!("  test-app --list | --scenario <NAME> [...]      Run valid/leaking/invalid fixture app");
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

    if let Some(ref sub) = parsed.test_app {
        return run_test_app_subcommand(sub, parsed.display, parsed.debug, lang);
    }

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

    if parsed.inspect_visual {
        return run_inspect_visual(
            parsed.display,
            parsed.client_id,
            parsed.dump_visual.as_deref(),
            parsed.only_leaking,
            parsed.debug,
            lang,
        );
    }

    if parsed.probe_display {
        return run_probe_display(parsed.display, parsed.debug, lang, &log_buffer);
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
            "--probe-display",
            "--display",
            ":99",
            "--debug",
            "--log-file",
            "/tmp/di.log",
        ]))
        .unwrap();
        assert!(parsed.gui);
        assert!(parsed.system_info);
        assert!(parsed.probe_display);
        assert_eq!(parsed.display.as_deref(), Some(":99"));
        assert!(parsed.debug);
        assert_eq!(parsed.log_file, Some(PathBuf::from("/tmp/di.log")));
    }

    #[test]
    fn parses_test_app_subcommand() {
        let parsed = parse_args(&s(&[
            "test-app",
            "--scenario",
            "leak-pixmap",
            "--display",
            ":120",
            "--count",
            "8",
            "--pixmap-size",
            "32x32",
            "--hold-ms",
            "100",
        ]))
        .unwrap();
        assert_eq!(parsed.display.as_deref(), Some(":120"));
        let sub = parsed.test_app.unwrap();
        assert_eq!(sub.scenario.as_deref(), Some("leak-pixmap"));
        assert_eq!(sub.count, Some(8));
        assert_eq!(sub.pixmap_size, Some((32, 32)));
        assert_eq!(sub.hold_ms, Some(100));
    }

    #[test]
    fn parses_inspect_visual_flags() {
        let parsed = parse_args(&s(&[
            "--inspect-visual",
            "--client-id",
            "0x00400000",
            "--dump-visual",
            "/tmp/visual-out",
            "--only-leaking",
            "--display",
            ":50",
        ]))
        .unwrap();
        assert!(parsed.inspect_visual);
        assert_eq!(parsed.client_id, Some(0x0040_0000));
        assert_eq!(parsed.dump_visual, Some(PathBuf::from("/tmp/visual-out")));
        assert!(parsed.only_leaking);
        assert_eq!(parsed.display.as_deref(), Some(":50"));
    }

    #[test]
    fn rejects_missing_values_and_unknown_flags() {
        assert!(parse_args(&s(&["--log-file"])).is_err());
        assert!(parse_args(&s(&["--display"])).is_err());
        assert!(parse_args(&s(&["--nope"])).is_err());
        assert!(parse_args(&s(&["test-app", "--unknown"])).is_err());
        assert!(parse_args(&s(&["test-app", "--pixmap-size", "bad"])).is_err());
    }
}
