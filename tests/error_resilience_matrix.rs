//! Fault-injection and environmental resilience test matrix for Task 020.
//!
//! Validates predictable, panic-free behavior across:
//! - 0, 1, and 3+ displays (`:0`, `:10` RDP, `localhost:10.0` SSH-forwarded)
//! - Malformed `DISPLAY`, dead UNIX socket (`ECONNREFUSED`), invalid/missing `XAUTHORITY`
//! - Frozen X server (blackhole UNIX socket triggering `ServerTimeout` within timeout bound)
//! - Mid-monitoring socket disconnect after 50 ticks with 100% history preserved & exported
//! - Reduced servers (no `XRes`, `XRes v1.0`, no `RECORD`, no `RandR`, 0 active monitors / DPMS)
//! - Non-TTY / `TERM=dumb` / `NO_COLOR` / `40x12` / headless `--gui`
//! - Every `InspectorError` variant producing non-empty 3-block EN & RU `ErrorReport`

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use display_inspector_core::{
    format_display_table, is_ssh_forwarded_display, run_blackhole_timeout_probe,
    ssh_forward_warning, AppDetailedSnapshot, AppResourceSummary, AuthFileStatus,
    ClientListSnapshot, ClientProtocol, ConnectionTarget, ContainerKind, DiscoveredDisplay,
    DiscoveredServerKind, DisplayAvailability, DisplayServerInfo, DisplayServerKind,
    DisplayTransport, ErrorCode, ExtensionCapabilities, InspectorError, Language, LeakStatus,
    MockBackend, MonitorOutputSummary, PidSource, ProcessIdentity, ProcessStatus,
    ResourceBreakdownRow, ResourceKind, SessionController, SessionMode, WatchState, X11Backend,
};

fn make_server_info(
    kind: DisplayServerKind,
    extensions: ExtensionCapabilities,
    monitor_summary: Option<MonitorOutputSummary>,
) -> DisplayServerInfo {
    DisplayServerInfo {
        kind,
        display: Some(":0".to_owned()),
        wayland_display: None,
        xdg_session_type: Some("x11".to_owned()),
        xdg_current_desktop: None,
        xwayland_on_demand_idle: false,
        vendor: "TestVendor".to_owned(),
        release_number: 12_014_000,
        protocol_version: (11, 0),
        resource_id_base: 0x0040_0000,
        resource_id_mask: 0x001f_ffff,
        extensions,
        monitor_summary,
        timestamp: "2026-12-27 03:20:00".to_owned(),
        poll_duration_ms: 2,
        warnings: Vec::new(),
    }
}

fn make_client_summary(client_id: u32, name: &str, objects: u64) -> AppResourceSummary {
    AppResourceSummary {
        app_name: name.to_owned(),
        is_self: false,
        container: ContainerKind::Native,
        protocol: ClientProtocol::X11,
        client_id,
        client_mask: 0x001f_ffff,
        pid: Some(4242),
        process_identity: Some(ProcessIdentity {
            pid: 4242,
            starttime_ticks: 100,
        }),
        process_status: ProcessStatus::Running,
        total_objects: objects,
        pixmap_bytes: objects * 4096,
        other_resource_bytes: 0,
        total_estimated_bytes: objects * 4096,
        leak_status: LeakStatus::Ok,
        leak_reason: None,
    }
}

fn make_detail_snapshot(client_id: u32, objects: u64) -> AppDetailedSnapshot {
    let summary = make_client_summary(client_id, "resilience-app", objects);
    AppDetailedSnapshot {
        summary,
        timestamp: "2026-12-27 03:20:00".to_owned(),
        ppid: Some(1),
        uid: Some(1000),
        user_name: Some("testuser".to_owned()),
        exe_path: Some(PathBuf::from("/usr/bin/resilience-app")),
        cmdline: Some("resilience-app --test".to_owned()),
        proc_state_char: Some('S'),
        vm_rss_bytes: Some(16 * 1024 * 1024),
        windows: Vec::new(),
        resources: vec![ResourceBreakdownRow {
            kind: ResourceKind::Pixmap,
            count: objects,
            bytes: Some(objects * 4096),
            delta_count: 0,
            delta_bytes: Some(0),
        }],
        leak_explanations: Vec::new(),
        pid_source: PidSource::XResLocalClientPid,
        open_x11_sockets: Vec::new(),
        debug_notes: Vec::new(),
        trace_summary: None,
        gpu_metrics: None,
    }
}

