//! Compact ring buffer history (`HistoryBuffer`) storing up to 10,000 monitoring snapshots
//! within a tight `< 5 MiB` memory budget (ADR-004).
//!
//! Key engineering properties:
//! - **Reverse-chronological indexing (`O(1)`):** index `0` is always the newest record,
//!   matching both TUI/GUI tables and exported `.txt` reports.
//! - **Shared immutable metadata:** rarely changing process/window details live inside
//!   `Arc<ProcessStaticMeta>` and are reallocated only when something actually changes.
//! - **Interned resource types:** each tick stores a dense sorted `Box<[TickResourceEntry]>`
//!   keyed by `ResourceTypeId(u16)` instead of per-tick `HashMap<String, _>`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::Arc;

use crate::error::InspectorError;
use crate::model::{
    signed_diff, AppDetailedSnapshot, ContainerKind, LeakStatus, PidSource, ProcessIdentity,
    ProcessStatus, ResourceKind,
};
use crate::system_info::redact_sensitive_cmdline;
use crate::time::{format_local_timestamp, format_utc_offset};

/// Default history capacity retained during 1-second watch mode (ADR-004).
pub const DEFAULT_MAX_RECORDS: usize = 10_000;
/// Lower validation bound for configurable history capacity.
pub const MIN_MAX_RECORDS: usize = 1;
/// Upper safety bound for configurable history capacity.
pub const MAX_ALLOWED_RECORDS: usize = 100_000;
/// Hard bound on distinct interned resource types per session.
pub const MAX_INTERNED_RESOURCE_TYPES: usize = 4_096;

const FLAG_BYTES_KNOWN: u16 = 1 << 0;

/// Compact interned identifier for an X11/server [`ResourceKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceTypeId(pub u16);

/// Session-scoped interner mapping [`ResourceKind`] <-> [`ResourceTypeId`].
#[derive(Debug, Clone)]
pub struct ResourceTypeRegistry {
    by_kind: HashMap<ResourceKind, ResourceTypeId>,
    by_id: Vec<ResourceKind>,
    overflow_id: Option<ResourceTypeId>,
}

impl Default for ResourceTypeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceTypeRegistry {
    /// Creates a registry pre-populated with all standard [`ResourceKind`] variants.
    #[must_use]
    pub fn new() -> Self {
        let mut reg = Self {
            by_kind: HashMap::with_capacity(16),
            by_id: Vec::with_capacity(16),
            overflow_id: None,
        };
        for kind in [
            ResourceKind::Window,
            ResourceKind::Pixmap,
            ResourceKind::Gc,
            ResourceKind::Font,
            ResourceKind::Cursor,
            ResourceKind::Colormap,
            ResourceKind::Picture,
            ResourceKind::GlyphSet,
            ResourceKind::PictFormat,
            ResourceKind::ShmSeg,
            ResourceKind::Damage,
            ResourceKind::Fence,
            ResourceKind::SyncCounter,
            ResourceKind::PassiveGrab,
        ] {
            let _ = reg.intern(&kind);
        }
        reg
    }

    /// Returns the [`ResourceTypeId`] for `kind`, inserting it when below capacity.
    pub fn intern(&mut self, kind: &ResourceKind) -> ResourceTypeId {
        if let Some(&id) = self.by_kind.get(kind) {
            return id;
        }
        if self.by_id.len() >= MAX_INTERNED_RESOURCE_TYPES
            || self.by_id.len() >= usize::from(u16::MAX)
        {
            if let Some(id) = self.overflow_id {
                return id;
            }
            let fallback_kind = ResourceKind::Other(Arc::from("<other-overflow>"));
            let id = ResourceTypeId(u16::try_from(self.by_id.len()).unwrap_or(u16::MAX));
            self.by_id.push(fallback_kind.clone());
            self.by_kind.insert(fallback_kind, id);
            self.overflow_id = Some(id);
            return id;
        }
        let id = ResourceTypeId(u16::try_from(self.by_id.len()).unwrap_or(u16::MAX));
        self.by_id.push(kind.clone());
        self.by_kind.insert(kind.clone(), id);
        id
    }

    /// Looks up a previously interned [`ResourceTypeId`] without mutating the registry.
    #[must_use]
    pub fn lookup(&self, kind: &ResourceKind) -> Option<ResourceTypeId> {
        self.by_kind.get(kind).copied()
    }

    /// Resolves a [`ResourceTypeId`] back to its [`ResourceKind`].
    #[must_use]
    pub fn resolve(&self, id: ResourceTypeId) -> Option<&ResourceKind> {
        self.by_id.get(usize::from(id.0))
    }

    /// Resolves a [`ResourceTypeId`] to its display label.
    #[must_use]
    pub fn label(&self, id: ResourceTypeId) -> &str {
        self.resolve(id)
            .map(ResourceKind::as_str)
            .unwrap_or("Unknown")
    }

    /// Number of registered resource types.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    /// Returns `true` if no types are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    fn estimated_memory_bytes(&self) -> usize {
        self.by_id.capacity() * size_of::<ResourceKind>()
            + self.by_kind.capacity()
                * (size_of::<ResourceKind>() + size_of::<ResourceTypeId>() + 8)
    }
}

/// Rarely changing client/process metadata shared via `Arc` across unchanged ticks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessStaticMeta {
    pub app_name: String,
    pub is_self: bool,
    pub container: ContainerKind,
    pub client_id: u32,
    pub client_mask: u32,
    pub pid: Option<u32>,
    pub process_identity: Option<ProcessIdentity>,
    pub ppid: Option<u32>,
    pub uid: Option<u32>,
    pub user_name: Option<String>,
    pub exe_path: Option<PathBuf>,
    /// Always redacted via [`redact_sensitive_cmdline`].
    pub cmdline_redacted: Option<String>,
    pub pid_source: PidSource,
    pub window_titles: Vec<String>,
    pub open_x11_sockets: Vec<String>,
}

