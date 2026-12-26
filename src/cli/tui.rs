//! Interactive `ratatui` TUI driven by the shared [`SessionController`].
//!
//! Screens:
//! - [`SessionMode::AppList`]: manual-refresh-only client table (no auto-refresh timer).
//! - [`SessionMode::AppWatch`]: 1-second monotonic auto-refresh, resource breakdown with
//!   `Δ Tick` / `Δ Session`, virtualized 10,000-record history (**newest row always first**),
//!   and `.txt` export prompt.
//! - Optional conflict picker dialog when `-a <NAME>` matches multiple clients.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use display_inspector_core::{
    current_unix_secs, discover_displays, format_bytes_compact, format_client_id,
    format_signed_i64, sanitize_display_text, t, AppListSortKey, ConnectionTarget, DebugLogBuffer,
    DiscoveredDisplay, DisplayAvailability, DisplayBackend, InspectorError, Language, LeakStatus,
    RecordSession, ResourceHistoryStats, ServerHealthLevel, SessionController, SessionMode,
    TextKey, WatchState, XidSpaceInfo,
};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use super::match_app::{format_client_badge_name, primary_window_title};
use super::render_once::{format_signed, truncate_chars};
use super::terminal::GlyphSet;

/// TUI color palette that degrades cleanly to uncolored output when `NO_COLOR` or `--color never`.
#[derive(Debug, Clone, Copy)]
pub struct TuiPalette {
    pub use_color: bool,
    pub border: Color,
    pub accent: Color,
    pub selected_bg: Color,
    pub selected_fg: Color,
    pub ok: Color,
    pub warn: Color,
    pub danger: Color,
    pub muted: Color,
}

impl TuiPalette {
    #[must_use]
    pub const fn new(use_color: bool) -> Self {
        if use_color {
            Self {
                use_color: true,
                border: Color::DarkGray,
                accent: Color::Cyan,
                selected_bg: Color::DarkGray,
                selected_fg: Color::White,
                ok: Color::Green,
                warn: Color::Yellow,
                danger: Color::Red,
                muted: Color::Gray,
            }
        } else {
            Self {
                use_color: false,
                border: Color::Reset,
                accent: Color::Reset,
                selected_bg: Color::Reset,
                selected_fg: Color::Reset,
                ok: Color::Reset,
                warn: Color::Reset,
                danger: Color::Reset,
                muted: Color::Reset,
            }
        }
    }

    #[must_use]
    pub fn leak_style(self, status: LeakStatus) -> Style {
        match status {
            LeakStatus::Ok => Style::default().fg(self.ok),
            LeakStatus::Growing => Style::default().fg(self.warn).add_modifier(Modifier::BOLD),
            LeakStatus::SuspectedLeak => Style::default()
                .fg(self.danger)
                .add_modifier(Modifier::BOLD),
            LeakStatus::OrphanedLeak => {
                if self.use_color {
                    Style::default()
                        .fg(Color::White)
                        .bg(Color::Red)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
                }
            }
        }
    }

    #[must_use]
    pub fn selected_row_style(self) -> Style {
        if self.use_color {
            Style::default()
                .bg(self.selected_bg)
                .fg(self.selected_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        }
    }
}

/// Active modal/overlay in the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiOverlay {
    None,
    Help,
    SearchInput,
    ExportPrompt {
        path: String,
    },
    ConfirmPurgeUnchanged {
        candidates: usize,
        freed_bytes: usize,
    },
    ConflictPicker {
        query: String,
        client_ids: Vec<u32>,
    },
    DisplayPicker,
}

/// Runtime options passed when starting the TUI loop.
#[derive(Debug, Clone)]
pub struct TuiOptions {
    pub use_color: bool,
    pub ascii: bool,
    pub show_debug: bool,
    pub default_output_path: Option<PathBuf>,
    pub initial_conflict: Option<(String, Vec<u32>)>,
    pub xauthority: Option<PathBuf>,
    pub initial_status: Option<String>,
    pub trace_xid: bool,
}

/// Pure UI view state separate from [`SessionController`].
#[derive(Debug)]
pub struct TuiState {
    pub palette: TuiPalette,
    pub glyphs: GlyphSet,
    pub show_debug: bool,
    pub list_table: TableState,
    pub history_table: TableState,
    pub conflict_table: TableState,
    pub display_table: TableState,
    pub discovered_displays: Vec<DiscoveredDisplay>,
    pub pending_display_switch: Option<ConnectionTarget>,
    pub xauthority: Option<PathBuf>,
    pub overlay: TuiOverlay,
    pub search_draft: String,
    pub status_message: Option<String>,
    pub default_output_path: Option<PathBuf>,
    pub should_quit: bool,
    pub follow_latest: bool,
    pub hide_unchanged: bool,
    pub record_session: Option<RecordSession>,
    pub record_unfreed_only: bool,
    pub record_auto_start: bool,
    pub record_last_error: Option<String>,
}

impl TuiState {
    #[must_use]
    pub fn new(opts: &TuiOptions) -> Self {
        let mut list_table = TableState::default();
        list_table.select(Some(0));
        let mut history_table = TableState::default();
        history_table.select(Some(0));
        let mut conflict_table = TableState::default();
        conflict_table.select(Some(0));
        let mut display_table = TableState::default();
        display_table.select(Some(0));

        let overlay = match &opts.initial_conflict {
            Some((query, ids)) if !ids.is_empty() => TuiOverlay::ConflictPicker {
                query: query.clone(),
                client_ids: ids.clone(),
            },
            _ => TuiOverlay::None,
        };

        Self {
            palette: TuiPalette::new(opts.use_color),
            glyphs: GlyphSet::new(opts.ascii),
            show_debug: opts.show_debug,
            list_table,
            history_table,
            conflict_table,
            display_table,
            discovered_displays: Vec::new(),
            pending_display_switch: None,
            xauthority: opts.xauthority.clone(),
            overlay,
            search_draft: String::new(),
            status_message: opts.initial_status.clone(),
            default_output_path: opts.default_output_path.clone(),
            should_quit: false,
            follow_latest: true,
            hide_unchanged: false,
            record_session: None,
            record_unfreed_only: true,
            record_auto_start: opts.trace_xid,
            record_last_error: None,
        }
    }
}

/// Runs the interactive TUI event loop on an already-entered `ratatui` terminal.
#[allow(dead_code)]
pub fn run_tui_loop<B: DisplayBackend>(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
    controller: &mut SessionController<B>,
    log_buffer: &DebugLogBuffer,
    opts: TuiOptions,
    shutdown: Arc<AtomicBool>,
) -> io::Result<()> {
    run_tui_loop_with_switcher(terminal, controller, log_buffer, opts, shutdown, |target| {
        Err(InspectorError::DisplayConnect {
            target: target.display_label(),
            detail: "display switching not configured for this backend".to_owned(),
        })
    })
}

/// Runs the interactive TUI event loop with live display switching support (`D`).
pub fn run_tui_loop_with_switcher<B, F>(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
    controller: &mut SessionController<B>,
    log_buffer: &DebugLogBuffer,
    opts: TuiOptions,
    shutdown: Arc<AtomicBool>,
    mut connect_fn: F,
) -> io::Result<()>
where
    B: DisplayBackend,
    F: FnMut(&ConnectionTarget) -> Result<B, InspectorError>,
{
    let mut state = TuiState::new(&opts);

    loop {
        if shutdown.load(Ordering::SeqCst) || state.should_quit {
            if let Some(mut rec) = state.record_session.take() {
                let _ = rec.stop();
            }
            break;
        }

        // Auto-start opt-in RECORD XID tracing when entering AppWatch with --trace-xid.
        if state.record_auto_start {
            if let SessionMode::AppWatch { client_id, .. } = controller.mode() {
                state.record_auto_start = false;
                let target = controller.backend_target().clone();
                start_or_report_record_trace(&mut state, &target, *client_id);
            }
        }

        // Poll watch target only when SessionController says its monotonic deadline is due.
        let now = Instant::now();
        if let Some(result) = controller.poll_watch_if_due(now) {
            match result {
                Ok(outcome) => {
                    if state.follow_latest {
                        state.history_table.select(Some(0));
                    }
                    if outcome.process_exited {
                        state.status_message = Some(
                            "Process exited — auto-refresh paused; history preserved for export."
                                .to_owned(),
                        );
                    }
                }
                Err(err) => {
                    state.status_message = Some(format!("Disconnected: {err} (history preserved)"));
                }
            }
        }

        terminal.draw(|frame| draw(frame, &mut state, controller, log_buffer))?;

        let timeout = controller
            .next_poll_deadline()
            .map(|d| d.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|| Duration::from_millis(200))
            .min(Duration::from_millis(200));

        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    handle_key_event(&mut state, controller, key, Instant::now());
                }
                Event::Resize(_, _) => {}
                _ => {}
            }
        }

        if let Some(new_target) = state.pending_display_switch.take() {
            if let Some(mut rec) = state.record_session.take() {
                let _ = rec.stop();
            }
            let label = new_target.display_label();
            match connect_fn(&new_target) {
                Ok(new_backend) => {
                    controller.replace_backend(new_backend);
                    state.list_table.select(Some(0));
                    state.history_table.select(Some(0));
                    state.follow_latest = true;
                    state.status_message = match controller.refresh_list_manual() {
                        Ok(snap) => Some(format!(
                            "Switched display to {label} ({} clients)",
                            snap.clients.len()
                        )),
                        Err(err) => Some(format!("Switched to {label}, refresh failed: {err}")),
                    };
                }
                Err(err) => {
                    state.status_message = Some(format!(
                        "Failed to switch to {label}: {}",
                        err.to_report(controller.language()).summary
                    ));
                }
            }
        }
    }

    Ok(())
}

