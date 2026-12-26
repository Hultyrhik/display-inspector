//! GUI screen renderers for Top Tab Bar, `AppList`, `AppWatch`, `System & Display`, and `Debug`.

use std::cmp::Ordering;

use display_inspector_core::{
    format_bytes_compact, format_client_id, t, AppListSortKey, AppResourceSummary, DebugLogBuffer,
    Language, LeakStatus, LogLevel, SessionMode, TextKey, WatchState, DEFAULT_MAX_RECORDS,
};
use egui::{Align, Color32, CornerRadius, Frame, Layout, RichText, ScrollArea, Stroke, Ui};

use super::plot::{draw_multi_series_plot, PlotCache};
use super::theme::{Palette, ThemeMode};
use super::viewmodel::{AppWatchSubTab, ChartSeriesKey, GuiViewModel, TopTab};
use super::worker::{SharedGuiState, WorkerCommand};

/// User actions produced by view widgets and dispatched by `GuiApp`.
#[derive(Debug, Default)]
pub struct ViewActions {
    pub commands: Vec<WorkerCommand>,
    pub copy_text: Option<String>,
    pub open_visual_leaks: bool,
}

/// Renders the persistent top navigation bar with first-class tabs (`Applications` & `System & Display`).
pub fn draw_top_tab_bar(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    state: &SharedGuiState,
    pal: Palette,
    actions: &mut ViewActions,
) {
    let (client_count, leak_count) = match state.list_snapshot.as_ref() {
        Some(snap) => {
            let leaks = snap
                .clients
                .iter()
                .filter(|c| !c.is_self && c.leak_status != LeakStatus::Ok)
                .count();
            (snap.clients.len(), leaks)
        }
        None => (0, 0),
    };

    let (method_badge, monitors_badge) = match vm.system_profile.as_ref() {
        Some(profile) => (
            profile.pipeline.primary_method.badge(vm.lang).to_owned(),
            profile.connected_monitor_count(),
        ),
        None => match state.last_server_info.as_ref() {
            Some(srv) => (srv.kind.as_str().to_owned(), 0),
            None => ("—".to_owned(), 0),
        },
    };

    let (apps_label, sys_label) = match vm.lang {
        Language::Ru => (
            if leak_count > 0 {
                format!("Приложения  ({client_count} · !{leak_count})")
            } else {
                format!("Приложения  ({client_count})")
            },
            format!("Система и дисплей  ({method_badge} · {monitors_badge})"),
        ),
        Language::En => (
            if leak_count > 0 {
                format!("Applications  ({client_count} · !{leak_count})")
            } else {
                format!("Applications  ({client_count})")
            },
            format!("System & Display  ({method_badge} · {monitors_badge})"),
        ),
    };

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;

        let apps_active = vm.active_tab == TopTab::Applications;
        if ui
            .selectable_label(apps_active, RichText::new(apps_label).strong())
            .on_hover_text("Ctrl+1 / Alt+1")
            .clicked()
        {
            vm.switch_tab(TopTab::Applications);
        }

        let sys_active = vm.active_tab == TopTab::SystemDisplay;
        if ui
            .selectable_label(sys_active, RichText::new(sys_label).strong())
            .on_hover_text("Ctrl+2 / Alt+2")
            .clicked()
        {
            vm.switch_tab(TopTab::SystemDisplay);
            if vm.system_profile.is_none() && !vm.worker_busy {
                actions.commands.push(WorkerCommand::RefreshSystemProfile);
            }
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let debug_lbl = t(vm.lang, TextKey::DebugPanelTitle);
            if ui
                .selectable_label(vm.show_debug_drawer, debug_lbl)
                .clicked()
            {
                vm.show_debug_drawer = !vm.show_debug_drawer;
            }

            if ui.small_button("+").on_hover_text("Ctrl++").clicked() {
                vm.zoom_step(1.0);
            }
            if ui
                .small_button(format!("{:.0}%", vm.zoom_factor * 100.0))
                .on_hover_text("Reset zoom (Ctrl+0)")
                .clicked()
            {
                vm.zoom_reset();
            }
            if ui.small_button("-").on_hover_text("Ctrl+-").clicked() {
                vm.zoom_step(-1.0);
            }

            let theme_lbl = match (vm.lang, vm.theme) {
                (Language::Ru, ThemeMode::Dark) => "Светлая",
                (Language::Ru, ThemeMode::Light) => "Тёмная",
                (Language::En, ThemeMode::Dark) => "Light",
                (Language::En, ThemeMode::Light) => "Dark",
            };
            if ui.button(theme_lbl).clicked() {
                vm.theme = vm.theme.toggled();
            }

            if vm.worker_busy {
                ui.colored_label(pal.accent, "● Polling…");
            }
        });
    });
}

