//! Pure-Rust sanitized diagnostic bundle (`.tar.gz`) exporter (task 017).
//!
//! Writes a POSIX `ustar` tar stream wrapped in an RFC-1952 `.gz` container
//! (using RFC-1951 stored DEFLATE blocks + IEEE 802.3 CRC-32) with zero
//! external dependencies, zero `unsafe`, and zero shell invocations.
//!
//! Bundle contents:
//! - `summary.md`
//! - `report.txt`
//! - `history.json`
//! - `history.csv`
//! - `environment-diagnostics.txt`
//!
//! Privacy & security guarantees:
//! - Never reads or embeds `.Xauthority` or any authentication cookie contents.
//! - Filters environment variables strictly via [`DISPLAY_ENV_ALLOWLIST`].
//! - Applies URL/key-value secret redaction to all command lines and logs.
//! - When `meta.anonymize` is `true`, masks `/home/<user>` -> `/home/<USER>`,
//!   the active username, and the local hostname across every archived file.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::InspectorError;
use crate::export::{
    anonymize_text, filter_allowed_env, redact_url_credentials, write_history_csv,
    write_history_json, write_history_md, write_history_txt, ExportMetadata, ExportReport,
};
use crate::history::HistoryBuffer;
use crate::server_health::XidSpaceInfo;
use crate::system_info::redact_sensitive_cmdline;

/// Maximum payload bytes allowed in a single RFC-1951 stored DEFLATE block.
const MAX_DEFLATE_STORED_BLOCK: usize = 65_535;
/// POSIX `ustar` tar block size in bytes.
const TAR_BLOCK_SIZE: usize = 512;

/// Generates the sanitized `.tar.gz` bug-report bundle atomically at `path`.
pub fn export_diagnostic_bundle(
    path: &Path,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
) -> Result<ExportReport, InspectorError> {
    export_diagnostic_bundle_with_env(path, history, meta, std::env::vars())
}