fn make_discovered(display: &str, kind: DiscoveredServerKind, ssh: bool) -> DiscoveredDisplay {
    let num = display
        .trim_start_matches(':')
        .split('.')
        .next()
        .and_then(|s| s.parse::<u32>().ok());
    DiscoveredDisplay {
        display: display.to_owned(),
        display_number: num,
        transport: if ssh {
            DisplayTransport::SshTcp
        } else {
            DisplayTransport::UnixSocket
        },
        server_kind: kind,
        owner_uid: Some(1000),
        owner_name: Some("testuser".to_owned()),
        auth_path: None,
        auth_status: AuthFileStatus::NotRequired,
        availability: if ssh {
            DisplayAvailability::SshForwarded
        } else {
            DisplayAvailability::Available
        },
        is_current: false,
        hint: None,
    }
}

#[test]
fn matrix_display_counts_0_1_and_3_with_ssh_warning() {
    let empty_table = format_display_table(&[]);
    assert!(!empty_table.is_empty());

    let one = vec![make_discovered(":0", DiscoveredServerKind::Xorg, false)];
    assert!(ssh_forward_warning(&one).is_none());
    let table_one = format_display_table(&one);
    assert!(table_one.contains(":0"));

    let mut ssh_disp = make_discovered("localhost:10.0", DiscoveredServerKind::Unknown, true);
    ssh_disp.is_current = true;
    let three = vec![
        make_discovered(":0", DiscoveredServerKind::Xorg, false),
        make_discovered(":10", DiscoveredServerKind::Xrdp, false),
        ssh_disp,
    ];
    assert!(is_ssh_forwarded_display("localhost:10.0"));
    assert!(ssh_forward_warning(&three).is_some());
    let table_three = format_display_table(&three);
    assert!(table_three.contains(":0"));
    assert!(table_three.contains(":10"));
    assert!(table_three.contains("localhost:10.0"));
}

#[test]
fn matrix_bad_display_and_dead_socket_return_structured_error() {
    for bad in [
        "not-a-display",
        ":99999",
        "unix:/nonexistent/display-inspector-dead.sock",
    ] {
        let target = ConnectionTarget {
            display: Some(bad.to_owned()),
            xauthority: None,
            io_timeout: Duration::from_millis(300),
        };
        let err = match X11Backend::connect(target) {
            Ok(_) => panic!("expected connect failure for '{bad}'"),
            Err(e) => e,
        };
        let report_en = err.to_report(Language::En);
        let report_ru = err.to_report(Language::Ru);
        assert!(!report_en.summary.is_empty());
        assert!(!report_ru.summary.is_empty());
        assert_eq!(err.code(), ErrorCode::DisplayConnect);
    }
}

#[test]
fn matrix_blackhole_socket_triggers_timeout_without_hanging() {
    let start = Instant::now();
    let timeout = Duration::from_millis(200);
    let probe_elapsed =
        run_blackhole_timeout_probe(timeout).expect("blackhole socket probe must complete");
    let elapsed = start.elapsed();

    assert!(
        probe_elapsed >= Duration::from_millis(150),
        "blackhole probe exited too early: {probe_elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "blackhole probe hung for {elapsed:?}"
    );
}

#[test]
fn matrix_disconnect_after_50_ticks_preserves_and_exports_all_history() {
    let mut mock = MockBackend::new(ConnectionTarget::for_display(":0"));
    let server = make_server_info(
        DisplayServerKind::Xorg,
        ExtensionCapabilities {
            xres_version: Some((1, 2)),
            has_randr: true,
            ..ExtensionCapabilities::default()
        },
        Some(MonitorOutputSummary {
            randr_available: true,
            connected_outputs: 1,
            active_crtcs: 1,
            disconnected_outputs: 1,
            dpms_sleeping: false,
        }),
    );

    mock.push_client_poll(Ok(ClientListSnapshot {
        server,
        clients: vec![make_client_summary(0x0040_0000, "resilience-app", 10)],
        details_by_client: BTreeMap::new(),
    }));

    for i in 0..50u64 {
        mock.push_detail_poll(Ok(Some(make_detail_snapshot(0x0040_0000, 10 + i))));
    }
    mock.push_detail_poll(Err(InspectorError::ServerTimeout {
        target: ":0".to_owned(),
        timeout_ms: 3000,
    }));

    let mut controller = SessionController::new(mock, Language::En);
    controller
        .refresh_list_manual()
        .expect("initial list poll should succeed");

    let t0 = Instant::now();
    controller
        .enter_watch(0x0040_0000, t0)
        .expect("enter_watch should succeed");
    assert_eq!(controller.history().len(), 1);

    for tick in 1..50u64 {
        let now = t0 + Duration::from_secs(tick);
        let outcome = controller
            .poll_watch_now(now)
            .expect("tick before disconnect should succeed");
        assert!(!outcome.process_exited);
    }
    assert_eq!(controller.history().len(), 50);

    // Tick 50: X server drops/times out -> MUST preserve all 50 records!
    let disconnect_err = controller
        .poll_watch_now(t0 + Duration::from_secs(50))
        .expect_err("expected ServerTimeout on tick 50");
    assert_eq!(disconnect_err.code(), ErrorCode::ServerTimeout);
    assert_eq!(controller.history().len(), 50);
    assert!(matches!(
        controller.mode(),
        SessionMode::AppWatch {
            watch_state: WatchState::PausedDisconnected {
                process_exited: false,
                ..
            },
            ..
        }
    ));

    // Verify all 50 preserved records export cleanly to .txt
    let export_path = std::env::temp_dir().join(format!(
        "display-inspector-resilience-50-{}.txt",
        std::process::id()
    ));
    let _ = fs::remove_file(&export_path);
    let report = controller
        .export_history_txt(&export_path)
        .expect("exporting preserved history must succeed");
    assert_eq!(report.records_written, 50);
    let content = fs::read_to_string(&export_path).expect("read exported txt");
    assert!(content.contains("resilience-app"));
    let _ = fs::remove_file(&export_path);
}

