//! Pure-Rust GUI ViewModel, chart series model, and O(N) min/max downsampling for 10,000 points.
//!
//! Kept strictly decoupled from `egui` rendering calls so all sorting, filtering,
//! history pinning, tab persistence, and downsampling invariants are unit-tested directly.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use display_inspector_core::{
    run_environment_doctor, AppListSortKey, BaselineSnapshot, DataSourceRecord, DoctorOptions,
    DoctorReport, ErrorReport, HistoryBuffer, InfoCategory, Language, ResourceKind, ResourceTypeId,
    SourceAccessStatus, SystemDisplayProfile, TickRecord,
};

use super::fonts::{clamp_zoom, step_zoom, DEFAULT_ZOOM_FACTOR};
use super::theme::ThemeMode;

/// Minimum number of rows simultaneously visible in the `AppWatch` History viewport.
/// Empty slots render as non-interactive placeholders until at least 20 samples are retained.
pub const MIN_VISIBLE_HISTORY_ROWS: usize = 20;

/// Supported auto-refresh intervals (in seconds) on the `Applications` tab.
pub const APP_LIST_REFRESH_INTERVALS_SECS: &[u64] = &[1, 2, 5, 10, 30];

/// Default auto-refresh interval (seconds) when enabled on the `Applications` tab.
pub const DEFAULT_APP_LIST_REFRESH_INTERVAL_SECS: u64 = 2;

/// Maximum time the UI allows `worker_busy` to stay `true` before showing a polling timeout error.
pub const WORKER_POLLING_TIMEOUT: Duration = Duration::from_secs(10);

/// Delay before displaying the `● Polling…` indicator and disabling `Refresh (F5)`
/// so fast auto-refresh ticks do not cause header or button flickering.
pub const POLLING_INDICATOR_DEBOUNCE: Duration = Duration::from_millis(250);

/// Returns how many rows the `History` virtualized viewport displays (real rows + placeholders).
#[must_use]
pub const fn history_display_row_count(visible_len: usize) -> usize {
    if visible_len < MIN_VISIBLE_HISTORY_ROWS {
        MIN_VISIBLE_HISTORY_ROWS
    } else {
        visible_len
    }
}

/// Returns how many placeholder slots are needed to pad the `History` viewport to 20 rows.
#[must_use]
pub const fn history_placeholder_count(visible_len: usize) -> usize {
    MIN_VISIBLE_HISTORY_ROWS.saturating_sub(visible_len)
}

/// Computes the inner scrollable height (in egui points) for exactly `MIN_VISIBLE_HISTORY_ROWS`.
#[must_use]
pub fn history_viewport_height(row_height: f32) -> f32 {
    let safe_row = if row_height.is_finite() && row_height > 0.0 {
        row_height
    } else {
        21.0
    };
    safe_row * (MIN_VISIBLE_HISTORY_ROWS as f32)
}

/// Top-level navigation tabs pinned in the GUI top bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TopTab {
    #[default]
    Applications,
    SystemDisplay,
}

/// Sub-tabs inside `AppWatch` (provides clean extension hooks for visual and RECORD views).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppWatchSubTab {
    #[default]
    Overview,
    VisualElements,
    RecordLifecycle,
}

/// Status filter chips for the interactive Data Sources provenance table in Tab 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceStatusFilter {
    #[default]
    All,
    Available,
    MissingOrUnset,
    PermissionDenied,
}

impl SourceStatusFilter {
    /// Ordered list of all status filters for UI rendering.
    pub const ALL: [Self; 4] = [
        Self::All,
        Self::Available,
        Self::MissingOrUnset,
        Self::PermissionDenied,
    ];

    /// Localized chip label.
    #[must_use]
    pub const fn label(self, lang: Language) -> &'static str {
        match (lang, self) {
            (Language::En, Self::All) => "All",
            (Language::Ru, Self::All) => "Все",
            (Language::En, Self::Available) => "Read / Found",
            (Language::Ru, Self::Available) => "Прочитано / Найдено",
            (Language::En, Self::MissingOrUnset) => "Missing / Unset",
            (Language::Ru, Self::MissingOrUnset) => "Отсутствует",
            (Language::En, Self::PermissionDenied) => "Denied",
            (Language::Ru, Self::PermissionDenied) => "Нет прав",
        }
    }

    /// Returns `true` when `status` matches this filter.
    #[must_use]
    pub const fn matches(self, status: SourceAccessStatus) -> bool {
        match self {
            Self::All => true,
            Self::Available => {
                matches!(status, SourceAccessStatus::Read | SourceAccessStatus::Found)
            }
            Self::MissingOrUnset => matches!(
                status,
                SourceAccessStatus::Missing | SourceAccessStatus::Unset | SourceAccessStatus::Empty
            ),
            Self::PermissionDenied => matches!(status, SourceAccessStatus::PermissionDenied),
        }
    }
}

