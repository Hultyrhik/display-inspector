//! UI-independent core library for `display-inspector`.
//!
//! Per ADR-001, this crate must never depend on UI or CLI frameworks
//! (`ratatui`, `crossterm`, `egui`, `winit`, `clap`). It owns the shared
//! foundation modules used by both `cli` and `gui` frontends:
//! - [`error`]: structured 3-block [`InspectorError`] / [`ErrorReport`].
//! - [`logging`]: TUI-safe in-memory [`DebugLogBuffer`] (`tracing` subscriber).
//! - [`i18n`]: compile-time checked `RU`/`EN` localization keys.
//! - [`system_info`]: OS, display-stack, output-pipeline, and data-source provenance inspector.
//! - [`model`]: unified display-server, client, and resource breakdown models.
//! - [`procfs`]: safe Linux `/proc` inspection, PID-reuse protection, and container/app naming.
//! - [`leak`]: multi-level post-exit and rolling-floor resource leak detector.
//! - [`backend`]: [`DisplayBackend`] trait, pipelined [`X11Backend`], and [`MockBackend`].
//! - [`fixtures`]: reproducible valid, leaking, and invalid/fault test application scenarios.
//! - [`visual`]: pure-Rust 1:1 RGBA visual element capture, leak attribution, and PNG export.
//! - [`time`]: unified local wall-clock timestamp formatting (`YYYY-MM-DD HH:MM:SS` + `UTC±HH:MM`).
//! - [`history`]: compact `O(1)` 10,000-record ring buffer (`HistoryBuffer`, `< 5 MiB`).
//! - [`export`]: streaming atomic `.txt` history exporter with secret redaction.
//! - [`baseline`]: Baseline & Diff ("Before / After") engine with JSON save/load.
//! - [`session`]: unified `SessionController` state machine for CLI and GUI.

pub mod backend;
pub mod baseline;
pub mod bundle;
pub mod display_discovery;
pub mod doctor;
pub mod error;
pub mod export;
pub mod fixtures;
pub mod gpu_wayland;
pub mod history;
pub mod i18n;
pub mod leak;
pub mod logging;
pub mod model;
pub mod procfs;
pub mod record;
pub mod server_health;
pub mod session;
pub mod system_explain;
pub mod system_info;
pub mod time;
pub mod visual;
pub mod watchdog;

