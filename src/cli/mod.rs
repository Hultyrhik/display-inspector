//! CLI/TUI command router for the unified `display-inspector` binary.
//!
//! Coordinates `clap` argument parsing, case-insensitive `-a` matching with conflict
//! resolution, non-interactive `BrokenPipe`-safe snapshot output, interactive `ratatui` TUI,
//! shell completions, manpage generation, and all core diagnostic subcommands.

pub mod args;
pub mod doctor;
pub mod match_app;
pub mod render_once;
pub mod terminal;
pub mod tui;
pub mod watchdog;

#[cfg(feature = "gui")]
use std::io::IsTerminal;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use clap::error::ErrorKind;
use clap::Parser;
use display_inspector_core::{
    app_version, cleanup_retained_client, current_local_timestamp, discover_displays,
    format_bytes_compact, format_client_id, format_display_table, format_list_diff_summary,
    format_signed_bytes_i64, format_signed_i64, init_logging, run_demo_leak, run_test_app,
    sanitize_display_text, ssh_forward_warning, t, AppDiff, BaselineSnapshot, ConnectionTarget,
    DebugLogBuffer, DemoLeakConfig, DemoLeakResource, DisplayBackend, ElementLeakTracker,
    ExportFormat, InspectorError, Language, LeakStatus, ListDiff, LogLevel, SessionController,
    SystemDisplayProfile, TestAppConfig, TestAppScenario, TextKey, VisualCaptureConfig, X11Backend,
    DEFAULT_LOG_CAPACITY,
};

use args::{generate_completions, generate_manpage, Cli, Commands, DemoLeakArgs, TestAppArgs};
use match_app::{match_app_in_snapshot, AppMatchOutcome, AppMatchQuery};
use render_once::{
    write_app_detail_once, write_client_list_once, write_conflict_table, write_not_found_report,
    OnceRenderOptions,
};
use terminal::{
    is_interactive_tty, register_shutdown_signals, resolve_ascii_from_env, resolve_color_from_env,
    write_stderr_safe, write_stdout_safe, ColorMode, TerminalGuard,
};
use tui::{run_tui_loop_with_switcher, TuiOptions};