/// Processes a single key press event against `state` and `controller`.
pub fn handle_key_event<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    key: KeyEvent,
    now: Instant,
) {
    // Ctrl+C always exits cleanly.
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        state.should_quit = true;
        return;
    }

    match state.overlay.clone() {
        TuiOverlay::Help => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?' | 'q')) {
                state.overlay = TuiOverlay::None;
            }
            return;
        }
        TuiOverlay::SearchInput => {
            handle_search_input(state, controller, key);
            return;
        }
        TuiOverlay::ExportPrompt { path } => {
            handle_export_input(state, controller, key, path);
            return;
        }
        TuiOverlay::ConfirmPurgeUnchanged { .. } => {
            handle_confirm_purge_input(state, controller, key);
            return;
        }
        TuiOverlay::ConflictPicker { client_ids, .. } => {
            handle_conflict_picker(state, controller, key, &client_ids, now);
            return;
        }
        TuiOverlay::DisplayPicker => {
            handle_display_picker(state, key);
            return;
        }
        TuiOverlay::None => {}
    }

    // Global shortcuts
    match key.code {
        KeyCode::Char('q') => {
            state.should_quit = true;
            return;
        }
        KeyCode::Char('d') => {
            state.show_debug = !state.show_debug;
            return;
        }
        KeyCode::Char('D') => {
            state.discovered_displays = discover_displays();
            let current_idx = state
                .discovered_displays
                .iter()
                .position(|d| d.is_current)
                .unwrap_or(0);
            state
                .display_table
                .select(if state.discovered_displays.is_empty() {
                    None
                } else {
                    Some(current_idx)
                });
            state.overlay = TuiOverlay::DisplayPicker;
            return;
        }
        KeyCode::Char('b') => {
            if controller.capture_baseline() {
                if let Some(base) = controller.baseline() {
                    state.status_message = Some(format!("Baseline set: {}", base.timestamp));
                }
            } else {
                state.status_message = Some("No snapshot available for baseline".to_owned());
            }
            return;
        }
        KeyCode::Char('B') => {
            if controller.baseline().is_some() {
                controller.clear_baseline();
                state.status_message = Some("Baseline cleared".to_owned());
            }
            return;
        }
        KeyCode::Char('f') => {
            if controller.baseline().is_some() {
                let on = controller.toggle_baseline_changed_only();
                state.status_message = Some(if on {
                    "Filter: changed only (Δ != 0)".to_owned()
                } else {
                    "Filter: show all rows".to_owned()
                });
            } else {
                state.status_message = Some("Set a baseline first with 'b'".to_owned());
            }
            return;
        }
        KeyCode::Char('?') => {
            state.overlay = TuiOverlay::Help;
            return;
        }
        _ => {}
    }

    match controller.mode() {
        SessionMode::AppList => handle_app_list_key(state, controller, key, now),
        SessionMode::AppWatch { .. } => handle_app_watch_key(state, controller, key, now),
    }
}

fn handle_search_input<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    key: KeyEvent,
) {
    match key.code {
        KeyCode::Esc => {
            state.overlay = TuiOverlay::None;
        }
        KeyCode::Enter => {
            controller.list_state_mut().search_query = state.search_draft.clone();
            state.list_table.select(Some(0));
            state.overlay = TuiOverlay::None;
        }
        KeyCode::Backspace => {
            state.search_draft.pop();
            controller.list_state_mut().search_query = state.search_draft.clone();
            state.list_table.select(Some(0));
        }
        KeyCode::Char(ch) => {
            state.search_draft.push(ch);
            controller.list_state_mut().search_query = state.search_draft.clone();
            state.list_table.select(Some(0));
        }
        _ => {}
    }
}

fn handle_export_input<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    key: KeyEvent,
    mut path: String,
) {
    match key.code {
        KeyCode::Esc => {
            state.overlay = TuiOverlay::None;
            state.status_message = Some("Export cancelled.".to_owned());
        }
        KeyCode::Enter => {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                state.status_message = Some("Export path cannot be empty.".to_owned());
                state.overlay = TuiOverlay::None;
                return;
            }
            let target = PathBuf::from(trimmed);
            match controller.export_history_txt(&target) {
                Ok(report) => {
                    state.status_message = Some(format!(
                        "Saved {} record(s) to {}",
                        report.records_written,
                        report.path.display()
                    ));
                }
                Err(err) => {
                    state.status_message = Some(format!("Export failed: {err}"));
                }
            }
            state.overlay = TuiOverlay::None;
        }
        KeyCode::Backspace => {
            path.pop();
            state.overlay = TuiOverlay::ExportPrompt { path };
        }
        KeyCode::Char(ch) => {
            path.push(ch);
            state.overlay = TuiOverlay::ExportPrompt { path };
        }
        _ => {}
    }
}

fn handle_conflict_picker<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    key: KeyEvent,
    client_ids: &[u32],
    now: Instant,
) {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            state.overlay = TuiOverlay::None;
            state.status_message = Some("Selection cancelled.".to_owned());
        }
        KeyCode::Up | KeyCode::Char('k') => {
            move_table_selection(&mut state.conflict_table, client_ids.len(), -1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            move_table_selection(&mut state.conflict_table, client_ids.len(), 1);
        }
        KeyCode::Char(d @ '1'..='9') => {
            let idx = (d as u8 - b'1') as usize;
            if let Some(&cid) = client_ids.get(idx) {
                state.overlay = TuiOverlay::None;
                enter_watch_and_notify(state, controller, cid, now);
            }
        }
        KeyCode::Enter => {
            let idx = state.conflict_table.selected().unwrap_or(0);
            if let Some(&cid) = client_ids.get(idx) {
                state.overlay = TuiOverlay::None;
                enter_watch_and_notify(state, controller, cid, now);
            }
        }
        _ => {}
    }
}

fn handle_app_list_key<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    key: KeyEvent,
    now: Instant,
) {
    let row_count = controller.list_state().filtered_clients().len();
    match key.code {
        KeyCode::Char('r') | KeyCode::F(5) => match controller.refresh_list_manual() {
            Ok(snap) => {
                state.status_message = Some(format!(
                    "Refreshed {} client(s) in {} ms.",
                    snap.clients.len(),
                    snap.server.poll_duration_ms
                ));
                clamp_table_selection(
                    &mut state.list_table,
                    controller.list_state().filtered_clients().len(),
                );
            }
            Err(err) => {
                state.status_message = Some(format!("Refresh failed: {err}"));
            }
        },
        KeyCode::Up | KeyCode::Char('k') => {
            move_table_selection(&mut state.list_table, row_count, -1)
        }
        KeyCode::Down | KeyCode::Char('j') => {
            move_table_selection(&mut state.list_table, row_count, 1)
        }
        KeyCode::PageUp => move_table_selection(&mut state.list_table, row_count, -10),
        KeyCode::PageDown => move_table_selection(&mut state.list_table, row_count, 10),
        KeyCode::Home => {
            if row_count > 0 {
                state.list_table.select(Some(0));
            }
        }
        KeyCode::End => {
            if row_count > 0 {
                state.list_table.select(Some(row_count - 1));
            }
        }
        KeyCode::Char('/') => {
            state.search_draft = controller.list_state().search_query.clone();
            state.overlay = TuiOverlay::SearchInput;
        }
        KeyCode::Char('l') => {
            let ls = controller.list_state_mut();
            ls.leaks_only = !ls.leaks_only;
            ls.hide_self = ls.leaks_only;
            let on = ls.leaks_only;
            state.list_table.select(Some(0));
            state.status_message = Some(if on {
                "Filter: leaks/orphans only ([self] excluded).".to_owned()
            } else {
                "Filter: showing all clients.".to_owned()
            });
        }
        KeyCode::Char('s') => {
            let ls = controller.list_state_mut();
            ls.sort_key = next_sort_key(ls.sort_key);
            state.status_message = Some(format!("Sort column: {}", sort_key_label(ls.sort_key)));
        }
        KeyCode::Char('S') => {
            let ls = controller.list_state_mut();
            ls.sort_descending = !ls.sort_descending;
            let order = if ls.sort_descending { "desc" } else { "asc" };
            state.status_message = Some(format!("Sort order: {order}"));
        }
        KeyCode::Enter => {
            let cid = {
                let rows = controller.list_state().filtered_clients();
                state
                    .list_table
                    .selected()
                    .and_then(|i| rows.get(i))
                    .map(|c| c.client_id)
            };
            if let Some(client_id) = cid {
                enter_watch_and_notify(state, controller, client_id, now);
            }
        }
        _ => {}
    }
}

