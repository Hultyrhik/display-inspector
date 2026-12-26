//! Unified `SessionController` state machine shared by CLI and GUI (ADR-001, ADR-004).
//!
//! Enforces strict mode discipline at the architecture level:
//! - [`SessionMode::AppList`]: auto-refresh is **architecturally disabled** (`next_poll_deadline() == None`).
//!   Updates happen exclusively via [`SessionController::refresh_list_manual`].
//! - [`SessionMode::AppWatch`]: auto-refreshes every `1s` on a monotonic [`Instant`] schedule
//!   without timer drift or catch-up storms when a slow X server poll exceeds `1s`.
//! - On disconnect or process exit, transitions to [`WatchState::PausedDisconnected`] while
//!   **preserving all accumulated history (up to 10,000 records)** for inspection and export.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::backend::DisplayBackend;
use crate::baseline::{AppDiff, BaselineResourceEntry, BaselineSnapshot, ListDiff};
use crate::bundle::export_diagnostic_bundle;
use crate::error::{ErrorReport, InspectorError};
use crate::export::{
    default_bundle_filename as make_default_bundle_filename,
    default_export_filename as make_default_filename,
    default_export_filename_for_format as make_default_filename_for_format, export_history,
    export_history_txt, ExportFormat, ExportMetadata, ExportReport,
};
use crate::history::{HistoryBuffer, HistoryCompactionReport, TickEvent, DEFAULT_MAX_RECORDS};
use crate::i18n::Language;
use crate::leak::{LeakDetector, LeakDetectorConfig, WatchLifecycleEvent};
use crate::model::{
    AppResourceSummary, ClientListSnapshot, DisplayServerInfo, DisplayServerKind, LeakStatus,
};
use crate::server_health::{
    compute_server_health, extract_wm_proxy_counts, ServerHealthSnapshot, WmProxyCounts,
};
use crate::time::{current_local_timestamp, TimestampInfo};

/// Default monotonic auto-refresh interval in watch mode (1 second).
pub const DEFAULT_WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// Sort column for the application list table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppListSortKey {
    AppName,
    Pid,
    ClientId,
    TotalObjects,
    MemoryBytes,
    #[default]
    LeakStatus,
}

/// View state of [`SessionMode::AppList`] (strictly manual refresh).
#[derive(Debug, Clone, Default)]
pub struct AppListState {
    pub snapshot: Option<ClientListSnapshot>,
    pub timestamp: Option<TimestampInfo>,
    pub sort_key: AppListSortKey,
    pub sort_descending: bool,
    pub search_query: String,
    pub leaks_only: bool,
    pub hide_self: bool,
}

impl AppListState {
    /// Creates an empty list state sorted with leaks/warnings first.
    #[must_use]
    pub fn new() -> Self {
        Self {
            snapshot: None,
            timestamp: None,
            sort_key: AppListSortKey::LeakStatus,
            sort_descending: true,
            search_query: String::new(),
            leaks_only: false,
            hide_self: false,
        }
    }

    /// Returns filtered and sorted client summaries without mutating the underlying snapshot.
    #[must_use]
    pub fn filtered_clients(&self) -> Vec<&AppResourceSummary> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        let query = self.search_query.trim().to_ascii_lowercase();

        let mut rows: Vec<&AppResourceSummary> = snapshot
            .clients
            .iter()
            .filter(|c| {
                if self.hide_self && c.is_self {
                    return false;
                }
                if self.leaks_only && c.leak_status == LeakStatus::Ok {
                    return false;
                }
                if !query.is_empty() {
                    let name_match = c.app_name.to_ascii_lowercase().contains(&query);
                    let id_match = c.client_id_hex().to_ascii_lowercase().contains(&query);
                    let pid_match = c.pid.is_some_and(|p| p.to_string().contains(&query));
                    return name_match || id_match || pid_match;
                }
                true
            })
            .collect();

        rows.sort_by(|a, b| {
            let ord = match self.sort_key {
                AppListSortKey::AppName => {
                    a.app_name.to_lowercase().cmp(&b.app_name.to_lowercase())
                }
                AppListSortKey::Pid => a.pid.cmp(&b.pid),
                AppListSortKey::ClientId => a.client_id.cmp(&b.client_id),
                AppListSortKey::TotalObjects => a.total_objects.cmp(&b.total_objects),
                AppListSortKey::MemoryBytes => {
                    a.total_estimated_bytes.cmp(&b.total_estimated_bytes)
                }
                AppListSortKey::LeakStatus => a
                    .leak_status
                    .cmp(&b.leak_status)
                    .then_with(|| a.total_objects.cmp(&b.total_objects)),
            };
            let ordered = if self.sort_descending {
                ord.reverse()
            } else {
                ord
            };
            if ordered == Ordering::Equal {
                a.client_id.cmp(&b.client_id)
            } else {
                ordered
            }
        });

