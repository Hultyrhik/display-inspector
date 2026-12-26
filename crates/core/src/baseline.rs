//! Baseline snapshot ("Before / After") & Diff engine shared by CLI, TUI, and GUI (task 013).
//!
//! Provides:
//! - [`BaselineSnapshot`]: captured timestamped baseline for either a client list or a single app.
//! - [`ListDiff`] / [`ListDiffRow`]: per-client diff matched safely by `(client_id, ProcessIdentity)`
//!   to prevent PID-reuse false matches.
//! - [`AppDiff`] / [`AppDiffRow`]: per-resource-type diff with `Baseline`, `Peak since Baseline`,
//!   `Current`, `Net Δ`, `% Δ`, and `unreclaimed_growth` (`current > baseline`).
//! - Zero-dependency JSON save/load ([`BaselineSnapshot::save_to_file`] /
//!   [`BaselineSnapshot::load_from_file`]) for `--save-baseline` / `--diff-baseline` and task `018`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::error::InspectorError;
use crate::leak::format_bytes_compact;
use crate::model::{
    format_client_id, signed_diff, AppDetailedSnapshot, AppResourceSummary, ClientListSnapshot,
    LeakStatus, PidSource, ProcessIdentity, ProcessStatus, ResourceBreakdownRow, ResourceKind,
};
use crate::time::{format_local_timestamp, TimestampInfo};

/// Current schema version for serialized baseline JSON files.
pub const BASELINE_SCHEMA_VERSION: u32 = 1;

/// Classification of a client's change between Baseline and Current snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ListDiffStatus {
    /// New client appeared after Baseline (not orphaned).
    New,
    /// Client appeared after Baseline and is already orphaned/retained.
    NewOrphan,
    /// Previously active client became orphaned/retained.
    BecameOrphan,
    /// Existing client whose object count, bytes, or leak status changed.
    Changed,
    /// Existing client with identical object count, bytes, and status.
    Unchanged,
    /// Client present at Baseline has cleanly exited.
    Exited,
}

impl ListDiffStatus {
    /// Concise badge label for tables and text reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::New => "+NEW",
            Self::NewOrphan => "+ORPHAN",
            Self::BecameOrphan => "+ORPHAN",
            Self::Changed => "CHANGED",
            Self::Unchanged => "SAME",
            Self::Exited => "EXITED",
        }
    }

    /// Returns `true` if this row represents a change relative to Baseline.
    #[must_use]
    pub const fn is_changed(self) -> bool {
        !matches!(self, Self::Unchanged)
    }
}

/// Compact serializable client entry stored inside a [`BaselineSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineClientEntry {
    pub client_id: u32,
    pub process_identity: Option<ProcessIdentity>,
    pub app_name: String,
    pub is_self: bool,
    pub pid: Option<u32>,
    pub process_status: ProcessStatus,
    pub total_objects: u64,
    pub total_estimated_bytes: u64,
    pub leak_status: LeakStatus,
}

impl From<&AppResourceSummary> for BaselineClientEntry {
    fn from(s: &AppResourceSummary) -> Self {
        Self {
            client_id: s.client_id,
            process_identity: s.process_identity,
            app_name: s.app_name.clone(),
            is_self: s.is_self,
            pid: s.pid,
            process_status: s.process_status,
            total_objects: s.total_objects,
            total_estimated_bytes: s.total_estimated_bytes,
            leak_status: s.leak_status,
        }
    }
}

/// Compact serializable resource entry stored inside [`BaselineAppEntry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineResourceEntry {
    pub kind: ResourceKind,
    pub count: u64,
    pub bytes: Option<u64>,
}

/// Compact serializable single-application snapshot inside a [`BaselineSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineAppEntry {
    pub client_id: u32,
    pub process_identity: Option<ProcessIdentity>,
    pub app_name: String,
    pub pid: Option<u32>,
    pub process_status: ProcessStatus,
    pub total_objects: u64,
    pub total_estimated_bytes: u64,
    pub leak_status: LeakStatus,
    pub resources: Vec<BaselineResourceEntry>,
}

impl From<&AppDetailedSnapshot> for BaselineAppEntry {
    fn from(d: &AppDetailedSnapshot) -> Self {
        let mut resources: Vec<BaselineResourceEntry> = d
            .resources
            .iter()
            .map(|r| BaselineResourceEntry {
                kind: r.kind.clone(),
                count: r.count,
                bytes: r.bytes,
            })
            .collect();
        resources.sort_by(|a, b| a.kind.cmp(&b.kind));
        Self {
            client_id: d.summary.client_id,
            process_identity: d.summary.process_identity,
            app_name: d.summary.app_name.clone(),
            pid: d.summary.pid,
            process_status: d.summary.process_status,
            total_objects: d.summary.total_objects,
            total_estimated_bytes: d.summary.total_estimated_bytes,
            leak_status: d.summary.leak_status,
            resources,
        }
    }
}

/// Captured baseline snapshot for list diffing, app diffing, or both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineSnapshot {
    pub schema_version: u32,
    /// Local wall-clock timestamp with second precision (`YYYY-MM-DD HH:MM:SS`).
    pub timestamp: String,
    pub unix_secs: u64,
    pub utc_offset_secs: i32,
    /// Optional history `sequence_no` at which the baseline was anchored in `AppWatch`.
    pub sequence_no: Option<u64>,
    /// Client list baseline (used in `AppList` mode).
    pub clients: Vec<BaselineClientEntry>,
    /// Focused app baseline (used in `AppWatch` mode).
    pub app: Option<BaselineAppEntry>,
    /// Running peak counts observed per resource type since Baseline was captured.
    pub peak_by_resource: BTreeMap<ResourceKind, u64>,
    /// Running peak total object count observed since Baseline was captured.
    pub peak_total_objects: u64,
    /// Running peak total estimated bytes observed since Baseline was captured.
    pub peak_total_bytes: u64,
}

impl BaselineSnapshot {
    /// Captures a baseline from a client list snapshot.
    #[must_use]
    pub fn from_client_list(snapshot: &ClientListSnapshot, ts: &TimestampInfo) -> Self {
        let clients = snapshot
            .clients
            .iter()
            .map(BaselineClientEntry::from)
            .collect();
        Self {
            schema_version: BASELINE_SCHEMA_VERSION,
            timestamp: ts.local_formatted.clone(),
            unix_secs: ts.unix_secs,
            utc_offset_secs: ts.utc_offset_secs,
            sequence_no: None,
            clients,
            app: None,
            peak_by_resource: BTreeMap::new(),
            peak_total_objects: 0,
            peak_total_bytes: 0,
        }
    }