fn handle_confirm_purge_input<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    key: KeyEvent,
) {
    match key.code {
        KeyCode::Esc | KeyCode::Char('n' | 'N' | 'q') => {
            state.overlay = TuiOverlay::None;
            state.status_message = Some("Purge cancelled.".to_owned());
        }
        KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
            let prev_seq = selected_history_sequence(state, controller);
            let report = controller.purge_unchanged_history();
            state.overlay = TuiOverlay::None;
            remap_tui_history_selection(state, controller, prev_seq);
            state.status_message = Some(format!(
                "Deleted {} unchanged snapshot(s) — {} / {} free slots (~{} freed).",
                report.deleted_count,
                report.freed_slots,
                controller.history().max_records(),
                format_bytes_compact(report.estimated_bytes_freed as u64)
            ));
        }
        _ => {}
    }
}

fn selected_history_sequence<B: DisplayBackend>(
    state: &TuiState,
    controller: &SessionController<B>,
) -> Option<u64> {
    let visible = controller.history().visible_indices(state.hide_unchanged);
    let vis_idx = state.history_table.selected()?;
    let hist_idx = visible.get(vis_idx).copied()?;
    controller.history().get(hist_idx).map(|r| r.sequence_no)
}

fn remap_tui_history_selection<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &SessionController<B>,
    prev_seq: Option<u64>,
) {
    let visible = controller.history().visible_indices(state.hide_unchanged);
    if visible.is_empty() {
        state.history_table.select(None);
        state.follow_latest = true;
        return;
    }
    let next_vis_idx = prev_seq
        .and_then(|seq| controller.history().find_index_by_sequence(seq))
        .and_then(|hist_idx| visible.iter().position(|&i| i == hist_idx))
        .unwrap_or(0);
    state.history_table.select(Some(next_vis_idx));
    state.follow_latest = next_vis_idx == 0;
}

fn handle_app_watch_key<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    key: KeyEvent,
    now: Instant,
) {
    let visible_len = controller
        .history()
        .visible_indices(state.hide_unchanged)
        .len();
    match key.code {
        KeyCode::Esc | KeyCode::Backspace => {
            if let Some(mut rec) = state.record_session.take() {
                let _ = rec.stop();
            }
            state.record_last_error = None;
            controller.exit_watch();
            state.hide_unchanged = false;
            state.status_message =
                Some("Returned to application list (manual refresh).".to_owned());
        }
        KeyCode::Char('t') => {
            if let Some(mut rec) = state.record_session.take() {
                let elapsed = rec.stop();
                state.status_message = Some(format!(
                    "RECORD XID trace stopped in {} ms.",
                    elapsed.as_millis()
                ));
            } else if let SessionMode::AppWatch { client_id, .. } = controller.mode() {
                let target = controller.backend_target().clone();
                start_or_report_record_trace(state, &target, *client_id);
            }
        }
        KeyCode::Char('u') => {
            state.record_unfreed_only = !state.record_unfreed_only;
            state.status_message = Some(if state.record_unfreed_only {
                "RECORD filter: UNFREED XIDs only.".to_owned()
            } else {
                "RECORD filter: showing all Create*/Free* events.".to_owned()
            });
        }
        KeyCode::Char('p') | KeyCode::Char(' ') => {
            let is_active = matches!(
                controller.mode(),
                SessionMode::AppWatch {
                    watch_state: WatchState::Active,
                    ..
                }
            );
            if is_active {
                controller.pause_watch();
                state.status_message = Some("Auto-refresh paused.".to_owned());
            } else {
                controller.resume_watch(now);
                state.status_message = Some("Auto-refresh resumed (1s monotonic).".to_owned());
            }
        }
        KeyCode::Char('r') | KeyCode::F(5) => {
            if let Err(err) = controller.poll_watch_now(now) {
                state.status_message = Some(format!("Poll failed: {err}"));
            } else if state.follow_latest {
                state.history_table.select(Some(0));
            }
        }
        KeyCode::Char('c') => {
            let prev_seq = selected_history_sequence(state, controller);
            state.hide_unchanged = !state.hide_unchanged;
            remap_tui_history_selection(state, controller, prev_seq);
            let total = controller.history().len();
            let shown = controller
                .history()
                .visible_indices(state.hide_unchanged)
                .len();
            let hidden = total.saturating_sub(shown);
            state.status_message = Some(if state.hide_unchanged {
                format!(
                    "Filter: CHANGED ONLY ({shown}/{total} shown, {hidden} unchanged hidden; press [c] to show all)."
                )
            } else {
                format!("Filter OFF: showing all {total} snapshot(s).")
            });
        }
        KeyCode::Char('X') => {
            let stats = controller.history().unchanged_stats();
            if stats.purgeable_count == 0 {
                state.status_message =
                    Some("Queue already compact: 0 unchanged snapshots to delete.".to_owned());
            } else {
                state.overlay = TuiOverlay::ConfirmPurgeUnchanged {
                    candidates: stats.purgeable_count,
                    freed_bytes: stats.estimated_bytes_freed,
                };
            }
        }
        KeyCode::Char('w') | KeyCode::Char('e') => {
            let default_path = state
                .default_output_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| controller.default_export_filename());
            state.overlay = TuiOverlay::ExportPrompt { path: default_path };
        }
        KeyCode::Up | KeyCode::Char('k') => {
            move_table_selection(&mut state.history_table, visible_len, -1);
            state.follow_latest = state.history_table.selected() == Some(0);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            move_table_selection(&mut state.history_table, visible_len, 1);
            state.follow_latest = state.history_table.selected() == Some(0);
        }
        KeyCode::PageUp => {
            move_table_selection(&mut state.history_table, visible_len, -10);
            state.follow_latest = state.history_table.selected() == Some(0);
        }
        KeyCode::PageDown => {
            move_table_selection(&mut state.history_table, visible_len, 10);
            state.follow_latest = state.history_table.selected() == Some(0);
        }
        KeyCode::Home => {
            if visible_len > 0 {
                state.history_table.select(Some(0));
                state.follow_latest = true;
            }
        }
        KeyCode::End if visible_len > 0 => {
            state.history_table.select(Some(visible_len - 1));
            state.follow_latest = false;
        }
        _ => {}
    }
}

fn enter_watch_and_notify<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    client_id: u32,
    now: Instant,
) {
    state.history_table.select(Some(0));
    state.follow_latest = true;
    match controller.enter_watch(client_id, now) {
        Ok(outcome) => {
            if outcome.process_exited {
                state.status_message = Some(format!(
                    "Client {} already exited.",
                    format_client_id(client_id)
                ));
            } else {
                state.status_message = Some(format!(
                    "Watching {} (1s auto-refresh).",
                    format_client_id(client_id)
                ));
            }
        }
        Err(err) => {
            state.status_message = Some(format!("Failed to inspect client: {err}"));
        }
    }
}

fn move_table_selection(table: &mut TableState, len: usize, delta: isize) {
    if len == 0 {
        table.select(None);
        return;
    }
    let current = table.selected().unwrap_or(0).min(len - 1) as isize;
    let next = (current + delta).clamp(0, len as isize - 1) as usize;
    table.select(Some(next));
}

fn clamp_table_selection(table: &mut TableState, len: usize) {
    if len == 0 {
        table.select(None);
    } else {
        let idx = table.selected().unwrap_or(0).min(len - 1);
        table.select(Some(idx));
    }
}

const fn next_sort_key(current: AppListSortKey) -> AppListSortKey {
    match current {
        AppListSortKey::LeakStatus => AppListSortKey::TotalObjects,
        AppListSortKey::TotalObjects => AppListSortKey::MemoryBytes,
        AppListSortKey::MemoryBytes => AppListSortKey::AppName,
        AppListSortKey::AppName => AppListSortKey::Pid,
        AppListSortKey::Pid => AppListSortKey::ClientId,
        AppListSortKey::ClientId => AppListSortKey::LeakStatus,
    }
}

const fn sort_key_label(key: AppListSortKey) -> &'static str {
    match key {
        AppListSortKey::AppName => "App",
        AppListSortKey::Pid => "PID",
        AppListSortKey::ClientId => "Client ID",
        AppListSortKey::TotalObjects => "Objects",
        AppListSortKey::MemoryBytes => "Memory",
        AppListSortKey::LeakStatus => "Leak",
    }
}

/// Renders one complete frame of the TUI (pure & testable with `ratatui::backend::TestBackend`).
pub fn draw<B: DisplayBackend>(
    frame: &mut Frame<'_>,
    state: &mut TuiState,
    controller: &SessionController<B>,
    log_buffer: &DebugLogBuffer,
) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    match controller.mode() {
        SessionMode::AppList => draw_app_list(frame, area, state, controller, log_buffer),
        SessionMode::AppWatch { watch_state, .. } => {
            draw_app_watch(frame, area, state, controller, log_buffer, watch_state)
        }
    }

    // Overlays
    match &state.overlay {
        TuiOverlay::None => {}
        TuiOverlay::Help => draw_help_overlay(frame, area, state),
        TuiOverlay::SearchInput => draw_prompt_overlay(
            frame,
            area,
            state,
            "Filter Applications (Enter apply, Esc close)",
            &state.search_draft,
        ),
        TuiOverlay::ExportPrompt { path } => draw_prompt_overlay(
            frame,
            area,
            state,
            "Export All History (.txt) — Enter save, Esc cancel",
            path,
        ),
        TuiOverlay::ConfirmPurgeUnchanged {
            candidates,
            freed_bytes,
        } => {
            let candidates = *candidates;
            let freed_bytes = *freed_bytes;
            draw_confirm_purge_overlay(frame, area, state, candidates, freed_bytes);
        }
        TuiOverlay::ConflictPicker { query, client_ids } => {
            let query = query.clone();
            let client_ids = client_ids.clone();
            draw_conflict_overlay(frame, area, state, controller, &query, &client_ids);
        }
        TuiOverlay::DisplayPicker => {
            draw_display_picker_overlay(frame, area, state);
        }
    }
}

