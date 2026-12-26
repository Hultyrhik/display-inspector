//! Non-interactive QA/CI Watchdog runner (task 018).
//!
//! Coordinates waiting for the target application, 1-second monotonic polling,
//! warmup baseline capture, post-exit grace check for `OrphanedLeak`, policy
//! evaluation, and guaranteed artifact saving (`-o`, `--export-bundle`, `--junit-xml`)
//! even when thresholds fail, `--max-wait-seconds` expires, or `SIGINT`/`SIGTERM` arrives.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use display_inspector_core::{
    evaluate_watchdog_policy, format_client_id, BaselineSnapshot, ConnectionTarget, DebugLogBuffer,
    ExportFormat, InspectorError, Language, LeakStatus, ProcessStatus, SessionController,
    WatchdogBaseline, WatchdogDuration, WatchdogExitCode, WatchdogObservation, WatchdogPolicy,
    X11Backend,
};

use super::args::Cli;
use super::match_app::{match_app_in_snapshot, AppMatchOutcome, AppMatchQuery};
use super::render_once::{write_conflict_table, write_not_found_report};
use super::terminal::{register_shutdown_signals, write_stderr_safe, write_stdout_safe};

/// Interval used while polling for an app to appear during `--wait-for-app-secs`.
const WAIT_FOR_APP_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Returns true when Watchdog CLI mode is active.
#[must_use]
pub fn is_watchdog_mode(cli: &Cli) -> bool {
    cli.watch_seconds.is_some() || cli.until_exit
}