        rows
    }
}

/// Active sub-state inside [`SessionMode::AppWatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchState {
    /// Monotonic 1-second auto-refresh is active.
    Active,
    /// User explicitly paused auto-refresh.
    PausedByUser,
    /// Stopped automatically because the server disconnected or the client slot vanished.
    /// All previously accumulated history records remain intact.
    PausedDisconnected {
        process_exited: bool,
        reason: String,
    },
}

/// Top-level session mode controlling whether polling is manual or 1-second automatic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionMode {
    /// Application list view — auto-refresh is strictly disabled.
    AppList,
    /// Focused inspection of a single client XID base.
    AppWatch {
        client_id: u32,
        watch_state: WatchState,
    },
}

/// Drift-free monotonic scheduler that skips missed ticks instead of issuing catch-up bursts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickSchedule {
    start_instant: Instant,
    next_deadline: Instant,
    interval: Duration,
    total_skipped_ticks: u64,
}

impl TickSchedule {
    /// Creates a new schedule anchored at `now` with `interval` (clamped to `>= 1 ms`).
    #[must_use]
    pub fn new(now: Instant, interval: Duration) -> Self {
        let safe_interval = interval.max(Duration::from_millis(1));
        Self {
            start_instant: now,
            next_deadline: now + safe_interval,
            interval: safe_interval,
            total_skipped_ticks: 0,
        }
    }

    /// Returns the next monotonic deadline.
    #[must_use]
    pub const fn next_deadline(&self) -> Instant {
        self.next_deadline
    }

    /// Returns the configured tick interval.
    #[must_use]
    pub const fn interval(&self) -> Duration {
        self.interval
    }

    /// Elapsed whole seconds since the schedule started.
    #[must_use]
    pub fn elapsed_secs(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.start_instant).as_secs()
    }

    /// Total number of slow ticks skipped since creation.
    #[must_use]
    pub const fn total_skipped_ticks(&self) -> u64 {
        self.total_skipped_ticks
    }

    /// Returns `true` when `now` has reached or passed `next_deadline`.
    #[must_use]
    pub fn is_due(&self, now: Instant) -> bool {
        now >= self.next_deadline
    }

    /// Advances `next_deadline` by `interval` after a poll finished at `now`.
    ///
    /// If the poll overran past one or more intervals (e.g. a 1.8 s X server response),
    /// missed ticks are skipped cleanly so the controller never fires a catch-up storm.
    pub fn advance_after_poll(&mut self, now: Instant) -> u64 {
        self.next_deadline += self.interval;
        if now < self.next_deadline {
            return 0;
        }
        let behind_nanos = now.duration_since(self.next_deadline).as_nanos();
        let interval_nanos = self.interval.as_nanos().max(1);
        let skipped_u128 = 1 + (behind_nanos / interval_nanos);
        let skipped = u64::try_from(skipped_u128).unwrap_or(u64::MAX);
        // Advance cleanly using Duration multiplication capped to avoid overflow.
        let step_u32 = u32::try_from(skipped).unwrap_or(u32::MAX);
        if let Some(jump) = self.interval.checked_mul(step_u32) {
            self.next_deadline += jump;
        } else {
            self.next_deadline = now + self.interval;
        }
        self.total_skipped_ticks = self.total_skipped_ticks.saturating_add(skipped);
        skipped
    }
}

/// Result produced by a single watch-mode poll step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchTickOutcome {
    pub sequence_no: Option<u64>,
    pub skipped_ticks: u64,
    pub leak_status: Option<LeakStatus>,
    pub lifecycle_events: Vec<WatchLifecycleEvent>,
    pub process_exited: bool,
}

/// Single DRY controller driving both CLI and GUI sessions over any [`DisplayBackend`].
#[derive(Debug)]
pub struct SessionController<B: DisplayBackend> {
    backend: B,
    lang: Language,
    mode: SessionMode,
    list_state: AppListState,
    history: HistoryBuffer,
    leak_detector: LeakDetector,
    watch_interval: Duration,
    schedule: Option<TickSchedule>,
    last_server_info: Option<DisplayServerInfo>,
    last_wm_proxy_counts: Option<BTreeMap<u32, WmProxyCounts>>,
    last_server_health: Option<ServerHealthSnapshot>,
    last_error: Option<ErrorReport>,
    last_disconnect_note: Option<String>,
    baseline: Option<BaselineSnapshot>,
    baseline_changed_only: bool,
}

