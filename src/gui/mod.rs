//! Unified single-binary GUI frontend (`eframe`/`egui` + `glow`, `dlopen`-only, Cyrillic-safe).
//!
//! Architectural guarantees (ADR-001, ADR-003, ADR-004):
//! - Zero hard `DT_NEEDED` dependencies on `libX11`, `libwayland-client`, `libGL`, `libEGL`, or `libgtk`.
//! - Safe pre-flight probe returning a 3-block `ErrorReport` when launched headless without display.
//! - Automatic software-rendering fallback (`HardwareAcceleration::Off` + `LIBGL_ALWAYS_SOFTWARE=1`)
//!   for virtual machines, `xrdp`, `Xvnc`, and `Xvfb`.
//! - Dedicated background polling thread keeping all X11/`/proc` I/O off the UI thread.
//! - Embedded Cyrillic fallback font plus system font discovery (zero tofu boxes `□□□`).

pub mod chrome;
pub mod fonts;
pub mod plot;
pub mod preflight;
pub mod table;
pub mod theme;
pub mod viewmodel;
pub mod views;
pub mod visual_view;
pub mod visual_vm;
pub mod worker;

use std::process::ExitCode;
use std::time::Instant;

use display_inspector_core::{app_version, DebugLogBuffer, Language, SessionMode};
use egui::{CornerRadius, Frame, Key, Stroke};

use fonts::{effective_egui_zoom, install_cyrillic_fonts, DEFAULT_ZOOM_FACTOR};
use plot::PlotCache;
use preflight::{should_auto_launch_gui, GuiPreflightReport};
use table::{compute_default_window_size_px, compute_min_window_size_px};
use theme::{apply_theme, Palette, ThemeMode};
use viewmodel::{GuiViewModel, TopTab};
use views::{
    draw_app_list_view, draw_app_watch_view, draw_debug_drawer, draw_system_display_view,
    draw_top_tab_bar, ViewActions,
};
use worker::{GuiWorker, WorkerCommand, WorkerEvent};

/// Re-exported smart non-TTY double-click heuristic for the CLI router.
#[must_use]
pub fn should_auto_launch_from_env(
    has_args: bool,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
) -> bool {
    let display = std::env::var("DISPLAY").ok();
    let wayland = std::env::var("WAYLAND_DISPLAY").ok();
    should_auto_launch_gui(
        has_args,
        stdin_is_tty,
        stdout_is_tty,
        display.as_deref(),
        wayland.as_deref(),
    )
}

/// Starts the GUI frontend with pre-flight checks and software rendering fallback.
pub fn run(
    lang: Language,
    log_buffer: &DebugLogBuffer,
    initial_display: Option<String>,
    initial_debug: bool,
) -> ExitCode {
    let preflight = GuiPreflightReport::probe(initial_display.as_deref());
    if let Err(report) = preflight.check_launchable(lang) {
        eprint!("{}", report.format_human(lang, initial_debug));
        return ExitCode::FAILURE;
    }

    if let Some(ref spec) = initial_display {
        std::env::set_var("DISPLAY", spec);
    }

    let already_forced_sw = preflight.software_rendering_recommended;
    if already_forced_sw {
        if let Some(ref reason) = preflight.software_reason {
            tracing::info!(reason = %reason, "enabling software GL fallback before GUI launch");
        }
        std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
    }

    // Use `HardwareAcceleration::Preferred` (maps to `hardware_accelerated: None` in glutin)
    // so both hardware GPUs and Mesa `llvmpipe`/`swrast` under Xvfb/xrdp/Xvnc match cleanly.
    let attempt = launch_eframe(
        lang,
        log_buffer.clone(),
        initial_display.clone(),
        initial_debug,
    );
    match attempt {
        Ok(()) => ExitCode::SUCCESS,
        Err(first_err) if !already_forced_sw => {
            tracing::warn!(error = %first_err, "GL init failed; retrying with LIBGL_ALWAYS_SOFTWARE=1");
            std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
            match launch_eframe(lang, log_buffer.clone(), initial_display, initial_debug) {
                Ok(()) => ExitCode::SUCCESS,
                Err(second_err) => {
                    let report = preflight.init_failure_report(lang, &second_err);
                    eprint!("{}", report.format_human(lang, true));
                    ExitCode::FAILURE
                }
            }
        }
        Err(err) => {
            let report = preflight.init_failure_report(lang, &err);
            eprint!("{}", report.format_human(lang, true));
            ExitCode::FAILURE
        }
    }
}