    /// Captures a baseline from a detailed single-application snapshot.
    #[must_use]
    pub fn from_app_detail(
        detail: &AppDetailedSnapshot,
        ts: &TimestampInfo,
        sequence_no: Option<u64>,
    ) -> Self {
        let app = BaselineAppEntry::from(detail);
        let peak_by_resource = app
            .resources
            .iter()
            .map(|r| (r.kind.clone(), r.count))
            .collect();
        let peak_total_objects = app.total_objects;
        let peak_total_bytes = app.total_estimated_bytes;
        Self {
            schema_version: BASELINE_SCHEMA_VERSION,
            timestamp: ts.local_formatted.clone(),
            unix_secs: ts.unix_secs,
            utc_offset_secs: ts.utc_offset_secs,
            sequence_no,
            clients: vec![BaselineClientEntry::from(&detail.summary)],
            app: Some(app),
            peak_by_resource,
            peak_total_objects,
            peak_total_bytes,
        }
    }

    /// Captures a baseline from the latest watch record's metadata and resource counts.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn from_app_summary_and_resources(
        client_id: u32,
        process_identity: Option<ProcessIdentity>,
        app_name: String,
        pid: Option<u32>,
        process_status: ProcessStatus,
        total_objects: u64,
        total_estimated_bytes: u64,
        leak_status: LeakStatus,
        resources: Vec<BaselineResourceEntry>,
        ts: &TimestampInfo,
        sequence_no: Option<u64>,
    ) -> Self {
        let mut sorted_res = resources;
        sorted_res.sort_by(|a, b| a.kind.cmp(&b.kind));
        let peak_by_resource = sorted_res
            .iter()
            .map(|r| (r.kind.clone(), r.count))
            .collect();
        let app = BaselineAppEntry {
            client_id,
            process_identity,
            app_name: app_name.clone(),
            pid,
            process_status,
            total_objects,
            total_estimated_bytes,
            leak_status,
            resources: sorted_res,
        };
        Self {
            schema_version: BASELINE_SCHEMA_VERSION,
            timestamp: ts.local_formatted.clone(),
            unix_secs: ts.unix_secs,
            utc_offset_secs: ts.utc_offset_secs,
            sequence_no,
            clients: vec![BaselineClientEntry {
                client_id,
                process_identity,
                app_name,
                is_self: false,
                pid,
                process_status,
                total_objects,
                total_estimated_bytes,
                leak_status,
            }],
            app: Some(app),
            peak_by_resource,
            peak_total_objects: total_objects,
            peak_total_bytes: total_estimated_bytes,
        }
    }

    /// Updates peak counters from a new snapshot of the watched application.
    pub fn observe_app_sample(
        &mut self,
        total_objects: u64,
        total_estimated_bytes: u64,
        resources: &[(ResourceKind, u64)],
    ) {
        self.peak_total_objects = self.peak_total_objects.max(total_objects);
        self.peak_total_bytes = self.peak_total_bytes.max(total_estimated_bytes);
        for (kind, count) in resources {
            let entry = self.peak_by_resource.entry(kind.clone()).or_insert(0);
            *entry = (*entry).max(*count);
        }
    }

    /// Elapsed seconds formatted as `MM:SS` (or `HH:MM:SS` when >= 1 hour).
    #[must_use]
    pub fn format_elapsed(&self, now_unix_secs: u64) -> String {
        let elapsed = now_unix_secs.saturating_sub(self.unix_secs);
        let hours = elapsed / 3600;
        let mins = (elapsed % 3600) / 60;
        let secs = elapsed % 60;
        if hours > 0 {
            format!("{hours:02}:{mins:02}:{secs:02}")
        } else {
            format!("{mins:02}:{secs:02}")
        }
    }

    /// Computes a [`ListDiff`] comparing `current` against this baseline.
    #[must_use]
    pub fn diff_list(&self, current: &ClientListSnapshot) -> ListDiff {
        compute_list_diff(self, current)
    }

    /// Computes an [`AppDiff`] comparing `current` against this baseline.
    #[must_use]
    pub fn diff_app(&self, current: &AppDetailedSnapshot) -> AppDiff {
        compute_app_diff(self, current)
    }

    /// Computes an [`AppDiff`] from raw current counts (used by `SessionController` & `.txt` export).
    #[must_use]
    pub fn diff_app_counts(
        &self,
        current_total_objects: u64,
        current_total_bytes: u64,
        current_resources: &[ResourceBreakdownRow],
    ) -> AppDiff {
        compute_app_diff_from_rows(
            self,
            current_total_objects,
            current_total_bytes,
            current_resources,
        )
    }

    /// Serializes this baseline snapshot to compact, human-readable JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push_str("{\n");
        push_kv_u64(
            &mut out,
            "schema_version",
            u64::from(self.schema_version),
            true,
        );
        push_kv_str(&mut out, "timestamp", &self.timestamp, true);
        push_kv_u64(&mut out, "unix_secs", self.unix_secs, true);
        push_kv_i64(
            &mut out,
            "utc_offset_secs",
            i64::from(self.utc_offset_secs),
            true,
        );
        match self.sequence_no {
            Some(seq) => push_kv_u64(&mut out, "sequence_no", seq, true),
            None => push_kv_null(&mut out, "sequence_no", true),
        }
        push_kv_u64(
            &mut out,
            "peak_total_objects",
            self.peak_total_objects,
            true,
        );
        push_kv_u64(&mut out, "peak_total_bytes", self.peak_total_bytes, true);

        out.push_str("  \"clients\": [\n");
        for (i, c) in self.clients.iter().enumerate() {
            out.push_str("    {");
            out.push_str(&format!(
                "\"client_id\": {}, \"pid\": {}, \"starttime_ticks\": {}, \"app_name\": \"{}\", \"is_self\": {}, \"process_status\": \"{}\", \"total_objects\": {}, \"total_estimated_bytes\": {}, \"leak_status\": \"{}\"",
                c.client_id,
                opt_u32_json(c.pid),
                opt_u64_json(c.process_identity.map(|id| id.starttime_ticks)),
                escape_json(&c.app_name),
                c.is_self,
                process_status_code(c.process_status),
                c.total_objects,
                c.total_estimated_bytes,
                leak_status_code(c.leak_status),
            ));
            out.push('}');
            if i + 1 < self.clients.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ],\n");

        match &self.app {
            None => out.push_str("  \"app\": null\n"),
            Some(app) => {
                out.push_str("  \"app\": {\n");
                push_kv_u64_indent(&mut out, 4, "client_id", u64::from(app.client_id), true);
                match app.pid {
                    Some(p) => push_kv_u64_indent(&mut out, 4, "pid", u64::from(p), true),
                    None => push_kv_null_indent(&mut out, 4, "pid", true),
                }
                match app.process_identity {
                    Some(id) => {
                        push_kv_u64_indent(&mut out, 4, "starttime_ticks", id.starttime_ticks, true)
                    }
                    None => push_kv_null_indent(&mut out, 4, "starttime_ticks", true),
                }
                push_kv_str_indent(&mut out, 4, "app_name", &app.app_name, true);
                push_kv_str_indent(
                    &mut out,
                    4,
                    "process_status",
                    process_status_code(app.process_status),
                    true,
                );
                push_kv_u64_indent(&mut out, 4, "total_objects", app.total_objects, true);
                push_kv_u64_indent(
                    &mut out,
                    4,
                    "total_estimated_bytes",
                    app.total_estimated_bytes,
                    true,
                );
                push_kv_str_indent(
                    &mut out,
                    4,
                    "leak_status",
                    leak_status_code(app.leak_status),
                    true,
                );
                out.push_str("    \"resources\": [\n");
                for (i, r) in app.resources.iter().enumerate() {
                    out.push_str(&format!(
                        "      {{\"kind\": \"{}\", \"count\": {}, \"bytes\": {}}}",
                        escape_json(r.kind.as_str()),
                        r.count,
                        opt_u64_json(r.bytes)
                    ));
                    if i + 1 < app.resources.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str("    ]\n");
                out.push_str("  }\n");
            }
        }
        out.push_str("}\n");
        out
    }

    /// Saves this baseline snapshot to a JSON file atomically (same-dir temp file + rename).
    pub fn save_to_file(&self, path: &Path) -> Result<(), InspectorError> {
        let json = self.to_json();
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("baseline.json");
        let tmp_path = parent.join(format!(".{fname}.tmp.{}", std::process::id()));
        fs::write(&tmp_path, json.as_bytes()).map_err(|source| {
            InspectorError::io("save_baseline_write", Some(tmp_path.clone()), source)
        })?;
        fs::rename(&tmp_path, path).map_err(|source| {
            let _ = fs::remove_file(&tmp_path);
            InspectorError::io("save_baseline_rename", Some(path.to_path_buf()), source)
        })
    }

    /// Parses a baseline snapshot from JSON text.
    pub fn from_json(input: &str) -> Result<Self, InspectorError> {
        let mut parser = JsonParser::new(input);
        let root = parser.parse_value().map_err(|msg| InspectorError::Config {
            detail: format!("invalid baseline JSON: {msg}"),
        })?;
        parser.skip_ws();
        if !parser.is_eof() {
            return Err(InspectorError::Config {
                detail: "invalid baseline JSON: trailing characters after root object".to_owned(),
            });
        }
        let obj = root.as_object().ok_or_else(|| InspectorError::Config {
            detail: "invalid baseline JSON: root must be an object".to_owned(),
        })?;

        let schema_version = get_opt_u64(obj, "schema_version").unwrap_or(1) as u32;
        if schema_version != BASELINE_SCHEMA_VERSION {
            return Err(InspectorError::Config {
                detail: format!("unsupported baseline schema_version={schema_version} (expected {BASELINE_SCHEMA_VERSION})"),
            });
        }
        let unix_secs = get_opt_u64(obj, "unix_secs").unwrap_or(0);
        let utc_offset_secs = get_opt_i64(obj, "utc_offset_secs").unwrap_or(0) as i32;
        let timestamp = get_opt_str(obj, "timestamp")
            .map(str::to_owned)
            .unwrap_or_else(|| format_local_timestamp(unix_secs, utc_offset_secs));
        let sequence_no = get_opt_u64(obj, "sequence_no");
        let peak_total_objects = get_opt_u64(obj, "peak_total_objects").unwrap_or(0);
        let peak_total_bytes = get_opt_u64(obj, "peak_total_bytes").unwrap_or(0);

        let mut clients = Vec::new();
        if let Some(arr) = obj.get("clients").and_then(JsonValue::as_array) {
            for item in arr {
                let cobj = item.as_object().ok_or_else(|| InspectorError::Config {
                    detail: "invalid baseline JSON: client entry must be an object".to_owned(),
                })?;
                let client_id = get_opt_u64(cobj, "client_id").unwrap_or(0) as u32;
                let pid = get_opt_u64(cobj, "pid").map(|v| v as u32);
                let starttime = get_opt_u64(cobj, "starttime_ticks");
                let process_identity = match (pid, starttime) {
                    (Some(p), Some(s)) => Some(ProcessIdentity {
                        pid: p,
                        starttime_ticks: s,
                    }),
                    _ => None,
                };
                clients.push(BaselineClientEntry {
                    client_id,
                    process_identity,
                    app_name: get_opt_str(cobj, "app_name")
                        .unwrap_or("unknown")
                        .to_owned(),
                    is_self: get_opt_bool(cobj, "is_self").unwrap_or(false),
                    pid,
                    process_status: parse_process_status(
                        get_opt_str(cobj, "process_status").unwrap_or("Running"),
                    ),
                    total_objects: get_opt_u64(cobj, "total_objects").unwrap_or(0),
                    total_estimated_bytes: get_opt_u64(cobj, "total_estimated_bytes").unwrap_or(0),
                    leak_status: parse_leak_status(
                        get_opt_str(cobj, "leak_status").unwrap_or("Ok"),
                    ),
                });
            }
        }

        let mut app = None;
        let mut peak_by_resource = BTreeMap::new();
        if let Some(app_val) = obj.get("app") {
            if let Some(aobj) = app_val.as_object() {
                let client_id = get_opt_u64(aobj, "client_id").unwrap_or(0) as u32;
                let pid = get_opt_u64(aobj, "pid").map(|v| v as u32);
                let starttime = get_opt_u64(aobj, "starttime_ticks");
                let process_identity = match (pid, starttime) {
                    (Some(p), Some(s)) => Some(ProcessIdentity {
                        pid: p,
                        starttime_ticks: s,
                    }),
                    _ => None,
                };
                let mut resources = Vec::new();
                if let Some(arr) = aobj.get("resources").and_then(JsonValue::as_array) {
                    for ritem in arr {
                        let Some(robj) = ritem.as_object() else {
                            continue;
                        };
                        let kind = ResourceKind::from_atom_name(
                            get_opt_str(robj, "kind").unwrap_or("OTHER"),
                        );
                        let count = get_opt_u64(robj, "count").unwrap_or(0);
                        let bytes = get_opt_u64(robj, "bytes");
                        peak_by_resource.insert(kind.clone(), count);
                        resources.push(BaselineResourceEntry { kind, count, bytes });
                    }
                }
                resources.sort_by(|a, b| a.kind.cmp(&b.kind));
                app = Some(BaselineAppEntry {
                    client_id,
                    process_identity,
                    app_name: get_opt_str(aobj, "app_name")
                        .unwrap_or("unknown")
                        .to_owned(),
                    pid,
                    process_status: parse_process_status(
                        get_opt_str(aobj, "process_status").unwrap_or("Running"),
                    ),
                    total_objects: get_opt_u64(aobj, "total_objects").unwrap_or(0),
                    total_estimated_bytes: get_opt_u64(aobj, "total_estimated_bytes").unwrap_or(0),
                    leak_status: parse_leak_status(
                        get_opt_str(aobj, "leak_status").unwrap_or("Ok"),
                    ),
                    resources,
                });
            }
        }

        Ok(Self {
            schema_version,
            timestamp,
            unix_secs,
            utc_offset_secs,
            sequence_no,
            clients,
            app,
            peak_by_resource,
            peak_total_objects,
            peak_total_bytes,
        })
    }

    /// Loads a baseline snapshot from a JSON file on disk.
    pub fn load_from_file(path: &Path) -> Result<Self, InspectorError> {
        let text = fs::read_to_string(path).map_err(|source| {
            InspectorError::io("load_baseline_read", Some(path.to_path_buf()), source)
        })?;
        Self::from_json(&text)
    }
}