/// Executes the QA/CI Watchdog workflow and returns the standardized exit code.
pub fn run_watchdog(
    cli: &Cli,
    ascii: bool,
    lang: Language,
    log_buffer: &DebugLogBuffer,
) -> ExitCode {
    let duration = if let Some(secs) = cli.watch_seconds {
        WatchdogDuration::FixedSeconds(secs)
    } else {
        WatchdogDuration::UntilExit {
            max_wait_seconds: cli.max_wait_seconds,
            post_exit_grace_secs: cli.post_exit_grace_secs,
        }
    };

    let policy = WatchdogPolicy {
        fail_on_leak: cli.fail_on_leak,
        warmup_seconds: cli.warmup_seconds,
        max_objects: cli.max_objects,
        max_object_growth: cli.max_object_growth,
        max_memory_mb: cli.max_memory_mb,
        max_memory_growth_mb: cli.max_memory_growth_mb,
        max_resources: cli.max_resource.clone(),
        max_resource_growth: cli.max_resource_growth.clone(),
    };

    let loaded_baseline = if let Some(path) = cli.baseline_file.as_deref() {
        match BaselineSnapshot::load_from_file(path) {
            Ok(snap) => {
                let Some(wb) = WatchdogBaseline::from_baseline_snapshot(
                    &snap,
                    format!("file:{}", path.display()),
                ) else {
                    let err = InspectorError::Config {
                        detail: format!(
                            "baseline file '{}' does not contain an application snapshot (expected an app-level baseline)",
                            path.display()
                        ),
                    };
                    let _ = write_stderr_safe(&err.to_report(lang).format_human(lang, cli.debug));
                    return ExitCode::from(WatchdogExitCode::SystemError.code());
                };
                Some((snap, wb))
            }
            Err(err) => {
                let _ = write_stderr_safe(&err.to_report(lang).format_human(lang, cli.debug));
                return ExitCode::from(WatchdogExitCode::SystemError.code());
            }
        }
    } else {
        None
    };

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

    let shutdown = match register_shutdown_signals() {
        Ok(flag) => flag,
        Err(err) => {
            let wrapped = InspectorError::io("register signal handlers", None, err);
            let _ = write_stderr_safe(&wrapped.to_report(lang).format_human(lang, cli.debug));
            return ExitCode::from(WatchdogExitCode::SystemError.code());
        }
    };

    let target = ConnectionTarget {
        display: cli.display.clone(),
        xauthority: cli.xauthority.clone(),
        ..ConnectionTarget::default()
    };
    let backend = match X11Backend::connect(target) {
        Ok(b) => b,
        Err(err) => {
            let _ = write_stderr_safe(&err.to_report(lang).format_human(lang, cli.debug));
            return ExitCode::from(WatchdogExitCode::SystemError.code());
        }
    };

    let mut controller = SessionController::new(backend, lang);

    // Phase 1: Wait for the target application to appear.
    let (client_id, app_name, pid) = match wait_for_target_app(
        &mut controller,
        &query,
        &label,
        cli.wait_for_app_secs,
        ascii,
        lang,
        cli.debug,
        &shutdown,
    ) {
        WaitOutcome::Found {
            client_id,
            app_name,
            pid,
        } => (client_id, app_name, pid),
        WaitOutcome::Interrupted => {
            return ExitCode::from(WatchdogExitCode::Interrupted.code());
        }
        WaitOutcome::Exit(code) => return code,
    };

    if let Some((snap, _)) = &loaded_baseline {
        controller.set_baseline(snap.clone());
    }

    // Phase 2: Enter watch mode and poll on a 1s monotonic schedule.
    let start = Instant::now();
    if let Err(err) = controller.enter_watch(client_id, start) {
        let _ = write_stderr_safe(&err.to_report(lang).format_human(lang, cli.debug));
        return ExitCode::from(WatchdogExitCode::SystemError.code());
    }

    let mut obs = WatchdogObservation {
        app_name,
        client_id,
        pid,
        duration_secs: 0,
        samples_collected: 0,
        warmup_seconds: policy.warmup_seconds,
        post_exit_grace_secs: match duration {
            WatchdogDuration::UntilExit {
                post_exit_grace_secs,
                ..
            } => post_exit_grace_secs,
            WatchdogDuration::FixedSeconds(_) => 0,
        },
        process_exited: false,
        timed_out: false,
        interrupted: false,
        baseline: loaded_baseline.as_ref().map(|(_, wb)| wb.clone()),
        peak_objects: 0,
        final_objects: 0,
        peak_memory_bytes: 0,
        final_memory_bytes: 0,
        worst_leak_status: LeakStatus::Ok,
        final_leak_status: LeakStatus::Ok,
        final_resource_counts: BTreeMap::new(),
        peak_resource_counts: BTreeMap::new(),
    };

    // Capture initial sample recorded by enter_watch.
    record_current_sample(&controller, &mut obs, &policy, start.elapsed().as_secs());

    let mut exit_detected_at: Option<Instant> = if obs.process_exited {
        Some(Instant::now())
    } else {
        None
    };

    loop {
        if shutdown.load(Ordering::Relaxed) {
            obs.interrupted = true;
            break;
        }

        let now = Instant::now();
        let elapsed_secs = now.duration_since(start).as_secs();
        let _ = elapsed_secs;

        // Check stop conditions.
        match duration {
            WatchdogDuration::FixedSeconds(limit) => {
                if now.duration_since(start) >= Duration::from_secs(limit) {
                    break;
                }
            }
            WatchdogDuration::UntilExit {
                max_wait_seconds,
                post_exit_grace_secs,
            } => {
                if let Some(exited_at) = exit_detected_at {
                    if now.duration_since(exited_at) >= Duration::from_secs(post_exit_grace_secs) {
                        break;
                    }
                } else if let Some(max_wait) = max_wait_seconds {
                    if now.duration_since(start) >= Duration::from_secs(max_wait) {
                        obs.timed_out = true;
                        break;
                    }
                }
            }
        }

        // Sleep until the next scheduled 1s tick in small chunks so SIGINT/SIGTERM respond quickly.
        if let Some(deadline) = controller.next_poll_deadline() {
            if !sleep_until_or_shutdown(deadline, &shutdown) {
                obs.interrupted = true;
                break;
            }
        } else {
            // If disconnected and waiting out post-exit grace period, still keep ticking.
            if !sleep_until_or_shutdown(Instant::now() + Duration::from_secs(1), &shutdown) {
                obs.interrupted = true;
                break;
            }
        }

        let tick_now = Instant::now();
        let tick_elapsed = tick_now.duration_since(start).as_secs();
        let poll_result = controller.poll_watch_if_due(tick_now);
        match poll_result {
            Some(Ok(outcome)) => {
                if outcome.process_exited {
                    obs.process_exited = true;
                    if exit_detected_at.is_none() {
                        exit_detected_at = Some(tick_now);
                    }
                    // Double-check the client list to capture any OrphanedLeak retained after exit.
                    inspect_client_list_for_orphan(
                        &mut controller,
                        client_id,
                        &mut obs,
                        &mut exit_detected_at,
                        tick_now,
                    );
                } else {
                    record_current_sample(&controller, &mut obs, &policy, tick_elapsed);
                    if obs.process_exited && exit_detected_at.is_none() {
                        exit_detected_at = Some(tick_now);
                    }
                }
            }
            Some(Err(_)) => {
                // Backend read error while watching — treat as exited/disconnected for grace check.
                if exit_detected_at.is_none() {
                    obs.process_exited = true;
                    exit_detected_at = Some(tick_now);
                }
            }
            None => {
                // In post-exit grace period (watch disconnected), keep probing list for retained leaks.
                if exit_detected_at.is_some() {
                    inspect_client_list_for_orphan(
                        &mut controller,
                        client_id,
                        &mut obs,
                        &mut exit_detected_at,
                        tick_now,
                    );
                }
            }
        }
    }

    obs.duration_secs = start.elapsed().as_secs();

    // Final post-exit orphan check if the client still has a slot on the X server.
    if !obs.interrupted {
        if let Ok(list) = controller.refresh_list_manual() {
            if let Some(summary) = list.clients.iter().find(|c| c.client_id == client_id) {
                obs.final_objects = summary.total_objects;
                obs.final_memory_bytes = summary.total_estimated_bytes;
                obs.final_leak_status = summary.leak_status;
                if summary.leak_status > obs.worst_leak_status {
                    obs.worst_leak_status = summary.leak_status;
                }
                if is_exited_status(summary.process_status)
                    || summary.leak_status == LeakStatus::OrphanedLeak
                {
                    obs.process_exited = true;
                }
                if let Some(detail) = list.details_by_client.get(&client_id) {
                    obs.record_resources(&detail.resources);
                }
            } else if obs.process_exited {
                // Client exited and freed all X11 resources (no retained slot remains).
                obs.final_objects = 0;
                obs.final_memory_bytes = 0;
                obs.final_leak_status = LeakStatus::Ok;
            }
        }
    }

    let report = evaluate_watchdog_policy(&policy, &obs);

    // Phase 3: Guaranteed artifact persistence (even on FAIL, TIMEOUT, or SIGINT/SIGTERM).
    let mut write_error = false;
    if let Some(out_path) = cli.output.as_deref() {
        let fmt = cli
            .format
            .map(ExportFormat::from)
            .unwrap_or_else(|| ExportFormat::from_path(out_path));
        if let Err(err) = controller.export_history(out_path, fmt, cli.anonymize) {
            let _ = write_stderr_safe(&err.to_report(lang).format_human(lang, cli.debug));
            write_error = true;
        }
    }

    if let Some(bundle_path) = cli.export_bundle.as_deref() {
        let debug_logs: Vec<String> = log_buffer
            .snapshot_newest_first()
            .into_iter()
            .map(|e| e.format_line())
            .collect();
        if let Err(err) =
            controller.export_diagnostic_bundle(bundle_path, debug_logs, cli.anonymize)
        {
            let _ = write_stderr_safe(&err.to_report(lang).format_human(lang, cli.debug));
            write_error = true;
        }
    }

    if let Some(junit_path) = cli.junit_xml.as_deref() {
        if let Err(err) = report.write_junit_xml(junit_path) {
            let _ = write_stderr_safe(&err.to_report(lang).format_human(lang, cli.debug));
            write_error = true;
        }
    }

    let _ = write_stdout_safe(&report.format_human(cli.quiet));

    if write_error && report.exit_code == WatchdogExitCode::Pass {
        return ExitCode::from(WatchdogExitCode::SystemError.code());
    }
    ExitCode::from(report.exit_code.code())
}