impl<B: DisplayBackend> SessionController<B> {
    /// Creates a new controller in [`SessionMode::AppList`] with default 10,000-record history.
    #[must_use]
    pub fn new(backend: B, lang: Language) -> Self {
        Self {
            backend,
            lang,
            mode: SessionMode::AppList,
            list_state: AppListState::new(),
            history: HistoryBuffer::new(DEFAULT_MAX_RECORDS),
            leak_detector: LeakDetector::default(),
            watch_interval: DEFAULT_WATCH_INTERVAL,
            schedule: None,
            last_server_info: None,
            last_wm_proxy_counts: None,
            last_server_health: None,
            last_error: None,
            last_disconnect_note: None,
            baseline: None,
            baseline_changed_only: false,
        }
    }

    /// Creates a controller with custom validated history capacity and leak detector config.
    pub fn with_config(
        backend: B,
        lang: Language,
        max_history_records: usize,
        watch_interval: Duration,
        detector_config: LeakDetectorConfig,
    ) -> Result<Self, InspectorError> {
        let history = HistoryBuffer::try_new(max_history_records)?;
        Ok(Self {
            backend,
            lang,
            mode: SessionMode::AppList,
            list_state: AppListState::new(),
            history,
            leak_detector: LeakDetector::new(detector_config),
            watch_interval: watch_interval.max(Duration::from_millis(1)),
            schedule: None,
            last_server_info: None,
            last_wm_proxy_counts: None,
            last_server_health: None,
            last_error: None,
            last_disconnect_note: None,
            baseline: None,
            baseline_changed_only: false,
        })
    }

    /// Current session mode.
    #[must_use]
    pub const fn mode(&self) -> &SessionMode {
        &self.mode
    }

    /// Read-only access to the application list state.
    #[must_use]
    pub const fn list_state(&self) -> &AppListState {
        &self.list_state
    }

    /// Mutable access to list filters, search query, and sorting.
    pub fn list_state_mut(&mut self) -> &mut AppListState {
        &mut self.list_state
    }

    /// Read-only access to the 10,000-record history buffer (newest-first).
    #[must_use]
    pub const fn history(&self) -> &HistoryBuffer {
        &self.history
    }

    /// Last known display server metadata.
    #[must_use]
    pub const fn last_server_info(&self) -> Option<&DisplayServerInfo> {
        self.last_server_info.as_ref()
    }

    /// Last computed server-wide health snapshot (`MaxClients`, TOP-5, WM proxy warnings).
    #[must_use]
    pub const fn last_server_health(&self) -> Option<&ServerHealthSnapshot> {
        self.last_server_health.as_ref()
    }

    /// Last error report, if any.
    #[must_use]
    pub const fn last_error(&self) -> Option<&ErrorReport> {
        self.last_error.as_ref()
    }

    /// Active UI language.
    #[must_use]
    pub const fn language(&self) -> Language {
        self.lang
    }

    /// Updates UI language for error reports and exports.
    pub fn set_language(&mut self, lang: Language) {
        self.lang = lang;
    }

    /// Returns the connection target of the active backend.
    #[must_use]
    pub fn backend_target(&self) -> &crate::model::ConnectionTarget {
        self.backend.target()
    }

    /// Switches to a new display backend, cleanly resetting watch mode, history, and cached snapshots.
    pub fn replace_backend(&mut self, backend: B) {
        self.backend = backend;
        self.mode = SessionMode::AppList;
        self.list_state.snapshot = None;
        self.list_state.timestamp = None;
        self.history.clear();
        self.leak_detector = LeakDetector::default();
        self.schedule = None;
        self.last_server_info = None;
        self.last_wm_proxy_counts = None;
        self.last_server_health = None;
        self.last_error = None;
        self.last_disconnect_note = None;
        self.baseline = None;
        self.baseline_changed_only = false;
    }

    /// Returns the next monotonic auto-refresh deadline.
    ///
    /// Always `None` in [`SessionMode::AppList`] and whenever watch mode is paused/disconnected.
    #[must_use]
    pub fn next_poll_deadline(&self) -> Option<Instant> {
        match &self.mode {
            SessionMode::AppList => None,
            SessionMode::AppWatch {
                watch_state: WatchState::Active,
                ..
            } => self.schedule.map(|s| s.next_deadline()),
            SessionMode::AppWatch { .. } => None,
        }
    }