impl ProcessStaticMeta {
    /// Extracts static metadata from an [`AppDetailedSnapshot`], ensuring secrets are redacted.
    #[must_use]
    pub fn from_snapshot(snapshot: &AppDetailedSnapshot) -> Self {
        let mut window_titles: Vec<String> = snapshot
            .windows
            .iter()
            .filter_map(|w| w.title.clone())
            .filter(|t| !t.trim().is_empty())
            .collect();
        window_titles.sort();
        window_titles.dedup();

        Self {
            app_name: snapshot.summary.app_name.clone(),
            is_self: snapshot.summary.is_self,
            container: snapshot.summary.container,
            client_id: snapshot.summary.client_id,
            client_mask: snapshot.summary.client_mask,
            pid: snapshot.summary.pid,
            process_identity: snapshot.summary.process_identity,
            ppid: snapshot.ppid,
            uid: snapshot.uid,
            user_name: snapshot.user_name.clone(),
            exe_path: snapshot.exe_path.clone(),
            cmdline_redacted: snapshot.cmdline.as_deref().map(redact_sensitive_cmdline),
            pid_source: snapshot.pid_source,
            window_titles,
            open_x11_sockets: snapshot.open_x11_sockets.clone(),
        }
    }

    fn estimated_heap_bytes(&self) -> usize {
        size_of::<Self>()
            + self.app_name.capacity()
            + self.user_name.as_ref().map_or(0, String::capacity)
            + self.exe_path.as_ref().map_or(0, |p| p.as_os_str().len())
            + self.cmdline_redacted.as_ref().map_or(0, String::capacity)
            + self
                .window_titles
                .iter()
                .map(|s| size_of::<String>() + s.capacity())
                .sum::<usize>()
            + self
                .open_x11_sockets
                .iter()
                .map(|s| size_of::<String>() + s.capacity())
                .sum::<usize>()
    }
}

/// Compact 16-byte per-resource measurement stored inside a [`TickRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickResourceEntry {
    pub bytes: u64,
    pub count: u32,
    pub type_id: ResourceTypeId,
    flags: u16,
}

impl TickResourceEntry {
    /// Creates a new compact entry.
    #[must_use]
    pub const fn new(type_id: ResourceTypeId, count: u32, bytes: Option<u64>) -> Self {
        match bytes {
            Some(b) => Self {
                bytes: b,
                count,
                type_id,
                flags: FLAG_BYTES_KNOWN,
            },
            None => Self {
                bytes: 0,
                count,
                type_id,
                flags: 0,
            },
        }
    }

    /// Returns `Some(bytes)` when the server reported per-type byte usage, `None` otherwise.
    #[must_use]
    pub const fn bytes_opt(self) -> Option<u64> {
        if (self.flags & FLAG_BYTES_KNOWN) != 0 {
            Some(self.bytes)
        } else {
            None
        }
    }
}

/// Compact lifecycle or anomaly event attached to a [`TickRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickEvent {
    LeakStatusChanged {
        from: LeakStatus,
        to: LeakStatus,
    },
    ProcessStatusChanged {
        from: ProcessStatus,
        to: ProcessStatus,
    },
    ProcessExited,
    OrphanedLeakDetected {
        retained_objects: u64,
        pid_reused: bool,
    },
    InheritedSocketFdSuspected {
        exited_pid: u32,
        holder_pid: u32,
    },
    ServerDisconnected {
        detail: Box<str>,
    },
    SkippedTicks {
        count: u64,
    },
    Note(Box<str>),
}

impl TickEvent {
    /// Formats the event as a concise human-readable marker for UI and `.txt` export.
    #[must_use]
    pub fn format_short(&self) -> String {
        match self {
            Self::LeakStatusChanged { from, to } => format!("leak: {from} -> {to}"),
            Self::ProcessStatusChanged { from, to } => format!("proc: {from} -> {to}"),
            Self::ProcessExited => "process exited".to_owned(),
            Self::OrphanedLeakDetected {
                retained_objects,
                pid_reused,
            } => {
                if *pid_reused {
                    format!("ORPHANED LEAK (PID reused, {retained_objects} objects retained)")
                } else {
                    format!("ORPHANED LEAK ({retained_objects} objects retained)")
                }
            }
            Self::InheritedSocketFdSuspected {
                exited_pid,
                holder_pid,
            } => {
                format!("inherited FD suspected (exited PID {exited_pid}, holder PID {holder_pid})")
            }
            Self::ServerDisconnected { detail } => format!("server disconnected: {detail}"),
            Self::SkippedTicks { count } => format!("skipped {count} slow poll tick(s)"),
            Self::Note(text) => text.to_string(),
        }
    }
}

/// Computed per-resource delta comparing a tick against the immediately preceding chronological tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickResourceDelta {
    pub type_id: ResourceTypeId,
    pub count: u32,
    pub bytes: Option<u64>,
    pub delta_count: i64,
    pub delta_bytes: Option<i64>,
}

/// Aggregate statistics for one resource type across the retained [`HistoryBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceHistoryStats {
    pub type_id: ResourceTypeId,
    pub first_count: u64,
    pub min_count: u64,
    pub peak_count: u64,
    pub current_count: u64,
    pub peak_bytes: Option<u64>,
    pub current_bytes: Option<u64>,
}

impl ResourceHistoryStats {
    /// Net change from the oldest retained tick to the newest tick.
    #[must_use]
    pub fn net_delta(self) -> i64 {
        signed_diff(self.current_count, self.first_count)
    }
}