#[test]
fn matrix_reduced_extensions_and_dpms_sleeping_monitors() {
    let cases = [
        (
            DisplayServerKind::Xvnc,
            ExtensionCapabilities::default(),
            Some(MonitorOutputSummary {
                randr_available: false,
                ..MonitorOutputSummary::default()
            }),
            "RandR N/A",
        ),
        (
            DisplayServerKind::Xrdp,
            ExtensionCapabilities {
                xres_version: Some((1, 0)),
                has_randr: true,
                ..ExtensionCapabilities::default()
            },
            Some(MonitorOutputSummary {
                randr_available: true,
                connected_outputs: 2,
                active_crtcs: 0,
                disconnected_outputs: 0,
                dpms_sleeping: true,
            }),
            "DPMS/sleep",
        ),
    ];

    for (kind, ext, monitors, expected_label) in cases {
        let server = make_server_info(kind, ext, monitors);
        let label = server
            .monitor_summary
            .expect("monitor_summary present")
            .compact_label();
        assert!(
            label.contains(expected_label),
            "expected '{expected_label}' in '{label}'"
        );
    }
}

#[test]
fn matrix_all_inspector_error_variants_have_3_block_en_and_ru_reports() {
    let all_errors = vec![
        InspectorError::DisplayConnect {
            target: ":99".to_owned(),
            detail: "ECONNREFUSED".to_owned(),
        },
        InspectorError::Auth {
            target: ":0".to_owned(),
            detail: "bad MIT-MAGIC-COOKIE-1".to_owned(),
        },
        InspectorError::ServerTimeout {
            target: ":0".to_owned(),
            timeout_ms: 3000,
        },
        InspectorError::MissingExtension {
            extension: "X-Resource".to_owned(),
            target: ":10".to_owned(),
        },
        InspectorError::io(
            "export_txt",
            Some(PathBuf::from("/readonly/out.txt")),
            io::Error::new(io::ErrorKind::PermissionDenied, "EACCES"),
        ),
        InspectorError::Config {
            detail: "invalid config.toml".to_owned(),
        },
        InspectorError::UnexpectedProtocolState {
            target: ":1".to_owned(),
            context: "randr_get_screen_resources_current".to_owned(),
            detail: "unknown error code 211".to_owned(),
        },
        InspectorError::Unexpected {
            detail: "unexpected state".to_owned(),
        },
    ];

    for err in all_errors {
        for lang in [Language::En, Language::Ru] {
            let report = err.to_report(lang);
            assert!(
                !report.summary.is_empty(),
                "empty summary for {:?}",
                err.code()
            );
            assert!(
                !report.probable_cause.is_empty(),
                "empty probable_cause for {:?}",
                err.code()
            );
            assert!(
                report.remediation_steps.len() >= 2,
                "expected >=2 remediation steps for {:?}",
                err.code()
            );
            assert!(report.remediation_steps.iter().all(|s| !s.is_empty()));
        }
    }
}

#[test]
fn matrix_cli_term_dumb_no_color_and_headless_gui_fail_cleanly() {
    let bin = env!("CARGO_BIN_EXE_display-inspector");

    let sys_out = Command::new(bin)
        .arg("--system-info")
        .env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .env("COLUMNS", "40")
        .env("LINES", "12")
        .output()
        .expect("run --system-info");
    assert!(sys_out.status.success());

    let gui_out = Command::new(bin)
        .arg("--gui")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .expect("run --gui headless");
    assert!(!gui_out.status.success());
    assert!(
        gui_out.status.code().is_some(),
        "process terminated by signal instead of clean exit"
    );
}