    /// Performs an explicit manual refresh of the application list snapshot.
    pub fn refresh_list_manual(&mut self) -> Result<&ClientListSnapshot, InspectorError> {
        match self.backend.poll_clients() {
            Ok(snapshot) => {
                let health = compute_server_health(&snapshot, self.last_wm_proxy_counts.as_ref());
                self.last_wm_proxy_counts = Some(extract_wm_proxy_counts(&snapshot));
                self.last_server_health = Some(health);
                self.last_server_info = Some(snapshot.server.clone());
                self.list_state.timestamp = Some(current_local_timestamp());
                self.list_state.snapshot = Some(snapshot);
                self.last_error = None;
                // Safe because we just assigned `Some(snapshot)`.
                self.list_state
                    .snapshot
                    .as_ref()
                    .ok_or_else(|| InspectorError::Unexpected {
                        detail: "list snapshot missing right after assignment".to_owned(),
                    })
            }
            Err(err) => {
                self.last_error = Some(err.to_report(self.lang));
                Err(err)
            }
        }
    }

    /// Switches into [`SessionMode::AppWatch`] for `client_id`, clears previous watch history,
    /// starts the monotonic 1-second ticker at `now`, and runs the initial poll immediately.
    pub fn enter_watch(
        &mut self,
        client_id: u32,
        now: Instant,
    ) -> Result<WatchTickOutcome, InspectorError> {
        self.history.clear();
        self.leak_detector.reset();
        self.last_error = None;
        self.last_disconnect_note = None;
        self.mode = SessionMode::AppWatch {
            client_id,
            watch_state: WatchState::Active,
        };
        self.schedule = Some(TickSchedule::new(now, self.watch_interval));
        self.execute_watch_poll(client_id, now, false)
    }

    /// Returns to [`SessionMode::AppList`], stopping the auto-refresh ticker while keeping the
    /// last list snapshot and filters intact.
    pub fn exit_watch(&mut self) {
        self.mode = SessionMode::AppList;
        self.schedule = None;
    }

    /// Pauses active watch polling without losing accumulated history.
    pub fn pause_watch(&mut self) {
        if let SessionMode::AppWatch { watch_state, .. } = &mut self.mode {
            if *watch_state == WatchState::Active {
                *watch_state = WatchState::PausedByUser;
            }
        }
    }

    /// Resumes watch polling from [`WatchState::PausedByUser`] or retries after
    /// [`WatchState::PausedDisconnected`], anchoring the schedule at `now`.
    pub fn resume_watch(&mut self, now: Instant) {
        if let SessionMode::AppWatch { watch_state, .. } = &mut self.mode {
            if *watch_state != WatchState::Active {
                *watch_state = WatchState::Active;
                self.schedule = Some(TickSchedule::new(now, self.watch_interval));
                self.last_disconnect_note = None;
            }
        }
    }

    /// Polls the watched client only if [`SessionMode::AppWatch`] is [`WatchState::Active`]
    /// and `now` has reached the monotonic deadline.
    pub fn poll_watch_if_due(
        &mut self,
        now: Instant,
    ) -> Option<Result<WatchTickOutcome, InspectorError>> {
        let client_id = match &self.mode {
            SessionMode::AppWatch {
                client_id,
                watch_state: WatchState::Active,
            } => *client_id,
            _ => return None,
        };
        let is_due = self.schedule.is_some_and(|s| s.is_due(now));
        if !is_due {
            return None;
        }
        Some(self.execute_watch_poll(client_id, now, true))
    }

    /// Executes an immediate watch poll for the currently selected client.
    pub fn poll_watch_now(&mut self, now: Instant) -> Result<WatchTickOutcome, InspectorError> {
        let client_id = match &self.mode {
            SessionMode::AppWatch { client_id, .. } => *client_id,
            SessionMode::AppList => {
                return Err(InspectorError::Config {
                    detail: "cannot poll watch target while in AppList mode".to_owned(),
                });
            }
        };
        self.execute_watch_poll(client_id, now, false)
    }