/// Runs the CLI command router and returns the process exit code.
pub fn run(args: &[String], lang: Language) -> ExitCode {
    let mut full_args = Vec::with_capacity(args.len() + 1);
    full_args.push("display-inspector".to_owned());
    full_args.extend_from_slice(args);

    let cli = match Cli::try_parse_from(&full_args) {
        Ok(parsed) => parsed,
        Err(err) => {
            return match err.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    let _ = write_stdout_safe(&err.to_string());
                    ExitCode::SUCCESS
                }
                _ => {
                    let wrapped = InspectorError::Config {
                        detail: err.to_string().trim().to_owned(),
                    };
                    let report = wrapped.to_report(lang);
                    let _ = write_stderr_safe(&report.format_human(lang, false));
                    ExitCode::from(2)
                }
            };
        }
    };

    // Packaging helpers (completions / manpage) need no logger initialization.
    if let Some(dir) = cli.generate_manpage.as_deref() {
        return match generate_manpage(dir) {
            Ok(path) => {
                let _ = write_stdout_safe(&format!("Generated manpage: {}\n", path.display()));
                ExitCode::SUCCESS
            }
            Err(err) => {
                let report = err.to_report(lang);
                let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
                ExitCode::FAILURE
            }
        };
    }

    if let Some(Commands::Completions { shell }) = cli.command {
        let mut buf = Vec::new();
        generate_completions(shell, &mut buf);
        let text = String::from_utf8_lossy(&buf);
        let _ = write_stdout_safe(&text);
        return ExitCode::SUCCESS;
    }

    let level = if cli.debug {
        LogLevel::Debug
    } else {
        LogLevel::Info
    };
    let log_buffer = match init_logging(DEFAULT_LOG_CAPACITY, cli.log_file.as_deref(), level) {
        Ok(buf) => buf,
        Err(err) => {
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
            return ExitCode::FAILURE;
        }
    };

    tracing::info!(
        version = app_version(),
        lang = lang.code(),
        "display-inspector initialized"
    );

    if let Some(Commands::TestApp(ref sub)) = cli.command {
        return run_test_app_subcommand(sub, cli.display.clone(), cli.debug, lang);
    }

    if let Some(Commands::DemoLeak(ref sub)) = cli.command {
        return run_demo_leak_subcommand(sub, cli.display.clone(), cli.debug, lang);
    }

    if let Some(Commands::Doctor(ref sub)) = cli.command {
        return doctor::run_doctor_subcommand(
            sub,
            cli.display.clone(),
            cli.xauthority.clone(),
            cli.ascii,
            cli.color.into(),
            lang,
        );
    }

    #[cfg(feature = "gui")]
    let auto_launch_gui = args.is_empty()
        && std::env::var_os("DISPLAY_INSPECTOR_NO_AUTO_GUI").is_none()
        && crate::gui::should_auto_launch_from_env(
            false,
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
        );
    #[cfg(not(feature = "gui"))]
    let auto_launch_gui = false;

    if cli.gui || auto_launch_gui {
        #[cfg(feature = "gui")]
        {
            return crate::gui::run(lang, &log_buffer, cli.display.clone(), cli.debug);
        }
        #[cfg(not(feature = "gui"))]
        {
            let err = InspectorError::Config {
                detail: t(lang, TextKey::GuiFeatureDisabled).to_owned(),
            };
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, true));
            return ExitCode::FAILURE;
        }
    }

    if cli.list_displays {
        let displays = discover_displays();
        let _ = write_stdout_safe(&format_display_table(&displays));
        return ExitCode::SUCCESS;
    }

    if cli.inspect_visual {
        return run_inspect_visual(
            cli.display.clone(),
            cli.xauthority.clone(),
            cli.app.clone(),
            cli.pid,
            cli.id,
            cli.dump_visual.as_deref(),
            cli.leaks_only,
            cli.debug,
            resolve_ascii_from_env(cli.ascii),
            lang,
        );
    }

    if cli.probe_display {
        return run_probe_display(
            cli.display.clone(),
            cli.xauthority.clone(),
            cli.debug,
            lang,
            &log_buffer,
        );
    }

    if cli.system_info {
        let profile = SystemDisplayProfile::collect();
        let mut text = profile.format_human(lang, cli.debug);
        if cli.debug {
            text.push_str(&format!("--- {} ---\n", t(lang, TextKey::DebugPanelTitle)));
            for entry in log_buffer.snapshot_newest_first() {
                text.push_str(&entry.format_line());
                text.push('\n');
            }
        }
        let _ = write_stdout_safe(&text);
        return ExitCode::SUCCESS;
    }

    let is_tty = is_interactive_tty();
    let color_mode = ColorMode::from(cli.color);
    let use_color = resolve_color_from_env(color_mode, is_tty);
    let ascii = resolve_ascii_from_env(cli.ascii);
    let has_selection = cli.app.is_some() || cli.pid.is_some() || cli.id.is_some();

    if watchdog::is_watchdog_mode(&cli) {
        if let Err(detail) = watchdog::validate_watchdog_args(&cli) {
            let err = InspectorError::Config { detail };
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
            return ExitCode::from(2);
        }
        return watchdog::run_watchdog(&cli, ascii, lang, &log_buffer);
    }

    if cli.once || !is_tty {
        return run_non_interactive(&cli, has_selection, use_color, ascii, lang, &log_buffer);
    }

    run_interactive_tui(&cli, use_color, ascii, lang, &log_buffer)
}