fn inspect_client_list_for_orphan(
    controller: &mut SessionController<X11Backend>,
    client_id: u32,
    obs: &mut WatchdogObservation,
    exit_detected_at: &mut Option<Instant>,
    now: Instant,
) {
    if let Ok(list) = controller.refresh_list_manual() {
        if let Some(summary) = list.clients.iter().find(|c| c.client_id == client_id) {
            obs.final_objects = summary.total_objects;
            obs.final_memory_bytes = summary.total_estimated_bytes;
            obs.final_leak_status = summary.leak_status;
            if summary.leak_status > obs.worst_leak_status {
                obs.worst_leak_status = summary.leak_status;
            }
            if is_exited_status(summary.process_status)
                || summary.leak_status == LeakStatus::OrphanedLeak
            {
                obs.process_exited = true;
                if exit_detected_at.is_none() {
                    *exit_detected_at = Some(now);
                }
            }
            if let Some(detail) = list.details_by_client.get(&client_id) {
                obs.record_resources(&detail.resources);
            }
        } else {
            obs.process_exited = true;
            if exit_detected_at.is_none() {
                *exit_detected_at = Some(now);
            }
        }
    }
}

fn record_current_sample(
    controller: &SessionController<X11Backend>,
    obs: &mut WatchdogObservation,
    policy: &WatchdogPolicy,
    elapsed_secs: u64,
) {
    let history = controller.history();
    let Some(record) = history.latest() else {
        return;
    };

    let in_warmup = elapsed_secs < policy.warmup_seconds;
    obs.samples_collected = history.len();
    obs.final_objects = record.total_objects;
    obs.final_memory_bytes = record.total_estimated_bytes;
    obs.final_leak_status = record.leak_status;
    obs.record_tick_resources(record, history.registry(), !in_warmup);

    if is_exited_status(record.process_status) || record.leak_status == LeakStatus::OrphanedLeak {
        obs.process_exited = true;
    }

    if !in_warmup {
        if obs.baseline.is_none() {
            let label = if policy.warmup_seconds > 0 {
                format!("warmup({}s)", policy.warmup_seconds)
            } else {
                "first-sample".to_owned()
            };
            obs.baseline = Some(WatchdogBaseline::from_tick_record(
                record,
                history.registry(),
                label,
            ));
        }
        if record.total_objects > obs.peak_objects {
            obs.peak_objects = record.total_objects;
        }
        if record.total_estimated_bytes > obs.peak_memory_bytes {
            obs.peak_memory_bytes = record.total_estimated_bytes;
        }
        if record.leak_status > obs.worst_leak_status {
            obs.worst_leak_status = record.leak_status;
        }
    }
}

