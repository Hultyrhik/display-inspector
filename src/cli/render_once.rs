//! Non-interactive (`--once`, conflict, not-found) snapshot renderers with `BrokenPipe` safety.

use std::io::{self, Write};

use display_inspector_core::{
    format_bytes_compact, format_client_id, sanitize_display_text, t, AppDetailedSnapshot,
    ClientListSnapshot, DebugLogBuffer, ErrorReport, InspectorError, Language, LeakStatus, TextKey,
    TimestampInfo,
};

use super::match_app::{
    disambiguation_command, format_client_badge_name, primary_window_title, WaylandProcessHint,
};
use super::terminal::{write_all_pipe_safe, GlyphSet};

/// Rendering options for non-interactive snapshots.
#[derive(Debug, Clone, Copy)]
pub struct OnceRenderOptions {
    pub use_color: bool,
    pub ascii: bool,
    pub debug: bool,
    pub leaks_only: bool,
    pub lang: Language,
}

fn writeln_pipe_safe(writer: &mut impl Write, line: &str) -> io::Result<bool> {
    if !write_all_pipe_safe(writer, line.as_bytes())? {
        return Ok(false);
    }
    write_all_pipe_safe(writer, b"\n")
}

/// Writes the client list snapshot table to `writer`, returning `Ok(false)` on `BrokenPipe`.
pub fn write_client_list_once(
    writer: &mut impl Write,
    snapshot: &ClientListSnapshot,
    timestamp: &TimestampInfo,
    opts: OnceRenderOptions,
    log_buffer: Option<&DebugLogBuffer>,
) -> io::Result<bool> {
    let glyphs = GlyphSet::new(opts.ascii);
    let rows: Vec<_> = snapshot
        .clients
        .iter()
        .filter(|c| {
            if opts.leaks_only {
                !c.is_self && c.leak_status != LeakStatus::Ok
            } else {
                true
            }
        })
        .collect();

    let total_objects: u64 = rows.iter().map(|c| c.total_objects).sum();
    let total_bytes: u64 = rows.iter().map(|c| c.total_estimated_bytes).sum();
    let leak_count = rows
        .iter()
        .filter(|c| !c.is_self && c.leak_status != LeakStatus::Ok)
        .count();

    let header = format!(
        "[{} {}] Display: {} ({}) | Clients: {} | Objects: {} | Mem: {} | Leaks: {} | Poll: {} ms",
        timestamp.local_formatted,
        timestamp.utc_offset_label,
        snapshot.server.display.as_deref().unwrap_or("<unset>"),
        snapshot.server.kind.as_str(),
        rows.len(),
        total_objects,
        format_bytes_compact(total_bytes),
        leak_count,
        snapshot.server.poll_duration_ms,
    );
    if !writeln_pipe_safe(writer, &header)? {
        return Ok(false);
    }

    let col_header = format!(
        "{:<26} {:>7} {:<10} {:<16} {:>8} {:>10} {:<15}",
        "APP_NAME", "PID", "CLIENT_ID", "STATUS", "OBJECTS", "MEMORY", "LEAK_STATUS"
    );
    if !writeln_pipe_safe(writer, &col_header)? {
        return Ok(false);
    }
    let sep = glyphs.hline.repeat(col_header.len());
    if !writeln_pipe_safe(writer, &sep)? {
        return Ok(false);
    }

    if rows.is_empty() {
        let msg = if opts.leaks_only {
            "No clients with leak or orphan indicators detected (excluding [self])."
        } else {
            "No active display clients found."
        };
        if !writeln_pipe_safe(writer, msg)? {
            return Ok(false);
        }
    } else {
        for client in rows {
            let pid_str = client.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
            let name = sanitize_display_text(&format_client_badge_name(client));
            let leak_raw = client.leak_status.as_str();
            let leak_col = colorize_leak(leak_raw, client.leak_status, opts.use_color, glyphs);
            let line = format!(
                "{:<26} {:>7} {:<10} {:<16} {:>8} {:>10} {}",
                truncate_chars(&name, 26),
                pid_str,
                format_client_id(client.client_id),
                truncate_chars(client.process_status.as_str(), 16),
                client.total_objects,
                format_bytes_compact(client.total_estimated_bytes),
                leak_col,
            );
            if !writeln_pipe_safe(writer, &line)? {
                return Ok(false);
            }
        }
    }

    if opts.debug {
        let monitors_label = snapshot
            .server
            .monitor_summary
            .map_or_else(|| "N/A".to_owned(), |m| m.compact_label());
        let ext_line = format!(
            "--- Server Extensions ---\n  XRes: {:?} | RECORD: {} | RandR: {} | SHM: {} | XFixes: {} | Render: {}\n  Monitors (RandR Current): {}",
            snapshot.server.extensions.xres_version,
            snapshot.server.extensions.has_record,
            snapshot.server.extensions.has_randr,
            snapshot.server.extensions.has_shm,
            snapshot.server.extensions.has_xfixes,
            snapshot.server.extensions.has_render,
            monitors_label,
        );
        if !writeln_pipe_safe(writer, &ext_line)? {
            return Ok(false);
        }
        for warning in &snapshot.server.warnings {
            if !writeln_pipe_safe(writer, &format!("  warning: {warning}"))? {
                return Ok(false);
            }
        }
        if let Some(buf) = log_buffer {
            if !write_debug_buffer(writer, buf, opts.lang)? {
                return Ok(false);
            }
        }
    }

    Ok(true)
}

