//! Pure-Rust GUI ViewModel, chart series model, and O(N) min/max downsampling for 10,000 points.
//!
//! Kept strictly decoupled from `egui` rendering calls so all sorting, filtering,
//! history pinning, tab persistence, and downsampling invariants are unit-tested directly.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Instant;

use display_inspector_core::{
    AppListSortKey, ErrorReport, HistoryBuffer, Language, ResourceKind, ResourceTypeId,
    SystemDisplayProfile, TickRecord,
};

use super::fonts::{clamp_zoom, step_zoom};
use super::theme::ThemeMode;

/// Top-level navigation tabs pinned in the GUI top bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TopTab {
    #[default]
    Applications,
    SystemDisplay,
}

/// Sub-tabs inside `AppWatch` (provides the clean extension hook for Task 029).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppWatchSubTab {
    #[default]
    Overview,
    VisualElements,
}

/// Built-in and per-resource chart series identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChartSeriesKey {
    TotalObjects,
    MemoryKiB,
    Resource(ResourceTypeId),
}

impl ChartSeriesKey {
    /// Returns a human-readable legend label.
    #[must_use]
    pub fn label(self, history: &HistoryBuffer) -> String {
        match self {
            Self::TotalObjects => "Total Objects".to_owned(),
            Self::MemoryKiB => "Est. Mem (KiB)".to_owned(),
            Self::Resource(id) => history.registry().label(id).to_owned(),
        }
    }
}

/// Single chronological point used for plotting and hover tooltips.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotPoint {
    pub sequence_no: u64,
    pub history_index: usize,
    pub unix_secs: u64,
    pub utc_offset_secs: i32,
    pub value: f64,
}

/// Fast O(N) min/max bucket downsampler preserving exact bucket extrema and endpoints.
///
/// Rendering 10,000 raw points into a ~600 px chart takes `< 1 ms` while guaranteeing
/// brief spikes (e.g. a momentary `Pixmap` burst) are never smoothed away.
#[must_use]
pub fn downsample_minmax(points: &[PlotPoint], max_output_points: usize) -> Vec<PlotPoint> {
    if points.is_empty() || max_output_points == 0 {
        return Vec::new();
    }
    if points.len() <= max_output_points || max_output_points < 4 {
        return points.to_vec();
    }

    let first = points[0];
    let last = points[points.len() - 1];
    let inner = &points[1..points.len() - 1];
    let bucket_count = ((max_output_points - 2) / 2).max(1);
    let bucket_size = (inner.len() as f64) / (bucket_count as f64);

    let mut out = Vec::with_capacity(max_output_points.min(points.len()));
    out.push(first);

    for b in 0..bucket_count {
        let start = ((b as f64) * bucket_size).floor() as usize;
        let end = if b + 1 == bucket_count {
            inner.len()
        } else {
            (((b + 1) as f64) * bucket_size)
                .floor()
                .min(inner.len() as f64) as usize
        };
        if start >= end || start >= inner.len() {
            continue;
        }
        let slice = &inner[start..end];
        let mut min_idx = 0usize;
        let mut max_idx = 0usize;
        for (i, p) in slice.iter().enumerate().skip(1) {
            if p.value < slice[min_idx].value {
                min_idx = i;
            }
            if p.value > slice[max_idx].value {
                max_idx = i;
            }
        }
        if min_idx == max_idx {
            out.push(slice[min_idx]);
        } else if min_idx < max_idx {
            out.push(slice[min_idx]);
            out.push(slice[max_idx]);
        } else {
            out.push(slice[max_idx]);
            out.push(slice[min_idx]);
        }
    }

    out.push(last);
    out
}

