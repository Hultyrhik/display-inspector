//! GUI screen renderers for Top Tab Bar, `AppList`, `AppWatch`, `System & Display`, and `Debug`.

use std::cmp::Ordering;

use display_inspector_core::{
    format_bytes_compact, format_client_id, format_number_spaced, t, AppListSortKey,
    AppResourceSummary, DebugLogBuffer, InfoCategory, Language, LeakStatus, LogLevel,
    ServerHealthLevel, ServerHealthSnapshot, SessionMode, SourceAccessStatus, SystemDisplayProfile,
    TextKey, WatchState, XidSpaceInfo, CLIENT_XID_CRITICAL_PCT, CLIENT_XID_WARNING_PCT,
    DEFAULT_MAX_RECORDS,
};
use egui::{Color32, CornerRadius, Frame, Rect, RichText, ScrollArea, Stroke, Ui};

use super::fonts::format_zoom_percent;
use super::plot::{draw_multi_series_plot, PlotCache};
use super::table::{
    draw_split_bar, draw_table_header, draw_table_row, draw_table_row_fixed_height, rects_overlap,
    solve_column_widths, RowStyle, SplitBarMode, APP_LIST_COLUMNS, APP_LIST_TABLE_PARAMS,
    BREAKDOWN_COLUMNS, BREAKDOWN_TABLE_PARAMS, HISTORY_COLUMNS, HISTORY_TABLE_PARAMS,
};
use super::theme::{Palette, ThemeMode};
use super::viewmodel::{
    format_uptime_compact, history_display_row_count, history_placeholder_count,
    history_viewport_height, AppWatchSubTab, ChartSeriesKey, GuiViewModel, LayoutDiagnostics,
    SourceStatusFilter, SystemDisplayUiState, TopTab, MIN_VISIBLE_HISTORY_ROWS,
};
use super::worker::{SharedGuiState, WorkerCommand};

/// User actions produced by view widgets and dispatched by `GuiApp`.
#[derive(Debug, Default)]
pub struct ViewActions {
    pub commands: Vec<WorkerCommand>,
    pub copy_text: Option<String>,
    pub open_visual_leaks: bool,
}

/// Measured widget rectangles produced by [`draw_top_tab_bar`] for overlap telemetry and tests.
#[derive(Debug, Clone, Default)]
pub struct TopBarMetrics {
    pub items: Vec<(&'static str, Rect)>,
    pub mode: Option<SplitBarMode>,
}

impl TopBarMetrics {
    /// Returns the number of pairwise overlaps among measured top bar controls.
    #[must_use]
    pub fn overlap_count(&self) -> usize {
        let mut overlaps = 0usize;
        for i in 0..self.items.len() {
            for j in (i + 1)..self.items.len() {
                if rects_overlap(self.items[i].1, self.items[j].1, 0.5) {
                    overlaps += 1;
                }
            }
        }
        overlaps
    }
}

/// Renders the persistent top navigation bar with first-class tabs (`Applications` & `System & Display`).
pub fn draw_top_tab_bar(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    state: &SharedGuiState,
    pal: Palette,
    actions: &mut ViewActions,
) -> TopBarMetrics {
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
                format!("Приложения ({client_count} · !{leak_count})")
            } else {
                format!("Приложения ({client_count})")
            },
            format!("Система и дисплей ({method_badge} · {monitors_badge})"),
        ),
        Language::En => (
            if leak_count > 0 {
                format!("Applications ({client_count} · !{leak_count})")
            } else {
                format!("Applications ({client_count})")
            },
            format!("System & Display ({method_badge} · {monitors_badge})"),
        ),
    };

    let mut metrics = TopBarMetrics::default();
    let mut left_items: Vec<(&'static str, Rect)> = Vec::with_capacity(2);
    let mut right_items: Vec<(&'static str, Rect)> = Vec::with_capacity(7);
    let mut clicked_tab: Option<TopTab> = None;
    let mut toggle_theme = false;
    let mut zoom_delta: f32 = 0.0;
    let mut do_zoom_reset = false;
    let mut toggle_debug = false;
    let mut rescan_displays = false;
    let mut requested_switch: Option<String> = None;

    let lang = vm.lang;
    let active_tab = vm.active_tab;
    let theme = vm.theme;
    let zoom_factor = vm.zoom_factor;
    let worker_busy = vm.worker_busy;
    let show_debug_drawer = vm.show_debug_drawer;
    let active_label = vm.active_display_spec.as_deref().unwrap_or(":0").to_owned();
    let active_badge = vm
        .discovered_displays
        .iter()
        .find(|d| d.display == active_label)
        .map(|d| d.server_kind.short_badge())
        .unwrap_or("X11");
    let displays = vm.discovered_displays.clone();
    let has_history = !state.history.is_empty();

    let mode = draw_split_bar(
        ui,
        "top_tab_bar_split",
        10.0,
        |ui| {
            let apps_active = active_tab == TopTab::Applications;
            let apps_tip = match lang {
                Language::Ru => "Список приложений и ресурсов (Ctrl+1 / Alt+1)",
                Language::En => "Applications & resources list (Ctrl+1 / Alt+1)",
            };
            let apps_resp = ui
                .selectable_label(apps_active, RichText::new(&apps_label).strong())
                .on_hover_text(apps_tip);
            left_items.push(("tab_applications", apps_resp.rect));
            if apps_resp.clicked() {
                clicked_tab = Some(TopTab::Applications);
            }

            let sys_active = active_tab == TopTab::SystemDisplay;
            let sys_tip = match lang {
                Language::Ru => "Профиль ОС, стека вывода и источников (Ctrl+2 / Alt+2)",
                Language::En => "OS, display pipeline & sources profile (Ctrl+2 / Alt+2)",
            };
            let sys_resp = ui
                .selectable_label(sys_active, RichText::new(&sys_label).strong())
                .on_hover_text(sys_tip);
            left_items.push(("tab_system_display", sys_resp.rect));
            if sys_resp.clicked() {
                clicked_tab = Some(TopTab::SystemDisplay);
            }
        },
        |ui| {
            // Natural left-to-right order: [Polling…] [Theme] [Display] [-] [100%] [+] [Debug Info].
            if worker_busy {
                let busy_lbl = match lang {
                    Language::Ru => "● Опрос…",
                    Language::En => "● Polling…",
                };
                let busy_resp = ui.colored_label(pal.accent, busy_lbl);
                right_items.push(("status_polling", busy_resp.rect));
            }

            let (theme_lbl, theme_tip) = match (lang, theme) {
                (Language::Ru, ThemeMode::Dark) => ("Светлая", "Переключить на светлую тему"),
                (Language::Ru, ThemeMode::Light) => ("Тёмная", "Переключить на тёмную тему"),
                (Language::En, ThemeMode::Dark) => ("Light", "Switch to Light theme"),
                (Language::En, ThemeMode::Light) => ("Dark", "Switch to Dark theme"),
            };
            let theme_resp = ui.button(theme_lbl).on_hover_text(theme_tip);
            right_items.push(("btn_theme", theme_resp.rect));
            if theme_resp.clicked() {
                toggle_theme = true;
            }

            // Compact multi-display selector dropdown kept cleanly separate from zoom controls.
            let display_tip = match lang {
                Language::Ru => format!("Выбрать X11-дисплей (текущий: {active_label})"),
                Language::En => format!("Switch X11 display (active: {active_label})"),
            };
            let combo_resp = egui::ComboBox::from_id_salt("top_display_switcher")
                .selected_text(format!("{active_label} [{active_badge}]"))
                .width(124.0)
                .show_ui(ui, |ui| {
                    if ui
                        .small_button(match lang {
                            Language::Ru => "Обновить список дисплеев",
                            Language::En => "Rescan displays",
                        })
                        .clicked()
                    {
                        rescan_displays = true;
                    }
                    ui.separator();
                    for d in &displays {
                        let perm_tag = match d.availability {
                            display_inspector_core::DisplayAvailability::PermissionDenied => {
                                " [locked]"
                            }
                            display_inspector_core::DisplayAvailability::IdleOnDemand => " [idle]",
                            display_inspector_core::DisplayAvailability::SshForwarded => " [ssh]",
                            display_inspector_core::DisplayAvailability::WaylandNative => {
                                " [wayland]"
                            }
                            _ => "",
                        };
                        let label =
                            format!("{} [{}]{perm_tag}", d.display, d.server_kind.short_badge());
                        let is_selected = active_label == d.display;
                        let selectable = d.is_x11()
                            && d.availability
                                != display_inspector_core::DisplayAvailability::PermissionDenied;
                        let resp = ui.add_enabled(
                            selectable,
                            egui::SelectableLabel::new(is_selected, label),
                        );
                        let resp = if let Some(hint) = &d.hint {
                            resp.on_hover_text(hint)
                        } else {
                            resp
                        };
                        if resp.clicked() && !is_selected {
                            requested_switch = Some(d.display.clone());
                        }
                    }
                });
            let combo_rect = combo_resp.response.rect;
            let _ = combo_resp.response.on_hover_text(display_tip);
            right_items.push(("display_selector", combo_rect));

            // Contiguous zoom button group (`[-]` `[100%]` `[+]`) in natural left-to-right order.
            let minus_tip = match lang {
                Language::Ru => "Уменьшить масштаб (Ctrl+-)",
                Language::En => "Zoom out (Ctrl+-)",
            };
            let reset_tip = match lang {
                Language::Ru => "Сбросить масштаб к 100% (Ctrl+0)",
                Language::En => "Reset zoom to 100% (Ctrl+0)",
            };
            let plus_tip = match lang {
                Language::Ru => "Увеличить масштаб (Ctrl++)",
                Language::En => "Zoom in (Ctrl++)",
            };
            let minus_resp = ui.small_button("-").on_hover_text(minus_tip);
            right_items.push(("zoom_minus", minus_resp.rect));
            if minus_resp.clicked() {
                zoom_delta = -1.0;
            }

            let reset_resp = ui
                .small_button(format_zoom_percent(zoom_factor))
                .on_hover_text(reset_tip);
            right_items.push(("zoom_reset", reset_resp.rect));
            if reset_resp.clicked() {
                do_zoom_reset = true;
            }

            let plus_resp = ui.small_button("+").on_hover_text(plus_tip);
            right_items.push(("zoom_plus", plus_resp.rect));
            if plus_resp.clicked() {
                zoom_delta = 1.0;
            }

            let debug_lbl = t(lang, TextKey::DebugPanelTitle);
            let debug_tip = match lang {
                Language::Ru => "Показать/скрыть панель отладки и диагностики вёрстки",
                Language::En => "Toggle Debug & layout diagnostics drawer",
            };
            let debug_resp = ui
                .selectable_label(show_debug_drawer, debug_lbl)
                .on_hover_text(debug_tip);
            right_items.push(("btn_debug", debug_resp.rect));
            if debug_resp.clicked() {
                toggle_debug = true;
            }
        },
    );

    if let Some(tab) = clicked_tab {
        vm.switch_tab(tab);
        if tab == TopTab::SystemDisplay && vm.system_profile.is_none() && !vm.worker_busy {
            actions.commands.push(WorkerCommand::RefreshSystemProfile);
        }
    }
    if toggle_theme {
        vm.theme = vm.theme.toggled();
    }
    if zoom_delta.abs() > f32::EPSILON {
        vm.zoom_step(zoom_delta);
    }
    if do_zoom_reset {
        vm.zoom_reset();
    }
    if toggle_debug {
        vm.show_debug_drawer = !vm.show_debug_drawer;
    }
    if rescan_displays {
        vm.discovered_displays = display_inspector_core::discover_displays();
    }
    if let Some(target) = requested_switch {
        if has_history {
            vm.pending_display_switch = Some(target);
        } else {
            actions
                .commands
                .push(WorkerCommand::SwitchDisplay { display: target });
        }
    }

    metrics.items.extend(left_items);
    metrics.items.extend(right_items);
    metrics.mode = Some(mode);
    vm.layout_diag.header_mode = match mode {
        SplitBarMode::SingleRow => "1-row",
        SplitBarMode::TwoRows => "2-row",
    };

    // Confirmation dialog when switching displays with non-empty history buffer.
    if let Some(target_display) = vm.pending_display_switch.clone() {
        let mut keep_open = true;
        let title = match vm.lang {
            Language::Ru => "Переключить дисплей?",
            Language::En => "Switch Display?",
        };
        let body = match vm.lang {
            Language::Ru => format!(
                "В буфере истории {} записей. Переключение на {target_display} очистит текущее наблюдение.",
                state.history.len()
            ),
            Language::En => format!(
                "History buffer has {} record(s). Switching to {target_display} will reset the active watch.",
                state.history.len()
            ),
        };
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ui.ctx(), |ui| {
                ui.label(body);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let save_lbl = match vm.lang {
                        Language::Ru => "Сохранить и переключить",
                        Language::En => "Save & Switch",
                    };
                    if ui.button(save_lbl).clicked() {
                        vm.pending_save_then_switch = Some(target_display.clone());
                        actions
                            .commands
                            .push(WorkerCommand::ExportHistoryTxt { path: None });
                        keep_open = false;
                    }
                    let discard_lbl = match vm.lang {
                        Language::Ru => "Переключить без сохранения",
                        Language::En => "Switch without Saving",
                    };
                    if ui.button(discard_lbl).clicked() {
                        actions.commands.push(WorkerCommand::SwitchDisplay {
                            display: target_display.clone(),
                        });
                        keep_open = false;
                    }
                    let cancel_lbl = match vm.lang {
                        Language::Ru => "Отмена",
                        Language::En => "Cancel",
                    };
                    if ui.button(cancel_lbl).clicked() {
                        keep_open = false;
                    }
                });
            });
        if !keep_open {
            vm.pending_display_switch = None;
        }
    }

    metrics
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
                .desired_width(ui.available_width().clamp(120.0, 250.0))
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

    if let Some(health) = state.last_server_health.as_ref() {
        draw_server_health_card(ui, health, vm.lang, pal, vm.show_debug_drawer, actions);
        ui.add_space(6.0);
    }

    let rows = filter_and_sort_clients(snap, vm);
    let metrics = draw_app_list_table(ui, vm, snap, &rows, pal, actions);
    vm.layout_diag.last_table_label = "AppList";
    vm.layout_diag.last_table_avail_pt = metrics.available_width;
    vm.layout_diag.last_table_used_pt = metrics.used_width;
}