fn launch_eframe(
    lang: Language,
    log_buffer: DebugLogBuffer,
    initial_display: Option<String>,
    initial_debug: bool,
) -> Result<(), String> {
    let init_scale = effective_egui_zoom(DEFAULT_ZOOM_FACTOR);
    let init_inner = compute_default_window_size_px(init_scale);
    let init_min_inner = compute_min_window_size_px(init_scale);
    let native_decorations = chrome::use_native_decorations();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("display-inspector v{}", app_version()))
            .with_app_id("display-inspector")
            .with_decorations(native_decorations)
            .with_inner_size(init_inner)
            .with_min_inner_size(init_min_inner),
        hardware_acceleration: eframe::HardwareAcceleration::Preferred,
        depth_buffer: 0,
        stencil_buffer: 0,
        multisampling: 0,
        ..Default::default()
    };

    eframe::run_native(
        "display-inspector",
        options,
        Box::new(move |cc| {
            let font_summary = install_cyrillic_fonts(&cc.egui_ctx);
            tracing::info!(
                system_font = ?font_summary.system_font_path,
                cyrillic_verified = font_summary.cyrillic_verified,
                "GUI fonts initialized"
            );
            apply_theme(&cc.egui_ctx, ThemeMode::Dark);
            Ok(Box::new(GuiApp::new(
                cc.egui_ctx.clone(),
                lang,
                log_buffer,
                initial_display,
                initial_debug,
            )))
        }),
    )
    .map_err(|err| err.to_string())
}

struct GuiApp {
    vm: GuiViewModel,
    worker: GuiWorker,
    log_buffer: DebugLogBuffer,
    plot_cache: PlotCache,
    last_theme: ThemeMode,
    last_zoom: f32,
}

impl GuiApp {
    fn new(
        ctx: egui::Context,
        lang: Language,
        log_buffer: DebugLogBuffer,
        initial_display: Option<String>,
        initial_debug: bool,
    ) -> Self {
        let vm = GuiViewModel::new(lang, initial_debug);
        ctx.set_zoom_factor(effective_egui_zoom(vm.zoom_factor));
        let last_theme = vm.theme;
        let last_zoom = vm.zoom_factor;
        let worker = GuiWorker::spawn(initial_display, lang, ctx);

        Self {
            vm,
            worker,
            log_buffer,
            plot_cache: PlotCache::default(),
            last_theme,
            last_zoom,
        }
    }

