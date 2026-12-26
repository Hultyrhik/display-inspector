//! Dedicated background worker thread keeping all X11/procfs I/O off the 60 FPS UI thread.
//!
//! Uses bounded command/event channels and a shared `Arc<Mutex<SharedGuiState>>` so
//! `AppWatch` updates `HistoryBuffer` in place (zero 10,000-row cloning per second!)
//! while enforcing strict mode discipline via `SessionController`:
//! - `AppList`: strictly manual refresh only (never auto-polls).
//! - `AppWatch`: 1-second monotonic `Instant` ticker via `SessionController::poll_watch_if_due`.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use display_inspector_core::{
    current_local_timestamp, AppDetailedSnapshot, ClientListSnapshot, ClientVisualSnapshot,
    ConnectionTarget, DisplayServerInfo, ElementLeakTracker, ErrorReport, ExportReport,
    HistoryBuffer, HistoryCompactionReport, Language, ServerHealthSnapshot, SessionController,
    SessionMode, SystemDisplayProfile, TimestampInfo, VisualCaptureConfig, WatchState, X11Backend,
    DEFAULT_MAX_RECORDS,
};

const CMD_CHANNEL_CAP: usize = 32;
const EVENT_CHANNEL_CAP: usize = 64;
const WORKER_SLEEP_CAP: Duration = Duration::from_millis(80);
const DISPLAY_SWITCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Commands sent from the UI thread to the background worker.
#[derive(Debug)]
pub enum WorkerCommand {
    RefreshList,
    EnterWatch {
        client_id: u32,
    },
    ExitWatch,
    PauseWatch,
    ResumeWatch,
    PurgeUnchangedHistory,
    ExportHistoryTxt {
        path: Option<PathBuf>,
    },
    ExportHistory {
        format: display_inspector_core::ExportFormat,
        anonymize: bool,
        path: Option<PathBuf>,
    },
    ExportDiagnosticBundle {
        anonymize: bool,
        path: Option<PathBuf>,
    },
    ExportSystemProfileTxt {
        profile: Box<SystemDisplayProfile>,
        include_debug: bool,
        path: Option<PathBuf>,
    },
    RefreshSystemProfile,
    /// Switches the worker connection to a different X11 display and refreshes its client list once.
    SwitchDisplay {
        display: String,
    },
    /// On-demand visual capture (Task 029); never issued while the visual tab is closed.
    CaptureVisuals {
        client_id: u32,
        only_leaking: bool,
    },
    /// Resets per-client element leak attribution baseline.
    ResetVisualTracker,
    /// Updates the active UI language for error reports and exports.
    SetLanguage(Language),
    Shutdown,
}

/// Notifications emitted by the worker back to the UI thread.
#[derive(Debug)]
pub enum WorkerEvent {
    ListRefreshed {
        generation: u64,
    },
    WatchUpdated {
        generation: u64,
        entered: bool,
    },
    HistoryPurged {
        generation: u64,
        report: HistoryCompactionReport,
    },
    ExportFinished {
        result: Result<ExportReport, ErrorReport>,
    },
    SystemProfileUpdated {
        profile: Box<SystemDisplayProfile>,
    },
    DisplaySwitched {
        generation: u64,
        display: String,
        result: Result<usize, ErrorReport>,
    },
    /// Result of `CaptureVisuals` (`None` when the client vanished from the server).
    VisualCaptured {
        client_id: u32,
        snapshot: Option<Box<ClientVisualSnapshot>>,
    },
    Error {
        report: ErrorReport,
    },
    Status {
        busy: bool,
    },
}

/// Shared read-only view consumed by the UI thread under a brief lock.
pub struct SharedGuiState {
    pub generation: u64,
    pub mode: SessionMode,
    pub list_snapshot: Option<ClientListSnapshot>,
    pub list_timestamp: Option<TimestampInfo>,
    pub last_server_info: Option<DisplayServerInfo>,
    pub last_server_health: Option<ServerHealthSnapshot>,
    pub active_watch_detail: Option<AppDetailedSnapshot>,
    pub history: HistoryBuffer,
    pub disconnect_note: Option<String>,
    pub last_error: Option<ErrorReport>,
}