/// Unique matching key protecting list diffing against PID reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientMatchKey {
    pub client_id: u32,
    pub pid: Option<u32>,
    pub starttime_ticks: Option<u64>,
}

impl ClientMatchKey {
    fn from_baseline(c: &BaselineClientEntry) -> Self {
        Self {
            client_id: c.client_id,
            pid: c.process_identity.map(|id| id.pid).or(c.pid),
            starttime_ticks: c.process_identity.map(|id| id.starttime_ticks),
        }
    }

    fn from_summary(s: &AppResourceSummary) -> Self {
        Self {
            client_id: s.client_id,
            pid: s.process_identity.map(|id| id.pid).or(s.pid),
            starttime_ticks: s.process_identity.map(|id| id.starttime_ticks),
        }
    }
}

/// Single row of a [`ListDiff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListDiffRow {
    pub client_id: u32,
    pub app_name: String,
    pub is_self: bool,
    pub pid: Option<u32>,
    pub status: ListDiffStatus,
    pub process_status: ProcessStatus,
    pub base_objects: u64,
    pub current_objects: u64,
    pub delta_objects: i64,
    pub base_bytes: u64,
    pub current_bytes: u64,
    pub delta_bytes: i64,
    pub base_leak_status: Option<LeakStatus>,
    pub current_leak_status: LeakStatus,
}