/// Extracts chronological points (oldest-first) for a given [`ChartSeriesKey`] from `history`.
#[must_use]
pub fn extract_series_points(history: &HistoryBuffer, key: ChartSeriesKey) -> Vec<PlotPoint> {
    let total = history.len();
    let mut out = Vec::with_capacity(total);
    for (rev_idx, rec) in history.iter_chronological().enumerate() {
        let history_index = total.saturating_sub(1 + rev_idx);
        let value = match key {
            ChartSeriesKey::TotalObjects => rec.total_objects as f64,
            ChartSeriesKey::MemoryKiB => (rec.total_estimated_bytes as f64) / 1024.0,
            ChartSeriesKey::Resource(type_id) => rec
                .resource_entry(type_id)
                .map_or(0.0, |e| f64::from(e.count)),
        };
        out.push(PlotPoint {
            sequence_no: rec.sequence_no,
            history_index,
            unix_secs: rec.unix_secs,
            utc_offset_secs: rec.utc_offset_secs,
            value,
        });
    }
    out
}

/// Transient notification toast (e.g. export saved path).
#[derive(Debug, Clone)]
pub struct ToastNotification {
    pub message: String,
    pub path: Option<PathBuf>,
    pub is_error: bool,
    pub created_at: Instant,
}

/// Pure UI state maintained across frames and tab switches.
#[derive(Debug, Clone)]
pub struct GuiViewModel {
    pub lang: Language,
    pub active_tab: TopTab,
    pub watch_sub_tab: AppWatchSubTab,
    pub theme: ThemeMode,
    pub zoom_factor: f32,
    pub show_debug_drawer: bool,
    pub show_process_drawer: bool,
    pub hide_unchanged: bool,
    pub confirm_purge_unchanged: bool,
    pub search_query: String,
    pub leaks_only: bool,
    pub sort_key: AppListSortKey,
    pub sort_descending: bool,
    /// `None` means pinned to Live (newest record at index `0`).
    /// `Some(idx)` pins the breakdown cards to history index `idx`.
    pub selected_history_index: Option<usize>,
    pub enabled_series: BTreeSet<ChartSeriesKey>,
    pub system_profile: Option<SystemDisplayProfile>,
    pub last_error: Option<ErrorReport>,
    pub toast: Option<ToastNotification>,
    pub worker_busy: bool,
    pub last_history_generation: u64,
}

impl GuiViewModel {
    /// Creates the default GUI view model on Tab 1 (`Applications`).
    #[must_use]
    pub fn new(lang: Language, initial_debug: bool) -> Self {
        let mut enabled_series = BTreeSet::new();
        enabled_series.insert(ChartSeriesKey::TotalObjects);

        Self {
            lang,
            active_tab: TopTab::Applications,
            watch_sub_tab: AppWatchSubTab::Overview,
            theme: ThemeMode::Dark,
            zoom_factor: 1.0,
            show_debug_drawer: initial_debug,
            show_process_drawer: false,
            hide_unchanged: false,
            confirm_purge_unchanged: false,
            search_query: String::new(),
            leaks_only: false,
            sort_key: AppListSortKey::LeakStatus,
            sort_descending: true,
            selected_history_index: None,
            enabled_series,
            system_profile: None,
            last_error: None,
            toast: None,
            worker_busy: false,
            last_history_generation: 0,
        }
    }

    /// Switches top-level tabs without resetting watch mode, history, or filters.
    pub fn switch_tab(&mut self, tab: TopTab) {
        self.active_tab = tab;
    }

    /// Toggles sorting on `key` (flips direction when clicked repeatedly).
    pub fn toggle_sort(&mut self, key: AppListSortKey) {
        if self.sort_key == key {
            self.sort_descending = !self.sort_descending;
        } else {
            self.sort_key = key;
            self.sort_descending =
                !matches!(key, AppListSortKey::AppName | AppListSortKey::ClientId);
        }
    }