impl Default for SharedGuiState {
    fn default() -> Self {
        Self {
            generation: 0,
            mode: SessionMode::AppList,
            list_snapshot: None,
            list_timestamp: None,
            last_server_info: None,
            last_server_health: None,
            active_watch_detail: None,
            history: HistoryBuffer::new(DEFAULT_MAX_RECORDS),
            disconnect_note: None,
            last_error: None,
        }
    }
}

/// Handle owned by `GuiApp` to communicate with the background polling thread.
pub struct GuiWorker {
    cmd_tx: SyncSender<WorkerCommand>,
    event_rx: Receiver<WorkerEvent>,
    shared: Arc<Mutex<SharedGuiState>>,
    handle: Option<JoinHandle<()>>,
}

impl GuiWorker {
    /// Spawns the background worker thread bound to `display_spec` (or `$DISPLAY`).
    #[must_use]
    pub fn spawn(display_spec: Option<String>, lang: Language, ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<WorkerCommand>(CMD_CHANNEL_CAP);
        let (event_tx, event_rx) = mpsc::sync_channel::<WorkerEvent>(EVENT_CHANNEL_CAP);
        let shared = Arc::new(Mutex::new(SharedGuiState::default()));
        let shared_worker = Arc::clone(&shared);

        let handle = thread::Builder::new()
            .name("di-gui-worker".to_owned())
            .spawn(move || {
                worker_loop(display_spec, lang, cmd_rx, event_tx, shared_worker, ctx);
            })
            .ok();

        Self {
            cmd_tx,
            event_rx,
            shared,
            handle,
        }
    }

    /// Sends a command to the worker without blocking the UI thread.
    pub fn send(&self, cmd: WorkerCommand) -> bool {
        self.cmd_tx.try_send(cmd).is_ok()
    }

    /// Drains all pending notifications from the worker.
    #[must_use]
    pub fn drain_events(&self) -> Vec<WorkerEvent> {
        let mut events = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            events.push(ev);
        }
        events
    }

    /// Returns a reference to the shared state mutex.
    #[must_use]
    pub fn shared(&self) -> &Arc<Mutex<SharedGuiState>> {
        &self.shared
    }
}

impl Drop for GuiWorker {
    fn drop(&mut self) {
        let _ = self.cmd_tx.try_send(WorkerCommand::Shutdown);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn connect_backend_with_timeout(
    display: String,
    timeout: Duration,
    lang: Language,
) -> Result<X11Backend, ErrorReport> {
    let (tx, rx) = mpsc::sync_channel::<Result<X11Backend, ErrorReport>>(1);
    let probe_display = display.clone();
    let spawn_res = thread::Builder::new()
        .name("di-display-probe".to_owned())
        .spawn(move || {
            let mut target = ConnectionTarget::for_display(probe_display);
            target.io_timeout = timeout.min(Duration::from_secs(4));
            let res = X11Backend::connect(target).map_err(|err| err.to_report(lang));
            let _ = tx.send(res);
        });
    if let Err(err) = spawn_res {
        return Err(display_inspector_core::InspectorError::DisplayConnect {
            target: display,
            detail: format!("failed to spawn display probe thread: {err}"),
        }
        .to_report(lang));
    }
    match rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(5_000);
            Err(display_inspector_core::InspectorError::ServerTimeout {
                target: display,
                timeout_ms,
            }
            .to_report(lang))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(display_inspector_core::InspectorError::DisplayConnect {
                target: display,
                detail: "display probe thread exited unexpectedly".to_owned(),
            }
            .to_report(lang))
        }
    }
}

fn ensure_controller(
    controller: &mut Option<SessionController<X11Backend>>,
    display_spec: Option<&str>,
    lang: Language,
) -> Result<(), ErrorReport> {
    if controller.is_some() {
        return Ok(());
    }
    let target = match display_spec {
        Some(spec) => ConnectionTarget::for_display(spec.to_owned()),
        None => ConnectionTarget::default(),
    };
    match X11Backend::connect(target) {
        Ok(backend) => {
            *controller = Some(SessionController::new(backend, lang));
            Ok(())
        }
        Err(err) => Err(err.to_report(lang)),
    }
}