/// Renders the `AppList` screen (strictly manual refresh only).
pub fn draw_app_list_view(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    state: &SharedGuiState,
    pal: Palette,
    actions: &mut ViewActions,
) {
    let ts_text = state
        .list_timestamp
        .as_ref()
        .map_or("—", |t| t.local_formatted.as_str());

    // Header control bar (strictly manual refresh!).
    ui.horizontal_wrapped(|ui| {
        let refresh_text = match vm.lang {
            Language::Ru => "Обновить (F5)",
            Language::En => "Refresh (F5)",
        };
        if ui
            .add_enabled(
                !vm.worker_busy,
                egui::Button::new(RichText::new(refresh_text).strong()),
            )
            .clicked()
        {
            actions.commands.push(WorkerCommand::RefreshList);
        }

        ui.label(
            RichText::new(ts_text)
                .monospace()
                .size(15.0)
                .strong()
                .color(pal.accent),
        );

        ui.separator();

        let search_hint = match vm.lang {
            Language::Ru => "Поиск (имя, PID, XID, WM_CLASS, окно)…",
            Language::En => "Search (name, PID, XID, WM_CLASS, window)…",
        };
        ui.add(
            egui::TextEdit::singleline(&mut vm.search_query)
                .desired_width(250.0)
                .hint_text(search_hint),
        );

        let leak_toggle_lbl = match vm.lang {
            Language::Ru => "Только утечки / осиротевшие",
            Language::En => "Leaks / orphaned only",
        };
        ui.checkbox(&mut vm.leaks_only, leak_toggle_lbl);
    });

    ui.add_space(6.0);

    // Server summary KPI strip.
    if let Some(snap) = state.list_snapshot.as_ref() {
        let total_objects: u64 = snap.clients.iter().map(|c| c.total_objects).sum();
        let total_bytes: u64 = snap.clients.iter().map(|c| c.total_estimated_bytes).sum();
        let leak_count = snap
            .clients
            .iter()
            .filter(|c| !c.is_self && c.leak_status != LeakStatus::Ok)
            .count();

        ui.horizontal_wrapped(|ui| {
            draw_kpi_chip(ui, pal, "Server", snap.server.kind.as_str(), pal.accent);
            draw_kpi_chip(
                ui,
                pal,
                "DISPLAY",
                snap.server.display.as_deref().unwrap_or("<unset>"),
                pal.text_primary,
            );
            draw_kpi_chip(
                ui,
                pal,
                "Clients",
                &snap.clients.len().to_string(),
                pal.text_primary,
            );
            draw_kpi_chip(
                ui,
                pal,
                "Objects",
                &total_objects.to_string(),
                pal.text_primary,
            );
            draw_kpi_chip(
                ui,
                pal,
                "Mem",
                &format_bytes_compact(total_bytes),
                pal.text_primary,
            );
            draw_kpi_chip(
                ui,
                pal,
                "Leaks",
                &leak_count.to_string(),
                if leak_count > 0 { pal.orphaned } else { pal.ok },
            );
            ui.label(
                RichText::new(t(vm.lang, TextKey::ModeAppList))
                    .small()
                    .color(pal.text_muted),
            );
        });
    } else if let Some(ref err) = vm.last_error {
        draw_error_banner(ui, err, vm.lang, vm.show_debug_drawer, pal);
    } else {
        ui.label(RichText::new(t(vm.lang, TextKey::ManualRefreshHint)).color(pal.text_muted));
    }

    ui.add_space(6.0);

    let Some(snap) = state.list_snapshot.as_ref() else {
        return;
    };

    let rows = filter_and_sort_clients(snap, vm);

    // Table header row.
    Frame::new()
        .fill(pal.bg_card_alt)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                sort_header(ui, vm, "App Name", AppListSortKey::AppName, 230.0);
                sort_header(ui, vm, "PID", AppListSortKey::Pid, 64.0);
                sort_header(ui, vm, "Client ID", AppListSortKey::ClientId, 96.0);
                ui.add_sized(
                    [124.0, 18.0],
                    egui::Label::new(RichText::new("Status").strong()),
                );
                sort_header(ui, vm, "Objects", AppListSortKey::TotalObjects, 78.0);
                sort_header(ui, vm, "Mem", AppListSortKey::MemoryBytes, 86.0);
                ui.add_sized(
                    [125.0, 18.0],
                    egui::Label::new(RichText::new("Top Resource").strong()),
                );
                sort_header(ui, vm, "Leak Verdict", AppListSortKey::LeakStatus, 128.0);
                ui.add_sized([68.0, 18.0], egui::Label::new(RichText::new("").strong()));
            });
        });

    let row_height = 26.0_f32;
    let total_rows = rows.len();

    ScrollArea::vertical()
        .id_salt("app_list_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, row_height, total_rows, |ui, range| {
            for idx in range {
                let c = rows[idx];
                let bg = if idx % 2 == 0 {
                    Color32::TRANSPARENT
                } else {
                    pal.bg_card.gamma_multiply(0.55)
                };
                let top_res = snap
                    .details_by_client
                    .get(&c.client_id)
                    .and_then(|d| {
                        d.resources
                            .iter()
                            .max_by_key(|r| r.count)
                            .map(|r| format!("{} ({})", r.kind.as_str(), r.count))
                    })
                    .unwrap_or_else(|| "—".to_owned());

                Frame::new()
                    .fill(bg)
                    .inner_margin(egui::Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [230.0, 20.0],
                                egui::Label::new(RichText::new(c.display_name()).strong())
                                    .truncate(),
                            );
                            ui.add_sized(
                                [64.0, 20.0],
                                egui::Label::new(
                                    RichText::new(
                                        c.pid.map_or_else(|| "-".to_owned(), |p| p.to_string()),
                                    )
                                    .monospace(),
                                ),
                            );
                            ui.add_sized(
                                [96.0, 20.0],
                                egui::Label::new(RichText::new(c.client_id_hex()).monospace()),
                            );
                            ui.add_sized(
                                [124.0, 20.0],
                                egui::Label::new(c.process_status.as_str()).truncate(),
                            );
                            ui.add_sized(
                                [78.0, 20.0],
                                egui::Label::new(
                                    RichText::new(c.total_objects.to_string()).monospace(),
                                ),
                            );
                            ui.add_sized(
                                [86.0, 20.0],
                                egui::Label::new(
                                    RichText::new(format_bytes_compact(c.total_estimated_bytes))
                                        .monospace(),
                                ),
                            );
                            ui.add_sized([125.0, 20.0], egui::Label::new(top_res).truncate());
                            ui.add_sized(
                                [128.0, 20.0],
                                egui::Label::new(
                                    RichText::new(c.leak_status.as_str())
                                        .color(pal.leak_color(c.leak_status))
                                        .strong(),
                                ),
                            );
                            if ui.small_button("Inspect").clicked() {
                                vm.selected_history_index = None;
                                vm.watch_sub_tab = AppWatchSubTab::Overview;
                                actions.commands.push(WorkerCommand::EnterWatch {
                                    client_id: c.client_id,
                                });
                            }
                        });
                    });
            }
        });
}

