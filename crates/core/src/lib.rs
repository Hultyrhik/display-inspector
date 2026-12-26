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

pub mod backend;
pub mod error;
pub mod i18n;
pub mod leak;
pub mod logging;
pub mod model;
pub mod procfs;
pub mod system_info;

pub use backend::{
    is_transient_x11_error, select_client_pid, AtomCache, DisplayBackend, MockBackend, ResolvedPid,
    X11Backend, MAX_ATOM_CACHE_ENTRIES,
};
pub use error::{ErrorCode, ErrorReport, InspectorError};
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
    LeakStatus, PidSource, ProcessIdentity, ProcessStatus, ResourceBreakdownRow, ResourceKind,
    TraceSummary, WindowInfo, DEFAULT_IO_TIMEOUT,
};
pub use procfs::{
    detect_container, is_kernel_thread, load_display_unix_socket_inodes, local_hostname,
    map_proc_state, parse_proc_cmdline, parse_proc_net_unix_display_sockets, parse_proc_stat,
    parse_proc_status, probe_process, resolve_app_name, verify_process_identity,
    verify_process_identity_from_stat, ProcStatInfo, ProcStatusInfo, ProcessDetails,
    ProcessIdentityCheck, ProcessProbeResult,
};
pub use system_info::{
    redact_sensitive_cmdline, AuthFileCandidate, DataSourceKind, DataSourceRecord,
    DataSourcesSummary, DisplayPipelineSummary, DisplayProcessInfo, DisplayProcessRole,
    DisplaySocketInfo, DisplaySocketKind, DisplayStackInfo, FramebufferInfo, GpuAdapterInfo,
    GraphicsOutputsInfo, InfoCategory, LibraryProbeInfo, MonitorConnectorInfo, OsPlatformInfo,
    PipelineStage, PrimaryDisplayMethod, SecurityContextInfo, SourceAccessStatus,
    SystemDisplayProfile,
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
