//! Streaming, atomic plain-text (`.txt`) exporter for [`HistoryBuffer`] (ADR-004, ADR-008).
//!
//! Guarantees:
//! - Writes strictly via streaming [`BufWriter`] (zero giant intermediate `String`).
//! - Uses temp-file + `flush()` + `sync_all()` + atomic `rename` for regular disk files so
//!   disk-full or crash errors never corrupt a previous report.
//! - Automatically switches to direct streaming for special targets (`/dev/stdout`, `/dev/stderr`,
//!   named pipes / FIFOs, character devices).
//! - Outputs records strictly **newest-first** (matching the UI table) and ensures `cmdline`
//!   secrets remain redacted.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::baseline::AppDiff;
use crate::error::InspectorError;
use crate::history::{HistoryBuffer, TickRecord};
use crate::leak::format_bytes_compact;
use crate::model::{format_client_id, DisplayServerInfo, LeakStatus};
use crate::server_health::XidSpaceInfo;
use crate::time::{current_local_timestamp, TimestampInfo};

const MAX_SLUG_LEN: usize = 48;

/// Metadata included in the header of an exported `.txt` diagnostic report.
#[derive(Debug, Clone)]
pub struct ExportMetadata {
    pub app_version: String,
    pub os_summary: String,
    pub display_server: Option<DisplayServerInfo>,
    pub interval_secs: u64,
    pub export_timestamp: TimestampInfo,
    pub disconnect_note: Option<String>,
    /// Optional active Baseline vs Current comparison rendered in the report.
    pub baseline_diff: Option<AppDiff>,
}

impl ExportMetadata {
    /// Builds default export metadata using the current version and local timestamp.
    #[must_use]
    pub fn now(display_server: Option<DisplayServerInfo>, interval_secs: u64) -> Self {
        Self {
            app_version: crate::app_version().to_owned(),
            os_summary: detect_short_os_summary(),
            display_server,
            interval_secs,
            export_timestamp: current_local_timestamp(),
            disconnect_note: None,
            baseline_diff: None,
        }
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

/// Generates the default export filename: `display-inspector_<app-slug>_<YYYYMMDD_HHMMSS>.txt`.
#[must_use]
pub fn default_export_filename(app_name: &str, timestamp: &TimestampInfo) -> String {
    format!(
        "display-inspector_{}_{}.txt",
        slugify_app_name(app_name),
        timestamp.filename_stamp()
    )
}

/// Exports all retained records in `history` (newest-first) to `path`.
///
/// Regular files use same-directory temp file + `flush()` + `sync_all()` + atomic `rename`.
/// Special destinations (`/dev/stdout`, `/dev/stderr`, FIFOs, char devices) stream directly.
pub fn export_history_txt(
    path: &Path,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> Result<ExportReport, InspectorError> {
    if is_direct_stream_target(path) {
        let file = open_direct_write_target(path)?;
        let mut writer = BufWriter::new(file);
        write_history_txt(&mut writer, history, meta)
            .and_then(|()| writer.flush())
            .map_err(|source| {
                InspectorError::io("export_txt_stream", Some(path.to_path_buf()), source)
            })?;
        return Ok(ExportReport {
            path: path.to_path_buf(),
            records_written: history.len(),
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
        .map_err(|source| {
            InspectorError::io("export_txt_create_tmp", Some(tmp_path.clone()), source)
        })?;

    let write_result = {
        let mut writer = BufWriter::new(tmp_file);
        write_history_txt(&mut writer, history, meta)
            .and_then(|()| writer.flush())
            .and_then(|()| writer.into_inner().map_err(|e| e.into_error()))
            .and_then(|f| f.sync_all())
    };

    if let Err(source) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(InspectorError::io(
            "export_txt_write",
            Some(tmp_path),
            source,
        ));
    }

    if let Err(source) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(InspectorError::io(
            "export_txt_rename",
            Some(path.to_path_buf()),
            source,
        ));
    }

    Ok(ExportReport {
        path: path.to_path_buf(),
        records_written: history.len(),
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
        writeln!(writer, "Disconnect Note: {note}")?;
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
            m.app_name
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
            writeln!(
                writer,
                "User           : {user} (uid={})",
                m.uid.unwrap_or(0)
            )?;
        }
        if let Some(exe) = &m.exe_path {
            writeln!(writer, "Executable     : {}", exe.display())?;
        }
        if let Some(cmd) = &m.cmdline_redacted {
            writeln!(writer, "Command Line   : {cmd}")?;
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
            writeln!(writer, "  * {explanation}")?;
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
            InspectorError::io("export_txt_open_stream", Some(path.to_path_buf()), source)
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
    use crate::model::{
        AppDetailedSnapshot, AppResourceSummary, ContainerKind, ExtensionCapabilities, PidSource,
        ProcessIdentity, ProcessStatus, ResourceBreakdownRow, ResourceKind,
    };
    use crate::time::resolve_timestamp_with_offset;

    fn sample_detail(cursors: u64, leak_status: LeakStatus, cmdline: &str) -> AppDetailedSnapshot {
        AppDetailedSnapshot {
            summary: AppResourceSummary {
                app_name: "My App / Test".to_owned(),
                is_self: false,
                container: ContainerKind::Native,
                protocol: crate::gpu_wayland::ClientProtocol::X11,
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
            user_name: Some("dev".to_owned()),
            exe_path: Some(PathBuf::from("/usr/bin/myapp")),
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
                timestamp: "2026-12-26 12:00:00".to_owned(),
                poll_duration_ms: 4,
                warnings: Vec::new(),
            }),
            interval_secs: 1,
            export_timestamp: resolve_timestamp_with_offset(1_798_286_400, 7 * 3600),
            disconnect_note: None,
            baseline_diff: None,
        }
    }

    #[test]
    fn generates_safe_default_filename() {
        let ts = resolve_timestamp_with_offset(1_798_286_400, 7 * 3600);
        assert_eq!(
            default_export_filename("My App / Test (Beta)!", &ts),
            "display-inspector_my-app-test-beta_20261226_190000.txt"
        );
        assert_eq!(slugify_app_name("!!!"), "app");
    }

    #[test]
    fn writes_newest_first_and_redacts_secrets() {
        let mut history = HistoryBuffer::new(10);
        let cmd = "/usr/bin/myapp --password=my_secret_pw --token=tok123 MY_API_SECRET=xyz";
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
        let res = write_history_txt(&mut out, &history, &sample_meta());
        assert!(res.is_ok());
        let text = String::from_utf8_lossy(&out);

        assert!(text.contains("2026-12-26 19:00:00 UTC+07:00"));
        assert!(text.contains("Astra Linux 1.8"));
        assert!(text.contains("purged_unchanged=0"));
        assert!(text.contains("SUSPECTED LEAK"));
        assert!(text.contains("Cursor=8 (+5)"));
        assert!(!text.contains("my_secret_pw"));
        assert!(!text.contains("tok123"));
        assert!(!text.contains("xyz"));
        assert!(text.contains("***REDACTED***"));

        let idx_new = text.find("#2    ").unwrap_or(usize::MAX);
        let idx_old = text.find("#1    ").unwrap_or(0);
        assert!(idx_new < idx_old, "expected newest record (#2) before #1");
    }

    #[test]
    fn atomic_export_handles_10000_records_quickly() {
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
        let path = dir.join("history.txt");

        let report = export_history_txt(&path, &history, &sample_meta());
        assert!(report.is_ok());
        if let Ok(report) = report {
            assert_eq!(report.records_written, 10_000);
            assert!(report.atomic_rename_used);
        }
        let file_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        assert!(file_len > 100_000);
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
