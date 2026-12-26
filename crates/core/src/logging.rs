//! TUI-safe in-memory ring-buffer logging backed by `tracing`.
//!
//! Per ADR-006, internal diagnostics never write to `stderr` or `stdout` so an active
//! terminal UI is never corrupted. Events are stored in a bounded thread-safe
//! [`DebugLogBuffer`] (displayed in the `Debug Info` panel) and optionally appended
//! to a file (`--log-file`).

use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

use crate::error::InspectorError;

/// Default number of diagnostic events kept in memory.
pub const DEFAULT_LOG_CAPACITY: usize = 1000;

/// Diagnostic severity level stored in [`DebugLogBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// Returns the uppercase 5-character or canonical level tag.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

impl From<&Level> for LogLevel {
    fn from(level: &Level) -> Self {
        if *level == Level::ERROR {
            Self::Error
        } else if *level == Level::WARN {
            Self::Warn
        } else if *level == Level::INFO {
            Self::Info
        } else if *level == Level::DEBUG {
            Self::Debug
        } else {
            Self::Trace
        }
    }
}

/// A single diagnostic event captured from `tracing`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// UTC timestamp formatted with second precision (`YYYY-MM-DD HH:MM:SS`).
    pub timestamp: String,
    pub level: LogLevel,
    pub target: String,
    pub message: String,
}

impl LogEntry {
    /// Formats the entry as a single log line without trailing newline.
    #[must_use]
    pub fn format_line(&self) -> String {
        format!(
            "{} [{}] {}: {}",
            self.timestamp,
            self.level.as_str(),
            self.target,
            self.message
        )
    }
}

struct RingState {
    capacity: usize,
    entries: VecDeque<LogEntry>,
    dropped: u64,
    file_writer: Option<BufWriter<File>>,
    file_errors: u64,
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Cloneable thread-safe ring buffer of recent diagnostic events.
#[derive(Clone)]
pub struct DebugLogBuffer {
    inner: Arc<Mutex<RingState>>,
}

impl fmt::Debug for DebugLogBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = lock_unpoisoned(&self.inner);
        f.debug_struct("DebugLogBuffer")
            .field("capacity", &state.capacity)
            .field("len", &state.entries.len())
            .field("dropped", &state.dropped)
            .field("has_log_file", &state.file_writer.is_some())
            .field("file_errors", &state.file_errors)
            .finish()
    }
}

impl DebugLogBuffer {
    /// Creates an empty ring buffer that retains up to `capacity` newest entries.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RingState {
                capacity,
                entries: VecDeque::with_capacity(capacity.min(1024)),
                dropped: 0,
                file_writer: None,
                file_errors: 0,
            })),
        }
    }

    /// Opens `path` in append mode to mirror captured events without touching `stderr`.
    pub fn attach_log_file(&self, path: &Path) -> Result<(), InspectorError> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|source| {
                InspectorError::io("open_log_file", Some(path.to_path_buf()), source)
            })?;
        let mut state = lock_unpoisoned(&self.inner);
        state.file_writer = Some(BufWriter::new(file));
        Ok(())
    }

    /// Pushes a single entry, evicting the oldest entry if at capacity.
    pub fn push(&self, entry: LogEntry) {
        let mut state = lock_unpoisoned(&self.inner);
        if let Some(writer) = state.file_writer.as_mut() {
            let line = entry.format_line();
            if writeln!(writer, "{line}").is_err() || writer.flush().is_err() {
                state.file_errors = state.file_errors.saturating_add(1);
            }
        }
        if state.capacity == 0 {
            state.dropped = state.dropped.saturating_add(1);
            return;
        }
        if state.entries.len() == state.capacity {
            let _ = state.entries.pop_front();
            state.dropped = state.dropped.saturating_add(1);
        }
        state.entries.push_back(entry);
    }

    /// Returns a snapshot ordered newest-first (index `0` is the latest event).
    #[must_use]
    pub fn snapshot_newest_first(&self) -> Vec<LogEntry> {
        let state = lock_unpoisoned(&self.inner);
        state.entries.iter().rev().cloned().collect()
    }

    /// Returns a snapshot ordered oldest-first.
    #[must_use]
    pub fn snapshot_chronological(&self) -> Vec<LogEntry> {
        let state = lock_unpoisoned(&self.inner);
        state.entries.iter().cloned().collect()
    }

    /// Number of currently stored entries.
    #[must_use]
    pub fn len(&self) -> usize {
        lock_unpoisoned(&self.inner).entries.len()
    }

    /// Returns `true` when no entries are currently stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Configured maximum number of retained entries.
    #[must_use]
    pub fn capacity(&self) -> usize {
        lock_unpoisoned(&self.inner).capacity
    }

    /// Number of oldest entries evicted due to ring capacity.
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        lock_unpoisoned(&self.inner).dropped
    }

    /// Number of failed writes to the optional log file.
    #[must_use]
    pub fn file_error_count(&self) -> u64 {
        lock_unpoisoned(&self.inner).file_errors
    }

    /// Clears all entries currently held in memory (does not touch the log file).
    pub fn clear(&self) {
        let mut state = lock_unpoisoned(&self.inner);
        state.entries.clear();
    }
}