/// Full diff comparing a client list snapshot against a [`BaselineSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListDiff {
    pub baseline_timestamp: String,
    pub rows: Vec<ListDiffRow>,
    pub new_count: usize,
    pub exited_count: usize,
    pub new_orphan_count: usize,
    pub changed_count: usize,
    pub unchanged_count: usize,
    pub net_delta_objects: i64,
    pub net_delta_bytes: i64,
}

impl ListDiff {
    /// Looks up the diff row matching a live client summary by `(client_id, ProcessIdentity)`.
    #[must_use]
    pub fn find_for_client(&self, client: &AppResourceSummary) -> Option<&ListDiffRow> {
        self.rows.iter().find(|r| {
            r.client_id == client.client_id
                && r.pid == client.pid
                && r.status != ListDiffStatus::Exited
        })
    }

    /// Returns rows filtered by `changed_only`.
    #[must_use]
    pub fn filtered_rows(&self, changed_only: bool) -> Vec<&ListDiffRow> {
        self.rows
            .iter()
            .filter(|r| !changed_only || r.status.is_changed())
            .collect()
    }
}

/// Single resource-type row in an [`AppDiff`].
#[derive(Debug, Clone, PartialEq)]
pub struct AppDiffRow {
    pub kind: ResourceKind,
    pub base_count: u64,
    pub peak_count: u64,
    pub current_count: u64,
    pub net_delta: i64,
    /// Percent change relative to baseline; `None` when `base_count == 0 && current_count > 0`.
    pub delta_pct: Option<f64>,
    pub unreclaimed_growth: bool,
    pub base_bytes: Option<u64>,
    pub current_bytes: Option<u64>,
    pub delta_bytes: Option<i64>,
}

/// Full per-resource diff comparing an application snapshot against a [`BaselineSnapshot`].
#[derive(Debug, Clone, PartialEq)]
pub struct AppDiff {
    pub baseline_timestamp: String,
    pub baseline_sequence_no: Option<u64>,
    pub base_total_objects: u64,
    pub peak_total_objects: u64,
    pub current_total_objects: u64,
    pub net_delta_objects: i64,
    pub base_total_bytes: u64,
    pub peak_total_bytes: u64,
    pub current_total_bytes: u64,
    pub net_delta_bytes: i64,
    pub rows: Vec<AppDiffRow>,
}

impl AppDiff {
    /// Looks up a single resource row by [`ResourceKind`].
    #[must_use]
    pub fn row_for_kind(&self, kind: &ResourceKind) -> Option<&AppDiffRow> {
        self.rows.iter().find(|r| &r.kind == kind)
    }

    /// Returns rows filtered by `changed_only` (`net_delta != 0`).
    #[must_use]
    pub fn filtered_rows(&self, changed_only: bool) -> Vec<&AppDiffRow> {
        self.rows
            .iter()
            .filter(|r| !changed_only || r.net_delta != 0)
            .collect()
    }

    /// True if any resource type shows unreclaimed growth (`current > baseline`).
    #[must_use]
    pub fn has_unreclaimed_growth(&self) -> bool {
        self.rows.iter().any(|r| r.unreclaimed_growth)
    }

    /// Formats a plain-text summary block suitable for `.txt` export and `--once` output.
    #[must_use]
    pub fn format_text_section(&self, changed_only: bool) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Baseline Timestamp : {}\n",
            self.baseline_timestamp
        ));
        out.push_str(&format!(
            "Total Objects      : base={} | peak={} | current={} | net_delta={}\n",
            self.base_total_objects,
            self.peak_total_objects,
            self.current_total_objects,
            format_signed_i64(self.net_delta_objects),
        ));
        out.push_str(&format!(
            "Total Memory       : base={} | peak={} | current={} | net_delta={}\n",
            format_bytes_compact(self.base_total_bytes),
            format_bytes_compact(self.peak_total_bytes),
            format_bytes_compact(self.current_total_bytes),
            format_signed_bytes_i64(self.net_delta_bytes),
        ));
        out.push_str(&format!(
            "\n{:<14} {:>8} {:>8} {:>8} {:>9} {:>9} {}\n",
            "Resource", "Base", "Peak", "Current", "Net Δ", "% Δ", "State"
        ));
        for row in self.filtered_rows(changed_only) {
            let pct_str = format_delta_pct(row.delta_pct);
            let state = if row.unreclaimed_growth {
                "UNRECLAIMED"
            } else if row.net_delta < 0 {
                "FREED"
            } else if row.peak_count > row.base_count {
                "PEAK->OK"
            } else {
                "SAME"
            };
            out.push_str(&format!(
                "{:<14} {:>8} {:>8} {:>8} {:>9} {:>9} {}\n",
                row.kind.as_str(),
                row.base_count,
                row.peak_count,
                row.current_count,
                format_signed_i64(row.net_delta),
                pct_str,
                state
            ));
        }
        out
    }
}