/// Renders the `AppWatch` screen (1-second monotonic refresh, 10,000-row virtualized history).
pub fn draw_app_watch_view(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    state: &SharedGuiState,
    log_buffer: &DebugLogBuffer,
    pal: Palette,
    plot_cache: &mut PlotCache,
    actions: &mut ViewActions,
) {
    let (client_id, watch_state) = match &state.mode {
        SessionMode::AppWatch {
            client_id,
            watch_state,
        } => (*client_id, watch_state),
        SessionMode::AppList => return,
    };

    let app_label = state
        .history
        .latest()
        .map(|r| r.meta.app_name.clone())
        .or_else(|| {
            state
                .active_watch_detail
                .as_ref()
                .map(|d| d.summary.app_name.clone())
        })
        .unwrap_or_else(|| format_client_id(client_id));

    // Top control bar inside AppWatch.
    ui.horizontal_wrapped(|ui| {
        if ui.button("← Back to List").clicked() {
            vm.selected_history_index = None;
            vm.hide_unchanged = false;
            vm.confirm_purge_unchanged = false;
            actions.commands.push(WorkerCommand::ExitWatch);
        }

        ui.label(RichText::new(app_label).strong().size(15.5));
        ui.label(
            RichText::new(format_client_id(client_id))
                .monospace()
                .color(pal.text_muted),
        );

        match watch_state {
            WatchState::Active => {
                ui.colored_label(pal.live_badge, RichText::new("● LIVE 1s").strong());
                if ui.button("Pause").clicked() {
                    actions.commands.push(WorkerCommand::PauseWatch);
                }
            }
            WatchState::PausedByUser => {
                ui.colored_label(pal.paused_badge, RichText::new("⏸ PAUSED").strong());
                if ui.button("Resume").clicked() {
                    actions.commands.push(WorkerCommand::ResumeWatch);
                }
            }
            WatchState::PausedDisconnected { .. } => {
                ui.colored_label(pal.orphaned, RichText::new("● DISCONNECTED").strong());
                if ui.button("Retry").clicked() {
                    actions.commands.push(WorkerCommand::ResumeWatch);
                }
            }
        }

        ui.label(
            RichText::new(format!(
                "Records: {} / {}",
                state.history.len(),
                DEFAULT_MAX_RECORDS
            ))
            .monospace(),
        );

        if ui.button("Save History .txt (Ctrl+S)").clicked() {
            actions
                .commands
                .push(WorkerCommand::ExportHistoryTxt { path: None });
        }

        if vm.selected_history_index.is_some()
            && ui
                .button(RichText::new("Return to Live").strong().color(pal.accent))
                .clicked()
        {
            vm.return_to_live();
        }
    });

    // Sub-tabs (clean extension hook for Task 029: Visual Elements viewer).
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let ov_lbl = match vm.lang {
            Language::Ru => "Обзор и ресурсы",
            Language::En => "Overview & Resources",
        };
        let vis_lbl = match vm.lang {
            Language::Ru => "Визуальный обзор",
            Language::En => "Visual Elements",
        };
        if ui
            .selectable_label(vm.watch_sub_tab == AppWatchSubTab::Overview, ov_lbl)
            .clicked()
        {
            vm.watch_sub_tab = AppWatchSubTab::Overview;
        }
        if ui
            .selectable_label(vm.watch_sub_tab == AppWatchSubTab::VisualElements, vis_lbl)
            .clicked()
        {
            vm.watch_sub_tab = AppWatchSubTab::VisualElements;
        }
    });
    ui.separator();

    if vm.watch_sub_tab == AppWatchSubTab::VisualElements {
        draw_visual_elements_hook(ui, vm, client_id, pal);
        return;
    }

    let active = vm.active_record(&state.history);
    let Some((record, record_idx, is_pinned)) = active else {
        if let Some(ref err) = state.last_error {
            draw_error_banner(ui, err, vm.lang, vm.show_debug_drawer, pal);
        } else {
            ui.label(RichText::new("Collecting initial watch snapshot…").color(pal.text_muted));
        }
        return;
    };

    // High-visibility post-exit orphan leak banner.
    if record.leak_status == LeakStatus::OrphanedLeak
        || record.process_status.is_orphaned_or_retained()
    {
        Frame::new()
            .fill(pal.orphaned_bg)
            .stroke(Stroke::new(1.5_f32, pal.orphaned))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("ORPHANED POST-EXIT LEAK")
                            .strong()
                            .size(14.5)
                            .color(pal.orphaned),
                    );
                    ui.label(format!(
                        "Process status: {} — {} object(s) ({}) remain in display server memory!",
                        record.process_status.as_str(),
                        record.total_objects,
                        format_bytes_compact(record.total_estimated_bytes)
                    ));
                    if ui.small_button("Show leaking elements").clicked() {
                        actions.open_visual_leaks = true;
                        vm.watch_sub_tab = AppWatchSubTab::VisualElements;
                    }
                });
            });
        ui.add_space(6.0);
    } else if record.leak_status == LeakStatus::SuspectedLeak {
        Frame::new()
            .fill(pal.bg_card_alt)
            .stroke(Stroke::new(1.2_f32, pal.suspected))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(pal.suspected, RichText::new("SUSPECTED LEAK").strong());
                    if let Some(reason) = state.history.latest_leak_explanations().first() {
                        ui.label(reason);
                    }
                    if ui.small_button("Show leaking elements").clicked() {
                        actions.open_visual_leaks = true;
                        vm.watch_sub_tab = AppWatchSubTab::VisualElements;
                    }
                });
            });
        ui.add_space(6.0);
    }

    if let Some(ref note) = state.disconnect_note {
        ui.colored_label(
            pal.paused_badge,
            format!("Note: {note} — history preserved for export."),
        );
    }

    // KPI Cards strip.
    ui.horizontal_wrapped(|ui| {
        let obj_delta = format!("{:+}", record.delta_total_objects);
        draw_kpi_chip(
            ui,
            pal,
            "Objects",
            &format!("{} ({obj_delta})", record.total_objects),
            pal.text_primary,
        );
        let mem_delta = format_bytes_compact(record.delta_total_bytes.unsigned_abs());
        let mem_sign = if record.delta_total_bytes >= 0 {
            "+"
        } else {
            "-"
        };
        draw_kpi_chip(
            ui,
            pal,
            "Memory",
            &format!(
                "{} ({mem_sign}{mem_delta})",
                format_bytes_compact(record.total_estimated_bytes)
            ),
            pal.text_primary,
        );
        draw_kpi_chip(
            ui,
            pal,
            "Status",
            record.process_status.as_str(),
            pal.text_primary,
        );
        draw_kpi_chip(
            ui,
            pal,
            "Verdict",
            record.leak_status.as_str(),
            pal.leak_color(record.leak_status),
        );
        draw_kpi_chip(
            ui,
            pal,
            if is_pinned { "Pinned @" } else { "Latest @" },
            &record.local_timestamp(),
            if is_pinned { pal.growing } else { pal.accent },
        );
    });

    ui.add_space(6.0);

    // Split middle area: resource breakdown table + collapsible chart.
    ui.label(
        RichText::new(if is_pinned {
            format!("Resource Breakdown — pinned record #{}", record.sequence_no)
        } else {
            "Resource Breakdown — live (toggle checkboxes to plot)".to_owned()
        })
        .strong(),
    );

    let total_obj_denom = record.total_objects.max(1) as f64;
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            // Built-in series toggles.
            ui.horizontal_wrapped(|ui| {
                let mut total_on = vm.enabled_series.contains(&ChartSeriesKey::TotalObjects);
                if ui.checkbox(&mut total_on, "Plot: Total Objects").changed() {
                    vm.toggle_series(ChartSeriesKey::TotalObjects);
                }
                let mut mem_on = vm.enabled_series.contains(&ChartSeriesKey::MemoryKiB);
                if ui.checkbox(&mut mem_on, "Plot: Est. Mem (KiB)").changed() {
                    vm.toggle_series(ChartSeriesKey::MemoryKiB);
                }
            });
            ui.separator();

            ScrollArea::vertical()
                .id_salt("breakdown_scroll")
                .max_height(140.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            [34.0, 16.0],
                            egui::Label::new(RichText::new("Plot").strong()),
                        );
                        ui.add_sized(
                            [120.0, 16.0],
                            egui::Label::new(RichText::new("Resource").strong()),
                        );
                        ui.add_sized(
                            [74.0, 16.0],
                            egui::Label::new(RichText::new("Count").strong()),
                        );
                        ui.add_sized(
                            [90.0, 16.0],
                            egui::Label::new(RichText::new("Bytes").strong()),
                        );
                        ui.add_sized(
                            [72.0, 16.0],
                            egui::Label::new(RichText::new("Δ 1s").strong()),
                        );
                        ui.add_sized(
                            [82.0, 16.0],
                            egui::Label::new(RichText::new("Δ Session").strong()),
                        );
                        ui.add_sized(
                            [68.0, 16.0],
                            egui::Label::new(RichText::new("% Obj").strong()),
                        );
                    });

                    for entry in record.resources.iter() {
                        let key = ChartSeriesKey::Resource(entry.type_id);
                        let mut plotted = vm.enabled_series.contains(&key);
                        let label = state.history.registry().label(entry.type_id);
                        let delta_1s = GuiViewModel::compute_delta_for_record(
                            &state.history,
                            record_idx,
                            entry.type_id,
                        );
                        let delta_sess = GuiViewModel::compute_session_delta_for_record(
                            &state.history,
                            record_idx,
                            entry.type_id,
                        );
                        let pct = (f64::from(entry.count) / total_obj_denom) * 100.0;
                        let bytes_str = entry
                            .bytes_opt()
                            .map_or_else(|| "n/a".to_owned(), format_bytes_compact);

                        ui.horizontal(|ui| {
                            if ui
                                .add_sized([34.0, 18.0], egui::Checkbox::without_text(&mut plotted))
                                .changed()
                            {
                                vm.toggle_series(key);
                            }
                            ui.add_sized([120.0, 18.0], egui::Label::new(label));
                            ui.add_sized(
                                [74.0, 18.0],
                                egui::Label::new(
                                    RichText::new(entry.count.to_string()).monospace(),
                                ),
                            );
                            ui.add_sized(
                                [90.0, 18.0],
                                egui::Label::new(RichText::new(bytes_str).monospace()),
                            );
                            ui.add_sized(
                                [72.0, 18.0],
                                egui::Label::new(
                                    RichText::new(format!("{delta_1s:+}"))
                                        .monospace()
                                        .color(delta_color(delta_1s, pal)),
                                ),
                            );
                            ui.add_sized(
                                [82.0, 18.0],
                                egui::Label::new(
                                    RichText::new(format!("{delta_sess:+}"))
                                        .monospace()
                                        .color(delta_color(delta_sess, pal)),
                                ),
                            );
                            ui.add_sized(
                                [68.0, 18.0],
                                egui::Label::new(RichText::new(format!("{pct:.1}%")).monospace()),
                            );
                        });
                    }
                });
        });

    ui.add_space(6.0);

    // Interactive multi-series plot with O(N) min/max downsampling over 10,000 points.
    if let Some(clicked_idx) = draw_multi_series_plot(
        ui,
        &state.history,
        state.generation,
        &vm.enabled_series,
        vm.selected_history_index,
        pal,
        plot_cache,
    ) {
        vm.pin_history_index(clicked_idx, state.history.len());
    }

    ui.add_space(6.0);

    // Virtualized 10,000-row history table (row 0 = newest record!).
    let visible_indices = state.history.visible_indices(vm.hide_unchanged);
    let total_len = state.history.len();
    let visible_len = visible_indices.len();
    let hidden_count = total_len.saturating_sub(visible_len);
    let stats = state.history.unchanged_stats();
    let purged_total = state.history.purged_unchanged_count();

    ui.horizontal_wrapped(|ui| {
        let heading = match vm.lang {
            Language::Ru => {
                if vm.hide_unchanged {
                    format!("История (показано {visible_len} / {total_len}, скрыто {hidden_count})")
                } else {
                    format!("История (новые сверху: {total_len})")
                }
            }
            Language::En => {
                if vm.hide_unchanged {
                    format!(
                        "History (changed: {visible_len} / {total_len}, hidden: {hidden_count})"
                    )
                } else {
                    format!("History (newest first: {total_len})")
                }
            }
        };
        ui.label(RichText::new(heading).strong());

        if purged_total > 0 {
            let badge = match vm.lang {
                Language::Ru => format!("Удалено: {purged_total}"),
                Language::En => format!("Purged: {purged_total}"),
            };
            ui.colored_label(pal.paused_badge, RichText::new(badge).small().monospace());
        }

        let toggle_lbl = match (vm.lang, vm.hide_unchanged) {
            (Language::Ru, false) => "Скрыть без изменений".to_owned(),
            (Language::Ru, true) => format!("Показать все (скрыто: {hidden_count})"),
            (Language::En, false) => "Hide unchanged".to_owned(),
            (Language::En, true) => format!("Show all (hidden: {hidden_count})"),
        };
        let toggle_tip = match vm.lang {
            Language::Ru => "Сравнивает состав ресурсов, байты, статусы, события и метаданные с предыдущим тиком (шум vm_rss_bytes игнорируется). Опорный и новейший снимки всегда остаются видны.",
            Language::En => "Compares resource entries, bytes, statuses, events, and metadata against the previous tick (pure vm_rss_bytes jitter is ignored). Anchor and latest snapshots always remain visible.",
        };
        if ui
            .selectable_label(vm.hide_unchanged, toggle_lbl)
            .on_hover_text(toggle_tip)
            .clicked()
        {
            vm.toggle_hide_unchanged(&state.history);
        }

        let purge_lbl = match vm.lang {
            Language::Ru => format!("Удалить без изменений ({})", stats.purgeable_count),
            Language::En => format!("Delete unchanged ({})", stats.purgeable_count),
        };
        let purge_tip = match vm.lang {
            Language::Ru => "Безвозвратно удаляет промежуточные неизменившиеся снимки, освобождая слоты очереди и память. Новейший и опорный снимки сохраняются.",
            Language::En => "Permanently deletes interior unchanged snapshots to free queue slots and memory. Latest and anchor snapshots are preserved.",
        };
        if ui
            .add_enabled(
                stats.purgeable_count > 0 && !vm.worker_busy,
                egui::Button::new(purge_lbl),
            )
            .on_hover_text(purge_tip)
            .clicked()
        {
            vm.confirm_purge_unchanged = true;
        }

        if ui
            .small_button(if vm.show_process_drawer {
                "Hide Process & Debug"
            } else {
                "Process & Debug"
            })
            .clicked()
        {
            vm.show_process_drawer = !vm.show_process_drawer;
        }
    });

    if vm.confirm_purge_unchanged && stats.purgeable_count > 0 {
        Frame::new()
            .fill(pal.orphaned_bg)
            .stroke(Stroke::new(1.2_f32, pal.growing))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let est = format_bytes_compact(stats.estimated_bytes_freed as u64);
                    let prompt = match vm.lang {
                        Language::Ru => format!(
                            "Удалить навсегда {} неизменившихся снимков (~{est})? Новейший и опорный снимки сохранятся.",
                            stats.purgeable_count
                        ),
                        Language::En => format!(
                            "Permanently delete {} unchanged snapshot(s) (~{est})? Latest & anchor snapshots stay intact.",
                            stats.purgeable_count
                        ),
                    };
                    ui.colored_label(pal.growing, RichText::new(prompt).strong());
                    let confirm_lbl = match vm.lang {
                        Language::Ru => "Удалить навсегда",
                        Language::En => "Delete permanently",
                    };
                    let cancel_lbl = match vm.lang {
                        Language::Ru => "Отмена",
                        Language::En => "Cancel",
                    };
                    if ui
                        .button(RichText::new(confirm_lbl).strong().color(pal.orphaned))
                        .clicked()
                    {
                        vm.confirm_purge_unchanged = false;
                        actions.commands.push(WorkerCommand::PurgeUnchangedHistory);
                    }
                    if ui.button(cancel_lbl).clicked() {
                        vm.confirm_purge_unchanged = false;
                    }
                });
            });
        ui.add_space(4.0);
    }

    if vm.show_process_drawer {
        draw_process_debug_drawer(ui, state, log_buffer, pal);
        ui.add_space(6.0);
    }

    Frame::new()
        .fill(pal.bg_card_alt)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add_sized([64.0, 16.0], egui::Label::new(RichText::new("#").strong()));
                ui.add_sized(
                    [174.0, 16.0],
                    egui::Label::new(RichText::new("Timestamp").strong()),
                );
                ui.add_sized(
                    [120.0, 16.0],
                    egui::Label::new(RichText::new("Status").strong()),
                );
                ui.add_sized(
                    [78.0, 16.0],
                    egui::Label::new(RichText::new("Objects").strong()),
                );
                ui.add_sized(
                    [72.0, 16.0],
                    egui::Label::new(RichText::new("Δ Obj").strong()),
                );
                ui.add_sized(
                    [90.0, 16.0],
                    egui::Label::new(RichText::new("Memory").strong()),
                );
                ui.label(RichText::new("Events").strong());
            });
        });

    ScrollArea::vertical()
        .id_salt("history_10k_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, 21.0, visible_len, |ui, range| {
            for vis_idx in range {
                let Some(&idx) = visible_indices.get(vis_idx) else {
                    continue;
                };
                let Some(rec) = state.history.get(idx) else {
                    continue;
                };
                let is_selected = vm.selected_history_index == Some(idx)
                    || (vm.selected_history_index.is_none() && idx == 0);
                let ts_label = if idx == 0 && state.history.is_record_unchanged(0) {
                    format!("{} =", rec.local_timestamp())
                } else {
                    rec.local_timestamp()
                };
                let events_text = if rec.events_slice().is_empty() {
                    "—".to_owned()
                } else {
                    rec.events_slice()
                        .iter()
                        .map(|e| e.format_short())
                        .collect::<Vec<_>>()
                        .join("; ")
                };

                let bg = if is_selected {
                    pal.accent.gamma_multiply(0.18)
                } else if vis_idx % 2 == 0 {
                    Color32::TRANSPARENT
                } else {
                    pal.bg_card.gamma_multiply(0.55)
                };

                let resp = Frame::new()
                    .fill(bg)
                    .inner_margin(egui::Margin::symmetric(8, 1))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [64.0, 18.0],
                                egui::Label::new(
                                    RichText::new(rec.sequence_no.to_string()).monospace(),
                                ),
                            );
                            ui.add_sized(
                                [174.0, 18.0],
                                egui::Label::new(RichText::new(ts_label).monospace()),
                            );
                            ui.add_sized(
                                [120.0, 18.0],
                                egui::Label::new(rec.process_status.as_str()).truncate(),
                            );
                            ui.add_sized(
                                [78.0, 18.0],
                                egui::Label::new(
                                    RichText::new(rec.total_objects.to_string()).monospace(),
                                ),
                            );
                            ui.add_sized(
                                [72.0, 18.0],
                                egui::Label::new(
                                    RichText::new(format!("{:+}", rec.delta_total_objects))
                                        .monospace()
                                        .color(delta_color(rec.delta_total_objects, pal)),
                                ),
                            );
                            ui.add_sized(
                                [90.0, 18.0],
                                egui::Label::new(
                                    RichText::new(format_bytes_compact(rec.total_estimated_bytes))
                                        .monospace(),
                                ),
                            );
                            ui.label(RichText::new(events_text).small().color(pal.text_muted));
                        });
                    })
                    .response
                    .interact(egui::Sense::click());

                if resp.clicked() {
                    if idx == 0 {
                        vm.return_to_live();
                    } else {
                        vm.pin_history_index(idx, total_len);
                    }
                }
            }
        });
}