/// Measured geometry of the `AppList` table for `LayoutDiagnostics` and headless tests.
#[derive(Debug, Clone, Default)]
struct AppListTableMetrics {
    available_width: f32,
    used_width: f32,
    #[cfg_attr(not(test), allow(dead_code))]
    header_width: f32,
    #[cfg_attr(not(test), allow(dead_code))]
    inspect_button_rects: Vec<Rect>,
    #[cfg_attr(not(test), allow(dead_code))]
    row_rects: Vec<Rect>,
}

fn enter_watch_for_client(vm: &mut GuiViewModel, client_id: u32, actions: &mut ViewActions) {
    vm.selected_history_index = None;
    vm.watch_sub_tab = AppWatchSubTab::Overview;
    vm.visual.reset_for_client();
    actions.commands.push(WorkerCommand::ResetVisualTracker);
    actions
        .commands
        .push(WorkerCommand::EnterWatch { client_id });
}

fn draw_app_list_table(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    snap: &display_inspector_core::ClientListSnapshot,
    rows: &[&AppResourceSummary],
    pal: Palette,
    actions: &mut ViewActions,
) -> AppListTableMetrics {
    let table_avail_w = ui.available_width().max(0.0);
    let col_widths = solve_column_widths(table_avail_w, APP_LIST_COLUMNS, APP_LIST_TABLE_PARAMS);
    let overhead = APP_LIST_TABLE_PARAMS.total_overhead(APP_LIST_COLUMNS.len());
    let used_width = col_widths.iter().sum::<f32>() + overhead;
    let lang = vm.lang;

    let (
        h_name,
        h_name_tip,
        h_pid_tip,
        h_cid_tip,
        h_status,
        h_status_tip,
        h_obj,
        h_obj_tip,
        h_mem,
        h_mem_tip,
        h_top,
        h_top_tip,
        h_leak,
        h_leak_tip,
        h_action,
        inspect_btn_lbl,
    ) = match lang {
        Language::Ru => (
            "Приложение",
            "Имя приложения или процесса (нажмите для сортировки)",
            "PID процесса (нажмите для сортировки)",
            "Базовый XID клиента (нажмите для сортировки)",
            "Статус",
            "Состояние процесса-владельца (Running, Zombie, Exited)",
            "Объекты",
            "Всего X11-объектов у клиента (нажмите для сортировки)",
            "Память",
            "Оценочный объём серверной памяти (нажмите для сортировки)",
            "Топ-ресурс",
            "Наиболее многочисленный тип серверных ресурсов",
            "Утечки",
            "Вердикт детектора утечек (нажмите для сортировки)",
            "Действие",
            "Открыть",
        ),
        Language::En => (
            "App Name",
            "Application or process name (click to sort)",
            "Process PID (click to sort)",
            "Client XID base (click to sort)",
            "Status",
            "Owning process lifecycle state (Running, Zombie, Exited)",
            "Objects",
            "Total server objects owned by client (click to sort)",
            "Mem",
            "Estimated server-side memory usage (click to sort)",
            "Top Resource",
            "Most numerous resource type held by this client",
            "Leak Verdict",
            "Leak detector verdict (click to sort)",
            "Action",
            "Inspect",
        ),
    };

    let header_style = RowStyle {
        fill: pal.bg_card_alt,
        hover_fill: None,
        stroke: Stroke::new(1.0_f32, pal.border),
        corner_radius: CornerRadius::same(4),
        v_margin: 5,
        min_height: 22.0,
    };

    let header_width = draw_table_header(
        ui,
        table_avail_w,
        &col_widths,
        APP_LIST_COLUMNS,
        APP_LIST_TABLE_PARAMS,
        header_style,
        |ui, col_idx, _spec| match col_idx {
            0 => sort_header_cell(ui, vm, h_name, h_name_tip, AppListSortKey::AppName),
            1 => sort_header_cell(ui, vm, "PID", h_pid_tip, AppListSortKey::Pid),
            2 => sort_header_cell(ui, vm, "Client ID", h_cid_tip, AppListSortKey::ClientId),
            3 => {
                ui.label(RichText::new(h_status).strong().small())
                    .on_hover_text(h_status_tip);
            }
            4 => sort_header_cell(ui, vm, h_obj, h_obj_tip, AppListSortKey::TotalObjects),
            5 => sort_header_cell(ui, vm, h_mem, h_mem_tip, AppListSortKey::MemoryBytes),
            6 => {
                ui.label(RichText::new(h_top).strong().small())
                    .on_hover_text(h_top_tip);
            }
            7 => sort_header_cell(ui, vm, h_leak, h_leak_tip, AppListSortKey::LeakStatus),
            8 => {
                ui.label(RichText::new(h_action).strong().small());
            }
            _ => {}
        },
    );

    let mut metrics = AppListTableMetrics {
        available_width: table_avail_w,
        used_width,
        header_width,
        inspect_button_rects: Vec::new(),
        row_rects: Vec::new(),
    };

    if rows.is_empty() {
        let has_query = !vm.search_query.trim().is_empty();
        let has_leak_filter = vm.leaks_only;
        Frame::new()
            .fill(pal.bg_card)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(egui::Margin::symmetric(12, 14))
            .show(ui, |ui| {
                ui.set_min_width((table_avail_w - 24.0).max(0.0));
                ui.horizontal_wrapped(|ui| {
                    let msg = match lang {
                        Language::Ru => "Нет приложений, соответствующих текущему фильтру.",
                        Language::En => "No applications match the active filter.",
                    };
                    ui.label(RichText::new(msg).color(pal.text_muted));
                    if has_query {
                        let clear_lbl = match lang {
                            Language::Ru => "Сбросить поиск",
                            Language::En => "Clear search",
                        };
                        if ui.small_button(clear_lbl).clicked() {
                            vm.search_query.clear();
                        }
                    }
                    if has_leak_filter {
                        let show_all_lbl = match lang {
                            Language::Ru => "Показать все",
                            Language::En => "Show all",
                        };
                        if ui.small_button(show_all_lbl).clicked() {
                            vm.leaks_only = false;
                        }
                    }
                });
            });
        return metrics;
    }

    let row_height = 28.0_f32;
    let total_rows = rows.len();
    let hover_tint = match vm.theme {
        ThemeMode::Dark => Color32::from_white_alpha(14),
        ThemeMode::Light => Color32::from_black_alpha(10),
    };
    let mut inspect_client_id: Option<u32> = None;

    ScrollArea::vertical()
        .id_salt("app_list_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, row_height, total_rows, |ui, range| {
            for idx in range {
                let c = rows[idx];
                let detail = snap.details_by_client.get(&c.client_id);
                let top_res = detail
                    .and_then(|d| {
                        d.resources
                            .iter()
                            .max_by_key(|r| r.count)
                            .map(|r| format!("{} ({})", r.kind.as_str(), r.count))
                    })
                    .unwrap_or_else(|| "—".to_owned());

                let zebra_fill = if idx % 2 == 0 {
                    Color32::TRANSPARENT
                } else {
                    pal.bg_card.gamma_multiply(0.55)
                };
                let style = RowStyle {
                    fill: zebra_fill,
                    hover_fill: Some(hover_tint),
                    stroke: Stroke::NONE,
                    corner_radius: CornerRadius::ZERO,
                    v_margin: 2,
                    min_height: row_height,
                };

                let mut btn_clicked = false;
                let mut btn_rect: Option<Rect> = None;
                let row_resp = draw_table_row_fixed_height(
                    ui,
                    table_avail_w,
                    &col_widths,
                    APP_LIST_COLUMNS,
                    APP_LIST_TABLE_PARAMS,
                    style,
                    |ui, col_idx, _spec| match col_idx {
                        0 => {
                            let label = if let Some(badge) = c.container.badge() {
                                format!("{} [{badge}]", c.display_name())
                            } else {
                                c.display_name()
                            };
                            ui.add(egui::Label::new(RichText::new(label).strong()).truncate());
                        }
                        1 => {
                            let pid_txt = c.pid.map_or_else(|| "—".to_owned(), |p| p.to_string());
                            ui.add(
                                egui::Label::new(RichText::new(pid_txt).monospace().small())
                                    .truncate(),
                            );
                        }
                        2 => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(c.client_id_hex()).monospace().small(),
                                )
                                .truncate(),
                            );
                        }
                        3 => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(c.process_status.as_str())
                                        .small()
                                        .color(pal.text_muted),
                                )
                                .truncate(),
                            );
                        }
                        4 => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format_number_spaced(c.total_objects))
                                        .monospace()
                                        .small(),
                                )
                                .truncate(),
                            );
                        }
                        5 => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format_bytes_compact(c.total_estimated_bytes))
                                        .monospace()
                                        .small(),
                                )
                                .truncate(),
                            );
                        }
                        6 => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&top_res).small().color(pal.text_muted),
                                )
                                .truncate(),
                            );
                        }
                        7 => {
                            let verdict_color = pal.leak_color(c.leak_status);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(c.leak_status.as_str())
                                        .small()
                                        .strong()
                                        .color(verdict_color),
                                )
                                .truncate(),
                            );
                        }
                        8 => {
                            let resp = ui.small_button(inspect_btn_lbl);
                            btn_rect = Some(resp.rect);
                            if resp.clicked() {
                                btn_clicked = true;
                            }
                        }
                        _ => {}
                    },
                );

                metrics.row_rects.push(row_resp.rect);
                if let Some(br) = btn_rect {
                    metrics.inspect_button_rects.push(br);
                }

                let row_double_clicked = row_resp.hovered()
                    && ui.input(|i| {
                        i.pointer
                            .button_double_clicked(egui::PointerButton::Primary)
                    });
                if btn_clicked || row_double_clicked {
                    inspect_client_id = Some(c.client_id);
                }

                row_resp.on_hover_ui(|ui| {
                    ui.set_max_width(420.0);
                    let title = if c.is_self {
                        format!("{} [self]", c.app_name)
                    } else {
                        c.app_name.clone()
                    };
                    ui.label(RichText::new(title).strong());
                    if let Some(badge) = c.container.badge() {
                        ui.label(
                            RichText::new(format!("Container: {badge}"))
                                .small()
                                .color(pal.accent),
                        );
                    }
                    let pid_src = detail
                        .map(|d| d.pid_source.as_str())
                        .unwrap_or("unavailable");
                    let pid_str = c
                        .pid
                        .map_or_else(|| "—".to_owned(), |p| format!("{p} ({pid_src})"));
                    ui.label(RichText::new(format!("PID: {pid_str}")).monospace().small());
                    ui.label(
                        RichText::new(format!(
                            "Client ID: {} (mask 0x{:08x})",
                            c.client_id_hex(),
                            c.client_mask
                        ))
                        .monospace()
                        .small(),
                    );
                    if let Some(d) = detail {
                        if let Some(ref exe) = d.exe_path {
                            ui.label(
                                RichText::new(format!("Exe: {}", exe.display()))
                                    .monospace()
                                    .small()
                                    .color(pal.text_muted),
                            );
                        }
                        if let Some(ref cmd) = d.cmdline {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("Cmd: {cmd}"))
                                        .monospace()
                                        .small()
                                        .color(pal.text_muted),
                                )
                                .wrap(),
                            );
                        }
                        let titles: Vec<&str> = d
                            .windows
                            .iter()
                            .filter_map(|w| w.title.as_deref())
                            .filter(|t| !t.trim().is_empty())
                            .take(3)
                            .collect();
                        if !titles.is_empty() {
                            ui.label(
                                RichText::new(match lang {
                                    Language::Ru => format!("Окна ({}):", titles.len()),
                                    Language::En => format!("Windows ({}):", titles.len()),
                                })
                                .small()
                                .strong(),
                            );
                            for t in titles {
                                ui.add(
                                    egui::Label::new(RichText::new(format!("  • {t}")).small())
                                        .wrap(),
                                );
                            }
                        }
                    }
                    if c.leak_status != LeakStatus::Ok {
                        if let Some(ref reason) = c.leak_reason {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{}: {reason}", c.leak_status.as_str()))
                                        .small()
                                        .color(pal.leak_color(c.leak_status)),
                                )
                                .wrap(),
                            );
                        }
                    }
                });
            }
        });

    if let Some(cid) = inspect_client_id {
        enter_watch_for_client(vm, cid, actions);
    }

    metrics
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
            vm.visual.reset_for_client();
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

        if vm.watch_sub_tab == AppWatchSubTab::Overview {
            let jump_lbl = match vm.lang {
                Language::Ru => "↓ История",
                Language::En => "↓ History",
            };
            if ui
                .small_button(RichText::new(jump_lbl).color(pal.accent))
                .on_hover_text(match vm.lang {
                    Language::Ru => "Прокрутить страницу к таблице истории (20 строк)",
                    Language::En => "Scroll down to the 20-row history table",
                })
                .clicked()
            {
                vm.scroll_to_history_requested = true;
            }
        }
    });

    // Sub-tabs (clean extension hook for Task 029: Visual Elements viewer).
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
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
        super::visual_view::draw_visual_tab(ui, vm, client_id, pal, actions);
        return;
    }
    // Closing the visual tab releases all GPU textures (0 VRAM leaks in the inspector itself).
    vm.visual.clear_textures();

    let active = vm.active_record(&state.history);
    let Some((record, record_idx, is_pinned)) = active else {
        if let Some(ref err) = state.last_error {
            draw_error_banner(ui, err, vm.lang, vm.show_debug_drawer, pal);
        } else {
            ui.label(RichText::new("Collecting initial watch snapshot…").color(pal.text_muted));
        }
        return;
    };

    ScrollArea::vertical()
        .id_salt("app_watch_page_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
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
                                vm.visual.filter = super::visual_vm::VisualFilter::Leaking;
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
                            ui.colored_label(
                                pal.suspected,
                                RichText::new("SUSPECTED LEAK").strong(),
                            );
                            if let Some(reason) = state.history.latest_leak_explanations().first() {
                                ui.label(reason);
                            }
                            if ui.small_button("Show leaking elements").clicked() {
                                actions.open_visual_leaks = true;
                                vm.visual.filter = super::visual_vm::VisualFilter::Leaking;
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
                if let Some(srv) = state.last_server_info.as_ref() {
                    let xid = XidSpaceInfo::from_server_info(srv);
                    if let Some(pct) = xid.client_pool_pct(record.total_objects) {
                        let color = if pct >= CLIENT_XID_CRITICAL_PCT {
                            pal.orphaned
                        } else if pct >= CLIENT_XID_WARNING_PCT {
                            pal.growing
                        } else {
                            pal.ok
                        };
                        draw_kpi_chip(
                            ui,
                            pal,
                            "XID Pool",
                            &format!(
                                "{pct:.2}% ({} / {})",
                                format_number_spaced(record.total_objects),
                                format_number_spaced(xid.max_xids_per_client)
                            ),
                            color,
                        );
                    }
                }
            });

            ui.add_space(6.0);

            // Resource Breakdown card using unified `table.rs` engine (100% width, sticky header).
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

                    let bd_avail_w = ui.available_width().max(0.0);
                    let bd_widths =
                        solve_column_widths(bd_avail_w, BREAKDOWN_COLUMNS, BREAKDOWN_TABLE_PARAMS);
                    let bd_used_w = bd_widths.iter().sum::<f32>()
                        + BREAKDOWN_TABLE_PARAMS.total_overhead(BREAKDOWN_COLUMNS.len());
                    vm.layout_diag.last_table_label = "ResourceBreakdown";
                    vm.layout_diag.last_table_avail_pt = bd_avail_w;
                    vm.layout_diag.last_table_used_pt = bd_used_w;

                    let bd_hdr_style = RowStyle {
                        fill: pal.bg_card_alt,
                        hover_fill: None,
                        stroke: Stroke::new(1.0_f32, pal.border),
                        corner_radius: CornerRadius::same(4),
                        v_margin: 3,
                        min_height: 20.0,
                    };
                    draw_table_header(
                        ui,
                        bd_avail_w,
                        &bd_widths,
                        BREAKDOWN_COLUMNS,
                        BREAKDOWN_TABLE_PARAMS,
                        bd_hdr_style,
                        |ui, col_idx, _spec| {
                            let label = match col_idx {
                                0 => "Plot",
                                1 => "Resource",
                                2 => "Count",
                                3 => "Bytes",
                                4 => "Δ 1s",
                                5 => "Δ Sess",
                                6 => "% Obj",
                                _ => "",
                            };
                            ui.label(RichText::new(label).strong().small());
                        },
                    );

                    ScrollArea::vertical()
                        .id_salt("breakdown_scroll")
                        .max_height(150.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for (row_idx, entry) in record.resources.iter().enumerate() {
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
                                let zebra = if row_idx % 2 == 0 {
                                    Color32::TRANSPARENT
                                } else {
                                    pal.bg_card_alt.gamma_multiply(0.45)
                                };
                                let row_style = RowStyle::flat(zebra, 2);

                                draw_table_row(
                                    ui,
                                    bd_avail_w,
                                    &bd_widths,
                                    BREAKDOWN_COLUMNS,
                                    BREAKDOWN_TABLE_PARAMS,
                                    row_style,
                                    |ui, col_idx, _spec| match col_idx {
                                        0 => {
                                            if ui
                                                .add(egui::Checkbox::without_text(&mut plotted))
                                                .changed()
                                            {
                                                vm.toggle_series(key);
                                            }
                                        }
                                        1 => {
                                            ui.add(egui::Label::new(label).wrap());
                                        }
                                        2 => {
                                            ui.label(
                                                RichText::new(entry.count.to_string())
                                                    .monospace()
                                                    .small(),
                                            );
                                        }
                                        3 => {
                                            ui.label(
                                                RichText::new(&bytes_str).monospace().small(),
                                            );
                                        }
                                        4 => {
                                            ui.label(
                                                RichText::new(format!("{delta_1s:+}"))
                                                    .monospace()
                                                    .small()
                                                    .color(delta_color(delta_1s, pal)),
                                            );
                                        }
                                        5 => {
                                            ui.label(
                                                RichText::new(format!("{delta_sess:+}"))
                                                    .monospace()
                                                    .small()
                                                    .color(delta_color(delta_sess, pal)),
                                            );
                                        }
                                        6 => {
                                            ui.label(
                                                RichText::new(format!("{pct:.1}%"))
                                                    .monospace()
                                                    .small(),
                                            );
                                        }
                                        _ => {}
                                    },
                                );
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

            ui.add_space(8.0);

            // Dedicated History card: guaranteed 20 visible rows with placeholders + virtualized 10k scroll.
            let visible_indices = state.history.visible_indices(vm.hide_unchanged);
            let total_len = state.history.len();
            let visible_len = visible_indices.len();
            let hidden_count = total_len.saturating_sub(visible_len);
            let stats = state.history.unchanged_stats();
            let purged_total = state.history.purged_unchanged_count();
            let display_rows = history_display_row_count(visible_len);
            let placeholder_count = history_placeholder_count(visible_len);
            let hist_row_height = 21.0_f32;
            let hist_viewport_h = history_viewport_height(hist_row_height);

            let history_card_resp = Frame::new()
                .fill(pal.bg_card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let heading = match vm.lang {
                            Language::Ru => {
                                if vm.hide_unchanged {
                                    format!(
                                        "История (показано {visible_len} / {total_len}, скрыто {hidden_count})"
                                    )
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

                        if visible_len < MIN_VISIBLE_HISTORY_ROWS {
                            let slots_lbl = match vm.lang {
                                Language::Ru => {
                                    format!("{visible_len} / {MIN_VISIBLE_HISTORY_ROWS} слотов")
                                }
                                Language::En => {
                                    format!("{visible_len} / {MIN_VISIBLE_HISTORY_ROWS} slots")
                                }
                            };
                            ui.label(
                                RichText::new(slots_lbl)
                                    .small()
                                    .monospace()
                                    .color(pal.text_muted),
                            );
                        }

                        if purged_total > 0 {
                            let badge = match vm.lang {
                                Language::Ru => format!("Удалено: {purged_total}"),
                                Language::En => format!("Purged: {purged_total}"),
                            };
                            ui.colored_label(
                                pal.paused_badge,
                                RichText::new(badge).small().monospace(),
                            );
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
                            Language::Ru => {
                                format!("Удалить без изменений ({})", stats.purgeable_count)
                            }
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

                        let latest_seq = state.history.latest().map_or(0, |r| r.sequence_no);
                        let top_lbl = match vm.lang {
                            Language::Ru => format!("↑ К последнему (#{latest_seq})"),
                            Language::En => format!("↑ Jump to Latest (#{latest_seq})"),
                        };
                        if ui
                            .small_button(top_lbl)
                            .on_hover_text(match vm.lang {
                                Language::Ru => "Вернуться к новейшей записи вверху истории",
                                Language::En => "Scroll history table back to the newest record",
                            })
                            .clicked()
                        {
                            vm.history_scroll_to_top_requested = true;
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
                        ui.add_space(4.0);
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
                    }

                    if vm.show_process_drawer {
                        ui.add_space(4.0);
                        draw_process_debug_drawer(
                            ui,
                            state,
                            log_buffer,
                            pal,
                            visible_len,
                            placeholder_count,
                            hist_viewport_h,
                        );
                    }

                    ui.add_space(4.0);

                    let hist_avail_w = ui.available_width().max(0.0);
                    let hist_widths =
                        solve_column_widths(hist_avail_w, HISTORY_COLUMNS, HISTORY_TABLE_PARAMS);
                    let hist_used_w = hist_widths.iter().sum::<f32>()
                        + HISTORY_TABLE_PARAMS.total_overhead(HISTORY_COLUMNS.len());
                    vm.layout_diag.last_table_label = "History";
                    vm.layout_diag.last_table_avail_pt = hist_avail_w;
                    vm.layout_diag.last_table_used_pt = hist_used_w;

                    let hist_hdr_style = RowStyle {
                        fill: pal.bg_card_alt,
                        hover_fill: None,
                        stroke: Stroke::new(1.0_f32, pal.border),
                        corner_radius: CornerRadius::same(4),
                        v_margin: 3,
                        min_height: 20.0,
                    };
                    draw_table_header(
                        ui,
                        hist_avail_w,
                        &hist_widths,
                        HISTORY_COLUMNS,
                        HISTORY_TABLE_PARAMS,
                        hist_hdr_style,
                        |ui, col_idx, _spec| {
                            let label = match (vm.lang, col_idx) {
                                (_, 0) => "#",
                                (Language::Ru, 1) => "Время",
                                (Language::En, 1) => "Timestamp",
                                (Language::Ru, 2) => "Статус",
                                (Language::En, 2) => "Status",
                                (Language::Ru, 3) => "Объекты",
                                (Language::En, 3) => "Objects",
                                (Language::Ru, 4) => "Δ Об",
                                (Language::En, 4) => "Δ Obj",
                                (Language::Ru, 5) => "Память",
                                (Language::En, 5) => "Memory",
                                (Language::Ru, 6) => "События",
                                (Language::En, 6) => "Events",
                                _ => "",
                            };
                            ui.label(RichText::new(label).strong().small());
                        },
                    );

                    let hover_tint = match vm.theme {
                        ThemeMode::Dark => Color32::from_white_alpha(14),
                        ThemeMode::Light => Color32::from_black_alpha(10),
                    };
                    let placeholder_hint = match (vm.lang, vm.hide_unchanged, watch_state) {
                        (Language::Ru, true, _) => "Скрыто фильтром без изменений",
                        (Language::En, true, _) => "Filtered by unchanged toggle",
                        (Language::Ru, false, WatchState::Active) => {
                            "Ожидание следующего тика (1с)…"
                        }
                        (Language::En, false, WatchState::Active) => {
                            "Waiting for next 1s sample…"
                        }
                        (Language::Ru, false, WatchState::PausedByUser) => "Мониторинг на паузе",
                        (Language::En, false, WatchState::PausedByUser) => "Watch paused",
                        (Language::Ru, false, WatchState::PausedDisconnected { .. }) => {
                            "Соединение разорвано"
                        }
                        (Language::En, false, WatchState::PausedDisconnected { .. }) => {
                            "Disconnected"
                        }
                    };

                    let mut hist_scroll = ScrollArea::vertical()
                        .id_salt("history_10k_scroll")
                        .min_scrolled_height(hist_viewport_h)
                        .max_height(hist_viewport_h)
                        .auto_shrink([false, false]);
                    if vm.history_scroll_to_top_requested {
                        hist_scroll = hist_scroll.vertical_scroll_offset(0.0);
                        vm.history_scroll_to_top_requested = false;
                    }

                    hist_scroll.show_rows(ui, hist_row_height, display_rows, |ui, range| {
                        for vis_idx in range {
                            if vis_idx >= visible_len {
                                // Non-interactive placeholder slot keeping the 20-row window stable.
                                let bg = if vis_idx % 2 == 0 {
                                    Color32::TRANSPARENT
                                } else {
                                    pal.bg_card_alt.gamma_multiply(0.32)
                                };
                                let p_style = RowStyle {
                                    fill: bg,
                                    hover_fill: None,
                                    stroke: Stroke::NONE,
                                    corner_radius: CornerRadius::ZERO,
                                    v_margin: 1,
                                    min_height: hist_row_height,
                                };
                                let muted = pal.text_muted.gamma_multiply(0.55);
                                let _ = draw_table_row_fixed_height(
                                    ui,
                                    hist_avail_w,
                                    &hist_widths,
                                    HISTORY_COLUMNS,
                                    HISTORY_TABLE_PARAMS,
                                    p_style,
                                    |ui, col_idx, _spec| match col_idx {
                                        0 => {
                                            ui.label(RichText::new("·").monospace().small().color(muted));
                                        }
                                        6 if vis_idx == visible_len => {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(placeholder_hint)
                                                        .small()
                                                        .italics()
                                                        .color(pal.text_muted),
                                                )
                                                .truncate(),
                                            );
                                        }
                                        _ => {
                                            ui.label(RichText::new("—").monospace().small().color(muted));
                                        }
                                    },
                                );
                                continue;
                            }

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
                                pal.bg_card_alt.gamma_multiply(0.45)
                            };
                            let r_style = RowStyle {
                                fill: bg,
                                hover_fill: Some(hover_tint),
                                stroke: Stroke::NONE,
                                corner_radius: CornerRadius::ZERO,
                                v_margin: 1,
                                min_height: hist_row_height,
                            };

                            let resp = draw_table_row_fixed_height(
                                ui,
                                hist_avail_w,
                                &hist_widths,
                                HISTORY_COLUMNS,
                                HISTORY_TABLE_PARAMS,
                                r_style,
                                |ui, col_idx, _spec| match col_idx {
                                    0 => {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(rec.sequence_no.to_string())
                                                    .monospace()
                                                    .small(),
                                            )
                                            .truncate(),
                                        );
                                    }
                                    1 => {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&ts_label).monospace().small(),
                                            )
                                            .truncate(),
                                        );
                                    }
                                    2 => {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(rec.process_status.as_str()).small(),
                                            )
                                            .truncate(),
                                        );
                                    }
                                    3 => {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(rec.total_objects.to_string())
                                                    .monospace()
                                                    .small(),
                                            )
                                            .truncate(),
                                        );
                                    }
                                    4 => {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!(
                                                    "{:+}",
                                                    rec.delta_total_objects
                                                ))
                                                .monospace()
                                                .small()
                                                .color(delta_color(rec.delta_total_objects, pal)),
                                            )
                                            .truncate(),
                                        );
                                    }
                                    5 => {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format_bytes_compact(
                                                    rec.total_estimated_bytes,
                                                ))
                                                .monospace()
                                                .small(),
                                            )
                                            .truncate(),
                                        );
                                    }
                                    6 => {
                                        let lbl = ui.add(
                                            egui::Label::new(
                                                RichText::new(&events_text)
                                                    .small()
                                                    .color(pal.text_muted),
                                            )
                                            .truncate(),
                                        );
                                        if events_text != "—" {
                                            lbl.on_hover_text(&events_text);
                                        }
                                    }
                                    _ => {}
                                },
                            )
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
                });

            if vm.scroll_to_history_requested {
                history_card_resp.response.scroll_to_me(Some(egui::Align::TOP));
                vm.scroll_to_history_requested = false;
            }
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
    let lang = vm.lang;

    // 1. Top action bar (strictly manual refresh, search, expand/collapse, copy, export .txt).
    ui.horizontal_wrapped(|ui| {
        let refresh_lbl = match lang {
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
            let collected_txt = match lang {
                Language::Ru => format!(
                    "{} UTC  (собрано за {} мс)",
                    profile.collected_at, profile.total_duration_ms
                ),
                Language::En => format!(
                    "{} UTC  (collected in {} ms)",
                    profile.collected_at, profile.total_duration_ms
                ),
            };
            ui.label(RichText::new(collected_txt).monospace().color(pal.accent));
        }

        ui.separator();

        let search_hint = match lang {
            Language::Ru => "Поиск по категориям, значениям и путям…",
            Language::En => "Search categories, values, and paths…",
        };
        ui.add(
            egui::TextEdit::singleline(&mut vm.sys_display.search_query)
                .desired_width(250.0)
                .hint_text(search_hint),
        );
        if vm.sys_display.has_active_filters() {
            let clear_lbl = match lang {
                Language::Ru => "Сбросить",
                Language::En => "Clear",
            };
            if ui.small_button(clear_lbl).clicked() {
                vm.sys_display.clear_filters();
            }
        }

        ui.separator();

        let expand_lbl = match lang {
            Language::Ru => "Развернуть все",
            Language::En => "Expand all",
        };
        if ui.small_button(expand_lbl).clicked() {
            vm.sys_display.expand_all();
        }
        let collapse_lbl = match lang {
            Language::Ru => "Свернуть все",
            Language::En => "Collapse all",
        };
        if ui.small_button(collapse_lbl).clicked() {
            vm.sys_display.collapse_all();
        }

        if let Some(ref profile) = vm.system_profile {
            let copy_lbl = match lang {
                Language::Ru => "Копировать сводку",
                Language::En => "Copy Summary",
            };
            if ui.small_button(copy_lbl).clicked() {
                actions.copy_text = Some(profile.format_human(lang, vm.show_debug_drawer));
            }
            let export_lbl = match lang {
                Language::Ru => "Экспорт .txt",
                Language::En => "Export .txt",
            };
            if ui.small_button(export_lbl).clicked() {
                actions
                    .commands
                    .push(WorkerCommand::ExportSystemProfileTxt {
                        profile: Box::new(profile.clone()),
                        include_debug: vm.show_debug_drawer,
                        path: None,
                    });
            }
        }
    });

    ui.add_space(6.0);

    let Some(profile) = vm.system_profile.clone() else {
        let collecting_txt = match lang {
            Language::Ru => "Сбор профиля системы и дисплея…",
            Language::En => "Collecting System & Display profile…",
        };
        ui.label(RichText::new(collecting_txt).color(pal.text_muted));
        return;
    };

    let mut toggle_debug_drawer = false;

    ScrollArea::vertical()
        .id_salt("sys_display_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 2. Display Pipeline Hero Card.
            draw_pipeline_hero_card(ui, &profile, lang, pal);
            ui.add_space(10.0);

            // 3. Collapsible categorized sections with inline source-filter badges.
            for cat in InfoCategory::ALL {
                let source_count = profile.sources_by_category(cat).len();
                let is_expanded = vm.sys_display.is_expanded(cat);
                let is_filtered = vm.sys_display.category_filter == Some(cat);
                let cat_badge = category_summary_badge(&profile, cat, lang);

                Frame::new()
                    .fill(pal.bg_card)
                    .stroke(Stroke::new(
                        1.0_f32,
                        if is_filtered { pal.accent } else { pal.border },
                    ))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        let cat_split_id = format!("sys_cat_header_{cat:?}");
                        let mut toggle_cat = false;
                        let mut filter_cat = false;
                        draw_split_bar(
                            ui,
                            &cat_split_id,
                            10.0,
                            |ui| {
                                let arrow = if is_expanded { "▼" } else { "▶" };
                                if ui
                                    .button(
                                        RichText::new(format!("{arrow}  {}", cat.title(lang)))
                                            .strong()
                                            .size(14.0),
                                    )
                                    .clicked()
                                {
                                    toggle_cat = true;
                                }

                                if !cat_badge.is_empty() {
                                    ui.label(
                                        RichText::new(&cat_badge).small().color(pal.text_muted),
                                    );
                                }
                            },
                            |ui| {
                                let src_lbl = match lang {
                                    Language::Ru => format!("Источники: {source_count}"),
                                    Language::En => format!("Sources: {source_count}"),
                                };
                                let hover = match lang {
                                    Language::Ru => {
                                        "Фильтровать нижний реестр источников по этой категории"
                                    }
                                    Language::En => {
                                        "Filter the Data Sources table below by this category"
                                    }
                                };
                                if ui
                                    .selectable_label(is_filtered, RichText::new(src_lbl).small())
                                    .on_hover_text(hover)
                                    .clicked()
                                {
                                    filter_cat = true;
                                }
                            },
                        );
                        if toggle_cat {
                            vm.sys_display.toggle_category(cat);
                        }
                        if filter_cat {
                            vm.sys_display.toggle_category_source_filter(cat);
                        }

                        if is_expanded {
                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(6.0);
                            draw_category_body(
                                ui,
                                &profile,
                                cat,
                                &vm.sys_display,
                                lang,
                                pal,
                                actions,
                            );
                        }
                    });
                ui.add_space(6.0);
            }

            ui.add_space(4.0);

            // 4. Interactive Data Sources & Provenance Explorer.
            draw_data_sources_section(ui, &profile, &mut vm.sys_display, lang, pal, actions);

            ui.add_space(8.0);

            // 5. Compact Debug & Diagnostics section.
            draw_system_debug_diagnostics(
                ui,
                &profile,
                lang,
                pal,
                actions,
                &mut toggle_debug_drawer,
            );
        });

    if toggle_debug_drawer {
        vm.show_debug_drawer = !vm.show_debug_drawer;
    }
}