fn is_exited_status(status: ProcessStatus) -> bool {
    matches!(
        status,
        ProcessStatus::ExitedOrphaned | ProcessStatus::Zombie
    )
}

fn sleep_until_or_shutdown(deadline: Instant, shutdown: &Arc<AtomicBool>) -> bool {
    loop {
        if shutdown.load(Ordering::Relaxed) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let step = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(50));
        thread::sleep(step);
    }
}

enum WaitOutcome {
    Found {
        client_id: u32,
        app_name: String,
        pid: Option<u32>,
    },
    Interrupted,
    Exit(ExitCode),
}

#[allow(clippy::too_many_arguments)]
fn wait_for_target_app(
    controller: &mut SessionController<X11Backend>,
    query: &AppMatchQuery,
    label: &str,
    wait_for_app_secs: Option<u64>,
    ascii: bool,
    lang: Language,
    debug: bool,
    shutdown: &Arc<AtomicBool>,
) -> WaitOutcome {
    let deadline = wait_for_app_secs.map(|s| Instant::now() + Duration::from_secs(s));

    loop {
        if shutdown.load(Ordering::Relaxed) {
            return WaitOutcome::Interrupted;
        }

        let snapshot = match controller.refresh_list_manual() {
            Ok(s) => s.clone(),
            Err(err) => {
                let _ = write_stderr_safe(&err.to_report(lang).format_human(lang, debug));
                return WaitOutcome::Exit(ExitCode::from(WatchdogExitCode::SystemError.code()));
            }
        };

        match match_app_in_snapshot(&snapshot, query) {
            AppMatchOutcome::Single(idx) => {
                let c = &snapshot.clients[idx];
                return WaitOutcome::Found {
                    client_id: c.client_id,
                    app_name: c.display_name(),
                    pid: c.pid,
                };
            }
            AppMatchOutcome::Conflict(indices) => {
                let stderr = std::io::stderr();
                let mut err_handle = stderr.lock();
                let _ = write_conflict_table(&mut err_handle, label, &snapshot, &indices, ascii);
                return WaitOutcome::Exit(ExitCode::from(WatchdogExitCode::InvalidArgs.code()));
            }
            AppMatchOutcome::NotFound {
                suggestions,
                wayland_active,
                wayland_processes,
            } => {
                let can_retry = deadline.is_some_and(|d| Instant::now() < d);
                if can_retry {
                    if !sleep_until_or_shutdown(
                        Instant::now() + WAIT_FOR_APP_POLL_INTERVAL,
                        shutdown,
                    ) {
                        return WaitOutcome::Interrupted;
                    }
                    continue;
                }
                let stderr = std::io::stderr();
                let mut err_handle = stderr.lock();
                let _ = write_not_found_report(
                    &mut err_handle,
                    label,
                    &suggestions,
                    wayland_active,
                    &wayland_processes,
                    lang,
                    debug,
                );
                return WaitOutcome::Exit(ExitCode::from(WatchdogExitCode::InvalidArgs.code()));
            }
        }
    }
}

/// Validates Watchdog-specific CLI argument combinations (returns `Err` for exit code 2).
pub fn validate_watchdog_args(cli: &Cli) -> Result<(), String> {
    if !is_watchdog_mode(cli) {
        return Ok(());
    }
    if cli.app.is_none() && cli.pid.is_none() && cli.id.is_none() {
        return Err(
            "Watchdog mode (--watch-seconds / --until-exit) requires a target selector (-a/--app, -p/--pid, or -i/--id)"
                .to_owned(),
        );
    }
    if let Some(secs) = cli.watch_seconds {
        if secs == 0 {
            return Err("--watch-seconds must be >= 1".to_owned());
        }
    }
    if let Some(path) = cli.junit_xml.as_deref() {
        let _ = PathBuf::from(Path::new(path));
    }
    Ok(())
}