/// Extension hook inside `AppWatch` for Task 029 (1:1 Visual Elements & leaking objects viewer).
fn draw_visual_elements_hook(ui: &mut Ui, vm: &GuiViewModel, client_id: u32, pal: Palette) {
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.heading("Visual Elements Inspector (Task 029 Hook)");
            ui.add_space(6.0);
            ui.label(format!(
                "Target client: {} — core visual capture engine (`core::visual`) is already implemented.",
                format_client_id(client_id)
            ));
            ui.label(
                "Task 029 will mount the interactive window tree, 1:1 lightbox viewer, duplicate leak clusterer, and RGBA inspector directly inside this sub-tab without refactoring AppWatch.",
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!(
                    "CLI preview today: display-inspector --inspect-visual --client-id {}",
                    format_client_id(client_id)
                ))
                .monospace()
                .color(pal.accent),
            );
            let _ = vm;
        });
}

/// Renders Tab 2 (`System & Display`) backed by `SystemDisplayProfile` (Task 024).
/// Full interactive filters, provenance table, and pipeline cards expand in Task 025.
pub fn draw_system_display_view(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    pal: Palette,
    actions: &mut ViewActions,
) {
    ui.horizontal_wrapped(|ui| {
        let refresh_lbl = match vm.lang {
            Language::Ru => "Обновить профиль (F5)",
            Language::En => "Refresh Profile (F5)",
        };
        if ui
            .add_enabled(
                !vm.worker_busy,
                egui::Button::new(RichText::new(refresh_lbl).strong()),
            )
            .clicked()
        {
            actions.commands.push(WorkerCommand::RefreshSystemProfile);
        }

        if let Some(ref profile) = vm.system_profile {
            ui.label(
                RichText::new(format!(
                    "{}  ({} ms)",
                    profile.collected_at, profile.total_duration_ms
                ))
                .monospace()
                .color(pal.accent),
            );
            if ui.button("Copy Summary").clicked() {
                actions.copy_text = Some(profile.format_human(vm.lang, vm.show_debug_drawer));
            }
        }
    });

    ui.add_space(6.0);

    let Some(ref profile) = vm.system_profile else {
        ui.label(RichText::new("Collecting System & Display profile…").color(pal.text_muted));
        return;
    };

    // Pipeline headline card.
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.label(
                RichText::new(profile.pipeline.primary_method.badge(vm.lang))
                    .strong()
                    .size(15.0)
                    .color(pal.accent),
            );
            ui.label(profile.pipeline.headline(vm.lang));
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                for (i, stage) in profile.pipeline.stages.iter().enumerate() {
                    if i > 0 {
                        ui.label(RichText::new("→").color(pal.text_muted));
                    }
                    Frame::new()
                        .fill(pal.bg_card_alt)
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new(stage.stage_name(vm.lang)).small().strong());
                                ui.label(RichText::new(&stage.value).monospace().small());
                            });
                        });
                }
            });
        });

    ui.add_space(8.0);

    ScrollArea::vertical()
        .id_salt("sys_display_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.label(
                RichText::new(format!(
                    "Sources inspected: {} (read/found: {}, missing/unset: {}, denied: {}) — full interactive provenance explorer arrives in Task 025.",
                    profile.sources_summary().total,
                    profile.sources_summary().read_or_found,
                    profile.sources_summary().missing_or_unset,
                    profile.sources_summary().permission_denied
                ))
                .small()
                .color(pal.text_muted),
            );
            ui.add_space(4.0);
            let report_text = profile.format_human(vm.lang, vm.show_debug_drawer);
            ui.add(
                egui::TextEdit::multiline(&mut report_text.as_str())
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY)
                    .desired_rows(28),
            );
        });
}