pub use backend::{
    is_transient_x11_error, select_client_pid, AtomCache, DisplayBackend, MockBackend, ResolvedPid,
    X11Backend, MAX_ATOM_CACHE_ENTRIES,
};
pub use baseline::{
    compute_app_diff, compute_app_diff_from_rows, compute_list_diff, format_delta_pct,
    format_list_diff_summary, format_signed_bytes_i64, format_signed_i64, AppDiff, AppDiffRow,
    BaselineAppEntry, BaselineClientEntry, BaselineResourceEntry, BaselineSnapshot, ClientMatchKey,
    ListDiff, ListDiffRow, ListDiffStatus, BASELINE_SCHEMA_VERSION,
};
pub use bundle::{
    build_environment_diagnostics, export_diagnostic_bundle, export_diagnostic_bundle_with_env,
    write_bundle_tar, GzipStoredWriter,
};
pub use display_discovery::{
    discover_displays, format_display_table, inspect_xauthority_file, is_kde_xauth_name,
    is_mutter_xwayland_auth_name, is_ssh_forwarded_display, parse_abstract_x11_sockets,
    parse_display_number, parse_x11_socket_name, parse_xauth_stream, read_matching_xauth_entry,
    read_xauth_bytes, read_xauth_u16, resolve_xauthority_candidates,
    resolve_xauthority_for_display, ssh_forward_warning, AuthFileStatus, AuthInspectReport,
    DiscoveredDisplay, DiscoveredServerKind, DisplayAvailability, DisplayTransport,
    ParsedXauthEntry, SecretCookie, XauthCandidate, XauthSource, MAX_XAUTH_FIELD_BYTES,
};
pub use doctor::{
    build_doctor_report, format_doctor_json, format_doctor_text, run_environment_doctor,
    DoctorAuthProbe, DoctorCheckItem, DoctorFdinfoProbe, DoctorGroup, DoctorOptions,
    DoctorOverallStatus, DoctorProbeInput, DoctorReport, DoctorServerProbe, DoctorStatus,
};
pub use error::{ErrorCode, ErrorReport, InspectorError};
pub use export::{
    anonymize_text, csv_escape_field, default_bundle_filename, default_export_filename,
    default_export_filename_for_format, export_history, export_history_csv, export_history_json,
    export_history_md, export_history_txt, filter_allowed_env, neutralize_csv_formula,
    redact_url_credentials, render_history_markdown, sanitize_cmdline_full, slugify_app_name,
    unicode_sparkline, write_history_csv, write_history_json, write_history_md, write_history_txt,
    ExportFormat, ExportMetadata, ExportReport, DISPLAY_ENV_ALLOWLIST, EXPORT_JSON_SCHEMA_VERSION,
};
pub use fixtures::{
    cleanup_retained_client, demo_leak_pacing, generate_test_pattern_bgra,
    run_blackhole_timeout_probe, run_demo_leak, run_test_app, sanitize_display_text,
    DemoLeakConfig, DemoLeakResource, DemoLeakSummary, TestAppCategory, TestAppConfig,
    TestAppRunSummary, TestAppScenario, DEFAULT_MAX_HOLD_MS, DEFAULT_MAX_HOLD_SECS,
    DEFAULT_MAX_OBJECTS, DEFAULT_MAX_PIXMAP_BYTES, DEMO_LEAK_APP_NAME,
};
pub use gpu_wayland::{
    build_native_wayland_client_id, build_wayland_detailed_snapshot,
    collect_compositor_dmabuf_inodes, collect_process_gpu_wayland_metrics,
    discover_native_wayland_clients, find_wayland_socket_paths, is_dmabuf_fd_target,
    is_drm_fd_target, is_synthetic_wayland_client_id, load_wayland_socket_inodes,
    parse_dmabuf_fdinfo, parse_drm_fdinfo, parse_drm_size_value, parse_proc_net_unix,
    parse_socket_inode, pid_from_synthetic_wayland_client_id, poll_single_native_wayland_client,
    read_kernel_release, ClientProtocol, DmaBufInfo, DrmFdInfo, GpuAccessStatus, GpuWaylandMetrics,
    NativeWaylandClient, UnixSocketEntry, MAX_FDS_PER_PROCESS, SYNTHETIC_WAYLAND_CLIENT_BIT,
};
pub use history::{
    validate_max_records, HistoryBuffer, HistoryCompactionReport, ProcessStaticMeta,
    ResourceHistoryStats, ResourceTypeId, ResourceTypeRegistry, TickEvent, TickRecord,
    TickResourceDelta, TickResourceEntry, DEFAULT_MAX_RECORDS, MAX_ALLOWED_RECORDS,
    MAX_INTERNED_RESOURCE_TYPES, MIN_MAX_RECORDS,
};
pub use i18n::{t, Language, TextKey};
pub use leak::{
    format_bytes_compact, LeakAssessment, LeakDetector, LeakDetectorConfig, SensitivityProfile,
    WatchLifecycleEvent,
};
pub use logging::{
    init_logging, DebugLogBuffer, LogEntry, LogLevel, RingLogSubscriber, DEFAULT_LOG_CAPACITY,
};
pub use model::{
    format_client_id, signed_diff, AppDetailedSnapshot, AppResourceSummary, ClientListSnapshot,
    ConnectionTarget, ContainerKind, DisplayServerInfo, DisplayServerKind, ExtensionCapabilities,
    LeakStatus, MonitorOutputSummary, PidSource, ProcessIdentity, ProcessStatus,
    ResourceBreakdownRow, ResourceKind, TraceSummary, WindowInfo, DEFAULT_IO_TIMEOUT,
};
pub use procfs::{
    detect_container, is_kernel_thread, load_display_unix_socket_inodes, local_hostname,
    map_proc_state, parse_proc_cmdline, parse_proc_net_unix_display_sockets, parse_proc_stat,
    parse_proc_status, probe_process, resolve_app_name, verify_process_identity,
    verify_process_identity_from_stat, ProcStatInfo, ProcStatusInfo, ProcessDetails,
    ProcessIdentityCheck, ProcessProbeResult,
};
pub use record::{
    decode_x11_request_packet, decode_x11_request_packet_with_endian, decode_x11_request_stream,
    parse_x11_request_frame, ExtensionOpcodes, RecordSession, RecordTraceSnapshot, TraceEventEntry,
    TraceEventKind, TrackedXidEntry, TrackedXidStatus, XidRequestOp, XidTraceState,
    DEFAULT_MAX_ACTIVE_XIDS, DEFAULT_MAX_TRACE_EVENTS, DEFAULT_RECORD_DATA_IO_TIMEOUT,
    OPCODE_CREATE_COLORMAP, OPCODE_CREATE_CURSOR, OPCODE_CREATE_GC, OPCODE_CREATE_GLYPH_CURSOR,
    OPCODE_CREATE_PIXMAP, OPCODE_CREATE_WINDOW, OPCODE_DESTROY_WINDOW, OPCODE_FREE_COLORMAP,
    OPCODE_FREE_CURSOR, OPCODE_FREE_GC, OPCODE_FREE_PIXMAP, RENDER_MINOR_CREATE_ANIM_CURSOR,
    RENDER_MINOR_CREATE_CURSOR, RENDER_MINOR_CREATE_GLYPH_SET, RENDER_MINOR_CREATE_PICTURE,
    RENDER_MINOR_FREE_GLYPH_SET, RENDER_MINOR_FREE_PICTURE, SHM_MINOR_ATTACH, SHM_MINOR_ATTACH_FD,
    SHM_MINOR_CREATE_PIXMAP, SHM_MINOR_DETACH,
};
pub use server_health::{
    client_xid_pool_pct, compute_server_health, extract_wm_proxy_counts, format_number_spaced,
    is_window_manager_name, ServerHealthLevel, ServerHealthSnapshot, TopConsumerEntry,
    WmProxyCounts, WmProxyWarning, XidSpaceInfo, CLIENT_XID_CRITICAL_PCT, CLIENT_XID_WARNING_PCT,
    SLOT_CRITICAL_PCT, SLOT_WARNING_PCT, TOP_CONSUMERS_LIMIT, WM_PROXY_DELTA_BYTES_THRESHOLD,
    WM_PROXY_DELTA_OBJECTS_THRESHOLD, XID_BITS, XID_SPACE_SIZE,
};
pub use session::{
    AppListSortKey, AppListState, SessionController, SessionMode, TickSchedule, WatchState,
    WatchTickOutcome, DEFAULT_WATCH_INTERVAL,
};
pub use system_explain::{
    explain_auth_candidate, explain_connector, explain_display_env, explain_display_process,
    explain_display_socket, explain_dri_node, explain_font_item, explain_framebuffer,
    explain_gpu_adapter, explain_gui_library, explain_os_field, explain_security_field,
    explain_source_status,
};
pub use system_info::{
    redact_sensitive_cmdline, AuthFileCandidate, DataSourceKind, DataSourceRecord,
    DataSourcesSummary, DisplayPipelineSummary, DisplayProcessInfo, DisplayProcessRole,
    DisplaySocketInfo, DisplaySocketKind, DisplayStackInfo, FramebufferInfo, GpuAdapterInfo,
    GraphicsOutputsInfo, InfoCategory, LibraryProbeInfo, MonitorConnectorInfo, OsPlatformInfo,
    PipelineStage, PrimaryDisplayMethod, SecurityContextInfo, SourceAccessStatus,
    SystemDisplayProfile,
};
pub use time::{
    current_local_timestamp, current_unix_secs, format_filename_timestamp, format_local_timestamp,
    format_utc_offset, local_utc_offset_secs, parse_fixed_tz_env, resolve_timestamp,
    resolve_timestamp_with_offset, TimestampInfo,
};
pub use visual::{
    capture_client_visuals_on_conn, cluster_duplicate_visuals, decode_xfixes_cursor_argb_to_rgba,
    decode_zpixmap_to_rgba, encode_rgba_to_png, CaptureMethod, CapturedImage, ClientVisualSnapshot,
    DuplicateVisualCluster, ElementGeometry, ElementLeakState, ElementLeakTracker,
    PixelContentSummary, VisualCaptureConfig, VisualCaptureStats, VisualCaptureStatus,
    VisualElementEntry, ZPixmapLayout, DEFAULT_MAX_CAPTURE_DIMENSION,
    DEFAULT_MAX_ELEMENTS_PER_CAPTURE, DEFAULT_MAX_ELEMENT_BYTES,
};
pub use watchdog::{
    evaluate_watchdog_policy, parse_plus_f64, parse_plus_u64, xml_escape, ResourceThreshold,
    WatchdogBaseline, WatchdogCheckResult, WatchdogDuration, WatchdogExitCode, WatchdogObservation,
    WatchdogPolicy, WatchdogReport, DEFAULT_POST_EXIT_GRACE_SECS,
};