fn draw_pipeline_hero_card(
    ui: &mut Ui,
    profile: &SystemDisplayProfile,
    lang: Language,
    pal: Palette,
) {
    let title = match lang {
        Language::Ru => "Как работает вывод на экран на этой машине",
        Language::En => "How Display Output Works on This Machine",
    };

    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.accent))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(title).strong().size(15.0));
                ui.separator();
                ui.label(
                    RichText::new(profile.pipeline.primary_method.badge(lang))
                        .strong()
                        .size(14.0)
                        .color(pal.accent),
                );
                let mon_cnt = profile.connected_monitor_count();
                let mon_lbl = match lang {
                    Language::Ru => format!("Мониторов: {mon_cnt}"),
                    Language::En => format!("Monitors: {mon_cnt}"),
                };
                ui.label(RichText::new(mon_lbl).small().color(if mon_cnt > 0 {
                    pal.ok
                } else {
                    pal.text_muted
                }));
            });
            ui.label(RichText::new(profile.pipeline.headline(lang)).color(pal.text_primary));
            ui.add_space(8.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.spacing_mut().item_spacing.y = 6.0;
                for (i, stage) in profile.pipeline.stages.iter().enumerate() {
                    if i > 0 {
                        ui.label(RichText::new("→").strong().color(pal.accent));
                    }
                    Frame::new()
                        .fill(pal.bg_card_alt)
                        .stroke(Stroke::new(1.0_f32, pal.border))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_max_width((ui.available_width() - 4.0).clamp(120.0, 210.0));
                            ui.vertical(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(stage.stage_name(lang))
                                            .small()
                                            .strong()
                                            .color(pal.accent),
                                    )
                                    .wrap(),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&stage.value)
                                            .monospace()
                                            .strong()
                                            .color(pal.text_primary),
                                    )
                                    .wrap(),
                                );
                                let expl = stage.explanation(lang);
                                if !expl.is_empty() {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(expl).small().color(pal.text_muted),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                        });
                }
            });
        });
}