fn draw_app_list<B: DisplayBackend>(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &mut TuiState,
    controller: &SessionController<B>,
    log_buffer: &DebugLogBuffer,
) {
    let compact = area.width < 60 || area.height < 18;
    let debug_height = if state.show_debug && area.height >= 16 {
        5
    } else {
        0
    };
    let header_height = if compact { 2 } else { 5 };
    let status_height = 2;

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height),
            Constraint::Min(3),
            Constraint::Length(debug_height),
            Constraint::Length(status_height),
        ])
        .split(area);

    // Header
    let ls = controller.list_state();
    let server_kind = controller
        .last_server_info()
        .map_or("Disconnected", |s| s.kind.as_str());
    let display = controller
        .last_server_info()
        .and_then(|s| s.display.as_deref())
        .unwrap_or("<none>");
    let ts_text = ls
        .timestamp
        .as_ref()
        .map_or("----/--/-- --:--:--", |t| t.local_formatted.as_str());
    let all_clients = ls.snapshot.as_ref().map_or(0, |s| s.clients.len());
    let total_objects: u64 = ls
        .snapshot
        .as_ref()
        .map_or(0, |s| s.clients.iter().map(|c| c.total_objects).sum());
    let total_mem: u64 = ls.snapshot.as_ref().map_or(0, |s| {
        s.clients.iter().map(|c| c.total_estimated_bytes).sum()
    });
    let leak_count = ls.snapshot.as_ref().map_or(0, |s| {
        s.clients
            .iter()
            .filter(|c| !c.is_self && c.leak_status != LeakStatus::Ok)
            .count()
    });

    let header_line1 = if compact {
        format!("{server_kind} {display} | {ts_text}")
    } else if area.width < 100 {
        format!("{server_kind} ({display}) | {ts_text} | C:{all_clients} O:{total_objects} M:{} L:{leak_count}", format_bytes_compact(total_mem))
    } else {
        format!(
            "display-inspector | {server_kind} ({display}) | Snapshot: {ts_text} | Clients: {all_clients} | Obj: {total_objects} | Mem: {} | Leaks: {leak_count}",
            format_bytes_compact(total_mem)
        )
    };
    let sort_arrow = if ls.sort_descending {
        state.glyphs.arrow_down
    } else {
        state.glyphs.arrow_up
    };
    let filter_tag = if ls.search_query.is_empty() {
        String::new()
    } else {
        format!(" | Filter: '{}'", ls.search_query)
    };
    let leaks_tag = if ls.leaks_only { " | LEAKS-ONLY" } else { "" };
    let list_diff = controller.current_list_diff();
    let changed_only = controller.baseline_changed_only();
    let baseline_tag = controller
        .baseline()
        .map(|b| {
            let elapsed = b.format_elapsed(current_unix_secs());
            let filter = if changed_only { " [Δ≠0]" } else { "" };
            format!(" | Baseline: {} (elapsed: {elapsed}){filter}", b.timestamp)
        })
        .unwrap_or_default();
    let header_line2 = format!(
        "Sort: {} {sort_arrow}{filter_tag}{leaks_tag}{baseline_tag}",
        sort_key_label(ls.sort_key)
    );

    let health = controller.last_server_health();
    let health_line = health.map(|h| {
        let color = match h.level {
            ServerHealthLevel::Healthy => state.palette.ok,
            ServerHealthLevel::Warning => state.palette.warn,
            ServerHealthLevel::Critical => state.palette.danger,
        };
        Line::from(Span::styled(
            h.format_compact_header(),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ))
    });

    let header_block = bordered_block("Clients", state);
    let header_text = if compact {
        vec![Line::from(header_line1)]
    } else {
        let mut lines = vec![Line::from(Span::styled(
            header_line1,
            Style::default()
                .fg(state.palette.accent)
                .add_modifier(Modifier::BOLD),
        ))];
        if let Some(hl) = health_line {
            lines.push(hl);
        }
        lines.push(Line::from(header_line2));
        lines
    };
    frame.render_widget(
        Paragraph::new(header_text)
            .block(header_block)
            .wrap(Wrap { trim: true }),
        chunks[0],
    );

    // Table
    let filtered: Vec<_> = ls
        .filtered_clients()
        .into_iter()
        .filter(|c| {
            if !changed_only {
                return true;
            }
            match &list_diff {
                Some(d) => d.find_for_client(c).is_some_and(|r| r.status.is_changed()),
                None => true,
            }
        })
        .collect();
    clamp_table_selection(&mut state.list_table, filtered.len());

    let table_block = bordered_block("Applications", state);
    if compact {
        let header = Row::new(vec!["App", "Obj", "Leak"])
            .style(Style::default().add_modifier(Modifier::BOLD));
        let rows: Vec<Row<'_>> = filtered
            .iter()
            .map(|c| {
                let name = truncate_chars(&sanitize_display_text(&c.app_name), 16);
                let leak = Cell::from(truncate_chars(c.leak_status.as_str(), 10))
                    .style(state.palette.leak_style(c.leak_status));
                Row::new(vec![
                    Cell::from(name),
                    Cell::from(c.total_objects.to_string()),
                    leak,
                ])
            })
            .collect();
        let table = Table::new(
            rows,
            [
                Constraint::Min(10),
                Constraint::Length(7),
                Constraint::Length(12),
            ],
        )
        .header(header)
        .block(table_block)
        .row_highlight_style(state.palette.selected_row_style());
        frame.render_stateful_widget(table, chunks[1], &mut state.list_table);
    } else if area.width < 100 {
        let header = Row::new(vec![
            "App Name",
            "PID",
            "Client ID",
            "Obj",
            "Memory",
            "Leak Status",
        ])
        .style(
            Style::default()
                .fg(state.palette.accent)
                .add_modifier(Modifier::BOLD),
        );
        let rows: Vec<Row<'_>> = filtered
            .iter()
            .map(|c| {
                let name = sanitize_display_text(&format_client_badge_name(c));
                let pid = c.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
                let leak_text = format_leak_badge(c.leak_status, state.glyphs);
                Row::new(vec![
                    Cell::from(name),
                    Cell::from(pid),
                    Cell::from(format_client_id(c.client_id)),
                    Cell::from(c.total_objects.to_string()),
                    Cell::from(format_bytes_compact(c.total_estimated_bytes)),
                    Cell::from(leak_text).style(state.palette.leak_style(c.leak_status)),
                ])
            })
            .collect();
        let table = Table::new(
            rows,
            [
                Constraint::Min(16),
                Constraint::Length(7),
                Constraint::Length(10),
                Constraint::Length(6),
                Constraint::Length(9),
                Constraint::Length(14),
            ],
        )
        .header(header)
        .block(table_block)
        .row_highlight_style(state.palette.selected_row_style())
        .highlight_symbol(state.glyphs.marker_selected);
        frame.render_stateful_widget(table, chunks[1], &mut state.list_table);
    } else {
        let d_lbl = state.glyphs.delta_label;
        let has_base = list_diff.is_some();
        let header = if has_base {
            Row::new(vec![
                "App Name".to_owned(),
                "PID".to_owned(),
                "Client ID".to_owned(),
                "Status".to_owned(),
                "Base".to_owned(),
                "Objects".to_owned(),
                format!("{d_lbl} vs Base"),
                "Memory".to_owned(),
                "Leak Status".to_owned(),
            ])
        } else {
            Row::new(vec![
                "App Name".to_owned(),
                "PID".to_owned(),
                "Client ID".to_owned(),
                "Status".to_owned(),
                "Objects".to_owned(),
                "Memory".to_owned(),
                "Leak Status".to_owned(),
            ])
        }
        .style(
            Style::default()
                .fg(state.palette.accent)
                .add_modifier(Modifier::BOLD),
        );
        let rows: Vec<Row<'_>> = filtered
            .iter()
            .map(|c| {
                let name = sanitize_display_text(&format_client_badge_name(c));
                let pid = c.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
                let leak_text = format_leak_badge(c.leak_status, state.glyphs);
                if let Some(diff) = &list_diff {
                    let row_diff = diff.find_for_client(c);
                    let base_str =
                        row_diff.map_or_else(|| "-".to_owned(), |r| r.base_objects.to_string());
                    let delta_val = row_diff.map_or(0, |r| r.delta_objects);
                    let delta_str = row_diff.map_or_else(
                        || "+NEW".to_owned(),
                        |r| {
                            if r.base_leak_status.is_none() {
                                format!("+NEW ({})", format_signed_i64(r.delta_objects))
                            } else {
                                format_signed_i64(r.delta_objects)
                            }
                        },
                    );
                    let delta_style = if delta_val > 0 {
                        Style::default()
                            .fg(state.palette.warn)
                            .add_modifier(Modifier::BOLD)
                    } else if delta_val < 0 {
                        Style::default().fg(state.palette.ok)
                    } else {
                        Style::default()
                    };
                    Row::new(vec![
                        Cell::from(name),
                        Cell::from(pid),
                        Cell::from(format_client_id(c.client_id)),
                        Cell::from(c.process_status.as_str()),
                        Cell::from(base_str),
                        Cell::from(c.total_objects.to_string()),
                        Cell::from(delta_str).style(delta_style),
                        Cell::from(format_bytes_compact(c.total_estimated_bytes)),
                        Cell::from(leak_text).style(state.palette.leak_style(c.leak_status)),
                    ])
                } else {
                    Row::new(vec![
                        Cell::from(name),
                        Cell::from(pid),
                        Cell::from(format_client_id(c.client_id)),
                        Cell::from(c.process_status.as_str()),
                        Cell::from(c.total_objects.to_string()),
                        Cell::from(format_bytes_compact(c.total_estimated_bytes)),
                        Cell::from(leak_text).style(state.palette.leak_style(c.leak_status)),
                    ])
                }
            })
            .collect();
        let widths: Vec<Constraint> = if has_base {
            vec![
                Constraint::Min(18),
                Constraint::Length(7),
                Constraint::Length(11),
                Constraint::Length(14),
                Constraint::Length(7),
                Constraint::Length(8),
                Constraint::Length(11),
                Constraint::Length(10),
                Constraint::Length(16),
            ]
        } else {
            vec![
                Constraint::Min(20),
                Constraint::Length(7),
                Constraint::Length(11),
                Constraint::Length(16),
                Constraint::Length(8),
                Constraint::Length(10),
                Constraint::Length(16),
            ]
        };
        let table = Table::new(rows, widths)
            .header(header)
            .block(table_block)
            .row_highlight_style(state.palette.selected_row_style())
            .highlight_symbol(state.glyphs.marker_selected);
        frame.render_stateful_widget(table, chunks[1], &mut state.list_table);
    }

    if debug_height > 0 {
        let xid_summary = controller
            .last_server_health()
            .map(|h| h.format_debug_line());
        draw_debug_panel_with_summary(
            frame,
            chunks[2],
            state,
            controller.language(),
            log_buffer,
            xid_summary.as_deref(),
        );
    }

    // Status bar
    let default_status = if state.glyphs.ascii {
        "Manual refresh OFF-timer -- press [r] / [F5] to refresh"
    } else {
        "Manual refresh OFF-timer — press [r] / [F5] to refresh"
    };
    let status_text = state.status_message.as_deref().unwrap_or(default_status);
    let keys_hint = if compact {
        "r:ref Enter:watch q:quit"
    } else {
        "r/F5:Refresh  Enter:Watch  /:Filter  l:Leaks  s/S:Sort  d:Debug  ?:Help  q:Quit"
    };
    let footer = vec![
        Line::from(Span::styled(
            status_text,
            Style::default().fg(state.palette.warn),
        )),
        Line::from(Span::styled(
            keys_hint,
            Style::default().fg(state.palette.muted),
        )),
    ];
    frame.render_widget(Paragraph::new(footer), chunks[3]);
}