/// Computes a client-list diff matched safely by `(client_id, ProcessIdentity)`.
#[must_use]
pub fn compute_list_diff(baseline: &BaselineSnapshot, current: &ClientListSnapshot) -> ListDiff {
    let base_map: BTreeMap<ClientMatchKey, &BaselineClientEntry> = baseline
        .clients
        .iter()
        .map(|c| (ClientMatchKey::from_baseline(c), c))
        .collect();
    let mut matched_keys = BTreeSet::new();

    let mut rows = Vec::new();
    let mut new_count = 0usize;
    let mut exited_count = 0usize;
    let mut new_orphan_count = 0usize;
    let mut changed_count = 0usize;
    let mut unchanged_count = 0usize;
    let mut net_delta_objects = 0i64;
    let mut net_delta_bytes = 0i64;

    for cur in &current.clients {
        let key = ClientMatchKey::from_summary(cur);
        if let Some(base) = base_map.get(&key) {
            matched_keys.insert(key);
            let delta_objects = signed_diff(cur.total_objects, base.total_objects);
            let delta_bytes = signed_diff(cur.total_estimated_bytes, base.total_estimated_bytes);
            let became_orphan = base.leak_status != LeakStatus::OrphanedLeak
                && cur.leak_status == LeakStatus::OrphanedLeak;
            let status = if became_orphan {
                new_orphan_count += 1;
                ListDiffStatus::BecameOrphan
            } else if delta_objects != 0
                || delta_bytes != 0
                || cur.leak_status != base.leak_status
                || cur.process_status != base.process_status
            {
                changed_count += 1;
                ListDiffStatus::Changed
            } else {
                unchanged_count += 1;
                ListDiffStatus::Unchanged
            };
            net_delta_objects = net_delta_objects.saturating_add(delta_objects);
            net_delta_bytes = net_delta_bytes.saturating_add(delta_bytes);
            rows.push(ListDiffRow {
                client_id: cur.client_id,
                app_name: cur.app_name.clone(),
                is_self: cur.is_self,
                pid: cur.pid,
                status,
                process_status: cur.process_status,
                base_objects: base.total_objects,
                current_objects: cur.total_objects,
                delta_objects,
                base_bytes: base.total_estimated_bytes,
                current_bytes: cur.total_estimated_bytes,
                delta_bytes,
                base_leak_status: Some(base.leak_status),
                current_leak_status: cur.leak_status,
            });
        } else {
            let is_orphan = cur.leak_status == LeakStatus::OrphanedLeak
                || cur.process_status.is_orphaned_or_retained();
            let status = if is_orphan {
                new_orphan_count += 1;
                ListDiffStatus::NewOrphan
            } else {
                new_count += 1;
                ListDiffStatus::New
            };
            let delta_objects = signed_diff(cur.total_objects, 0);
            let delta_bytes = signed_diff(cur.total_estimated_bytes, 0);
            net_delta_objects = net_delta_objects.saturating_add(delta_objects);
            net_delta_bytes = net_delta_bytes.saturating_add(delta_bytes);
            rows.push(ListDiffRow {
                client_id: cur.client_id,
                app_name: cur.app_name.clone(),
                is_self: cur.is_self,
                pid: cur.pid,
                status,
                process_status: cur.process_status,
                base_objects: 0,
                current_objects: cur.total_objects,
                delta_objects,
                base_bytes: 0,
                current_bytes: cur.total_estimated_bytes,
                delta_bytes,
                base_leak_status: None,
                current_leak_status: cur.leak_status,
            });
        }
    }

    for (key, base) in &base_map {
        if !matched_keys.contains(key) {
            exited_count += 1;
            let delta_objects = signed_diff(0, base.total_objects);
            let delta_bytes = signed_diff(0, base.total_estimated_bytes);
            net_delta_objects = net_delta_objects.saturating_add(delta_objects);
            net_delta_bytes = net_delta_bytes.saturating_add(delta_bytes);
            rows.push(ListDiffRow {
                client_id: base.client_id,
                app_name: base.app_name.clone(),
                is_self: base.is_self,
                pid: base.pid,
                status: ListDiffStatus::Exited,
                process_status: ProcessStatus::ExitedOrphaned,
                base_objects: base.total_objects,
                current_objects: 0,
                delta_objects,
                base_bytes: base.total_estimated_bytes,
                current_bytes: 0,
                delta_bytes,
                base_leak_status: Some(base.leak_status),
                current_leak_status: LeakStatus::Ok,
            });
        }
    }

    ListDiff {
        baseline_timestamp: baseline.timestamp.clone(),
        rows,
        new_count,
        exited_count,
        new_orphan_count,
        changed_count,
        unchanged_count,
        net_delta_objects,
        net_delta_bytes,
    }
}

/// Computes a per-resource diff from a [`BaselineSnapshot`] and a live [`AppDetailedSnapshot`].
#[must_use]
pub fn compute_app_diff(baseline: &BaselineSnapshot, current: &AppDetailedSnapshot) -> AppDiff {
    compute_app_diff_from_rows(
        baseline,
        current.summary.total_objects,
        current.summary.total_estimated_bytes,
        &current.resources,
    )
}