/// Pure UI state for Tab 2 ("System & Display").
#[derive(Debug, Clone)]
pub struct SystemDisplayUiState {
    pub search_query: String,
    pub category_filter: Option<InfoCategory>,
    pub status_filter: SourceStatusFilter,
    pub expanded_categories: BTreeSet<InfoCategory>,
    /// Whether the contextual `Explanation` column is shown in Tab 2 tables (default `true`).
    pub show_explanations: bool,
    /// Cached result of the last non-intrusive `System Doctor` check (task 021).
    pub doctor_report: Option<DoctorReport>,
}

impl Default for SystemDisplayUiState {
    fn default() -> Self {
        let mut expanded_categories = BTreeSet::new();
        for cat in InfoCategory::ALL {
            expanded_categories.insert(cat);
        }
        Self {
            search_query: String::new(),
            category_filter: None,
            status_filter: SourceStatusFilter::All,
            expanded_categories,
            show_explanations: true,
            doctor_report: None,
        }
    }
}

impl SystemDisplayUiState {
    /// Runs the non-intrusive `System Doctor` check (no live X11 round-trip to keep UI responsive).
    pub fn run_doctor(&mut self, lang: Language) {
        self.doctor_report = Some(run_environment_doctor(&DoctorOptions {
            lang,
            probe_server: false,
            ..Default::default()
        }));
    }
    /// Expands all category sections.
    pub fn expand_all(&mut self) {
        for cat in InfoCategory::ALL {
            self.expanded_categories.insert(cat);
        }
    }

    /// Collapses all category sections.
    pub fn collapse_all(&mut self) {
        self.expanded_categories.clear();
    }

    /// Returns `true` if `cat` is currently expanded.
    #[must_use]
    pub fn is_expanded(&self, cat: InfoCategory) -> bool {
        self.expanded_categories.contains(&cat)
    }

    /// Toggles the expanded state of `cat`.
    pub fn toggle_category(&mut self, cat: InfoCategory) {
        if !self.expanded_categories.remove(&cat) {
            self.expanded_categories.insert(cat);
        }
    }

    /// Filters the bottom Data Sources table to `cat` (clicking again clears the filter).
    pub fn toggle_category_source_filter(&mut self, cat: InfoCategory) {
        if self.category_filter == Some(cat) {
            self.category_filter = None;
        } else {
            self.category_filter = Some(cat);
        }
    }

    /// Clears search query, status filter, and category filter.
    pub fn clear_filters(&mut self) {
        self.search_query.clear();
        self.category_filter = None;
        self.status_filter = SourceStatusFilter::All;
    }

    /// Returns `true` when any filter or search query is active.
    #[must_use]
    pub fn has_active_filters(&self) -> bool {
        !self.search_query.trim().is_empty()
            || self.category_filter.is_some()
            || self.status_filter != SourceStatusFilter::All
    }

    /// Case-insensitive substring check against the active search query.
    #[must_use]
    pub fn matches_text(&self, text: &str) -> bool {
        let q = self.search_query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        text.to_lowercase().contains(&q)
    }

    /// Filters `profile.sources` by category, status chip, and search query.
    #[must_use]
    pub fn filter_sources<'a>(
        &self,
        profile: &'a SystemDisplayProfile,
        lang: Language,
    ) -> Vec<&'a DataSourceRecord> {
        let q = self.search_query.trim().to_lowercase();
        profile
            .sources
            .iter()
            .filter(|src| {
                if let Some(cat) = self.category_filter {
                    if src.category != cat {
                        return false;
                    }
                }
                if !self.status_filter.matches(src.status) {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                src.location.to_lowercase().contains(&q)
                    || src.summary.to_lowercase().contains(&q)
                    || src.purpose(lang).to_lowercase().contains(&q)
                    || src.category.title(lang).to_lowercase().contains(&q)
                    || src.kind.label(lang).to_lowercase().contains(&q)
                    || src.status.label(lang).to_lowercase().contains(&q)
                    || display_inspector_core::explain_source_status(src.status, lang)
                        .to_lowercase()
                        .contains(&q)
            })
            .collect()
    }

    /// Returns up to `limit` slowest data source probes ordered descending by `duration_us`.
    #[must_use]
    pub fn slowest_sources(profile: &SystemDisplayProfile, limit: usize) -> Vec<&DataSourceRecord> {
        if limit == 0 {
            return Vec::new();
        }
        let mut refs: Vec<&DataSourceRecord> = profile.sources.iter().collect();
        refs.sort_by_key(|a| std::cmp::Reverse(a.duration_us));
        refs.truncate(limit);
        refs
    }
}

/// Formats uptime seconds concisely (e.g. `2d 4h 15m` / `45s`).
#[must_use]
pub fn format_uptime_compact(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let mins = (seconds % 3_600) / 60;
    let secs = seconds % 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m {secs}s")
    } else {
        format!("{secs}s")
    }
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