/// Generates the sanitized `.tar.gz` bundle using an explicit env iterator (for testing).
pub fn export_diagnostic_bundle_with_env(
    path: &Path,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
    env_vars: impl IntoIterator<Item = (String, String)>,
) -> Result<ExportReport, InspectorError> {
    let parent_dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bundle.tar.gz");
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
            InspectorError::io("export_bundle_create_tmp", Some(tmp_path.clone()), source)
        })?;

    let write_result: io::Result<()> = (|| {
        let mut gz = GzipStoredWriter::new(BufWriter::new(tmp_file))?;
        write_bundle_tar(&mut gz, history, meta, env_vars)?;
        let mut bw = gz.finish()?;
        bw.flush()?;
        bw.into_inner().map_err(|e| e.into_error())?.sync_all()
    })();

    if let Err(source) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(InspectorError::io(
            "export_bundle_write",
            Some(tmp_path),
            source,
        ));
    }

    if let Err(source) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(InspectorError::io(
            "export_bundle_rename",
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

/// Streams the 5 sanitized diagnostic files as a POSIX `ustar` tar stream into `writer`.
pub fn write_bundle_tar<W: Write>(
    writer: &mut W,
    history: &HistoryBuffer,
    meta: &ExportMetadata,
    env_vars: impl IntoIterator<Item = (String, String)>,
) -> io::Result<()> {
    let mtime = meta.export_timestamp.unix_secs;

    let mut summary_md = Vec::new();
    write_history_md(&mut summary_md, history, meta)?;
    write_tar_entry(writer, "summary.md", &summary_md, mtime)?;

    let mut report_txt = Vec::new();
    write_history_txt(&mut report_txt, history, meta)?;
    let report_txt = sanitize_bundle_bytes(report_txt, meta);
    write_tar_entry(writer, "report.txt", &report_txt, mtime)?;

    let mut history_json = Vec::new();
    write_history_json(&mut history_json, history, meta)?;
    write_tar_entry(writer, "history.json", &history_json, mtime)?;

    let mut history_csv = Vec::new();
    write_history_csv(&mut history_csv, history, meta)?;
    write_tar_entry(writer, "history.csv", &history_csv, mtime)?;

    let env_diag = build_environment_diagnostics(meta, env_vars);
    write_tar_entry(
        writer,
        "environment-diagnostics.txt",
        env_diag.as_bytes(),
        mtime,
    )?;

    let doctor_report = crate::doctor::run_environment_doctor(&crate::doctor::DoctorOptions {
        probe_server: false,
        ..Default::default()
    });
    let doctor_txt =
        crate::doctor::format_doctor_text(&doctor_report, crate::i18n::Language::En, false, true);
    write_tar_entry(writer, "doctor-report.txt", doctor_txt.as_bytes(), mtime)?;
    let doctor_json = crate::doctor::format_doctor_json(&doctor_report);
    write_tar_entry(writer, "doctor-report.json", doctor_json.as_bytes(), mtime)?;

    // Two 512-byte zero blocks terminate a POSIX tar archive.
    let zeros = [0_u8; TAR_BLOCK_SIZE];
    writer.write_all(&zeros)?;
    writer.write_all(&zeros)?;
    Ok(())
}

/// Builds `environment-diagnostics.txt` using only allowlisted env vars and safe `/proc` reads.
#[must_use]
pub fn build_environment_diagnostics(
    meta: &ExportMetadata,
    env_vars: impl IntoIterator<Item = (String, String)>,
) -> String {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "=== display-inspector Environment Diagnostics ===");
    let _ = writeln!(out, "Version       : {}", meta.app_version);
    let _ = writeln!(
        out,
        "Export Time   : {}",
        meta.export_timestamp.with_offset()
    );
    let _ = writeln!(out, "Architecture  : {}", std::env::consts::ARCH);
    let _ = writeln!(out, "OS Target     : {}", std::env::consts::OS);
    let _ = writeln!(out, "OS Summary    : {}", meta.os_summary);
    let _ = writeln!(out, "Anonymized    : {}", meta.anonymize);

    let _ = writeln!(out);
    let _ = writeln!(out, "--- Kernel (uname / proc) ---");
    for (label, path) in [
        ("ostype", "/proc/sys/kernel/ostype"),
        ("osrelease", "/proc/sys/kernel/osrelease"),
        ("version", "/proc/sys/kernel/version"),
    ] {
        let val = fs::read_to_string(path)
            .map(|s| s.trim().to_owned())
            .unwrap_or_else(|_| "<unavailable>".to_owned());
        let _ = writeln!(out, "{label:<14}: {val}");
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "--- /etc/os-release ---");
    if let Ok(os_release) = fs::read_to_string("/etc/os-release") {
        for line in os_release.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let _ = writeln!(out, "{trimmed}");
            }
        }
    } else {
        let _ = writeln!(out, "<unavailable>");
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "--- Allowlisted Environment Variables ---");
    let _ = writeln!(
        out,
        "(XAUTHORITY contents, cookies, tokens, and arbitrary env vars are strictly excluded)"
    );
    let allowed = filter_allowed_env(env_vars);
    if allowed.is_empty() {
        let _ = writeln!(out, "<none present>");
    } else {
        for (k, v) in allowed {
            let safe_val = redact_url_credentials(&redact_sensitive_cmdline(&v));
            let _ = writeln!(out, "{k}={safe_val}");
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "--- Display Server & X11 Extensions ---");
    if let Some(server) = &meta.display_server {
        let _ = writeln!(out, "Kind          : {}", server.kind);
        let _ = writeln!(
            out,
            "DISPLAY       : {}",
            server.display.as_deref().unwrap_or("<none>")
        );
        let _ = writeln!(
            out,
            "WAYLAND       : {}",
            server.wayland_display.as_deref().unwrap_or("<none>")
        );
        let _ = writeln!(
            out,
            "Session / DE  : {} / {}",
            server.xdg_session_type.as_deref().unwrap_or("unknown"),
            server.xdg_current_desktop.as_deref().unwrap_or("unknown")
        );
        let _ = writeln!(out, "Vendor        : {}", server.vendor);
        let _ = writeln!(
            out,
            "Protocol      : {}.{}",
            server.protocol_version.0, server.protocol_version.1
        );
        let ext = server.extensions;
        let _ = writeln!(
            out,
            "XRes          : {}",
            ext.xres_version
                .map(|(maj, min)| format!("{maj}.{min}"))
                .unwrap_or_else(|| "none".to_owned())
        );
        let _ = writeln!(out, "RECORD        : {}", ext.has_record);
        let _ = writeln!(out, "RandR         : {}", ext.has_randr);
        let _ = writeln!(out, "XFixes        : {}", ext.has_xfixes);
        let _ = writeln!(out, "MIT-SHM       : {}", ext.has_shm);
        let _ = writeln!(out, "RENDER        : {}", ext.has_render);
        let xid = XidSpaceInfo::from_server_info(server);
        let _ = writeln!(out, "XID Space     : {}", xid.format_debug_line());
    } else {
        let _ = writeln!(out, "<unavailable>");
    }

    if let Some(health) = &meta.server_health {
        let _ = writeln!(out);
        let _ = writeln!(out, "--- Server Health & MaxClients Limits ---");
        let _ = writeln!(out, "Level         : {}", health.level.as_str());
        let _ = writeln!(out, "Summary       : {}", health.format_compact_header());
        if let Some(top) = health.top_by_objects.first() {
            let _ = writeln!(
                out,
                "Top Consumer  : {} ({} objects)",
                top.app_name, top.total_objects
            );
        }
        if !health.reasons.is_empty() {
            let _ = writeln!(out, "Reasons       :");
            for r in &health.reasons {
                let _ = writeln!(out, "  - {r}");
            }
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "--- DebugLogBuffer (sanitized) ---");
    if meta.debug_logs.is_empty() {
        let _ = writeln!(out, "<empty>");
    } else {
        for line in &meta.debug_logs {
            let safe = redact_url_credentials(&redact_sensitive_cmdline(line));
            let _ = writeln!(out, "{safe}");
        }
    }

    if meta.anonymize {
        let (user, host) = meta.resolved_anonymize_targets();
        anonymize_text(&out, user.as_deref(), host.as_deref())
    } else {
        out
    }
}

fn sanitize_bundle_bytes(bytes: Vec<u8>, meta: &ExportMetadata) -> Vec<u8> {
    if !meta.anonymize {
        return bytes;
    }
    let text = String::from_utf8_lossy(&bytes);
    let (user, host) = meta.resolved_anonymize_targets();
    anonymize_text(&text, user.as_deref(), host.as_deref()).into_bytes()
}

fn write_tar_entry<W: Write>(
    writer: &mut W,
    name: &str,
    data: &[u8],
    mtime_secs: u64,
) -> io::Result<()> {
    let mut header = [0_u8; TAR_BLOCK_SIZE];
    let name_bytes = name.as_bytes();
    let copy_len = name_bytes.len().min(100);
    header[..copy_len].copy_from_slice(&name_bytes[..copy_len]);

    // Mode 0644, uid 0, gid 0
    write_octal_field(&mut header[100..108], 0o644);
    write_octal_field(&mut header[108..116], 0);
    write_octal_field(&mut header[116..124], 0);
    write_octal_field(&mut header[124..136], data.len() as u64);
    write_octal_field(&mut header[136..148], mtime_secs);

    // Checksum field filled with ASCII spaces during calculation.
    header[148..156].fill(b' ');
    // Typeflag '0' = regular file.
    header[156] = b'0';
    // POSIX ustar magic + version.
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");

    let checksum: u64 = header.iter().map(|&b| u64::from(b)).sum();
    let cksum_str = format!("{checksum:06o}\0 ");
    header[148..156].copy_from_slice(cksum_str.as_bytes());

    writer.write_all(&header)?;
    writer.write_all(data)?;

    let rem = data.len() % TAR_BLOCK_SIZE;
    if rem != 0 {
        let pad = TAR_BLOCK_SIZE - rem;
        let zeros = [0_u8; TAR_BLOCK_SIZE];
        writer.write_all(&zeros[..pad])?;
    }
    Ok(())
}

fn write_octal_field(field: &mut [u8], value: u64) {
    let width = field.len().saturating_sub(1);
    let formatted = format!("{value:0width$o}");
    let bytes = formatted.as_bytes();
    let start = width.saturating_sub(bytes.len());
    field.fill(b'0');
    let take = bytes.len().min(width);
    field[start..start + take].copy_from_slice(&bytes[bytes.len() - take..]);
    if let Some(last) = field.last_mut() {
        *last = 0;
    }
}

/// Streaming RFC-1952 gzip writer backed by RFC-1951 stored DEFLATE blocks.
///
/// Produces 100% standard `.gz` streams readable by `gzip`, `tar -xzf`,
/// Python `gzip`/`tarfile`, and Rust `flate2` without any external dependency.
pub struct GzipStoredWriter<W: Write> {
    inner: W,
    buf: Vec<u8>,
    crc: u32,
    total_len: u32,
}

impl<W: Write> GzipStoredWriter<W> {
    /// Creates a new gzip writer and emits the 10-byte RFC-1952 header.
    pub fn new(mut inner: W) -> io::Result<Self> {
        let header: [u8; 10] = [
            0x1f, 0x8b, // magic
            0x08, // DEFLATE compression method
            0x00, // flags
            0x00, 0x00, 0x00, 0x00, // mtime
            0x00, // xfl
            0xff, // OS = unknown
        ];
        inner.write_all(&header)?;
        Ok(Self {
            inner,
            buf: Vec::with_capacity(MAX_DEFLATE_STORED_BLOCK),
            crc: 0,
            total_len: 0,
        })
    }

    fn flush_block(&mut self, is_final: bool) -> io::Result<()> {
        let len = u16::try_from(self.buf.len()).unwrap_or(u16::MAX);
        let nlen = !len;
        let bfinal_header: u8 = if is_final { 0x01 } else { 0x00 };
        self.inner.write_all(&[bfinal_header])?;
        self.inner.write_all(&len.to_le_bytes())?;
        self.inner.write_all(&nlen.to_le_bytes())?;
        self.inner.write_all(&self.buf)?;
        self.buf.clear();
        Ok(())
    }

    /// Emits the final DEFLATE block and the 8-byte RFC-1952 CRC32/ISIZE trailer.
    pub fn finish(mut self) -> io::Result<W> {
        self.flush_block(true)?;
        self.inner.write_all(&self.crc.to_le_bytes())?;
        self.inner.write_all(&self.total_len.to_le_bytes())?;
        Ok(self.inner)
    }
}

impl<W: Write> Write for GzipStoredWriter<W> {
    fn write(&mut self, mut input: &[u8]) -> io::Result<usize> {
        let original_len = input.len();
        self.crc = crc32_update(self.crc, input);
        self.total_len = self
            .total_len
            .wrapping_add(u32::try_from(original_len).unwrap_or(0));

        while !input.is_empty() {
            let space = MAX_DEFLATE_STORED_BLOCK - self.buf.len();
            let take = input.len().min(space);
            self.buf.extend_from_slice(&input[..take]);
            input = &input[take..];
            if self.buf.len() == MAX_DEFLATE_STORED_BLOCK {
                self.flush_block(false)?;
            }
        }
        Ok(original_len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Computes an incremental IEEE 802.3 CRC-32 checksum (used by RFC-1952 gzip).
#[must_use]
fn crc32_update(prev_crc: u32, data: &[u8]) -> u32 {
    let mut crc = !prev_crc;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}