/// Renders the live in-memory `DebugLogBuffer` drawer.
pub fn draw_debug_drawer(ui: &mut Ui, log_buffer: &DebugLogBuffer, lang: Language, pal: Palette) {
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.label(
                RichText::new(format!(
                    "{} ({} entries)",
                    t(lang, TextKey::DebugPanelTitle),
                    log_buffer.len()
                ))
                .strong(),
            );
            ScrollArea::vertical()
                .id_salt("debug_drawer_scroll")
                .max_height(130.0)
                .show(ui, |ui| {
                    for entry in log_buffer.snapshot_newest_first() {
                        let color = match entry.level {
                            LogLevel::Error => pal.orphaned,
                            LogLevel::Warn => pal.growing,
                            LogLevel::Info => pal.text_primary,
                            LogLevel::Debug | LogLevel::Trace => pal.text_muted,
                        };
                        ui.label(
                            RichText::new(entry.format_line())
                                .monospace()
                                .small()
                                .color(color),
                        );
                    }
                });
        });
}

fn draw_process_debug_drawer(
    ui: &mut Ui,
    state: &SharedGuiState,
    log_buffer: &DebugLogBuffer,
    pal: Palette,
) {
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            if let Some(latest) = state.history.latest() {
                let m = &latest.meta;
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("PID: {:?}", m.pid))
                            .monospace()
                            .small(),
                    );
                    ui.label(
                        RichText::new(format!(
                            "Starttime: {:?}",
                            m.process_identity.map(|i| i.starttime_ticks)
                        ))
                        .monospace()
                        .small(),
                    );
                    ui.label(
                        RichText::new(format!("UID: {:?}", m.uid))
                            .monospace()
                            .small(),
                    );
                    ui.label(
                        RichText::new(format!(
                            "VmRSS: {}",
                            format_bytes_compact(latest.vm_rss_bytes)
                        ))
                        .monospace()
                        .small(),
                    );
                    ui.label(
                        RichText::new(format!("Dropped: {}", state.history.dropped_count()))
                            .monospace()
                            .small(),
                    );
                });
                if let Some(ref exe) = m.exe_path {
                    ui.label(
                        RichText::new(format!("exe: {}", exe.display()))
                            .monospace()
                            .small(),
                    );
                }
                if let Some(ref cmd) = m.cmdline_redacted {
                    ui.label(RichText::new(format!("cmd: {cmd}")).monospace().small());
                }
                if !m.window_titles.is_empty() {
                    ui.label(
                        RichText::new(format!("windows: {}", m.window_titles.join(" | ")))
                            .monospace()
                            .small(),
                    );
                }
            }
            if let Some(ref srv) = state.last_server_info {
                ui.label(
                    RichText::new(format!(
                        "XRes: {:?} | poll: {} ms | RECORD: {} | RandR: {} | SHM: {} | XFixes: {}",
                        srv.extensions.xres_version,
                        srv.poll_duration_ms,
                        srv.extensions.has_record,
                        srv.extensions.has_randr,
                        srv.extensions.has_shm,
                        srv.extensions.has_xfixes
                    ))
                    .monospace()
                    .small()
                    .color(pal.text_muted),
                );
            }
            let stats = state.history.unchanged_stats();
            ui.label(
                RichText::new(format!(
                    "History queue: {}/{} | Unchanged: {} | Purgeable: {} | Purged total: {} | Dropped: {} | Est. RAM: {}",
                    state.history.len(),
                    state.history.max_records(),
                    stats.unchanged_total,
                    stats.purgeable_count,
                    state.history.purged_unchanged_count(),
                    state.history.dropped_count(),
                    format_bytes_compact(state.history.estimated_memory_bytes() as u64)
                ))
                .monospace()
                .small()
                .color(pal.text_muted),
            );
            let _ = log_buffer;
        });
}