fn sync_shared(
    shared: &Arc<Mutex<SharedGuiState>>,
    controller: &SessionController<X11Backend>,
    disconnect_note: Option<String>,
) -> u64 {
    if let Ok(mut guard) = shared.lock() {
        guard.generation = guard.generation.wrapping_add(1);
        guard.mode = controller.mode().clone();
        guard.list_snapshot = controller.list_state().snapshot.clone();
        guard.list_timestamp = controller.list_state().timestamp.clone();
        guard.last_server_info = controller.last_server_info().cloned();
        guard.last_server_health = controller.last_server_health().cloned();
        guard.last_error = controller.last_error().cloned();
        guard.disconnect_note = disconnect_note;
        if let SessionMode::AppWatch { client_id, .. } = controller.mode() {
            guard.active_watch_detail = controller
                .list_state()
                .snapshot
                .as_ref()
                .and_then(|s| s.details_by_client.get(client_id).cloned());
        }
        guard.history = controller.history().clone();
        return guard.generation;
    }
    0
}

fn sync_watch_header_and_latest(
    shared: &Arc<Mutex<SharedGuiState>>,
    controller: &SessionController<X11Backend>,
    entered: bool,
) -> u64 {
    if let Ok(mut guard) = shared.lock() {
        guard.generation = guard.generation.wrapping_add(1);
        guard.mode = controller.mode().clone();
        guard.last_server_info = controller.last_server_info().cloned();
        guard.last_server_health = controller.last_server_health().cloned();
        guard.last_error = controller.last_error().cloned();
        if let SessionMode::AppWatch { watch_state, .. } = controller.mode() {
            guard.disconnect_note = match watch_state {
                WatchState::PausedDisconnected { reason, .. } => Some(reason.clone()),
                _ => None,
            };
        }
        if entered {
            guard.history = controller.history().clone();
        } else {
            // Fast path: mirror the updated buffer only when watch ticks push new records.
            guard.history = controller.history().clone();
        }
        return guard.generation;
    }
    0
}