fn category_summary_badge(
    profile: &SystemDisplayProfile,
    cat: InfoCategory,
    lang: Language,
) -> String {
    match cat {
        InfoCategory::OsPlatform => profile.os.arch.to_owned(),
        InfoCategory::SecurityAndSession => {
            if let Some(ref remote) = profile.security.remote_session_kind {
                remote.clone()
            } else if profile.security.parsec_detected {
                "PARSEC".to_owned()
            } else {
                String::new()
            }
        }
        InfoCategory::DisplayServerAndStack => {
            let procs = profile.display_stack.processes.len();
            let socks = profile.display_stack.sockets.len();
            match lang {
                Language::Ru => format!("процессов: {procs} · сокетов: {socks}"),
                Language::En => format!("processes: {procs} · sockets: {socks}"),
            }
        }
        InfoCategory::GraphicsAndMonitors => {
            let gpus = profile.graphics.gpus.len();
            let mons = profile.connected_monitor_count();
            match lang {
                Language::Ru => format!("GPU: {gpus} · мониторов: {mons}"),
                Language::En => format!("GPUs: {gpus} · monitors: {mons}"),
            }
        }
        InfoCategory::FontsAndLibraries => {
            let fonts = profile.graphics.cyrillic_font_matches.len();
            let libs_found = profile
                .graphics
                .gui_libraries
                .iter()
                .filter(|l| l.found_path.is_some())
                .count();
            let libs_total = profile.graphics.gui_libraries.len();
            match lang {
                Language::Ru => {
                    format!("кириллица: {fonts} · библиотек: {libs_found}/{libs_total}")
                }
                Language::En => format!("cyrillic: {fonts} · libs: {libs_found}/{libs_total}"),
            }
        }
    }
}