/// Single compact snapshot stored in [`HistoryBuffer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickRecord {
    /// Monotonic 1-based sequence number within this watch session.
    pub sequence_no: u64,
    /// Unix epoch timestamp in seconds.
    pub unix_secs: u64,
    /// Signed UTC offset in seconds captured at sample time.
    pub utc_offset_secs: i32,
    pub process_status: ProcessStatus,
    pub leak_status: LeakStatus,
    /// Raw `/proc/<pid>/stat` state character (`0` when unavailable).
    pub proc_state_char: u8,
    pub meta: Arc<ProcessStaticMeta>,
    pub total_objects: u64,
    pub pixmap_bytes: u64,
    pub total_estimated_bytes: u64,
    pub vm_rss_bytes: u64,
    /// Compact GPU/DRM/DMA-BUF scalars tracked per tick (task `016`).
    pub gpu_dmabuf_fd_count: u32,
    pub gpu_unique_dmabuf_bytes: u64,
    pub gpu_drm_vram_bytes: u64,
    pub gpu_drm_gtt_bytes: u64,
    pub gpu_drm_system_bytes: u64,
    pub delta_total_objects: i64,
    pub delta_total_bytes: i64,
    /// Dense slice sorted by [`ResourceTypeId`].
    pub resources: Box<[TickResourceEntry]>,
    /// Allocated only when notable events occurred on this tick (0 heap cost on quiet ticks).
    pub events: Option<Box<[TickEvent]>>,
}

impl TickRecord {
    /// Local wall-clock timestamp formatted as `YYYY-MM-DD HH:MM:SS`.
    #[must_use]
    pub fn local_timestamp(&self) -> String {
        format_local_timestamp(self.unix_secs, self.utc_offset_secs)
    }

    /// Explicit UTC offset label formatted as `UTC±HH:MM`.
    #[must_use]
    pub fn utc_offset_label(&self) -> String {
        format_utc_offset(self.utc_offset_secs)
    }

    /// Looks up the compact entry for `type_id` via binary search.
    #[must_use]
    pub fn resource_entry(&self, type_id: ResourceTypeId) -> Option<TickResourceEntry> {
        self.resources
            .binary_search_by_key(&type_id, |e| e.type_id)
            .ok()
            .and_then(|idx| self.resources.get(idx).copied())
    }

    /// Returns slice of events attached to this tick (empty on quiet ticks).
    #[must_use]
    pub fn events_slice(&self) -> &[TickEvent] {
        self.events.as_deref().unwrap_or(&[])
    }
}

/// Validates a requested history buffer capacity.
pub fn validate_max_records(max_records: usize) -> Result<usize, InspectorError> {
    if !(MIN_MAX_RECORDS..=MAX_ALLOWED_RECORDS).contains(&max_records) {
        return Err(InspectorError::Config {
            detail: format!(
                "history capacity {max_records} is out of allowed range {MIN_MAX_RECORDS}..={MAX_ALLOWED_RECORDS}"
            ),
        });
    }
    Ok(max_records)
}

/// Summary returned when inspecting or purging unchanged snapshots from [`HistoryBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HistoryCompactionReport {
    /// Total records whose server/process/event/metadata state matches their predecessor
    /// (may include `latest` at index `0`).
    pub unchanged_total: usize,
    /// Strictly interior unchanged records (`0 < index < len - 1`) that are safe to delete.
    pub purgeable_count: usize,
    /// Records actually deleted by [`HistoryBuffer::purge_unchanged`].
    pub deleted_count: usize,
    /// Number of records retained after inspection or compaction.
    pub remaining_records: usize,
    /// Free slots available in the ring buffer (`max_records - remaining_records`).
    pub freed_slots: usize,
    /// Approximate memory reclaimed in bytes (inline slots + resource slices).
    pub estimated_bytes_freed: usize,
}

/// Compact `O(1)` ring buffer ordered strictly **newest-first** (index `0` is latest).
#[derive(Debug, Clone)]
pub struct HistoryBuffer {
    max_records: usize,
    /// Front (`0`) is always the newest record; back (`len - 1`) is the oldest retained record.
    records: VecDeque<TickRecord>,
    total_recorded: u64,
    dropped_count: u64,
    purged_unchanged_count: u64,
    next_sequence_no: u64,
    registry: ResourceTypeRegistry,
    current_meta: Option<Arc<ProcessStaticMeta>>,
    latest_leak_explanations: Vec<String>,
}

impl Default for HistoryBuffer {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_RECORDS)
    }
}

impl HistoryBuffer {
    /// Creates a new buffer with `max_records` clamped to `1..=MAX_ALLOWED_RECORDS`.
    #[must_use]
    pub fn new(max_records: usize) -> Self {
        let clamped = max_records.clamp(MIN_MAX_RECORDS, MAX_ALLOWED_RECORDS);
        Self {
            max_records: clamped,
            records: VecDeque::with_capacity(clamped.min(256)),
            total_recorded: 0,
            dropped_count: 0,
            purged_unchanged_count: 0,
            next_sequence_no: 1,
            registry: ResourceTypeRegistry::new(),
            current_meta: None,
            latest_leak_explanations: Vec::new(),
        }
    }

    /// Creates a new buffer after validating `max_records`, returning [`InspectorError::Config`]
    /// on invalid bounds.
    pub fn try_new(max_records: usize) -> Result<Self, InspectorError> {
        let validated = validate_max_records(max_records)?;
        Ok(Self::new(validated))
    }

    /// Maximum number of retained records.
    #[must_use]
    pub const fn max_records(&self) -> usize {
        self.max_records
    }

    /// Number of currently retained records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns `true` when no records are currently stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Total number of records pushed since creation or last [`Self::clear`].
    #[must_use]
    pub const fn total_recorded(&self) -> u64 {
        self.total_recorded
    }

    /// Number of oldest records evicted due to reaching `max_records`.
    #[must_use]
    pub const fn dropped_count(&self) -> u64 {
        self.dropped_count
    }

    /// Number of unchanged interior records permanently removed via [`Self::purge_unchanged`].
    #[must_use]
    pub const fn purged_unchanged_count(&self) -> u64 {
        self.purged_unchanged_count
    }