    fn execute_watch_poll(
        &mut self,
        client_id: u32,
        now: Instant,
        advance_schedule: bool,
    ) -> Result<WatchTickOutcome, InspectorError> {
        let elapsed_secs = self.schedule.map_or(0, |s| s.elapsed_secs(now));
        let is_local_server = self
            .last_server_info
            .as_ref()
            .is_none_or(|s| s.kind != DisplayServerKind::Unknown);

        match self.backend.poll_client_detail(client_id) {
            Ok(Some(mut detail)) => {
                let assessment =
                    self.leak_detector
                        .evaluate_client(&mut detail, elapsed_secs, is_local_server);

                let mut events = Vec::new();
                for ev in &assessment.lifecycle_events {
                    match ev {
                        WatchLifecycleEvent::OrphanedLeakDetected {
                            retained_objects,
                            pid_reused,
                            ..
                        } => events.push(TickEvent::OrphanedLeakDetected {
                            retained_objects: *retained_objects,
                            pid_reused: *pid_reused,
                        }),
                        WatchLifecycleEvent::InheritedSocketFdSuspected {
                            exited_identity,
                            current_holder,
                            ..
                        } => events.push(TickEvent::InheritedSocketFdSuspected {
                            exited_pid: exited_identity.pid,
                            holder_pid: current_holder.pid,
                        }),
                        WatchLifecycleEvent::CleanExit { .. } => {
                            events.push(TickEvent::ProcessExited);
                        }
                    }
                }

                let skipped_ticks = if advance_schedule {
                    self.schedule
                        .as_mut()
                        .map_or(0, |s| s.advance_after_poll(now))
                } else {
                    0
                };
                if skipped_ticks > 0 {
                    tracing::warn!(
                        client_id = format!("0x{client_id:08x}"),
                        skipped_ticks,
                        "slow poll exceeded watch interval; skipped missed ticks to avoid catch-up burst"
                    );
                    events.push(TickEvent::SkippedTicks {
                        count: skipped_ticks,
                    });
                }

                let ts = current_local_timestamp();
                let record =
                    self.history
                        .record_snapshot(&detail, ts.unix_secs, ts.utc_offset_secs, events);
                if let Some(baseline) = &mut self.baseline {
                    let counts: Vec<(crate::model::ResourceKind, u64)> = detail
                        .resources
                        .iter()
                        .map(|r| (r.kind.clone(), r.count))
                        .collect();
                    baseline.observe_app_sample(
                        detail.summary.total_objects,
                        detail.summary.total_estimated_bytes,
                        &counts,
                    );
                }
                self.last_error = None;

                Ok(WatchTickOutcome {
                    sequence_no: Some(record.sequence_no),
                    skipped_ticks,
                    leak_status: Some(record.leak_status),
                    lifecycle_events: assessment.lifecycle_events,
                    process_exited: false,
                })
            }
            Ok(None) => {
                let mut lifecycle_events = Vec::new();
                if let Some(ev) = self.leak_detector.record_client_vanished(client_id) {
                    lifecycle_events.push(ev);
                }
                let reason =
                    format!("client 0x{client_id:08x} exited and released its display server slot");
                let _ = self.history.annotate_latest_event(TickEvent::ProcessExited);
                self.last_disconnect_note = Some(reason.clone());
                self.mode = SessionMode::AppWatch {
                    client_id,
                    watch_state: WatchState::PausedDisconnected {
                        process_exited: true,
                        reason,
                    },
                };
                Ok(WatchTickOutcome {
                    sequence_no: None,
                    skipped_ticks: 0,
                    leak_status: None,
                    lifecycle_events,
                    process_exited: true,
                })
            }
            Err(err) => {
                let report = err.to_report(self.lang);
                let detail = err.to_string();
                let _ = self
                    .history
                    .annotate_latest_event(TickEvent::ServerDisconnected {
                        detail: Box::from(detail.as_str()),
                    });
                self.last_disconnect_note = Some(detail.clone());
                self.last_error = Some(report);
                self.mode = SessionMode::AppWatch {
                    client_id,
                    watch_state: WatchState::PausedDisconnected {
                        process_exited: false,
                        reason: detail,
                    },
                };
                Err(err)
            }
        }
    }

    /// Generates the default export filename for the currently watched application.
    #[must_use]
    pub fn default_export_filename(&self) -> String {
        let app_name = self
            .history
            .latest()
            .map(|r| r.meta.app_name.as_str())
            .unwrap_or("app");
        let ts = current_local_timestamp();
        make_default_filename(app_name, &ts)
    }

    /// Generates the default export filename for the specified [`ExportFormat`].
    #[must_use]
    pub fn default_export_filename_for_format(&self, format: ExportFormat) -> String {
        let app_name = self
            .history
            .latest()
            .map(|r| r.meta.app_name.as_str())
            .unwrap_or("app");
        let ts = current_local_timestamp();
        make_default_filename_for_format(app_name, &ts, format)
    }

