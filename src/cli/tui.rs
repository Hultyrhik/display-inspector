//! Interactive `ratatui` TUI driven by the shared [`SessionController`].
//!
//! Screens:
//! - [`SessionMode::AppList`]: interactive client table with optional auto-refresh (default 2s,
//!   pause/resume with `p`/`Space`, manual refresh with `r`/`F5`).
//! - [`SessionMode::AppWatch`]: 1-second monotonic auto-refresh, resource breakdown with
//!   `Δ Tick` / `Δ Session`, virtualized 10,000-record history (**newest row always first**),
//!   and `.txt` export prompt.
//! - Global `L` toggles UI language between English and Russian.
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

/// Default auto-refresh interval (seconds) for the CLI `AppList` screen.
pub const DEFAULT_APP_LIST_REFRESH_INTERVAL_SECS: u64 = 2;

/// Inline bilingual selector for TUI chrome text (never applied to technical IDs or data).
#[inline]
const fn tr(lang: Language, en: &'static str, ru: &'static str) -> &'static str {
    match lang {
        Language::En => en,
        Language::Ru => ru,
    }
}

/// Returns the appropriate dash separator for the active glyph mode.
#[inline]
const fn dash(ascii: bool) -> &'static str {
    if ascii {
        "--"
    } else {
        "—"
    }
}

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
    /// Pinned `sequence_no` in `AppWatch` when `follow_latest` is `false`.
    pub pinned_history_seq: Option<u64>,
    pub app_list_auto_refresh: bool,
    pub app_list_refresh_interval_secs: u64,
    pub app_list_last_refresh_at: Option<Instant>,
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
            pinned_history_seq: None,
            app_list_auto_refresh: true,
            app_list_refresh_interval_secs: DEFAULT_APP_LIST_REFRESH_INTERVAL_SECS,
            app_list_last_refresh_at: None,
            hide_unchanged: false,
            record_session: None,
            record_unfreed_only: true,
            record_auto_start: opts.trace_xid,
            record_last_error: None,
        }
    }

    /// Returns remaining time until the next CLI `AppList` auto-refresh,
    /// `Some(Duration::ZERO)` if due now, or `None` when paused.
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
                start_or_report_record_trace(
                    &mut state,
                    &target,
                    *client_id,
                    controller.language(),
                );
            }
        }

        // Poll watch target or auto-refresh app list when due.
        let now = Instant::now();
        if let Some(result) = controller.poll_watch_if_due(now) {
            match result {
                Ok(outcome) => {
                    sync_tui_history_selection(&mut state, controller);
                    if outcome.process_exited {
                        let lang = controller.language();
                        let sep = dash(state.glyphs.ascii);
                        state.status_message = Some(match lang {
                            Language::En => {
                                format!("Process exited {sep} auto-refresh paused; history preserved for export.")
                            }
                            Language::Ru => {
                                "Процесс завершился — автообновление на паузе; история сохранена для экспорта."
                                    .to_owned()
                            }
                        });
                    }
                }
                Err(err) => {
                    let lang = controller.language();
                    state.status_message = Some(match lang {
                        Language::En => format!("Disconnected: {err} (history preserved)"),
                        Language::Ru => format!("Соединение потеряно: {err} (история сохранена)"),
                    });
                }
            }
        } else if matches!(controller.mode(), SessionMode::AppList)
            && state.overlay == TuiOverlay::None
        {
            if let Some(remaining) = state.app_list_auto_refresh_due(now) {
                if remaining.is_zero() {
                    refresh_app_list_preserving_selection(&mut state, controller, now, true);
                }
            }
        }

        terminal.draw(|frame| draw(frame, &mut state, controller, log_buffer))?;

        let now_after_draw = Instant::now();
        let watch_wait = controller
            .next_poll_deadline()
            .map(|d| d.saturating_duration_since(now_after_draw));
        let list_wait = if matches!(controller.mode(), SessionMode::AppList)
            && state.overlay == TuiOverlay::None
        {
            state.app_list_auto_refresh_due(now_after_draw)
        } else {
            None
        };
        let timeout = watch_wait
            .or(list_wait)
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
                    state.pinned_history_seq = None;
                    state.app_list_last_refresh_at = Some(Instant::now());
                    let lang = controller.language();
                    state.status_message = match controller.refresh_list_manual() {
                        Ok(snap) => Some(match lang {
                            Language::En => format!(
                                "Switched display to {label} ({} clients)",
                                snap.clients.len()
                            ),
                            Language::Ru => format!(
                                "Дисплей переключён на {label} (клиентов: {})",
                                snap.clients.len()
                            ),
                        }),
                        Err(err) => Some(match lang {
                            Language::En => format!("Switched to {label}, refresh failed: {err}"),
                            Language::Ru => {
                                format!("Переключено на {label}, ошибка обновления: {err}")
                            }
                        }),
                    };
                }
                Err(err) => {
                    let lang = controller.language();
                    state.status_message = Some(match lang {
                        Language::En => format!(
                            "Failed to switch to {label}: {}",
                            err.to_report(lang).summary
                        ),
                        Language::Ru => format!(
                            "Не удалось переключиться на {label}: {}",
                            err.to_report(lang).summary
                        ),
                    });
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
            handle_display_picker(state, key, controller.language());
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
        KeyCode::Char('L') => {
            let next_lang = match controller.language() {
                Language::En => Language::Ru,
                Language::Ru => Language::En,
            };
            controller.set_language(next_lang);
            state.status_message = Some(match next_lang {
                Language::En => "Language: English (EN)".to_owned(),
                Language::Ru => "Язык: Русский (RU)".to_owned(),
            });
            return;
        }
        KeyCode::Char('b') => {
            let lang = controller.language();
            if controller.capture_baseline() {
                if let Some(base) = controller.baseline() {
                    state.status_message = Some(match lang {
                        Language::En => format!("Baseline set: {}", base.timestamp),
                        Language::Ru => format!("Опорный снимок задан: {}", base.timestamp),
                    });
                }
            } else {
                state.status_message = Some(
                    tr(
                        lang,
                        "No snapshot available for baseline",
                        "Нет снимка для опорной точки",
                    )
                    .to_owned(),
                );
            }
            return;
        }
        KeyCode::Char('B') => {
            if controller.baseline().is_some() {
                controller.clear_baseline();
                let lang = controller.language();
                state.status_message =
                    Some(tr(lang, "Baseline cleared", "Опорный снимок сброшен").to_owned());
            }
            return;
        }
        KeyCode::Char('f') => {
            let lang = controller.language();
            if controller.baseline().is_some() {
                let on = controller.toggle_baseline_changed_only();
                state.status_message = Some(if on {
                    tr(
                        lang,
                        "Filter: changed only (Δ != 0)",
                        "Фильтр: только изменённые (Δ != 0)",
                    )
                    .to_owned()
                } else {
                    tr(lang, "Filter: show all rows", "Фильтр: показать все строки").to_owned()
                });
            } else {
                state.status_message = Some(
                    tr(
                        lang,
                        "Set a baseline first with 'b'",
                        "Сначала задайте опорный снимок клавишей 'b'",
                    )
                    .to_owned(),
                );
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
    let lang = controller.language();
    match key.code {
        KeyCode::Esc => {
            state.overlay = TuiOverlay::None;
            state.status_message =
                Some(tr(lang, "Export cancelled.", "Экспорт отменён.").to_owned());
        }
        KeyCode::Enter => {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                state.status_message = Some(
                    tr(
                        lang,
                        "Export path cannot be empty.",
                        "Путь экспорта не может быть пустым.",
                    )
                    .to_owned(),
                );
                state.overlay = TuiOverlay::None;
                return;
            }
            let target = PathBuf::from(trimmed);
            match controller.export_history_txt(&target) {
                Ok(report) => {
                    state.status_message = Some(match lang {
                        Language::En => format!(
                            "Saved {} record(s) to {}",
                            report.records_written,
                            report.path.display()
                        ),
                        Language::Ru => format!(
                            "Сохранено записей ({}) в {}",
                            report.records_written,
                            report.path.display()
                        ),
                    });
                }
                Err(err) => {
                    state.status_message = Some(match lang {
                        Language::En => format!("Export failed: {err}"),
                        Language::Ru => format!("Ошибка экспорта: {err}"),
                    });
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
            let lang = controller.language();
            state.overlay = TuiOverlay::None;
            state.status_message =
                Some(tr(lang, "Selection cancelled.", "Выбор отменён.").to_owned());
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

/// Returns the exact filtered client rows shown by `draw_app_list` (including baseline `changed_only`).
fn visible_app_list_clients<B: DisplayBackend>(
    controller: &SessionController<B>,
) -> Vec<&display_inspector_core::AppResourceSummary> {
    let ls = controller.list_state();
    let changed_only = controller.baseline_changed_only();
    let list_diff = controller.current_list_diff();
    ls.filtered_clients()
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
        .collect()
}

/// Refreshes the `AppList` snapshot while preserving the currently selected client by `client_id`.
fn refresh_app_list_preserving_selection<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    now: Instant,
    is_auto: bool,
) {
    let selected_cid = {
        let rows = visible_app_list_clients(controller);
        state
            .list_table
            .selected()
            .and_then(|i| rows.get(i))
            .map(|c| c.client_id)
    };
    let lang = controller.language();
    let result = controller.refresh_list_manual();
    state.app_list_last_refresh_at = Some(now);
    match result {
        Ok(snap) => {
            let count = snap.clients.len();
            let ms = snap.server.poll_duration_ms;
            let new_rows = visible_app_list_clients(controller);
            let next_sel =
                selected_cid.and_then(|cid| new_rows.iter().position(|c| c.client_id == cid));
            if let Some(pos) = next_sel {
                state.list_table.select(Some(pos));
            } else {
                clamp_table_selection(&mut state.list_table, new_rows.len());
            }
            if !is_auto {
                state.status_message = Some(match lang {
                    Language::En => format!("Refreshed {count} client(s) in {ms} ms."),
                    Language::Ru => format!("Обновлено клиентов: {count} ({ms} мс)."),
                });
            }
        }
        Err(err) => {
            if is_auto {
                state.app_list_auto_refresh = false;
                state.status_message = Some(match lang {
                    Language::En => {
                        format!("Auto-refresh paused after error: {err}")
                    }
                    Language::Ru => {
                        format!("Автообновление остановлено из-за ошибки: {err}")
                    }
                });
            } else {
                state.status_message = Some(match lang {
                    Language::En => format!("Refresh failed: {err}"),
                    Language::Ru => format!("Ошибка обновления: {err}"),
                });
            }
        }
    }
}

fn handle_app_list_key<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    key: KeyEvent,
    now: Instant,
) {
    let row_count = visible_app_list_clients(controller).len();
    let lang = controller.language();
    match key.code {
        KeyCode::Char('r') | KeyCode::F(5) => {
            refresh_app_list_preserving_selection(state, controller, now, false);
        }
        KeyCode::Char('p') | KeyCode::Char(' ') => {
            state.app_list_auto_refresh = !state.app_list_auto_refresh;
            if state.app_list_auto_refresh {
                // Refresh promptly when resuming.
                state.app_list_last_refresh_at = None;
                let secs = state.app_list_refresh_interval_secs.max(1);
                state.status_message = Some(match lang {
                    Language::En => format!("App list auto-refresh resumed ({secs}s)."),
                    Language::Ru => format!("Автообновление списка возобновлено ({secs}с)."),
                });
            } else {
                state.status_message = Some(
                    tr(
                        lang,
                        "App list auto-refresh paused (press [p] / [Space] to resume, [r] to refresh).",
                        "Автообновление списка остановлено ([p]/[Space] — возобновить, [r] — обновить).",
                    )
                    .to_owned(),
                );
            }
        }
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
                tr(
                    lang,
                    "Filter: leaks/orphans only ([self] excluded).",
                    "Фильтр: только утечки/осиротевшие ([self] скрыт).",
                )
                .to_owned()
            } else {
                tr(
                    lang,
                    "Filter: showing all clients.",
                    "Фильтр: показаны все клиенты.",
                )
                .to_owned()
            });
        }
        KeyCode::Char('s') => {
            let ls = controller.list_state_mut();
            ls.sort_key = next_sort_key(ls.sort_key);
            let label = sort_key_label(ls.sort_key, lang);
            state.status_message = Some(match lang {
                Language::En => format!("Sort column: {label}"),
                Language::Ru => format!("Сортировка по столбцу: {label}"),
            });
        }
        KeyCode::Char('S') => {
            let ls = controller.list_state_mut();
            ls.sort_descending = !ls.sort_descending;
            let order = if ls.sort_descending {
                tr(lang, "desc", "убыв.")
            } else {
                tr(lang, "asc", "возр.")
            };
            state.status_message = Some(match lang {
                Language::En => format!("Sort order: {order}"),
                Language::Ru => format!("Порядок сортировки: {order}"),
            });
        }
        KeyCode::Enter => {
            let cid = {
                let rows = visible_app_list_clients(controller);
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
    let lang = controller.language();
    match key.code {
        KeyCode::Esc | KeyCode::Char('n' | 'N' | 'q') => {
            state.overlay = TuiOverlay::None;
            state.status_message =
                Some(tr(lang, "Purge cancelled.", "Удаление отменено.").to_owned());
        }
        KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
            let prev_seq = state
                .pinned_history_seq
                .or_else(|| selected_history_sequence(state, controller));
            let report = controller.purge_unchanged_history();
            state.overlay = TuiOverlay::None;
            remap_tui_history_selection(state, controller, prev_seq);
            let freed_txt = format_bytes_compact(report.estimated_bytes_freed as u64);
            let max_rec = controller.history().max_records();
            let sep = dash(state.glyphs.ascii);
            state.status_message = Some(match lang {
                Language::En => format!(
                    "Deleted {} unchanged snapshot(s) {sep} {} / {max_rec} free slots (~{freed_txt} freed).",
                    report.deleted_count, report.freed_slots
                ),
                Language::Ru => format!(
                    "Удалено неизменившихся снимков: {} {sep} свободно {} / {max_rec} слотов (~{freed_txt}).",
                    report.deleted_count, report.freed_slots
                ),
            });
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

/// Keeps `history_table` pinned to `pinned_history_seq` across 1s ticks (or snaps to row 0 when following live).
fn sync_tui_history_selection<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &SessionController<B>,
) {
    if state.follow_latest || state.pinned_history_seq.is_none() {
        state.history_table.select(Some(0));
        state.follow_latest = true;
        state.pinned_history_seq = None;
    } else {
        let pinned = state.pinned_history_seq;
        remap_tui_history_selection(state, controller, pinned);
    }
}

fn record_tui_pin_from_selection<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &SessionController<B>,
) {
    if state.history_table.selected() == Some(0) {
        state.follow_latest = true;
        state.pinned_history_seq = None;
    } else {
        let seq = selected_history_sequence(state, controller);
        state.pinned_history_seq = seq;
        state.follow_latest = seq.is_none();
    }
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
        state.pinned_history_seq = None;
        return;
    }
    let next_vis_idx = prev_seq
        .and_then(|seq| controller.history().find_index_by_sequence(seq))
        .and_then(|hist_idx| visible.iter().position(|&i| i == hist_idx))
        .unwrap_or(0);
    state.history_table.select(Some(next_vis_idx));
    if next_vis_idx == 0 {
        state.follow_latest = true;
        state.pinned_history_seq = None;
    } else {
        state.follow_latest = false;
        state.pinned_history_seq = visible
            .get(next_vis_idx)
            .and_then(|&hist_idx| controller.history().get(hist_idx))
            .map(|r| r.sequence_no);
    }
}

fn handle_app_watch_key<B: DisplayBackend>(
    state: &mut TuiState,
    controller: &mut SessionController<B>,
    key: KeyEvent,
    now: Instant,
) {
    let lang = controller.language();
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
            state.follow_latest = true;
            state.pinned_history_seq = None;
            state.status_message = Some(
                tr(
                    lang,
                    "Returned to application list.",
                    "Возврат к списку приложений.",
                )
                .to_owned(),
            );
        }
        KeyCode::Char('t') => {
            if let Some(mut rec) = state.record_session.take() {
                let elapsed = rec.stop();
                state.status_message = Some(match lang {
                    Language::En => {
                        format!("RECORD XID trace stopped in {} ms.", elapsed.as_millis())
                    }
                    Language::Ru => {
                        format!(
                            "Трассировка RECORD XID остановлена ({} мс).",
                            elapsed.as_millis()
                        )
                    }
                });
            } else if let SessionMode::AppWatch { client_id, .. } = controller.mode() {
                let target = controller.backend_target().clone();
                start_or_report_record_trace(state, &target, *client_id, lang);
            }
        }
        KeyCode::Char('u') => {
            state.record_unfreed_only = !state.record_unfreed_only;
            state.status_message = Some(if state.record_unfreed_only {
                tr(
                    lang,
                    "RECORD filter: UNFREED XIDs only.",
                    "Фильтр RECORD: только неосвобождённые XID.",
                )
                .to_owned()
            } else {
                tr(
                    lang,
                    "RECORD filter: showing all Create*/Free* events.",
                    "Фильтр RECORD: все события Create*/Free*.",
                )
                .to_owned()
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
                state.status_message =
                    Some(tr(lang, "Auto-refresh paused.", "Автообновление на паузе.").to_owned());
            } else {
                controller.resume_watch(now);
                state.status_message = Some(
                    tr(
                        lang,
                        "Auto-refresh resumed (1s monotonic).",
                        "Автообновление возобновлено (1с).",
                    )
                    .to_owned(),
                );
            }
        }
        KeyCode::Char('r') | KeyCode::F(5) => {
            if let Err(err) = controller.poll_watch_now(now) {
                state.status_message = Some(match lang {
                    Language::En => format!("Poll failed: {err}"),
                    Language::Ru => format!("Ошибка опроса: {err}"),
                });
            } else {
                sync_tui_history_selection(state, controller);
            }
        }
        KeyCode::Char('c') => {
            let prev_seq = state
                .pinned_history_seq
                .or_else(|| selected_history_sequence(state, controller));
            state.hide_unchanged = !state.hide_unchanged;
            remap_tui_history_selection(state, controller, prev_seq);
            let total = controller.history().len();
            let shown = controller
                .history()
                .visible_indices(state.hide_unchanged)
                .len();
            let hidden = total.saturating_sub(shown);
            state.status_message = Some(if state.hide_unchanged {
                match lang {
                    Language::En => format!(
                        "Filter: CHANGED ONLY ({shown}/{total} shown, {hidden} unchanged hidden; press [c] to show all)."
                    ),
                    Language::Ru => format!(
                        "Фильтр: ТОЛЬКО ИЗМЕНЕНИЯ ({shown}/{total} видно, скрыто: {hidden}; [c] — показать все)."
                    ),
                }
            } else {
                match lang {
                    Language::En => format!("Filter OFF: showing all {total} snapshot(s)."),
                    Language::Ru => format!("Фильтр выкл.: показаны все снимки ({total})."),
                }
            });
        }
        KeyCode::Char('X') => {
            let stats = controller.history().unchanged_stats();
            if stats.purgeable_count == 0 {
                state.status_message = Some(
                    tr(
                        lang,
                        "Queue already compact: 0 unchanged snapshots to delete.",
                        "Очередь уже сжата: нет неизменившихся снимков для удаления.",
                    )
                    .to_owned(),
                );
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
            record_tui_pin_from_selection(state, controller);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            move_table_selection(&mut state.history_table, visible_len, 1);
            record_tui_pin_from_selection(state, controller);
        }
        KeyCode::PageUp => {
            move_table_selection(&mut state.history_table, visible_len, -10);
            record_tui_pin_from_selection(state, controller);
        }
        KeyCode::PageDown => {
            move_table_selection(&mut state.history_table, visible_len, 10);
            record_tui_pin_from_selection(state, controller);
        }
        KeyCode::Home => {
            if visible_len > 0 {
                state.history_table.select(Some(0));
                state.follow_latest = true;
                state.pinned_history_seq = None;
            }
        }
        KeyCode::End if visible_len > 0 => {
            state.history_table.select(Some(visible_len - 1));
            record_tui_pin_from_selection(state, controller);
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
    let lang = controller.language();
    state.history_table.select(Some(0));
    state.follow_latest = true;
    state.pinned_history_seq = None;
    match controller.enter_watch(client_id, now) {
        Ok(outcome) => {
            let cid_str = format_client_id(client_id);
            if outcome.process_exited {
                state.status_message = Some(match lang {
                    Language::En => format!("Client {cid_str} already exited."),
                    Language::Ru => format!("Клиент {cid_str} уже завершился."),
                });
            } else {
                state.status_message = Some(match lang {
                    Language::En => format!("Watching {cid_str} (1s auto-refresh)."),
                    Language::Ru => format!("Наблюдение за {cid_str} (автообновление 1с)."),
                });
            }
        }
        Err(err) => {
            state.status_message = Some(match lang {
                Language::En => format!("Failed to inspect client: {err}"),
                Language::Ru => format!("Не удалось открыть клиента: {err}"),
            });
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

const fn sort_key_label(key: AppListSortKey, lang: Language) -> &'static str {
    match (lang, key) {
        (Language::En, AppListSortKey::AppName) => "App",
        (Language::Ru, AppListSortKey::AppName) => "Приложение",
        (_, AppListSortKey::Pid) => "PID",
        (_, AppListSortKey::ClientId) => "Client ID",
        (Language::En, AppListSortKey::TotalObjects) => "Objects",
        (Language::Ru, AppListSortKey::TotalObjects) => "Объекты",
        (Language::En, AppListSortKey::MemoryBytes) => "Memory",
        (Language::Ru, AppListSortKey::MemoryBytes) => "Память",
        (Language::En, AppListSortKey::LeakStatus) => "Leak",
        (Language::Ru, AppListSortKey::LeakStatus) => "Утечка",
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

    let lang = controller.language();
    // Overlays
    match &state.overlay {
        TuiOverlay::None => {}
        TuiOverlay::Help => draw_help_overlay(frame, area, state, lang),
        TuiOverlay::SearchInput => draw_prompt_overlay(
            frame,
            area,
            state,
            tr(
                lang,
                "Filter Applications (Enter apply, Esc close)",
                "Фильтр приложений (Enter — применить, Esc — закрыть)",
            ),
            &state.search_draft,
        ),
        TuiOverlay::ExportPrompt { path } => {
            let sep = dash(state.glyphs.ascii);
            let title = match lang {
                Language::En => format!("Export All History (.txt) {sep} Enter save, Esc cancel"),
                Language::Ru => {
                    format!("Экспорт истории (.txt) {sep} Enter — сохранить, Esc — отмена")
                }
            };
            draw_prompt_overlay(frame, area, state, &title, path);
        }
        TuiOverlay::ConfirmPurgeUnchanged {
            candidates,
            freed_bytes,
        } => {
            let candidates = *candidates;
            let freed_bytes = *freed_bytes;
            draw_confirm_purge_overlay(frame, area, state, lang, candidates, freed_bytes);
        }
        TuiOverlay::ConflictPicker { query, client_ids } => {
            let query = query.clone();
            let client_ids = client_ids.clone();
            draw_conflict_overlay(frame, area, state, controller, &query, &client_ids);
        }
        TuiOverlay::DisplayPicker => {
            draw_display_picker_overlay(frame, area, state, lang);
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
    let lang = controller.language();
    let ls = controller.list_state();
    let server_kind = controller
        .last_server_info()
        .map_or(tr(lang, "Disconnected", "Отключён"), |s| {
            s.kind.as_str()
        });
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

    let refresh_tag = if state.app_list_auto_refresh {
        let secs = state.app_list_refresh_interval_secs.max(1);
        match lang {
            Language::En => format!("Auto:{secs}s(LIVE)"),
            Language::Ru => format!("Авто:{secs}с(LIVE)"),
        }
    } else {
        match lang {
            Language::En => "Auto:PAUSED".to_owned(),
            Language::Ru => "Авто:ПАУЗА".to_owned(),
        }
    };

    let header_line1 = if compact {
        format!("{server_kind} {display} | {ts_text}")
    } else if area.width < 100 {
        format!(
            "{server_kind} ({display}) | {ts_text} | C:{all_clients} O:{total_objects} M:{} L:{leak_count}",
            format_bytes_compact(total_mem)
        )
    } else {
        match lang {
            Language::En => format!(
                "display-inspector | {server_kind} ({display}) | Snapshot: {ts_text} | Clients: {all_clients} | Obj: {total_objects} | Mem: {} | Leaks: {leak_count}",
                format_bytes_compact(total_mem)
            ),
            Language::Ru => format!(
                "display-inspector | {server_kind} ({display}) | Снимок: {ts_text} | Клиенты: {all_clients} | Об.: {total_objects} | Память: {} | Утечки: {leak_count}",
                format_bytes_compact(total_mem)
            ),
        }
    };
    let sort_arrow = if ls.sort_descending {
        state.glyphs.arrow_down
    } else {
        state.glyphs.arrow_up
    };
    let filter_tag = if ls.search_query.is_empty() {
        String::new()
    } else {
        match lang {
            Language::En => format!(" | Filter: '{}'", ls.search_query),
            Language::Ru => format!(" | Фильтр: '{}'", ls.search_query),
        }
    };
    let leaks_tag = if ls.leaks_only {
        tr(lang, " | LEAKS-ONLY", " | ТОЛЬКО УТЕЧКИ")
    } else {
        ""
    };
    let list_diff = controller.current_list_diff();
    let changed_only = controller.baseline_changed_only();
    let baseline_tag = controller
        .baseline()
        .map(|b| {
            let elapsed = b.format_elapsed(current_unix_secs());
            let filter = if changed_only { " [Δ≠0]" } else { "" };
            match lang {
                Language::En => {
                    format!(" | Baseline: {} (elapsed: {elapsed}){filter}", b.timestamp)
                }
                Language::Ru => format!(" | Опорная: {} (прошло: {elapsed}){filter}", b.timestamp),
            }
        })
        .unwrap_or_default();
    let header_line2 = match lang {
        Language::En => format!(
            "{refresh_tag} | Sort: {} {sort_arrow}{filter_tag}{leaks_tag}{baseline_tag}",
            sort_key_label(ls.sort_key, lang)
        ),
        Language::Ru => format!(
            "{refresh_tag} | Сорт.: {} {sort_arrow}{filter_tag}{leaks_tag}{baseline_tag}",
            sort_key_label(ls.sort_key, lang)
        ),
    };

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

    let header_block = bordered_block(tr(lang, "Clients", "Клиенты"), state);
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
    let filtered = visible_app_list_clients(controller);
    clamp_table_selection(&mut state.list_table, filtered.len());

    let table_block = bordered_block(tr(lang, "Applications", "Приложения"), state);
    if compact {
        let header = Row::new(vec![
            tr(lang, "App", "Прил."),
            tr(lang, "Obj", "Об."),
            tr(lang, "Leak", "Утечка"),
        ])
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
            tr(lang, "App Name", "Приложение"),
            "PID",
            "Client ID",
            tr(lang, "Obj", "Об."),
            tr(lang, "Memory", "Память"),
            tr(lang, "Leak Status", "Статус утечки"),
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
                tr(lang, "App Name", "Приложение").to_owned(),
                "PID".to_owned(),
                "Client ID".to_owned(),
                tr(lang, "Status", "Статус").to_owned(),
                tr(lang, "Base", "База").to_owned(),
                tr(lang, "Objects", "Объекты").to_owned(),
                format!("{d_lbl} {}", tr(lang, "vs Base", "к базе")),
                tr(lang, "Memory", "Память").to_owned(),
                tr(lang, "Leak Status", "Статус утечки").to_owned(),
            ])
        } else {
            Row::new(vec![
                tr(lang, "App Name", "Приложение").to_owned(),
                "PID".to_owned(),
                "Client ID".to_owned(),
                tr(lang, "Status", "Статус").to_owned(),
                tr(lang, "Objects", "Объекты").to_owned(),
                tr(lang, "Memory", "Память").to_owned(),
                tr(lang, "Leak Status", "Статус утечки").to_owned(),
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
    let sep = dash(state.glyphs.ascii);
    let secs = state.app_list_refresh_interval_secs.max(1);
    let default_status = match (lang, state.app_list_auto_refresh) {
        (Language::En, true) => {
            format!(
                "Auto-refresh: {secs}s (LIVE) {sep} [p]/[Space] pause, [r]/[F5] refresh, [L] RU"
            )
        }
        (Language::En, false) => {
            format!("Auto-refresh: PAUSED {sep} [p]/[Space] resume, [r]/[F5] refresh, [L] RU")
        }
        (Language::Ru, true) => {
            format!(
                "Автообновление: {secs}с (LIVE) {sep} [p]/[Space] пауза, [r]/[F5] обновить, [L] EN"
            )
        }
        (Language::Ru, false) => {
            format!("Автообновление: ПАУЗА {sep} [p]/[Space] пуск, [r]/[F5] обновить, [L] EN")
        }
    };
    let status_text = state.status_message.as_deref().unwrap_or(&default_status);
    let keys_hint = if compact {
        tr(
            lang,
            "r:ref p:auto L:lang q:quit",
            "r:обн p:авто L:язык q:выход",
        )
    } else if state.app_list_auto_refresh {
        tr(
            lang,
            "r/F5:Refresh  p/Space:Pause  Enter:Watch  /:Filter  l:Leaks  s/S:Sort  L:RU  d:Debug  ?:Help  q:Quit",
            "r/F5:Обновить  p/Space:Пауза  Enter:Обзор  /:Фильтр  l:Утечки  s/S:Сорт.  L:EN  d:Отладка  ?:Справка  q:Выход",
        )
    } else {
        tr(
            lang,
            "r/F5:Refresh  p/Space:Resume  Enter:Watch  /:Filter  l:Leaks  s/S:Sort  L:RU  d:Debug  ?:Help  q:Quit",
            "r/F5:Обновить  p/Space:Пуск  Enter:Обзор  /:Фильтр  l:Утечки  s/S:Сорт.  L:EN  d:Отладка  ?:Справка  q:Выход",
        )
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
    let lang = controller.language();
    let mode_label = match watch_state {
        WatchState::Active => "LIVE",
        WatchState::PausedByUser => tr(lang, "PAUSED", "ПАУЗА"),
        WatchState::PausedDisconnected { .. } => tr(lang, "DISCONNECTED", "ОТКЛЮЧЁН"),
    };
    let latest_ts = history
        .latest()
        .map_or_else(|| "----/--/-- --:--:--".to_owned(), |r| r.local_timestamp());
    let app_name = history
        .latest()
        .map(|r| sanitize_display_text(&r.meta.app_name))
        .unwrap_or_else(|| tr(lang, "<loading>", "<загрузка>").to_owned());

    let app_diff = controller.current_app_diff();
    let changed_only = controller.baseline_changed_only();
    let baseline_tag = controller
        .baseline()
        .map(|b| {
            let elapsed = b.format_elapsed(current_unix_secs());
            let filter = if changed_only { " [Δ≠0]" } else { "" };
            match lang {
                Language::En => {
                    format!(" | Baseline: {} (elapsed: {elapsed}){filter}", b.timestamp)
                }
                Language::Ru => format!(" | Опорная: {} (прошло: {elapsed}){filter}", b.timestamp),
            }
        })
        .unwrap_or_default();
    let top_line = match lang {
        Language::En => format!(
            "Auto-refresh: 1s ({mode_label}) | Records: {} / {} | Latest: {latest_ts}{baseline_tag}",
            history.len(),
            history.max_records()
        ),
        Language::Ru => format!(
            "Автообновление: 1с ({mode_label}) | Записей: {} / {} | Посл.: {latest_ts}{baseline_tag}",
            history.len(),
            history.max_records()
        ),
    };
    let top_title = match lang {
        Language::En => format!("Watch: {app_name}"),
        Language::Ru => format!("Наблюдение: {app_name}"),
    };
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
        let banner_text = match lang {
            Language::En => format!(
                "{} ORPHANED POST-EXIT LEAK: process exited, {count} object(s) retained by server!",
                state.glyphs.marker_orphan
            ),
            Language::Ru => format!(
                "{} УТЕЧКА ПОСЛЕ ВЫХОДА: процесс завершён, сервер удерживает объектов: {count}!",
                state.glyphs.marker_orphan
            ),
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                banner_text,
                state.palette.leak_style(LeakStatus::OrphanedLeak),
            )))
            .block(bordered_block(tr(lang, "ALERT", "ТРЕВОГА"), state))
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
                tr(lang, "<no titled windows>", "<нет окон с заголовком>").to_owned()
            } else {
                sanitize_display_text(&m.window_titles.join(" | "))
            };
            let mem_str = format_bytes_compact(rec.total_estimated_bytes);
            let proc_line = match lang {
                Language::En => format!(
                    "Client ID: {} | PID: {pid_str} ({}) | Status: {} | Objects: {} | Mem: {mem_str}",
                    format_client_id(m.client_id),
                    m.pid_source.as_str(),
                    rec.process_status.as_str(),
                    rec.total_objects,
                ),
                Language::Ru => format!(
                    "Client ID: {} | PID: {pid_str} ({}) | Статус: {} | Объекты: {} | Память: {mem_str}",
                    format_client_id(m.client_id),
                    m.pid_source.as_str(),
                    rec.process_status.as_str(),
                    rec.total_objects,
                ),
            };
            let win_lbl = tr(lang, "Windows", "Окна");
            vec![
                Line::from(proc_line),
                Line::from(format!(
                    "{win_lbl}: {}",
                    truncate_chars(&titles, area.width.saturating_sub(14) as usize)
                )),
            ]
        } else {
            vec![Line::from(tr(
                lang,
                "Waiting for first snapshot...",
                "Ожидание первого снимка...",
            ))]
        };
        frame.render_widget(
            Paragraph::new(card_lines).block(bordered_block(tr(lang, "Process", "Процесс"), state)),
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
        tr(lang, "Resources (Latest)", "Ресурсы (последний)").to_owned()
    } else {
        let ts = selected_rec
            .map(|r| r.local_timestamp())
            .unwrap_or_default();
        let seq = selected_rec.map_or(0, |r| r.sequence_no);
        match lang {
            Language::En => format!("Resources (Pinned #{seq} @ {ts})"),
            Language::Ru => format!("Ресурсы (закреплён #{seq} @ {ts})"),
        }
    };
    let d_lbl = state.glyphs.delta_label;
    let has_app_diff = app_diff.is_some();
    let res_header = if has_app_diff {
        Row::new(vec![
            tr(lang, "Type", "Тип").to_owned(),
            tr(lang, "Base", "База").to_owned(),
            tr(lang, "Count", "Кол-во").to_owned(),
            format!("{d_lbl} {}", tr(lang, "Base", "База")),
            format!("{d_lbl} {}", tr(lang, "Tick", "Тик")),
            tr(lang, "Bytes", "Байты").to_owned(),
        ])
    } else {
        Row::new(vec![
            tr(lang, "Type", "Тип").to_owned(),
            tr(lang, "Count", "Кол-во").to_owned(),
            tr(lang, "Bytes", "Байты").to_owned(),
            format!("{d_lbl} {}", tr(lang, "Tick", "Тик")),
            format!("{d_lbl} {}", tr(lang, "Sess", "Сес.")),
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
        Row::new(vec![
            tr(lang, "Timestamp", "Время"),
            tr(lang, "Obj", "Об."),
            tr(lang, "Leak", "Утечка"),
        ])
    } else {
        Row::new(vec![
            tr(lang, "Timestamp", "Время"),
            tr(lang, "Objects", "Объекты"),
            "dObj",
            tr(lang, "Memory", "Память"),
            tr(lang, "Leak", "Утечка"),
        ])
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
    let max_rec = history.max_records();
    let hist_title = match (lang, state.hide_unchanged, purged > 0) {
        (Language::En, true, true) => format!(
            "History [FILTER: CHANGED ONLY] ({visible_len}/{total_len}, hidden: {hidden_count}, purged: {purged} / {max_rec})"
        ),
        (Language::En, true, false) => format!(
            "History [FILTER: CHANGED ONLY] ({visible_len}/{total_len}, hidden: {hidden_count} / {max_rec})"
        ),
        (Language::En, false, true) => {
            format!("History (newest first: {total_len}/{max_rec} | purged: {purged})")
        }
        (Language::En, false, false) => format!("History (newest first: {total_len}/{max_rec})"),
        (Language::Ru, true, true) => format!(
            "История [ТОЛЬКО ИЗМЕНЕНИЯ] ({visible_len}/{total_len}, скрыто: {hidden_count}, удалено: {purged} / {max_rec})"
        ),
        (Language::Ru, true, false) => format!(
            "История [ТОЛЬКО ИЗМЕНЕНИЯ] ({visible_len}/{total_len}, скрыто: {hidden_count} / {max_rec})"
        ),
        (Language::Ru, false, true) => {
            format!("История (новые сверху: {total_len}/{max_rec} | удалено: {purged})")
        }
        (Language::Ru, false, false) => format!("История (новые сверху: {total_len}/{max_rec})"),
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
    let default_status = tr(
        lang,
        "Newest record is always row 1. Press [t] for RECORD XID trace, [c] to hide unchanged, [X] to purge, [w]/[e] to export, [L] RU",
        "Новейший снимок всегда сверху. [t] трассировка RECORD, [c] скрыть без изм., [X] удалить, [w]/[e] экспорт, [L] EN",
    );
    let status_text = state.status_message.as_deref().unwrap_or(default_status);
    let keys_hint = if compact {
        tr(
            lang,
            "t:trace c:chg X:purge w:exp p:pause L:lang q:quit",
            "t:трасс c:изм X:удал w:эксп p:пауза L:язык q:выход",
        )
    } else if state.glyphs.ascii {
        tr(
            lang,
            "t:Trace  u:Unfreed  c:Changed  X:Purge  w/e:Export  p/Space:Pause  r:Poll  L:RU  d:Debug  Esc:Back  ?:Help  q:Quit",
            "t:Трасс  u:Неосвоб  c:Изм.  X:Удал.  w/e:Экспорт  p/Space:Пауза  r:Опрос  L:EN  d:Отладка  Esc:Назад  ?:Справка  q:Выход",
        )
    } else {
        tr(
            lang,
            "t:Trace  u:Unfreed  c:Changed  X:Purge  w/e:Export  p/Space:Pause  r:Poll  ↑/↓:History  L:RU  d:Debug  Esc:Back  ?:Help  q:Quit",
            "t:Трасс  u:Неосвоб  c:Изм.  X:Удал.  w/e:Экспорт  p/Space:Пауза  r:Опрос  ↑/↓:История  L:EN  d:Отладка  Esc:Назад  ?:Справка  q:Выход",
        )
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

fn start_or_report_record_trace(
    state: &mut TuiState,
    target: &ConnectionTarget,
    client_id: u32,
    lang: Language,
) {
    match RecordSession::start(target, client_id) {
        Ok(session) => {
            state.record_last_error = None;
            state.record_session = Some(session);
            let cid_str = format_client_id(client_id);
            state.status_message = Some(match lang {
                Language::En => format!(
                    "RECORD XID trace started for {cid_str} (press [t] to stop, [u] to filter unfreed)."
                ),
                Language::Ru => format!(
                    "Трассировка RECORD XID запущена для {cid_str} ([t] — стоп, [u] — только неосвобождённые)."
                ),
            });
        }
        Err(err) => {
            let msg = match lang {
                Language::En => format!("RECORD unavailable: {err}"),
                Language::Ru => format!("RECORD недоступен: {err}"),
            };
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
    lang: Language,
    candidates: usize,
    freed_bytes: usize,
) {
    let popup = centered_rect(area, 72, 35);
    frame.render_widget(Clear, popup);
    let freed_txt = format_bytes_compact(freed_bytes as u64);
    let lines = match lang {
        Language::En => vec![
            Line::from(Span::styled(
                format!("Permanently delete {candidates} unchanged interior snapshot(s)?"),
                Style::default()
                    .fg(state.palette.warn)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(format!(
                "Frees {candidates} queue slot(s) (~{freed_txt}). Latest & anchor snapshots stay intact."
            )),
            Line::from(""),
            Line::from("Enter / y: Delete permanently    Esc / n: Cancel"),
        ],
        Language::Ru => vec![
            Line::from(Span::styled(
                format!("Безвозвратно удалить неизменившихся снимков: {candidates}?"),
                Style::default()
                    .fg(state.palette.warn)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(format!(
                "Освободится слотов: {candidates} (~{freed_txt}). Новейший и опорный снимки сохранятся."
            )),
            Line::from(""),
            Line::from("Enter / y: Удалить навсегда    Esc / n: Отмена"),
        ],
    };
    frame.render_widget(
        Paragraph::new(lines)
            .block(bordered_block(
                tr(lang, "Confirm Queue Compaction", "Подтверждение очистки"),
                state,
            ))
            .wrap(Wrap { trim: true }),
        popup,
    );
}

fn draw_help_overlay(frame: &mut Frame<'_>, area: Rect, state: &TuiState, lang: Language) {
    let popup = centered_rect(area, 72, 70);
    frame.render_widget(Clear, popup);
    let sep = dash(state.glyphs.ascii);
    let lines = match lang {
        Language::En => vec![
            Line::from(format!(
                "AppList (auto-refresh 2s {sep} toggle with p/Space):"
            )),
            Line::from("  r / F5         Refresh client list immediately"),
            Line::from("  p / Space      Pause / resume app list auto-refresh"),
            Line::from("  Enter          Inspect selected client (1s watch mode)"),
            Line::from("  /              Live substring filter"),
            Line::from("  l              Toggle leaks/orphans only (excludes [self])"),
            Line::from("  s / S          Cycle sort column / invert direction"),
            Line::from("AppWatch (1s monotonic refresh, up to 10,000 records):"),
            Line::from("  p / Space      Pause / resume auto-refresh"),
            Line::from("  c              Toggle hide unchanged snapshots (changed only)"),
            Line::from("  X (Shift+X)    Delete unchanged snapshots permanently (confirm)"),
            Line::from("  w / e          Export all retained records to .txt"),
            Line::from("  t / u          Start/stop RECORD XID trace / unfreed filter"),
            Line::from("  Up/Down PgUp/Dn Scroll history (pins snapshot; row 1 = live)"),
            Line::from("  Esc / Back     Return to AppList"),
            Line::from("Global: L EN/RU | b/B/f Baseline | D Displays | d Debug | ? Help | q Quit"),
        ],
        Language::Ru => vec![
            Line::from(format!("AppList (автообновление 2с {sep} пауза p/Space):")),
            Line::from("  r / F5         Обновить список клиентов вручную"),
            Line::from("  p / Space      Пауза / пуск автообновления списка"),
            Line::from("  Enter          Открыть выбранного клиента (режим 1с)"),
            Line::from("  /              Фильтр по подстроке"),
            Line::from("  l              Только утечки/осиротевшие (скрыть [self])"),
            Line::from("  s / S          Столбец / направление сортировки"),
            Line::from("AppWatch (обновление 1с, до 10 000 снимков):"),
            Line::from("  p / Space      Пауза / пуск автообновления"),
            Line::from("  c              Скрыть неизменившиеся снимки"),
            Line::from("  X (Shift+X)    Удалить неизменившиеся снимки (подтв.)"),
            Line::from("  w / e          Экспортировать историю в .txt"),
            Line::from("  t / u          Трассировка RECORD XID / только неосвоб."),
            Line::from("  Стрелки/PgUp/Dn Выбор снимка (строка 1 = Live)"),
            Line::from("  Esc / Back     Вернуться к списку приложений"),
            Line::from(
                "Общие: L EN/RU | b/B/f Опорная | D Дисплеи | d Отладка | ? Справка | q Выход",
            ),
        ],
    };
    frame.render_widget(
        Paragraph::new(lines)
            .block(bordered_block(
                tr(lang, "Keyboard Shortcuts", "Горячие клавиши"),
                state,
            ))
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

    let lang = controller.language();
    let header = Row::new(vec![
        "#",
        tr(lang, "App Name", "Приложение"),
        "PID",
        "Client ID",
        tr(lang, "Window Title", "Заголовок окна"),
        tr(lang, "Objects", "Объекты"),
        tr(lang, "Memory", "Память"),
        tr(lang, "Status", "Статус"),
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

    let title = match lang {
        Language::En => format!("Multiple matches for '-a {query}' (1-9 or Enter, Esc cancel)"),
        Language::Ru => {
            format!("Несколько совпадений для '-a {query}' (1-9 или Enter, Esc — отмена)")
        }
    };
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

fn handle_display_picker(state: &mut TuiState, key: KeyEvent, lang: Language) {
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
            select_display_from_picker(state, idx, lang);
        }
        KeyCode::Enter => {
            if let Some(idx) = state.display_table.selected() {
                select_display_from_picker(state, idx, lang);
            }
        }
        _ => {}
    }
}

fn select_display_from_picker(state: &mut TuiState, idx: usize, lang: Language) {
    let Some(entry) = state.discovered_displays.get(idx).cloned() else {
        return;
    };
    state.overlay = TuiOverlay::None;
    if !entry.is_x11() {
        state.status_message = Some(match lang {
            Language::En => format!(
                "{} is a native Wayland socket (no X11 XRes endpoint)",
                entry.display
            ),
            Language::Ru => format!(
                "{} — нативный сокет Wayland (нет точки X11 XRes)",
                entry.display
            ),
        });
        return;
    }
    if entry.availability == DisplayAvailability::PermissionDenied {
        let owner = entry
            .owner_name
            .unwrap_or_else(|| tr(lang, "another user", "другим пользователем").to_owned());
        state.status_message = Some(match lang {
            Language::En => format!(
                "Cannot inspect {}: permission denied (owned by {owner})",
                entry.display
            ),
            Language::Ru => format!(
                "Нет доступа к {}: отказано в правах (владелец: {owner})",
                entry.display
            ),
        });
        return;
    }
    state.pending_display_switch = Some(ConnectionTarget {
        display: Some(entry.display),
        xauthority: state.xauthority.clone(),
        ..ConnectionTarget::default()
    });
}

fn draw_display_picker_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &mut TuiState,
    lang: Language,
) {
    let popup = centered_rect(area, 86, 65);
    frame.render_widget(Clear, popup);

    let header = Row::new(vec![
        Cell::from("#"),
        Cell::from(tr(lang, "Display", "Дисплей")),
        Cell::from(tr(lang, "Transport", "Транспорт")),
        Cell::from(tr(lang, "Server Type", "Тип сервера")),
        Cell::from(tr(lang, "Owner", "Владелец")),
        Cell::from(tr(lang, "Auth / Status", "Доступ / Статус")),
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
        tr(
            lang,
            "Select Display (1-9 or Enter to switch, Esc/D cancel)",
            "Выбор дисплея (1-9 или Enter — переключить, Esc/D — отмена)",
        ),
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
                text.contains("Auto-refresh") || text.contains("r:ref"),
                "missing auto-refresh hint at {w}x{h}:\n{text}"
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

    #[test]
    fn app_list_auto_refresh_pause_resume_and_selection_preserved() {
        let make_server = || DisplayServerInfo {
            kind: DisplayServerKind::Xorg,
            display: Some(":99".to_owned()),
            wayland_display: None,
            xdg_session_type: Some("x11".to_owned()),
            xdg_current_desktop: None,
            xwayland_on_demand_idle: false,
            vendor: "TestX".to_owned(),
            release_number: 12_000_000,
            protocol_version: (11, 0),
            resource_id_base: 0x0100_0000,
            resource_id_mask: 0x001f_ffff,
            extensions: ExtensionCapabilities::default(),
            monitor_summary: None,
            timestamp: "2026-12-26 12:00:00".to_owned(),
            poll_duration_ms: 1,
            warnings: Vec::new(),
        };
        let make_client = |id: u32, name: &str, objs: u64| AppResourceSummary {
            app_name: name.to_owned(),
            is_self: false,
            container: ContainerKind::Native,
            protocol: display_inspector_core::ClientProtocol::X11,
            client_id: id,
            client_mask: 0x001f_ffff,
            pid: Some(1000 + id),
            process_identity: None,
            process_status: ProcessStatus::Running,
            total_objects: objs,
            pixmap_bytes: objs * 100,
            other_resource_bytes: 0,
            total_estimated_bytes: objs * 100,
            leak_status: LeakStatus::Ok,
            leak_reason: None,
        };
        let make_snap = |clients: Vec<AppResourceSummary>| ClientListSnapshot {
            server: make_server(),
            clients,
            details_by_client: BTreeMap::new(),
        };
        let mut backend = MockBackend::new(ConnectionTarget::for_display(":99"));
        // Poll 1: alpha (10), beta (50). Sorted by TotalObjects desc -> [beta, alpha]
        backend.push_client_poll(Ok(make_snap(vec![
            make_client(0x0100_0000, "alpha", 10),
            make_client(0x0200_0000, "beta", 50),
        ])));
        // Poll 2: alpha jumps to 90 -> sorted order swaps to [alpha, beta]!
        backend.push_client_poll(Ok(make_snap(vec![
            make_client(0x0100_0000, "alpha", 90),
            make_client(0x0200_0000, "beta", 50),
        ])));

        let mut controller = SessionController::new(backend, Language::En);
        controller.list_state_mut().sort_key = AppListSortKey::TotalObjects;
        controller.list_state_mut().sort_descending = true;
        let mut state = TuiState::new(&TuiOptions {
            use_color: false,
            ascii: true,
            show_debug: false,
            default_output_path: None,
            initial_conflict: None,
            xauthority: None,
            initial_status: None,
            trace_xid: false,
        });
        let t0 = Instant::now();
        assert_eq!(state.app_list_auto_refresh_due(t0), Some(Duration::ZERO));

        refresh_app_list_preserving_selection(&mut state, &mut controller, t0, true);
        assert_eq!(state.list_table.selected(), Some(0)); // beta (row 0)
        assert_eq!(
            state.app_list_auto_refresh_due(t0 + Duration::from_secs(1)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            state.app_list_auto_refresh_due(t0 + Duration::from_secs(2)),
            Some(Duration::ZERO)
        );

        // Refresh swaps [alpha, beta], selection must follow beta to row 1!
        refresh_app_list_preserving_selection(
            &mut state,
            &mut controller,
            t0 + Duration::from_secs(2),
            true,
        );
        assert_eq!(state.list_table.selected(), Some(1));

        // Pressing 'p' pauses auto-refresh; Space resumes it.
        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Char('p')),
            t0 + Duration::from_secs(3),
        );
        assert!(!state.app_list_auto_refresh);
        assert_eq!(
            state.app_list_auto_refresh_due(t0 + Duration::from_secs(10)),
            None
        );

        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Char(' ')),
            t0 + Duration::from_secs(10),
        );
        assert!(state.app_list_auto_refresh);
        assert_eq!(
            state.app_list_auto_refresh_due(t0 + Duration::from_secs(10)),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn app_watch_pinned_snapshot_stays_locked_and_l_toggles_language() {
        let mut controller = make_mock_controller();
        controller.refresh_list_manual().unwrap();
        let t0 = Instant::now();
        controller.enter_watch(0x0200_0000, t0).unwrap(); // seq 1
        controller
            .poll_watch_now(t0 + Duration::from_secs(1))
            .unwrap(); // seq 2 (25)

        let mut state = TuiState::new(&TuiOptions {
            use_color: false,
            ascii: true,
            show_debug: false,
            default_output_path: None,
            initial_conflict: None,
            xauthority: None,
            initial_status: None,
            trace_xid: false,
        });

        // Move down to row 1 (seq 1).
        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Down),
            t0 + Duration::from_secs(1),
        );
        assert!(!state.follow_latest);
        assert_eq!(state.pinned_history_seq, Some(1));
        assert_eq!(state.history_table.selected(), Some(1));

        // New tick arrives (seq 3, 35) -> selection must stay on seq 1 (now row 2)!
        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Char('r')),
            t0 + Duration::from_secs(2),
        );
        assert_eq!(state.pinned_history_seq, Some(1));
        assert_eq!(state.history_table.selected(), Some(2));

        // Pressing 'L' switches EN -> RU and back to EN without altering technical names.
        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Char('L')),
            t0 + Duration::from_secs(2),
        );
        assert_eq!(controller.language(), Language::Ru);
        let log_buffer = DebugLogBuffer::new(8);
        let backend = TestBackend::new(100, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| draw(f, &mut state, &controller, &log_buffer))
            .unwrap();
        let ru_text = buffer_text(&terminal);
        assert!(
            ru_text.contains("Наблюдение:"),
            "expected RU watch header:\n{ru_text}"
        );
        assert!(
            ru_text.contains("leaky-app"),
            "app name must stay untranslated"
        );
        assert!(
            ru_text.contains("закреплён #1"),
            "expected pinned #1 in RU:\n{ru_text}"
        );

        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Char('L')),
            t0 + Duration::from_secs(3),
        );
        assert_eq!(controller.language(), Language::En);
    }

    #[test]
    fn app_list_changed_only_enter_opens_displayed_client() {
        let make_server = || DisplayServerInfo {
            kind: DisplayServerKind::Xorg,
            display: Some(":98".to_owned()),
            wayland_display: None,
            xdg_session_type: Some("x11".to_owned()),
            xdg_current_desktop: None,
            xwayland_on_demand_idle: false,
            vendor: "TestX".to_owned(),
            release_number: 12_000_000,
            protocol_version: (11, 0),
            resource_id_base: 0x0100_0000,
            resource_id_mask: 0x001f_ffff,
            extensions: ExtensionCapabilities::default(),
            monitor_summary: None,
            timestamp: "2026-12-26 12:00:00".to_owned(),
            poll_duration_ms: 1,
            warnings: Vec::new(),
        };
        let make_client = |id: u32, name: &str, objs: u64| AppResourceSummary {
            app_name: name.to_owned(),
            is_self: false,
            container: ContainerKind::Native,
            protocol: display_inspector_core::ClientProtocol::X11,
            client_id: id,
            client_mask: 0x001f_ffff,
            pid: Some(2000 + id),
            process_identity: None,
            process_status: ProcessStatus::Running,
            total_objects: objs,
            pixmap_bytes: objs * 100,
            other_resource_bytes: 0,
            total_estimated_bytes: objs * 100,
            leak_status: LeakStatus::Ok,
            leak_reason: None,
        };
        let make_detail = |c: &AppResourceSummary| AppDetailedSnapshot {
            summary: c.clone(),
            timestamp: "2026-12-26 12:00:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("dev".to_owned()),
            exe_path: None,
            cmdline: None,
            proc_state_char: Some('S'),
            vm_rss_bytes: Some(4096),
            windows: Vec::new(),
            resources: Vec::new(),
            leak_explanations: Vec::new(),
            pid_source: PidSource::XResLocalClientPid,
            open_x11_sockets: Vec::new(),
            debug_notes: Vec::new(),
            trace_summary: None,
            gpu_metrics: None,
        };

        let c_static = make_client(0x0100_0000, "static-app", 100);
        let c_changed_v1 = make_client(0x0200_0000, "changed-app", 10);
        let c_changed_v2 = make_client(0x0200_0000, "changed-app", 25);

        let mut backend = MockBackend::new(ConnectionTarget::for_display(":98"));
        backend.push_client_poll(Ok(ClientListSnapshot {
            server: make_server(),
            clients: vec![c_static.clone(), c_changed_v1],
            details_by_client: BTreeMap::new(),
        }));
        let mut details2 = BTreeMap::new();
        details2.insert(0x0200_0000, make_detail(&c_changed_v2));
        backend.push_client_poll(Ok(ClientListSnapshot {
            server: make_server(),
            clients: vec![c_static, c_changed_v2.clone()],
            details_by_client: details2,
        }));
        backend.push_detail_poll(Ok(Some(make_detail(&c_changed_v2))));

        let mut controller = SessionController::new(backend, Language::En);
        controller.list_state_mut().sort_key = AppListSortKey::TotalObjects;
        controller.list_state_mut().sort_descending = true;
        let mut state = TuiState::new(&TuiOptions {
            use_color: false,
            ascii: true,
            show_debug: false,
            default_output_path: None,
            initial_conflict: None,
            xauthority: None,
            initial_status: None,
            trace_xid: false,
        });
        let t0 = Instant::now();
        controller.refresh_list_manual().unwrap();
        assert!(controller.capture_baseline());
        controller.refresh_list_manual().unwrap();
        // Turn on baseline changed-only filter -> only `changed-app` (0x0200_0000) is visible!
        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Char('f')),
            t0,
        );
        state.list_table.select(Some(0));
        handle_key_event(
            &mut state,
            &mut controller,
            KeyEvent::from(KeyCode::Enter),
            t0,
        );
        assert!(
            matches!(
                controller.mode(),
                SessionMode::AppWatch {
                    client_id: 0x0200_0000,
                    ..
                }
            ),
            "Enter must inspect the filtered visible client 0x0200_0000, got {:?}",
            controller.mode()
        );
    }
}