    /// Read-only access to the session [`ResourceTypeRegistry`].
    #[must_use]
    pub const fn registry(&self) -> &ResourceTypeRegistry {
        &self.registry
    }

    /// Leak detector explanations associated with the latest recorded snapshot.
    #[must_use]
    pub fn latest_leak_explanations(&self) -> &[String] {
        &self.latest_leak_explanations
    }

    /// Returns the record at reverse-chronological `index` (`0` = newest, `len - 1` = oldest).
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&TickRecord> {
        self.records.get(index)
    }

    /// Returns the newest record (index `0`), if any.
    #[must_use]
    pub fn latest(&self) -> Option<&TickRecord> {
        self.records.front()
    }

    /// Returns the oldest retained record (index `len - 1`), if any.
    #[must_use]
    pub fn oldest(&self) -> Option<&TickRecord> {
        self.records.back()
    }

    /// Iterates over all retained records strictly **newest-first** (index `0` first).
    pub fn iter_newest_first(&self) -> impl Iterator<Item = &TickRecord> {
        self.records.iter()
    }

    /// Iterates over all retained records chronologically (**oldest-first**).
    pub fn iter_chronological(&self) -> impl Iterator<Item = &TickRecord> {
        self.records.iter().rev()
    }

    /// Clears all records, counters, and cached metadata while preserving configured capacity.
    pub fn clear(&mut self) {
        self.records.clear();
        self.total_recorded = 0;
        self.dropped_count = 0;
        self.purged_unchanged_count = 0;
        self.next_sequence_no = 1;
        self.current_meta = None;
        self.latest_leak_explanations.clear();
    }

    /// Returns `true` if `records[index]` has identical server/process/resource/event/metadata
    /// state compared to its chronological predecessor `records[index + 1]`.
    ///
    /// Notes:
    /// - The oldest retained anchor record (`index + 1 >= len`) is never unchanged (`false`).
    /// - `rec.resources != prev.resources` catches net-zero swaps (e.g. `+1 Pixmap, -1 Cursor`).
    /// - Pure `vm_rss_bytes` allocator jitter alone is intentionally ignored.
    #[must_use]
    pub fn is_record_unchanged(&self, index: usize) -> bool {
        let Some(rec) = self.records.get(index) else {
            return false;
        };
        let Some(prev) = self.records.get(index + 1) else {
            return false;
        };
        if rec.events.is_some() {
            return false;
        }
        if rec.process_status != prev.process_status
            || rec.leak_status != prev.leak_status
            || rec.proc_state_char != prev.proc_state_char
        {
            return false;
        }
        if rec.total_objects != prev.total_objects
            || rec.pixmap_bytes != prev.pixmap_bytes
            || rec.total_estimated_bytes != prev.total_estimated_bytes
        {
            return false;
        }
        if rec.resources != prev.resources {
            return false;
        }
        if !Arc::ptr_eq(&rec.meta, &prev.meta) && rec.meta != prev.meta {
            return false;
        }
        true
    }

    /// Computes read-only statistics about unchanged and safely purgeable snapshots.
    #[must_use]
    pub fn unchanged_stats(&self) -> HistoryCompactionReport {
        let len = self.records.len();
        let mut unchanged_total = 0usize;
        let mut purgeable_count = 0usize;
        let mut estimated_bytes_freed = 0usize;

        for idx in 0..len {
            if self.is_record_unchanged(idx) {
                unchanged_total += 1;
                if idx > 0 && idx + 1 < len {
                    purgeable_count += 1;
                    let slice_bytes = self
                        .records
                        .get(idx)
                        .map_or(0, |r| r.resources.len() * size_of::<TickResourceEntry>());
                    estimated_bytes_freed =
                        estimated_bytes_freed.saturating_add(size_of::<TickRecord>() + slice_bytes);
                }
            }
        }

        HistoryCompactionReport {
            unchanged_total,
            purgeable_count,
            deleted_count: 0,
            remaining_records: len,
            freed_slots: self.max_records.saturating_sub(len),
            estimated_bytes_freed,
        }
    }

    /// Returns reverse-chronological indices to display for the given filter state.
    ///
    /// When `hide_unchanged` is `true`, always keeps:
    /// - index `0` (`latest`), so the user always sees live monitoring progress;
    /// - index `len - 1` (oldest anchor record);
    /// - every record where [`Self::is_record_unchanged`] is `false`.
    #[must_use]
    pub fn visible_indices(&self, hide_unchanged: bool) -> Vec<usize> {
        let len = self.records.len();
        if !hide_unchanged || len <= 2 {
            return (0..len).collect();
        }
        let mut out = Vec::with_capacity(len);
        for idx in 0..len {
            if idx == 0 || idx + 1 == len || !self.is_record_unchanged(idx) {
                out.push(idx);
            }
        }
        out
    }

    /// Finds the current reverse-chronological index of a record by monotonic `sequence_no`.
    #[must_use]
    pub fn find_index_by_sequence(&self, sequence_no: u64) -> Option<usize> {
        self.records
            .iter()
            .position(|r| r.sequence_no == sequence_no)
    }