    /// Generates the default `.tar.gz` diagnostic bundle filename.
    #[must_use]
    pub fn default_bundle_filename(&self) -> String {
        let app_name = self
            .history
            .latest()
            .map(|r| r.meta.app_name.as_str())
            .unwrap_or("app");
        let ts = current_local_timestamp();
        make_default_bundle_filename(app_name, &ts)
    }

    /// Builds enriched [`ExportMetadata`] reflecting server health, baseline diff, GPU, and trace.
    #[must_use]
    pub fn build_export_metadata(&self, anonymize: bool) -> ExportMetadata {
        let mut meta = ExportMetadata::now(
            self.last_server_info.clone(),
            self.watch_interval.as_secs().max(1),
        );
        meta.server_health = self.last_server_health.clone();
        meta.disconnect_note = self.last_disconnect_note.clone();
        meta.baseline_diff = self.current_app_diff();
        meta.anonymize = anonymize;
        if let (Some(latest), Some(snap)) =
            (self.history.latest(), self.list_state.snapshot.as_ref())
        {
            if let Some(detail) = snap.details_by_client.get(&latest.meta.client_id) {
                meta.latest_protocol = detail.summary.protocol;
                meta.latest_gpu_metrics = detail.gpu_metrics.clone();
                meta.latest_trace_summary = detail.trace_summary.clone();
            }
        }
        meta
    }

    /// Exports all retained history records (newest-first) atomically to a `.txt` report.
    pub fn export_history_txt(&self, path: &Path) -> Result<ExportReport, InspectorError> {
        let meta = self.build_export_metadata(false);
        export_history_txt(path, &self.history, &meta)
    }

    /// Exports all retained history records (newest-first) atomically in the requested format.
    pub fn export_history(
        &self,
        path: &Path,
        format: ExportFormat,
        anonymize: bool,
    ) -> Result<ExportReport, InspectorError> {
        let meta = self.build_export_metadata(anonymize);
        export_history(path, format, &self.history, &meta)
    }

    /// Exports a sanitized `.tar.gz` bug-report bundle containing all formats and diagnostics.
    pub fn export_diagnostic_bundle(
        &self,
        path: &Path,
        debug_logs: Vec<String>,
        anonymize: bool,
    ) -> Result<ExportReport, InspectorError> {
        let mut meta = self.build_export_metadata(anonymize);
        meta.debug_logs = debug_logs;
        export_diagnostic_bundle(path, &self.history, &meta)
    }

    /// Returns the active baseline snapshot, if any.
    #[must_use]
    pub const fn baseline(&self) -> Option<&BaselineSnapshot> {
        self.baseline.as_ref()
    }

    /// Returns whether the `Changed Only (Δ != 0)` baseline filter is active.
    #[must_use]
    pub const fn baseline_changed_only(&self) -> bool {
        self.baseline_changed_only
    }

    /// Toggles the `Changed Only (Δ != 0)` baseline filter.
    pub fn toggle_baseline_changed_only(&mut self) -> bool {
        self.baseline_changed_only = !self.baseline_changed_only;
        self.baseline_changed_only
    }

    /// Explicitly sets whether the `Changed Only (Δ != 0)` baseline filter is active.
    pub fn set_baseline_changed_only(&mut self, enabled: bool) {
        self.baseline_changed_only = enabled;
    }

    /// Captures or overwrites the baseline snapshot from the current mode (`AppList` or `AppWatch`).
    /// Returns `true` if a baseline was captured.
    pub fn capture_baseline(&mut self) -> bool {
        let ts = current_local_timestamp();
        match &self.mode {
            SessionMode::AppList => {
                if let Some(snap) = &self.list_state.snapshot {
                    self.baseline = Some(BaselineSnapshot::from_client_list(snap, &ts));
                    return true;
                }
                false
            }
            SessionMode::AppWatch { .. } => {
                if let Some(latest) = self.history.latest() {
                    let resources: Vec<BaselineResourceEntry> = latest
                        .resources
                        .iter()
                        .filter_map(|e| {
                            let kind = self.history.registry().resolve(e.type_id)?.clone();
                            Some(BaselineResourceEntry {
                                kind,
                                count: u64::from(e.count),
                                bytes: e.bytes_opt(),
                            })
                        })
                        .collect();
                    self.baseline = Some(BaselineSnapshot::from_app_summary_and_resources(
                        latest.meta.client_id,
                        latest.meta.process_identity,
                        latest.meta.app_name.clone(),
                        latest.meta.pid,
                        latest.process_status,
                        latest.total_objects,
                        latest.total_estimated_bytes,
                        latest.leak_status,
                        resources,
                        &ts,
                        Some(latest.sequence_no),
                    ));
                    return true;
                }
                false
            }
        }
    }

