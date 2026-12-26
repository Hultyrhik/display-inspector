//! Multi-level X11 server resource leak detector (ADR-005, ADR-008).
//!
//! Combines:
//! 1. **All 4 post-exit / orphaned leak scenarios:**
//!    - Scenario A: `SetCloseDownMode(RetainPermanent / RetainTemporary)` — process gone or
//!      no local PID while XRes still holds objects (`OrphanedLeak`).
//!    - Scenario B: `Zombie` (`Z`) or `UninterruptibleDiskGpu` (`D`) / `Stopped` (`T`) holding
//!      X11 sockets and objects with no active windows.
//!    - Scenario C: Inherited X11 socket FD without `FD_CLOEXEC` (original process exited or
//!      PID was reused, yet the X11 client slot stays alive via another/child process).
//!    - Scenario D: `Running -> Exited` transition during 1-second watch, cleanly distinguishing
//!      full resource release (`CleanExit`) from retained objects (`OrphanedLeak`).
//! 2. **Real-time Rolling-Floor detector:**
//!    - Tracks subwindow minimums (`rolling_floor`) across both object counts and bytes so
//!      sawtooth render caches (`12 -> 20 -> 12`) do NOT trigger false positives, while slow
//!      stepwise leaks (`4 -> 4 -> 5 -> 5 -> 6`, even at `0 B` like `Cursor`) monotonically
//!      lift the floor and trigger `Growing` / `SuspectedLeak` with rate estimates (`obj/min`, `B/min`).
//!    - Applies strict sensitivity to `Cursor`, `GC`, `Colormap`, `Font`, `ShmSeg` and adaptive
//!      sensitivity to `Pixmap`, `Picture`, `Window`, and other resource types.
//!    - Excludes `[self]` (`is_self == true`) from automated leak alerts.

use std::collections::{BTreeMap, VecDeque};

use crate::model::{
    AppDetailedSnapshot, AppResourceSummary, LeakStatus, ProcessIdentity, ProcessStatus,
    ResourceBreakdownRow, ResourceKind,
};

/// Sensitivity profile for a resource type in the rolling-floor detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensitivityProfile {
    /// Strict thresholds for leak-prone handles (`Cursor`, `GC`, `Colormap`, `Font`, `ShmSeg`).
    Strict,
    /// Adaptive thresholds for cache-heavy resources (`Pixmap`, `Picture`, `Window`, etc.).
    Adaptive,
}

impl ResourceKind {
    /// Returns the leak-detection sensitivity profile for this resource type.
    #[must_use]
    pub const fn sensitivity_profile(&self) -> SensitivityProfile {
        match self {
            Self::Cursor | Self::Gc | Self::Colormap | Self::Font | Self::ShmSeg => {
                SensitivityProfile::Strict
            }
            Self::Window
            | Self::Pixmap
            | Self::Picture
            | Self::GlyphSet
            | Self::PictFormat
            | Self::Damage
            | Self::Fence
            | Self::SyncCounter
            | Self::PassiveGrab
            | Self::Other(_) => SensitivityProfile::Adaptive,
        }
    }
}

/// Tunable parameters for [`LeakDetector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeakDetectorConfig {
    /// Duration of each rolling-floor subwindow in seconds (default: `10s`).
    pub subwindow_secs: u64,
    /// Maximum number of completed/active subwindows retained per resource kind.
    pub max_subwindows: usize,
    /// Minimum distinct upward floor steps to classify a `Strict` resource as `SuspectedLeak`.
    pub strict_suspected_floor_rises: usize,
    /// Minimum net object increase on the floor for a `Strict` `SuspectedLeak`.
    pub strict_min_object_gain: u64,
    /// Minimum distinct upward floor steps to classify an `Adaptive` resource as `SuspectedLeak`.
    pub adaptive_suspected_floor_rises: usize,
    /// Minimum net object increase on the floor for an `Adaptive` `SuspectedLeak`.
    pub adaptive_min_object_gain: u64,
    /// Minimum net byte increase on the floor for an `Adaptive` `SuspectedLeak` (default: 4 MiB).
    pub adaptive_min_byte_gain: u64,
}