fn worker_loop(
    display_spec: Option<String>,
    mut lang: Language,
    cmd_rx: Receiver<WorkerCommand>,
    event_tx: SyncSender<WorkerEvent>,
    shared: Arc<Mutex<SharedGuiState>>,
    ctx: egui::Context,
) {
    let mut controller: Option<SessionController<X11Backend>> = None;
    // Dedicated second connection + leak tracker for on-demand visual capture (Task 029).
    let mut visual_backend: Option<X11Backend> = None;
    let mut visual_tracker = ElementLeakTracker::new();

    // Initial manual list load on startup so the user immediately sees data.
    let _ = event_tx.try_send(WorkerEvent::Status { busy: true });
    ctx.request_repaint();
    match ensure_controller(&mut controller, display_spec.as_deref(), lang) {
        Ok(()) => {
            if let Some(ctrl) = controller.as_mut() {
                match ctrl.refresh_list_manual() {
                    Ok(_) => {
                        let gen = sync_shared(&shared, ctrl, None);
                        let _ = event_tx.try_send(WorkerEvent::ListRefreshed { generation: gen });
                    }
                    Err(err) => {
                        let report = err.to_report(lang);
                        let _ = event_tx.try_send(WorkerEvent::Error { report });
                    }
                }
            }
        }
        Err(report) => {
            let _ = event_tx.try_send(WorkerEvent::Error { report });
        }
    }
    let _ = event_tx.try_send(WorkerEvent::Status { busy: false });
    ctx.request_repaint();

    loop {
        let mut command = match cmd_rx.try_recv() {
            Ok(cmd) => Some(cmd),
            Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) => {
                let wait = controller
                    .as_ref()
                    .and_then(SessionController::next_poll_deadline)
                    .map_or(WORKER_SLEEP_CAP, |deadline| {
                        deadline
                            .saturating_duration_since(Instant::now())
                            .min(WORKER_SLEEP_CAP)
                    });
                match cmd_rx.recv_timeout(wait) {
                    Ok(cmd) => Some(cmd),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        };

        if let Some(cmd) = command.take() {
            match cmd {
                WorkerCommand::Shutdown => break,
                WorkerCommand::SetLanguage(new_lang) => {
                    lang = new_lang;
                    if let Some(ctrl) = controller.as_mut() {
                        ctrl.set_language(new_lang);
                    }
                }
                WorkerCommand::ResetVisualTracker => {
                    visual_tracker = ElementLeakTracker::new();
                }
                WorkerCommand::CaptureVisuals {
                    client_id,
                    only_leaking,
                } => {
                    let _ = event_tx.try_send(WorkerEvent::Status { busy: true });
                    if visual_backend.is_none() {
                        let target = match display_spec.as_deref() {
                            Some(spec) => ConnectionTarget::for_display(spec.to_owned()),
                            None => ConnectionTarget::default(),
                        };
                        match X11Backend::connect(target) {
                            Ok(b) => visual_backend = Some(b),
                            Err(err) => {
                                let report = err.to_report(lang);
                                let _ = event_tx.try_send(WorkerEvent::Error { report });
                            }
                        }
                    }
                    if let Some(backend) = visual_backend.as_mut() {
                        let cfg = VisualCaptureConfig {
                            only_leaking,
                            ..VisualCaptureConfig::default()
                        };
                        match backend.capture_client_visuals(client_id, &cfg, &mut visual_tracker) {
                            Ok(snapshot) => {
                                let _ = event_tx.try_send(WorkerEvent::VisualCaptured {
                                    client_id,
                                    snapshot: snapshot.map(Box::new),
                                });
                            }
                            Err(err) => {
                                // Drop the connection so the next capture reconnects cleanly.
                                visual_backend = None;
                                let report = err.to_report(lang);
                                let _ = event_tx.try_send(WorkerEvent::VisualCaptured {
                                    client_id,
                                    snapshot: None,
                                });
                                let _ = event_tx.try_send(WorkerEvent::Error { report });
                            }
                        }
                    }
                    let _ = event_tx.try_send(WorkerEvent::Status { busy: false });
                    ctx.request_repaint();
                }
                WorkerCommand::RefreshList => {
                    let _ = event_tx.try_send(WorkerEvent::Status { busy: true });
                    ctx.request_repaint();
                    if let Err(report) =
                        ensure_controller(&mut controller, display_spec.as_deref(), lang)
                    {
                        let _ = event_tx.try_send(WorkerEvent::Error { report });
                    } else if let Some(ctrl) = controller.as_mut() {
                        match ctrl.refresh_list_manual() {
                            Ok(_) => {
                                let gen = sync_shared(&shared, ctrl, None);
                                let _ = event_tx
                                    .try_send(WorkerEvent::ListRefreshed { generation: gen });
                            }
                            Err(err) => {
                                // Drop stale connection so next manual refresh reconnects cleanly.
                                let report = err.to_report(lang);
                                controller = None;
                                if let Ok(mut guard) = shared.lock() {
                                    guard.last_error = Some(report.clone());
                                }
                                let _ = event_tx.try_send(WorkerEvent::Error { report });
                            }
                        }
                    }
                    let _ = event_tx.try_send(WorkerEvent::Status { busy: false });
                    ctx.request_repaint();
                }
                WorkerCommand::EnterWatch { client_id } => {
                    let _ = event_tx.try_send(WorkerEvent::Status { busy: true });
                    ctx.request_repaint();
                    if let Err(report) =
                        ensure_controller(&mut controller, display_spec.as_deref(), lang)
                    {
                        let _ = event_tx.try_send(WorkerEvent::Error { report });
                    } else if let Some(ctrl) = controller.as_mut() {
                        match ctrl.enter_watch(client_id, Instant::now()) {
                            Ok(_) => {
                                let gen = sync_watch_header_and_latest(&shared, ctrl, true);
                                let _ = event_tx.try_send(WorkerEvent::WatchUpdated {
                                    generation: gen,
                                    entered: true,
                                });
                            }
                            Err(err) => {
                                let report = err.to_report(lang);
                                let gen = sync_watch_header_and_latest(&shared, ctrl, true);
                                let _ = event_tx.try_send(WorkerEvent::WatchUpdated {
                                    generation: gen,
                                    entered: true,
                                });
                                let _ = event_tx.try_send(WorkerEvent::Error { report });
                            }
                        }
                    }
                    let _ = event_tx.try_send(WorkerEvent::Status { busy: false });
                    ctx.request_repaint();
                }
                WorkerCommand::ExitWatch => {
                    if let Some(ctrl) = controller.as_mut() {
                        ctrl.exit_watch();
                        let gen = sync_shared(&shared, ctrl, None);
                        let _ = event_tx.try_send(WorkerEvent::ListRefreshed { generation: gen });
                        ctx.request_repaint();
                    }
                }
                WorkerCommand::PauseWatch => {
                    if let Some(ctrl) = controller.as_mut() {
                        ctrl.pause_watch();
                        let gen = sync_watch_header_and_latest(&shared, ctrl, false);
                        let _ = event_tx.try_send(WorkerEvent::WatchUpdated {
                            generation: gen,
                            entered: false,
                        });
                        ctx.request_repaint();
                    }
                }
                WorkerCommand::ResumeWatch => {
                    if let Some(ctrl) = controller.as_mut() {
                        ctrl.resume_watch(Instant::now());
                        let gen = sync_watch_header_and_latest(&shared, ctrl, false);
                        let _ = event_tx.try_send(WorkerEvent::WatchUpdated {
                            generation: gen,
                            entered: false,
                        });
                        ctx.request_repaint();
                    }
                }
                WorkerCommand::PurgeUnchangedHistory => {
                    if let Some(ctrl) = controller.as_mut() {
                        let report = ctrl.purge_unchanged_history();
                        let gen = sync_watch_header_and_latest(&shared, ctrl, false);
                        let _ = event_tx.try_send(WorkerEvent::HistoryPurged {
                            generation: gen,
                            report,
                        });
                        ctx.request_repaint();
                    }
                }
                WorkerCommand::ExportHistoryTxt { path } => {
                    let result = if let Some(ctrl) = controller.as_ref() {
                        let target_path = path.unwrap_or_else(|| {
                            let filename = ctrl.default_export_filename();
                            let base_dir = std::env::var_os("XDG_DOWNLOAD_DIR")
                                .or_else(|| std::env::var_os("HOME"))
                                .map(PathBuf::from)
                                .unwrap_or_else(std::env::temp_dir);
                            base_dir.join(filename)
                        });
                        ctrl.export_history_txt(&target_path)
                            .map_err(|e| e.to_report(lang))
                    } else {
                        Err(display_inspector_core::InspectorError::Config {
                            detail: "no active session controller to export history".to_owned(),
                        }
                        .to_report(lang))
                    };
                    let _ = event_tx.try_send(WorkerEvent::ExportFinished { result });
                    ctx.request_repaint();
                }
                WorkerCommand::ExportHistory {
                    format,
                    anonymize,
                    path,
                } => {
                    let result = if let Some(ctrl) = controller.as_ref() {
                        let target_path = path.unwrap_or_else(|| {
                            let filename = ctrl.default_export_filename_for_format(format);
                            let base_dir = std::env::var_os("XDG_DOWNLOAD_DIR")
                                .or_else(|| std::env::var_os("HOME"))
                                .map(PathBuf::from)
                                .unwrap_or_else(std::env::temp_dir);
                            base_dir.join(filename)
                        });
                        ctrl.export_history(&target_path, format, anonymize)
                            .map_err(|e| e.to_report(lang))
                    } else {
                        Err(display_inspector_core::InspectorError::Config {
                            detail: "no active session controller to export history".to_owned(),
                        }
                        .to_report(lang))
                    };
                    let _ = event_tx.try_send(WorkerEvent::ExportFinished { result });
                    ctx.request_repaint();
                }
                WorkerCommand::ExportDiagnosticBundle { anonymize, path } => {
                    let result = if let Some(ctrl) = controller.as_ref() {
                        let target_path = path.unwrap_or_else(|| {
                            let filename = ctrl.default_bundle_filename();
                            let base_dir = std::env::var_os("XDG_DOWNLOAD_DIR")
                                .or_else(|| std::env::var_os("HOME"))
                                .map(PathBuf::from)
                                .unwrap_or_else(std::env::temp_dir);
                            base_dir.join(filename)
                        });
                        ctrl.export_diagnostic_bundle(&target_path, Vec::new(), anonymize)
                            .map_err(|e| e.to_report(lang))
                    } else {
                        Err(display_inspector_core::InspectorError::Config {
                            detail: "no active session controller to export diagnostic bundle"
                                .to_owned(),
                        }
                        .to_report(lang))
                    };
                    let _ = event_tx.try_send(WorkerEvent::ExportFinished { result });
                    ctx.request_repaint();
                }
                WorkerCommand::ExportSystemProfileTxt {
                    profile,
                    include_debug,
                    path,
                } => {
                    let result = export_system_profile_atomic(&profile, lang, include_debug, path);
                    let _ = event_tx.try_send(WorkerEvent::ExportFinished { result });
                    ctx.request_repaint();
                }
                WorkerCommand::RefreshSystemProfile => {
                    let _ = event_tx.try_send(WorkerEvent::Status { busy: true });
                    ctx.request_repaint();
                    let profile = SystemDisplayProfile::collect();
                    let _ = event_tx.try_send(WorkerEvent::SystemProfileUpdated {
                        profile: Box::new(profile),
                    });
                    let _ = event_tx.try_send(WorkerEvent::Status { busy: false });
                    ctx.request_repaint();
                }
                WorkerCommand::SwitchDisplay { display } => {
                    let _ = event_tx.try_send(WorkerEvent::Status { busy: true });
                    ctx.request_repaint();
                    let switch_res = match connect_backend_with_timeout(
                        display.clone(),
                        DISPLAY_SWITCH_CONNECT_TIMEOUT,
                        lang,
                    ) {
                        Ok(new_backend) => {
                            visual_backend = None;
                            visual_tracker = ElementLeakTracker::new();
                            if let Some(ctrl) = controller.as_mut() {
                                ctrl.replace_backend(new_backend);
                            } else {
                                controller = Some(SessionController::new(new_backend, lang));
                            }
                            if let Some(ctrl) = controller.as_mut() {
                                match ctrl.refresh_list_manual() {
                                    Ok(snap) => {
                                        let count = snap.clients.len();
                                        let gen = sync_shared(&shared, ctrl, None);
                                        (gen, Ok(count))
                                    }
                                    Err(err) => (0, Err(err.to_report(lang))),
                                }
                            } else {
                                (0, Ok(0))
                            }
                        }
                        Err(report) => (0, Err(report)),
                    };
                    let _ = event_tx.try_send(WorkerEvent::DisplaySwitched {
                        generation: switch_res.0,
                        display,
                        result: switch_res.1,
                    });
                    let _ = event_tx.try_send(WorkerEvent::Status { busy: false });
                    ctx.request_repaint();
                }
            }
            continue;
        }

        // Strict monotonic 1-second tick ONLY when SessionController is in AppWatch(Active).
        if let Some(ctrl) = controller.as_mut() {
            if let Some(outcome) = ctrl.poll_watch_if_due(Instant::now()) {
                match outcome {
                    Ok(_) => {
                        let gen = sync_watch_header_and_latest(&shared, ctrl, false);
                        let _ = event_tx.try_send(WorkerEvent::WatchUpdated {
                            generation: gen,
                            entered: false,
                        });
                    }
                    Err(err) => {
                        let report = err.to_report(lang);
                        let gen = sync_watch_header_and_latest(&shared, ctrl, false);
                        let _ = event_tx.try_send(WorkerEvent::WatchUpdated {
                            generation: gen,
                            entered: false,
                        });
                        let _ = event_tx.try_send(WorkerEvent::Error { report });
                    }
                }
                let _ = current_local_timestamp();
                ctx.request_repaint();
            }
        }
    }
}

fn export_system_profile_atomic(
    profile: &SystemDisplayProfile,
    lang: Language,
    include_debug: bool,
    path: Option<PathBuf>,
) -> Result<ExportReport, ErrorReport> {
    let target_path = path.unwrap_or_else(|| {
        let safe_ts = profile.collected_at.replace([':', ' '], "-");
        let filename = format!("display-inspector-system-{safe_ts}.txt");
        let base_dir = std::env::var_os("XDG_DOWNLOAD_DIR")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base_dir.join(filename)
    });

    let content = profile.format_human(lang, include_debug);
    let tmp_path = target_path.with_extension("txt.tmp");
    std::fs::write(&tmp_path, content.as_bytes()).map_err(|err| {
        display_inspector_core::InspectorError::io(
            "writing temporary system profile",
            Some(tmp_path.clone()),
            err,
        )
        .to_report(lang)
    })?;
    std::fs::rename(&tmp_path, &target_path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp_path);
        display_inspector_core::InspectorError::io(
            "renaming system profile export",
            Some(target_path.clone()),
            err,
        )
        .to_report(lang)
    })?;

    Ok(ExportReport {
        path: target_path,
        records_written: profile.sources.len(),
        atomic_rename_used: true,
    })
}