/// Computes a per-resource diff from raw current totals and [`ResourceBreakdownRow`] slice.
#[must_use]
pub fn compute_app_diff_from_rows(
    baseline: &BaselineSnapshot,
    current_total_objects: u64,
    current_total_bytes: u64,
    current_resources: &[ResourceBreakdownRow],
) -> AppDiff {
    let mut all_kinds = BTreeSet::new();
    let mut base_map: BTreeMap<ResourceKind, (u64, Option<u64>)> = BTreeMap::new();
    if let Some(app) = &baseline.app {
        for r in &app.resources {
            all_kinds.insert(r.kind.clone());
            base_map.insert(r.kind.clone(), (r.count, r.bytes));
        }
    }
    let mut cur_map: BTreeMap<ResourceKind, (u64, Option<u64>)> = BTreeMap::new();
    for r in current_resources {
        all_kinds.insert(r.kind.clone());
        cur_map.insert(r.kind.clone(), (r.count, r.bytes));
    }

    let base_total_objects = baseline.app.as_ref().map_or(0, |a| a.total_objects);
    let base_total_bytes = baseline.app.as_ref().map_or(0, |a| a.total_estimated_bytes);
    let peak_total_objects = baseline.peak_total_objects.max(current_total_objects);
    let peak_total_bytes = baseline.peak_total_bytes.max(current_total_bytes);

    let mut rows = Vec::with_capacity(all_kinds.len());
    for kind in all_kinds {
        let (base_count, base_bytes) = base_map.get(&kind).copied().unwrap_or((0, None));
        let (current_count, current_bytes) = cur_map.get(&kind).copied().unwrap_or((0, None));
        let tracked_peak = baseline.peak_by_resource.get(&kind).copied().unwrap_or(0);
        let peak_count = tracked_peak.max(base_count).max(current_count);
        let net_delta = signed_diff(current_count, base_count);
        let delta_pct = if base_count == 0 {
            if current_count == 0 {
                Some(0.0)
            } else {
                None
            }
        } else {
            Some((net_delta as f64 / base_count as f64) * 100.0)
        };
        let delta_bytes = match (current_bytes, base_bytes) {
            (Some(c), Some(b)) => Some(signed_diff(c, b)),
            (Some(c), None) => i64::try_from(c).ok(),
            (None, Some(b)) => Some(signed_diff(0, b)),
            (None, None) => None,
        };
        rows.push(AppDiffRow {
            kind,
            base_count,
            peak_count,
            current_count,
            net_delta,
            delta_pct,
            unreclaimed_growth: current_count > base_count,
            base_bytes,
            current_bytes,
            delta_bytes,
        });
    }

    AppDiff {
        baseline_timestamp: baseline.timestamp.clone(),
        baseline_sequence_no: baseline.sequence_no,
        base_total_objects,
        peak_total_objects,
        current_total_objects,
        net_delta_objects: signed_diff(current_total_objects, base_total_objects),
        base_total_bytes,
        peak_total_bytes,
        current_total_bytes,
        net_delta_bytes: signed_diff(current_total_bytes, base_total_bytes),
        rows,
    }
}

/// Formats a signed integer with explicit `+` sign when positive.
#[must_use]
pub fn format_signed_i64(delta: i64) -> String {
    if delta > 0 {
        format!("+{delta}")
    } else {
        delta.to_string()
    }
}

/// Formats a signed byte delta compactly (`+1.2 KiB`, `-512 B`, `0 B`).
#[must_use]
pub fn format_signed_bytes_i64(delta: i64) -> String {
    if delta == 0 {
        "0 B".to_owned()
    } else if delta > 0 {
        format!("+{}", format_bytes_compact(delta.unsigned_abs()))
    } else {
        format!("-{}", format_bytes_compact(delta.unsigned_abs()))
    }
}

/// Formats `% Δ` for display (`+25.0%`, `0.0%`, `new`).
#[must_use]
pub fn format_delta_pct(pct: Option<f64>) -> String {
    match pct {
        None => "new".to_owned(),
        Some(v) if v > 0.0 => format!("+{v:.1}%"),
        Some(v) => format!("{v:.1}%"),
    }
}

/// Formats a concise list-diff summary banner.
#[must_use]
pub fn format_list_diff_summary(diff: &ListDiff) -> String {
    format!(
        "Base: {} | +{} new | {} exited | +{} orphan | {} changed | net {} obj ({})",
        diff.baseline_timestamp,
        diff.new_count,
        diff.exited_count,
        diff.new_orphan_count,
        diff.changed_count,
        format_signed_i64(diff.net_delta_objects),
        format_signed_bytes_i64(diff.net_delta_bytes),
    )
}

/// Helper building a minimal [`AppResourceSummary`] for baseline-only exited client rendering.
#[must_use]
pub fn format_client_id_for_diff(client_id: u32) -> String {
    format_client_id(client_id)
}

/// Helper label for `PidSource` (keeps module imports self-contained if extended later).
#[allow(dead_code)]
const fn _unused_pid_source_check(_: PidSource) {}

// --- Minimal zero-dependency JSON helpers ---

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn opt_u32_json(v: Option<u32>) -> String {
    v.map_or_else(|| "null".to_owned(), |n| n.to_string())
}

fn opt_u64_json(v: Option<u64>) -> String {
    v.map_or_else(|| "null".to_owned(), |n| n.to_string())
}

fn push_kv_u64(out: &mut String, k: &str, v: u64, comma: bool) {
    push_kv_u64_indent(out, 2, k, v, comma);
}

fn push_kv_u64_indent(out: &mut String, indent: usize, k: &str, v: u64, comma: bool) {
    for _ in 0..indent {
        out.push(' ');
    }
    out.push_str(&format!("\"{k}\": {v}"));
    if comma {
        out.push(',');
    }
    out.push('\n');
}

fn push_kv_i64(out: &mut String, k: &str, v: i64, comma: bool) {
    out.push_str(&format!("  \"{k}\": {v}"));
    if comma {
        out.push(',');
    }
    out.push('\n');
}

fn push_kv_str(out: &mut String, k: &str, v: &str, comma: bool) {
    push_kv_str_indent(out, 2, k, v, comma);
}

fn push_kv_str_indent(out: &mut String, indent: usize, k: &str, v: &str, comma: bool) {
    for _ in 0..indent {
        out.push(' ');
    }
    out.push_str(&format!("\"{k}\": \"{}\"", escape_json(v)));
    if comma {
        out.push(',');
    }
    out.push('\n');
}

fn push_kv_null(out: &mut String, k: &str, comma: bool) {
    push_kv_null_indent(out, 2, k, comma);
}

fn push_kv_null_indent(out: &mut String, indent: usize, k: &str, comma: bool) {
    for _ in 0..indent {
        out.push(' ');
    }
    out.push_str(&format!("\"{k}\": null"));
    if comma {
        out.push(',');
    }
    out.push('\n');
}

fn process_status_code(s: ProcessStatus) -> &'static str {
    match s {
        ProcessStatus::Running => "Running",
        ProcessStatus::Sleeping => "Sleeping",
        ProcessStatus::Stopped => "Stopped",
        ProcessStatus::Zombie => "Zombie",
        ProcessStatus::UninterruptibleDiskGpu => "UninterruptibleDiskGpu",
        ProcessStatus::ExitedOrphaned => "ExitedOrphaned",
        ProcessStatus::RetainedNoPid => "RetainedNoPid",
        ProcessStatus::RemoteOrRestricted => "RemoteOrRestricted",
    }
}