/// Writes a detailed single-application snapshot to `writer`, returning `Ok(false)` on `BrokenPipe`.
pub fn write_app_detail_once(
    writer: &mut impl Write,
    detail: &AppDetailedSnapshot,
    timestamp: &TimestampInfo,
    opts: OnceRenderOptions,
    log_buffer: Option<&DebugLogBuffer>,
) -> io::Result<bool> {
    let glyphs = GlyphSet::new(opts.ascii);
    let summary = &detail.summary;
    let name = sanitize_display_text(&format_client_badge_name(summary));
    let leak_label = colorize_leak(
        summary.leak_status.as_str(),
        summary.leak_status,
        opts.use_color,
        glyphs,
    );

    let header = format!(
        "[{} {}] Application: {} | Client ID: {} | PID: {} | Status: {} | Leak: {}",
        timestamp.local_formatted,
        timestamp.utc_offset_label,
        name,
        format_client_id(summary.client_id),
        summary
            .pid
            .map_or_else(|| "-".to_owned(), |p| p.to_string()),
        summary.process_status.as_str(),
        leak_label,
    );
    if !writeln_pipe_safe(writer, &header)? {
        return Ok(false);
    }

    if summary.leak_status == LeakStatus::OrphanedLeak {
        let banner = format!(
            "{} ORPHANED POST-EXIT LEAK: process exited, {} object(s) retained by server!",
            glyphs.marker_orphan, summary.total_objects
        );
        if !writeln_pipe_safe(writer, &banner)? {
            return Ok(false);
        }
    }

    if let Some(exe) = &detail.exe_path {
        if !writeln_pipe_safe(writer, &format!("Executable : {}", exe.display()))? {
            return Ok(false);
        }
    }
    if let Some(cmd) = &detail.cmdline {
        if !writeln_pipe_safe(
            writer,
            &format!("Command    : {}", sanitize_display_text(cmd)),
        )? {
            return Ok(false);
        }
    }
    if let Some(rss) = detail.vm_rss_bytes {
        if !writeln_pipe_safe(
            writer,
            &format!("Process RSS: {}", format_bytes_compact(rss)),
        )? {
            return Ok(false);
        }
    }
    if !detail.windows.is_empty() {
        if !writeln_pipe_safe(writer, &format!("Windows    : {}", detail.windows.len()))? {
            return Ok(false);
        }
        for win in detail.windows.iter().take(10) {
            let title = win
                .title
                .as_deref()
                .map(sanitize_display_text)
                .unwrap_or_else(|| "<untitled>".to_owned());
            let class_str = win
                .wm_class
                .as_ref()
                .map(|(i, c)| format!(" [{i}/{c}]"))
                .unwrap_or_default();
            if !writeln_pipe_safe(
                writer,
                &format!("  - {} {}{}", format_client_id(win.xid), title, class_str),
            )? {
                return Ok(false);
            }
        }
    }

    let tbl_header = format!(
        "{:<16} {:>10} {:>12} {:>10} {:>12}",
        "RESOURCE",
        "COUNT",
        "BYTES",
        format!("{} TICK", glyphs.delta_label),
        format!("{} BYTES", glyphs.delta_label),
    );
    if !writeln_pipe_safe(writer, "")? || !writeln_pipe_safe(writer, &tbl_header)? {
        return Ok(false);
    }
    if !writeln_pipe_safe(writer, &glyphs.hline.repeat(tbl_header.len()))? {
        return Ok(false);
    }

    for row in &detail.resources {
        let bytes_str = row
            .bytes
            .map_or_else(|| "-".to_owned(), format_bytes_compact);
        let d_count = format_signed(row.delta_count);
        let d_bytes = row
            .delta_bytes
            .map_or_else(|| "-".to_owned(), format_signed_bytes);
        let line = format!(
            "{:<16} {:>10} {:>12} {:>10} {:>12}",
            truncate_chars(row.kind.as_str(), 16),
            row.count,
            bytes_str,
            d_count,
            d_bytes,
        );
        if !writeln_pipe_safe(writer, &line)? {
            return Ok(false);
        }
    }

    for exp in &detail.leak_explanations {
        if !writeln_pipe_safe(writer, &format!("  {} {exp}", glyphs.bullet))? {
            return Ok(false);
        }
    }

    if let Some(gpu) = &detail.gpu_metrics {
        if gpu.has_any_data() || summary.protocol == display_inspector_core::ClientProtocol::Wayland
        {
            if !writeln_pipe_safe(writer, "--- GPU / DRM / DMA-BUF ---")? {
                return Ok(false);
            }
            if summary.protocol == display_inspector_core::ClientProtocol::Wayland
                && !writeln_pipe_safe(
                    writer,
                    "  Protocol: Native Wayland (no X11 XIDs; monitoring Wayland sockets, DRM/DMA-BUF, and VmRSS)",
                )?
            {
                return Ok(false);
            }
            let driver = gpu.drm_driver.as_deref().unwrap_or("-");
            let cid = gpu
                .drm_client_id
                .map_or_else(|| "-".to_owned(), |v| v.to_string());
            let drm_line = if gpu.has_drm_memory_stats {
                format!(
                    "  DRM: driver={driver} client_id={cid} fds={} | VRAM={} GTT={} System={}",
                    gpu.drm_fd_count,
                    format_bytes_compact(gpu.drm_vram_bytes),
                    format_bytes_compact(gpu.drm_gtt_bytes),
                    format_bytes_compact(gpu.drm_system_bytes),
                )
            } else {
                format!(
                    "  DRM: driver={driver} client_id={cid} fds={} | memory stats: N/A (access={})",
                    gpu.drm_fd_count,
                    gpu.access_status.as_str(),
                )
            };
            if !writeln_pipe_safe(writer, &drm_line)? {
                return Ok(false);
            }
            let dmabuf_line = format!(
                "  DMA-BUF: fds={} unique={} ({}) shared_with_compositor={} | Wayland sockets={}",
                gpu.dmabuf_fd_count,
                gpu.unique_dmabuf_count,
                format_bytes_compact(gpu.unique_dmabuf_bytes),
                gpu.shared_with_compositor_count,
                gpu.wayland_socket_count,
            );
            if !writeln_pipe_safe(writer, &dmabuf_line)? {
                return Ok(false);
            }
        }
    }

    if opts.debug {
        let meta_line = format!(
            "--- Debug Details ---\n  PID source: {} | Mask: 0x{:08x} | Open X11 sockets: {}",
            detail.pid_source.as_str(),
            summary.client_mask,
            detail.open_x11_sockets.len(),
        );
        if !writeln_pipe_safe(writer, &meta_line)? {
            return Ok(false);
        }
        for note in &detail.debug_notes {
            if !writeln_pipe_safe(writer, &format!("  note: {note}"))? {
                return Ok(false);
            }
        }
        if let Some(buf) = log_buffer {
            if !write_debug_buffer(writer, buf, opts.lang)? {
                return Ok(false);
            }
        }
    }

    Ok(true)
}