fn draw_kpi_chip(ui: &mut Ui, pal: Palette, label: &str, value: &str, value_color: Color32) {
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{label}:"))
                        .small()
                        .color(pal.text_muted),
                );
                ui.label(RichText::new(value).monospace().strong().color(value_color));
            });
        });
}

fn draw_error_banner(
    ui: &mut Ui,
    err: &display_inspector_core::ErrorReport,
    lang: Language,
    show_debug: bool,
    pal: Palette,
) {
    Frame::new()
        .fill(pal.orphaned_bg)
        .stroke(Stroke::new(1.0_f32, pal.orphaned))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.label(
                RichText::new(err.format_human(lang, show_debug))
                    .monospace()
                    .color(pal.text_primary),
            );
        });
}

fn sort_header(ui: &mut Ui, vm: &mut GuiViewModel, title: &str, key: AppListSortKey, width: f32) {
    let arrow = if vm.sort_key == key {
        if vm.sort_descending {
            " ↓"
        } else {
            " ↑"
        }
    } else {
        ""
    };
    let resp = ui.add_sized(
        [width, 18.0],
        egui::Button::new(RichText::new(format!("{title}{arrow}")).strong()).frame(false),
    );
    if resp.clicked() {
        vm.toggle_sort(key);
    }
}

fn filter_and_sort_clients<'a>(
    snap: &'a display_inspector_core::ClientListSnapshot,
    vm: &GuiViewModel,
) -> Vec<&'a AppResourceSummary> {
    let query = vm.search_query.trim().to_ascii_lowercase();
    let mut rows: Vec<&AppResourceSummary> = snap
        .clients
        .iter()
        .filter(|c| {
            if vm.leaks_only && (c.is_self || c.leak_status == LeakStatus::Ok) {
                return false;
            }
            if !query.is_empty() {
                let name_hit = c.app_name.to_ascii_lowercase().contains(&query);
                let id_hit = c.client_id_hex().to_ascii_lowercase().contains(&query);
                let pid_hit = c.pid.is_some_and(|p| p.to_string().contains(&query));
                let win_hit = snap.details_by_client.get(&c.client_id).is_some_and(|d| {
                    d.windows.iter().any(|w| {
                        w.title
                            .as_deref()
                            .is_some_and(|t| t.to_ascii_lowercase().contains(&query))
                            || w.wm_class.as_ref().is_some_and(|(inst, cls)| {
                                inst.to_ascii_lowercase().contains(&query)
                                    || cls.to_ascii_lowercase().contains(&query)
                            })
                    })
                });
                return name_hit || id_hit || pid_hit || win_hit;
            }
            true
        })
        .collect();

    rows.sort_by(|a, b| {
        let ord = match vm.sort_key {
            AppListSortKey::AppName => a.app_name.to_lowercase().cmp(&b.app_name.to_lowercase()),
            AppListSortKey::Pid => a.pid.cmp(&b.pid),
            AppListSortKey::ClientId => a.client_id.cmp(&b.client_id),
            AppListSortKey::TotalObjects => a.total_objects.cmp(&b.total_objects),
            AppListSortKey::MemoryBytes => a.total_estimated_bytes.cmp(&b.total_estimated_bytes),
            AppListSortKey::LeakStatus => a
                .leak_status
                .cmp(&b.leak_status)
                .then_with(|| a.total_objects.cmp(&b.total_objects)),
        };
        let ordered = if vm.sort_descending {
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

fn delta_color(delta: i64, pal: Palette) -> Color32 {
    if delta > 0 {
        pal.suspected
    } else if delta < 0 {
        pal.ok
    } else {
        pal.text_muted
    }
}
