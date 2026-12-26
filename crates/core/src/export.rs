//! Streaming, atomic multi-format exporter (`.txt`, `.json`, `.csv`, `.md`) for [`HistoryBuffer`]
//! (ADR-004, ADR-008, tasks `005` & `017`).
//!
//! Guarantees:
//! - Writes strictly via streaming [`BufWriter`] (zero giant intermediate `String`).
//! - Uses temp-file + `flush()` + `sync_all()` + atomic `rename` for regular disk files so
//!   disk-full or crash errors never corrupt a previous report.
//! - Automatically switches to direct streaming for special targets (`/dev/stdout`, `/dev/stderr`,
//!   named pipes / FIFOs, character devices).
//! - Outputs records strictly **newest-first** (matching the UI table) and ensures `cmdline`,
//!   URLs, and environment exports remain strictly sanitized.
//! - CSV export enforces RFC-4180 quoting and neutralizes Excel/LibreOffice formula injection.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::baseline::AppDiff;
use crate::error::InspectorError;
use crate::gpu_wayland::{ClientProtocol, GpuWaylandMetrics};
use crate::history::{HistoryBuffer, TickRecord};
use crate::leak::format_bytes_compact;
use crate::model::{format_client_id, DisplayServerInfo, LeakStatus, ResourceKind, TraceSummary};
use crate::procfs::local_hostname;
use crate::server_health::{ServerHealthSnapshot, XidSpaceInfo};
use crate::system_info::redact_sensitive_cmdline;
use crate::time::{current_local_timestamp, TimestampInfo};

const MAX_SLUG_LEN: usize = 48;
/// Mandatory schema version embedded in every exported JSON report (task 017).
pub const EXPORT_JSON_SCHEMA_VERSION: &str = "1.0";
/// Strict allowlist of display-related environment variables permitted inside diagnostic bundles.
pub const DISPLAY_ENV_ALLOWLIST: &[&str] = &[
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "DESKTOP_SESSION",
    "LANG",
    "TERM",
];

/// Supported output formats for history export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportFormat {
    #[default]
    Txt,
    Json,
    Csv,
    Md,
}

impl ExportFormat {
    /// Ordered list of all supported export formats.
    pub const ALL: [Self; 4] = [Self::Txt, Self::Json, Self::Csv, Self::Md];

    /// Parses a format name (`txt`, `json`, `csv`, `md`, `markdown`).
    #[must_use]
    pub fn from_str_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "txt" | "text" => Some(Self::Txt),
            "json" => Some(Self::Json),
            "csv" => Some(Self::Csv),
            "md" | "markdown" => Some(Self::Md),
            _ => None,
        }
    }

    /// Infers the export format from a destination file extension, defaulting to [`Self::Txt`].
    #[must_use]
    pub fn from_path(path: &Path) -> Self {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return Self::Txt;
        };
        Self::from_str_name(ext).unwrap_or(Self::Txt)
    }

    /// Canonical file extension without a leading dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Txt => "txt",
            Self::Json => "json",
            Self::Csv => "csv",
            Self::Md => "md",
        }
    }

    /// Canonical lowercase format identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.extension()
    }

    /// Uppercase short badge suitable for GUI selectors.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Txt => "TXT",
            Self::Json => "JSON",
            Self::Csv => "CSV",
            Self::Md => "MD",
        }
    }
}

/// Metadata included in the header of an exported diagnostic report.
#[derive(Debug, Clone)]
pub struct ExportMetadata {
    pub app_version: String,
    pub os_summary: String,
    pub display_server: Option<DisplayServerInfo>,
    pub server_health: Option<ServerHealthSnapshot>,
    pub interval_secs: u64,
    pub export_timestamp: TimestampInfo,
    pub disconnect_note: Option<String>,
    /// Optional active Baseline vs Current comparison rendered in the report.
    pub baseline_diff: Option<AppDiff>,
    /// Protocol of the watched client (`X11`, `XWayland`, `Wayland`).
    pub latest_protocol: ClientProtocol,
    /// Optional latest GPU / DRM / DMA-BUF metrics (task `016`).
    pub latest_gpu_metrics: Option<GpuWaylandMetrics>,
    /// Optional X11 `RECORD` trace summary (task `014`).
    pub latest_trace_summary: Option<TraceSummary>,
    /// When `true`, masks `/home/<user>`, active username, and local hostname.
    pub anonymize: bool,
    /// Optional override for username used during anonymization (defaults to `$USER`/`$LOGNAME`).
    pub anonymize_user: Option<String>,
    /// Optional override for hostname used during anonymization (defaults to `local_hostname()`).
    pub anonymize_host: Option<String>,
    /// Optional sanitized `DebugLogBuffer` lines embedded inside `.tar.gz` bundles.
    pub debug_logs: Vec<String>,
}

impl ExportMetadata {
    /// Builds default export metadata using the current version and local timestamp.
    #[must_use]
    pub fn now(display_server: Option<DisplayServerInfo>, interval_secs: u64) -> Self {
        Self {
            app_version: crate::app_version().to_owned(),
            os_summary: detect_short_os_summary(),
            display_server,
            server_health: None,
            interval_secs,
            export_timestamp: current_local_timestamp(),
            disconnect_note: None,
            baseline_diff: None,
            latest_protocol: ClientProtocol::X11,
            latest_gpu_metrics: None,
            latest_trace_summary: None,
            anonymize: false,
            anonymize_user: None,
            anonymize_host: None,
            debug_logs: Vec::new(),
        }
    }

    /// Resolves `(username, hostname)` targets for optional anonymization.
    #[must_use]
    pub fn resolved_anonymize_targets(&self) -> (Option<String>, Option<String>) {
        let user = self.anonymize_user.clone().or_else(|| {
            std::env::var("USER")
                .or_else(|_| std::env::var("LOGNAME"))
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
        let host = self
            .anonymize_host
            .clone()
            .or_else(local_hostname)
            .filter(|v| !v.trim().is_empty());
        (user, host)
    }

    /// Sanitizes an arbitrary text field (URL creds, key-value secrets, and optional anonymization).
    #[must_use]
    pub fn sanitize_str(&self, raw: &str) -> String {
        let (user, host) = if self.anonymize {
            self.resolved_anonymize_targets()
        } else {
            (None, None)
        };
        sanitize_cmdline_full(raw, self.anonymize, user.as_deref(), host.as_deref())
    }
}

/// Result summary returned after a successful export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub path: PathBuf,
    pub records_written: usize,
    pub atomic_rename_used: bool,
}

/// Converts an arbitrary application name into a safe lowercase filename slug.
#[must_use]
pub fn slugify_app_name(app_name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;

    for ch in app_name.trim().chars() {
        if out.len() >= MAX_SLUG_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }

    while out.ends_with('-') {
        let _ = out.pop();
    }

    if out.is_empty() {
        "app".to_owned()
    } else {
        out
    }
}

/// Generates the default export filename for `.txt` reports.
#[must_use]
pub fn default_export_filename(app_name: &str, timestamp: &TimestampInfo) -> String {
    default_export_filename_for_format(app_name, timestamp, ExportFormat::Txt)
}

/// Generates the default export filename for a specific [`ExportFormat`].
#[must_use]
pub fn default_export_filename_for_format(
    app_name: &str,
    timestamp: &TimestampInfo,
    format: ExportFormat,
) -> String {
    format!(
        "display-inspector_{}_{}.{}",
        slugify_app_name(app_name),
        timestamp.filename_stamp(),
        format.extension()
    )
}

/// Generates the default filename for a sanitized `.tar.gz` bug-report bundle.
#[must_use]
pub fn default_bundle_filename(app_name: &str, timestamp: &TimestampInfo) -> String {
    format!(
        "display-inspector-bundle_{}_{}.tar.gz",
        slugify_app_name(app_name),
        timestamp.filename_stamp()
    )
}

/// Replaces embedded credentials inside URLs (`scheme://user:pass@host` or `scheme://token@host`).
#[must_use]
pub fn redact_url_credentials(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;

    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme = scheme_pos + 3;
        out.push_str(&rest[..after_scheme]);
        let tail = &rest[after_scheme..];

        // Find end of authority segment (whitespace, slash, quote, or end).
        let authority_end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\''))
            .unwrap_or(tail.len());
        let authority = &tail[..authority_end];

        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("***REDACTED***@");
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }

        rest = &tail[authority_end..];
    }

    out.push_str(rest);
    out
}