fn draw_app_watch<B: DisplayBackend>(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &mut TuiState,
    controller: &SessionController<B>,
    log_buffer: &DebugLogBuffer,
    watch_state: &WatchState,
) {
    let compact = area.width < 60 || area.height < 18;
    let history = controller.history();
    let visible_indices = history.visible_indices(state.hide_unchanged);
    let visible_len = visible_indices.len();
    clamp_table_selection(&mut state.history_table, visible_len);
    let selected_vis_idx = state.history_table.selected().unwrap_or(0);
    let selected_idx = visible_indices.get(selected_vis_idx).copied().unwrap_or(0);
    let selected_rec = history.get(selected_idx);

    let is_orphan = selected_rec.is_some_and(|r| r.leak_status == LeakStatus::OrphanedLeak);
    let banner_height = if is_orphan { 2 } else { 0 };
    let debug_height = if state.show_debug && area.height >= 20 {
        4
    } else {
        0
    };
    let top_bar_height = if compact { 2 } else { 3 };
    let card_height = if compact { 0 } else { 4 };
    let status_height = 2;

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(top_bar_height),
            Constraint::Length(banner_height),
            Constraint::Length(card_height),
            Constraint::Min(6),
            Constraint::Length(debug_height),
            Constraint::Length(status_height),
        ])
        .split(area);

    // Top watch status bar
    let mode_label = match watch_state {
        WatchState::Active => "LIVE",
        WatchState::PausedByUser => "PAUSED",
        WatchState::PausedDisconnected { .. } => "DISCONNECTED",
    };
    let latest_ts = history
        .latest()
        .map_or_else(|| "----/--/-- --:--:--".to_owned(), |r| r.local_timestamp());
    let app_name = history
        .latest()
        .map(|r| sanitize_display_text(&r.meta.app_name))
        .unwrap_or_else(|| "<loading>".to_owned());

    let app_diff = controller.current_app_diff();
    let changed_only = controller.baseline_changed_only();
    let baseline_tag = controller
        .baseline()
        .map(|b| {
            let elapsed = b.format_elapsed(current_unix_secs());
            let filter = if changed_only { " [Δ≠0]" } else { "" };
            format!(" | Baseline: {} (elapsed: {elapsed}){filter}", b.timestamp)
        })
        .unwrap_or_default();
    let top_line = format!(
        "Auto-refresh: 1s ({mode_label}) | Records: {} / {} | Latest: {latest_ts}{baseline_tag}",
        history.len(),
        history.max_records()
    );
    let top_title = format!("Watch: {app_name}");
    let top_block = bordered_block(&top_title, state);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            top_line,
            Style::default()
                .fg(state.palette.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .block(top_block)
        .wrap(Wrap { trim: true }),
        chunks[0],
    );

    // Orphan leak banner
    if is_orphan {
        let count = selected_rec.map_or(0, |r| r.total_objects);
        let banner_text = format!(
            "{} ORPHANED POST-EXIT LEAK: process exited, {count} object(s) retained by server!",
            state.glyphs.marker_orphan
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                banner_text,
                state.palette.leak_style(LeakStatus::OrphanedLeak),
            )))
            .block(bordered_block("ALERT", state))
            .wrap(Wrap { trim: true }),
            chunks[1],
        );
    }

    // Process & windows card
    if card_height > 0 {
        let card_lines = if let Some(rec) = selected_rec {
            let m = &rec.meta;
            let pid_str = m.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
            let titles = if m.window_titles.is_empty() {
                "<no titled windows>".to_owned()
            } else {
                sanitize_display_text(&m.window_titles.join(" | "))
            };
            vec![
                Line::from(format!(
                    "Client ID: {} | PID: {pid_str} ({}) | Status: {} | Objects: {} | Mem: {}",
                    format_client_id(m.client_id),
                    m.pid_source.as_str(),
                    rec.process_status.as_str(),
                    rec.total_objects,
                    format_bytes_compact(rec.total_estimated_bytes),
                )),
                Line::from(format!(
                    "Windows: {}",
                    truncate_chars(&titles, area.width.saturating_sub(14) as usize)
                )),
            ]
        } else {
            vec![Line::from("Waiting for first snapshot...")]
        };
        frame.render_widget(
            Paragraph::new(card_lines).block(bordered_block("Process", state)),
            chunks[2],
        );
    }

    // Middle split: resource breakdown + virtualized newest-first history (10,000 records)
    let middle_constraints = if compact {
        [Constraint::Percentage(45), Constraint::Percentage(55)]
    } else {
        [Constraint::Percentage(48), Constraint::Percentage(52)]
    };
    let mid_dir = if area.width >= 96 {
        Direction::Horizontal
    } else {
        Direction::Vertical
    };
    let mid_chunks = Layout::default()
        .direction(mid_dir)
        .constraints(middle_constraints)
        .split(chunks[3]);

    // Resource breakdown table for selected historical row
    let deltas = history.resource_deltas_at(selected_idx);
    let summary_stats = history.resource_summary();
    let res_title = if selected_idx == 0 {
        "Resources (Latest)".to_owned()
    } else {
        let ts = selected_rec
            .map(|r| r.local_timestamp())
            .unwrap_or_default();
        format!("Resources (Row {} @ {ts})", selected_idx + 1)
    };
    let d_lbl = state.glyphs.delta_label;
    let has_app_diff = app_diff.is_some();
    let res_header = if has_app_diff {
        Row::new(vec![
            "Type".to_owned(),
            "Base".to_owned(),
            "Count".to_owned(),
            format!("{d_lbl} Base"),
            format!("{d_lbl} Tick"),
            "Bytes".to_owned(),
        ])
    } else {
        Row::new(vec![
            "Type".to_owned(),
            "Count".to_owned(),
            "Bytes".to_owned(),
            format!("{d_lbl} Tick"),
            format!("{d_lbl} Sess"),
        ])
    }
    .style(
        Style::default()
            .fg(state.palette.accent)
            .add_modifier(Modifier::BOLD),
    );
    let res_rows: Vec<Row<'_>> = if let Some(diff) = &app_diff {
        diff.filtered_rows(changed_only)
            .into_iter()
            .map(|r| {
                let tick_d = history
                    .registry()
                    .lookup(&r.kind)
                    .and_then(|id| deltas.iter().find(|d| d.type_id == id))
                    .map_or(0, |d| d.delta_count);
                let row_style = if r.unreclaimed_growth {
                    Style::default()
                        .fg(state.palette.warn)
                        .add_modifier(Modifier::BOLD)
                } else if r.net_delta < 0 {
                    Style::default().fg(state.palette.ok)
                } else {
                    Style::default()
                };
                Row::new(vec![
                    Cell::from(r.kind.as_str().to_owned()),
                    Cell::from(r.base_count.to_string()),
                    Cell::from(r.current_count.to_string()),
                    Cell::from(format_signed_i64(r.net_delta)),
                    Cell::from(format_signed(tick_d)),
                    Cell::from(
                        r.current_bytes
                            .map_or_else(|| "-".to_owned(), format_bytes_compact),
                    ),
                ])
                .style(row_style)
            })
            .collect()
    } else {
        deltas
            .iter()
            .map(|d| {
                let label = history.registry().label(d.type_id);
                let sess_delta = summary_stats
                    .iter()
                    .find(|s| s.type_id == d.type_id)
                    .map_or(0, |s| ResourceHistoryStats::net_delta(*s));
                let row_style = if d.delta_count > 0 || sess_delta > 0 {
                    Style::default().fg(state.palette.warn)
                } else {
                    Style::default()
                };
                Row::new(vec![
                    Cell::from(label.to_owned()),
                    Cell::from(d.count.to_string()),
                    Cell::from(d.bytes.map_or_else(|| "-".to_owned(), format_bytes_compact)),
                    Cell::from(format_signed(d.delta_count)),
                    Cell::from(format_signed(sess_delta)),
                ])
                .style(row_style)
            })
            .collect()
    };
    let res_widths: Vec<Constraint> = if has_app_diff {
        vec![
            Constraint::Min(10),
            Constraint::Length(6),
            Constraint::Length(7),
            Constraint::Length(8),
            Constraint::Length(7),
            Constraint::Length(9),
        ]
    } else {
        vec![
            Constraint::Min(10),
            Constraint::Length(7),
            Constraint::Length(9),
            Constraint::Length(8),
            Constraint::Length(8),
        ]
    };
    let res_table = Table::new(res_rows, res_widths)
        .header(res_header)
        .block(bordered_block(&res_title, state));
    frame.render_widget(res_table, mid_chunks[0]);

    // Virtualized history table (newest always row 1 = index 0)
    let hist_header = if compact {
        Row::new(vec!["Timestamp", "Obj", "Leak"])
    } else {
        Row::new(vec!["Timestamp", "Objects", "dObj", "Memory", "Leak"])
    }
    .style(
        Style::default()
            .fg(state.palette.accent)
            .add_modifier(Modifier::BOLD),
    );

    // Only build rows for the visible viewport so 10,000 records render in O(height).
    let visible_height = mid_chunks[1].height.saturating_sub(3) as usize;
    let total_len = history.len();
    let hidden_count = total_len.saturating_sub(visible_len);
    let scroll_offset = if visible_len == 0 {
        0
    } else {
        let half = visible_height / 2;
        selected_vis_idx
            .saturating_sub(half)
            .min(visible_len.saturating_sub(visible_height.max(1)))
    };
    let end = (scroll_offset + visible_height.max(1)).min(visible_len);
    let mut hist_rows = Vec::with_capacity(end.saturating_sub(scroll_offset));
    for vis_idx in scroll_offset..end {
        let Some(&idx) = visible_indices.get(vis_idx) else {
            continue;
        };
        if let Some(rec) = history.get(idx) {
            let ts = if idx == 0 && history.is_record_unchanged(0) {
                format!("{} =", rec.local_timestamp())
            } else {
                rec.local_timestamp()
            };
            let leak_cell = Cell::from(truncate_chars(rec.leak_status.as_str(), 14))
                .style(state.palette.leak_style(rec.leak_status));
            let row = if compact {
                Row::new(vec![
                    Cell::from(ts),
                    Cell::from(rec.total_objects.to_string()),
                    leak_cell,
                ])
            } else {
                Row::new(vec![
                    Cell::from(ts),
                    Cell::from(rec.total_objects.to_string()),
                    Cell::from(format_signed(rec.delta_total_objects)),
                    Cell::from(format_bytes_compact(rec.total_estimated_bytes)),
                    leak_cell,
                ])
            };
            hist_rows.push(row);
        }
    }
    // Use a local TableState relative to our virtualized slice.
    let mut view_state = TableState::default();
    if visible_len > 0 {
        view_state.select(Some(selected_vis_idx.saturating_sub(scroll_offset)));
    }
    let purged = history.purged_unchanged_count();
    let hist_title = if state.hide_unchanged {
        if purged > 0 {
            format!(
                "History [FILTER: CHANGED ONLY] ({visible_len}/{total_len}, hidden: {hidden_count}, purged: {purged} / {})",
                history.max_records()
            )
        } else {
            format!(
                "History [FILTER: CHANGED ONLY] ({visible_len}/{total_len}, hidden: {hidden_count} / {})",
                history.max_records()
            )
        }
    } else if purged > 0 {
        format!(
            "History (newest first: {total_len}/{} | purged: {purged})",
            history.max_records()
        )
    } else {
        format!(
            "History (newest first: {total_len}/{})",
            history.max_records()
        )
    };
    let hist_table = Table::new(
        hist_rows,
        if compact {
            vec![
                Constraint::Min(21),
                Constraint::Length(6),
                Constraint::Length(10),
            ]
        } else {
            vec![
                Constraint::Length(21),
                Constraint::Length(8),
                Constraint::Length(7),
                Constraint::Length(9),
                Constraint::Min(10),
            ]
        },
    )
    .header(hist_header)
    .block(bordered_block(&hist_title, state))
    .row_highlight_style(state.palette.selected_row_style());
    frame.render_stateful_widget(hist_table, mid_chunks[1], &mut view_state);

    if debug_height > 0 {
        let stats = history.unchanged_stats();
        let xid_part = controller
            .last_server_info()
            .map(|s| {
                format!(
                    " | {}",
                    XidSpaceInfo::from_server_info(s).format_debug_line()
                )
            })
            .unwrap_or_default();
        let record_part = if let Some(ref rec) = state.record_session {
            let snap = rec.snapshot();
            let mode = if state.record_unfreed_only {
                "unfreed"
            } else {
                "all"
            };
            format!(
                " | RECORD({mode}): active={} ev={} pre={} ovf={} since={}",
                snap.active_xids.len(),
                snap.total_events,
                snap.freed_pre_existing_count,
                snap.overflow_dropped_count,
                snap.tracked_since
            )
        } else if let Some(ref err) = state.record_last_error {
            format!(" | RECORD: {err}")
        } else {
            String::new()
        };
        let summary = format!(
            "history: retained={}/{}, unchanged={}, purgeable={}, purged={}, dropped={}, mem~={}{xid_part}{record_part}",
            history.len(),
            history.max_records(),
            stats.unchanged_total,
            stats.purgeable_count,
            history.purged_unchanged_count(),
            history.dropped_count(),
            format_bytes_compact(history.estimated_memory_bytes() as u64)
        );
        draw_debug_panel_with_summary(
            frame,
            chunks[4],
            state,
            controller.language(),
            log_buffer,
            Some(&summary),
        );
    }

    // Status bar
    let status_text = state
        .status_message
        .as_deref()
        .unwrap_or("Newest record is always row 1. Press [t] for RECORD XID trace, [c] to hide unchanged, [X] to purge, [w]/[e] to export");
    let keys_hint = if compact {
        "t:trace c:chg X:purge w:exp p:pause q:quit"
    } else if state.glyphs.ascii {
        "t:Trace  u:Unfreed  c:Changed  X:Purge  w/e:Export  p/Space:Pause  r:Poll  d:Debug  Esc:Back  ?:Help  q:Quit"
    } else {
        "t:Trace  u:Unfreed  c:Changed  X:Purge  w/e:Export  p/Space:Pause  r:Poll  ↑/↓:History  d:Debug  Esc:Back  ?:Help  q:Quit"
    };
    let footer = vec![
        Line::from(Span::styled(
            status_text,
            Style::default().fg(state.palette.warn),
        )),
        Line::from(Span::styled(
            keys_hint,
            Style::default().fg(state.palette.muted),
        )),
    ];
    frame.render_widget(Paragraph::new(footer), chunks[5]);
}