    /// Installs a previously loaded [`BaselineSnapshot`] directly into this session.
    pub fn set_baseline(&mut self, baseline: BaselineSnapshot) {
        self.baseline = Some(baseline);
    }

    /// Clears the active baseline snapshot and resets the `Changed Only` filter.
    pub fn clear_baseline(&mut self) {
        self.baseline = None;
        self.baseline_changed_only = false;
    }

    /// Computes a [`ListDiff`] between the active baseline and the current list snapshot.
    #[must_use]
    pub fn current_list_diff(&self) -> Option<ListDiff> {
        let baseline = self.baseline.as_ref()?;
        let snap = self.list_state.snapshot.as_ref()?;
        Some(baseline.diff_list(snap))
    }

    /// Computes an [`AppDiff`] between the active baseline and the latest watch record.
    #[must_use]
    pub fn current_app_diff(&self) -> Option<AppDiff> {
        let baseline = self.baseline.as_ref()?;
        baseline.app.as_ref()?;
        let latest = self.history.latest()?;
        let rows: Vec<crate::model::ResourceBreakdownRow> = latest
            .resources
            .iter()
            .filter_map(|e| {
                let kind = self.history.registry().resolve(e.type_id)?.clone();
                Some(crate::model::ResourceBreakdownRow {
                    kind,
                    count: u64::from(e.count),
                    bytes: e.bytes_opt(),
                    delta_count: 0,
                    delta_bytes: None,
                })
            })
            .collect();
        Some(baseline.diff_app_counts(latest.total_objects, latest.total_estimated_bytes, &rows))
    }