    fn drain_worker_events(&mut self) {
        for event in self.worker.drain_events() {
            match event {
                WorkerEvent::Status { busy } => {
                    self.vm.set_worker_busy(busy, Instant::now());
                }
                WorkerEvent::ListRefreshed { generation } => {
                    self.vm.last_history_generation = generation;
                    self.vm.app_list_last_refresh_at = Some(Instant::now());
                    self.vm.last_error = None;
                }
                WorkerEvent::WatchUpdated {
                    generation,
                    entered,
                } => {
                    self.vm.last_history_generation = generation;
                    if entered {
                        self.vm.hide_unchanged = false;
                        self.vm.confirm_purge_unchanged = false;
                        self.vm.return_to_live();
                        if let Ok(guard) = self.worker.shared().lock() {
                            self.vm.enable_default_resource_series(&guard.history);
                        }
                    } else if let Ok(guard) = self.worker.shared().lock() {
                        // Drop pin if the record was evicted from the ring buffer.
                        self.vm.remap_selection_after_purge(&guard.history);
                    }
                }
                WorkerEvent::HistoryPurged { generation, report } => {
                    self.vm.last_history_generation = generation;
                    self.vm.confirm_purge_unchanged = false;
                    let max_records = if let Ok(guard) = self.worker.shared().lock() {
                        self.vm.remap_selection_after_purge(&guard.history);
                        guard.history.max_records()
                    } else {
                        display_inspector_core::DEFAULT_MAX_RECORDS
                    };
                    let bytes_txt = display_inspector_core::format_bytes_compact(
                        report.estimated_bytes_freed as u64,
                    );
                    let msg = match self.vm.lang {
                        Language::Ru => format!(
                            "Удалено {} неизменившихся снимков — свободно {} / {} слотов (~{bytes_txt})",
                            report.deleted_count, report.freed_slots, max_records
                        ),
                        Language::En => format!(
                            "Deleted {} unchanged snapshot(s) — {} / {} free slots (~{bytes_txt})",
                            report.deleted_count, report.freed_slots, max_records
                        ),
                    };
                    self.vm.set_toast(msg, None, false);
                }
                WorkerEvent::ExportFinished { result } => match result {
                    Ok(report) => {
                        let msg = match self.vm.lang {
                            Language::Ru => format!(
                                "Сохранено записей ({}) в {}",
                                report.records_written,
                                report.path.display()
                            ),
                            Language::En => format!(
                                "Saved {} record(s) to {}",
                                report.records_written,
                                report.path.display()
                            ),
                        };
                        self.vm.set_toast(msg, Some(report.path), false);
                        if let Some(target_display) = self.vm.pending_save_then_switch.take() {
                            self.worker.send(WorkerCommand::SwitchDisplay {
                                display: target_display,
                            });
                        }
                    }
                    Err(err) => {
                        let msg = err.format_human(self.vm.lang, false);
                        self.vm.set_toast(msg, None, true);
                        self.vm.pending_save_then_switch = None;
                    }
                },
                WorkerEvent::VisualCaptured {
                    client_id,
                    snapshot,
                } => {
                    let current = self.worker.shared().lock().ok().and_then(|g| match g.mode {
                        SessionMode::AppWatch { client_id, .. } => Some(client_id),
                        SessionMode::AppList => None,
                    });
                    match snapshot {
                        // Drop stale results for a client we no longer watch.
                        Some(snap) if current == Some(client_id) => {
                            self.vm.visual.set_snapshot(std::sync::Arc::new(*snap));
                        }
                        _ => self.vm.visual.capture_pending = false,
                    }
                }
                WorkerEvent::SystemProfileUpdated { profile } => {
                    self.vm.system_profile = Some(*profile);
                }
                WorkerEvent::DisplaySwitched {
                    generation,
                    display,
                    result,
                } => {
                    self.vm.last_history_generation = generation;
                    self.vm.selected_history_sequence = None;
                    self.vm.visual = visual_vm::VisualTabState::default();
                    match result {
                        Ok(count) => {
                            self.vm.active_display_spec = Some(display.clone());
                            self.vm.failed_displays.remove(&display);
                            self.vm.last_error = None;
                            let msg = match self.vm.lang {
                                Language::Ru => {
                                    format!("Дисплей переключён на {display} (клиентов: {count})")
                                }
                                Language::En => {
                                    format!("Switched display to {display} ({count} clients)")
                                }
                            };
                            self.vm.set_toast(msg, None, false);
                        }
                        Err(report) => {
                            self.vm.failed_displays.insert(display.clone());
                            self.vm.last_error = Some(report.clone());
                            self.vm.set_toast(report.summary, None, true);
                        }
                    }
                    self.vm.discovered_displays = display_inspector_core::discover_displays();
                }
                WorkerEvent::Error { report } => {
                    self.vm.last_error = Some(report);
                }
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context, actions: &mut ViewActions) {
        ctx.input(|i| {
            let mod_ctrl = i.modifiers.ctrl || i.modifiers.command;
            let mod_alt = i.modifiers.alt;

            if (mod_ctrl || mod_alt) && i.key_pressed(Key::Num1) {
                self.vm.switch_tab(TopTab::Applications);
                let in_watch = self
                    .worker
                    .shared()
                    .lock()
                    .is_ok_and(|g| matches!(g.mode, SessionMode::AppWatch { .. }));
                if in_watch {
                    self.vm.selected_history_sequence = None;
                    self.vm.hide_unchanged = false;
                    self.vm.confirm_purge_unchanged = false;
                    self.vm.watch_sub_tab = viewmodel::AppWatchSubTab::Overview;
                    self.vm.visual.reset_for_client();
                    self.vm.stop_record_trace();
                    actions.commands.push(WorkerCommand::ExitWatch);
                }
            }
            if (mod_ctrl || mod_alt) && i.key_pressed(Key::Num2) {
                self.vm.switch_tab(TopTab::SystemDisplay);
                if self.vm.system_profile.is_none() && !self.vm.worker_busy {
                    actions.commands.push(WorkerCommand::RefreshSystemProfile);
                }
            }
            if i.key_pressed(Key::F5) || (mod_ctrl && i.key_pressed(Key::R)) {
                match self.vm.active_tab {
                    TopTab::Applications => actions.commands.push(WorkerCommand::RefreshList),
                    TopTab::SystemDisplay => {
                        actions.commands.push(WorkerCommand::RefreshSystemProfile);
                    }
                }
            }
            if mod_ctrl && i.key_pressed(Key::S) {
                actions.commands.push(WorkerCommand::ExportHistory {
                    format: self.vm.export_format,
                    anonymize: self.vm.anonymize_export,
                    path: None,
                });
            }
            if mod_ctrl && (i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals)) {
                self.vm.zoom_step(1.0);
            }
            if mod_ctrl && i.key_pressed(Key::Minus) {
                self.vm.zoom_step(-1.0);
            }
            if mod_ctrl && i.key_pressed(Key::Num0) {
                self.vm.zoom_reset();
            }
        });
    }
}

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_worker_events();
        let now = Instant::now();
        self.vm.check_worker_polling_timeout(now);
        self.vm.prune_expired_toast();

