//! Structured error catalog producing 3-block user-friendly reports.
//!
//! Every [`InspectorError`] converts into an [`ErrorReport`] containing:
//! 1. **What happened** (`summary`)
//! 2. **Probable cause** (`probable_cause`)
//! 3. **How to fix** (`remediation_steps`)
//!
//! Each report also carries an optional `technical_detail` shown only when `--debug` is enabled.

use std::fmt::Write as _;
use std::path::PathBuf;

use thiserror::Error;

use crate::i18n::{t, Language, TextKey};

/// Stable symbolic identifier for each error category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    DisplayConnect,
    Auth,
    ServerTimeout,
    MissingExtension,
    Io,
    Config,
    UnexpectedProtocolState,
    Unexpected,
}

impl ErrorCode {
    /// Returns the stable machine-readable code string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DisplayConnect => "E_DISPLAY_CONNECT",
            Self::Auth => "E_AUTH",
            Self::ServerTimeout => "E_SERVER_TIMEOUT",
            Self::MissingExtension => "E_MISSING_EXTENSION",
            Self::Io => "E_IO",
            Self::Config => "E_CONFIG",
            Self::UnexpectedProtocolState => "E_UNEXPECTED_PROTOCOL",
            Self::Unexpected => "E_UNEXPECTED",
        }
    }
}

/// Core error type for `display-inspector`.
#[derive(Debug, Error)]
pub enum InspectorError {
    #[error("failed to connect to display '{target}': {detail}")]
    DisplayConnect { target: String, detail: String },

    #[error("authorization denied for display '{target}': {detail}")]
    Auth { target: String, detail: String },

    #[error("display server '{target}' timed out after {timeout_ms} ms")]
    ServerTimeout { target: String, timeout_ms: u64 },

    #[error("required extension '{extension}' missing on display '{target}'")]
    MissingExtension { extension: String, target: String },

    #[error("I/O error during {operation}: {source}")]
    Io {
        operation: String,
        path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },

    #[error("configuration error: {detail}")]
    Config { detail: String },

    #[error("unexpected protocol state on display '{target}' during {context}: {detail}")]
    UnexpectedProtocolState {
        target: String,
        context: String,
        detail: String,
    },

    #[error("unexpected internal error: {detail}")]
    Unexpected { detail: String },
}

/// Localized 3-block diagnostic report suitable for CLI, TUI, and GUI display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorReport {
    pub code: ErrorCode,
    pub summary: String,
    pub probable_cause: String,
    pub remediation_steps: Vec<String>,
    pub technical_detail: Option<String>,
}

impl ErrorReport {
    /// Formats the report as human-readable text with optional debug details.
    #[must_use]
    pub fn format_human(&self, lang: Language, include_debug: bool) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "[{}] {}: {}",
            self.code.as_str(),
            t(lang, TextKey::ReportLabelSummary),
            self.summary
        );
        let _ = writeln!(
            out,
            "{}: {}",
            t(lang, TextKey::ReportLabelCause),
            self.probable_cause
        );
        let _ = writeln!(out, "{}:", t(lang, TextKey::ReportLabelRemediation));
        for step in &self.remediation_steps {
            let _ = writeln!(out, "  - {step}");
        }
        if include_debug {
            if let Some(detail) = &self.technical_detail {
                let _ = writeln!(out, "{}: {detail}", t(lang, TextKey::ReportLabelDebug));
            }
        }
        out
    }
}