impl Default for LeakDetectorConfig {
    fn default() -> Self {
        Self {
            subwindow_secs: 10,
            max_subwindows: 12,
            strict_suspected_floor_rises: 2,
            strict_min_object_gain: 2,
            adaptive_suspected_floor_rises: 3,
            adaptive_min_object_gain: 8,
            adaptive_min_byte_gain: 4 * 1024 * 1024,
        }
    }
}

/// Lifecycle transition event detected while watching a client across ticks (Scenario D & C).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchLifecycleEvent {
    /// Watched process exited and its X11 client slot disappeared cleanly.
    CleanExit {
        client_id: u32,
        previous_identity: Option<ProcessIdentity>,
        last_objects: u64,
    },
    /// Watched process exited (or PID was reused) while X11 still holds resources in this slot.
    OrphanedLeakDetected {
        client_id: u32,
        previous_identity: Option<ProcessIdentity>,
        retained_objects: u64,
        pid_reused: bool,
    },
    /// Original process exited (or PID reused), yet the X11 slot stays alive under another process
    /// (probable inherited X11 socket FD without `FD_CLOEXEC`).
    InheritedSocketFdSuspected {
        client_id: u32,
        exited_identity: ProcessIdentity,
        current_holder: ProcessIdentity,
    },
}

/// Detailed leak assessment produced for a client on a given tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeakAssessment {
    pub status: LeakStatus,
    pub primary_reason: Option<String>,
    pub explanations: Vec<String>,
    pub lifecycle_events: Vec<WatchLifecycleEvent>,
}

impl LeakAssessment {
    fn ok() -> Self {
        Self {
            status: LeakStatus::Ok,
            primary_reason: None,
            explanations: Vec::new(),
            lifecycle_events: Vec::new(),
        }
    }