fn draw_category_body(
    ui: &mut Ui,
    profile: &SystemDisplayProfile,
    cat: InfoCategory,
    sys_ui: &SystemDisplayUiState,
    lang: Language,
    pal: Palette,
    actions: &mut ViewActions,
) {
    match cat {
        InfoCategory::OsPlatform => {
            let os = &profile.os;
            let uptime_str = os.uptime_seconds.map(format_uptime_compact);
            let rows: Vec<(&str, Option<&str>)> = match lang {
                Language::Ru => vec![
                    ("Дистрибутив", os.distro_pretty_name.as_deref()),
                    ("ID / версия", os.distro_version.as_deref()),
                    ("Astra версия", os.astra_version.as_deref()),
                    ("Ядро (release)", os.kernel_release.as_deref()),
                    ("Ядро (version)", os.kernel_version.as_deref()),
                    ("Архитектура", Some(os.arch)),
                    ("glibc", os.glibc_version.as_deref()),
                    ("Init (PID 1)", os.init_process.as_deref()),
                    ("Hostname", os.hostname.as_deref()),
                    ("Uptime", uptime_str.as_deref()),
                    ("Виртуализация", os.virtualization_hint.as_deref()),
                    ("Контейнер", os.container_runtime.as_deref()),
                ],
                Language::En => vec![
                    ("Distribution", os.distro_pretty_name.as_deref()),
                    ("Version", os.distro_version.as_deref()),
                    ("Astra Version", os.astra_version.as_deref()),
                    ("Kernel Release", os.kernel_release.as_deref()),
                    ("Kernel Version", os.kernel_version.as_deref()),
                    ("Architecture", Some(os.arch)),
                    ("glibc", os.glibc_version.as_deref()),
                    ("Init (PID 1)", os.init_process.as_deref()),
                    ("Hostname", os.hostname.as_deref()),
                    ("Uptime", uptime_str.as_deref()),
                    ("Virtualization", os.virtualization_hint.as_deref()),
                    ("Container", os.container_runtime.as_deref()),
                ],
            };
            draw_kv_grid(ui, "os_kv", &rows, sys_ui, pal, actions);
        }
        InfoCategory::SecurityAndSession => {
            let sec = &profile.security;
            let uid_gid = match (sec.uid, sec.gid) {
                (Some(u), Some(g)) => Some(format!("{u} / {g}")),
                (Some(u), None) => Some(u.to_string()),
                _ => None,
            };
            let parsec_txt = if sec.parsec_detected {
                sec.parsec_attr.as_deref().unwrap_or("detected")
            } else {
                "not detected"
            };
            let digsig_txt = if sec.astra_digsig_dir_present {
                "present"
            } else {
                "absent"
            };
            let apparmor_txt = sec
                .apparmor_enabled
                .map(|e| if e { "enabled" } else { "disabled" });
            let rows: Vec<(&str, Option<&str>)> = match lang {
                Language::Ru => vec![
                    ("UID / GID", uid_gid.as_deref()),
                    ("Пользователь", sec.username.as_deref()),
                    ("HOME", sec.home_dir.as_deref()),
                    ("XDG_RUNTIME_DIR", sec.xdg_runtime_dir.as_deref()),
                    ("/proc hidepid", sec.proc_hidepid.as_deref()),
                    ("Astra PARSEC", Some(parsec_txt)),
                    ("Astra ЗПС (digsig)", Some(digsig_txt)),
                    ("AppArmor", apparmor_txt),
                    ("AppArmor профиль", sec.apparmor_profile.as_deref()),
                    ("SELinux", sec.selinux_mode.as_deref()),
                    ("Удалённая сессия", sec.remote_session_kind.as_deref()),
                    ("TERM", sec.term.as_deref()),
                ],
                Language::En => vec![
                    ("UID / GID", uid_gid.as_deref()),
                    ("Username", sec.username.as_deref()),
                    ("HOME", sec.home_dir.as_deref()),
                    ("XDG_RUNTIME_DIR", sec.xdg_runtime_dir.as_deref()),
                    ("/proc hidepid", sec.proc_hidepid.as_deref()),
                    ("Astra PARSEC", Some(parsec_txt)),
                    ("Astra digsig (ЗПС)", Some(digsig_txt)),
                    ("AppArmor", apparmor_txt),
                    ("AppArmor Profile", sec.apparmor_profile.as_deref()),
                    ("SELinux", sec.selinux_mode.as_deref()),
                    ("Remote Session", sec.remote_session_kind.as_deref()),
                    ("TERM", sec.term.as_deref()),
                ],
            };
            draw_kv_grid(ui, "sec_kv", &rows, sys_ui, pal, actions);
        }
        InfoCategory::DisplayServerAndStack => {
            let ds = &profile.display_stack;
            let mut env_rows: Vec<(String, Option<&str>)> = vec![
                ("XDG_SESSION_TYPE".to_owned(), ds.session_type.as_deref()),
                (
                    "XDG_CURRENT_DESKTOP".to_owned(),
                    ds.current_desktop.as_deref(),
                ),
                ("DESKTOP_SESSION".to_owned(), ds.desktop_session.as_deref()),
                ("DISPLAY".to_owned(), ds.display_env.as_deref()),
                (
                    "WAYLAND_DISPLAY".to_owned(),
                    ds.wayland_display_env.as_deref(),
                ),
                ("XAUTHORITY".to_owned(), ds.xauthority_env.as_deref()),
                ("XDG_SEAT".to_owned(), ds.seat.as_deref()),
                ("XDG_VTNR".to_owned(), ds.vtnr.as_deref()),
            ];
            for (k, v) in &ds.toolkit_hints {
                env_rows.push((k.clone(), Some(v.as_str())));
            }
            let env_refs: Vec<(&str, Option<&str>)> =
                env_rows.iter().map(|(k, v)| (k.as_str(), *v)).collect();
            draw_kv_grid(ui, "ds_env_kv", &env_refs, sys_ui, pal, actions);

            ui.add_space(6.0);
            let proc_hdr = match lang {
                Language::Ru => format!("Процессы графического стека ({})", ds.processes.len()),
                Language::En => format!("Graphics-Stack Processes ({})", ds.processes.len()),
            };
            ui.label(RichText::new(proc_hdr).strong());
            if ds.processes.is_empty() {
                ui.label(RichText::new("—").small().color(pal.text_muted));
            } else {
                let mut row_idx = 0usize;
                for p in &ds.processes {
                    if !sys_ui.matches_text(&p.comm)
                        && !sys_ui.matches_text(&p.cmdline)
                        && !sys_ui.matches_text(p.role.label(lang))
                    {
                        continue;
                    }
                    let bg = if row_idx % 2 == 0 {
                        Color32::TRANSPARENT
                    } else {
                        pal.bg_card_alt.gamma_multiply(0.55)
                    };
                    row_idx += 1;
                    Frame::new()
                        .fill(bg)
                        .inner_margin(egui::Margin::symmetric(6, 3))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("PID {}", p.pid)).monospace().small(),
                                );
                                ui.label(
                                    RichText::new(p.role.label(lang)).small().color(pal.accent),
                                );
                                ui.label(RichText::new(&p.comm).monospace().small().strong());
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&p.cmdline)
                                        .monospace()
                                        .small()
                                        .color(pal.text_muted),
                                )
                                .wrap(),
                            );
                        });
                }
            }

            ui.add_space(6.0);
            let sock_hdr = match lang {
                Language::Ru => format!("Сокеты дисплейных серверов ({})", ds.sockets.len()),
                Language::En => format!("Display Server Sockets ({})", ds.sockets.len()),
            };
            ui.label(RichText::new(sock_hdr).strong());
            if ds.sockets.is_empty() {
                ui.label(RichText::new("—").small().color(pal.text_muted));
            } else {
                let mut row_idx = 0usize;
                for s in &ds.sockets {
                    if !sys_ui.matches_text(&s.path) && !sys_ui.matches_text(s.kind.label()) {
                        continue;
                    }
                    let bg = if row_idx % 2 == 0 {
                        Color32::TRANSPARENT
                    } else {
                        pal.bg_card_alt.gamma_multiply(0.55)
                    };
                    row_idx += 1;
                    Frame::new()
                        .fill(bg)
                        .inner_margin(egui::Margin::symmetric(6, 3))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(s.kind.label()).small().strong());
                                let (acc_txt, acc_col) = if s.accessible {
                                    ("OK", pal.ok)
                                } else {
                                    ("DENIED", pal.orphaned)
                                };
                                ui.label(RichText::new(acc_txt).small().strong().color(acc_col));
                                if ui.small_button("Copy").clicked() {
                                    actions.copy_text = Some(s.path.clone());
                                }
                            });
                            ui.add(
                                egui::Label::new(RichText::new(&s.path).monospace().small()).wrap(),
                            );
                        });
                }
            }

            ui.add_space(6.0);
            let auth_hdr = match lang {
                Language::Ru => format!(
                    "Файлы XAUTHORITY ({} — содержимое куки скрыто)",
                    ds.auth_candidates.len()
                ),
                Language::En => format!(
                    "XAUTHORITY Candidates ({} — cookie contents masked)",
                    ds.auth_candidates.len()
                ),
            };
            ui.label(RichText::new(auth_hdr).strong());
            if ds.auth_candidates.is_empty() {
                ui.label(RichText::new("—").small().color(pal.text_muted));
            } else {
                let mut row_idx = 0usize;
                for a in &ds.auth_candidates {
                    if !sys_ui.matches_text(&a.path) {
                        continue;
                    }
                    let bg = if row_idx % 2 == 0 {
                        Color32::TRANSPARENT
                    } else {
                        pal.bg_card_alt.gamma_multiply(0.55)
                    };
                    row_idx += 1;
                    Frame::new()
                        .fill(bg)
                        .inner_margin(egui::Margin::symmetric(6, 3))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(a.status.label(lang))
                                        .small()
                                        .strong()
                                        .color(source_status_color(a.status, pal)),
                                );
                                let sz = a
                                    .size_bytes
                                    .map_or_else(|| "—".to_owned(), format_bytes_compact);
                                ui.label(
                                    RichText::new(sz).monospace().small().color(pal.text_muted),
                                );
                                if ui.small_button("Copy").clicked() {
                                    actions.copy_text = Some(a.path.clone());
                                }
                            });
                            ui.add(
                                egui::Label::new(RichText::new(&a.path).monospace().small()).wrap(),
                            );
                        });
                }
            }
        }
        InfoCategory::GraphicsAndMonitors => {
            let g = &profile.graphics;

            let gpu_hdr = match lang {
                Language::Ru => format!("GPU-адаптеры ({})", g.gpus.len()),
                Language::En => format!("GPU Adapters ({})", g.gpus.len()),
            };
            ui.label(RichText::new(gpu_hdr).strong());
            if g.gpus.is_empty() {
                ui.label(RichText::new("—").small().color(pal.text_muted));
            } else {
                ui.horizontal_wrapped(|ui| {
                    for gpu in &g.gpus {
                        Frame::new()
                            .fill(pal.bg_card_alt)
                            .stroke(Stroke::new(1.0_f32, pal.border))
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(egui::Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(&gpu.card_name)
                                            .monospace()
                                            .strong()
                                            .color(pal.accent),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "driver: {}",
                                            gpu.driver.as_deref().unwrap_or("—")
                                        ))
                                        .monospace()
                                        .small(),
                                    );
                                    if let Some(ref pci) = gpu.pci_id {
                                        ui.label(
                                            RichText::new(format!("PCI: {pci}"))
                                                .monospace()
                                                .small(),
                                        );
                                    }
                                    if gpu.vendor_id.is_some() || gpu.device_id.is_some() {
                                        ui.label(
                                            RichText::new(format!(
                                                "{}:{}",
                                                gpu.vendor_id.as_deref().unwrap_or("?"),
                                                gpu.device_id.as_deref().unwrap_or("?")
                                            ))
                                            .monospace()
                                            .small()
                                            .color(pal.text_muted),
                                        );
                                    }
                                });
                            });
                    }
                });
            }

            ui.add_space(6.0);
            let mon_hdr = match lang {
                Language::Ru => format!("Коннекторы и мониторы ({})", g.connectors.len()),
                Language::En => format!("Connectors & Monitors ({})", g.connectors.len()),
            };
            ui.label(RichText::new(mon_hdr).strong());
            if g.connectors.is_empty() {
                let no_mon = match lang {
                    Language::Ru => "Мониторы / DRM-коннекторы не обнаружены (0)",
                    Language::En => "No monitors / DRM connectors detected (0)",
                };
                ui.label(RichText::new(no_mon).small().color(pal.text_muted));
            } else {
                let mut row_idx = 0usize;
                for c in &g.connectors {
                    let alias = c.randr_alias();
                    if !sys_ui.matches_text(&c.name)
                        && !sys_ui.matches_text(&alias)
                        && !sys_ui.matches_text(&c.status)
                    {
                        continue;
                    }
                    let bg = if row_idx % 2 == 0 {
                        Color32::TRANSPARENT
                    } else {
                        pal.bg_card_alt.gamma_multiply(0.55)
                    };
                    row_idx += 1;
                    let connected = c.status.eq_ignore_ascii_case("connected");
                    let edid = c
                        .edid_bytes
                        .map_or_else(|| "—".to_owned(), |b| format!("{b} B"));
                    Frame::new()
                        .fill(bg)
                        .inner_margin(egui::Margin::symmetric(6, 3))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(&c.name).monospace().small().strong());
                                ui.label(
                                    RichText::new(format!("({alias})"))
                                        .monospace()
                                        .small()
                                        .color(pal.text_muted),
                                );
                                ui.label(
                                    RichText::new(&c.status)
                                        .small()
                                        .strong()
                                        .color(if connected { pal.ok } else { pal.text_muted }),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "Enabled: {}",
                                        c.enabled.as_deref().unwrap_or("—")
                                    ))
                                    .small(),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "DPMS: {}",
                                        c.dpms.as_deref().unwrap_or("—")
                                    ))
                                    .small(),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "Mode: {}",
                                        c.preferred_mode.as_deref().unwrap_or("—")
                                    ))
                                    .monospace()
                                    .small(),
                                );
                                ui.label(
                                    RichText::new(format!("EDID: {edid}"))
                                        .monospace()
                                        .small()
                                        .color(pal.text_muted),
                                );
                            });
                        });
                }
            }

            ui.add_space(6.0);
            let dri_hdr = match lang {
                Language::Ru => format!("Устройства /dev/dri ({})", g.dri_nodes.len()),
                Language::En => format!("/dev/dri Nodes ({})", g.dri_nodes.len()),
            };
            ui.label(RichText::new(dri_hdr).strong());
            if g.dri_nodes.is_empty() {
                ui.label(RichText::new("—").small().color(pal.text_muted));
            } else {
                ui.horizontal_wrapped(|ui| {
                    for (node, ok) in &g.dri_nodes {
                        let col = if *ok { pal.ok } else { pal.orphaned };
                        ui.label(RichText::new(node).monospace().small().color(col));
                    }
                });
            }

            if !g.framebuffers.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new(format!("Framebuffer ({})", g.framebuffers.len())).strong());
                for (row_idx, fb) in g.framebuffers.iter().enumerate() {
                    let bg = if row_idx % 2 == 0 {
                        Color32::TRANSPARENT
                    } else {
                        pal.bg_card_alt.gamma_multiply(0.55)
                    };
                    Frame::new()
                        .fill(bg)
                        .inner_margin(egui::Margin::symmetric(6, 3))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(&fb.name).monospace().small().strong());
                                ui.label(
                                    RichText::new(format!(
                                        "driver: {}",
                                        fb.driver_name.as_deref().unwrap_or("—")
                                    ))
                                    .small(),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "size: {}",
                                        fb.virtual_size.as_deref().unwrap_or("—")
                                    ))
                                    .monospace()
                                    .small(),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "bpp: {}",
                                        fb.bits_per_pixel.as_deref().unwrap_or("—")
                                    ))
                                    .monospace()
                                    .small(),
                                );
                            });
                        });
                }
            }
        }
        InfoCategory::FontsAndLibraries => {
            let g = &profile.graphics;
            let fonts_hdr = match lang {
                Language::Ru => format!(
                    "Кириллические шрифты ({}) · каталогов: {}",
                    g.cyrillic_font_matches.len(),
                    g.font_dirs.len()
                ),
                Language::En => format!(
                    "Cyrillic Fonts ({}) · dirs: {}",
                    g.cyrillic_font_matches.len(),
                    g.font_dirs.len()
                ),
            };
            ui.label(RichText::new(fonts_hdr).strong());
            if !g.cyrillic_font_matches.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for f in g.cyrillic_font_matches.iter().take(8) {
                        ui.label(RichText::new(f).monospace().small().color(pal.text_muted));
                    }
                });
            }

            ui.add_space(6.0);
            let libs_hdr = match lang {
                Language::Ru => format!(
                    "Библиотеки рендера GUI / dlopen ({})",
                    g.gui_libraries.len()
                ),
                Language::En => {
                    format!("GUI Runtime / dlopen Libraries ({})", g.gui_libraries.len())
                }
            };
            ui.label(RichText::new(libs_hdr).strong());
            let mut row_idx = 0usize;
            for lib in &g.gui_libraries {
                if !sys_ui.matches_text(lib.name)
                    && !lib
                        .found_path
                        .as_deref()
                        .is_some_and(|p| sys_ui.matches_text(p))
                    && !sys_ui.matches_text(lib.purpose(lang))
                {
                    continue;
                }
                let bg = if row_idx % 2 == 0 {
                    Color32::TRANSPARENT
                } else {
                    pal.bg_card_alt.gamma_multiply(0.55)
                };
                row_idx += 1;
                Frame::new()
                    .fill(bg)
                    .inner_margin(egui::Margin::symmetric(6, 3))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(lib.name).monospace().small().strong());
                            match lib.found_path {
                                Some(ref path) => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(path).monospace().small().color(pal.ok),
                                        )
                                        .wrap(),
                                    );
                                }
                                None => {
                                    ui.label(
                                        RichText::new(if lang == Language::Ru {
                                            "не найдена"
                                        } else {
                                            "missing"
                                        })
                                        .small()
                                        .color(pal.text_muted),
                                    );
                                }
                            }
                        });
                        ui.add(
                            egui::Label::new(
                                RichText::new(lib.purpose(lang))
                                    .small()
                                    .color(pal.text_muted),
                            )
                            .wrap(),
                        );
                    });
            }
        }
    }
}