/// Writes a disambiguation table of conflicting `-a` candidates (typically to `stderr`).
pub fn write_conflict_table(
    writer: &mut impl Write,
    app_query: &str,
    snapshot: &ClientListSnapshot,
    candidate_indices: &[usize],
    ascii: bool,
) -> io::Result<bool> {
    let glyphs = GlyphSet::new(ascii);
    let intro = format!(
        "Multiple clients ({}) matched '-a {app_query}'. Specify --pid or --id to disambiguate:",
        candidate_indices.len()
    );
    if !writeln_pipe_safe(writer, &intro)? {
        return Ok(false);
    }

    let hdr = format!(
        "{:>2}  {:<22} {:>7} {:<10} {:<20} {:>7} {:>9} {:<14}",
        "#", "APP_NAME", "PID", "CLIENT_ID", "WINDOW_TITLE", "OBJECTS", "MEMORY", "STATUS"
    );
    if !writeln_pipe_safe(writer, &hdr)?
        || !writeln_pipe_safe(writer, &glyphs.hline.repeat(hdr.len()))?
    {
        return Ok(false);
    }

    for (pos, &idx) in candidate_indices.iter().enumerate() {
        let client = &snapshot.clients[idx];
        let pid_str = client.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
        let title = primary_window_title(snapshot, client.client_id)
            .map(|t| sanitize_display_text(&t))
            .unwrap_or_else(|| "-".to_owned());
        let line = format!(
            "{:>2}  {:<22} {:>7} {:<10} {:<20} {:>7} {:>9} {:<14}",
            pos + 1,
            truncate_chars(
                &sanitize_display_text(&format_client_badge_name(client)),
                22
            ),
            pid_str,
            format_client_id(client.client_id),
            truncate_chars(&title, 20),
            client.total_objects,
            format_bytes_compact(client.total_estimated_bytes),
            truncate_chars(client.process_status.as_str(), 14),
        );
        if !writeln_pipe_safe(writer, &line)? {
            return Ok(false);
        }
    }

    if !writeln_pipe_safe(writer, "")? || !writeln_pipe_safe(writer, "Copyable commands:")? {
        return Ok(false);
    }
    for &idx in candidate_indices.iter().take(10) {
        let cmd = disambiguation_command(app_query, &snapshot.clients[idx]);
        if !writeln_pipe_safe(writer, &format!("  {cmd}"))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Writes a structured `ErrorReport` plus fuzzy name and native Wayland hints when `-a` finds 0 matches.
pub fn write_not_found_report(
    writer: &mut impl Write,
    app_query: &str,
    suggestions: &[String],
    wayland_active: bool,
    wayland_processes: &[WaylandProcessHint],
    lang: Language,
    debug: bool,
) -> io::Result<bool> {
    let mut report: ErrorReport = InspectorError::Config {
        detail: format!("no X11/XWayland client matched '{app_query}'"),
    }
    .to_report(lang);

    report.summary = format!("No display client matched '-a {app_query}'");
    if !wayland_processes.is_empty() {
        report.probable_cause =
            "Matching process(es) exist in /proc without an X11 connection — likely running as a native Wayland client on this session"
                .to_owned();
    } else if wayland_active {
        report.probable_cause = format!(
            "No active X11/XWayland client matches '{app_query}' (the app may be closed or running natively on Wayland)"
        );
    } else {
        report.probable_cause =
            format!("No active client matches '{app_query}' on the connected display server");
    }

    report.remediation_steps.clear();
    if !suggestions.is_empty() {
        report
            .remediation_steps
            .push(format!("Did you mean: {}", suggestions.join(", ")));
    }
    if !wayland_processes.is_empty() {
        let procs: Vec<String> = wayland_processes
            .iter()
            .map(|p| format!("{} (PID {})", p.name, p.pid))
            .collect();
        report.remediation_steps.push(format!(
            "Native Wayland candidate(s) in /proc: {}",
            procs.join(", ")
        ));
    } else if wayland_active {
        report.remediation_steps.push(
            "Check whether the app is a native Wayland client (use --system-info to inspect the active Wayland stack)."
                .to_owned(),
        );
    }
    report
        .remediation_steps
        .push("Run 'display-inspector --once' to list all active X11/XWayland clients.".to_owned());

    let text = report.format_human(lang, debug);
    write_all_pipe_safe(writer, text.as_bytes())
}

fn write_debug_buffer(
    writer: &mut impl Write,
    log_buffer: &DebugLogBuffer,
    lang: Language,
) -> io::Result<bool> {
    if !writeln_pipe_safe(
        writer,
        &format!("--- {} ---", t(lang, TextKey::DebugPanelTitle)),
    )? {
        return Ok(false);
    }
    for entry in log_buffer.snapshot_newest_first() {
        if !writeln_pipe_safe(writer, &entry.format_line())? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn colorize_leak(label: &str, status: LeakStatus, use_color: bool, glyphs: GlyphSet) -> String {
    let text = match status {
        LeakStatus::Ok => label.to_owned(),
        LeakStatus::Growing => format!("{} {label}", glyphs.arrow_up),
        LeakStatus::SuspectedLeak => format!("{} {label}", glyphs.marker_leak),
        LeakStatus::OrphanedLeak => format!("{} {label}", glyphs.marker_orphan),
    };
    if !use_color {
        return text;
    }
    let code = match status {
        LeakStatus::Ok => "32",
        LeakStatus::Growing => "33",
        LeakStatus::SuspectedLeak => "31",
        LeakStatus::OrphanedLeak => "1;31",
    };
    format!("\x1b[{code}m{text}\x1b[0m")
}

/// Formats a signed integer with explicit `+` for positive changes.
#[must_use]
pub fn format_signed(value: i64) -> String {
    if value > 0 {
        format!("+{value}")
    } else {
        value.to_string()
    }
}

/// Formats a signed byte count compactly with explicit `+` / `-`.
#[must_use]
pub fn format_signed_bytes(value: i64) -> String {
    if value == 0 {
        return "0 B".to_owned();
    }
    let abs = value.unsigned_abs();
    let mag = format_bytes_compact(abs);
    if value > 0 {
        format!("+{mag}")
    } else {
        format!("-{mag}")
    }
}

/// Truncates `text` cleanly at a UTF-8 char boundary to at most `max_chars` chars.
#[must_use]
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 1 {
        return text.chars().take(max_chars).collect();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('~');
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use display_inspector_core::{
        AppResourceSummary, ContainerKind, DisplayServerInfo, DisplayServerKind,
        ExtensionCapabilities, PidSource, ProcessStatus, ResourceBreakdownRow, ResourceKind,
    };

    use super::*;

    struct FailingPipe;
    impl Write for FailingPipe {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn sample_snapshot() -> ClientListSnapshot {
        let server = DisplayServerInfo {
            kind: DisplayServerKind::Xorg,
            display: Some(":0".to_owned()),
            wayland_display: None,
            xdg_session_type: Some("x11".to_owned()),
            xdg_current_desktop: None,
            xwayland_on_demand_idle: false,
            vendor: "X".to_owned(),
            release_number: 1,
            protocol_version: (11, 0),
            resource_id_base: 0x0100_0000,
            resource_id_mask: 0x001f_ffff,
            extensions: ExtensionCapabilities::default(),
            monitor_summary: None,
            timestamp: "2026-12-26 12:00:00".to_owned(),
            poll_duration_ms: 3,
            warnings: Vec::new(),
        };
        let clients = vec![
            AppResourceSummary {
                app_name: "display-inspector".to_owned(),
                is_self: true,
                container: ContainerKind::Native,
                protocol: display_inspector_core::ClientProtocol::X11,
                client_id: 0x0100_0000,
                client_mask: 0x001f_ffff,
                pid: Some(10),
                process_identity: None,
                process_status: ProcessStatus::Running,
                total_objects: 3,
                pixmap_bytes: 0,
                other_resource_bytes: 0,
                total_estimated_bytes: 0,
                leak_status: LeakStatus::SuspectedLeak,
                leak_reason: None,
            },
            AppResourceSummary {
                app_name: "leaky".to_owned(),
                is_self: false,
                container: ContainerKind::Snap,
                protocol: display_inspector_core::ClientProtocol::X11,
                client_id: 0x0200_0000,
                client_mask: 0x001f_ffff,
                pid: Some(20),
                process_identity: None,
                process_status: ProcessStatus::ExitedOrphaned,
                total_objects: 42,
                pixmap_bytes: 4096,
                other_resource_bytes: 0,
                total_estimated_bytes: 4096,
                leak_status: LeakStatus::OrphanedLeak,
                leak_reason: None,
            },
        ];
        ClientListSnapshot {
            server,
            clients,
            details_by_client: BTreeMap::new(),
        }
    }

    #[test]
    fn leaks_only_excludes_self_and_ascii_mode_has_no_ansi() {
        let snap = sample_snapshot();
        let ts = TimestampInfo {
            unix_secs: 0,
            utc_offset_secs: 0,
            local_formatted: "2026-12-26 12:00:00".to_owned(),
            utc_offset_label: "UTC+00:00".to_owned(),
        };
        let opts = OnceRenderOptions {
            use_color: false,
            ascii: true,
            debug: false,
            leaks_only: true,
            lang: Language::En,
        };
        let mut out = Vec::new();
        assert!(write_client_list_once(&mut out, &snap, &ts, opts, None).unwrap());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("leaky [Snap]"));
        assert!(!text.contains("[self]"));
        assert!(!text.contains("\x1b["));
    }

    #[test]
    fn broken_pipe_during_render_once_returns_false_cleanly() {
        let snap = sample_snapshot();
        let ts = TimestampInfo {
            unix_secs: 0,
            utc_offset_secs: 0,
            local_formatted: "2026-12-26 12:00:00".to_owned(),
            utc_offset_label: "UTC+00:00".to_owned(),
        };
        let opts = OnceRenderOptions {
            use_color: false,
            ascii: true,
            debug: false,
            leaks_only: false,
            lang: Language::En,
        };
        let mut sink = FailingPipe;
        assert!(!write_client_list_once(&mut sink, &snap, &ts, opts, None).unwrap());
    }

    #[test]
    fn detail_once_renders_orphan_banner_and_resources() {
        let snap = sample_snapshot();
        let detail = AppDetailedSnapshot {
            summary: snap.clients[1].clone(),
            timestamp: "2026-12-26 12:00:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("dev".to_owned()),
            exe_path: None,
            cmdline: None,
            proc_state_char: None,
            vm_rss_bytes: Some(2048),
            windows: Vec::new(),
            resources: vec![ResourceBreakdownRow {
                kind: ResourceKind::Cursor,
                count: 42,
                bytes: Some(0),
                delta_count: 5,
                delta_bytes: Some(0),
            }],
            leak_explanations: vec!["RetainPermanent set".to_owned()],
            pid_source: PidSource::XResLocalClientPid,
            open_x11_sockets: Vec::new(),
            debug_notes: Vec::new(),
            trace_summary: None,
            gpu_metrics: None,
        };
        let ts = TimestampInfo {
            unix_secs: 0,
            utc_offset_secs: 0,
            local_formatted: "2026-12-26 12:00:00".to_owned(),
            utc_offset_label: "UTC+00:00".to_owned(),
        };
        let opts = OnceRenderOptions {
            use_color: false,
            ascii: true,
            debug: false,
            leaks_only: false,
            lang: Language::En,
        };
        let mut out = Vec::new();
        assert!(write_app_detail_once(&mut out, &detail, &ts, opts, None).unwrap());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("ORPHANED POST-EXIT LEAK"));
        assert!(text.contains("Cursor"));
        assert!(text.contains("+5"));
    }
}