fn parse_process_status(s: &str) -> ProcessStatus {
    match s {
        "Running" => ProcessStatus::Running,
        "Sleeping" => ProcessStatus::Sleeping,
        "Stopped" => ProcessStatus::Stopped,
        "Zombie" => ProcessStatus::Zombie,
        "UninterruptibleDiskGpu" => ProcessStatus::UninterruptibleDiskGpu,
        "ExitedOrphaned" => ProcessStatus::ExitedOrphaned,
        "RetainedNoPid" => ProcessStatus::RetainedNoPid,
        "RemoteOrRestricted" => ProcessStatus::RemoteOrRestricted,
        _ => ProcessStatus::Running,
    }
}

fn leak_status_code(s: LeakStatus) -> &'static str {
    match s {
        LeakStatus::Ok => "Ok",
        LeakStatus::Growing => "Growing",
        LeakStatus::SuspectedLeak => "SuspectedLeak",
        LeakStatus::OrphanedLeak => "OrphanedLeak",
    }
}

fn parse_leak_status(s: &str) -> LeakStatus {
    match s {
        "Ok" => LeakStatus::Ok,
        "Growing" => LeakStatus::Growing,
        "SuspectedLeak" => LeakStatus::SuspectedLeak,
        "OrphanedLeak" => LeakStatus::OrphanedLeak,
        _ => LeakStatus::Ok,
    }
}

#[derive(Debug, Clone)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    fn as_object(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(arr) => Some(arr),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(n) => n.parse::<u64>().ok(),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(n) => n.parse::<i64>().ok(),
            _ => None,
        }
    }
}

fn get_opt_str<'a>(map: &'a BTreeMap<String, JsonValue>, k: &str) -> Option<&'a str> {
    map.get(k).and_then(JsonValue::as_str)
}

fn get_opt_bool(map: &BTreeMap<String, JsonValue>, k: &str) -> Option<bool> {
    map.get(k).and_then(JsonValue::as_bool)
}

fn get_opt_u64(map: &BTreeMap<String, JsonValue>, k: &str) -> Option<u64> {
    map.get(k).and_then(JsonValue::as_u64)
}