        if self.vm.worker_busy && !self.vm.show_polling_indicator(now) {
            if let Some(started) = self.vm.worker_busy_since {
                let remaining = viewmodel::POLLING_INDICATOR_DEBOUNCE
                    .saturating_sub(now.saturating_duration_since(started));
                ctx.request_repaint_after(remaining);
            }
        }

        let mut actions = ViewActions::default();
        self.handle_shortcuts(ctx, &mut actions);

        // Optional auto-refresh on the Applications tab (AppList mode only).
        if self.vm.active_tab == TopTab::Applications && !self.vm.worker_busy {
            let in_app_list = self
                .worker
                .shared()
                .lock()
                .is_ok_and(|g| matches!(g.mode, SessionMode::AppList));
            if in_app_list {
                if let Some(remaining) = self.vm.app_list_auto_refresh_due(now) {
                    if remaining.is_zero() {
                        self.vm.app_list_last_refresh_at = Some(now);
                        actions.commands.push(WorkerCommand::RefreshList);
                    } else {
                        ctx.request_repaint_after(remaining);
                    }
                }
            }
        }

        if self.vm.theme != self.last_theme {
            apply_theme(ctx, self.vm.theme);
            self.last_theme = self.vm.theme;
        }
        if (self.vm.zoom_factor - self.last_zoom).abs() > f32::EPSILON {
            let eff = effective_egui_zoom(self.vm.zoom_factor);
            ctx.set_zoom_factor(eff);
            let min_px = compute_min_window_size_px(eff);
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(
                min_px[0], min_px[1],
            )));
            self.last_zoom = self.vm.zoom_factor;
        }

        // Update zero-allocation layout telemetry for the Debug drawer.
        let eff_zoom = effective_egui_zoom(self.vm.zoom_factor);
        let min_px = compute_min_window_size_px(eff_zoom);
        let win_rect = ctx.input(|i| i.viewport().inner_rect);
        let (win_w, win_h) = win_rect.map_or((0.0, 0.0), |r| (r.width(), r.height()));
        self.vm.layout_diag.window_inner_px = [win_w, win_h];
        self.vm.layout_diag.min_inner_px = min_px;
        self.vm.layout_diag.user_zoom_pct = (self.vm.zoom_factor * 100.0).round().max(0.0) as u32;
        self.vm.layout_diag.effective_egui_zoom = eff_zoom;
        self.vm.layout_diag.pixels_per_point = ctx.pixels_per_point();

        let pal = Palette::for_theme(self.vm.theme);
        let native_decorations = chrome::use_native_decorations();
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        self.vm.layout_diag.chrome_mode = if native_decorations {
            "native"
        } else {
            "custom"
        };
        let mut frame_overlaps = 0usize;

        // Custom window title bar (with crisp vector `—`, `□`/`❐`, `×` and tooltips).
        if !native_decorations {
            chrome::handle_window_resize_and_border(ctx, pal, maximized);
            let active_disp = self.vm.active_display_spec.as_deref().unwrap_or(":0");
            let server_badge = {
                let connected = self
                    .worker
                    .shared()
                    .lock()
                    .ok()
                    .and_then(|g| g.last_server_info.clone());
                self.vm
                    .resolve_display_badge(active_disp, connected.as_ref())
            };
            egui::TopBottomPanel::top("window_title_bar")
                .exact_height(chrome::TITLE_BAR_HEIGHT_PT)
                .frame(Frame::NONE)
                .show(ctx, |ui| {
                    let metrics = chrome::draw_window_title_bar(
                        ui,
                        self.vm.lang,
                        app_version(),
                        active_disp,
                        &server_badge,
                        maximized,
                        pal,
                    );
                    frame_overlaps += metrics.overlap_count();
                });
        }

        // Top persistent tab bar.
        egui::TopBottomPanel::top("top_tab_bar")
            .min_height(38.0)
            .show(ctx, |ui| {
                ui.add_space(5.0);
                if let Ok(guard) = self.worker.shared().lock() {
                    let top_metrics = draw_top_tab_bar(ui, &mut self.vm, &guard, pal, &mut actions);
                    frame_overlaps += top_metrics.overlap_count();
                }
                ui.add_space(4.0);
            });
        self.vm.layout_diag.overlap_count = frame_overlaps;

        // Optional toast bar for export confirmations / errors.
        if let Some(toast) = self.vm.toast.clone() {
            egui::TopBottomPanel::bottom("toast_bar").show(ctx, |ui| {
                let border = if toast.is_error { pal.orphaned } else { pal.ok };
                Frame::new()
                    .fill(pal.bg_card)
                    .stroke(Stroke::new(1.0_f32, border))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(border, &toast.message);
                            if let Some(ref p) = toast.path {
                                let copy_lbl = match self.vm.lang {
                                    Language::Ru => "Копировать путь",
                                    Language::En => "Copy Path",
                                };
                                if ui.small_button(copy_lbl).clicked() {
                                    actions.copy_text = Some(p.display().to_string());
                                }
                            }
                            if ui.small_button("×").clicked() {
                                self.vm.toast = None;
                            }
                        });
                    });
            });
        }

        // Optional live DebugLogBuffer drawer docked at bottom.
        if self.vm.show_debug_drawer {
            egui::TopBottomPanel::bottom("debug_log_drawer").show(ctx, |ui| {
                draw_debug_drawer(
                    ui,
                    &self.log_buffer,
                    &self.vm.layout_diag,
                    self.vm.lang,
                    pal,
                );
            });
        }

        // Main central content area.
        egui::CentralPanel::default().show(ctx, |ui| {
            let avail = ui.available_size();
            self.vm.layout_diag.central_avail_pt = [avail.x, avail.y];
            match self.vm.active_tab {
                TopTab::Applications => {
                    if let Ok(guard) = self.worker.shared().lock() {
                        match guard.mode {
                            SessionMode::AppList => {
                                draw_app_list_view(ui, &mut self.vm, &guard, pal, &mut actions);
                            }
                            SessionMode::AppWatch { .. } => {
                                draw_app_watch_view(
                                    ui,
                                    &mut self.vm,
                                    &guard,
                                    &self.log_buffer,
                                    pal,
                                    &mut self.plot_cache,
                                    &mut actions,
                                );
                            }
                        }
                    }
                }
                TopTab::SystemDisplay => {
                    draw_system_display_view(ui, &mut self.vm, pal, &mut actions);
                }
            }
        });

        if let Some(text) = actions.copy_text {
            ctx.copy_text(text);
            let copied_msg = match self.vm.lang {
                Language::Ru => "Скопировано в буфер обмена",
                Language::En => "Copied to clipboard",
            };
            self.vm.set_toast(copied_msg, None, false);
        }

        for cmd in actions.commands {
            if matches!(cmd, WorkerCommand::RefreshList) {
                self.vm.app_list_last_refresh_at = Some(Instant::now());
            }
            let _ = self.worker.send(cmd);
        }
    }
}