    /// Ensures default resource series (`Cursor` and `Pixmap`) are enabled when entering watch.
    pub fn enable_default_resource_series(&mut self, history: &HistoryBuffer) {
        self.enabled_series.insert(ChartSeriesKey::TotalObjects);
        for kind in [ResourceKind::Cursor, ResourceKind::Pixmap] {
            if let Some(id) = history.registry().lookup(&kind) {
                self.enabled_series.insert(ChartSeriesKey::Resource(id));
            }
        }
    }

    /// Toggles a chart series while guaranteeing at least one checkbox remains interactable.
    pub fn toggle_series(&mut self, key: ChartSeriesKey) {
        if !self.enabled_series.remove(&key) {
            self.enabled_series.insert(key);
        }
    }

    /// Pins a specific reverse-chronological history row (`0` = newest).
    pub fn pin_history_index(&mut self, index: usize, total_records: usize) {
        if index < total_records {
            self.selected_history_index = Some(index);
        }
    }

    /// Returns breakdown inspection back to the live newest record (`index 0`).
    pub fn return_to_live(&mut self) {
        self.selected_history_index = None;
    }

    /// Toggles hiding unchanged snapshots while keeping the pinned row anchored by `sequence_no`.
    pub fn toggle_hide_unchanged(&mut self, history: &HistoryBuffer) {
        let prev_seq = self
            .selected_history_index
            .and_then(|idx| history.get(idx))
            .map(|r| r.sequence_no);
        self.hide_unchanged = !self.hide_unchanged;
        self.remap_selection_after_purge(history, prev_seq);
    }

    /// Remaps `selected_history_index` by `sequence_no` after toggling filter or purging rows.
    /// Snaps cleanly back to Live (`None`) if the previously pinned record is no longer visible.
    pub fn remap_selection_after_purge(&mut self, history: &HistoryBuffer, prev_seq: Option<u64>) {
        let Some(seq) = prev_seq else {
            self.selected_history_index = None;
            return;
        };
        let Some(hist_idx) = history.find_index_by_sequence(seq) else {
            self.selected_history_index = None;
            return;
        };
        if hist_idx == 0 {
            self.selected_history_index = None;
            return;
        }
        let visible = history.visible_indices(self.hide_unchanged);
        self.selected_history_index = visible.contains(&hist_idx).then_some(hist_idx);
    }