fn draw_kv_grid(
    ui: &mut Ui,
    _id_salt: &str,
    rows: &[(&str, Option<&str>)],
    sys_ui: &SystemDisplayUiState,
    pal: Palette,
    actions: &mut ViewActions,
) {
    let mut row_idx = 0usize;
    for (label, value_opt) in rows {
        let value = value_opt.unwrap_or("—");
        if !sys_ui.matches_text(label) && !sys_ui.matches_text(value) {
            continue;
        }
        let bg = if row_idx % 2 == 0 {
            Color32::TRANSPARENT
        } else {
            pal.bg_card_alt.gamma_multiply(0.55)
        };
        row_idx += 1;
        Frame::new()
            .fill(bg)
            .inner_margin(egui::Margin::symmetric(6, 2))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("{label}:"))
                            .small()
                            .color(pal.text_muted),
                    );
                    ui.add(egui::Label::new(RichText::new(value).monospace().small()).wrap());
                    if value_opt.is_some() && ui.small_button("Copy").clicked() {
                        actions.copy_text = Some(value.to_owned());
                    }
                });
            });
    }
}

fn draw_data_sources_section(
    ui: &mut Ui,
    profile: &SystemDisplayProfile,
    sys_ui: &mut SystemDisplayUiState,
    lang: Language,
    pal: Palette,
    actions: &mut ViewActions,
) {
    let filtered = sys_ui.filter_sources(profile, lang);
    let total = profile.sources.len();

    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            let hdr = match lang {
                Language::Ru => format!(
                    "Файлы, директории и источники данных  ({} / {})",
                    filtered.len(),
                    total
                ),
                Language::En => format!(
                    "Files, Dirs & Data Sources  ({} / {})",
                    filtered.len(),
                    total
                ),
            };
            ui.label(RichText::new(hdr).strong().size(14.0));
            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                for filter in SourceStatusFilter::ALL {
                    let selected = sys_ui.status_filter == filter;
                    if ui.selectable_label(selected, filter.label(lang)).clicked() {
                        sys_ui.status_filter = filter;
                    }
                }

                if let Some(active_cat) = sys_ui.category_filter {
                    ui.separator();
                    let chip_lbl = format!("{} ×", active_cat.title(lang));
                    if ui
                        .small_button(RichText::new(chip_lbl).color(pal.accent))
                        .clicked()
                    {
                        sys_ui.category_filter = None;
                    }
                }
            });

            ui.add_space(6.0);

            for (row_idx, src) in filtered.iter().enumerate() {
                let bg = if row_idx % 2 == 0 {
                    Color32::TRANSPARENT
                } else {
                    pal.bg_card_alt.gamma_multiply(0.55)
                };
                Frame::new()
                    .fill(bg)
                    .inner_margin(egui::Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(src.category.title(lang))
                                    .small()
                                    .color(pal.text_muted),
                            );
                            ui.label(RichText::new("·").small().color(pal.text_muted));
                            ui.label(RichText::new(src.kind.label(lang)).small().strong());
                            ui.label(
                                RichText::new(src.status.label(lang))
                                    .small()
                                    .strong()
                                    .color(source_status_color(src.status, pal)),
                            );
                            ui.label(
                                RichText::new(format!("{} µs", src.duration_us))
                                    .monospace()
                                    .small()
                                    .color(pal.text_muted),
                            );
                            if ui.small_button("Copy").clicked() {
                                actions.copy_text = Some(src.location.clone());
                            }
                        });
                        ui.add(
                            egui::Label::new(RichText::new(&src.location).monospace().small())
                                .wrap(),
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(src.purpose(lang))
                                        .small()
                                        .color(pal.text_muted),
                                )
                                .wrap(),
                            );
                            if !src.summary.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("→ {}", src.summary))
                                            .monospace()
                                            .small(),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                    });
            }
        });
}