fn get_opt_i64(map: &BTreeMap<String, JsonValue>, k: &str) -> Option<i64> {
    map.get(k).and_then(JsonValue::as_i64)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    const fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b't') => {
                self.expect_bytes(b"true")?;
                Ok(JsonValue::Bool(true))
            }
            Some(b'f') => {
                self.expect_bytes(b"false")?;
                Ok(JsonValue::Bool(false))
            }
            Some(b'n') => {
                self.expect_bytes(b"null")?;
                Ok(JsonValue::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.parse_number().map(JsonValue::Number),
            Some(other) => Err(format!("unexpected byte '{}'", other as char)),
            None => Err("unexpected EOF".to_owned()),
        }
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(())
        } else {
            Err("unexpected token".to_owned())
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.next_byte() != Some(b'"') {
            return Err("expected '\"'".to_owned());
        }
        let mut out = String::new();
        while let Some(b) = self.next_byte() {
            match b {
                b'"' => return Ok(out),
                b'\\' => match self.next_byte() {
                    Some(b'"') => out.push('"'),
                    Some(b'\\') => out.push('\\'),
                    Some(b'/') => out.push('/'),
                    Some(b'n') => out.push('\n'),
                    Some(b'r') => out.push('\r'),
                    Some(b't') => out.push('\t'),
                    Some(b'b') => out.push('\u{0008}'),
                    Some(b'f') => out.push('\u{000C}'),
                    Some(b'u') => {
                        let start = self.pos;
                        let end = start.saturating_add(4);
                        let hex = self
                            .bytes
                            .get(start..end)
                            .and_then(|s| std::str::from_utf8(s).ok())
                            .ok_or_else(|| "invalid \\u escape".to_owned())?;
                        let code = u32::from_str_radix(hex, 16)
                            .map_err(|_| "invalid hex in \\u escape".to_owned())?;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                        self.pos = end;
                    }
                    _ => return Err("invalid escape sequence".to_owned()),
                },
                other => out.push(other as char),
            }
        }
        Err("unterminated string".to_owned())
    }

    fn parse_number(&mut self) -> Result<String, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') = self.peek() {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number".to_owned())?;
        Ok(s.to_owned())
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.next_byte() {
                Some(b',') => continue,
                Some(b']') => return Ok(JsonValue::Array(items)),
                _ => return Err("expected ',' or ']' in array".to_owned()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.next_byte() != Some(b':') {
                return Err("expected ':' after object key".to_owned());
            }
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.next_byte() {
                Some(b',') => continue,
                Some(b'}') => return Ok(JsonValue::Object(map)),
                _ => return Err("expected ',' or '}' in object".to_owned()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AppDetailedSnapshot, ContainerKind, DisplayServerInfo, DisplayServerKind,
        ExtensionCapabilities,
    };

    fn test_ts(unix_secs: u64, label: &str) -> TimestampInfo {
        TimestampInfo {
            unix_secs,
            utc_offset_secs: 0,
            local_formatted: label.to_owned(),
            utc_offset_label: "UTC+00:00".to_owned(),
        }
    }

    fn test_server() -> DisplayServerInfo {
        DisplayServerInfo {
            kind: DisplayServerKind::Xorg,
            display: Some(":0".to_owned()),
            wayland_display: None,
            xdg_session_type: Some("x11".to_owned()),
            xdg_current_desktop: None,
            xwayland_on_demand_idle: false,
            vendor: "Test".to_owned(),
            release_number: 1,
            protocol_version: (11, 0),
            resource_id_base: 0x0200_0000,
            resource_id_mask: 0x001f_ffff,
            extensions: ExtensionCapabilities::default(),
            monitor_summary: None,
            timestamp: "2026-12-27 02:00:00".to_owned(),
            poll_duration_ms: 1,
            warnings: Vec::new(),
        }
    }

    fn make_client(
        client_id: u32,
        pid: u32,
        starttime_ticks: u64,
        app_name: &str,
        total_objects: u64,
        bytes: u64,
        leak_status: LeakStatus,
    ) -> AppResourceSummary {
        AppResourceSummary {
            app_name: app_name.to_owned(),
            is_self: false,
            container: ContainerKind::Native,
            protocol: crate::gpu_wayland::ClientProtocol::X11,
            client_id,
            client_mask: 0x001f_ffff,
            pid: Some(pid),
            process_identity: Some(ProcessIdentity {
                pid,
                starttime_ticks,
            }),
            process_status: if leak_status == LeakStatus::OrphanedLeak {
                ProcessStatus::ExitedOrphaned
            } else {
                ProcessStatus::Running
            },
            total_objects,
            pixmap_bytes: bytes,
            other_resource_bytes: 0,
            total_estimated_bytes: bytes,
            leak_status,
            leak_reason: None,
        }
    }

    fn make_app_detail(resources: Vec<(ResourceKind, u64, Option<u64>)>) -> AppDetailedSnapshot {
        let total_objects: u64 = resources.iter().map(|(_, c, _)| *c).sum();
        let total_bytes: u64 = resources.iter().filter_map(|(_, _, b)| *b).sum();
        let summary = make_client(
            0x0240_0000,
            777,
            4200,
            "menu-app",
            total_objects,
            total_bytes,
            LeakStatus::Ok,
        );
        AppDetailedSnapshot {
            summary,
            timestamp: "2026-12-27 02:00:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("dev".to_owned()),
            exe_path: None,
            cmdline: None,
            proc_state_char: Some('S'),
            vm_rss_bytes: None,
            windows: Vec::new(),
            resources: resources
                .into_iter()
                .map(|(kind, count, bytes)| ResourceBreakdownRow {
                    kind,
                    count,
                    bytes,
                    delta_count: 0,
                    delta_bytes: None,
                })
                .collect(),
            leak_explanations: Vec::new(),
            pid_source: PidSource::XResLocalClientPid,
            open_x11_sockets: Vec::new(),
            debug_notes: Vec::new(),
            trace_summary: None,
            gpu_metrics: None,
        }
    }

    #[test]
    fn list_diff_detects_new_exited_orphan_changed_and_pid_reuse() {
        let base_list = ClientListSnapshot {
            server: test_server(),
            clients: vec![
                make_client(0x0100_0000, 100, 10, "stable", 5, 100, LeakStatus::Ok),
                make_client(0x0200_0000, 200, 20, "exiting", 8, 200, LeakStatus::Ok),
                make_client(0x0300_0000, 300, 30, "growing", 10, 500, LeakStatus::Ok),
            ],
            details_by_client: BTreeMap::new(),
        };
        let baseline =
            BaselineSnapshot::from_client_list(&base_list, &test_ts(1000, "2026-12-27 02:00:00"));

        let cur_list = ClientListSnapshot {
            server: test_server(),
            clients: vec![
                make_client(0x0100_0000, 100, 10, "stable", 5, 100, LeakStatus::Ok),
                // Same client_id+pid, DIFFERENT starttime_ticks => treated as EXITED + NEW (PID reuse safe!).
                make_client(0x0200_0000, 200, 999, "reused", 3, 50, LeakStatus::Ok),
                make_client(
                    0x0300_0000,
                    300,
                    30,
                    "growing",
                    20,
                    900,
                    LeakStatus::Growing,
                ),
                make_client(
                    0x0400_0000,
                    400,
                    40,
                    "ghost",
                    12,
                    600,
                    LeakStatus::OrphanedLeak,
                ),
            ],
            details_by_client: BTreeMap::new(),
        };

        let diff = baseline.diff_list(&cur_list);
        assert_eq!(diff.unchanged_count, 1);
        assert_eq!(diff.changed_count, 1);
        assert_eq!(diff.new_count, 1);
        assert_eq!(diff.exited_count, 1);
        assert_eq!(diff.new_orphan_count, 1);
        assert_eq!(diff.filtered_rows(true).len(), 4);
    }

    #[test]
    fn app_diff_covers_new_type_freed_to_zero_peak_return_and_cursor_leak() {
        let base_detail = make_app_detail(vec![
            (ResourceKind::Pixmap, 4, Some(4096)),
            (ResourceKind::Gc, 3, Some(0)),
            (ResourceKind::Cursor, 2, Some(0)),
            (ResourceKind::Window, 1, Some(0)),
        ]);
        let mut baseline = BaselineSnapshot::from_app_detail(
            &base_detail,
            &test_ts(1000, "2026-12-27 02:00:00"),
            Some(1),
        );

        // Spike Pixmap to 12, then return to 4 (Peak > Base, Current == Base).
        baseline.observe_app_sample(20, 12288, &[(ResourceKind::Pixmap, 12)]);

        let cur_detail = make_app_detail(vec![
            (ResourceKind::Pixmap, 4, Some(4096)), // Peak=12 -> Current=4 == Base
            (ResourceKind::Gc, 0, Some(0)),        // Freed to zero
            (ResourceKind::Cursor, 12, Some(0)),   // Unreclaimed leak +10
            (ResourceKind::Window, 1, Some(0)),    // Zero delta
            (ResourceKind::Picture, 5, Some(512)), // Brand-new resource type
        ]);

        let diff = baseline.diff_app(&cur_detail);
        assert!(diff.has_unreclaimed_growth());
        assert_eq!(diff.baseline_sequence_no, Some(1));

        let pix = diff.row_for_kind(&ResourceKind::Pixmap).unwrap();
        assert_eq!(pix.base_count, 4);
        assert_eq!(pix.peak_count, 12);
        assert_eq!(pix.current_count, 4);
        assert_eq!(pix.net_delta, 0);
        assert!(!pix.unreclaimed_growth);

        let gc = diff.row_for_kind(&ResourceKind::Gc).unwrap();
        assert_eq!(gc.net_delta, -3);
        assert!(!gc.unreclaimed_growth);

        let cur = diff.row_for_kind(&ResourceKind::Cursor).unwrap();
        assert_eq!(cur.net_delta, 10);
        assert!(cur.unreclaimed_growth);
        assert_eq!(format_delta_pct(cur.delta_pct), "+500.0%");

        let pic = diff.row_for_kind(&ResourceKind::Picture).unwrap();
        assert_eq!(pic.base_count, 0);
        assert_eq!(pic.current_count, 5);
        assert_eq!(pic.delta_pct, None);
        assert!(pic.unreclaimed_growth);

        // Filtered rows exclude Pixmap (0) and Window (0).
        assert_eq!(diff.filtered_rows(true).len(), 3);
    }

    #[test]
    fn baseline_json_roundtrip_and_elapsed_format() {
        let base_detail = make_app_detail(vec![
            (ResourceKind::Cursor, 3, Some(0)),
            (ResourceKind::Pixmap, 2, Some(2048)),
        ]);
        let baseline = BaselineSnapshot::from_app_detail(
            &base_detail,
            &test_ts(1000, "2026-12-27 02:00:00"),
            Some(7),
        );
        let json = baseline.to_json();
        let parsed = BaselineSnapshot::from_json(&json).unwrap();
        assert_eq!(parsed.timestamp, baseline.timestamp);
        assert_eq!(parsed.unix_secs, 1000);
        assert_eq!(parsed.sequence_no, Some(7));
        assert_eq!(parsed.clients.len(), 1);
        assert_eq!(parsed.app.as_ref().unwrap().resources.len(), 2);
        assert_eq!(parsed.format_elapsed(1075), "01:15");
        assert_eq!(parsed.format_elapsed(4725), "01:02:05");
    }
}