fn run_non_interactive(
    cli: &Cli,
    has_selection: bool,
    use_color: bool,
    ascii: bool,
    lang: Language,
    log_buffer: &DebugLogBuffer,
) -> ExitCode {
    let discovered = discover_displays();
    let target = build_connection_target(cli.display.as_deref(), cli.xauthority.as_deref());
    if let Some(warn) = ssh_forward_warning(&discovered) {
        let _ = write_stderr_safe(&format!("WARNING: {warn}\n"));
    }

    let backend = match X11Backend::connect(target) {
        Ok(b) => b,
        Err(err) => {
            // In bare non-TTY invocations without --once or filters (e.g. headless smoke-run),
            // report status cleanly without failing when no display server is attached.
            if !cli.once && !has_selection && !cli.leaks_only && cli.output.is_none() {
                let mut out = format!("{}\n", t(lang, TextKey::CliScaffoldReady));
                out.push_str(&format!("Note: no active display server ({err})\n"));
                if cli.debug {
                    out.push_str(&format!("--- {} ---\n", t(lang, TextKey::DebugPanelTitle)));
                    for entry in log_buffer.snapshot_newest_first() {
                        out.push_str(&entry.format_line());
                        out.push('\n');
                    }
                }
                let _ = write_stdout_safe(&out);
                return ExitCode::SUCCESS;
            }
            if cli.display.is_none() {
                if discovered.is_empty() {
                    let _ = write_stderr_safe(
                        "Active displays: 0\n\
                         Checked: $DISPLAY, $WAYLAND_DISPLAY, /tmp/.X11-unix/\n\
                         Hints:\n\
                           - Check desktop service: systemctl status display-manager (or xrdp)\n\
                           - For headless testing: xvfb-run -a display-inspector --once\n\n",
                    );
                } else if discovered.len() > 1 {
                    let mut msg = format!(
                        "Multiple displays detected ({}). Specify one with -D/--display:\n",
                        discovered.len()
                    );
                    msg.push_str(&format_display_table(&discovered));
                    let _ = write_stderr_safe(&msg);
                    return ExitCode::from(2);
                }
            }
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
            return ExitCode::FAILURE;
        }
    };

    let mut controller = SessionController::new(backend, lang);
    let snapshot = match controller.refresh_list_manual() {
        Ok(s) => s.clone(),
        Err(err) => {
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
            return ExitCode::FAILURE;
        }
    };

    let opts = OnceRenderOptions {
        use_color,
        ascii,
        debug: cli.debug,
        leaks_only: cli.leaks_only,
        lang,
    };
    let ts = current_local_timestamp();
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();

    if !has_selection {
        if let Some(save_path) = cli.save_baseline.as_deref() {
            let baseline = BaselineSnapshot::from_client_list(&snapshot, &ts);
            if let Err(err) = baseline.save_to_file(save_path) {
                let report = err.to_report(lang);
                let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
                return ExitCode::FAILURE;
            }
            let _ = write_stderr_safe(&format!(
                "Saved list baseline ({} clients) to {}\n",
                baseline.clients.len(),
                save_path.display()
            ));
        }
        let _ = write_client_list_once(&mut handle, &snapshot, &ts, opts, Some(log_buffer));
        if let Some(diff_path) = cli.diff_baseline.as_deref() {
            let baseline = match BaselineSnapshot::load_from_file(diff_path) {
                Ok(b) => b,
                Err(err) => {
                    let report = err.to_report(lang);
                    let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
                    return ExitCode::FAILURE;
                }
            };
            let diff = baseline.diff_list(&snapshot);
            write_list_diff_section(&mut handle, &diff);
        }
        let _ = handle.flush();
        return ExitCode::SUCCESS;
    }

    let query = AppMatchQuery {
        name: cli.app.clone(),
        pid: cli.pid,
        client_id: cli.id,
    };
    let label = query
        .name
        .clone()
        .or_else(|| query.pid.map(|p| format!("pid:{p}")))
        .or_else(|| query.client_id.map(format_client_id))
        .unwrap_or_default();

    match match_app_in_snapshot(&snapshot, &query) {
        AppMatchOutcome::Single(idx) => {
            let client_id = snapshot.clients[idx].client_id;
            let _ = controller.enter_watch(client_id, Instant::now());
            if let Some(detail) = snapshot.details_by_client.get(&client_id) {
                if let Some(save_path) = cli.save_baseline.as_deref() {
                    let baseline = BaselineSnapshot::from_app_detail(detail, &ts, Some(1));
                    if let Err(err) = baseline.save_to_file(save_path) {
                        let report = err.to_report(lang);
                        let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
                        return ExitCode::FAILURE;
                    }
                    let _ = write_stderr_safe(&format!(
                        "Saved app baseline ({}) to {}\n",
                        detail.summary.app_name,
                        save_path.display()
                    ));
                }
                let _ = write_app_detail_once(&mut handle, detail, &ts, opts, Some(log_buffer));
                if let Some(diff_path) = cli.diff_baseline.as_deref() {
                    let baseline = match BaselineSnapshot::load_from_file(diff_path) {
                        Ok(b) => b,
                        Err(err) => {
                            let report = err.to_report(lang);
                            let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
                            return ExitCode::FAILURE;
                        }
                    };
                    let diff = baseline.diff_app(detail);
                    controller.set_baseline(baseline);
                    write_app_diff_section(&mut handle, &diff);
                }
                let _ = handle.flush();
            }
            if let Some(out_path) = cli.output.as_deref() {
                let fmt = cli
                    .format
                    .map(ExportFormat::from)
                    .unwrap_or_else(|| ExportFormat::from_path(out_path));
                match controller.export_history(out_path, fmt, cli.anonymize) {
                    Ok(report) => {
                        let _ = write_stderr_safe(&format!(
                            "Exported {} record(s) ({}) to {}\n",
                            report.records_written,
                            fmt.label(),
                            report.path.display()
                        ));
                    }
                    Err(err) => {
                        let report = err.to_report(lang);
                        let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
                        return ExitCode::FAILURE;
                    }
                }
            }
            if let Some(bundle_path) = cli.export_bundle.as_deref() {
                let debug_logs: Vec<String> = log_buffer
                    .snapshot_newest_first()
                    .into_iter()
                    .map(|e| e.format_line())
                    .collect();
                match controller.export_diagnostic_bundle(bundle_path, debug_logs, cli.anonymize) {
                    Ok(report) => {
                        let _ = write_stderr_safe(&format!(
                            "Exported sanitized diagnostic bundle ({} record(s), anonymized={}) to {}\n",
                            report.records_written,
                            cli.anonymize,
                            report.path.display()
                        ));
                    }
                    Err(err) => {
                        let report = err.to_report(lang);
                        let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
                        return ExitCode::FAILURE;
                    }
                }
            }
            ExitCode::SUCCESS
        }
        AppMatchOutcome::Conflict(indices) => {
            let stderr = std::io::stderr();
            let mut err_handle = stderr.lock();
            let _ = write_conflict_table(&mut err_handle, &label, &snapshot, &indices, ascii);
            let _ = err_handle.flush();
            ExitCode::from(2)
        }
        AppMatchOutcome::NotFound {
            suggestions,
            wayland_active,
            wayland_processes,
        } => {
            let stderr = std::io::stderr();
            let mut err_handle = stderr.lock();
            let _ = write_not_found_report(
                &mut err_handle,
                &label,
                &suggestions,
                wayland_active,
                &wayland_processes,
                lang,
                cli.debug,
            );
            let _ = err_handle.flush();
            ExitCode::from(2)
        }
    }
}

