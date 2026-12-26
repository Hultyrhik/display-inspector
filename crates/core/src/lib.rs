//! UI-independent core library for `display-inspector`.
//!
//! Per ADR-001, this crate must never depend on UI or CLI frameworks
//! (`ratatui`, `crossterm`, `egui`, `winit`, `clap`). It owns the shared
//! foundation modules used by both `cli` and `gui` frontends:
//! - [`error`]: structured 3-block [`InspectorError`] / [`ErrorReport`].
//! - [`logging`]: TUI-safe in-memory [`DebugLogBuffer`] (`tracing` subscriber).
//! - [`i18n`]: compile-time checked `RU`/`EN` localization keys.
//! - [`system_info`]: OS, display-stack, output-pipeline, and data-source provenance inspector.

pub mod error;
pub mod i18n;
pub mod logging;
pub mod system_info;

pub use error::{ErrorCode, ErrorReport, InspectorError};
pub use i18n::{t, Language, TextKey};
pub use logging::{
    init_logging, DebugLogBuffer, LogEntry, LogLevel, RingLogSubscriber, DEFAULT_LOG_CAPACITY,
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