fn start_or_report_record_trace(state: &mut TuiState, target: &ConnectionTarget, client_id: u32) {
    match RecordSession::start(target, client_id) {
        Ok(session) => {
            state.record_last_error = None;
            state.record_session = Some(session);
            state.status_message = Some(format!(
                "RECORD XID trace started for {} (press [t] to stop, [u] to filter unfreed).",
                format_client_id(client_id)
            ));
        }
        Err(err) => {
            let msg = format!("RECORD unavailable: {err}");
            state.record_last_error = Some(msg.clone());
            state.status_message = Some(msg);
        }
    }
}

fn draw_debug_panel_with_summary(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &TuiState,
    lang: Language,
    log_buffer: &DebugLogBuffer,
    summary_line: Option<&str>,
) {
    let entries = log_buffer.snapshot_newest_first();
    let max_lines = area.height.saturating_sub(2) as usize;
    let mut lines: Vec<Line<'_>> = Vec::with_capacity(max_lines);
    if let Some(summary) = summary_line {
        lines.push(Line::from(Span::styled(
            sanitize_display_text(summary),
            Style::default().fg(state.palette.accent),
        )));
    }
    let remaining = max_lines.saturating_sub(lines.len());
    lines.extend(
        entries
            .into_iter()
            .take(remaining)
            .map(|e| Line::from(sanitize_display_text(&e.format_line()))),
    );
    let title = t(lang, TextKey::DebugPanelTitle);
    frame.render_widget(
        Paragraph::new(lines)
            .block(bordered_block(title, state))
            .wrap(Wrap { trim: true }),
        area,
    );
}