fn run_interactive_tui(
    cli: &Cli,
    use_color: bool,
    ascii: bool,
    lang: Language,
    log_buffer: &DebugLogBuffer,
) -> ExitCode {
    let target = build_connection_target(cli.display.as_deref(), cli.xauthority.as_deref());
    let backend = match X11Backend::connect(target) {
        Ok(b) => b,
        Err(err) => {
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
            return ExitCode::FAILURE;
        }
    };

    let mut controller = SessionController::new(backend, lang);
    if cli.leaks_only {
        let ls = controller.list_state_mut();
        ls.leaks_only = true;
        ls.hide_self = true;
    }

    let snapshot = match controller.refresh_list_manual() {
        Ok(s) => s.clone(),
        Err(err) => {
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
            return ExitCode::FAILURE;
        }
    };

    let mut initial_conflict: Option<(String, Vec<u32>)> = None;
    let has_selection = cli.app.is_some() || cli.pid.is_some() || cli.id.is_some();

    if has_selection {
        let query = AppMatchQuery {
            name: cli.app.clone(),
            pid: cli.pid,
            client_id: cli.id,
        };
        let label = query
            .name
            .clone()
            .or_else(|| query.pid.map(|p| format!("pid:{p}")))
            .or_else(|| query.client_id.map(format_client_id))
            .unwrap_or_default();

        match match_app_in_snapshot(&snapshot, &query) {
            AppMatchOutcome::Single(idx) => {
                let cid = snapshot.clients[idx].client_id;
                let _ = controller.enter_watch(cid, Instant::now());
            }
            AppMatchOutcome::Conflict(indices) => {
                let ids: Vec<u32> = indices
                    .iter()
                    .map(|&i| snapshot.clients[i].client_id)
                    .collect();
                initial_conflict = Some((label, ids));
            }
            AppMatchOutcome::NotFound {
                suggestions,
                wayland_active,
                wayland_processes,
            } => {
                let stderr = std::io::stderr();
                let mut err_handle = stderr.lock();
                let _ = write_not_found_report(
                    &mut err_handle,
                    &label,
                    &suggestions,
                    wayland_active,
                    &wayland_processes,
                    lang,
                    cli.debug,
                );
                let _ = err_handle.flush();
                return ExitCode::from(2);
            }
        }
    }

    let shutdown = match register_shutdown_signals() {
        Ok(flag) => flag,
        Err(err) => {
            let report = InspectorError::io("register signal handlers", None, err).to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
            return ExitCode::FAILURE;
        }
    };

    let mut guard = match TerminalGuard::enter() {
        Ok(g) => g,
        Err(err) => {
            let report = InspectorError::io("initialize terminal TUI", None, err).to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
            return ExitCode::FAILURE;
        }
    };

    let initial_ssh_warn = ssh_forward_warning(&discover_displays());
    let opts = TuiOptions {
        use_color,
        ascii,
        show_debug: cli.debug,
        default_output_path: cli.output.clone(),
        initial_conflict,
        xauthority: cli.xauthority.clone(),
        initial_status: initial_ssh_warn,
        trace_xid: cli.trace_xid,
    };

    let res = run_tui_loop_with_switcher(
        guard.terminal_mut(),
        &mut controller,
        log_buffer,
        opts,
        shutdown,
        |target| X11Backend::connect(target.clone()),
    );
    drop(guard);

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let report = InspectorError::io("TUI event loop", None, err).to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, cli.debug));
            ExitCode::FAILURE
        }
    }
}