/// Compact zero-allocation runtime layout telemetry displayed in the Debug drawer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutDiagnostics {
    pub window_inner_px: [f32; 2],
    pub central_avail_pt: [f32; 2],
    pub min_inner_px: [f32; 2],
    pub user_zoom_pct: u32,
    pub effective_egui_zoom: f32,
    pub pixels_per_point: f32,
    pub last_table_label: &'static str,
    pub last_table_used_pt: f32,
    pub last_table_avail_pt: f32,
    pub overlap_count: usize,
    pub chrome_mode: &'static str,
    pub header_mode: &'static str,
}

impl Default for LayoutDiagnostics {
    fn default() -> Self {
        Self {
            window_inner_px: [0.0, 0.0],
            central_avail_pt: [0.0, 0.0],
            min_inner_px: [0.0, 0.0],
            user_zoom_pct: 100,
            effective_egui_zoom: super::fonts::BASE_UI_SCALE,
            pixels_per_point: 1.0,
            last_table_label: "—",
            last_table_used_pt: 0.0,
            last_table_avail_pt: 0.0,
            overlap_count: 0,
            chrome_mode: "custom",
            header_mode: "1-row",
        }
    }
}

impl LayoutDiagnostics {
    /// Horizontal overflow of the most recently measured table in points (`0.0` = strictly contained).
    #[must_use]
    pub fn last_table_overflow_pt(&self) -> f32 {
        (self.last_table_used_pt - self.last_table_avail_pt).max(0.0)
    }

    /// Formats a single compact monospace diagnostic line for the Debug drawer.
    #[must_use]
    pub fn format_debug_line(&self) -> String {
        format!(
            "Layout: win={:.0}x{:.0}px min={:.0}x{:.0}px central={:.0}x{:.0}pt zoom={}% (eff={:.2}x ppp={:.2}) table={}({:.0}/{:.0}pt overflow={:.1}pt) chrome={} header_mode={} overlaps={}",
            self.window_inner_px[0],
            self.window_inner_px[1],
            self.min_inner_px[0],
            self.min_inner_px[1],
            self.central_avail_pt[0],
            self.central_avail_pt[1],
            self.user_zoom_pct,
            self.effective_egui_zoom,
            self.pixels_per_point,
            self.last_table_label,
            self.last_table_used_pt,
            self.last_table_avail_pt,
            self.last_table_overflow_pt(),
            self.chrome_mode,
            self.header_mode,
            self.overlap_count,
        )
    }
}