    /// Permanently removes strictly interior unchanged snapshots (`0 < index < len - 1`)
    /// to free ring-buffer slots and RAM while preserving `latest`, the oldest anchor,
    /// and all computed per-tick/session deltas. Idempotent.
    pub fn purge_unchanged(&mut self) -> HistoryCompactionReport {
        let len = self.records.len();
        if len <= 2 {
            let stats = self.unchanged_stats();
            return HistoryCompactionReport {
                deleted_count: 0,
                estimated_bytes_freed: 0,
                ..stats
            };
        }

        let mut keep = Vec::with_capacity(len);
        let mut deleted_count = 0usize;
        let mut bytes_freed = 0usize;

        for idx in 0..len {
            let is_boundary = idx == 0 || idx + 1 == len;
            if !is_boundary && self.is_record_unchanged(idx) {
                deleted_count += 1;
                let slice_bytes = self
                    .records
                    .get(idx)
                    .map_or(0, |r| r.resources.len() * size_of::<TickResourceEntry>());
                bytes_freed = bytes_freed.saturating_add(size_of::<TickRecord>() + slice_bytes);
                keep.push(false);
            } else {
                keep.push(true);
            }
        }

        if deleted_count == 0 {
            return HistoryCompactionReport {
                unchanged_total: usize::from(self.is_record_unchanged(0)),
                purgeable_count: 0,
                deleted_count: 0,
                remaining_records: len,
                freed_slots: self.max_records.saturating_sub(len),
                estimated_bytes_freed: 0,
            };
        }

        let mut idx = 0usize;
        self.records.retain(|_| {
            let retain = keep.get(idx).copied().unwrap_or(true);
            idx += 1;
            retain
        });
        self.records.shrink_to_fit();
        self.purged_unchanged_count = self
            .purged_unchanged_count
            .saturating_add(deleted_count as u64);

        let remaining = self.records.len();
        let latest_unchanged = usize::from(self.is_record_unchanged(0));
        HistoryCompactionReport {
            unchanged_total: latest_unchanged,
            purgeable_count: 0,
            deleted_count,
            remaining_records: remaining,
            freed_slots: self.max_records.saturating_sub(remaining),
            estimated_bytes_freed: bytes_freed,
        }
    }