fn draw_confirm_purge_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &TuiState,
    candidates: usize,
    freed_bytes: usize,
) {
    let popup = centered_rect(area, 72, 35);
    frame.render_widget(Clear, popup);
    let lines = vec![
        Line::from(Span::styled(
            format!("Permanently delete {candidates} unchanged interior snapshot(s)?"),
            Style::default()
                .fg(state.palette.warn)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(format!(
            "Frees {candidates} queue slot(s) (~{}). Latest & anchor snapshots stay intact.",
            format_bytes_compact(freed_bytes as u64)
        )),
        Line::from(""),
        Line::from("Enter / y: Delete permanently    Esc / n: Cancel"),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(bordered_block("Confirm Queue Compaction", state))
            .wrap(Wrap { trim: true }),
        popup,
    );
}

fn draw_help_overlay(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let popup = centered_rect(area, 72, 65);
    frame.render_widget(Clear, popup);
    let lines = vec![
        Line::from("AppList (manual refresh ONLY — no auto timer):"),
        Line::from("  r / F5         Refresh client list"),
        Line::from("  Enter          Inspect selected client (1s watch mode)"),
        Line::from("  /              Live substring filter"),
        Line::from("  l              Toggle leaks/orphans only (excludes [self])"),
        Line::from("  s / S          Cycle sort column / invert direction"),
        Line::from("AppWatch (1s monotonic refresh, up to 10,000 records):"),
        Line::from("  p / Space      Pause / resume auto-refresh"),
        Line::from("  c              Toggle hide unchanged snapshots (changed only)"),
        Line::from("  X (Shift+X)    Delete unchanged snapshots permanently (confirm)"),
        Line::from("  w / e          Export all retained records to .txt"),
        Line::from("  ↑/↓ PgUp/PgDn  Scroll history (newest always row 1)"),
        Line::from("  Esc / Back     Return to AppList"),
        Line::from("Global: d Debug panel | ? Close help | q / Ctrl+C Quit"),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(bordered_block("Keyboard Shortcuts", state))
            .wrap(Wrap { trim: true }),
        popup,
    );
}

fn draw_prompt_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &TuiState,
    title: &str,
    value: &str,
) {
    let width = area.width.saturating_sub(6).clamp(20, 74);
    let height = 3.min(area.height);
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    let popup = Rect::new(x, y, width, height);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(format!("{value}_")).block(bordered_block(title, state)),
        popup,
    );
}