/// Replaces `/home/<user>`, standalone username, and hostname when anonymization is enabled.
#[must_use]
pub fn anonymize_text(raw: &str, user: Option<&str>, host: Option<&str>) -> String {
    let mut out = raw.to_owned();

    if let Some(u) = user.map(str::trim).filter(|u| u.len() >= 2) {
        let home_pat = format!("/home/{u}");
        out = out.replace(&home_pat, "/home/<USER>");
        let home_root = format!("/Users/{u}");
        out = out.replace(&home_root, "/Users/<USER>");
        out = replace_identifier_token(&out, u, "<USER>");
    }

    if let Some(h) = host.map(str::trim).filter(|h| h.len() >= 2) {
        out = replace_identifier_token(&out, h, "<HOST>");
    }

    out
}

fn replace_identifier_token(input: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() || !input.contains(needle) {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let mut prev_char: Option<char> = None;

    while let Some(pos) = rest.find(needle) {
        let prefix = &rest[..pos];
        out.push_str(prefix);
        let before = prefix.chars().next_back().or(prev_char);
        let after_idx = pos + needle.len();
        let after = rest[after_idx..].chars().next();

        let left_ok = before.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        let right_ok = after.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');

        if left_ok && right_ok {
            out.push_str(replacement);
        } else {
            out.push_str(needle);
        }

        prev_char = needle.chars().next_back();
        rest = &rest[after_idx..];
    }

    out.push_str(rest);
    out
}

/// Applies full secret redaction (key-value args, URL credentials) and optional anonymization.
#[must_use]
pub fn sanitize_cmdline_full(
    raw: &str,
    anonymize: bool,
    user: Option<&str>,
    host: Option<&str>,
) -> String {
    let redacted = redact_url_credentials(&redact_sensitive_cmdline(raw));
    if anonymize {
        anonymize_text(&redacted, user, host)
    } else {
        redacted
    }
}

/// Filters environment variables strictly to [`DISPLAY_ENV_ALLOWLIST`].
///
/// Arbitrarily named variables (tokens, keys, passwords, `AWS_*`, `GITHUB_*`, `XAUTHORITY`)
/// are always dropped.
#[must_use]
pub fn filter_allowed_env(
    vars: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vars
        .into_iter()
        .filter(|(k, _)| DISPLAY_ENV_ALLOWLIST.contains(&k.as_str()))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Exports all retained records in `history` (newest-first) to `path` in `format`.
pub fn export_history(
    path: &Path,
    format: ExportFormat,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> Result<ExportReport, InspectorError> {
    let op = match format {
        ExportFormat::Txt => "export_txt",
        ExportFormat::Json => "export_json",
        ExportFormat::Csv => "export_csv",
        ExportFormat::Md => "export_md",
    };
    export_history_atomic(path, op, history.len(), |writer| match format {
        ExportFormat::Txt => write_history_txt(writer, history, meta),
        ExportFormat::Json => write_history_json(writer, history, meta),
        ExportFormat::Csv => write_history_csv(writer, history, meta),
        ExportFormat::Md => write_history_md(writer, history, meta),
    })
}

/// Exports all retained records in `history` (newest-first) atomically to a `.txt` report.
pub fn export_history_txt(
    path: &Path,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> Result<ExportReport, InspectorError> {
    export_history(path, ExportFormat::Txt, history, meta)
}

/// Exports all retained records in `history` (newest-first) atomically to a `.json` report.
pub fn export_history_json(
    path: &Path,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> Result<ExportReport, InspectorError> {
    export_history(path, ExportFormat::Json, history, meta)
}

/// Exports all retained records in `history` (newest-first) atomically to a `.csv` report.
pub fn export_history_csv(
    path: &Path,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> Result<ExportReport, InspectorError> {
    export_history(path, ExportFormat::Csv, history, meta)
}

/// Exports all retained records in `history` (newest-first) atomically to a `.md` report.
pub fn export_history_md(
    path: &Path,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> Result<ExportReport, InspectorError> {
    export_history(path, ExportFormat::Md, history, meta)
}

fn export_history_atomic<F>(
    path: &Path,
    op_prefix: &'static str,
    records_written: usize,
    mut write_fn: F,
) -> Result<ExportReport, InspectorError>
where
    F: FnMut(&mut BufWriter<File>) -> io::Result<()>,
{
    if is_direct_stream_target(path) {
        let file = open_direct_write_target(path)?;
        let mut writer = BufWriter::new(file);
        write_fn(&mut writer)
            .and_then(|()| writer.flush())
            .map_err(|source| InspectorError::io(op_prefix, Some(path.to_path_buf()), source))?;
        return Ok(ExportReport {
            path: path.to_path_buf(),
            records_written,
            atomic_rename_used: false,
        });
    }

    let parent_dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("report.txt");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let tmp_path = parent_dir.join(format!(".{file_name}.tmp.{pid}.{nanos}"));

    let tmp_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|source| InspectorError::io(op_prefix, Some(tmp_path.clone()), source))?;

    let write_result = {
        let mut writer = BufWriter::new(tmp_file);
        write_fn(&mut writer)
            .and_then(|()| writer.flush())
            .and_then(|()| writer.into_inner().map_err(|e| e.into_error()))
            .and_then(|f| f.sync_all())
    };

    if let Err(source) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(InspectorError::io(op_prefix, Some(tmp_path), source));
    }

    if let Err(source) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(InspectorError::io(
            op_prefix,
            Some(path.to_path_buf()),
            source,
        ));
    }

    Ok(ExportReport {
        path: path.to_path_buf(),
        records_written,
        atomic_rename_used: true,
    })
}

/// Streams a complete `.txt` report into any [`Write`] sink without buffering the whole document.
pub fn write_history_txt<W: Write>(
    writer: &mut W,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> io::Result<()> {
    writeln!(
        writer,
        "============================================================"
    )?;
    writeln!(
        writer,
        "display-inspector {} — Monitoring History Report",
        meta.app_version
    )?;
    writeln!(
        writer,
        "============================================================"
    )?;
    writeln!(
        writer,
        "Export Time    : {}",
        meta.export_timestamp.with_offset()
    )?;
    writeln!(writer, "OS             : {}", meta.os_summary)?;

    if let Some(server) = &meta.display_server {
        let disp = server.display.as_deref().unwrap_or("<none>");
        let wl = server.wayland_display.as_deref().unwrap_or("<none>");
        let xres = server
            .extensions
            .xres_version
            .map(|(maj, min)| format!("{maj}.{min}"))
            .unwrap_or_else(|| "none".to_owned());
        writeln!(
            writer,
            "Display Server : {} (DISPLAY={disp}, WAYLAND_DISPLAY={wl}, XRes={xres}, vendor={})",
            server.kind, server.vendor
        )?;
        let xid = XidSpaceInfo::from_server_info(server);
        writeln!(writer, "XID Space      : {}", xid.format_debug_line())?;
        if let Some(sess) = &server.xdg_session_type {
            let de = server.xdg_current_desktop.as_deref().unwrap_or("unknown");
            writeln!(writer, "Session / DE   : {sess} / {de}")?;
        }
    } else {
        writeln!(writer, "Display Server : <unavailable>")?;
    }

    writeln!(writer, "Poll Interval  : {}s", meta.interval_secs)?;
    writeln!(
        writer,
        "History Buffer : {} retained / {} max (recorded={}, dropped={}, purged_unchanged={})",
        history.len(),
        history.max_records(),
        history.total_recorded(),
        history.dropped_count(),
        history.purged_unchanged_count()
    )?;
    if let Some(note) = &meta.disconnect_note {
        writeln!(writer, "Disconnect Note: {}", meta.sanitize_str(note))?;
    }

    if let Some(latest) = history.latest() {
        let m = &latest.meta;
        writeln!(writer)?;
        writeln!(writer, "--- Application ---")?;
        let badge_self = if m.is_self { " [self]" } else { "" };
        let badge_container = m
            .container
            .badge()
            .map(|b| format!(" [{b}]"))
            .unwrap_or_default();
        writeln!(
            writer,
            "Name           : {}{badge_self}{badge_container}",
            meta.sanitize_str(&m.app_name)
        )?;
        writeln!(
            writer,
            "Client ID      : {} (mask 0x{:08x})",
            format_client_id(m.client_id),
            m.client_mask
        )?;
        match m.pid {
            Some(pid) => {
                let start = m
                    .process_identity
                    .map(|id| id.starttime_ticks.to_string())
                    .unwrap_or_else(|| "unknown".to_owned());
                writeln!(
                    writer,
                    "PID / Starttime: {pid} / {start} (source={})",
                    m.pid_source.as_str()
                )?;
            }
            None => {
                writeln!(
                    writer,
                    "PID            : <unknown> (source={})",
                    m.pid_source.as_str()
                )?;
            }
        }
        if let Some(user) = &m.user_name {
            let safe_user = if meta.anonymize {
                "<USER>".to_owned()
            } else {
                user.clone()
            };
            writeln!(
                writer,
                "User           : {safe_user} (uid={})",
                m.uid.unwrap_or(0)
            )?;
        }
        if let Some(exe) = &m.exe_path {
            let exe_str = exe.display().to_string();
            writeln!(writer, "Executable     : {}", meta.sanitize_str(&exe_str))?;
        }
        if let Some(cmd) = &m.cmdline_redacted {
            writeln!(writer, "Command Line   : {}", meta.sanitize_str(cmd))?;
        }
    }

    writeln!(writer)?;
    writeln!(writer, "--- Leak & Resource Summary ---")?;
    if let Some(latest) = history.latest() {
        writeln!(writer, "Latest Status  : {}", latest.leak_status)?;
        writeln!(writer, "Process Status : {}", latest.process_status)?;
        if latest.leak_status == LeakStatus::OrphanedLeak {
            writeln!(
                writer,
                "Post-Exit Leak : {} objects retained in server memory after process exit",
                latest.total_objects
            )?;
        }
        for explanation in history.latest_leak_explanations() {
            writeln!(writer, "  * {}", meta.sanitize_str(explanation))?;
        }
    } else {
        writeln!(writer, "No snapshots recorded.")?;
    }

    let summary = history.resource_summary();
    if !summary.is_empty() {
        writeln!(writer)?;
        writeln!(
            writer,
            "{:<14} {:>8} {:>8} {:>8} {:>8} {:>9} {:>12}",
            "Resource", "First", "Min", "Peak", "Current", "Net Δ", "Peak Bytes"
        )?;
        for s in summary {
            let label = history.registry().label(s.type_id);
            let net = format_signed(s.net_delta());
            let peak_bytes = s
                .peak_bytes
                .map(format_bytes_compact)
                .unwrap_or_else(|| "n/a".to_owned());
            writeln!(
                writer,
                "{label:<14} {:>8} {:>8} {:>8} {:>8} {:>9} {:>12}",
                s.first_count, s.min_count, s.peak_count, s.current_count, net, peak_bytes
            )?;
        }
    }

    if let Some(diff) = &meta.baseline_diff {
        writeln!(writer)?;
        writeln!(writer, "--- Baseline vs Current Comparison ---")?;
        write!(writer, "{}", diff.format_text_section(false))?;
    }

    writeln!(writer)?;
    writeln!(
        writer,
        "--- Snapshot History (newest first, index 0 = latest) ---"
    )?;
    for (idx, record) in history.iter_newest_first().enumerate() {
        write_record_line(writer, history, idx, record)?;
    }

    Ok(())
}

/// Streams a versioned JSON report (`"schema_version": "1.0"`) with zero external crates.
pub fn write_history_json<W: Write>(
    writer: &mut W,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> io::Result<()> {
    write!(writer, "{{\n  \"schema_version\": ")?;
    json_write_str(writer, EXPORT_JSON_SCHEMA_VERSION)?;
    write!(writer, ",\n  \"app_version\": ")?;
    json_write_str(writer, &meta.app_version)?;
    write!(writer, ",\n  \"export_time\": ")?;
    json_write_str(writer, &meta.export_timestamp.with_offset())?;
    write!(writer, ",\n  \"os_summary\": ")?;
    json_write_str(writer, &meta.os_summary)?;
    write!(
        writer,
        ",\n  \"poll_interval_secs\": {},\n  \"anonymized\": {},\n",
        meta.interval_secs, meta.anonymize
    )?;

    // display_server
    write!(writer, "  \"display_server\": ")?;
    if let Some(server) = &meta.display_server {
        write!(writer, "{{\"kind\": ")?;
        json_write_str(writer, server.kind.as_str())?;
        write!(writer, ", \"display\": ")?;
        json_write_opt_str(writer, server.display.as_deref())?;
        write!(writer, ", \"wayland_display\": ")?;
        json_write_opt_str(writer, server.wayland_display.as_deref())?;
        write!(writer, ", \"xdg_session_type\": ")?;
        json_write_opt_str(writer, server.xdg_session_type.as_deref())?;
        write!(writer, ", \"xdg_current_desktop\": ")?;
        json_write_opt_str(writer, server.xdg_current_desktop.as_deref())?;
        write!(writer, ", \"vendor\": ")?;
        json_write_str(writer, &server.vendor)?;
        write!(
            writer,
            ", \"protocol_version\": [{}, {}], \"extensions\": {{\"xres\": ",
            server.protocol_version.0, server.protocol_version.1
        )?;
        match server.extensions.xres_version {
            Some((maj, min)) => json_write_str(writer, &format!("{maj}.{min}"))?,
            None => write!(writer, "null")?,
        }
        writeln!(
            writer,
            ", \"record\": {}, \"randr\": {}, \"xfixes\": {}, \"shm\": {}, \"render\": {}}}}},",
            server.extensions.has_record,
            server.extensions.has_randr,
            server.extensions.has_xfixes,
            server.extensions.has_shm,
            server.extensions.has_render
        )?;
    } else {
        writeln!(writer, "null,")?;
    }

    // server_health
    write!(writer, "  \"server_health\": ")?;
    if let Some(h) = &meta.server_health {
        write!(writer, "{{\"level\": ")?;
        json_write_str(writer, h.level.as_str())?;
        write!(
            writer,
            ", \"active_clients\": {}, \"usable_client_slots\": {}, \"orphaned_clients\": {}, \"total_objects\": {}, \"total_estimated_bytes\": {}, \"utilization_pct\": ",
            h.active_clients,
            h.xid_space.usable_client_slots,
            h.orphaned_clients,
            h.total_objects,
            h.total_estimated_bytes
        )?;
        match h.client_slot_utilization_pct {
            Some(pct) => write!(writer, "{pct:.2}")?,
            None => write!(writer, "null")?,
        }
        write!(writer, ", \"reasons\": [")?;
        for (i, r) in h.reasons.iter().enumerate() {
            if i > 0 {
                write!(writer, ", ")?;
            }
            json_write_str(writer, &meta.sanitize_str(r))?;
        }
        writeln!(writer, "]}},")?;
    } else {
        writeln!(writer, "null,")?;
    }

    // history_buffer
    writeln!(
        writer,
        "  \"history_buffer\": {{\"retained\": {}, \"max_records\": {}, \"total_recorded\": {}, \"dropped_count\": {}, \"purged_unchanged_count\": {}}},",
        history.len(),
        history.max_records(),
        history.total_recorded(),
        history.dropped_count(),
        history.purged_unchanged_count()
    )?;

    // disconnect_note
    write!(writer, "  \"disconnect_note\": ")?;
    match &meta.disconnect_note {
        Some(note) => json_write_str(writer, &meta.sanitize_str(note))?,
        None => write!(writer, "null")?,
    }
    writeln!(writer, ",")?;

    // application
    write!(writer, "  \"application\": ")?;
    if let Some(latest) = history.latest() {
        let m = &latest.meta;
        write!(writer, "{{\"name\": ")?;
        json_write_str(writer, &meta.sanitize_str(&m.app_name))?;
        write!(writer, ", \"client_id\": ")?;
        json_write_str(writer, &format_client_id(m.client_id))?;
        write!(writer, ", \"pid\": ")?;
        match m.pid {
            Some(pid) => write!(writer, "{pid}")?,
            None => write!(writer, "null")?,
        }
        write!(writer, ", \"protocol\": ")?;
        json_write_str(writer, meta.latest_protocol.badge())?;
        write!(writer, ", \"is_self\": {}, \"container\": ", m.is_self)?;
        json_write_str(writer, m.container.badge().unwrap_or("Native"))?;
        write!(writer, ", \"user\": ")?;
        match &m.user_name {
            Some(u) if meta.anonymize => json_write_str(writer, "<USER>")?,
            Some(u) => json_write_str(writer, u)?,
            None => write!(writer, "null")?,
        }
        write!(writer, ", \"exe_path\": ")?;
        match &m.exe_path {
            Some(p) => json_write_str(writer, &meta.sanitize_str(&p.display().to_string()))?,
            None => write!(writer, "null")?,
        }
        write!(writer, ", \"cmdline\": ")?;
        match &m.cmdline_redacted {
            Some(c) => json_write_str(writer, &meta.sanitize_str(c))?,
            None => write!(writer, "null")?,
        }
        writeln!(writer, "}},")?;
    } else {
        writeln!(writer, "null,")?;
    }

    // leak_verdict
    write!(writer, "  \"leak_verdict\": ")?;
    if let Some(latest) = history.latest() {
        write!(writer, "{{\"status\": ")?;
        json_write_str(writer, latest.leak_status.as_str())?;
        write!(writer, ", \"process_status\": ")?;
        json_write_str(writer, latest.process_status.as_str())?;
        write!(writer, ", \"explanations\": [")?;
        for (i, ex) in history.latest_leak_explanations().iter().enumerate() {
            if i > 0 {
                write!(writer, ", ")?;
            }
            json_write_str(writer, &meta.sanitize_str(ex))?;
        }
        writeln!(writer, "]}},")?;
    } else {
        writeln!(writer, "null,")?;
    }

    // gpu_wayland
    write!(writer, "  \"gpu_wayland\": ")?;
    if let Some(gpu) = &meta.latest_gpu_metrics {
        write!(writer, "{{\"access_status\": ")?;
        json_write_str(writer, gpu.access_status.as_str())?;
        writeln!(
            writer,
            ", \"drm_fd_count\": {}, \"dmabuf_fd_count\": {}, \"unique_dmabuf_count\": {}, \"unique_dmabuf_bytes\": {}, \"shared_with_compositor_count\": {}, \"drm_memory_bytes\": {}, \"wayland_socket_count\": {}}},",
            gpu.drm_fd_count,
            gpu.dmabuf_fd_count,
            gpu.unique_dmabuf_count,
            gpu.unique_dmabuf_bytes,
            gpu.shared_with_compositor_count,
            gpu.total_drm_memory_bytes(),
            gpu.wayland_socket_count
        )?;
    } else {
        writeln!(writer, "null,")?;
    }

    // record_trace
    write!(writer, "  \"record_trace\": ")?;
    if let Some(tr) = &meta.latest_trace_summary {
        write!(
            writer,
            "{{\"enabled\": {}, \"active_tracked_xids\": {}, \"total_events\": {}, \"note\": ",
            tr.enabled, tr.active_tracked_xids, tr.total_events
        )?;
        match &tr.note {
            Some(n) => json_write_str(writer, &meta.sanitize_str(n))?,
            None => write!(writer, "null")?,
        }
        writeln!(writer, "}},")?;
    } else {
        writeln!(writer, "null,")?;
    }

    // baseline_diff
    write!(writer, "  \"baseline_diff\": ")?;
    if let Some(diff) = &meta.baseline_diff {
        write!(
            writer,
            "{{\"baseline_total_objects\": {}, \"peak_total_objects\": {}, \"current_total_objects\": {}, \"delta_total_objects\": {}, \"unreclaimed_growth\": {}, \"summary\": ",
            diff.base_total_objects,
            diff.peak_total_objects,
            diff.current_total_objects,
            diff.net_delta_objects,
            diff.net_delta_objects > 0
        )?;
        json_write_str(writer, &diff.format_text_section(false))?;
        writeln!(writer, "}},")?;
    } else {
        writeln!(writer, "null,")?;
    }

    // records (newest first)
    writeln!(writer, "  \"records\": [")?;
    let total = history.len();
    for (idx, record) in history.iter_newest_first().enumerate() {
        write!(
            writer,
            "    {{\"index\": {idx}, \"sequence_no\": {}, \"timestamp\": ",
            record.sequence_no
        )?;
        json_write_str(writer, &record.local_timestamp())?;
        write!(writer, ", \"process_status\": ")?;
        json_write_str(writer, record.process_status.as_str())?;
        write!(writer, ", \"leak_status\": ")?;
        json_write_str(writer, record.leak_status.as_str())?;
        write!(
            writer,
            ", \"total_objects\": {}, \"delta_total_objects\": {}, \"pixmap_bytes\": {}, \"total_estimated_bytes\": {}, \"delta_total_bytes\": {}, \"resources\": {{",
            record.total_objects,
            record.delta_total_objects,
            record.pixmap_bytes,
            record.total_estimated_bytes,
            record.delta_total_bytes
        )?;
        for (ri, r) in record.resources.iter().enumerate() {
            if ri > 0 {
                write!(writer, ", ")?;
            }
            let label = history.registry().label(r.type_id);
            json_write_str(writer, label)?;
            write!(writer, ": {}", r.count)?;
        }
        write!(writer, "}}")?;
        if idx + 1 < total {
            writeln!(writer, "}},")?;
        } else {
            writeln!(writer, "}}")?;
        }
    }
    writeln!(writer, "  ]\n}}")
}

/// Neutralizes potential spreadsheet formula injection (`=`, `+`, `-`, `@`, `\t`, `\r`).
#[must_use]
pub fn neutralize_csv_formula(value: &str) -> String {
    if value
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'))
    {
        let mut out = String::with_capacity(value.len() + 1);
        out.push('\'');
        out.push_str(value);
        out
    } else {
        value.to_owned()
    }
}

/// Escapes a single CSV field strictly per RFC-4180 (quoting when containing `,`, `"`, `\n`, `\r`).
#[must_use]
pub fn csv_escape_field(value: &str) -> String {
    let needs_quotes = value.chars().any(|c| matches!(c, ',' | '"' | '\n' | '\r'));
    if !needs_quotes {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len() + 4);
    out.push('"');
    for ch in value.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// Streams a formula-injection-safe RFC-4180 CSV time-series into `writer`.
pub fn write_history_csv<W: Write>(
    writer: &mut W,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> io::Result<()> {
    writeln!(
        writer,
        "timestamp,record_index,app_name,pid,client_id,protocol,status,total_objects,pixmap_bytes,estimated_bytes,cursor_count,pixmap_count,window_count,gc_count,picture_count,shmseg_count,dmabuf_fds,gpu_mem_bytes,delta_objects,leak_status"
    )?;

    let reg = history.registry();
    let id_cursor = reg.lookup(&ResourceKind::Cursor);
    let id_pixmap = reg.lookup(&ResourceKind::Pixmap);
    let id_window = reg.lookup(&ResourceKind::Window);
    let id_gc = reg.lookup(&ResourceKind::Gc);
    let id_picture = reg.lookup(&ResourceKind::Picture);
    let id_shmseg = reg.lookup(&ResourceKind::ShmSeg);

    let dmabuf_fds = meta
        .latest_gpu_metrics
        .as_ref()
        .map_or(0, |g| g.dmabuf_fd_count);
    let gpu_mem_bytes = meta
        .latest_gpu_metrics
        .as_ref()
        .map_or(0, GpuWaylandMetrics::total_drm_memory_bytes);
    let protocol_safe = csv_escape_field(&neutralize_csv_formula(meta.latest_protocol.badge()));

    for (idx, record) in history.iter_newest_first().enumerate() {
        let app_sanitized = meta.sanitize_str(&record.meta.app_name);
        let app_safe = csv_escape_field(&neutralize_csv_formula(&app_sanitized));
        let status_safe = csv_escape_field(&neutralize_csv_formula(record.process_status.as_str()));
        let leak_safe = csv_escape_field(&neutralize_csv_formula(record.leak_status.as_str()));
        let pid_str = record.meta.pid.map(|p| p.to_string()).unwrap_or_default();
        let client_id_hex = format_client_id(record.meta.client_id);

        let count_of = |tid: Option<crate::history::ResourceTypeId>| -> u64 {
            tid.map_or(0, |id| {
                record
                    .resources
                    .iter()
                    .find(|r| r.type_id == id)
                    .map_or(0, |r| u64::from(r.count))
            })
        };

        writeln!(
            writer,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            record.local_timestamp(),
            idx,
            app_safe,
            pid_str,
            client_id_hex,
            protocol_safe,
            status_safe,
            record.total_objects,
            record.pixmap_bytes,
            record.total_estimated_bytes,
            count_of(id_cursor),
            count_of(id_pixmap),
            count_of(id_window),
            count_of(id_gc),
            count_of(id_picture),
            count_of(id_shmseg),
            dmabuf_fds,
            gpu_mem_bytes,
            record.delta_total_objects,
            leak_safe,
        )?;
    }

    Ok(())
}

/// Computes a compact sparkline (`▁▂▃▄▅▆▇█`) from oldest -> newest totals.
#[must_use]
pub fn unicode_sparkline(history: &HistoryBuffer, max_bars: usize) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let n = history.len();
    if n == 0 || max_bars == 0 {
        return String::new();
    }

    let bars = max_bars.min(n);
    let mut buckets = vec![0_u64; bars];
    let mut min_val = u64::MAX;
    let mut max_val = 0_u64;

    // Collect oldest -> newest directly by sampling buckets.
    for (b, bucket) in buckets.iter_mut().enumerate().take(bars) {
        let start = b * n / bars;
        let end = ((b + 1) * n / bars).max(start + 1).min(n);
        let mut peak = 0_u64;
        for pos in start..end {
            // reverse chronological index: n - 1 is oldest, 0 is newest
            let rev_idx = n - 1 - pos;
            if let Some(rec) = history.get(rev_idx) {
                peak = peak.max(rec.total_objects);
            }
        }
        *bucket = peak;
        min_val = min_val.min(peak);
        max_val = max_val.max(peak);
    }

    let span = max_val.saturating_sub(min_val);
    let mut out = String::with_capacity(bars * 3);
    for v in buckets {
        let idx = if span == 0 {
            0
        } else {
            let scaled = (u128::from(v.saturating_sub(min_val)) * 7) / u128::from(span);
            usize::try_from(scaled).unwrap_or(7).min(7)
        };
        out.push(BARS[idx]);
    }
    out
}

/// Renders a compact Markdown diagnostic summary into a `String` (suitable for clipboard copy).
#[must_use]
pub fn render_history_markdown(history: &HistoryBuffer, meta: &ExportMetadata) -> String {
    let mut buf = Vec::with_capacity(1024);
    let _ = write_history_md(&mut buf, history, meta);
    String::from_utf8(buf).unwrap_or_default()
}

/// Streams a compact Markdown summary suitable for GitHub / GitLab / Jira / Yandex Tracker.
pub fn write_history_md<W: Write>(
    writer: &mut W,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> io::Result<()> {
    writeln!(
        writer,
        "## display-inspector {} — Diagnostic Summary",
        meta.app_version
    )?;
    writeln!(writer)?;
    writeln!(
        writer,
        "- **Export Time:** `{}`",
        meta.export_timestamp.with_offset()
    )?;
    writeln!(writer, "- **OS:** `{}`", meta.os_summary)?;
    if let Some(server) = &meta.display_server {
        let disp = server.display.as_deref().unwrap_or("<none>");
        writeln!(
            writer,
            "- **Display Server:** `{}` (`DISPLAY={disp}`, vendor `{}`)",
            server.kind, server.vendor
        )?;
    }
    if let Some(health) = &meta.server_health {
        writeln!(
            writer,
            "- **Server Health:** `{}` — {}",
            health.level.as_str(),
            health.format_compact_header()
        )?;
    }
    writeln!(
        writer,
        "- **History Buffer:** {} / {} retained (interval {}s, dropped={}, purged={})",
        history.len(),
        history.max_records(),
        meta.interval_secs,
        history.dropped_count(),
        history.purged_unchanged_count()
    )?;

    if let Some(latest) = history.latest() {
        let m = &latest.meta;
        writeln!(
            writer,
            "- **Application:** `{}` (`{}`, PID `{}`)",
            meta.sanitize_str(&m.app_name),
            format_client_id(m.client_id),
            m.pid
                .map(|p| p.to_string())
                .unwrap_or_else(|| "unknown".to_owned())
        )?;
        writeln!(
            writer,
            "- **Verdict:** **{}** (process: `{}`)",
            latest.leak_status, latest.process_status
        )?;
        for ex in history.latest_leak_explanations() {
            writeln!(writer, "  - {}", meta.sanitize_str(ex))?;
        }
    }

    let spark = unicode_sparkline(history, 32);
    if !spark.is_empty() {
        writeln!(writer)?;
        writeln!(writer, "**Objects Trend (oldest -> newest):** `{spark}`")?;
    }

    let summary = history.resource_summary();
    if !summary.is_empty() {
        writeln!(writer)?;
        writeln!(writer, "### Resource Summary")?;
        writeln!(writer)?;
        writeln!(
            writer,
            "| Resource | First | Min | Peak | Current | Net Δ | Peak Bytes |"
        )?;
        writeln!(writer, "|---|---:|---:|---:|---:|---:|---:|")?;
        for s in summary {
            let label = history.registry().label(s.type_id);
            let net = format_signed(s.net_delta());
            let peak_bytes = s
                .peak_bytes
                .map(format_bytes_compact)
                .unwrap_or_else(|| "n/a".to_owned());
            writeln!(
                writer,
                "| `{label}` | {} | {} | {} | {} | `{net}` | {peak_bytes} |",
                s.first_count, s.min_count, s.peak_count, s.current_count
            )?;
        }
    }

    if let Some(diff) = &meta.baseline_diff {
        writeln!(writer)?;
        writeln!(writer, "### Baseline vs Current")?;
        writeln!(writer)?;
        writeln!(writer, "```text")?;
        write!(writer, "{}", diff.format_text_section(false))?;
        writeln!(writer, "```")?;
    }

    if !history.is_empty() {
        writeln!(writer)?;
        writeln!(writer, "### Latest Snapshots (top 10, newest first)")?;
        writeln!(writer)?;
        writeln!(
            writer,
            "| # | Timestamp | Process | Status | Objects | Δ | Memory |"
        )?;
        writeln!(writer, "|---:|---|---|---|---|---:|---:|")?;
        for rec in history.iter_newest_first().take(10) {
            writeln!(
                writer,
                "| {} | `{}` | `{}` | `{}` | {} | `{}` | {} |",
                rec.sequence_no,
                rec.local_timestamp(),
                rec.process_status.as_str(),
                rec.leak_status.as_str(),
                rec.total_objects,
                format_signed(rec.delta_total_objects),
                format_bytes_compact(rec.total_estimated_bytes),
            )?;
        }
    }

    Ok(())
}

fn write_record_line<W: Write>(
    writer: &mut W,
    history: &HistoryBuffer,
    index: usize,
    record: &TickRecord,
) -> io::Result<()> {
    let ts = record.local_timestamp();
    let total_delta = format_signed(record.delta_total_objects);
    let bytes_str = format_bytes_compact(record.total_estimated_bytes);
    let bytes_delta = format_signed_bytes(record.delta_total_bytes);

    write!(
        writer,
        "#{:<5} {ts} | {:<19} | {:<14} | obj={:<6} ({total_delta}) | mem={bytes_str} ({bytes_delta})",
        record.sequence_no,
        record.process_status.as_str(),
        record.leak_status.as_str(),
        record.total_objects
    )?;

    let deltas = history.resource_deltas_at(index);
    if !deltas.is_empty() {
        write!(writer, " | ")?;
        for (i, d) in deltas.iter().enumerate() {
            if i > 0 {
                write!(writer, ", ")?;
            }
            let label = history.registry().label(d.type_id);
            if d.delta_count != 0 {
                write!(
                    writer,
                    "{label}={} ({})",
                    d.count,
                    format_signed(d.delta_count)
                )?;
            } else {
                write!(writer, "{label}={}", d.count)?;
            }
        }
    }

    let events = record.events_slice();
    if !events.is_empty() {
        write!(writer, " | events: ")?;
        for (i, ev) in events.iter().enumerate() {
            if i > 0 {
                write!(writer, "; ")?;
            }
            write!(writer, "{}", ev.format_short())?;
        }
    }

    writeln!(writer)
}

fn json_write_opt_str<W: Write>(writer: &mut W, val: Option<&str>) -> io::Result<()> {
    match val {
        Some(s) => json_write_str(writer, s),
        None => write!(writer, "null"),
    }
}

fn json_write_str<W: Write>(writer: &mut W, s: &str) -> io::Result<()> {
    writer.write_all(b"\"")?;
    for ch in s.chars() {
        match ch {
            '"' => writer.write_all(b"\\\"")?,
            '\\' => writer.write_all(b"\\\\")?,
            '\n' => writer.write_all(b"\\n")?,
            '\r' => writer.write_all(b"\\r")?,
            '\t' => writer.write_all(b"\\t")?,
            '\u{08}' => writer.write_all(b"\\b")?,
            '\u{0C}' => writer.write_all(b"\\f")?,
            c if (c as u32) < 0x20 => {
                let mut esc = String::new();
                let _ = write!(esc, "\\u{:04x}", c as u32);
                writer.write_all(esc.as_bytes())?;
            }
            c => {
                let mut buf = [0_u8; 4];
                writer.write_all(c.encode_utf8(&mut buf).as_bytes())?;
            }
        }
    }
    writer.write_all(b"\"")
}

fn format_signed(value: i64) -> String {
    if value >= 0 {
        format!("+{value}")
    } else {
        value.to_string()
    }
}

fn format_signed_bytes(value: i64) -> String {
    if value >= 0 {
        format!("+{}", format_bytes_compact(value.unsigned_abs()))
    } else {
        format!("-{}", format_bytes_compact(value.unsigned_abs()))
    }
}

fn is_direct_stream_target(path: &Path) -> bool {
    if matches!(
        path.to_str(),
        Some("/dev/stdout" | "/dev/stderr" | "/dev/fd/1" | "/dev/fd/2" | "-")
    ) {
        return true;
    }
    if let Ok(meta) = fs::metadata(path) {
        let ft = meta.file_type();
        return ft.is_fifo() || ft.is_char_device() || ft.is_socket();
    }
    false
}

fn open_direct_write_target(path: &Path) -> Result<File, InspectorError> {
    let actual_path = if path.to_str() == Some("-") {
        Path::new("/dev/stdout")
    } else {
        path
    };
    OpenOptions::new()
        .write(true)
        .open(actual_path)
        .map_err(|source| {
            InspectorError::io("export_open_stream", Some(path.to_path_buf()), source)
        })
}

fn detect_short_os_summary() -> String {
    if let Ok(content) = fs::read_to_string("/etc/os-release") {
        let parsed = crate::system_info::parse_os_release(&content);
        if let Some(pretty) = parsed.get("PRETTY_NAME") {
            return format!("{pretty} ({})", std::env::consts::ARCH);
        }
    }
    format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::export_diagnostic_bundle_with_env;
    use crate::model::{
        AppDetailedSnapshot, AppResourceSummary, ContainerKind, ExtensionCapabilities, PidSource,
        ProcessIdentity, ProcessStatus, ResourceBreakdownRow, ResourceKind,
    };
    use crate::time::resolve_timestamp_with_offset;

    fn sample_detail_named(
        app_name: &str,
        cursors: u64,
        leak_status: LeakStatus,
        cmdline: &str,
    ) -> AppDetailedSnapshot {
        AppDetailedSnapshot {
            summary: AppResourceSummary {
                app_name: app_name.to_owned(),
                is_self: false,
                container: ContainerKind::Native,
                protocol: ClientProtocol::X11,
                client_id: 0x0240_0000,
                client_mask: 0x001f_ffff,
                pid: Some(777),
                process_identity: Some(ProcessIdentity {
                    pid: 777,
                    starttime_ticks: 9999,
                }),
                process_status: ProcessStatus::Running,
                total_objects: cursors + 1,
                pixmap_bytes: 4096,
                other_resource_bytes: 0,
                total_estimated_bytes: 4096,
                leak_status,
                leak_reason: None,
            },
            timestamp: "2026-12-26 12:00:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("alice".to_owned()),
            exe_path: Some(PathBuf::from("/home/alice/bin/myapp")),
            cmdline: Some(cmdline.to_owned()),
            proc_state_char: Some('S'),
            vm_rss_bytes: Some(1024 * 1024),
            windows: Vec::new(),
            resources: vec![
                ResourceBreakdownRow {
                    kind: ResourceKind::Pixmap,
                    count: 1,
                    bytes: Some(4096),
                    delta_count: 0,
                    delta_bytes: None,
                },
                ResourceBreakdownRow {
                    kind: ResourceKind::Cursor,
                    count: cursors,
                    bytes: Some(0),
                    delta_count: 0,
                    delta_bytes: None,
                },
            ],
            leak_explanations: if leak_status == LeakStatus::SuspectedLeak {
                vec!["Cursor count grew monotonically".to_owned()]
            } else {
                Vec::new()
            },
            pid_source: PidSource::XResLocalClientPid,
            open_x11_sockets: Vec::new(),
            debug_notes: Vec::new(),
            trace_summary: None,
            gpu_metrics: None,
        }
    }

    fn sample_detail(cursors: u64, leak_status: LeakStatus, cmdline: &str) -> AppDetailedSnapshot {
        sample_detail_named("My App / Test", cursors, leak_status, cmdline)
    }

    fn sample_meta() -> ExportMetadata {
        ExportMetadata {
            app_version: "0.1.0".to_owned(),
            os_summary: "Astra Linux 1.8 (x86_64)".to_owned(),
            display_server: Some(DisplayServerInfo {
                kind: crate::model::DisplayServerKind::Xorg,
                display: Some(":0".to_owned()),
                wayland_display: None,
                xdg_session_type: Some("x11".to_owned()),
                xdg_current_desktop: Some("fly".to_owned()),
                xwayland_on_demand_idle: false,
                vendor: "The X.Org Foundation".to_owned(),
                release_number: 12_101_000,
                protocol_version: (11, 0),
                resource_id_base: 0x0240_0000,
                resource_id_mask: 0x001f_ffff,
                extensions: ExtensionCapabilities {
                    xres_version: Some((1, 2)),
                    ..ExtensionCapabilities::default()
                },
                monitor_summary: None,
                timestamp: "2026-12-26 12:00:00".to_owned(),
                poll_duration_ms: 4,
                warnings: Vec::new(),
            }),
            server_health: None,
            interval_secs: 1,
            export_timestamp: resolve_timestamp_with_offset(1_798_286_400, 7 * 3600),
            disconnect_note: None,
            baseline_diff: None,
            latest_protocol: ClientProtocol::X11,
            latest_gpu_metrics: None,
            latest_trace_summary: None,
            anonymize: false,
            anonymize_user: None,
            anonymize_host: None,
            debug_logs: Vec::new(),
        }
    }

    #[test]
    fn generates_safe_default_filename() {
        let ts = resolve_timestamp_with_offset(1_798_286_400, 7 * 3600);
        assert_eq!(
            default_export_filename("My App / Test (Beta)!", &ts),
            "display-inspector_my-app-test-beta_20261226_190000.txt"
        );
        assert_eq!(
            default_export_filename_for_format("My App", &ts, ExportFormat::Json),
            "display-inspector_my-app_20261226_190000.json"
        );
        assert_eq!(
            default_bundle_filename("My App", &ts),
            "display-inspector-bundle_my-app_20261226_190000.tar.gz"
        );
        assert_eq!(slugify_app_name("!!!"), "app");
    }

    #[test]
    fn writes_newest_first_and_redacts_secrets() {
        let mut history = HistoryBuffer::new(10);
        let cmd = "/usr/bin/myapp --password=my_secret_pw --token=tok123 MY_API_SECRET=xyz https://bob:hunter2@api.example.com/v1";
        history.record_snapshot(
            &sample_detail(3, LeakStatus::Ok, cmd),
            1_798_286_400,
            7 * 3600,
            Vec::new(),
        );
        history.record_snapshot(
            &sample_detail(8, LeakStatus::SuspectedLeak, cmd),
            1_798_286_401,
            7 * 3600,
            Vec::new(),
        );

        let mut out = Vec::new();
        assert!(write_history_txt(&mut out, &history, &sample_meta()).is_ok());
        let text = String::from_utf8_lossy(&out);

        assert!(text.contains("2026-12-26 19:00:00 UTC+07:00"));
        assert!(text.contains("SUSPECTED LEAK"));
        assert!(text.contains("Cursor=8 (+5)"));
        assert!(!text.contains("my_secret_pw"));
        assert!(!text.contains("tok123"));
        assert!(!text.contains("xyz"));
        assert!(!text.contains("hunter2"));
        assert!(text.contains("***REDACTED***"));

        let idx_new = text.find("#2    ").unwrap_or(usize::MAX);
        let idx_old = text.find("#1    ").unwrap_or(0);
        assert!(idx_new < idx_old, "expected newest record (#2) before #1");
    }

    #[test]
    fn json_contains_schema_version_1_0_and_all_sections() {
        let mut history = HistoryBuffer::new(10);
        history.record_snapshot(
            &sample_detail(2, LeakStatus::Ok, "app --token=secret_tok"),
            1_798_286_400,
            0,
            Vec::new(),
        );
        history.record_snapshot(
            &sample_detail(7, LeakStatus::SuspectedLeak, "app --token=secret_tok"),
            1_798_286_401,
            0,
            Vec::new(),
        );

        let mut out = Vec::new();
        assert!(write_history_json(&mut out, &history, &sample_meta()).is_ok());
        let json = String::from_utf8_lossy(&out);

        assert!(json.contains("\"schema_version\": \"1.0\""));
        assert!(json.contains("\"records\": ["));
        assert!(json.contains("\"sequence_no\": 2"));
        assert!(json.contains("\"sequence_no\": 1"));
        assert!(!json.contains("secret_tok"));
        assert!(json.contains("***REDACTED***"));
        let idx_new = json.find("\"sequence_no\": 2").unwrap_or(usize::MAX);
        let idx_old = json.find("\"sequence_no\": 1").unwrap_or(0);
        assert!(idx_new < idx_old);
    }

    #[test]
    fn csv_escapes_rfc4180_and_neutralizes_formula_injection() {
        let mut history = HistoryBuffer::new(4);
        let evil_name = "=CMD('calc.exe', \"A\")";
        history.record_snapshot(
            &sample_detail_named(evil_name, 5, LeakStatus::Ok, "demo"),
            1_798_286_400,
            0,
            Vec::new(),
        );

        let mut out = Vec::new();
        assert!(write_history_csv(&mut out, &history, &sample_meta()).is_ok());
        let csv = String::from_utf8_lossy(&out);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            "timestamp,record_index,app_name,pid,client_id,protocol,status,total_objects,pixmap_bytes,estimated_bytes,cursor_count,pixmap_count,window_count,gc_count,picture_count,shmseg_count,dmabuf_fds,gpu_mem_bytes,delta_objects,leak_status"
        );
        assert!(lines[1].contains("\"'=CMD('calc.exe', \"\"A\"\")\""));
        assert_eq!(neutralize_csv_formula("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(neutralize_csv_formula("+1+1"), "'+1+1");
        assert_eq!(neutralize_csv_formula("-1"), "'-1");
        assert_eq!(neutralize_csv_formula("safe"), "safe");
    }

    #[test]
    fn markdown_summary_includes_sparkline_and_tables() {
        let mut history = HistoryBuffer::new(8);
        for i in 0..5_u64 {
            history.record_snapshot(
                &sample_detail(i * 3, LeakStatus::Ok, "demo"),
                1_798_286_400 + i,
                0,
                Vec::new(),
            );
        }
        let md = render_history_markdown(&history, &sample_meta());
        assert!(md.contains("## display-inspector"));
        assert!(md.contains("Objects Trend"));
        assert!(md.contains("### Resource Summary"));
        assert!(md.contains("### Latest Snapshots"));
        assert!(md.contains('█'));
    }

    #[test]
    fn bundle_is_valid_gzip_tar_and_sanitizes_all_secrets_and_anonymizes() {
        let mut history = HistoryBuffer::new(8);
        let cmd = "/home/alice/bin/myapp --token=SUPER_SECRET_TOKEN https://alice:PASSWD123@example.org/api";
        history.record_snapshot(
            &sample_detail(4, LeakStatus::SuspectedLeak, cmd),
            1_798_286_400,
            0,
            Vec::new(),
        );

        let mut meta = sample_meta();
        meta.anonymize = true;
        meta.anonymize_user = Some("alice".to_owned());
        meta.anonymize_host = Some("secret-workstation".to_owned());
        meta.debug_logs.push(
            "connected host=secret-workstation path=/home/alice/.Xauthority token=LOG_SECRET_99"
                .to_owned(),
        );

        let fake_env = vec![
            ("DISPLAY".to_owned(), ":0".to_owned()),
            ("XDG_SESSION_TYPE".to_owned(), "x11".to_owned()),
            (
                "XAUTHORITY".to_owned(),
                "/home/alice/.Xauthority".to_owned(),
            ),
            (
                "GITHUB_TOKEN".to_owned(),
                "ghp_SHOULD_NEVER_LEAK".to_owned(),
            ),
            (
                "AWS_SECRET_ACCESS_KEY".to_owned(),
                "AWS_KEY_LEAK".to_owned(),
            ),
        ];

        let dir = std::env::temp_dir().join(format!(
            "display-inspector-bundle-test-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let bundle_path = dir.join("diag.tar.gz");

        let report = export_diagnostic_bundle_with_env(&bundle_path, &history, &meta, fake_env);
        assert!(report.is_ok());

        let gz_bytes = fs::read(&bundle_path).unwrap_or_default();
        assert!(gz_bytes.len() > 512);
        assert_eq!(gz_bytes[0], 0x1f);
        assert_eq!(gz_bytes[1], 0x8b);

        // Verify with system tar -xzOf when available (standard on Linux).
        let output = std::process::Command::new("tar")
            .args(["-tzf"])
            .arg(&bundle_path)
            .output();
        if let Ok(out) = output {
            assert!(out.status.success(), "tar -tzf failed: {:?}", out);
            let listing = String::from_utf8_lossy(&out.stdout);
            for expected in [
                "summary.md",
                "report.txt",
                "history.json",
                "history.csv",
                "environment-diagnostics.txt",
            ] {
                assert!(
                    listing.contains(expected),
                    "missing {expected} in tar listing:\n{listing}"
                );
            }
        }

        // Check decompressed tar contents for zero secret/user/host leaks.
        let extracted = std::process::Command::new("tar")
            .args(["-xzOf"])
            .arg(&bundle_path)
            .output();
        if let Ok(out) = extracted {
            assert!(out.status.success());
            let all_text = String::from_utf8_lossy(&out.stdout);
            for forbidden in [
                "SUPER_SECRET_TOKEN",
                "PASSWD123",
                "LOG_SECRET_99",
                "ghp_SHOULD_NEVER_LEAK",
                "AWS_KEY_LEAK",
                "/home/alice",
                "secret-workstation",
            ] {
                assert!(
                    !all_text.contains(forbidden),
                    "forbidden secret/PII leaked into bundle: {forbidden}"
                );
            }
            assert!(all_text.contains("/home/<USER>"));
            assert!(all_text.contains("<HOST>"));
            assert!(all_text.contains("\"schema_version\": \"1.0\""));
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_export_handles_10000_records_quickly_in_all_formats() {
        let mut history = HistoryBuffer::default();
        let base_snap = sample_detail(5, LeakStatus::Ok, "/usr/bin/myapp");
        for i in 0..10_000_u64 {
            history.record_snapshot(&base_snap, 1_798_286_400 + i, 0, Vec::new());
        }

        let dir = std::env::temp_dir().join(format!(
            "display-inspector-export-test-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let meta = sample_meta();

        for fmt in ExportFormat::ALL {
            let path = dir.join(format!("history.{}", fmt.extension()));
            let start = std::time::Instant::now();
            let report = export_history(&path, fmt, &history, &meta);
            let elapsed = start.elapsed();
            assert!(report.is_ok(), "export failed for {fmt:?}");
            if let Ok(report) = report {
                assert_eq!(report.records_written, 10_000);
                assert!(report.atomic_rename_used);
            }
            assert!(
                elapsed.as_secs() < 5,
                "export for {fmt:?} took unexpectedly long: {elapsed:?}"
            );
            let file_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            assert!(file_len > 1_000, "empty output for {fmt:?}");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_to_missing_directory_returns_structured_io_error() {
        let history = HistoryBuffer::new(4);
        let bad_path = Path::new("/nonexistent-display-inspector-dir-99999/report.txt");
        let err = export_history_txt(bad_path, &history, &sample_meta());
        assert!(err.is_err());
        if let Err(e) = err {
            let report = e.to_report(crate::Language::En);
            assert_eq!(report.code, crate::ErrorCode::Io);
            assert_eq!(report.remediation_steps.len(), 2);
        }
    }

    #[test]
    fn export_includes_baseline_diff_section() {
        let mut history = HistoryBuffer::new(4);
        let d1 = sample_detail(5, LeakStatus::Ok, "demo-app");
        history.record_snapshot(&d1, 1_798_286_400, 0, Vec::new());

        let base_snap = crate::baseline::BaselineSnapshot::from_app_detail(
            &d1,
            &resolve_timestamp_with_offset(1_798_286_400, 0),
            Some(1),
        );
        let d2 = sample_detail(12, LeakStatus::SuspectedLeak, "demo-app");
        history.record_snapshot(&d2, 1_798_286_405, 0, Vec::new());

        let mut meta = sample_meta();
        meta.baseline_diff = Some(base_snap.diff_app(&d2));

        let mut out = Vec::new();
        assert!(write_history_txt(&mut out, &history, &meta).is_ok());
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("--- Baseline vs Current Comparison ---"));
        assert!(text.contains("UNRECLAIMED"));
        assert!(text.contains("+7"));
    }
}