fn run_test_app_subcommand(
    sub: &TestAppArgs,
    display: Option<String>,
    debug: bool,
    lang: Language,
) -> ExitCode {
    if sub.list {
        let mut out = String::from("Available test-app scenarios:\n");
        for &scenario in TestAppScenario::ALL {
            out.push_str(&format!(
                "  {:<26} [{:<13}] {}\n",
                scenario.as_str(),
                scenario.category().as_str(),
                scenario.description()
            ));
        }
        let _ = write_stdout_safe(&out);
        return ExitCode::SUCCESS;
    }

    if let Some(xid) = sub.cleanup_xid {
        match cleanup_retained_client(display.as_deref(), xid) {
            Ok(()) => {
                let _ = write_stdout_safe(&format!(
                    "Cleaned up retained client slot {} on display {}\n",
                    format_client_id(xid),
                    display.as_deref().unwrap_or("<env>")
                ));
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                let report = err.to_report(lang);
                let _ = write_stderr_safe(&report.format_human(lang, debug));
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
        let _ = write_stderr_safe(&report.format_human(lang, debug));
        return ExitCode::from(2);
    };

    let Some(scenario) = TestAppScenario::parse(scenario_name) else {
        let err = InspectorError::Config {
            detail: format!(
                "unknown test-app scenario '{scenario_name}' (run 'display-inspector test-app --list')"
            ),
        };
        let report = err.to_report(lang);
        let _ = write_stderr_safe(&report.format_human(lang, debug));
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
            let _ = write_stdout_safe(&summary.format_human());
            ExitCode::SUCCESS
        }
        Err(err) => {
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, debug));
            ExitCode::FAILURE
        }
    }
}