/// Lightweight `tracing::Subscriber` routing events solely into a [`DebugLogBuffer`].
pub struct RingLogSubscriber {
    buffer: DebugLogBuffer,
    max_level: LogLevel,
    next_span_id: AtomicU64,
}

impl RingLogSubscriber {
    /// Creates a new subscriber writing events at or above `max_level` into `buffer`.
    #[must_use]
    pub fn new(buffer: DebugLogBuffer, max_level: LogLevel) -> Self {
        Self {
            buffer,
            max_level,
            next_span_id: AtomicU64::new(1),
        }
    }
}

#[derive(Default)]
struct MessageVisitor {
    message: Option<String>,
    fields: String,
}

impl MessageVisitor {
    fn push_kv(&mut self, name: &str, value: &str) {
        if !self.fields.is_empty() {
            self.fields.push_str(", ");
        }
        let _ = write!(self.fields, "{name}={value}");
    }

    fn finish(self) -> String {
        match (self.message, self.fields.is_empty()) {
            (Some(msg), true) => msg,
            (Some(msg), false) => format!("{msg} ({})", self.fields),
            (None, false) => self.fields,
            (None, true) => String::new(),
        }
    }
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let formatted = format!("{value:?}");
        if field.name() == "message" {
            self.message = Some(formatted);
        } else {
            self.push_kv(field.name(), &formatted);
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_owned());
        } else {
            self.push_kv(field.name(), value);
        }
    }
}

impl Subscriber for RingLogSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        LogLevel::from(metadata.level()) >= self.max_level
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        let id = self.next_span_id.fetch_add(1, Ordering::Relaxed).max(1);
        Id::from_u64(id)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let metadata = event.metadata();
        let level = LogLevel::from(metadata.level());
        if level < self.max_level {
            return;
        }
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let entry = LogEntry {
            timestamp: current_timestamp_utc(),
            level,
            target: metadata.target().to_owned(),
            message: visitor.finish(),
        };
        self.buffer.push(entry);
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

/// Initializes the global `tracing` subscriber backed by an in-memory [`DebugLogBuffer`].
///
/// Events are never written to `stderr` or `stdout`.
pub fn init_logging(
    capacity: usize,
    log_file: Option<&Path>,
    max_level: LogLevel,
) -> Result<DebugLogBuffer, InspectorError> {
    let buffer = DebugLogBuffer::new(capacity);
    if let Some(path) = log_file {
        buffer.attach_log_file(path)?;
    }
    let subscriber = RingLogSubscriber::new(buffer.clone(), max_level);
    tracing::subscriber::set_global_default(subscriber).map_err(|err| InspectorError::Config {
        detail: format!("failed to install global tracing subscriber: {err}"),
    })?;
    Ok(buffer)
}