fn draw_conflict_overlay<B: DisplayBackend>(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &mut TuiState,
    controller: &SessionController<B>,
    query: &str,
    client_ids: &[u32],
) {
    let popup = centered_rect(area, 90, 65);
    frame.render_widget(Clear, popup);
    let Some(snap) = &controller.list_state().snapshot else {
        return;
    };

    let header = Row::new(vec![
        "#",
        "App Name",
        "PID",
        "Client ID",
        "Window Title",
        "Objects",
        "Memory",
        "Status",
    ])
    .style(
        Style::default()
            .fg(state.palette.accent)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = client_ids
        .iter()
        .enumerate()
        .filter_map(|(pos, &cid)| {
            let client = snap.clients.iter().find(|c| c.client_id == cid)?;
            let pid = client.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
            let title = primary_window_title(snap, cid)
                .map(|t| sanitize_display_text(&t))
                .unwrap_or_else(|| "-".to_owned());
            Some(Row::new(vec![
                Cell::from((pos + 1).to_string()),
                Cell::from(sanitize_display_text(&format_client_badge_name(client))),
                Cell::from(pid),
                Cell::from(format_client_id(cid)),
                Cell::from(truncate_chars(&title, 18)),
                Cell::from(client.total_objects.to_string()),
                Cell::from(format_bytes_compact(client.total_estimated_bytes)),
                Cell::from(client.process_status.as_str()),
            ]))
        })
        .collect();

    let title = format!("Multiple matches for '-a {query}' (1-9 or Enter, Esc cancel)");
    let table = Table::new(
        rows,
        [
            Constraint::Length(3),
            Constraint::Percentage(22),
            Constraint::Length(7),
            Constraint::Length(11),
            Constraint::Percentage(22),
            Constraint::Length(7),
            Constraint::Length(9),
            Constraint::Min(10),
        ],
    )
    .header(header)
    .block(bordered_block(&title, state))
    .row_highlight_style(state.palette.selected_row_style());
    frame.render_stateful_widget(table, popup, &mut state.conflict_table);
}

fn handle_display_picker(state: &mut TuiState, key: KeyEvent) {
    let len = state.discovered_displays.len();
    match key.code {
        KeyCode::Esc | KeyCode::Char('q' | 'D') => {
            state.overlay = TuiOverlay::None;
        }
        KeyCode::Up | KeyCode::Char('k') if len > 0 => {
            move_table_selection(&mut state.display_table, len, -1);
        }
        KeyCode::Down | KeyCode::Char('j') if len > 0 => {
            move_table_selection(&mut state.display_table, len, 1);
        }
        KeyCode::Char(d @ '1'..='9') => {
            let idx = (d as usize) - ('1' as usize);
            select_display_from_picker(state, idx);
        }
        KeyCode::Enter => {
            if let Some(idx) = state.display_table.selected() {
                select_display_from_picker(state, idx);
            }
        }
        _ => {}
    }
}

fn select_display_from_picker(state: &mut TuiState, idx: usize) {
    let Some(entry) = state.discovered_displays.get(idx).cloned() else {
        return;
    };
    state.overlay = TuiOverlay::None;
    if !entry.is_x11() {
        state.status_message = Some(format!(
            "{} is a native Wayland socket (no X11 XRes endpoint)",
            entry.display
        ));
        return;
    }
    if entry.availability == DisplayAvailability::PermissionDenied {
        state.status_message = Some(format!(
            "Cannot inspect {}: permission denied (owned by {})",
            entry.display,
            entry
                .owner_name
                .unwrap_or_else(|| "another user".to_owned())
        ));
        return;
    }
    state.pending_display_switch = Some(ConnectionTarget {
        display: Some(entry.display),
        xauthority: state.xauthority.clone(),
        ..ConnectionTarget::default()
    });
}

fn draw_display_picker_overlay(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let popup = centered_rect(area, 86, 65);
    frame.render_widget(Clear, popup);

    let header = Row::new(vec![
        Cell::from("#"),
        Cell::from("Display"),
        Cell::from("Transport"),
        Cell::from("Server Type"),
        Cell::from("Owner"),
        Cell::from("Auth / Status"),
    ])
    .style(
        Style::default()
            .fg(state.palette.accent)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = state
        .discovered_displays
        .iter()
        .enumerate()
        .map(|(pos, d)| {
            let disp = if d.is_current {
                format!("* {}", d.display)
            } else {
                format!("  {}", d.display)
            };
            let owner = d
                .owner_name
                .clone()
                .or_else(|| d.owner_uid.map(|u| format!("uid:{u}")))
                .unwrap_or_else(|| "-".to_owned());
            let status = format!("{} | {}", d.availability.as_str(), d.auth_status.summary());
            Row::new(vec![
                Cell::from((pos + 1).to_string()),
                Cell::from(disp),
                Cell::from(d.transport.as_str()),
                Cell::from(truncate_chars(d.server_kind.short_badge(), 16)),
                Cell::from(truncate_chars(&owner, 12)),
                Cell::from(truncate_chars(&status, 36)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(3),
            Constraint::Length(16),
            Constraint::Length(10),
            Constraint::Length(16),
            Constraint::Length(12),
            Constraint::Min(20),
        ],
    )
    .header(header)
    .block(bordered_block(
        "Select Display (1-9 or Enter to switch, Esc/D cancel)",
        state,
    ))
    .row_highlight_style(state.palette.selected_row_style());
    frame.render_stateful_widget(table, popup, &mut state.display_table);
}

fn format_leak_badge(status: LeakStatus, glyphs: GlyphSet) -> String {
    match status {
        LeakStatus::Ok => status.as_str().to_owned(),
        LeakStatus::Growing => format!("{} {}", glyphs.arrow_up, status.as_str()),
        LeakStatus::SuspectedLeak => format!("{} {}", glyphs.marker_leak, status.as_str()),
        LeakStatus::OrphanedLeak => format!("{} {}", glyphs.marker_orphan, status.as_str()),
    }
}

fn bordered_block<'a>(title: &'a str, state: &TuiState) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_set(state.glyphs.border_set())
        .border_style(Style::default().fg(state.palette.border))
        .title(Span::raw(format!(" {title} ")))
}

fn centered_rect(area: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let w = ((u32::from(area.width) * u32::from(percent_x)) / 100)
        .max(10)
        .min(u32::from(area.width)) as u16;
    let h = ((u32::from(area.height) * u32::from(percent_y)) / 100)
        .max(5)
        .min(u32::from(area.height)) as u16;
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use display_inspector_core::{
        AppDetailedSnapshot, AppResourceSummary, ClientListSnapshot, ConnectionTarget,
        ContainerKind, DisplayServerInfo, DisplayServerKind, ExtensionCapabilities, MockBackend,
        PidSource, ProcessStatus, ResourceBreakdownRow, ResourceKind,
    };
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    fn make_mock_controller() -> SessionController<MockBackend> {
        let mut backend = MockBackend::new(ConnectionTarget::for_display(":0"));
        let server = DisplayServerInfo {
            kind: DisplayServerKind::Xorg,
            display: Some(":0".to_owned()),
            wayland_display: None,
            xdg_session_type: Some("x11".to_owned()),
            xdg_current_desktop: Some("fly".to_owned()),
            xwayland_on_demand_idle: false,
            vendor: "TestX".to_owned(),
            release_number: 12_000_000,
            protocol_version: (11, 0),
            resource_id_base: 0x0100_0000,
            resource_id_mask: 0x001f_ffff,
            extensions: ExtensionCapabilities::default(),
            monitor_summary: None,
            timestamp: "2026-12-26 12:00:00".to_owned(),
            poll_duration_ms: 2,
            warnings: Vec::new(),
        };
        let c1 = AppResourceSummary {
            app_name: "leaky-app".to_owned(),
            is_self: false,
            container: ContainerKind::Native,
            protocol: display_inspector_core::ClientProtocol::X11,
            client_id: 0x0200_0000,
            client_mask: 0x001f_ffff,
            pid: Some(500),
            process_identity: None,
            process_status: ProcessStatus::Running,
            total_objects: 15,
            pixmap_bytes: 2048,
            other_resource_bytes: 0,
            total_estimated_bytes: 2048,
            leak_status: LeakStatus::Growing,
            leak_reason: None,
        };
        let d1 = AppDetailedSnapshot {
            summary: c1.clone(),
            timestamp: "2026-12-26 12:00:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("dev".to_owned()),
            exe_path: None,
            cmdline: None,
            proc_state_char: Some('S'),
            vm_rss_bytes: Some(4096),
            windows: Vec::new(),
            resources: vec![ResourceBreakdownRow {
                kind: ResourceKind::Cursor,
                count: 15,
                bytes: Some(0),
                delta_count: 0,
                delta_bytes: None,
            }],
            leak_explanations: Vec::new(),
            pid_source: PidSource::XResLocalClientPid,
            open_x11_sockets: Vec::new(),
            debug_notes: Vec::new(),
            trace_summary: None,
            gpu_metrics: None,
        };
        let mut details = BTreeMap::new();
        details.insert(0x0200_0000, d1.clone());
        let mut d2 = d1;
        d2.summary.total_objects = 25;
        d2.resources[0].count = 25;

        backend.push_client_poll(Ok(ClientListSnapshot {
            server,
            clients: vec![c1],
            details_by_client: details,
        }));
        backend.push_detail_poll(Ok(Some(d2.clone())));
        let mut d3 = d2;
        d3.summary.total_objects = 35;
        d3.resources[0].count = 35;
        backend.push_detail_poll(Ok(Some(d3)));

        SessionController::new(backend, Language::En)
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_app_list_at_80x24_120x40_and_40x12_with_ascii_no_color() {
        let mut controller = make_mock_controller();
        controller.refresh_list_manual().unwrap();
        let log_buffer = DebugLogBuffer::new(16);
        let opts = TuiOptions {
            use_color: false,
            ascii: true,
            show_debug: false,
            default_output_path: None,
            initial_conflict: None,
            xauthority: None,
            initial_status: None,
            trace_xid: false,
        };

        for (w, h) in [(80, 24), (120, 40), (40, 12)] {
            let mut state = TuiState::new(&opts);
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|f| draw(f, &mut state, &controller, &log_buffer))
                .unwrap();
            let text = buffer_text(&terminal);
            assert!(
                text.contains("leaky-app"),
                "missing app at {w}x{h}:\n{text}"
            );
            assert!(
                text.contains("Manual refresh") || text.contains("r:ref"),
                "missing manual hint at {w}x{h}:\n{text}"
            );
            assert!(text.contains('+'), "expected ASCII border at {w}x{h}");
            assert!(
                text.is_ascii(),
                "expected pure ASCII output in --ascii mode at {w}x{h}:\n{text}"
            );
        }
    }

    #[test]
    fn renders_app_watch_with_newest_history_row_first() {
        let mut controller = make_mock_controller();
        controller.refresh_list_manual().unwrap();
        let t0 = Instant::now();
        controller.enter_watch(0x0200_0000, t0).unwrap();
        let _ = controller
            .poll_watch_now(t0 + Duration::from_secs(1))
            .unwrap();

        let log_buffer = DebugLogBuffer::new(16);
        let opts = TuiOptions {
            use_color: false,
            ascii: true,
            show_debug: true,
            default_output_path: None,
            initial_conflict: None,
            xauthority: None,
            initial_status: None,
            trace_xid: false,
        };
        let mut state = TuiState::new(&opts);
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| draw(f, &mut state, &controller, &log_buffer))
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("Auto-refresh: 1s (LIVE)"));
        assert!(text.contains("Records: 2 / 10000"));
        assert!(text.contains("newest first"));
        assert!(text.contains("Cursor"));

        let pos_newest = text.find(" 35 ");
        let pos_older = text.find(" 25 ");
        assert!(pos_newest.is_some(), "missing newest count 35:\n{text}");
        assert!(pos_older.is_some(), "missing older count 25:\n{text}");
        assert!(
            pos_newest < pos_older,
            "newest history row (35) must appear before older row (25)"
        );
    }

    #[test]
    fn renders_conflict_picker_and_handles_digit_selection() {
        let mut controller = make_mock_controller();
        controller.refresh_list_manual().unwrap();
        let opts = TuiOptions {
            use_color: false,
            ascii: true,
            show_debug: false,
            default_output_path: None,
            initial_conflict: Some(("leaky".to_owned(), vec![0x0200_0000])),
            xauthority: None,
            initial_status: None,
            trace_xid: false,
        };
        let mut state = TuiState::new(&opts);
        let log_buffer = DebugLogBuffer::new(16);
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| draw(f, &mut state, &controller, &log_buffer))
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("Multiple matches"));

        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Char('1')),
            Instant::now(),
        );
        assert!(matches!(controller.mode(), SessionMode::AppWatch { .. }));
    }

    #[test]
    fn app_watch_toggles_hide_unchanged_and_confirms_purge() {
        let mut controller = make_mock_controller();
        controller.refresh_list_manual().unwrap();
        let now = Instant::now();
        controller.enter_watch(0x0200_0000, now).unwrap(); // seq 1 (anchor)
        controller.poll_watch_now(now).unwrap(); // seq 2 (changed)
        controller.poll_watch_now(now).unwrap(); // seq 3 (changed or identical depending on mock)
        let mut state = TuiState::new(&TuiOptions {
            use_color: false,
            ascii: true,
            show_debug: true,
            default_output_path: None,
            initial_conflict: None,
            xauthority: None,
            initial_status: None,
            trace_xid: false,
        });

        // Toggle changed-only filter ON and OFF with 'c'.
        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Char('c')),
            now,
        );
        assert!(state.hide_unchanged);
        let log_buffer = DebugLogBuffer::new(16);
        let backend = TestBackend::new(100, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| draw(f, &mut state, &controller, &log_buffer))
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("CHANGED ONLY"));
        assert!(text.contains("history: retained="));

        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Char('c')),
            now,
        );
        assert!(!state.hide_unchanged);

        // Pressing 'X' when there are no purgeable ticks reports cleanly without overlay.
        // If mock generates identical ticks, cancel via 'n' preserves count.
        let before = controller.history().len();
        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Char('X')),
            now,
        );
        if matches!(state.overlay, TuiOverlay::ConfirmPurgeUnchanged { .. }) {
            handle_key_event(
                &mut state,
                &mut controller,
                KeyEvent::from(KeyCode::Char('n')),
                now,
            );
            assert_eq!(state.overlay, TuiOverlay::None);
            assert_eq!(controller.history().len(), before);
        } else {
            assert!(state
                .status_message
                .as_deref()
                .is_some_and(|s| s.contains("compact")));
        }
    }
}