fn run_demo_leak_subcommand(
    sub: &DemoLeakArgs,
    display: Option<String>,
    debug: bool,
    lang: Language,
) -> ExitCode {
    if let Some(hold_secs) = sub.internal_hold_fd_seconds {
        let shutdown = register_shutdown_signals()
            .unwrap_or_else(|_| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let deadline = Instant::now() + std::time::Duration::from_secs(hold_secs);
        while !shutdown.load(std::sync::atomic::Ordering::Relaxed) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(std::time::Duration::from_millis(50)));
        }
        return ExitCode::SUCCESS;
    }

    if let Some(xid) = sub.cleanup_xid {
        match cleanup_retained_client(display.as_deref(), xid) {
            Ok(()) => {
                let _ = write_stdout_safe(&format!(
                    "[{}] Cleaned up retained client slot {} on display {}\n",
                    current_local_timestamp().local_formatted,
                    format_client_id(xid),
                    display.as_deref().unwrap_or("<env>")
                ));
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                let report = err.to_report(lang);
                let _ = write_stderr_safe(&report.format_human(lang, debug));
                return ExitCode::FAILURE;
            }
        }
    }

    let Some(resource) = DemoLeakResource::parse(&sub.resource) else {
        let err = InspectorError::Config {
            detail: format!(
                "unknown demo-leak --resource '{}' (expected: cursor, pixmap, gc, window, mixed)",
                sub.resource
            ),
        };
        let report = err.to_report(lang);
        let _ = write_stderr_safe(&report.format_human(lang, debug));
        return ExitCode::from(2);
    };

    let cfg = DemoLeakConfig {
        display,
        resource,
        count: sub.count,
        rate: sub.rate,
        pixmap_width: sub.pixmap_size.0,
        pixmap_height: sub.pixmap_size.1,
        staircase_interval_secs: sub.staircase_interval_secs,
        hold_seconds: sub.hold_seconds,
        retain_after_exit: sub.retain_after_exit,
        inherit_fd_seconds: sub.inherit_fd_seconds,
        cleanup: sub.cleanup,
        allow_large: sub.allow_large,
    };

    let shutdown = match register_shutdown_signals() {
        Ok(flag) => flag,
        Err(err) => {
            let report = InspectorError::io("register signal handlers", None, err).to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, debug));
            return ExitCode::FAILURE;
        }
    };

    let mut on_line = |line: &str| {
        let _ = write_stdout_safe(&format!("{line}\n"));
    };

    match run_demo_leak(&cfg, &shutdown, &mut on_line) {
        Ok(_summary) => ExitCode::SUCCESS,
        Err(err) => {
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, debug));
            ExitCode::FAILURE
        }
    }
}

fn build_connection_target(display: Option<&str>, xauthority: Option<&Path>) -> ConnectionTarget {
    ConnectionTarget {
        display: display.map(str::to_owned),
        xauthority: xauthority.map(Path::to_path_buf),
        ..ConnectionTarget::default()
    }
}