    fn raise(&mut self, status: LeakStatus, reason: String) {
        if status > self.status || self.primary_reason.is_none() {
            if status > self.status {
                self.status = status;
                self.primary_reason = Some(reason.clone());
            } else if self.primary_reason.is_none() && status != LeakStatus::Ok {
                self.primary_reason = Some(reason.clone());
            }
        }
        if !self.explanations.contains(&reason) {
            self.explanations.push(reason);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FloorBucket {
    bucket_index: u64,
    first_elapsed_secs: u64,
    last_elapsed_secs: u64,
    min_count: u64,
    min_bytes: u64,
}

#[derive(Debug, Clone, Default)]
struct ResourceFloorSeries {
    buckets: VecDeque<FloorBucket>,
}

impl ResourceFloorSeries {
    fn push(&mut self, elapsed_secs: u64, count: u64, bytes: u64, config: &LeakDetectorConfig) {
        let width = config.subwindow_secs.max(1);
        let bucket_index = elapsed_secs / width;

        if let Some(last) = self.buckets.back_mut() {
            if last.bucket_index == bucket_index {
                last.last_elapsed_secs = elapsed_secs;
                last.min_count = last.min_count.min(count);
                last.min_bytes = last.min_bytes.min(bytes);
                return;
            }
        }

        self.buckets.push_back(FloorBucket {
            bucket_index,
            first_elapsed_secs: elapsed_secs,
            last_elapsed_secs: elapsed_secs,
            min_count: count,
            min_bytes: bytes,
        });

        let max_len = config.max_subwindows.max(4);
        while self.buckets.len() > max_len {
            let _ = self.buckets.pop_front();
        }
    }

    fn evaluate(
        &self,
        kind: &ResourceKind,
        config: &LeakDetectorConfig,
    ) -> Option<(LeakStatus, String)> {
        if self.buckets.len() < 2 {
            return None;
        }

        // Find the longest trailing non-decreasing run of count floors.
        let mut count_start = self.buckets.len() - 1;
        while count_start > 0
            && self.buckets[count_start - 1].min_count <= self.buckets[count_start].min_count
        {
            count_start -= 1;
        }

        let mut count_rises = 0usize;
        let mut last_count_rise_idx = None;
        for idx in (count_start + 1)..self.buckets.len() {
            if self.buckets[idx].min_count > self.buckets[idx - 1].min_count {
                count_rises += 1;
                last_count_rise_idx = Some(idx);
            }
        }
        let first_c = self.buckets[count_start];
        let last_c = self.buckets[self.buckets.len() - 1];
        let count_gain = last_c.min_count.saturating_sub(first_c.min_count);

        // Find the longest trailing non-decreasing run of byte floors.
        let mut byte_start = self.buckets.len() - 1;
        while byte_start > 0
            && self.buckets[byte_start - 1].min_bytes <= self.buckets[byte_start].min_bytes
        {
            byte_start -= 1;
        }

        let mut byte_rises = 0usize;
        let mut last_byte_rise_idx = None;
        for idx in (byte_start + 1)..self.buckets.len() {
            if self.buckets[idx].min_bytes > self.buckets[idx - 1].min_bytes {
                byte_rises += 1;
                last_byte_rise_idx = Some(idx);
            }
        }
        let first_b = self.buckets[byte_start];
        let last_b = self.buckets[self.buckets.len() - 1];
        let byte_gain = last_b.min_bytes.saturating_sub(first_b.min_bytes);

        let last_idx = self.buckets.len() - 1;
        let recent_count_activity = last_count_rise_idx
            .map(|idx| last_idx.saturating_sub(idx) <= 1)
            .unwrap_or(false);
        let recent_byte_activity = last_byte_rise_idx
            .map(|idx| last_idx.saturating_sub(idx) <= 1)
            .unwrap_or(false);

        let span_secs = last_c
            .last_elapsed_secs
            .saturating_sub(first_c.first_elapsed_secs)
            .max(config.subwindow_secs.max(1));

        match kind.sensitivity_profile() {
            SensitivityProfile::Strict => {
                if count_rises >= config.strict_suspected_floor_rises
                    && count_gain >= config.strict_min_object_gain
                {
                    let rate_per_min = rate_per_minute(count_gain, span_secs);
                    let msg = format!(
                        "{kind} rolling floor rose monotonically ({} -> {}, +{count_gain} objects across {count_rises} windows, ~{rate_per_min:.1}/min)",
                        first_c.min_count, last_c.min_count
                    );
                    return Some((LeakStatus::SuspectedLeak, msg));
                }
                if count_rises >= 1 && count_gain >= 1 && recent_count_activity {
                    let rate_per_min = rate_per_minute(count_gain, span_secs);
                    let msg = format!(
                        "{kind} rolling floor is growing ({} -> {}, +{count_gain} objects, ~{rate_per_min:.1}/min)",
                        first_c.min_count, last_c.min_count
                    );
                    return Some((LeakStatus::Growing, msg));
                }
            }
            SensitivityProfile::Adaptive => {
                let count_suspected = count_rises >= config.adaptive_suspected_floor_rises
                    && count_gain >= config.adaptive_min_object_gain;
                let bytes_suspected = byte_rises >= config.adaptive_suspected_floor_rises
                    && byte_gain >= config.adaptive_min_byte_gain;

                if count_suspected || bytes_suspected {
                    let obj_rate = rate_per_minute(count_gain, span_secs);
                    let bytes_rate_kib = rate_per_minute(byte_gain, span_secs) / 1024.0;
                    let msg = format!(
                        "{kind} rolling floor rose steadily (objects {} -> {}, +{count_gain}, ~{obj_rate:.1}/min; bytes +{}, ~{bytes_rate_kib:.1} KiB/min)",
                        first_c.min_count,
                        last_c.min_count,
                        format_bytes_compact(byte_gain),
                    );
                    return Some((LeakStatus::SuspectedLeak, msg));
                }

                let growing_count = count_rises >= 2
                    && count_gain >= (config.adaptive_min_object_gain / 2).max(2)
                    && recent_count_activity;
                let growing_bytes = byte_rises >= 2
                    && byte_gain >= (config.adaptive_min_byte_gain / 2).max(512 * 1024)
                    && recent_byte_activity;

                if growing_count || growing_bytes {
                    let obj_rate = rate_per_minute(count_gain, span_secs);
                    let msg = format!(
                        "{kind} rolling floor is trending upward (objects {} -> {}, +{count_gain}, ~{obj_rate:.1}/min; bytes +{})",
                        first_c.min_count,
                        last_c.min_count,
                        format_bytes_compact(byte_gain),
                    );
                    return Some((LeakStatus::Growing, msg));
                }
            }
        }

        None
    }
}

#[derive(Debug, Clone, Default)]
struct ClientTracker {
    original_identity: Option<ProcessIdentity>,
    last_seen_identity: Option<ProcessIdentity>,
    last_total_objects: u64,
    was_alive: bool,
    series: BTreeMap<ResourceKind, ResourceFloorSeries>,
}

/// Stateful multi-level leak detector tracking rolling floors and process lifecycle transitions.
#[derive(Debug, Clone)]
pub struct LeakDetector {
    config: LeakDetectorConfig,
    trackers: BTreeMap<u32, ClientTracker>,
}

impl Default for LeakDetector {
    fn default() -> Self {
        Self::new(LeakDetectorConfig::default())
    }
}

impl LeakDetector {
    /// Creates a new leak detector with the given configuration.
    #[must_use]
    pub fn new(config: LeakDetectorConfig) -> Self {
        Self {
            config,
            trackers: BTreeMap::new(),
        }
    }

    /// Returns the active detector configuration.
    #[must_use]
    pub const fn config(&self) -> &LeakDetectorConfig {
        &self.config
    }

    /// Evaluates a single client snapshot at `elapsed_secs` (monotonic seconds since monitoring start)
    /// and mutates `detail.summary.leak_status`, `detail.summary.leak_reason`, and `detail.leak_explanations`.
    ///
    /// Pass `is_local_server = true` for local X11/XWayland connections so `RetainedNoPid` slots
    /// with `client_id != 0` are accurately flagged as `OrphanedLeak`.
    pub fn evaluate_client(
        &mut self,
        detail: &mut AppDetailedSnapshot,
        elapsed_secs: u64,
        is_local_server: bool,
    ) -> LeakAssessment {
        let assessment = self.analyze_client(detail, elapsed_secs, is_local_server);
        detail.summary.leak_status = assessment.status;
        detail.summary.leak_reason = assessment.primary_reason.clone();
        detail.leak_explanations = assessment.explanations.clone();
        assessment
    }

    /// Evaluates a client snapshot without modifying it, updating internal rolling-floor history.
    pub fn analyze_client(
        &mut self,
        detail: &AppDetailedSnapshot,
        elapsed_secs: u64,
        is_local_server: bool,
    ) -> LeakAssessment {
        // ADR-008: Never trigger false-positive leak alarms for display-inspector itself.
        if detail.summary.is_self {
            return LeakAssessment::ok();
        }

        let client_id = detail.summary.client_id;
        let tracker = self.trackers.entry(client_id).or_default();
        let mut assessment = LeakAssessment::ok();

        let current_identity = detail.summary.process_identity;
        let is_live_process = matches!(
            detail.summary.process_status,
            ProcessStatus::Running
                | ProcessStatus::Sleeping
                | ProcessStatus::Stopped
                | ProcessStatus::UninterruptibleDiskGpu
        );

        // Record the initial live identity when first observed.
        if tracker.original_identity.is_none() && is_live_process {
            tracker.original_identity = current_identity;
        }

        // --- Scenario C: Inherited X11 socket FD without FD_CLOEXEC ---
        // Case 1: The original observed (pid, starttime_ticks) changed while the X11 client slot
        // remained alive with objects!
        if let (Some(orig), Some(curr)) = (tracker.original_identity, current_identity) {
            if orig != curr && detail.summary.total_objects > 0 {
                let is_pid_reused =
                    orig.pid == curr.pid && orig.starttime_ticks != curr.starttime_ticks;
                if is_pid_reused {
                    // PID was reused by a completely new process while old X11 slot still holds objects!
                    assessment
                        .lifecycle_events
                        .push(WatchLifecycleEvent::OrphanedLeakDetected {
                            client_id,
                            previous_identity: Some(orig),
                            retained_objects: detail.summary.total_objects,
                            pid_reused: true,
                        });
                    assessment.raise(
                        LeakStatus::OrphanedLeak,
                        format!(
                            "Original process PID {} (starttime {}) exited and PID was reused (new starttime {}), while X11 slot 0x{client_id:08x} still holds {} objects ({})",
                            orig.pid,
                            orig.starttime_ticks,
                            curr.starttime_ticks,
                            detail.summary.total_objects,
                            summarize_top_resources(&detail.resources)
                        ),
                    );
                } else {
                    assessment.lifecycle_events.push(
                        WatchLifecycleEvent::InheritedSocketFdSuspected {
                            client_id,
                            exited_identity: orig,
                            current_holder: curr,
                        },
                    );
                    assessment.raise(
                        LeakStatus::SuspectedLeak,
                        format!(
                            "Original PID {} exited, but X11 client slot 0x{client_id:08x} remains open under PID {} holding {} objects (probable inherited X11 socket FD without FD_CLOEXEC)",
                            orig.pid, curr.pid, detail.summary.total_objects
                        ),
                    );
                }
            }
        }

        // Case 2 (Scenario C): Window `_NET_WM_PID` differs from the XRes `LocalClientPID` holder
        // and we have a diagnostic note or evidence that the window owner exited.
        if let Some(holder_pid) = detail.summary.pid {
            for win in &detail.windows {
                if let Some(wm_pid) = win.wm_pid {
                    if wm_pid > 2 && wm_pid != holder_pid && detail.summary.total_objects > 0 {
                        // Only flag if the window's PID no longer exists or is noted in debug_notes.
                        if detail
                            .debug_notes
                            .iter()
                            .any(|n| n.contains("wm_pid_exited"))
                        {
                            assessment.raise(
                                LeakStatus::SuspectedLeak,
                                format!(
                                    "Window owner PID {wm_pid} exited, but X11 slot 0x{client_id:08x} is still held open by PID {holder_pid} (probable inherited socket FD without FD_CLOEXEC)"
                                ),
                            );
                            break;
                        }
                    }
                }
            }
        }

        // --- Scenario A & D: RetainPermanent / RetainTemporary / ExitedOrphaned ---
        let is_non_server_client = client_id != 0;
        let orphaned_by_status = detail.summary.process_status == ProcessStatus::ExitedOrphaned
            || (is_local_server
                && is_non_server_client
                && detail.summary.process_status == ProcessStatus::RetainedNoPid);

        if orphaned_by_status && detail.summary.total_objects > 0 {
            if tracker.was_alive {
                assessment
                    .lifecycle_events
                    .push(WatchLifecycleEvent::OrphanedLeakDetected {
                        client_id,
                        previous_identity: tracker.last_seen_identity,
                        retained_objects: detail.summary.total_objects,
                        pid_reused: false,
                    });
            }
            let retained_list = summarize_top_resources(&detail.resources);
            assessment.raise(
                LeakStatus::OrphanedLeak,
                format!(
                    "Process exited or detached (RetainPermanent/RetainTemporary) while X11 slot 0x{client_id:08x} still retains {} objects: {retained_list}",
                    detail.summary.total_objects
                ),
            );
        }

        // --- Scenario B: Zombie / Uninterruptible (D) / Stopped (T) holding objects ---
        if detail.summary.total_objects > 0 {
            match detail.summary.process_status {
                ProcessStatus::Zombie => {
                    assessment.raise(
                        LeakStatus::SuspectedLeak,
                        format!(
                            "Process is in Zombie (Z) state while X11 slot 0x{client_id:08x} holds {} objects ({}); parent has not reaped process or socket remains open",
                            detail.summary.total_objects,
                            summarize_top_resources(&detail.resources)
                        ),
                    );
                }
                ProcessStatus::UninterruptibleDiskGpu if detail.windows.is_empty() => {
                    assessment.raise(
                        LeakStatus::SuspectedLeak,
                        format!(
                            "Process is stuck in Uninterruptible (D / disk-GPU) state with 0 open windows while holding {} X11 objects ({})",
                            detail.summary.total_objects,
                            summarize_top_resources(&detail.resources)
                        ),
                    );
                }
                ProcessStatus::Stopped if detail.windows.is_empty() => {
                    assessment.raise(
                        LeakStatus::Growing,
                        format!(
                            "Process is Stopped (T) with 0 open windows while holding {} X11 objects",
                            detail.summary.total_objects
                        ),
                    );
                }
                _ => {}
            }
        }

        // --- Real-time Rolling-Floor Detector (per resource kind) ---
        for row in &detail.resources {
            let entry = tracker.series.entry(row.kind.clone()).or_default();
            entry.push(
                elapsed_secs,
                row.count,
                row.bytes.unwrap_or(0),
                &self.config,
            );
            if let Some((status, reason)) = entry.evaluate(&row.kind, &self.config) {
                assessment.raise(status, reason);
            }
        }

        // --- Real-time Rolling-Floor Detector for GPU / DRM / DMA-BUF metrics (task 016) ---
        if let Some(gpu) = &detail.gpu_metrics {
            let gpu_series: [(&str, u64, u64); 4] = [
                (
                    "GPU DMA-BUF FDs",
                    u64::from(gpu.dmabuf_fd_count),
                    gpu.unique_dmabuf_bytes,
                ),
                ("GPU DRM VRAM", 0, gpu.drm_vram_bytes),
                ("GPU DRM GTT", 0, gpu.drm_gtt_bytes),
                ("GPU DRM System", 0, gpu.drm_system_bytes),
            ];
            for (label, count, bytes) in gpu_series {
                if count == 0 && bytes == 0 {
                    continue;
                }
                let kind = ResourceKind::Other(std::sync::Arc::from(label));
                let entry = tracker.series.entry(kind.clone()).or_default();
                entry.push(elapsed_secs, count, bytes, &self.config);
                if let Some((status, reason)) = entry.evaluate(&kind, &self.config) {
                    assessment.raise(status, reason);
                }
            }
        }

        // Update tracker lifecycle memory.
        tracker.was_alive = is_live_process;
        if current_identity.is_some() {
            tracker.last_seen_identity = current_identity;
        }
        tracker.last_total_objects = detail.summary.total_objects;

        assessment
    }

    /// Evaluates a full list of clients and synchronizes summary statuses.
    pub fn evaluate_all(
        &mut self,
        clients: &mut [AppResourceSummary],
        details_by_client: &mut BTreeMap<u32, AppDetailedSnapshot>,
        elapsed_secs: u64,
        is_local_server: bool,
    ) {
        for summary in clients.iter_mut() {
            if let Some(detail) = details_by_client.get_mut(&summary.client_id) {
                let assessment = self.evaluate_client(detail, elapsed_secs, is_local_server);
                summary.leak_status = assessment.status;
                summary.leak_reason = assessment.primary_reason;
            }
        }
    }

    /// Records that a previously watched client disappeared completely from `XRes` (Scenario D: clean exit).
    pub fn record_client_vanished(&mut self, client_id: u32) -> Option<WatchLifecycleEvent> {
        let tracker = self.trackers.remove(&client_id)?;
        Some(WatchLifecycleEvent::CleanExit {
            client_id,
            previous_identity: tracker.last_seen_identity.or(tracker.original_identity),
            last_objects: tracker.last_total_objects,
        })
    }

    /// Clears all accumulated rolling-floor state.
    pub fn reset(&mut self) {
        self.trackers.clear();
    }
}

fn rate_per_minute(delta: u64, span_secs: u64) -> f64 {
    let secs = span_secs.max(1) as f64;
    (delta as f64) * 60.0 / secs
}

fn summarize_top_resources(resources: &[ResourceBreakdownRow]) -> String {
    let mut non_zero: Vec<&ResourceBreakdownRow> =
        resources.iter().filter(|r| r.count > 0).collect();
    non_zero.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.kind.cmp(&b.kind)));
    if non_zero.is_empty() {
        return "none".to_owned();
    }
    non_zero
        .into_iter()
        .take(5)
        .map(|r| match r.bytes {
            Some(bytes) if bytes > 0 => {
                format!("{}={} ({})", r.kind, r.count, format_bytes_compact(bytes))
            }
            _ => format!("{}={}", r.kind, r.count),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Formats a byte count compactly for diagnostic messages (`B`, `KiB`, `MiB`, `GiB`).
#[must_use]
pub fn format_bytes_compact(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContainerKind, PidSource, WindowInfo};

    fn make_detail(
        client_id: u32,
        pid: Option<u32>,
        starttime: u64,
        status: ProcessStatus,
        is_self: bool,
        resources: Vec<(ResourceKind, u64, Option<u64>)>,
    ) -> AppDetailedSnapshot {
        let total_objects: u64 = resources.iter().map(|(_, c, _)| *c).sum();
        let pixmap_bytes: u64 = resources
            .iter()
            .filter(|(k, _, _)| *k == ResourceKind::Pixmap)
            .filter_map(|(_, _, b)| *b)
            .sum();
        let other_bytes: u64 = resources
            .iter()
            .filter(|(k, _, _)| *k != ResourceKind::Pixmap)
            .filter_map(|(_, _, b)| *b)
            .sum();

        AppDetailedSnapshot {
            summary: AppResourceSummary {
                app_name: "test-app".to_owned(),
                is_self,
                container: ContainerKind::Native,
                protocol: crate::gpu_wayland::ClientProtocol::X11,
                client_id,
                client_mask: 0x001f_ffff,
                pid,
                process_identity: pid.map(|p| ProcessIdentity {
                    pid: p,
                    starttime_ticks: starttime,
                }),
                process_status: status,
                total_objects,
                pixmap_bytes,
                other_resource_bytes: other_bytes,
                total_estimated_bytes: pixmap_bytes + other_bytes,
                leak_status: LeakStatus::Ok,
                leak_reason: None,
            },
            timestamp: "2026-12-26 20:00:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("user".to_owned()),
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
    fn rolling_floor_catches_stepwise_cursor_leak_with_zero_bytes() {
        let mut detector = LeakDetector::default();
        // Stepwise leak: 4 -> 4 -> 5 -> 5 -> 6 across 10s subwindows, bytes == 0!
        let schedule = [
            (0, 4),
            (5, 4),
            (10, 4),
            (15, 4),
            (20, 5),
            (25, 5),
            (30, 5),
            (35, 5),
            (40, 6),
            (45, 6),
        ];

        let mut last_status = LeakStatus::Ok;
        let mut last_reason = None;
        for (sec, cursors) in schedule {
            let mut snap = make_detail(
                0x0240_0000,
                Some(1000),
                500,
                ProcessStatus::Running,
                false,
                vec![(ResourceKind::Cursor, cursors, Some(0))],
            );
            let res = detector.evaluate_client(&mut snap, sec, true);
            last_status = res.status;
            last_reason = res.primary_reason;
        }

        assert_eq!(last_status, LeakStatus::SuspectedLeak);
        assert!(last_reason
            .as_deref()
            .unwrap_or_default()
            .contains("Cursor"));
    }

    #[test]
    fn rolling_floor_catches_continuous_cursor_leak() {
        let mut detector = LeakDetector::default();
        let mut last = LeakStatus::Ok;
        for sec in 0..=25 {
            let mut snap = make_detail(
                0x0240_0000,
                Some(1000),
                500,
                ProcessStatus::Running,
                false,
                vec![(ResourceKind::Cursor, 2 + sec, Some(0))],
            );
            last = detector.evaluate_client(&mut snap, sec, true).status;
        }
        assert_eq!(last, LeakStatus::SuspectedLeak);
    }

    #[test]
    fn rolling_floor_ignores_sawtooth_pixmap_cache_fluctuations() {
        let mut detector = LeakDetector::default();
        // Sawtooth render cache oscillating between 12 and 24 pixmaps (and 4..16 MiB)
        // across 60 seconds: rolling floor remains stable at 12!
        let pattern = [12, 16, 20, 24, 20, 16, 12];
        for sec in 0..60 {
            let count = pattern[(sec as usize) % pattern.len()];
            let bytes = count * 512 * 1024;
            let mut snap = make_detail(
                0x0280_0000,
                Some(2000),
                777,
                ProcessStatus::Running,
                false,
                vec![(ResourceKind::Pixmap, count, Some(bytes))],
            );
            let res = detector.evaluate_client(&mut snap, sec, true);
            assert_eq!(
                res.status,
                LeakStatus::Ok,
                "false positive at t={sec}s: {:?}",
                res.explanations
            );
        }
    }

    #[test]
    fn detects_orphaned_leak_after_process_exit_and_clean_exit() {
        let mut detector = LeakDetector::default();

        // Tick 0: alive
        let mut alive = make_detail(
            0x0300_0000,
            Some(3000),
            900,
            ProcessStatus::Running,
            false,
            vec![(ResourceKind::Cursor, 10, Some(0))],
        );
        assert_eq!(
            detector.evaluate_client(&mut alive, 0, true).status,
            LeakStatus::Ok
        );

        // Tick 1: process exited (RetainPermanent -> RetainedNoPid) while 10 cursors remain!
        let mut orphaned = make_detail(
            0x0300_0000,
            None,
            0,
            ProcessStatus::RetainedNoPid,
            false,
            vec![(ResourceKind::Cursor, 10, Some(0))],
        );
        let res = detector.evaluate_client(&mut orphaned, 1, true);
        assert_eq!(res.status, LeakStatus::OrphanedLeak);
        assert!(res.lifecycle_events.iter().any(|e| matches!(
            e,
            WatchLifecycleEvent::OrphanedLeakDetected {
                retained_objects: 10,
                ..
            }
        )));

        // Clean exit on another client:
        let mut clean = make_detail(
            0x0320_0000,
            Some(3001),
            901,
            ProcessStatus::Running,
            false,
            vec![(ResourceKind::Window, 2, Some(0))],
        );
        detector.evaluate_client(&mut clean, 0, true);
        let vanished = detector.record_client_vanished(0x0320_0000).unwrap();
        assert!(matches!(
            vanished,
            WatchLifecycleEvent::CleanExit {
                client_id: 0x0320_0000,
                last_objects: 2,
                ..
            }
        ));
    }

    #[test]
    fn detects_zombie_inherited_fd_and_pid_reuse_scenarios() {
        let mut detector = LeakDetector::default();

        // Scenario B: Zombie holding objects
        let mut zombie = make_detail(
            0x0400_0000,
            Some(4000),
            100,
            ProcessStatus::Zombie,
            false,
            vec![(ResourceKind::Pixmap, 3, Some(4096))],
        );
        let z_res = detector.evaluate_client(&mut zombie, 0, true);
        assert_eq!(z_res.status, LeakStatus::SuspectedLeak);
        assert!(z_res
            .primary_reason
            .as_deref()
            .unwrap_or("")
            .contains("Zombie"));

        // Scenario C: Original PID exits, child PID inherits socket FD without FD_CLOEXEC
        let mut parent = make_detail(
            0x0420_0000,
            Some(4100),
            200,
            ProcessStatus::Running,
            false,
            vec![(ResourceKind::Cursor, 5, Some(0))],
        );
        detector.evaluate_client(&mut parent, 0, true);

        let mut child = make_detail(
            0x0420_0000,
            Some(4101),
            205,
            ProcessStatus::Sleeping,
            false,
            vec![(ResourceKind::Cursor, 5, Some(0))],
        );
        let c_res = detector.evaluate_client(&mut child, 1, true);
        assert_eq!(c_res.status, LeakStatus::SuspectedLeak);
        assert!(c_res
            .primary_reason
            .as_deref()
            .unwrap_or("")
            .contains("FD_CLOEXEC"));

        // PID reuse protection: same PID, different starttime_ticks
        let mut first = make_detail(
            0x0440_0000,
            Some(4200),
            300,
            ProcessStatus::Running,
            false,
            vec![(ResourceKind::Cursor, 7, Some(0))],
        );
        detector.evaluate_client(&mut first, 0, true);

        let mut reused = make_detail(
            0x0440_0000,
            Some(4200),
            999,
            ProcessStatus::Running,
            false,
            vec![(ResourceKind::Cursor, 7, Some(0))],
        );
        let r_res = detector.evaluate_client(&mut reused, 1, true);
        assert_eq!(r_res.status, LeakStatus::OrphanedLeak);
        assert!(r_res.lifecycle_events.iter().any(|e| matches!(
            e,
            WatchLifecycleEvent::OrphanedLeakDetected {
                pid_reused: true,
                ..
            }
        )));
    }

    #[test]
    fn self_client_is_always_excluded_from_leak_alerts() {
        let mut detector = LeakDetector::default();
        for sec in 0..35 {
            let mut snap = make_detail(
                0x0500_0000,
                Some(std::process::id()),
                1234,
                ProcessStatus::Running,
                true,
                vec![(ResourceKind::Cursor, 1 + sec, Some(0))],
            );
            snap.windows.push(WindowInfo {
                xid: 0x0500_0001,
                title: Some("display-inspector".to_owned()),
                wm_class: None,
                wm_pid: Some(std::process::id()),
                wm_client_machine: None,
            });
            let res = detector.evaluate_client(&mut snap, sec, true);
            assert_eq!(res.status, LeakStatus::Ok);
            assert!(res.primary_reason.is_none());
        }
    }
}