    /// Pushes a snapshot into the ring buffer, computing total deltas and detecting lifecycle
    /// transitions automatically. Reuses `Arc<ProcessStaticMeta>` whenever metadata is unchanged.
    pub fn record_snapshot(
        &mut self,
        snapshot: &AppDetailedSnapshot,
        unix_secs: u64,
        utc_offset_secs: i32,
        mut extra_events: Vec<TickEvent>,
    ) -> &TickRecord {
        let candidate_meta = ProcessStaticMeta::from_snapshot(snapshot);
        let meta = match &self.current_meta {
            Some(existing) if existing.as_ref() == &candidate_meta => Arc::clone(existing),
            _ => {
                let arc = Arc::new(candidate_meta);
                self.current_meta = Some(Arc::clone(&arc));
                arc
            }
        };

        let mut resources: Vec<TickResourceEntry> = snapshot
            .resources
            .iter()
            .map(|row| {
                let type_id = self.registry.intern(&row.kind);
                let count_u32 = u32::try_from(row.count).unwrap_or(u32::MAX);
                TickResourceEntry::new(type_id, count_u32, row.bytes)
            })
            .collect();
        resources.sort_by_key(|e| e.type_id);
        // Deduplicate defensively if overflow interning mapped multiple rare atoms to the same ID.
        let mut compacted: Vec<TickResourceEntry> = Vec::with_capacity(resources.len());
        for entry in resources {
            if let Some(last) = compacted.last_mut() {
                if last.type_id == entry.type_id {
                    let merged_bytes = match (last.bytes_opt(), entry.bytes_opt()) {
                        (Some(a), Some(b)) => Some(a.saturating_add(b)),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    *last = TickResourceEntry::new(
                        last.type_id,
                        last.count.saturating_add(entry.count),
                        merged_bytes,
                    );
                    continue;
                }
            }
            compacted.push(entry);
        }

        let (delta_total_objects, delta_total_bytes) = if let Some(prev) = self.records.front() {
            if prev.leak_status != snapshot.summary.leak_status {
                extra_events.push(TickEvent::LeakStatusChanged {
                    from: prev.leak_status,
                    to: snapshot.summary.leak_status,
                });
            }
            if prev.process_status != snapshot.summary.process_status {
                extra_events.push(TickEvent::ProcessStatusChanged {
                    from: prev.process_status,
                    to: snapshot.summary.process_status,
                });
            }
            (
                signed_diff(snapshot.summary.total_objects, prev.total_objects),
                signed_diff(
                    snapshot.summary.total_estimated_bytes,
                    prev.total_estimated_bytes,
                ),
            )
        } else {
            (0, 0)
        };

        let events = if extra_events.is_empty() {
            None
        } else {
            Some(extra_events.into_boxed_slice())
        };

        let proc_state_char = snapshot
            .proc_state_char
            .and_then(|c| u8::try_from(c as u32).ok())
            .unwrap_or(0);

        let (
            gpu_dmabuf_fd_count,
            gpu_unique_dmabuf_bytes,
            gpu_drm_vram_bytes,
            gpu_drm_gtt_bytes,
            gpu_drm_system_bytes,
        ) = match &snapshot.gpu_metrics {
            Some(g) => (
                g.dmabuf_fd_count,
                g.unique_dmabuf_bytes,
                g.drm_vram_bytes,
                g.drm_gtt_bytes,
                g.drm_system_bytes,
            ),
            None => (0, 0, 0, 0, 0),
        };

        let record = TickRecord {
            sequence_no: self.next_sequence_no,
            unix_secs,
            utc_offset_secs,
            process_status: snapshot.summary.process_status,
            leak_status: snapshot.summary.leak_status,
            proc_state_char,
            meta,
            total_objects: snapshot.summary.total_objects,
            pixmap_bytes: snapshot.summary.pixmap_bytes,
            total_estimated_bytes: snapshot.summary.total_estimated_bytes,
            vm_rss_bytes: snapshot.vm_rss_bytes.unwrap_or(0),
            gpu_dmabuf_fd_count,
            gpu_unique_dmabuf_bytes,
            gpu_drm_vram_bytes,
            gpu_drm_gtt_bytes,
            gpu_drm_system_bytes,
            delta_total_objects,
            delta_total_bytes,
            resources: compacted.into_boxed_slice(),
            events,
        };

        if self.records.len() == self.max_records {
            let _ = self.records.pop_back();
            self.dropped_count = self.dropped_count.saturating_add(1);
        }
        self.records.push_front(record);
        self.total_recorded = self.total_recorded.saturating_add(1);
        self.next_sequence_no = self.next_sequence_no.saturating_add(1);
        self.latest_leak_explanations = snapshot.leak_explanations.clone();

        // Safe because we just pushed one element to the front.
        self.records
            .front()
            .unwrap_or_else(|| unreachable!("record was just pushed"))
    }

    /// Appends a diagnostic event to the newest retained record without dropping any history.
    /// Returns `true` if a record existed and was annotated.
    pub fn annotate_latest_event(&mut self, event: TickEvent) -> bool {
        let Some(latest) = self.records.front_mut() else {
            return false;
        };
        let mut events = latest
            .events
            .take()
            .map(|b| b.into_vec())
            .unwrap_or_default();
        events.push(event);
        latest.events = Some(events.into_boxed_slice());
        true
    }

    /// Computes per-resource deltas for the record at reverse-chronological `index`
    /// by comparing it against `index + 1` (the previous chronological tick).
    #[must_use]
    pub fn resource_deltas_at(&self, index: usize) -> Vec<TickResourceDelta> {
        let Some(current) = self.records.get(index) else {
            return Vec::new();
        };
        let previous = self.records.get(index + 1);

        let mut out = Vec::with_capacity(current.resources.len());
        for entry in current.resources.iter() {
            let prev_entry = previous.and_then(|p| p.resource_entry(entry.type_id));
            let (delta_count, delta_bytes) = match prev_entry {
                Some(prev) => (
                    signed_diff(u64::from(entry.count), u64::from(prev.count)),
                    match (entry.bytes_opt(), prev.bytes_opt()) {
                        (Some(cur_b), Some(prev_b)) => Some(signed_diff(cur_b, prev_b)),
                        (Some(cur_b), None) => i64::try_from(cur_b).ok(),
                        (None, _) => None,
                    },
                ),
                None => (
                    if previous.is_some() {
                        i64::from(entry.count)
                    } else {
                        0
                    },
                    if previous.is_some() {
                        entry.bytes_opt().and_then(|b| i64::try_from(b).ok())
                    } else {
                        None
                    },
                ),
            };
            out.push(TickResourceDelta {
                type_id: entry.type_id,
                count: entry.count,
                bytes: entry.bytes_opt(),
                delta_count,
                delta_bytes,
            });
        }
        out
    }

    /// Computes aggregate statistics (first/min/peak/current) per resource type across all
    /// retained ticks, ordered by [`ResourceTypeId`].
    #[must_use]
    pub fn resource_summary(&self) -> Vec<ResourceHistoryStats> {
        let mut stats: BTreeMap<ResourceTypeId, ResourceHistoryStats> = BTreeMap::new();
        for record in self.iter_chronological() {
            for entry in record.resources.iter() {
                let count = u64::from(entry.count);
                let bytes = entry.bytes_opt();
                stats
                    .entry(entry.type_id)
                    .and_modify(|s| {
                        s.min_count = s.min_count.min(count);
                        s.peak_count = s.peak_count.max(count);
                        s.current_count = count;
                        if let Some(b) = bytes {
                            s.peak_bytes = Some(s.peak_bytes.map_or(b, |p| p.max(b)));
                            s.current_bytes = Some(b);
                        }
                    })
                    .or_insert(ResourceHistoryStats {
                        type_id: entry.type_id,
                        first_count: count,
                        min_count: count,
                        peak_count: count,
                        current_count: count,
                        peak_bytes: bytes,
                        current_bytes: bytes,
                    });
            }
        }
        stats.into_values().collect()
    }

    /// Estimates total heap + inline memory footprint in bytes for budget enforcement (ADR-004).
    #[must_use]
    pub fn estimated_memory_bytes(&self) -> usize {
        let inline_bytes = self.records.capacity() * size_of::<TickRecord>();
        let mut slices_bytes = 0usize;
        let mut seen_metas: Vec<*const ProcessStaticMeta> = Vec::new();
        let mut metas_bytes = 0usize;

        for record in &self.records {
            slices_bytes += record.resources.len() * size_of::<TickResourceEntry>();
            if let Some(events) = &record.events {
                slices_bytes += events.len() * size_of::<TickEvent>();
            }
            let ptr = Arc::as_ptr(&record.meta);
            if !seen_metas.contains(&ptr) {
                seen_metas.push(ptr);
                metas_bytes += record.meta.estimated_heap_bytes();
            }
        }

        inline_bytes + slices_bytes + metas_bytes + self.registry.estimated_memory_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AppResourceSummary, ResourceBreakdownRow, WindowInfo};

    fn make_snapshot(
        seq: u64,
        cursor_count: u64,
        pixmap_count: u64,
        pixmap_bytes: Option<u64>,
        cmdline: Option<&str>,
    ) -> AppDetailedSnapshot {
        let total_objects = cursor_count + pixmap_count + 2;
        let p_bytes = pixmap_bytes.unwrap_or(0);
        AppDetailedSnapshot {
            summary: AppResourceSummary {
                app_name: "demo-app".to_owned(),
                is_self: false,
                container: ContainerKind::Native,
                protocol: crate::gpu_wayland::ClientProtocol::X11,
                client_id: 0x0240_0000,
                client_mask: 0x001f_ffff,
                pid: Some(4242),
                process_identity: Some(ProcessIdentity {
                    pid: 4242,
                    starttime_ticks: 123_456,
                }),
                process_status: ProcessStatus::Running,
                total_objects,
                pixmap_bytes: p_bytes,
                other_resource_bytes: 0,
                total_estimated_bytes: p_bytes,
                leak_status: if cursor_count >= 50 {
                    LeakStatus::SuspectedLeak
                } else {
                    LeakStatus::Ok
                },
                leak_reason: None,
            },
            timestamp: format!("2026-12-26 12:00:{:02}", seq % 60),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("tester".to_owned()),
            exe_path: Some(PathBuf::from("/usr/bin/demo-app")),
            cmdline: cmdline.map(str::to_owned),
            proc_state_char: Some('S'),
            vm_rss_bytes: Some(25 * 1024 * 1024),
            windows: vec![WindowInfo {
                xid: 0x0240_0001,
                title: Some("Main Window".to_owned()),
                wm_class: Some(("demo".to_owned(), "Demo".to_owned())),
                wm_pid: Some(4242),
                wm_client_machine: None,
            }],
            resources: vec![
                ResourceBreakdownRow {
                    kind: ResourceKind::Window,
                    count: 1,
                    bytes: Some(24),
                    delta_count: 0,
                    delta_bytes: None,
                },
                ResourceBreakdownRow {
                    kind: ResourceKind::Pixmap,
                    count: pixmap_count,
                    bytes: pixmap_bytes,
                    delta_count: 0,
                    delta_bytes: None,
                },
                ResourceBreakdownRow {
                    kind: ResourceKind::Gc,
                    count: 1,
                    bytes: Some(0),
                    delta_count: 0,
                    delta_bytes: None,
                },
                ResourceBreakdownRow {
                    kind: ResourceKind::Cursor,
                    count: cursor_count,
                    bytes: Some(0),
                    delta_count: 0,
                    delta_bytes: None,
                },
            ],
            leak_explanations: Vec::new(),
            pid_source: PidSource::XResLocalClientPid,
            open_x11_sockets: vec!["/tmp/.X11-unix/X0".to_owned()],
            debug_notes: Vec::new(),
            trace_summary: None,
            gpu_metrics: None,
        }
    }

    #[test]
    fn tick_resource_entry_is_compact_16_bytes() {
        assert_eq!(size_of::<TickResourceEntry>(), 16);
    }

    #[test]
    fn ring_buffer_keeps_10000_newest_first_and_stays_under_5_mib() {
        let mut buf = HistoryBuffer::default();
        assert_eq!(buf.max_records(), 10_000);

        let total = 10_005_u64;
        for i in 0..total {
            let snap = make_snapshot(
                i,
                10 + (i % 50),
                20 + (i % 10),
                Some(20 * 4096),
                Some("/usr/bin/demo-app --token=supersecret123 --user=alice"),
            );
            buf.record_snapshot(&snap, 1_798_286_400 + i, 7 * 3600, Vec::new());
        }

        assert_eq!(buf.len(), 10_000);
        assert_eq!(buf.total_recorded(), 10_005);
        assert_eq!(buf.dropped_count(), 5);

        let newest = buf.get(0);
        let oldest = buf.get(9_999);
        assert_eq!(newest.map(|r| r.sequence_no), Some(10_005));
        assert_eq!(oldest.map(|r| r.sequence_no), Some(6));
        assert_eq!(buf.latest().map(|r| r.sequence_no), Some(10_005));
        assert_eq!(buf.oldest().map(|r| r.sequence_no), Some(6));

        // Verify metadata is shared via Arc across unchanged ticks!
        if let (Some(a), Some(b)) = (buf.get(0), buf.get(1)) {
            assert!(Arc::ptr_eq(&a.meta, &b.meta));
            assert_eq!(
                a.meta.cmdline_redacted.as_deref(),
                Some("/usr/bin/demo-app --token=***REDACTED*** --user=alice")
            );
        }

        let mem_bytes = buf.estimated_memory_bytes();
        assert!(
            mem_bytes < 5 * 1024 * 1024,
            "expected < 5 MiB for 10,000 records, got {mem_bytes} bytes ({:.2} MiB)",
            mem_bytes as f64 / (1024.0 * 1024.0)
        );
    }

    #[test]
    fn computes_positive_and_negative_deltas_and_preserves_unknown_bytes() {
        let mut buf = HistoryBuffer::new(10);
        let s1 = make_snapshot(1, 5, 10, None, None);
        let s2 = make_snapshot(2, 8, 7, Some(700), None);
        buf.record_snapshot(&s1, 1_798_286_400, 0, Vec::new());
        buf.record_snapshot(&s2, 1_798_286_401, 0, Vec::new());

        let newest = buf.get(0);
        assert_eq!(newest.map(|r| r.delta_total_objects), Some(0)); // (8+7) - (5+10) = 0
        assert_eq!(newest.map(|r| r.delta_total_bytes), Some(700));

        let deltas = buf.resource_deltas_at(0);
        let cursor_id = buf.registry().lookup(&ResourceKind::Cursor);
        let pixmap_id = buf.registry().lookup(&ResourceKind::Pixmap);
        assert!(cursor_id.is_some() && pixmap_id.is_some());
        if let (Some(cursor_id), Some(pixmap_id)) = (cursor_id, pixmap_id) {
            let cursor_d = deltas.iter().find(|d| d.type_id == cursor_id);
            let pixmap_d = deltas.iter().find(|d| d.type_id == pixmap_id);
            assert_eq!(cursor_d.map(|d| d.delta_count), Some(3));
            assert_eq!(pixmap_d.map(|d| d.delta_count), Some(-3));
            assert_eq!(pixmap_d.and_then(|d| d.delta_bytes), Some(700));

            // Verify None bytes are preserved cleanly on the older record.
            let older_pixmap = buf
                .get(1)
                .and_then(|r| r.resource_entry(pixmap_id))
                .and_then(TickResourceEntry::bytes_opt);
            assert_eq!(older_pixmap, None);
        }
    }

    #[test]
    fn validates_capacity_bounds() {
        assert!(HistoryBuffer::try_new(0).is_err());
        assert!(HistoryBuffer::try_new(MAX_ALLOWED_RECORDS + 1).is_err());
        assert!(HistoryBuffer::try_new(10_000).is_ok());
    }

    #[test]
    fn annotates_latest_event_without_dropping_records() {
        let mut buf = HistoryBuffer::new(2);
        let s1 = make_snapshot(1, 5, 10, Some(100), None);
        let s2 = make_snapshot(2, 6, 10, Some(100), None);
        buf.record_snapshot(&s1, 100, 0, Vec::new());
        buf.record_snapshot(&s2, 101, 0, Vec::new());

        assert!(buf.annotate_latest_event(TickEvent::ServerDisconnected {
            detail: Box::from("timeout"),
        }));
        assert_eq!(buf.len(), 2);
        assert_eq!(buf.dropped_count(), 0);
        assert_eq!(buf.latest().map(|r| r.events_slice().len()), Some(1));
    }

    #[test]
    fn unchanged_predicate_detects_anchor_swaps_events_meta_and_ignores_rss_jitter() {
        let mut buf = HistoryBuffer::new(10);
        let s1 = make_snapshot(1, 5, 10, Some(100), Some("app --flag"));
        let mut s2 = make_snapshot(2, 5, 10, Some(100), Some("app --flag"));
        s2.vm_rss_bytes = Some(s1.vm_rss_bytes.unwrap_or(0) + 65_536); // allocator noise only
        let s3 = make_snapshot(3, 6, 9, Some(100), Some("app --flag")); // net-zero swap!
        let mut s4 = make_snapshot(4, 6, 9, Some(100), Some("app --flag"));
        s4.summary.leak_status = LeakStatus::Growing; // status change
        let s5 = make_snapshot(5, 6, 9, Some(100), Some("app --other")); // meta change

        buf.record_snapshot(&s1, 100, 0, Vec::new());
        buf.record_snapshot(&s2, 101, 0, Vec::new());
        buf.record_snapshot(&s3, 102, 0, Vec::new());
        buf.record_snapshot(&s4, 103, 0, Vec::new());
        buf.record_snapshot(&s5, 104, 0, Vec::new());

        // newest-first: [0]=s5, [1]=s4, [2]=s3, [3]=s2, [4]=s1(anchor)
        assert!(!buf.is_record_unchanged(4)); // anchor
        assert!(buf.is_record_unchanged(3)); // only vm_rss_bytes differed
        assert!(!buf.is_record_unchanged(2)); // net-zero swap (+1 Cursor, -1 Pixmap)
        assert!(!buf.is_record_unchanged(1)); // leak_status changed (+ auto event)
        assert!(!buf.is_record_unchanged(0)); // meta cmdline changed
        assert!(!buf.is_record_unchanged(99)); // out of bounds

        // Adding an event marks an otherwise identical tick as changed.
        let s6 = make_snapshot(6, 6, 9, Some(100), Some("app --other"));
        buf.record_snapshot(&s6, 105, 0, vec![TickEvent::Note(Box::from("manual"))]);
        assert!(!buf.is_record_unchanged(0));
    }

    #[test]
    fn visible_indices_and_purge_preserve_latest_anchor_and_deltas() {
        let mut buf = HistoryBuffer::new(10);
        let a = make_snapshot(1, 5, 10, Some(100), None);
        let b = make_snapshot(2, 5, 10, Some(100), None);
        let c = make_snapshot(3, 5, 10, Some(100), None);
        let d = make_snapshot(4, 7, 10, Some(120), None);
        let e = make_snapshot(5, 7, 10, Some(120), None);

        buf.record_snapshot(&a, 10, 0, Vec::new()); // seq 1 (anchor)
        buf.record_snapshot(&b, 11, 0, Vec::new()); // seq 2 (unchanged, purgeable)
        buf.record_snapshot(&c, 12, 0, Vec::new()); // seq 3 (unchanged, purgeable)
        buf.record_snapshot(&d, 13, 0, Vec::new()); // seq 4 (changed)
        buf.record_snapshot(&e, 14, 0, Vec::new()); // seq 5 (latest, unchanged)

        // All visible when filter off.
        assert_eq!(buf.visible_indices(false), vec![0, 1, 2, 3, 4]);
        // Filter on keeps latest (0), changed (1=seq4), and anchor (4=seq1).
        assert_eq!(buf.visible_indices(true), vec![0, 1, 4]);

        let stats = buf.unchanged_stats();
        assert_eq!(stats.unchanged_total, 3); // seq 5, 3, 2
        assert_eq!(stats.purgeable_count, 2); // seq 3, 2

        let report = buf.purge_unchanged();
        assert_eq!(report.deleted_count, 2);
        assert_eq!(report.remaining_records, 3);
        assert_eq!(report.freed_slots, 7);
        assert!(report.estimated_bytes_freed > 0);
        assert_eq!(buf.purged_unchanged_count(), 2);

        // Order and boundaries preserved: seq 5, seq 4, seq 1.
        let seqs: Vec<u64> = buf.iter_newest_first().map(|r| r.sequence_no).collect();
        assert_eq!(seqs, vec![5, 4, 1]);
        assert_eq!(buf.find_index_by_sequence(4), Some(1));
        assert_eq!(buf.find_index_by_sequence(2), None);

        // Delta on seq 4 remains +2 Cursor / +20 bytes relative to anchor seq 1.
        let rec4 = buf.get(1);
        assert_eq!(rec4.map(|r| r.delta_total_objects), Some(2));
        assert_eq!(rec4.map(|r| r.delta_total_bytes), Some(20));
        let cursor_id = buf.registry().lookup(&ResourceKind::Cursor);
        let cursor_summary = buf
            .resource_summary()
            .into_iter()
            .find(|s| Some(s.type_id) == cursor_id);
        assert_eq!(cursor_summary.map(|s| s.net_delta()), Some(2));

        // Second call is idempotent.
        let second = buf.purge_unchanged();
        assert_eq!(second.deleted_count, 0);
        assert_eq!(buf.purged_unchanged_count(), 2);
    }
}