fn run_probe_display(
    display: Option<String>,
    xauthority: Option<std::path::PathBuf>,
    debug: bool,
    lang: Language,
    log_buffer: &DebugLogBuffer,
) -> ExitCode {
    let target = build_connection_target(display.as_deref(), xauthority.as_deref());
    let mut backend = match X11Backend::connect(target) {
        Ok(b) => b,
        Err(err) => {
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, debug));
            return ExitCode::FAILURE;
        }
    };

    let snapshot = match backend.poll_clients() {
        Ok(s) => s,
        Err(err) => {
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, debug));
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

    let mut out = format!(
        "[{}] Display Probe: {} ({}) | Clients: {} | Objects: {} | Pixmap Mem: {} | Leaks: {} | Poll: {} ms\n",
        snapshot.server.timestamp,
        snapshot.server.display.as_deref().unwrap_or("<unset>"),
        snapshot.server.kind.as_str(),
        snapshot.clients.len(),
        total_objects,
        format_bytes_compact(total_pixmap_bytes),
        leak_count,
        snapshot.server.poll_duration_ms,
    );
    out.push_str(&format!(
        "{:<10} {:<8} {:<26} {:<14} {:>8} {:>10} {:<15}\n",
        "CLIENT_ID", "PID", "APP_NAME", "STATUS", "OBJECTS", "PIXMAP_MEM", "LEAK_VERDICT"
    ));
    for client in &snapshot.clients {
        let pid_str = client.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
        let name = sanitize_display_text(&client.display_name());
        out.push_str(&format!(
            "{:<10} {:<8} {:<26} {:<14} {:>8} {:>10} {:<15}\n",
            format_client_id(client.client_id),
            pid_str,
            name,
            client.process_status.as_str(),
            client.total_objects,
            format_bytes_compact(client.pixmap_bytes),
            client.leak_status.as_str(),
        ));
    }

    if debug {
        out.push_str(&format!(
            "--- Server Extensions ---\n  XRes: {:?} | RECORD: {} | RandR: {} | SHM: {} | XFixes: {} | Render: {}\n",
            snapshot.server.extensions.xres_version,
            snapshot.server.extensions.has_record,
            snapshot.server.extensions.has_randr,
            snapshot.server.extensions.has_shm,
            snapshot.server.extensions.has_xfixes,
            snapshot.server.extensions.has_render,
        ));
        for warning in &snapshot.server.warnings {
            out.push_str(&format!("  warning: {warning}\n"));
        }
        out.push_str(&format!("--- {} ---\n", t(lang, TextKey::DebugPanelTitle)));
        for entry in log_buffer.snapshot_newest_first() {
            out.push_str(&entry.format_line());
            out.push('\n');
        }
    }

    let _ = write_stdout_safe(&out);
    ExitCode::SUCCESS
}