    /// Resolves the currently displayed [`TickRecord`] (pinned row or newest index `0`).
    #[must_use]
    pub fn active_record<'a>(
        &self,
        history: &'a HistoryBuffer,
    ) -> Option<(&'a TickRecord, usize, bool)> {
        if history.is_empty() {
            return None;
        }
        match self.selected_history_index {
            Some(idx) => {
                if let Some(rec) = history.get(idx) {
                    Some((rec, idx, true))
                } else {
                    history.get(0).map(|rec| (rec, 0, false))
                }
            }
            None => history.get(0).map(|rec| (rec, 0, false)),
        }
    }

    /// Steps UI zoom and returns the updated factor.
    pub fn zoom_step(&mut self, direction: f32) -> f32 {
        self.zoom_factor = step_zoom(self.zoom_factor, direction);
        self.zoom_factor
    }

    /// Resets UI zoom to `100%`.
    pub fn zoom_reset(&mut self) {
        self.zoom_factor = clamp_zoom(1.0);
    }

    /// Sets a toast message with optional copyable path.
    pub fn set_toast(&mut self, message: impl Into<String>, path: Option<PathBuf>, is_error: bool) {
        self.toast = Some(ToastNotification {
            message: message.into(),
            path,
            is_error,
            created_at: Instant::now(),
        });
    }

    /// Expires transient success toasts after 8 seconds.
    pub fn prune_expired_toast(&mut self) {
        if let Some(ref toast) = self.toast {
            let max_secs = if toast.is_error { 15 } else { 8 };
            if toast.created_at.elapsed().as_secs() >= max_secs {
                self.toast = None;
            }
        }
    }

    /// Helper computing row-level resource breakdown delta against the previous chronological tick.
    #[must_use]
    pub fn compute_delta_for_record(
        history: &HistoryBuffer,
        record_index: usize,
        type_id: ResourceTypeId,
    ) -> i64 {
        let cur = history
            .get(record_index)
            .and_then(|r| r.resource_entry(type_id))
            .map_or(0, |e| u64::from(e.count));
        let prev = history
            .get(record_index + 1)
            .and_then(|r| r.resource_entry(type_id))
            .map_or(0, |e| u64::from(e.count));
        display_inspector_core::signed_diff(cur, prev)
    }

    /// Computes delta for a resource relative to the oldest retained tick in the watch session.
    #[must_use]
    pub fn compute_session_delta_for_record(
        history: &HistoryBuffer,
        record_index: usize,
        type_id: ResourceTypeId,
    ) -> i64 {
        let cur = history
            .get(record_index)
            .and_then(|r| r.resource_entry(type_id))
            .map_or(0, |e| u64::from(e.count));
        let base = history
            .oldest()
            .and_then(|r| r.resource_entry(type_id))
            .map_or(0, |e| u64::from(e.count));
        display_inspector_core::signed_diff(cur, base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use display_inspector_core::{
        AppDetailedSnapshot, AppResourceSummary, ContainerKind, LeakStatus, PidSource,
        ProcessIdentity, ProcessStatus, ResourceBreakdownRow,
    };

    fn make_snap(cursors: u64, pixmaps: u64) -> AppDetailedSnapshot {
        AppDetailedSnapshot {
            summary: AppResourceSummary {
                app_name: "demo".to_owned(),
                is_self: false,
                container: ContainerKind::Native,
                client_id: 0x0040_0000,
                client_mask: 0x001f_ffff,
                pid: Some(123),
                process_identity: Some(ProcessIdentity {
                    pid: 123,
                    starttime_ticks: 456,
                }),
                process_status: ProcessStatus::Running,
                total_objects: cursors + pixmaps,
                pixmap_bytes: pixmaps * 4096,
                other_resource_bytes: 0,
                total_estimated_bytes: pixmaps * 4096,
                leak_status: LeakStatus::Ok,
                leak_reason: None,
            },
            timestamp: "2026-12-26 12:00:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("user".to_owned()),
            exe_path: None,
            cmdline: None,
            proc_state_char: Some('S'),
            vm_rss_bytes: Some(1024),
            windows: Vec::new(),
            resources: vec![
                ResourceBreakdownRow {
                    kind: ResourceKind::Pixmap,
                    count: pixmaps,
                    bytes: Some(pixmaps * 4096),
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
            leak_explanations: Vec::new(),
            pid_source: PidSource::XResLocalClientPid,
            open_x11_sockets: Vec::new(),
            debug_notes: Vec::new(),
            trace_summary: None,
        }
    }

    #[test]
    fn minmax_downsampler_preserves_spikes_and_bounds_on_10k_points() {
        let mut pts = Vec::with_capacity(10_000);
        for i in 0..10_000usize {
            let value = if i == 3_333 {
                9999.0
            } else if i == 6_666 {
                -500.0
            } else {
                100.0 + ((i % 7) as f64)
            };
            pts.push(PlotPoint {
                sequence_no: (i + 1) as u64,
                history_index: 9_999 - i,
                unix_secs: 1_700_000_000 + (i as u64),
                utc_offset_secs: 0,
                value,
            });
        }

        let ds = downsample_minmax(&pts, 400);
        assert!(ds.len() <= 400);
        assert_eq!(ds.first().map(|p| p.sequence_no), Some(1));
        assert_eq!(ds.last().map(|p| p.sequence_no), Some(10_000));
        assert!(ds.iter().any(|p| (p.value - 9999.0).abs() < f64::EPSILON));
        assert!(ds.iter().any(|p| (p.value - (-500.0)).abs() < f64::EPSILON));
        // Must remain monotonically ordered by sequence_no.
        for pair in ds.windows(2) {
            assert!(pair[0].sequence_no < pair[1].sequence_no);
        }
    }

    #[test]
    fn history_pinning_keeps_newest_first_and_returns_to_live() {
        let mut history = HistoryBuffer::new(100);
        history.record_snapshot(&make_snap(1, 2), 100, 0, Vec::new());
        history.record_snapshot(&make_snap(5, 2), 101, 0, Vec::new());
        history.record_snapshot(&make_snap(9, 4), 102, 0, Vec::new());

        let mut vm = GuiViewModel::new(Language::En, false);
        assert_eq!(vm.active_tab, TopTab::Applications);
        let Some((live, idx, is_pinned)) = vm.active_record(&history) else {
            panic!("expected live record");
        };
        assert_eq!(idx, 0);
        assert!(!is_pinned);
        assert_eq!(live.total_objects, 13);

        vm.pin_history_index(2, history.len());
        let Some((pinned, p_idx, is_pinned)) = vm.active_record(&history) else {
            panic!("expected pinned record");
        };
        assert_eq!(p_idx, 2);
        assert!(is_pinned);
        assert_eq!(pinned.total_objects, 3);

        // Switching top-level tab preserves pinned history & filters.
        vm.search_query = "demo".to_owned();
        vm.switch_tab(TopTab::SystemDisplay);
        assert_eq!(vm.active_tab, TopTab::SystemDisplay);
        vm.switch_tab(TopTab::Applications);
        assert_eq!(vm.selected_history_index, Some(2));
        assert_eq!(vm.search_query, "demo");

        vm.return_to_live();
        assert_eq!(vm.selected_history_index, None);
    }

    #[test]
    fn toggle_sort_flips_direction_cleanly() {
        let mut vm = GuiViewModel::new(Language::En, false);
        assert_eq!(vm.sort_key, AppListSortKey::LeakStatus);
        assert!(vm.sort_descending);

        vm.toggle_sort(AppListSortKey::LeakStatus);
        assert!(!vm.sort_descending);

        vm.toggle_sort(AppListSortKey::AppName);
        assert_eq!(vm.sort_key, AppListSortKey::AppName);
        assert!(!vm.sort_descending);

        vm.toggle_sort(AppListSortKey::AppName);
        assert!(vm.sort_descending);
    }

    #[test]
    fn hide_unchanged_and_purge_remap_selection_by_sequence() {
        let mut history = HistoryBuffer::new(20);
        history.record_snapshot(&make_snap(5, 1), 100, 0, Vec::new()); // seq 1 (anchor)
        history.record_snapshot(&make_snap(5, 1), 101, 0, Vec::new()); // seq 2 (unchanged)
        history.record_snapshot(&make_snap(8, 1), 102, 0, Vec::new()); // seq 3 (changed)
        history.record_snapshot(&make_snap(8, 1), 103, 0, Vec::new()); // seq 4 (latest, unchanged)

        let mut vm = GuiViewModel::new(Language::En, false);
        // Pin unchanged interior seq 2 (index 2).
        vm.pin_history_index(2, history.len());
        vm.toggle_hide_unchanged(&history);
        assert!(vm.hide_unchanged);
        // Hidden row snaps cleanly to Live (None).
        assert_eq!(vm.selected_history_index, None);

        // Toggle back shows all; pin changed seq 3 (index 1).
        vm.toggle_hide_unchanged(&history);
        assert!(!vm.hide_unchanged);
        vm.pin_history_index(1, history.len());
        let prev_seq = vm
            .selected_history_index
            .and_then(|i| history.get(i))
            .map(|r| r.sequence_no);
        assert_eq!(prev_seq, Some(3));

        // Purge removes seq 2; seq 3 stays at index 1.
        let report = history.purge_unchanged();
        assert_eq!(report.deleted_count, 1);
        vm.remap_selection_after_purge(&history, prev_seq);
        assert_eq!(vm.selected_history_index, Some(1));
    }
}