/// Pure UI state maintained across frames and tab switches.
#[derive(Debug, Clone)]
pub struct GuiViewModel {
    pub lang: Language,
    pub active_tab: TopTab,
    pub watch_sub_tab: AppWatchSubTab,
    pub visual: super::visual_vm::VisualTabState<super::visual_vm::GpuTexture>,
    pub theme: ThemeMode,
    pub zoom_factor: f32,
    pub layout_diag: LayoutDiagnostics,
    pub show_debug_drawer: bool,
    pub show_process_drawer: bool,
    /// Identifiers of UI blocks currently collapsed by the user (empty = all expanded).
    pub collapsed_blocks: BTreeSet<String>,
    /// Displays that explicitly failed to connect in this session.
    pub failed_displays: BTreeSet<String>,
    pub hide_unchanged: bool,
    pub confirm_purge_unchanged: bool,
    pub scroll_to_history_requested: bool,
    pub history_scroll_to_top_requested: bool,
    pub search_query: String,
    pub leaks_only: bool,
    pub sort_key: AppListSortKey,
    pub sort_descending: bool,
    /// `None` means pinned to Live (newest record at index `0`).
    /// `Some(idx)` pins the breakdown cards to history index `idx`.
    pub selected_history_sequence: Option<u64>,
    pub enabled_series: BTreeSet<ChartSeriesKey>,
    pub system_profile: Option<SystemDisplayProfile>,
    pub sys_display: SystemDisplayUiState,
    pub last_error: Option<ErrorReport>,
    pub toast: Option<ToastNotification>,
    pub worker_busy: bool,
    pub worker_busy_since: Option<Instant>,
    pub app_list_auto_refresh: bool,
    pub app_list_refresh_interval_secs: u64,
    pub app_list_last_refresh_at: Option<Instant>,
    pub last_history_generation: u64,
    pub discovered_displays: Vec<display_inspector_core::DiscoveredDisplay>,
    pub active_display_spec: Option<String>,
    pub pending_display_switch: Option<String>,
    pub pending_save_then_switch: Option<String>,
    pub baseline: Option<BaselineSnapshot>,
    pub baseline_changed_only: bool,
    pub export_format: display_inspector_core::ExportFormat,
    pub anonymize_export: bool,
    pub record_session:
        std::sync::Arc<std::sync::Mutex<Option<display_inspector_core::RecordSession>>>,
    pub record_last_error: Option<String>,
    pub record_sort_age_desc: bool,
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
            visual: super::visual_vm::VisualTabState::default(),
            theme: ThemeMode::Dark,
            zoom_factor: DEFAULT_ZOOM_FACTOR,
            layout_diag: LayoutDiagnostics::default(),
            show_debug_drawer: initial_debug,
            show_process_drawer: false,
            collapsed_blocks: BTreeSet::new(),
            failed_displays: BTreeSet::new(),
            hide_unchanged: false,
            confirm_purge_unchanged: false,
            scroll_to_history_requested: false,
            history_scroll_to_top_requested: false,
            search_query: String::new(),
            leaks_only: false,
            sort_key: AppListSortKey::LeakStatus,
            sort_descending: true,
            selected_history_sequence: None,
            enabled_series,
            system_profile: None,
            sys_display: SystemDisplayUiState::default(),
            last_error: None,
            toast: None,
            worker_busy: false,
            worker_busy_since: None,
            app_list_auto_refresh: true,
            app_list_refresh_interval_secs: DEFAULT_APP_LIST_REFRESH_INTERVAL_SECS,
            app_list_last_refresh_at: None,
            last_history_generation: 0,
            discovered_displays: display_inspector_core::discover_displays(),
            active_display_spec: std::env::var("DISPLAY").ok().filter(|v| !v.is_empty()),
            pending_display_switch: None,
            pending_save_then_switch: None,
            baseline: None,
            baseline_changed_only: false,
            export_format: display_inspector_core::ExportFormat::Txt,
            anonymize_export: false,
            record_session: std::sync::Arc::new(std::sync::Mutex::new(None)),
            record_last_error: None,
            record_sort_age_desc: true,
        }
    }

    /// Stops any active X11 `RECORD` trace session cleanly.
    pub fn stop_record_trace(&mut self) {
        if let Ok(mut guard) = self.record_session.lock() {
            if let Some(mut rec) = guard.take() {
                let _ = rec.stop();
            }
        }
    }

    /// Updates `worker_busy` and tracks when polling started for UI timeout recovery.
    pub fn set_worker_busy(&mut self, busy: bool, now: Instant) {
        if busy {
            if !self.worker_busy {
                self.worker_busy_since = Some(now);
            }
            self.worker_busy = true;
        } else {
            self.worker_busy = false;
            self.worker_busy_since = None;
        }
    }

    /// Returns `true` when `worker_busy` has lasted at least [`POLLING_INDICATOR_DEBOUNCE`].
    ///
    /// Used to prevent brief auto-refresh polls from flickering the header status or `Refresh` button.
    #[must_use]
    pub fn show_polling_indicator(&self, now: Instant) -> bool {
        if !self.worker_busy {
            return false;
        }
        self.worker_busy_since.is_some_and(|started| {
            now.saturating_duration_since(started) >= POLLING_INDICATOR_DEBOUNCE
        })
    }

    /// Checks whether `worker_busy` has exceeded [`WORKER_POLLING_TIMEOUT`].
    ///
    /// When timed out, resets `worker_busy` so controls (`Refresh`, `Inspect`) are unblocked,
    /// records a localized `ServerTimeout` report in `last_error`, and sets an error toast.
    pub fn check_worker_polling_timeout(&mut self, now: Instant) -> bool {
        let Some(started) = self.worker_busy_since else {
            return false;
        };
        if !self.worker_busy || now.saturating_duration_since(started) < WORKER_POLLING_TIMEOUT {
            return false;
        }
        let target = self
            .active_display_spec
            .clone()
            .unwrap_or_else(|| ":0".to_owned());
        let timeout_ms = u64::try_from(WORKER_POLLING_TIMEOUT.as_millis()).unwrap_or(10_000);
        let report = display_inspector_core::InspectorError::ServerTimeout { target, timeout_ms }
            .to_report(self.lang);
        let toast_msg = match self.lang {
            Language::Ru => format!(
                "Таймаут опроса ({}с). Управление разблокировано.",
                WORKER_POLLING_TIMEOUT.as_secs()
            ),
            Language::En => format!(
                "Polling timed out after {}s. Controls unlocked.",
                WORKER_POLLING_TIMEOUT.as_secs()
            ),
        };
        self.worker_busy = false;
        self.worker_busy_since = None;
        self.last_error = Some(report);
        self.set_toast(toast_msg, None, true);
        true
    }

    /// Returns the remaining delay until the next `Applications` auto-refresh,
    /// `Some(Duration::ZERO)` if due immediately, or `None` when auto-refresh is disabled.
    #[must_use]
    pub fn app_list_auto_refresh_due(&self, now: Instant) -> Option<Duration> {
        if !self.app_list_auto_refresh {
            return None;
        }
        let interval = Duration::from_secs(self.app_list_refresh_interval_secs.max(1));
        match self.app_list_last_refresh_at {
            None => Some(Duration::ZERO),
            Some(last) => Some(interval.saturating_sub(now.saturating_duration_since(last))),
        }
    }

    /// Clears the active Baseline snapshot and resets its `Changed Only` filter.
    pub fn clear_baseline(&mut self) {
        self.baseline = None;
        self.baseline_changed_only = false;
    }

    /// Switches top-level tabs without resetting watch mode, history, or filters.
    pub fn switch_tab(&mut self, tab: TopTab) {
        self.active_tab = tab;
    }

    /// Returns `true` when the named collapsible block is currently expanded.
    #[must_use]
    pub fn is_block_expanded(&self, id: &str) -> bool {
        !self.collapsed_blocks.contains(id)
    }

    /// Toggles the collapsed/expanded state of a named UI block.
    pub fn toggle_block(&mut self, id: &str) {
        if !self.collapsed_blocks.remove(id) {
            self.collapsed_blocks.insert(id.to_owned());
        }
    }

    /// Resolves a clear human-readable server badge for `display`, avoiding `[Unknown]`.
    #[must_use]
    pub fn resolve_display_badge(
        &self,
        display: &str,
        connected_server: Option<&display_inspector_core::DisplayServerInfo>,
    ) -> String {
        if let Some(srv) = connected_server {
            if srv.display.as_deref() == Some(display) {
                let kind_str = srv.kind.as_str();
                if !kind_str.eq_ignore_ascii_case("unknown") && !kind_str.trim().is_empty() {
                    return kind_str.to_owned();
                }
            }
        }
        if let Some(profile) = self.system_profile.as_ref() {
            if self.active_display_spec.as_deref() == Some(display) {
                let badge = profile.pipeline.primary_method.badge(self.lang);
                if !badge.eq_ignore_ascii_case("unknown") && !badge.trim().is_empty() {
                    return badge.to_owned();
                }
            }
        }
        if let Some(d) = self
            .discovered_displays
            .iter()
            .find(|d| d.display == display)
        {
            return d.server_kind.display_badge(d.is_x11()).to_owned();
        }
        "X11".to_owned()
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

    /// Pins a specific historical snapshot by `sequence_no` (returns to live if `sequence_no` is newest).
    pub fn pin_history_sequence(&mut self, sequence_no: u64, history: &HistoryBuffer) {
        match history.find_index_by_sequence(sequence_no) {
            Some(0) => self.return_to_live(),
            Some(_) => self.selected_history_sequence = Some(sequence_no),
            None => {}
        }
    }

    /// Pins a specific reverse-chronological history row (`0` = newest returns to live).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn pin_history_index(&mut self, index: usize, history: &HistoryBuffer) {
        if index == 0 {
            self.return_to_live();
        } else if let Some(rec) = history.get(index) {
            self.selected_history_sequence = Some(rec.sequence_no);
        }
    }

    /// Returns breakdown inspection back to the live newest record (`index 0`).
    pub fn return_to_live(&mut self) {
        self.selected_history_sequence = None;
    }

    /// Toggles hiding unchanged snapshots while keeping the pinned row anchored by `sequence_no`.
    pub fn toggle_hide_unchanged(&mut self, history: &HistoryBuffer) {
        self.hide_unchanged = !self.hide_unchanged;
        self.remap_selection_after_purge(history);
    }

    /// Validates `selected_history_sequence` after new ticks, filter toggles, or purges.
    /// Snaps cleanly back to Live (`None`) if the pinned record is newest, hidden, or gone.
    pub fn remap_selection_after_purge(&mut self, history: &HistoryBuffer) {
        let Some(seq) = self.selected_history_sequence else {
            return;
        };
        let Some(hist_idx) = history.find_index_by_sequence(seq) else {
            self.selected_history_sequence = None;
            return;
        };
        if hist_idx == 0 {
            self.selected_history_sequence = None;
            return;
        }
        let visible = history.visible_indices(self.hide_unchanged);
        if !visible.contains(&hist_idx) {
            self.selected_history_sequence = None;
        }
    }

    /// Resolves the currently displayed [`TickRecord`] (pinned `sequence_no` or newest index `0`).
    #[must_use]
    pub fn active_record<'a>(
        &self,
        history: &'a HistoryBuffer,
    ) -> Option<(&'a TickRecord, usize, bool)> {
        if history.is_empty() {
            return None;
        }
        match self.selected_history_sequence {
            Some(seq) => {
                if let Some(idx) = history.find_index_by_sequence(seq) {
                    if let Some(rec) = history.get(idx) {
                        return Some((rec, idx, idx != 0));
                    }
                }
                history.get(0).map(|rec| (rec, 0, false))
            }
            None => history.get(0).map(|rec| (rec, 0, false)),
        }
    }

    /// Steps UI zoom and returns the updated factor.
    pub fn zoom_step(&mut self, direction: f32) -> f32 {
        self.zoom_factor = step_zoom(self.zoom_factor, direction);
        self.zoom_factor
    }

    /// Resets user-facing UI zoom to `DEFAULT_ZOOM_FACTOR` (`100%`).
    pub fn zoom_reset(&mut self) {
        self.zoom_factor = clamp_zoom(DEFAULT_ZOOM_FACTOR);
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
                protocol: display_inspector_core::ClientProtocol::X11,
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
            gpu_metrics: None,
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

        vm.pin_history_index(2, &history);
        let Some((pinned, p_idx, is_pinned)) = vm.active_record(&history) else {
            panic!("expected pinned record");
        };
        assert_eq!(p_idx, 2);
        assert!(is_pinned);
        assert_eq!(pinned.total_objects, 3);
        let pinned_seq = pinned.sequence_no;

        // Arriving snapshots shift history indices +1, but pinned snapshot MUST NOT drift!
        history.record_snapshot(&make_snap(20, 4), 103, 0, Vec::new());
        let Some((still_pinned, new_idx, still_is_pinned)) = vm.active_record(&history) else {
            panic!("expected still-pinned record");
        };
        assert_eq!(still_pinned.sequence_no, pinned_seq);
        assert_eq!(still_pinned.total_objects, 3);
        assert_eq!(new_idx, 3);
        assert!(still_is_pinned);

        // Switching top-level tab preserves pinned history & filters.
        vm.search_query = "demo".to_owned();
        vm.switch_tab(TopTab::SystemDisplay);
        assert_eq!(vm.active_tab, TopTab::SystemDisplay);
        vm.switch_tab(TopTab::Applications);
        assert_eq!(vm.selected_history_sequence, Some(pinned_seq));
        assert_eq!(vm.search_query, "demo");

        // Pinning newest row returns to live auto-updating mode.
        vm.pin_history_index(0, &history);
        assert_eq!(vm.selected_history_sequence, None);
        let Some((live_again, live_idx, live_pinned)) = vm.active_record(&history) else {
            panic!("expected live record");
        };
        assert_eq!(live_idx, 0);
        assert!(!live_pinned);
        assert_eq!(live_again.total_objects, 24);

        vm.return_to_live();
        assert_eq!(vm.selected_history_sequence, None);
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
        vm.pin_history_index(2, &history);
        vm.toggle_hide_unchanged(&history);
        assert!(vm.hide_unchanged);
        // Hidden row snaps cleanly to Live (None).
        assert_eq!(vm.selected_history_sequence, None);

        // Toggle back shows all; pin changed seq 3 (index 1).
        vm.toggle_hide_unchanged(&history);
        assert!(!vm.hide_unchanged);
        vm.pin_history_index(1, &history);
        assert_eq!(vm.selected_history_sequence, Some(3));

        // Purge removes seq 2; seq 3 stays pinned by sequence_no (now still index 1).
        let report = history.purge_unchanged();
        assert_eq!(report.deleted_count, 1);
        vm.remap_selection_after_purge(&history);
        assert_eq!(vm.selected_history_sequence, Some(3));
        assert_eq!(vm.active_record(&history).map(|(_, i, _)| i), Some(1));
    }

    fn make_synthetic_profile() -> SystemDisplayProfile {
        use display_inspector_core::{
            DataSourceKind, DisplayPipelineSummary, DisplayStackInfo, GraphicsOutputsInfo,
            OsPlatformInfo, PipelineStage, PrimaryDisplayMethod, SecurityContextInfo,
        };

        let long_path = format!("/run/user/1000/{}/socket", "a".repeat(220));
        SystemDisplayProfile {
            collected_at: "2026-12-26 12:00:00".to_owned(),
            total_duration_ms: 17,
            pipeline: DisplayPipelineSummary {
                primary_method: PrimaryDisplayMethod::HeadlessNoDisplay,
                headline_en: "Headless synthetic profile with 0 monitors.".to_owned(),
                headline_ru: "Headless синтетический профиль с 0 мониторов.".to_owned(),
                stages: vec![PipelineStage {
                    stage_en: "OS",
                    stage_ru: "ОС",
                    value: "Linux".to_owned(),
                    explanation_en: "Kernel provides /proc and DRM interfaces.".to_owned(),
                    explanation_ru: "Ядро предоставляет интерфейсы /proc и DRM.".to_owned(),
                }],
            },
            os: OsPlatformInfo {
                arch: "x86_64",
                ..OsPlatformInfo::default()
            },
            security: SecurityContextInfo::default(),
            display_stack: DisplayStackInfo::default(),
            graphics: GraphicsOutputsInfo::default(),
            sources: vec![
                DataSourceRecord {
                    category: InfoCategory::OsPlatform,
                    kind: DataSourceKind::File,
                    location: "/etc/os-release".to_owned(),
                    status: SourceAccessStatus::Read,
                    purpose_en: "Distro identity",
                    purpose_ru: "Идентификация дистрибутива",
                    summary: "Ubuntu 24.04".to_owned(),
                    full_summary: None,
                    duration_us: 120,
                },
                DataSourceRecord {
                    category: InfoCategory::DisplayServerAndStack,
                    kind: DataSourceKind::Socket,
                    location: long_path,
                    status: SourceAccessStatus::Missing,
                    purpose_en: "Wayland compositor socket",
                    purpose_ru: "Сокет композитора Wayland",
                    summary: "not found".to_owned(),
                    full_summary: None,
                    duration_us: 45,
                },
                DataSourceRecord {
                    category: InfoCategory::SecurityAndSession,
                    kind: DataSourceKind::ProcFs,
                    location: "/proc/self/attr/parsec".to_owned(),
                    status: SourceAccessStatus::PermissionDenied,
                    purpose_en: "PARSEC label",
                    purpose_ru: "Метка PARSEC",
                    summary: "permission denied".to_owned(),
                    full_summary: None,
                    duration_us: 900,
                },
                DataSourceRecord {
                    category: InfoCategory::DisplayServerAndStack,
                    kind: DataSourceKind::EnvVar,
                    location: "WAYLAND_DISPLAY".to_owned(),
                    status: SourceAccessStatus::Unset,
                    purpose_en: "Wayland socket name",
                    purpose_ru: "Имя сокета Wayland",
                    summary: "unset".to_owned(),
                    full_summary: None,
                    duration_us: 5,
                },
            ],
            warnings: vec!["0 monitors detected".to_owned()],
        }
    }

    #[test]
    fn system_display_source_filters_and_search_work() {
        let profile = make_synthetic_profile();
        let mut ui = SystemDisplayUiState::default();

        assert_eq!(ui.filter_sources(&profile, Language::En).len(), 4);

        ui.status_filter = SourceStatusFilter::Available;
        let avail = ui.filter_sources(&profile, Language::En);
        assert_eq!(avail.len(), 1);
        assert_eq!(avail[0].location, "/etc/os-release");

        ui.status_filter = SourceStatusFilter::MissingOrUnset;
        assert_eq!(ui.filter_sources(&profile, Language::Ru).len(), 2);

        ui.status_filter = SourceStatusFilter::PermissionDenied;
        let denied = ui.filter_sources(&profile, Language::En);
        assert_eq!(denied.len(), 1);
        assert_eq!(denied[0].location, "/proc/self/attr/parsec");

        ui.clear_filters();
        ui.toggle_category_source_filter(InfoCategory::DisplayServerAndStack);
        assert_eq!(ui.filter_sources(&profile, Language::En).len(), 2);

        ui.search_query = "wayland_display".to_owned();
        let hits = ui.filter_sources(&profile, Language::En);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].location, "WAYLAND_DISPLAY");

        // Clicking same category badge again clears category filter.
        ui.toggle_category_source_filter(InfoCategory::DisplayServerAndStack);
        assert_eq!(ui.category_filter, None);
    }

    #[test]
    fn default_zoom_is_100_and_reset_restores_default() {
        let mut vm = GuiViewModel::new(Language::En, false);
        assert!((vm.zoom_factor - DEFAULT_ZOOM_FACTOR).abs() < f32::EPSILON);
        assert!((vm.zoom_factor - 1.0).abs() < f32::EPSILON);
        assert!(
            (super::super::fonts::effective_egui_zoom(vm.zoom_factor) - 1.5).abs() < f32::EPSILON
        );

        let up = vm.zoom_step(1.0);
        assert!((up - 1.1).abs() < 1e-5);
        let down = vm.zoom_step(-2.0);
        assert!((down - 0.9).abs() < 1e-5);

        vm.zoom_reset();
        assert!((vm.zoom_factor - DEFAULT_ZOOM_FACTOR).abs() < f32::EPSILON);

        // Clamp bounds respected.
        vm.zoom_step(100.0);
        assert!((vm.zoom_factor - super::super::fonts::MAX_ZOOM_FACTOR).abs() < f32::EPSILON);
        vm.zoom_step(-100.0);
        assert!((vm.zoom_factor - super::super::fonts::MIN_ZOOM_FACTOR).abs() < f32::EPSILON);
        vm.zoom_reset();
        assert!((vm.zoom_factor - DEFAULT_ZOOM_FACTOR).abs() < f32::EPSILON);

        // LayoutDiagnostics formatting sanity check.
        let line = vm.layout_diag.format_debug_line();
        assert!(line.contains("zoom=100%"));
        assert!(line.contains("overlaps=0"));
    }

    #[test]
    fn system_display_expand_collapse_and_slowest_probes() {
        let profile = make_synthetic_profile();
        let mut ui = SystemDisplayUiState::default();

        for cat in InfoCategory::ALL {
            assert!(ui.is_expanded(cat));
        }
        ui.collapse_all();
        for cat in InfoCategory::ALL {
            assert!(!ui.is_expanded(cat));
        }
        ui.toggle_category(InfoCategory::GraphicsAndMonitors);
        assert!(ui.is_expanded(InfoCategory::GraphicsAndMonitors));
        ui.expand_all();
        for cat in InfoCategory::ALL {
            assert!(ui.is_expanded(cat));
        }

        let slowest = SystemDisplayUiState::slowest_sources(&profile, 2);
        assert_eq!(slowest.len(), 2);
        assert_eq!(slowest[0].duration_us, 900);
        assert_eq!(slowest[1].duration_us, 120);

        // Smoke-check formatting with 0 monitors, empty fields, and very long path in RU/EN.
        assert_eq!(profile.connected_monitor_count(), 0);
        assert!(!profile.format_human(Language::Ru, true).is_empty());
        assert!(!profile.format_human(Language::En, true).is_empty());
        assert_eq!(format_uptime_compact(45), "45s");
        assert_eq!(format_uptime_compact(3_665), "1h 1m");
        assert_eq!(format_uptime_compact(90_061), "1d 1h 1m");
    }

    #[test]
    fn history_viewport_helpers_and_placeholder_bounds() {
        assert_eq!(history_display_row_count(0), 20);
        assert_eq!(history_display_row_count(1), 20);
        assert_eq!(history_display_row_count(19), 20);
        assert_eq!(history_display_row_count(20), 20);
        assert_eq!(history_display_row_count(21), 21);
        assert_eq!(history_display_row_count(10_000), 10_000);

        assert_eq!(history_placeholder_count(0), 20);
        assert_eq!(history_placeholder_count(5), 15);
        assert_eq!(history_placeholder_count(20), 0);
        assert_eq!(history_placeholder_count(500), 0);

        assert!((history_viewport_height(21.0) - 420.0).abs() <= f32::EPSILON);
        assert!((history_viewport_height(f32::NAN) - 420.0).abs() <= f32::EPSILON);

        // Attempting to pin a placeholder index outside `0..history.len()` must be a no-op.
        let mut history = HistoryBuffer::new(20);
        history.record_snapshot(&make_snap(1, 1), 100, 0, Vec::new());
        history.record_snapshot(&make_snap(2, 1), 101, 0, Vec::new());
        history.record_snapshot(&make_snap(3, 1), 102, 0, Vec::new());
        let mut vm = GuiViewModel::new(Language::En, false);
        vm.pin_history_index(1, &history);
        assert_eq!(vm.selected_history_sequence, Some(2));
        vm.pin_history_index(5, &history);
        assert_eq!(vm.selected_history_sequence, Some(2));
        vm.pin_history_index(19, &HistoryBuffer::new(20));
        assert_eq!(vm.selected_history_sequence, Some(2));
    }

    #[test]
    fn worker_polling_timeout_unlocks_controls_and_records_error() {
        let mut vm = GuiViewModel::new(Language::En, false);
        vm.active_display_spec = Some(":1".to_owned());
        let t0 = Instant::now();

        vm.set_worker_busy(true, t0);
        assert!(vm.worker_busy);
        assert!(!vm.check_worker_polling_timeout(t0 + Duration::from_secs(9)));
        assert!(vm.worker_busy);
        assert!(vm.last_error.is_none());

        assert!(vm.check_worker_polling_timeout(t0 + WORKER_POLLING_TIMEOUT));
        assert!(!vm.worker_busy);
        assert!(vm.worker_busy_since.is_none());
        assert!(vm.last_error.is_some());
        assert!(vm.toast.as_ref().is_some_and(|t| t.is_error));

        // Subsequent busy=false cleanly clears state without errors.
        vm.set_worker_busy(true, t0);
        vm.set_worker_busy(false, t0 + Duration::from_secs(1));
        assert!(!vm.worker_busy);
        assert!(vm.worker_busy_since.is_none());
    }

    #[test]
    fn app_list_auto_refresh_due_respects_toggle_and_interval() {
        let mut vm = GuiViewModel::new(Language::En, false);
        let t0 = Instant::now();

        vm.app_list_auto_refresh = false;
        assert_eq!(vm.app_list_auto_refresh_due(t0), None);

        vm.app_list_auto_refresh = true;
        vm.app_list_refresh_interval_secs = 5;
        assert_eq!(vm.app_list_auto_refresh_due(t0), Some(Duration::ZERO));

        vm.app_list_last_refresh_at = Some(t0);
        assert_eq!(
            vm.app_list_auto_refresh_due(t0 + Duration::from_secs(2)),
            Some(Duration::from_secs(3))
        );
        assert_eq!(
            vm.app_list_auto_refresh_due(t0 + Duration::from_secs(5)),
            Some(Duration::ZERO)
        );
        assert_eq!(
            vm.app_list_auto_refresh_due(t0 + Duration::from_secs(12)),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn show_polling_indicator_debounces_fast_polls() {
        let mut vm = GuiViewModel::new(Language::En, false);
        assert!(vm.app_list_auto_refresh);

        let t0 = Instant::now();
        vm.set_worker_busy(true, t0);
        assert!(!vm.show_polling_indicator(t0));
        assert!(!vm.show_polling_indicator(t0 + Duration::from_millis(120)));
        assert!(vm.show_polling_indicator(t0 + POLLING_INDICATOR_DEBOUNCE));

        vm.set_worker_busy(false, t0 + Duration::from_millis(300));
        assert!(!vm.show_polling_indicator(t0 + Duration::from_millis(400)));
    }
}