#[allow(clippy::too_many_arguments)]
fn run_inspect_visual(
    display: Option<String>,
    xauthority: Option<std::path::PathBuf>,
    app: Option<String>,
    pid: Option<u32>,
    client_id: Option<u32>,
    dump_dir: Option<&Path>,
    only_leaking: bool,
    debug: bool,
    ascii: bool,
    lang: Language,
) -> ExitCode {
    let target = build_connection_target(display.as_deref(), xauthority.as_deref());
    let mut backend = match X11Backend::connect(target) {
        Ok(b) => b,
        Err(err) => {
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, debug));
            return ExitCode::FAILURE;
        }
    };

    let selected_id = match (client_id, app.as_deref(), pid) {
        (Some(id), None, None) => id,
        (_, Some(_), _) | (_, _, Some(_)) => {
            let snap = match backend.poll_clients() {
                Ok(s) => s,
                Err(err) => {
                    let report = err.to_report(lang);
                    let _ = write_stderr_safe(&report.format_human(lang, debug));
                    return ExitCode::FAILURE;
                }
            };
            let query = AppMatchQuery {
                name: app.clone(),
                pid,
                client_id,
            };
            let label = query
                .name
                .clone()
                .or_else(|| query.pid.map(|p| format!("pid:{p}")))
                .or_else(|| query.client_id.map(format_client_id))
                .unwrap_or_default();
            match match_app_in_snapshot(&snap, &query) {
                AppMatchOutcome::Single(idx) => snap.clients[idx].client_id,
                AppMatchOutcome::Conflict(indices) => {
                    let stderr = std::io::stderr();
                    let mut err_handle = stderr.lock();
                    let _ = write_conflict_table(&mut err_handle, &label, &snap, &indices, ascii);
                    let _ = err_handle.flush();
                    return ExitCode::from(2);
                }
                AppMatchOutcome::NotFound {
                    suggestions,
                    wayland_active,
                    wayland_processes,
                } => {
                    let stderr = std::io::stderr();
                    let mut err_handle = stderr.lock();
                    let _ = write_not_found_report(
                        &mut err_handle,
                        &label,
                        &suggestions,
                        wayland_active,
                        &wayland_processes,
                        lang,
                        debug,
                    );
                    let _ = err_handle.flush();
                    return ExitCode::from(2);
                }
            }
        }
        (None, None, None) => match backend.poll_clients() {
            Ok(snap) => match snap
                .clients
                .iter()
                .find(|c| !c.is_self)
                .or_else(|| snap.clients.first())
            {
                Some(c) => c.client_id,
                None => {
                    let _ =
                        write_stderr_safe("No active display clients found to inspect visually.\n");
                    return ExitCode::FAILURE;
                }
            },
            Err(err) => {
                let report = err.to_report(lang);
                let _ = write_stderr_safe(&report.format_human(lang, debug));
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
            let mut out = snapshot.format_human(debug);
            if let Some(dir) = dump_dir {
                if let Err(err) = std::fs::create_dir_all(dir) {
                    let report = InspectorError::io(
                        "create --dump-visual directory",
                        Some(dir.to_path_buf()),
                        err,
                    )
                    .to_report(lang);
                    let _ = write_stderr_safe(&report.format_human(lang, debug));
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
                out.push_str(&format!(
                    "Saved {saved} captured PNG image(s) to {}\n",
                    dir.display()
                ));
            }
            let _ = write_stdout_safe(&out);
            ExitCode::SUCCESS
        }
        Ok(None) => {
            let _ = write_stderr_safe(&format!(
                "Client {} was not found on the display server.\n",
                format_client_id(selected_id)
            ));
            ExitCode::FAILURE
        }
        Err(err) => {
            let report = err.to_report(lang);
            let _ = write_stderr_safe(&report.format_human(lang, debug));
            ExitCode::FAILURE
        }
    }
}

fn write_list_diff_section(writer: &mut impl Write, diff: &ListDiff) {
    let _ = writeln!(writer);
    let _ = writeln!(writer, "--- Baseline vs Current (Client List) ---");
    let _ = writeln!(writer, "{}", format_list_diff_summary(diff));
    let _ = writeln!(
        writer,
        "{:<24} {:>7} {:<10} {:<9} {:>8} {:>8} {:>10} {:>12}",
        "APP_NAME", "PID", "CLIENT_ID", "DIFF", "BASE", "CURRENT", "Δ vs BASE", "MEM Δ"
    );
    for row in &diff.rows {
        let pid_str = row.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
        let _ = writeln!(
            writer,
            "{:<24} {:>7} {:<10} {:<9} {:>8} {:>8} {:>10} {:>12}",
            sanitize_display_text(&row.app_name),
            pid_str,
            format_client_id(row.client_id),
            row.status.as_str(),
            row.base_objects,
            row.current_objects,
            format_signed_i64(row.delta_objects),
            format_signed_bytes_i64(row.delta_bytes),
        );
    }
}

fn write_app_diff_section(writer: &mut impl Write, diff: &AppDiff) {
    let _ = writeln!(writer);
    let _ = writeln!(writer, "--- Baseline vs Current Comparison ---");
    let _ = write!(writer, "{}", diff.format_text_section(false));
}