fn draw_system_debug_diagnostics(
    ui: &mut Ui,
    profile: &SystemDisplayProfile,
    lang: Language,
    pal: Palette,
    actions: &mut ViewActions,
    toggle_debug_drawer: &mut bool,
) {
    let summary = profile.sources_summary();
    let title = match lang {
        Language::Ru => "Debug & Diagnostics (статистика проб и предупреждения)",
        Language::En => "Debug & Diagnostics (probe stats & warnings)",
    };

    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            draw_split_bar(
                ui,
                "sys_debug_diag_header",
                10.0,
                |ui| {
                    ui.label(RichText::new(title).strong());
                },
                |ui| {
                    let drawer_lbl = t(lang, TextKey::DebugPanelTitle);
                    if ui.small_button(drawer_lbl).clicked() {
                        *toggle_debug_drawer = true;
                    }
                },
            );
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                draw_kpi_chip(
                    ui,
                    pal,
                    "Total",
                    &summary.total.to_string(),
                    pal.text_primary,
                );
                draw_kpi_chip(
                    ui,
                    pal,
                    "Read/Found",
                    &summary.read_or_found.to_string(),
                    pal.ok,
                );
                draw_kpi_chip(
                    ui,
                    pal,
                    "Missing/Unset",
                    &summary.missing_or_unset.to_string(),
                    pal.text_muted,
                );
                draw_kpi_chip(
                    ui,
                    pal,
                    "Denied",
                    &summary.permission_denied.to_string(),
                    if summary.permission_denied > 0 {
                        pal.growing
                    } else {
                        pal.text_muted
                    },
                );
                draw_kpi_chip(
                    ui,
                    pal,
                    "Errors",
                    &summary.errors.to_string(),
                    if summary.errors > 0 {
                        pal.orphaned
                    } else {
                        pal.text_muted
                    },
                );
            });

            let slowest = SystemDisplayUiState::slowest_sources(profile, 5);
            if !slowest.is_empty() {
                ui.add_space(6.0);
                let slow_lbl = match lang {
                    Language::Ru => "Самые медленные пробы (TOP-5):",
                    Language::En => "Slowest probes (TOP-5):",
                };
                ui.label(RichText::new(slow_lbl).small().strong());
                for s in slowest {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!("{:>6} µs", s.duration_us))
                                .monospace()
                                .small()
                                .color(pal.accent),
                        );
                        ui.add(
                            egui::Label::new(RichText::new(&s.location).monospace().small()).wrap(),
                        );
                        if ui.small_button("Copy").clicked() {
                            actions.copy_text = Some(s.location.clone());
                        }
                    });
                }
            }

            if !profile.warnings.is_empty() {
                ui.add_space(6.0);
                let warn_lbl = match lang {
                    Language::Ru => format!("Предупреждения ({}):", profile.warnings.len()),
                    Language::En => format!("Warnings ({}):", profile.warnings.len()),
                };
                ui.label(RichText::new(warn_lbl).small().strong().color(pal.growing));
                for w in &profile.warnings {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("• {w}")).small().color(pal.growing),
                        )
                        .wrap(),
                    );
                }
            }
        });
}

fn source_status_color(status: SourceAccessStatus, pal: Palette) -> Color32 {
    match status {
        SourceAccessStatus::Read | SourceAccessStatus::Found => pal.ok,
        SourceAccessStatus::PermissionDenied => pal.growing,
        SourceAccessStatus::Error => pal.orphaned,
        SourceAccessStatus::Missing | SourceAccessStatus::Unset | SourceAccessStatus::Empty => {
            pal.text_muted
        }
    }
}

/// Renders the live in-memory `DebugLogBuffer` drawer with layout telemetry header.
pub fn draw_debug_drawer(
    ui: &mut Ui,
    log_buffer: &DebugLogBuffer,
    layout_diag: &LayoutDiagnostics,
    lang: Language,
    pal: Palette,
) {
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
            let layout_color = if layout_diag.overlap_count > 0 {
                pal.growing
            } else {
                pal.accent
            };
            ui.add(
                egui::Label::new(
                    RichText::new(layout_diag.format_debug_line())
                        .monospace()
                        .small()
                        .color(layout_color),
                )
                .wrap(),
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
                        ui.add(
                            egui::Label::new(
                                RichText::new(entry.format_line())
                                    .monospace()
                                    .small()
                                    .color(color),
                            )
                            .wrap(),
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
    visible_len: usize,
    placeholder_count: usize,
    viewport_h: f32,
) {
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            if let Some(srv) = state.last_server_info.as_ref() {
                let xid = XidSpaceInfo::from_server_info(srv);
                ui.add(
                    egui::Label::new(
                        RichText::new(xid.format_debug_line())
                            .monospace()
                            .small()
                            .color(pal.accent),
                    )
                    .wrap(),
                );
            }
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
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("exe: {}", exe.display()))
                                .monospace()
                                .small(),
                        )
                        .wrap(),
                    );
                }
                if let Some(ref cmd) = m.cmdline_redacted {
                    ui.add(
                        egui::Label::new(RichText::new(format!("cmd: {cmd}")).monospace().small())
                            .wrap(),
                    );
                }
                if !m.window_titles.is_empty() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("windows: {}", m.window_titles.join(" | ")))
                                .monospace()
                                .small(),
                        )
                        .wrap(),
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
            ui.label(
                RichText::new(format!(
                    "History viewport: {MIN_VISIBLE_HISTORY_ROWS} visible rows (real={visible_len}, placeholders={placeholder_count}, retained={}/{}, inner_h={viewport_h:.0} pt)",
                    state.history.len(),
                    state.history.max_records(),
                ))
                .monospace()
                .small()
                .color(pal.accent),
            );
            let _ = log_buffer;
        });
}

fn draw_server_health_card(
    ui: &mut Ui,
    health: &ServerHealthSnapshot,
    lang: Language,
    pal: Palette,
    show_debug: bool,
    actions: &mut ViewActions,
) {
    let level_color = match health.level {
        ServerHealthLevel::Healthy => pal.ok,
        ServerHealthLevel::Warning => pal.growing,
        ServerHealthLevel::Critical => pal.orphaned,
    };
    let title = match lang {
        Language::Ru => "Здоровье и лимиты сервера (29-бит XID)",
        Language::En => "Server Health & Limits (29-bit XID)",
    };

    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, level_color))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(title).strong());
                ui.colored_label(
                    level_color,
                    RichText::new(format!("[{}]", health.level.as_str())).strong(),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(health.format_compact_header())
                            .monospace()
                            .small(),
                    )
                    .wrap(),
                );
            });

            if health.xid_space.is_valid {
                let pct = health.client_slot_utilization_pct.unwrap_or(0.0);
                let frac = (pct / 100.0).clamp(0.0, 1.0) as f32;
                let bar_text = format!(
                    "MaxClients: {} / {} ({pct:.1}%) — self: {}, orphans: {}",
                    health.active_clients,
                    health.xid_space.usable_client_slots,
                    health.self_clients,
                    health.orphaned_clients,
                );
                ui.add_space(4.0);
                ui.add(
                    egui::ProgressBar::new(frac)
                        .fill(level_color)
                        .desired_width(ui.available_width().min(520.0))
                        .text(bar_text),
                );
            }

            if !health.reasons.is_empty() {
                ui.add_space(4.0);
                for reason in &health.reasons {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("• {reason}"))
                                .small()
                                .color(level_color),
                        )
                        .wrap(),
                    );
                }
            }

            if !health.top_by_objects.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let top_lbl = match lang {
                        Language::Ru => "ТОП-5 по объектам:",
                        Language::En => "TOP-5 Objects:",
                    };
                    ui.label(
                        RichText::new(top_lbl)
                            .small()
                            .strong()
                            .color(pal.text_muted),
                    );
                    for entry in &health.top_by_objects {
                        let pool_note = entry
                            .xid_pool_pct
                            .map(|p| format!(" ({p:.2}% XID)"))
                            .unwrap_or_default();
                        let chip = format!(
                            "{}: {}{pool_note}",
                            entry.app_name,
                            format_number_spaced(entry.total_objects)
                        );
                        if ui.small_button(chip).clicked() {
                            actions.commands.push(WorkerCommand::EnterWatch {
                                client_id: entry.client_id,
                            });
                        }
                    }
                });
            }

            if !health.top_by_memory.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    let mem_lbl = match lang {
                        Language::Ru => "ТОП-5 по памяти:",
                        Language::En => "TOP-5 Memory:",
                    };
                    ui.label(
                        RichText::new(mem_lbl)
                            .small()
                            .strong()
                            .color(pal.text_muted),
                    );
                    for entry in &health.top_by_memory {
                        let chip = format!(
                            "{}: {}",
                            entry.app_name,
                            format_bytes_compact(entry.total_bytes)
                        );
                        if ui.small_button(chip).clicked() {
                            actions.commands.push(WorkerCommand::EnterWatch {
                                client_id: entry.client_id,
                            });
                        }
                    }
                });
            }

            if show_debug {
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(health.format_debug_line())
                            .monospace()
                            .small()
                            .color(pal.text_muted),
                    )
                    .wrap(),
                );
            }
        });
}

fn draw_kpi_chip(ui: &mut Ui, pal: Palette, label: &str, value: &str, value_color: Color32) {
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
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
            ui.add(
                egui::Label::new(
                    RichText::new(err.format_human(lang, show_debug))
                        .monospace()
                        .color(pal.text_primary),
                )
                .wrap(),
            );
        });
}