/// Formats the current UTC wall-clock time as `YYYY-MM-DD HH:MM:SS`.
#[must_use]
pub fn current_timestamp_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_timestamp_utc(secs)
}

/// Converts Unix epoch seconds into UTC `YYYY-MM-DD HH:MM:SS` (Howard Hinnant's algorithm).
#[must_use]
pub fn format_unix_timestamp_utc(unix_secs: u64) -> String {
    const SECS_PER_DAY: u64 = 86_400;
    let days = i64::try_from(unix_secs / SECS_PER_DAY).unwrap_or(i64::MAX);
    let secs_of_day = unix_secs % SECS_PER_DAY;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = days.saturating_add(719_468);
    let era = if z >= 0 { z } else { z.saturating_sub(146_096) } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(msg: &str) -> LogEntry {
        LogEntry {
            timestamp: "2026-12-26 12:00:00".to_owned(),
            level: LogLevel::Info,
            target: "test".to_owned(),
            message: msg.to_owned(),
        }
    }

    #[test]
    fn ring_buffer_evicts_oldest_and_returns_newest_first() {
        let buf = DebugLogBuffer::new(3);
        buf.push(sample_entry("one"));
        buf.push(sample_entry("two"));
        buf.push(sample_entry("three"));
        buf.push(sample_entry("four"));

        assert_eq!(buf.len(), 3);
        assert_eq!(buf.capacity(), 3);
        assert_eq!(buf.dropped_count(), 1);

        let newest: Vec<String> = buf
            .snapshot_newest_first()
            .into_iter()
            .map(|e| e.message)
            .collect();
        assert_eq!(newest, vec!["four", "three", "two"]);

        let chrono: Vec<String> = buf
            .snapshot_chronological()
            .into_iter()
            .map(|e| e.message)
            .collect();
        assert_eq!(chrono, vec!["two", "three", "four"]);
    }

    #[test]
    fn zero_capacity_buffer_never_panics_and_counts_drops() {
        let buf = DebugLogBuffer::new(0);
        buf.push(sample_entry("ignored"));
        assert!(buf.is_empty());
        assert_eq!(buf.dropped_count(), 1);
    }

    #[test]
    fn tracing_subscriber_captures_events_and_filters_levels() {
        let buf = DebugLogBuffer::new(10);
        let subscriber = RingLogSubscriber::new(buf.clone(), LogLevel::Info);

        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!("hidden debug event");
            tracing::info!(display = ":0", "connected");
            tracing::warn!("minor warning");
        });

        let entries = buf.snapshot_newest_first();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].level, LogLevel::Warn);
        assert!(entries[0].message.contains("minor warning"));
        assert_eq!(entries[1].level, LogLevel::Info);
        assert!(entries[1].message.contains("connected"));
        assert!(entries[1].message.contains("display=:0"));
    }

    #[test]
    fn optional_log_file_receives_formatted_lines() {
        let path = std::env::temp_dir().join(format!(
            "display-inspector-log-test-{}.log",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        let buf = DebugLogBuffer::new(4);
        buf.attach_log_file(&path).unwrap();
        buf.push(sample_entry("file test line"));

        let contents = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert!(contents.contains("2026-12-26 12:00:00 [INFO] test: file test line"));
        assert_eq!(buf.file_error_count(), 0);
    }

    #[test]
    fn unix_timestamp_formats_known_dates_accurately() {
        assert_eq!(format_unix_timestamp_utc(0), "1970-01-01 00:00:00");
        assert_eq!(
            format_unix_timestamp_utc(1_709_211_645),
            "2024-02-29 13:00:45"
        );
        assert_eq!(
            format_unix_timestamp_utc(1_798_286_400),
            "2026-12-26 12:00:00"
        );
    }
}