/// Environment variable injected by release CI (task 008) to stamp versions like `0.1`, `0.2`.
pub const VERSION_ENV_VAR: &str = "DISPLAY_INSPECTOR_VERSION";

/// Pure helper selecting an injected release version when non-empty, otherwise `pkg_ver`.
#[must_use]
pub fn resolve_version<'a>(override_ver: Option<&'a str>, pkg_ver: &'a str) -> &'a str {
    match override_ver.map(str::trim) {
        Some(v) if !v.is_empty() => v,
        _ => pkg_ver,
    }
}

/// Returns the display version of the application.
///
/// Prefers `DISPLAY_INSPECTOR_VERSION` at compile time (injected by CI without mutating
/// `Cargo.toml`) and falls back to `CARGO_PKG_VERSION`.
#[must_use]
pub fn app_version() -> &'static str {
    resolve_version(
        option_env!("DISPLAY_INSPECTOR_VERSION"),
        env!("CARGO_PKG_VERSION"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_version_prefers_non_empty_override() {
        assert_eq!(resolve_version(Some("0.2"), "0.1.0"), "0.2");
        assert_eq!(resolve_version(Some(" 0.10 "), "0.1.0"), "0.10");
    }

    #[test]
    fn resolve_version_falls_back_on_missing_or_blank_override() {
        assert_eq!(resolve_version(None, "0.1.0"), "0.1.0");
        assert_eq!(resolve_version(Some(""), "0.1.0"), "0.1.0");
        assert_eq!(resolve_version(Some("   "), "0.1.0"), "0.1.0");
    }

    #[test]
    fn app_version_is_never_empty() {
        assert!(!app_version().trim().is_empty());
    }
}