fn sort_header_cell(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    title: &str,
    tooltip: &str,
    key: AppListSortKey,
) {
    let arrow = if vm.sort_key == key {
        if vm.sort_descending {
            " ↓"
        } else {
            " ↑"
        }
    } else {
        ""
    };
    let resp = ui
        .add(
            egui::Button::new(RichText::new(format!("{title}{arrow}")).strong().small())
                .frame(false),
        )
        .on_hover_text(tooltip);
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

#[cfg(test)]
mod layout_tests {
    use super::*;
    use crate::gui::table::compute_min_window_size_pt;
    use display_inspector_core::{PrimaryDisplayMethod, SessionMode, SystemDisplayProfile};

    fn assert_rects_non_overlapping_and_contained(
        screen_rect: Rect,
        items: &[(&str, Rect)],
        context: &str,
    ) {
        for &(name, rect) in items {
            assert!(
                rect.left() >= screen_rect.left() - 0.5
                    && rect.right() <= screen_rect.right() + 0.5,
                "{context}: widget `{name}` overflows horizontally: {rect:?} vs screen {screen_rect:?}"
            );
        }
        for i in 0..items.len() {
            for j in (i + 1)..items.len() {
                let (na, ra) = items[i];
                let (nb, rb) = items[j];
                assert!(
                    !rects_overlap(ra, rb, 0.5),
                    "{context}: widgets `{na}` ({ra:?}) and `{nb}` ({rb:?}) overlap!"
                );
            }
        }
    }

    #[test]
    fn top_tab_bar_headless_has_zero_overlaps_and_proper_order() {
        let min_w = compute_min_window_size_pt()[0];
        let widths = [min_w, 720.0, 786.0, 1024.0, 1440.0];
        let pal = Palette::for_theme(ThemeMode::Dark);

        for lang in [Language::En, Language::Ru] {
            for busy in [false, true] {
                for width in widths {
                    let mut vm = GuiViewModel::new(lang, false);
                    vm.worker_busy = busy;
                    let mut profile = SystemDisplayProfile::collect();
                    profile.pipeline.primary_method = PrimaryDisplayMethod::WaylandWithXWayland;
                    vm.system_profile = Some(profile);

                    let state = SharedGuiState {
                        mode: SessionMode::AppList,
                        ..SharedGuiState::default()
                    };

                    let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(width, 600.0));
                    let ctx = egui::Context::default();
                    let mut last_metrics = TopBarMetrics::default();
                    let mut actions = ViewActions::default();

                    // Run 3 warmup frames so `draw_split_bar` temp measurements converge.
                    for _ in 0..3 {
                        let raw = egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        };
                        let _ = ctx.run(raw, |ctx| {
                            egui::TopBottomPanel::top("test_top_tab_bar").show(ctx, |ui| {
                                last_metrics =
                                    draw_top_tab_bar(ui, &mut vm, &state, pal, &mut actions);
                            });
                        });
                    }

                    let context = format!("width={width}, lang={lang:?}, busy={busy}");
                    assert_rects_non_overlapping_and_contained(
                        screen,
                        &last_metrics.items,
                        &context,
                    );

                    // Verify natural zoom group order: `-` < `100%` < `+`.
                    let find_rect = |key: &str| {
                        last_metrics
                            .items
                            .iter()
                            .find(|(k, _)| *k == key)
                            .map(|(_, r)| *r)
                            .unwrap_or_else(|| panic!("{context}: missing `{key}`"))
                    };
                    let r_minus = find_rect("zoom_minus");
                    let r_reset = find_rect("zoom_reset");
                    let r_plus = find_rect("zoom_plus");
                    assert!(
                        r_minus.right() <= r_reset.left() + 0.5,
                        "{context}: zoom_minus must be left of zoom_reset"
                    );
                    assert!(
                        r_reset.right() <= r_plus.left() + 0.5,
                        "{context}: zoom_reset must be left of zoom_plus"
                    );
                }
            }
        }
    }

    #[test]
    fn app_list_table_headless_full_width_and_inspect_contained() {
        use crate::gui::table::app_list_min_table_width_pt;
        use display_inspector_core::{
            AppResourceSummary, ClientListSnapshot, ContainerKind, DisplayServerInfo,
            DisplayServerKind, ExtensionCapabilities, ProcessStatus,
        };
        use std::collections::BTreeMap;

        let make_summary =
            |id: u32, name: &str, status: ProcessStatus, leak: LeakStatus| AppResourceSummary {
                app_name: name.to_owned(),
                is_self: id == 0x0020_0000,
                container: if id == 0x0060_0000 {
                    ContainerKind::Flatpak
                } else {
                    ContainerKind::Native
                },
                client_id: id,
                client_mask: 0x001f_ffff,
                pid: Some(1000 + (id >> 20)),
                process_identity: None,
                process_status: status,
                total_objects: 142,
                pixmap_bytes: 2 * 1024 * 1024,
                other_resource_bytes: 4096,
                total_estimated_bytes: 2 * 1024 * 1024 + 4096,
                leak_status: leak,
                leak_reason: if leak == LeakStatus::Ok {
                    None
                } else {
                    Some("Monotonic growth detected".to_owned())
                },
            };

        let snap = ClientListSnapshot {
            server: DisplayServerInfo {
                kind: DisplayServerKind::Xorg,
                display: Some(":0".to_owned()),
                wayland_display: None,
                xdg_session_type: Some("x11".to_owned()),
                xdg_current_desktop: None,
                xwayland_on_demand_idle: false,
                vendor: "Test".to_owned(),
                release_number: 1,
                protocol_version: (11, 0),
                resource_id_base: 0x0020_0000,
                resource_id_mask: 0x001f_ffff,
                extensions: ExtensionCapabilities::default(),
                timestamp: "2026-12-27 01:45:00".to_owned(),
                poll_duration_ms: 1,
                warnings: Vec::new(),
            },
            clients: vec![
                make_summary(
                    0x0020_0000,
                    "display-inspector",
                    ProcessStatus::Running,
                    LeakStatus::Ok,
                ),
                make_summary(
                    0x0040_0000,
                    "very-long-application-name-that-must-truncate-cleanly-without-pushing-inspect-offscreen",
                    ProcessStatus::ExitedOrphaned,
                    LeakStatus::OrphanedLeak,
                ),
                make_summary(
                    0x0060_0000,
                    "org.example.FlatpakApp",
                    ProcessStatus::Sleeping,
                    LeakStatus::SuspectedLeak,
                ),
            ],
            details_by_client: BTreeMap::new(),
        };

        let min_w = app_list_min_table_width_pt();
        let pal = Palette::for_theme(ThemeMode::Dark);
        for lang in [Language::En, Language::Ru] {
            for width in [min_w, 920.0, 1920.0] {
                let mut vm = GuiViewModel::new(lang, false);
                let mut actions = ViewActions::default();
                let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(width, 600.0));
                let ctx = egui::Context::default();
                let mut metrics = AppListTableMetrics::default();

                let raw = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let _ = ctx.run(raw, |ctx| {
                    egui::CentralPanel::default()
                        .frame(Frame::NONE)
                        .show(ctx, |ui| {
                            let rows = filter_and_sort_clients(&snap, &vm);
                            metrics =
                                draw_app_list_table(ui, &mut vm, &snap, &rows, pal, &mut actions);
                        });
                });

                assert!(
                    (metrics.used_width - metrics.available_width).abs() <= 0.5,
                    "width={width}, lang={lang:?}: used={} vs avail={}",
                    metrics.used_width,
                    metrics.available_width
                );
                assert!(
                    (metrics.header_width - metrics.available_width).abs() <= 1.0,
                    "width={width}, lang={lang:?}: header={} vs avail={}",
                    metrics.header_width,
                    metrics.available_width
                );
                assert_eq!(metrics.row_rects.len(), snap.clients.len());
                assert_eq!(metrics.inspect_button_rects.len(), snap.clients.len());

                for (i, r) in metrics.row_rects.iter().enumerate() {
                    assert!(
                        r.left() >= screen.left() - 0.5 && r.right() <= screen.right() + 0.5,
                        "width={width}, lang={lang:?}: row {i} overflowed: {r:?} vs {screen:?}"
                    );
                }
                for (i, br) in metrics.inspect_button_rects.iter().enumerate() {
                    assert!(
                        br.left() >= screen.left() - 0.5 && br.right() <= screen.right() + 0.5,
                        "width={width}, lang={lang:?}: Inspect button {i} overflowed: {br:?} vs {screen:?}"
                    );
                }
                for i in 0..metrics.row_rects.len() {
                    for j in (i + 1)..metrics.row_rects.len() {
                        assert!(
                            !rects_overlap(metrics.row_rects[i], metrics.row_rects[j], 0.5),
                            "width={width}, lang={lang:?}: rows {i} and {j} overlap"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn gui_sources_have_no_right_to_left_layout_calls() {
        let needle = concat!("Layout::", "right_to_left");
        let gui_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/gui");
        let mut offenders = Vec::new();
        for entry in std::fs::read_dir(&gui_dir).expect("read src/gui directory") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let content = std::fs::read_to_string(&path).expect("read gui source file");
            for (idx, line) in content.lines().enumerate() {
                if line.contains(needle) && !line.trim_start().starts_with("//") {
                    offenders.push(format!("{}:{}", path.display(), idx + 1));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "forbidden {needle} found in src/gui: {offenders:?}"
        );
    }

    #[test]
    fn app_watch_headless_renders_with_0_3_20_200_records_and_no_overflow() {
        use display_inspector_core::{
            AppDetailedSnapshot, AppResourceSummary, ContainerKind, HistoryBuffer, LeakStatus,
            PidSource, ProcessIdentity, ProcessStatus, ResourceBreakdownRow, ResourceKind,
        };

        let make_snap = |seq: u64| AppDetailedSnapshot {
            summary: AppResourceSummary {
                app_name: "demo-app".to_owned(),
                is_self: false,
                container: ContainerKind::Native,
                client_id: 0x0040_0000,
                client_mask: 0x001f_ffff,
                pid: Some(4242),
                process_identity: Some(ProcessIdentity {
                    pid: 4242,
                    starttime_ticks: 99,
                }),
                process_status: ProcessStatus::Running,
                total_objects: 10 + seq,
                pixmap_bytes: (10 + seq) * 4096,
                other_resource_bytes: 0,
                total_estimated_bytes: (10 + seq) * 4096,
                leak_status: if seq >= 5 {
                    LeakStatus::SuspectedLeak
                } else {
                    LeakStatus::Ok
                },
                leak_reason: None,
            },
            timestamp: "2026-12-27 01:50:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("user".to_owned()),
            exe_path: None,
            cmdline: None,
            proc_state_char: Some('S'),
            vm_rss_bytes: Some(1024 * 1024),
            windows: Vec::new(),
            resources: vec![
                ResourceBreakdownRow {
                    kind: ResourceKind::Pixmap,
                    count: 5 + seq,
                    bytes: Some((5 + seq) * 4096),
                    delta_count: 0,
                    delta_bytes: None,
                },
                ResourceBreakdownRow {
                    kind: ResourceKind::Other(
                        "VeryLongCustomExtensionResourceNameThatMustWrapCleanly"
                            .to_owned()
                            .into(),
                    ),
                    count: 5,
                    bytes: None,
                    delta_count: 0,
                    delta_bytes: None,
                },
            ],
            leak_explanations: Vec::new(),
            pid_source: PidSource::XResLocalClientPid,
            open_x11_sockets: Vec::new(),
            debug_notes: Vec::new(),
            trace_summary: None,
        };

        let pal = Palette::for_theme(ThemeMode::Dark);
        let log_buffer = DebugLogBuffer::new(128);
        let min_w = compute_min_window_size_pt()[0];

        for count in [0usize, 3, 20, 200] {
            let mut history = HistoryBuffer::new(DEFAULT_MAX_RECORDS);
            for i in 0..count {
                history.record_snapshot(
                    &make_snap(i as u64),
                    1_700_000_000 + i as u64,
                    0,
                    Vec::new(),
                );
            }
            let state = SharedGuiState {
                mode: SessionMode::AppWatch {
                    client_id: 0x0040_0000,
                    watch_state: WatchState::Active,
                },
                history,
                generation: count as u64,
                ..SharedGuiState::default()
            };

            let mut vm = GuiViewModel::new(Language::En, false);
            vm.show_process_drawer = true;
            let mut plot_cache = PlotCache::default();
            let mut actions = ViewActions::default();
            let ctx = egui::Context::default();
            let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(min_w, 520.0));
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };

            let _ = ctx.run(raw, |ctx| {
                egui::CentralPanel::default()
                    .frame(Frame::NONE)
                    .show(ctx, |ui| {
                        draw_app_watch_view(
                            ui,
                            &mut vm,
                            &state,
                            &log_buffer,
                            pal,
                            &mut plot_cache,
                            &mut actions,
                        );
                    });
            });

            if count > 0 {
                assert!(
                    vm.layout_diag.last_table_overflow_pt() <= 0.5,
                    "count={count}: table `{}` overflowed by {} pt",
                    vm.layout_diag.last_table_label,
                    vm.layout_diag.last_table_overflow_pt()
                );
                assert_eq!(vm.layout_diag.last_table_label, "History");
            }
        }
    }
}