impl InspectorError {
    /// Convenience constructor for [`InspectorError::Io`].
    #[must_use]
    pub fn io(operation: impl Into<String>, path: Option<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            operation: operation.into(),
            path,
            source,
        }
    }

    /// Returns the stable [`ErrorCode`] for this error.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::DisplayConnect { .. } => ErrorCode::DisplayConnect,
            Self::Auth { .. } => ErrorCode::Auth,
            Self::ServerTimeout { .. } => ErrorCode::ServerTimeout,
            Self::MissingExtension { .. } => ErrorCode::MissingExtension,
            Self::Io { .. } => ErrorCode::Io,
            Self::Config { .. } => ErrorCode::Config,
            Self::UnexpectedProtocolState { .. } => ErrorCode::UnexpectedProtocolState,
            Self::Unexpected { .. } => ErrorCode::Unexpected,
        }
    }

    /// Converts this error into a localized 3-block [`ErrorReport`].
    #[must_use]
    pub fn to_report(&self, lang: Language) -> ErrorReport {
        let (summary_key, cause_key, step1_key, step2_key, detail) = match self {
            Self::DisplayConnect { target, detail } => (
                TextKey::ErrDisplayConnectSummary,
                TextKey::ErrDisplayConnectCause,
                TextKey::ErrDisplayConnectStep1,
                TextKey::ErrDisplayConnectStep2,
                format!("target={target}; {detail}"),
            ),
            Self::Auth { target, detail } => (
                TextKey::ErrAuthSummary,
                TextKey::ErrAuthCause,
                TextKey::ErrAuthStep1,
                TextKey::ErrAuthStep2,
                format!("target={target}; {detail}"),
            ),
            Self::ServerTimeout { target, timeout_ms } => (
                TextKey::ErrServerTimeoutSummary,
                TextKey::ErrServerTimeoutCause,
                TextKey::ErrServerTimeoutStep1,
                TextKey::ErrServerTimeoutStep2,
                format!("target={target}; timeout_ms={timeout_ms}"),
            ),
            Self::MissingExtension { extension, target } => (
                TextKey::ErrMissingExtensionSummary,
                TextKey::ErrMissingExtensionCause,
                TextKey::ErrMissingExtensionStep1,
                TextKey::ErrMissingExtensionStep2,
                format!("extension={extension}; target={target}"),
            ),
            Self::Io {
                operation,
                path,
                source,
            } => {
                let path_str = path
                    .as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "<none>".to_owned());
                (
                    TextKey::ErrIoSummary,
                    TextKey::ErrIoCause,
                    TextKey::ErrIoStep1,
                    TextKey::ErrIoStep2,
                    format!("operation={operation}; path={path_str}; source={source}"),
                )
            }
            Self::Config { detail } => (
                TextKey::ErrConfigSummary,
                TextKey::ErrConfigCause,
                TextKey::ErrConfigStep1,
                TextKey::ErrConfigStep2,
                detail.clone(),
            ),
            Self::UnexpectedProtocolState {
                target,
                context,
                detail,
            } => (
                TextKey::ErrUnexpectedProtocolSummary,
                TextKey::ErrUnexpectedProtocolCause,
                TextKey::ErrUnexpectedProtocolStep1,
                TextKey::ErrUnexpectedProtocolStep2,
                format!("target={target}; context={context}; {detail}"),
            ),
            Self::Unexpected { detail } => (
                TextKey::ErrUnexpectedSummary,
                TextKey::ErrUnexpectedCause,
                TextKey::ErrUnexpectedStep1,
                TextKey::ErrUnexpectedStep2,
                detail.clone(),
            ),
        };

        ErrorReport {
            code: self.code(),
            summary: t(lang, summary_key).to_owned(),
            probable_cause: t(lang, cause_key).to_owned(),
            remediation_steps: vec![t(lang, step1_key).to_owned(), t(lang, step2_key).to_owned()],
            technical_detail: Some(detail),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_errors() -> Vec<InspectorError> {
        vec![
            InspectorError::DisplayConnect {
                target: ":99".to_owned(),
                detail: "connection refused".to_owned(),
            },
            InspectorError::Auth {
                target: ":0".to_owned(),
                detail: "MIT-MAGIC-COOKIE-1 rejected".to_owned(),
            },
            InspectorError::ServerTimeout {
                target: ":0".to_owned(),
                timeout_ms: 3000,
            },
            InspectorError::MissingExtension {
                extension: "X-Resource".to_owned(),
                target: ":1".to_owned(),
            },
            InspectorError::io(
                "export_txt",
                Some(PathBuf::from("/tmp/out.txt")),
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied"),
            ),
            InspectorError::Config {
                detail: "invalid interval".to_owned(),
            },
            InspectorError::UnexpectedProtocolState {
                target: ":0".to_owned(),
                context: "randr_current".to_owned(),
                detail: "unexpected reply length".to_owned(),
            },
            InspectorError::Unexpected {
                detail: "internal invariant mismatch".to_owned(),
            },
        ]
    }

    #[test]
    fn every_error_produces_three_block_report_in_en_and_ru() {
        for err in sample_errors() {
            for lang in [Language::En, Language::Ru] {
                let report = err.to_report(lang);
                assert!(!report.summary.is_empty());
                assert!(!report.probable_cause.is_empty());
                assert_eq!(report.remediation_steps.len(), 2);

                let formatted_plain = report.format_human(lang, false);
                assert!(formatted_plain.contains(report.code.as_str()));
                assert!(formatted_plain.contains(t(lang, TextKey::ReportLabelSummary)));
                assert!(formatted_plain.contains(t(lang, TextKey::ReportLabelCause)));
                assert!(formatted_plain.contains(t(lang, TextKey::ReportLabelRemediation)));
                assert!(!formatted_plain.contains(t(lang, TextKey::ReportLabelDebug)));

                let formatted_debug = report.format_human(lang, true);
                assert!(formatted_debug.contains(t(lang, TextKey::ReportLabelDebug)));
            }
        }
    }

    #[test]
    fn debug_flag_controls_technical_detail_visibility() {
        let err = InspectorError::ServerTimeout {
            target: ":0".to_owned(),
            timeout_ms: 3000,
        };
        let report = err.to_report(Language::En);
        assert!(!report
            .format_human(Language::En, false)
            .contains("timeout_ms=3000"));
        assert!(report
            .format_human(Language::En, true)
            .contains("timeout_ms=3000"));
    }
}