    /// Permanently removes strictly interior unchanged snapshots from the history queue
    /// and logs compaction metrics to the debug log buffer.
    pub fn purge_unchanged_history(&mut self) -> HistoryCompactionReport {
        let report = self.history.purge_unchanged();
        tracing::info!(
            deleted = report.deleted_count,
            remaining = report.remaining_records,
            freed_slots = report.freed_slots,
            estimated_bytes_freed = report.estimated_bytes_freed,
            purged_total = self.history.purged_unchanged_count(),
            "history buffer compacted (purged unchanged snapshots)"
        );
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MockBackend;
    use crate::model::{
        AppDetailedSnapshot, ConnectionTarget, ContainerKind, ExtensionCapabilities, PidSource,
        ProcessIdentity, ProcessStatus, ResourceBreakdownRow, ResourceKind,
    };

    fn make_server_info() -> DisplayServerInfo {
        DisplayServerInfo {
            kind: DisplayServerKind::Xorg,
            display: Some(":0".to_owned()),
            wayland_display: None,
            xdg_session_type: Some("x11".to_owned()),
            xdg_current_desktop: Some("fly".to_owned()),
            xwayland_on_demand_idle: false,
            vendor: "TestX".to_owned(),
            release_number: 12_000_000,
            protocol_version: (11, 0),
            resource_id_base: 0x0200_0000,
            resource_id_mask: 0x001f_ffff,
            extensions: ExtensionCapabilities {
                xres_version: Some((1, 2)),
                ..ExtensionCapabilities::default()
            },
            monitor_summary: None,
            timestamp: "2026-12-26 12:00:00".to_owned(),
            poll_duration_ms: 2,
            warnings: Vec::new(),
        }
    }

    fn make_detail(client_id: u32, cursors: u64) -> AppDetailedSnapshot {
        AppDetailedSnapshot {
            summary: AppResourceSummary {
                app_name: "leaky-demo".to_owned(),
                is_self: false,
                container: ContainerKind::Native,
                protocol: crate::gpu_wayland::ClientProtocol::X11,
                client_id,
                client_mask: 0x001f_ffff,
                pid: Some(500),
                process_identity: Some(ProcessIdentity {
                    pid: 500,
                    starttime_ticks: 1000,
                }),
                process_status: ProcessStatus::Running,
                total_objects: cursors + 1,
                pixmap_bytes: 1024,
                other_resource_bytes: 0,
                total_estimated_bytes: 1024,
                leak_status: LeakStatus::Ok,
                leak_reason: None,
            },
            timestamp: "2026-12-26 12:00:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("user".to_owned()),
            exe_path: None,
            cmdline: Some("leaky-demo --secret=topsecret".to_owned()),
            proc_state_char: Some('S'),
            vm_rss_bytes: Some(1024 * 1024),
            windows: Vec::new(),
            resources: vec![
                ResourceBreakdownRow {
                    kind: ResourceKind::Pixmap,
                    count: 1,
                    bytes: Some(1024),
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
    fn app_list_never_auto_refreshes_and_only_updates_manually() {
        let mut backend = MockBackend::new(ConnectionTarget::for_display(":0"));
        let d = make_detail(0x0240_0000, 3);
        let snap = ClientListSnapshot {
            server: make_server_info(),
            clients: vec![d.summary.clone()],
            details_by_client: std::collections::BTreeMap::from([(0x0240_0000, d)]),
        };
        backend.push_client_poll(Ok(snap));

        let mut controller = SessionController::new(backend, Language::En);
        assert_eq!(controller.mode(), &SessionMode::AppList);
        assert!(controller.next_poll_deadline().is_none());

        let t0 = Instant::now();
        assert!(controller
            .poll_watch_if_due(t0 + Duration::from_secs(60))
            .is_none());
        assert!(controller.list_state().snapshot.is_none());

        let res = controller.refresh_list_manual();
        assert!(res.is_ok());
        assert_eq!(controller.list_state().filtered_clients().len(), 1);
    }

    #[test]
    fn tick_schedule_skips_missed_ticks_without_catchup_storm() {
        let t0 = Instant::now();
        let mut schedule = TickSchedule::new(t0, Duration::from_secs(1));
        assert!(!schedule.is_due(t0 + Duration::from_millis(999)));
        assert!(schedule.is_due(t0 + Duration::from_secs(1)));

        // Simulate a slow poll finishing at t = 2.8s (missed t=2s tick).
        let skipped = schedule.advance_after_poll(t0 + Duration::from_millis(2_800));
        assert_eq!(skipped, 1);
        assert_eq!(schedule.total_skipped_ticks(), 1);
        // Next deadline jumps to t=3s (NOT stuck in the past at t=2s).
        assert_eq!(schedule.next_deadline(), t0 + Duration::from_secs(3));
        assert!(!schedule.is_due(t0 + Duration::from_millis(2_900)));
    }

    #[test]
    fn watch_mode_preserves_history_on_disconnect_and_clean_exit() {
        let client_id = 0x0240_0000;
        let mut backend = MockBackend::new(ConnectionTarget::for_display(":0"));
        backend.push_detail_poll(Ok(Some(make_detail(client_id, 4))));
        backend.push_detail_poll(Ok(Some(make_detail(client_id, 6))));
        backend.push_detail_poll(Err(InspectorError::ServerTimeout {
            target: ":0".to_owned(),
            timeout_ms: 3000,
        }));
        backend.push_detail_poll(Ok(None));

        let mut controller = SessionController::new(backend, Language::En);
        let t0 = Instant::now();
        assert!(controller.enter_watch(client_id, t0).is_ok());
        assert_eq!(controller.history().len(), 1);
        assert_eq!(
            controller.next_poll_deadline(),
            Some(t0 + Duration::from_secs(1))
        );

        // Before deadline: no poll.
        assert!(controller
            .poll_watch_if_due(t0 + Duration::from_millis(500))
            .is_none());

        // At t+1s: polls second snapshot.
        let r2 = controller.poll_watch_if_due(t0 + Duration::from_secs(1));
        assert!(matches!(r2, Some(Ok(_))));
        assert_eq!(controller.history().len(), 2);
        assert_eq!(
            controller.history().get(0).map(|r| r.delta_total_objects),
            Some(2)
        );

        // At t+2s: server times out -> PausedDisconnected, ALL history preserved!
        let r3 = controller.poll_watch_if_due(t0 + Duration::from_secs(2));
        assert!(matches!(r3, Some(Err(_))));
        assert_eq!(controller.history().len(), 2);
        assert!(controller.next_poll_deadline().is_none());
        assert!(matches!(
            controller.mode(),
            SessionMode::AppWatch {
                watch_state: WatchState::PausedDisconnected {
                    process_exited: false,
                    ..
                },
                ..
            }
        ));

        // Resume and receive clean exit (Ok(None)) -> PausedDisconnected(process_exited = true), history preserved!
        controller.resume_watch(t0 + Duration::from_secs(5));
        let r4 = controller.poll_watch_if_due(t0 + Duration::from_secs(6));
        assert!(matches!(
            r4,
            Some(Ok(WatchTickOutcome {
                process_exited: true,
                ..
            }))
        ));
        assert_eq!(controller.history().len(), 2);
        assert!(matches!(
            controller.mode(),
            SessionMode::AppWatch {
                watch_state: WatchState::PausedDisconnected {
                    process_exited: true,
                    ..
                },
                ..
            }
        ));
    }
}
