//! GUI screen renderers for Top Tab Bar, `AppList`, `AppWatch`, `System & Display`, and `Debug`.

use std::cmp::Ordering;

use display_inspector_core::{
    current_local_timestamp, current_unix_secs, explain_auth_candidate, explain_connector,
    explain_display_env, explain_display_process, explain_display_socket, explain_dri_node,
    explain_font_item, explain_framebuffer, explain_gpu_adapter, explain_gui_library,
    explain_os_field, explain_security_field, explain_source_status, format_bytes_compact,
    format_client_id, format_delta_pct, format_doctor_text, format_list_diff_summary,
    format_number_spaced, format_signed_i64, t, AppListSortKey, AppResourceSummary,
    BaselineResourceEntry, BaselineSnapshot, DebugLogBuffer, DoctorOverallStatus, DoctorStatus,
    InfoCategory, Language, LeakStatus, LogLevel, ResourceBreakdownRow, ServerHealthLevel,
    ServerHealthSnapshot, SessionMode, SourceAccessStatus, SystemDisplayProfile, TextKey,
    WatchState, XidSpaceInfo, CLIENT_XID_CRITICAL_PCT, CLIENT_XID_WARNING_PCT, DEFAULT_MAX_RECORDS,
};
use egui::{Color32, CornerRadius, Frame, Rect, RichText, ScrollArea, Stroke, Ui};

use super::fonts::format_zoom_percent;
use super::plot::{draw_multi_series_plot, PlotCache};
use super::table::{
    draw_split_bar, draw_table_header, draw_table_row, draw_table_row_fixed_height,
    isolate_inner_scroll_wheel, rects_overlap, solve_card_grid, solve_column_widths, ColumnAlign,
    ColumnSpec, RowStyle, SplitBarMode, APP_LIST_COLUMNS, APP_LIST_TABLE_PARAMS, BREAKDOWN_COLUMNS,
    BREAKDOWN_TABLE_PARAMS, HISTORY_COLUMNS, HISTORY_TABLE_PARAMS, SCROLLBAR_RESERVE_PT,
    SYS_AUTH_COLS, SYS_AUTH_COLS_COMPACT, SYS_CONNECTOR_COLS, SYS_CONNECTOR_COLS_COMPACT,
    SYS_DRI_COLS, SYS_DRI_COLS_COMPACT, SYS_FB_COLS, SYS_FB_COLS_COMPACT, SYS_FONT_COLS,
    SYS_FONT_COLS_COMPACT, SYS_GPU_COLS, SYS_GPU_COLS_COMPACT, SYS_KV_COLS, SYS_KV_COLS_COMPACT,
    SYS_LIB_COLS, SYS_LIB_COLS_COMPACT, SYS_PROC_COLS, SYS_PROC_COLS_COMPACT, SYS_SLOW_COLS,
    SYS_SLOW_COLS_COMPACT, SYS_SOCKET_COLS, SYS_SOCKET_COLS_COMPACT, SYS_SOURCE_COLS,
    SYS_SOURCE_COLS_COMPACT, SYS_TABLE_PARAMS,
};
use super::theme::{Palette, ThemeMode};
use super::viewmodel::{
    format_uptime_compact, history_display_row_count, history_placeholder_count,
    history_viewport_height, AppWatchSubTab, ChartSeriesKey, GuiViewModel, LayoutDiagnostics,
    SourceStatusFilter, SystemDisplayUiState, TopTab, APP_LIST_REFRESH_INTERVALS_SECS,
    MIN_VISIBLE_HISTORY_ROWS,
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
    let mut right_items: Vec<(&'static str, Rect)> = Vec::with_capacity(9);
    let mut clicked_tab: Option<TopTab> = None;
    let mut selected_lang: Option<Language> = None;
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
    let worker_busy = vm.show_polling_indicator(std::time::Instant::now());
    let show_debug_drawer = vm.show_debug_drawer;
    let active_label = vm.active_display_spec.as_deref().unwrap_or(":0").to_owned();
    let active_badge = vm.resolve_display_badge(&active_label, state.last_server_info.as_ref());
    let displays = vm.discovered_displays.clone();
    let failed_displays = vm.failed_displays.clone();
    let has_history = !state.history.is_empty();
    let in_watch_mode = matches!(state.mode, SessionMode::AppWatch { .. });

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
            // Reserve a fixed slot width so showing/hiding the indicator never shifts header buttons.
            let polling_slot_w = match lang {
                Language::Ru => 78.0_f32,
                Language::En => 84.0_f32,
            };
            let (slot_rect, _) =
                ui.allocate_exact_size(egui::vec2(polling_slot_w, 20.0), egui::Sense::hover());
            if worker_busy {
                let busy_lbl = match lang {
                    Language::Ru => "● Опрос…",
                    Language::En => "● Polling…",
                };
                ui.painter().text(
                    slot_rect.right_center(),
                    egui::Align2::RIGHT_CENTER,
                    busy_lbl,
                    egui::FontId::proportional(13.0),
                    pal.accent,
                );
                right_items.push(("status_polling", slot_rect));
            }

            let lang_en_resp = ui
                .selectable_label(lang == Language::En, "EN")
                .on_hover_text(match lang {
                    Language::Ru => "Switch interface language to English",
                    Language::En => "English (active)",
                });
            right_items.push(("btn_lang_en", lang_en_resp.rect));
            if lang_en_resp.clicked() && lang != Language::En {
                selected_lang = Some(Language::En);
            }
            let lang_ru_resp = ui
                .selectable_label(lang == Language::Ru, "RU")
                .on_hover_text(match lang {
                    Language::Ru => "Русский язык (активен)",
                    Language::En => "Переключить язык интерфейса на русский",
                });
            right_items.push(("btn_lang_ru", lang_ru_resp.rect));
            if lang_ru_resp.clicked() && lang != Language::Ru {
                selected_lang = Some(Language::Ru);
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
                .width(142.0)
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

                    let (working, other): (Vec<_>, Vec<_>) = displays.iter().partition(|d| {
                        d.is_working_candidate() && !failed_displays.contains(&d.display)
                    });

                    if !working.is_empty() {
                        ui.label(
                            RichText::new(match lang {
                                Language::Ru => "Рабочие дисплеи:",
                                Language::En => "Working displays:",
                            })
                            .small()
                            .color(pal.ok),
                        );
                        for d in working {
                            let badge = if d.display == active_label {
                                active_badge.as_str()
                            } else {
                                d.server_kind.display_badge(d.is_x11())
                            };
                            let status_tag = if d.availability
                                == display_inspector_core::DisplayAvailability::SshForwarded
                            {
                                " [SSH]"
                            } else {
                                ""
                            };
                            let label = format!("● {} [{badge}]{status_tag}", d.display);
                            let is_selected = active_label == d.display;
                            let resp = ui.selectable_label(is_selected, label);
                            let resp = if let Some(hint) = &d.hint {
                                resp.on_hover_text(hint)
                            } else {
                                resp
                            };
                            if resp.clicked() && !is_selected {
                                requested_switch = Some(d.display.clone());
                            }
                        }
                    }

                    if !other.is_empty() {
                        ui.separator();
                        ui.label(
                            RichText::new(match lang {
                                Language::Ru => "Не работают / недоступны:",
                                Language::En => "Not working / unavailable:",
                            })
                            .small()
                            .color(pal.text_muted),
                        );
                        for d in other {
                            let failed = failed_displays.contains(&d.display);
                            let reason_tag = match (lang, failed, d.availability) {
                                (Language::Ru, true, _) => "не работает (ошибка подключения)",
                                (Language::En, true, _) => "not working (connect failed)",
                                (
                                    Language::Ru,
                                    false,
                                    display_inspector_core::DisplayAvailability::PermissionDenied,
                                ) => "не работает (нет прав)",
                                (
                                    Language::En,
                                    false,
                                    display_inspector_core::DisplayAvailability::PermissionDenied,
                                ) => "not working (locked)",
                                (
                                    Language::Ru,
                                    false,
                                    display_inspector_core::DisplayAvailability::IdleOnDemand,
                                ) => "не запущен (ожидание)",
                                (
                                    Language::En,
                                    false,
                                    display_inspector_core::DisplayAvailability::IdleOnDemand,
                                ) => "not working (idle)",
                                (
                                    Language::Ru,
                                    false,
                                    display_inspector_core::DisplayAvailability::WaylandNative,
                                ) => "только Wayland (не X11)",
                                (
                                    Language::En,
                                    false,
                                    display_inspector_core::DisplayAvailability::WaylandNative,
                                ) => "Wayland only (not X11)",
                                (Language::Ru, false, _) => "не работает (недоступен)",
                                (Language::En, false, _) => "not working (unavailable)",
                            };
                            let badge = d.server_kind.display_badge(d.is_x11());
                            let label = format!("× {} [{badge}] — {reason_tag}", d.display);
                            let is_selected = active_label == d.display;
                            let selectable = d.is_x11()
                                && !failed
                                && d.availability
                                    != display_inspector_core::DisplayAvailability::PermissionDenied
                                && d.availability
                                    != display_inspector_core::DisplayAvailability::Unavailable;
                            let resp = ui.add_enabled(
                                selectable,
                                egui::SelectableLabel::new(
                                    is_selected,
                                    RichText::new(label).color(pal.text_muted),
                                ),
                            );
                            let hover = d.hint.as_deref().unwrap_or(reason_tag);
                            let resp = resp.on_hover_text(hover);
                            if resp.clicked() && !is_selected {
                                requested_switch = Some(d.display.clone());
                            }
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
        if tab == TopTab::Applications && in_watch_mode {
            vm.selected_history_sequence = None;
            vm.hide_unchanged = false;
            vm.confirm_purge_unchanged = false;
            vm.watch_sub_tab = AppWatchSubTab::Overview;
            vm.visual.reset_for_client();
            vm.stop_record_trace();
            actions.commands.push(WorkerCommand::ExitWatch);
        } else if tab == TopTab::SystemDisplay && vm.system_profile.is_none() && !vm.worker_busy {
            actions.commands.push(WorkerCommand::RefreshSystemProfile);
        }
    }
    if let Some(new_lang) = selected_lang {
        vm.lang = new_lang;
        actions.commands.push(WorkerCommand::SetLanguage(new_lang));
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
        let show_busy = vm.show_polling_indicator(std::time::Instant::now());
        if ui
            .add_enabled(
                !show_busy,
                egui::Button::new(RichText::new(refresh_text).strong()),
            )
            .clicked()
        {
            actions.commands.push(WorkerCommand::RefreshList);
        }

        let auto_lbl = match vm.lang {
            Language::Ru => "Авто",
            Language::En => "Auto",
        };
        let auto_tip = match vm.lang {
            Language::Ru => "Автоматически обновлять список приложений с выбранным интервалом",
            Language::En => "Automatically refresh the application list at the selected interval",
        };
        if ui
            .checkbox(&mut vm.app_list_auto_refresh, auto_lbl)
            .on_hover_text(auto_tip)
            .changed()
            && vm.app_list_auto_refresh
        {
            vm.app_list_last_refresh_at = None;
        }
        let interval_tip = match vm.lang {
            Language::Ru => "Интервал автообновления списка приложений",
            Language::En => "Auto-refresh interval for the application list",
        };
        ui.add_enabled_ui(vm.app_list_auto_refresh, |ui| {
            egui::ComboBox::from_id_salt("app_list_refresh_interval")
                .selected_text(format!("{}s", vm.app_list_refresh_interval_secs))
                .width(56.0)
                .show_ui(ui, |ui| {
                    for &secs in APP_LIST_REFRESH_INTERVALS_SECS {
                        let selected = vm.app_list_refresh_interval_secs == secs;
                        if ui
                            .selectable_label(selected, format!("{secs}s"))
                            .on_hover_text(interval_tip)
                            .clicked()
                        {
                            vm.app_list_refresh_interval_secs = secs;
                        }
                    }
                });
        });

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

        ui.separator();
        let set_base_lbl = match vm.lang {
            Language::Ru => "Set Baseline (До)",
            Language::En => "Set Baseline",
        };
        if ui
            .add_enabled(
                state.list_snapshot.is_some(),
                egui::Button::new(set_base_lbl),
            )
            .clicked()
        {
            if let Some(snap) = state.list_snapshot.as_ref() {
                let ts = current_local_timestamp();
                vm.baseline = Some(BaselineSnapshot::from_client_list(snap, &ts));
            }
        }
        if vm.baseline.is_some() {
            let clear_lbl = match vm.lang {
                Language::Ru => "Сброс Baseline",
                Language::En => "Clear Baseline",
            };
            if ui.button(clear_lbl).clicked() {
                vm.clear_baseline();
            }
            let changed_lbl = match vm.lang {
                Language::Ru => "Только изменившиеся (Δ != 0)",
                Language::En => "Changed Only (Δ != 0)",
            };
            ui.checkbox(&mut vm.baseline_changed_only, changed_lbl);
        }
    });

    ui.add_space(6.0);

    // Server summary KPI strip (collapsible + responsive equal-width chip grid).
    if let Some(snap) = state.list_snapshot.as_ref() {
        let total_objects: u64 = snap.clients.iter().map(|c| c.total_objects).sum();
        let total_bytes: u64 = snap.clients.iter().map(|c| c.total_estimated_bytes).sum();
        let leak_count = snap
            .clients
            .iter()
            .filter(|c| !c.is_self && c.leak_status != LeakStatus::Ok)
            .count();

        let summary_title = match vm.lang {
            Language::Ru => "Сводка сервера",
            Language::En => "Server Summary",
        };
        let display_val = snap.server.display.as_deref().unwrap_or(match vm.lang {
            Language::Ru => "<не задано>",
            Language::En => "<unset>",
        });
        let clients_val = snap.clients.len().to_string();
        let objects_val = total_objects.to_string();
        let mem_val = format_bytes_compact(total_bytes);
        let leaks_val = leak_count.to_string();
        let (lbl_server, lbl_clients, lbl_objects, lbl_mem, lbl_leaks) = match vm.lang {
            Language::Ru => ("Сервер", "Клиенты", "Объекты", "Память", "Утечки"),
            Language::En => ("Server", "Clients", "Objects", "Mem", "Leaks"),
        };
        let chips = [
            KpiChip::new(lbl_server, snap.server.kind.as_str(), pal.accent),
            KpiChip::new("DISPLAY", display_val, pal.text_primary),
            KpiChip::new(lbl_clients, &clients_val, pal.text_primary),
            KpiChip::new(lbl_objects, &objects_val, pal.text_primary),
            KpiChip::new(lbl_mem, &mem_val, pal.text_primary),
            KpiChip::new(
                lbl_leaks,
                &leaks_val,
                if leak_count > 0 { pal.orphaned } else { pal.ok },
            ),
        ];
        let lang = vm.lang;
        draw_collapsible_block(
            ui,
            vm,
            "applist_kpi",
            summary_title,
            pal,
            pal.border,
            |ui| {
                draw_kpi_chip_grid(ui, pal, &chips);
                ui.label(
                    RichText::new(t(lang, TextKey::ModeAppList))
                        .small()
                        .color(pal.text_muted),
                );
            },
        );
    } else if let Some(ref err) = vm.last_error {
        draw_error_banner(ui, err, vm.lang, vm.show_debug_drawer, pal);
    } else {
        ui.label(RichText::new(t(vm.lang, TextKey::ManualRefreshHint)).color(pal.text_muted));
    }

    // Surface polling / display-switch errors even when a previous snapshot is still visible.
    if state.list_snapshot.is_some() {
        if let Some(err) = vm.last_error.clone() {
            ui.add_space(4.0);
            draw_error_banner(ui, &err, vm.lang, vm.show_debug_drawer, pal);
        }
    }

    ui.add_space(6.0);

    let Some(snap) = state.list_snapshot.as_ref() else {
        return;
    };

    if let Some(health) = state.last_server_health.as_ref() {
        draw_server_health_card(ui, vm, health, vm.lang, pal, vm.show_debug_drawer, actions);
        ui.add_space(6.0);
    }

    let list_diff = vm.baseline.as_ref().map(|b| b.diff_list(snap));
    if let (Some(base), Some(diff)) = (vm.baseline.as_ref(), list_diff.as_ref()) {
        let elapsed = base.format_elapsed(current_unix_secs());
        let base_title = match vm.lang {
            Language::Ru => format!("Сравнение с Baseline ({elapsed})"),
            Language::En => format!("Baseline Comparison ({elapsed})"),
        };
        draw_collapsible_block(
            ui,
            vm,
            "applist_baseline",
            &base_title,
            pal,
            pal.accent.gamma_multiply(0.5),
            |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(format_list_diff_summary(diff))
                            .monospace()
                            .small()
                            .color(pal.accent),
                    )
                    .wrap(),
                );
            },
        );
        ui.add_space(4.0);
    }

    let mut rows = filter_and_sort_clients(snap, vm);
    if vm.baseline_changed_only {
        if let Some(diff) = list_diff.as_ref() {
            rows.retain(|c| {
                diff.find_for_client(c)
                    .is_some_and(|r| r.status.is_changed())
            });
        }
    }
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
    vm.selected_history_sequence = None;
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
                                format!("{} [{badge}] {}", c.display_name(), c.protocol.badge())
                            } else {
                                format!("{} {}", c.display_name(), c.protocol.badge())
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
                        let container_lbl = match lang {
                            Language::Ru => format!("Контейнер: {badge}"),
                            Language::En => format!("Container: {badge}"),
                        };
                        ui.label(RichText::new(container_lbl).small().color(pal.accent));
                    }
                    let pid_src = detail.map(|d| d.pid_source.as_str()).unwrap_or(match lang {
                        Language::Ru => "недоступно",
                        Language::En => "unavailable",
                    });
                    let pid_str = c
                        .pid
                        .map_or_else(|| "—".to_owned(), |p| format!("{p} ({pid_src})"));
                    ui.label(RichText::new(format!("PID: {pid_str}")).monospace().small());
                    let mask_lbl = match lang {
                        Language::Ru => "маска",
                        Language::En => "mask",
                    };
                    ui.label(
                        RichText::new(format!(
                            "Client ID: {} ({mask_lbl} 0x{:08x})",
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
        let back_lbl = match vm.lang {
            Language::Ru => "← Назад к списку",
            Language::En => "← Back to List",
        };
        if ui.button(back_lbl).clicked() {
            vm.selected_history_sequence = None;
            vm.hide_unchanged = false;
            vm.confirm_purge_unchanged = false;
            vm.visual.reset_for_client();
            vm.stop_record_trace();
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
                let live_lbl = match vm.lang {
                    Language::Ru => "● LIVE 1 с",
                    Language::En => "● LIVE 1s",
                };
                let pause_lbl = match vm.lang {
                    Language::Ru => "Пауза",
                    Language::En => "Pause",
                };
                ui.colored_label(pal.live_badge, RichText::new(live_lbl).strong());
                if ui.button(pause_lbl).clicked() {
                    actions.commands.push(WorkerCommand::PauseWatch);
                }
            }
            WatchState::PausedByUser => {
                let paused_lbl = match vm.lang {
                    Language::Ru => "⏸ ПАУЗА",
                    Language::En => "⏸ PAUSED",
                };
                let resume_lbl = match vm.lang {
                    Language::Ru => "Продолжить",
                    Language::En => "Resume",
                };
                ui.colored_label(pal.paused_badge, RichText::new(paused_lbl).strong());
                if ui.button(resume_lbl).clicked() {
                    actions.commands.push(WorkerCommand::ResumeWatch);
                }
            }
            WatchState::PausedDisconnected { .. } => {
                let disc_lbl = match vm.lang {
                    Language::Ru => "● ОТКЛЮЧЕНО",
                    Language::En => "● DISCONNECTED",
                };
                let retry_lbl = match vm.lang {
                    Language::Ru => "Повторить",
                    Language::En => "Retry",
                };
                ui.colored_label(pal.orphaned, RichText::new(disc_lbl).strong());
                if ui.button(retry_lbl).clicked() {
                    actions.commands.push(WorkerCommand::ResumeWatch);
                }
            }
        }

        let records_lbl = match vm.lang {
            Language::Ru => format!("Записи: {} / {}", state.history.len(), DEFAULT_MAX_RECORDS),
            Language::En => format!("Records: {} / {}", state.history.len(), DEFAULT_MAX_RECORDS),
        };
        ui.label(RichText::new(records_lbl).monospace());

        egui::ComboBox::from_id_salt("export_format_combo")
            .width(62.0)
            .selected_text(vm.export_format.label())
            .show_ui(ui, |ui| {
                for fmt in display_inspector_core::ExportFormat::ALL {
                    ui.selectable_value(&mut vm.export_format, fmt, fmt.label());
                }
            });

        let save_lbl = match vm.lang {
            Language::Ru => format!("Сохранить .{} (Ctrl+S)", vm.export_format.extension()),
            Language::En => format!("Save .{} (Ctrl+S)", vm.export_format.extension()),
        };
        if ui.button(save_lbl).clicked() {
            actions.commands.push(WorkerCommand::ExportHistory {
                format: vm.export_format,
                anonymize: vm.anonymize_export,
                path: None,
            });
        }

        let anon_lbl = match vm.lang {
            Language::Ru => "Анонимизировать",
            Language::En => "Anonymize",
        };
        ui.checkbox(&mut vm.anonymize_export, anon_lbl)
            .on_hover_text(match vm.lang {
                Language::Ru => "Скрывать /home/<user>, имя пользователя и имя хоста",
                Language::En => "Mask /home/<user>, username, and hostname",
            });

        let bundle_lbl = match vm.lang {
            Language::Ru => "Пакет баг-репорта (.tar.gz)",
            Language::En => "Export Bug-Report Bundle (.tar.gz)",
        };
        if ui.button(bundle_lbl).clicked() {
            actions
                .commands
                .push(WorkerCommand::ExportDiagnosticBundle {
                    anonymize: vm.anonymize_export,
                    path: None,
                });
        }

        let copy_md_lbl = match vm.lang {
            Language::Ru => "Копировать Markdown",
            Language::En => "Copy Markdown Summary",
        };
        if ui
            .add_enabled(!state.history.is_empty(), egui::Button::new(copy_md_lbl))
            .clicked()
        {
            let mut meta =
                display_inspector_core::ExportMetadata::now(state.last_server_info.clone(), 1);
            meta.server_health = state.last_server_health.clone();
            meta.disconnect_note = state.disconnect_note.clone();
            meta.anonymize = vm.anonymize_export;
            if let Some(detail) = &state.active_watch_detail {
                meta.latest_protocol = detail.summary.protocol;
                meta.latest_gpu_metrics = detail.gpu_metrics.clone();
                meta.latest_trace_summary = detail.trace_summary.clone();
            }
            let md = display_inspector_core::render_history_markdown(&state.history, &meta);
            ui.ctx().copy_text(md);
            vm.set_toast(
                match vm.lang {
                    Language::Ru => "Markdown-сводка скопирована в буфер обмена".to_owned(),
                    Language::En => "Markdown summary copied to clipboard".to_owned(),
                },
                None,
                false,
            );
        }

        let set_base_lbl = match vm.lang {
            Language::Ru => "Set Baseline (До)",
            Language::En => "Set Baseline",
        };
        if ui
            .add_enabled(!state.history.is_empty(), egui::Button::new(set_base_lbl))
            .clicked()
        {
            if let Some(latest) = state.history.latest() {
                let ts = current_local_timestamp();
                let resources: Vec<BaselineResourceEntry> = latest
                    .resources
                    .iter()
                    .filter_map(|e| {
                        let kind = state.history.registry().resolve(e.type_id)?.clone();
                        Some(BaselineResourceEntry {
                            kind,
                            count: u64::from(e.count),
                            bytes: e.bytes_opt(),
                        })
                    })
                    .collect();
                vm.baseline = Some(BaselineSnapshot::from_app_summary_and_resources(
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
            }
        }
        if vm.baseline.is_some() {
            let clear_lbl = match vm.lang {
                Language::Ru => "Сброс Baseline",
                Language::En => "Clear Baseline",
            };
            if ui.button(clear_lbl).clicked() {
                vm.clear_baseline();
            }
            let changed_lbl = match vm.lang {
                Language::Ru => "Только изменившиеся (Δ != 0)",
                Language::En => "Changed Only (Δ != 0)",
            };
            ui.checkbox(&mut vm.baseline_changed_only, changed_lbl);
        }

        let return_live_lbl = match vm.lang {
            Language::Ru => "Вернуться к Live",
            Language::En => "Return to Live",
        };
        if vm.selected_history_sequence.is_some()
            && ui
                .button(RichText::new(return_live_lbl).strong().color(pal.accent))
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

    // Sub-tabs (Overview / Visual Elements / XID Lifecycle RECORD).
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
        let rec_lbl = match vm.lang {
            Language::Ru => "Жизненный цикл XID (RECORD)",
            Language::En => "XID Lifecycle (RECORD)",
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
        if ui
            .selectable_label(vm.watch_sub_tab == AppWatchSubTab::RecordLifecycle, rec_lbl)
            .clicked()
        {
            vm.watch_sub_tab = AppWatchSubTab::RecordLifecycle;
        }
    });
    ui.separator();

    if vm.watch_sub_tab == AppWatchSubTab::VisualElements {
        super::visual_view::draw_visual_tab(ui, vm, client_id, pal, actions);
        return;
    }
    if vm.watch_sub_tab == AppWatchSubTab::RecordLifecycle {
        vm.visual.clear_textures();
        draw_record_lifecycle_tab(ui, vm, client_id, pal);
        return;
    }
    // Closing the visual tab releases all GPU textures (0 VRAM leaks in the inspector itself).
    vm.visual.clear_textures();

    let active = vm.active_record(&state.history);
    let Some((record, record_idx, is_pinned)) = active else {
        if let Some(ref err) = state.last_error {
            draw_error_banner(ui, err, vm.lang, vm.show_debug_drawer, pal);
        } else {
            let wait_lbl = match vm.lang {
                Language::Ru => "Сбор первого снимка…",
                Language::En => "Collecting initial watch snapshot…",
            };
            ui.label(RichText::new(wait_lbl).color(pal.text_muted));
        }
        return;
    };

    ScrollArea::vertical()
        .id_salt("app_watch_page_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // High-visibility post-exit orphan leak banner.
            let show_leaks_lbl = match vm.lang {
                Language::Ru => "Показать утекающие элементы",
                Language::En => "Show leaking elements",
            };
            if record.leak_status == LeakStatus::OrphanedLeak
                || record.process_status.is_orphaned_or_retained()
            {
                let orphan_title = match vm.lang {
                    Language::Ru => "ОСИРОТЕВШАЯ УТЕЧКА ПОСЛЕ ЗАВЕРШЕНИЯ",
                    Language::En => "ORPHANED POST-EXIT LEAK",
                };
                let orphan_body = match vm.lang {
                    Language::Ru => format!(
                        "Статус процесса: {} — {} объектов ({}) остаются в памяти оконного сервера!",
                        record.process_status.as_str(),
                        record.total_objects,
                        format_bytes_compact(record.total_estimated_bytes)
                    ),
                    Language::En => format!(
                        "Process status: {} — {} object(s) ({}) remain in display server memory!",
                        record.process_status.as_str(),
                        record.total_objects,
                        format_bytes_compact(record.total_estimated_bytes)
                    ),
                };
                Frame::new()
                    .fill(pal.orphaned_bg)
                    .stroke(Stroke::new(1.5_f32, pal.orphaned))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(orphan_title)
                                    .strong()
                                    .size(14.5)
                                    .color(pal.orphaned),
                            );
                            ui.label(orphan_body);
                            if ui.small_button(show_leaks_lbl).clicked() {
                                actions.open_visual_leaks = true;
                                vm.visual.filter = super::visual_vm::VisualFilter::Leaking;
                                vm.watch_sub_tab = AppWatchSubTab::VisualElements;
                            }
                        });
                    });
                ui.add_space(6.0);
            } else if record.leak_status == LeakStatus::SuspectedLeak {
                let suspected_title = match vm.lang {
                    Language::Ru => "ПОДОЗРЕНИЕ НА УТЕЧКУ",
                    Language::En => "SUSPECTED LEAK",
                };
                Frame::new()
                    .fill(pal.bg_card_alt)
                    .stroke(Stroke::new(1.2_f32, pal.suspected))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(
                                pal.suspected,
                                RichText::new(suspected_title).strong(),
                            );
                            if let Some(reason) = state.history.latest_leak_explanations().first() {
                                ui.label(reason);
                            }
                            if ui.small_button(show_leaks_lbl).clicked() {
                                actions.open_visual_leaks = true;
                                vm.visual.filter = super::visual_vm::VisualFilter::Leaking;
                                vm.watch_sub_tab = AppWatchSubTab::VisualElements;
                            }
                        });
                    });
                ui.add_space(6.0);
            }

            if let Some(ref note) = state.disconnect_note {
                let note_txt = match vm.lang {
                    Language::Ru => format!("Примечание: {note} — история сохранена для экспорта."),
                    Language::En => format!("Note: {note} — history preserved for export."),
                };
                ui.colored_label(pal.paused_badge, note_txt);
            }

            // KPI Cards strip (collapsible + responsive equal-width chip grid so all chips resize together).
            {
                let obj_delta = format!("{:+}", record.delta_total_objects);
                let obj_val = format!("{} ({obj_delta})", record.total_objects);
                let mem_delta = format_bytes_compact(record.delta_total_bytes.unsigned_abs());
                let mem_sign = if record.delta_total_bytes >= 0 {
                    "+"
                } else {
                    "-"
                };
                let mem_val = format!(
                    "{} ({mem_sign}{mem_delta})",
                    format_bytes_compact(record.total_estimated_bytes)
                );
                let ts_label = match (vm.lang, is_pinned) {
                    (Language::Ru, true) => "Закреплено @",
                    (Language::Ru, false) => "Последний @",
                    (Language::En, true) => "Pinned @",
                    (Language::En, false) => "Latest @",
                };
                let ts_val = record.local_timestamp();
                let ts_color = if is_pinned { pal.growing } else { pal.accent };
                let xid_info = state.last_server_info.as_ref().and_then(|srv| {
                    let xid = XidSpaceInfo::from_server_info(srv);
                    xid.client_pool_pct(record.total_objects).map(|pct| {
                        let color = if pct >= CLIENT_XID_CRITICAL_PCT {
                            pal.orphaned
                        } else if pct >= CLIENT_XID_WARNING_PCT {
                            pal.growing
                        } else {
                            pal.ok
                        };
                        let text = format!(
                            "{pct:.2}% ({} / {})",
                            format_number_spaced(record.total_objects),
                            format_number_spaced(xid.max_xids_per_client)
                        );
                        (text, color)
                    })
                });
                let (w_obj, w_mem, w_status, w_verdict, w_xid) = match vm.lang {
                    Language::Ru => ("Объекты", "Память", "Статус", "Вердикт", "Пул XID"),
                    Language::En => ("Objects", "Memory", "Status", "Verdict", "XID Pool"),
                };
                let mut chips = vec![
                    KpiChip::new(w_obj, &obj_val, pal.text_primary),
                    KpiChip::new(w_mem, &mem_val, pal.text_primary),
                    KpiChip::new(w_status, record.process_status.as_str(), pal.text_primary),
                    KpiChip::new(
                        w_verdict,
                        record.leak_status.as_str(),
                        pal.leak_color(record.leak_status),
                    ),
                    KpiChip::new(ts_label, &ts_val, ts_color),
                ];
                if let Some((ref xid_text, xid_color)) = xid_info {
                    chips.push(KpiChip::new(w_xid, xid_text, xid_color));
                }
                let kpi_title = match vm.lang {
                    Language::Ru => "Метрики",
                    Language::En => "Summary Metrics",
                };
                draw_collapsible_block(ui, vm, "watch_kpi", kpi_title, pal, pal.border, |ui| {
                    draw_kpi_chip_grid(ui, pal, &chips);
                });
            }

            if record.gpu_dmabuf_fd_count > 0
                || record.gpu_unique_dmabuf_bytes > 0
                || record.gpu_drm_vram_bytes > 0
                || record.gpu_drm_gtt_bytes > 0
                || record.gpu_drm_system_bytes > 0
                || display_inspector_core::is_synthetic_wayland_client_id(record.meta.client_id)
            {
                ui.add_space(4.0);
                let dmabuf_val = format!(
                    "{} ({})",
                    record.gpu_dmabuf_fd_count,
                    format_bytes_compact(record.gpu_unique_dmabuf_bytes)
                );
                let vram_val = format_bytes_compact(record.gpu_drm_vram_bytes);
                let gtt_val = format_bytes_compact(record.gpu_drm_gtt_bytes);
                let sys_val = format_bytes_compact(record.gpu_drm_system_bytes);
                let mut gpu_chips = vec![KpiChip::new("DMA-BUF FDs", &dmabuf_val, pal.text_primary)];
                if record.gpu_drm_vram_bytes > 0
                    || record.gpu_drm_gtt_bytes > 0
                    || record.gpu_drm_system_bytes > 0
                {
                    gpu_chips.push(KpiChip::new("DRM VRAM", &vram_val, pal.text_primary));
                    gpu_chips.push(KpiChip::new("DRM GTT", &gtt_val, pal.text_primary));
                    gpu_chips.push(KpiChip::new("DRM System", &sys_val, pal.text_primary));
                }
                let wayland_note = match vm.lang {
                    Language::Ru => {
                        "[Wayland] Нативный клиент (без X11 XID; мониторинг через /proc)"
                    }
                    Language::En => {
                        "[Wayland] Native client (no X11 XIDs; monitoring via /proc)"
                    }
                };
                draw_collapsible_block(
                    ui,
                    vm,
                    "watch_gpu",
                    "GPU / DRM / DMA-BUF",
                    pal,
                    pal.border,
                    |ui| {
                        if display_inspector_core::is_synthetic_wayland_client_id(
                            record.meta.client_id,
                        ) {
                            ui.label(
                                RichText::new(wayland_note)
                                    .small()
                                    .color(pal.accent),
                            );
                            ui.add_space(3.0);
                        }
                        draw_kpi_chip_grid(ui, pal, &gpu_chips);
                    },
                );
            }

            ui.add_space(6.0);

            // Keep running peak counters up-to-date while a Baseline is active in AppWatch.
            if let (Some(base), Some(latest)) = (vm.baseline.as_mut(), state.history.latest()) {
                if base.app.is_some() {
                    let counts: Vec<_> = latest
                        .resources
                        .iter()
                        .filter_map(|e| {
                            let kind = state.history.registry().resolve(e.type_id)?.clone();
                            Some((kind, u64::from(e.count)))
                        })
                        .collect();
                    base.observe_app_sample(
                        latest.total_objects,
                        latest.total_estimated_bytes,
                        &counts,
                    );
                }
            }

            let app_diff = vm.baseline.as_ref().and_then(|base| {
                base.app.as_ref()?;
                let latest = state.history.latest()?;
                let rows: Vec<ResourceBreakdownRow> = latest
                    .resources
                    .iter()
                    .filter_map(|e| {
                        let kind = state.history.registry().resolve(e.type_id)?.clone();
                        Some(ResourceBreakdownRow {
                            kind,
                            count: u64::from(e.count),
                            bytes: e.bytes_opt(),
                            delta_count: 0,
                            delta_bytes: None,
                        })
                    })
                    .collect();
                Some(base.diff_app_counts(
                    latest.total_objects,
                    latest.total_estimated_bytes,
                    &rows,
                ))
            });

            if let (Some(base), Some(diff)) = (vm.baseline.as_ref(), app_diff.as_ref()) {
                let elapsed = base.format_elapsed(current_unix_secs());
                let base_title = match vm.lang {
                    Language::Ru => format!(
                        "Baseline: {} (прошло: {elapsed}) | База: {} | Пик: {} | Текущее: {} | Итог Δ: {}",
                        diff.baseline_timestamp,
                        diff.base_total_objects,
                        diff.peak_total_objects,
                        diff.current_total_objects,
                        format_signed_i64(diff.net_delta_objects),
                    ),
                    Language::En => format!(
                        "Baseline: {} (elapsed: {elapsed}) | Base: {} | Peak: {} | Current: {} | Net Δ: {}",
                        diff.baseline_timestamp,
                        diff.base_total_objects,
                        diff.peak_total_objects,
                        diff.current_total_objects,
                        format_signed_i64(diff.net_delta_objects),
                    ),
                };
                let border = pal.accent.gamma_multiply(0.55);
                let changed_only = vm.baseline_changed_only;
                let headers: [&str; 6] = match vm.lang {
                    Language::Ru => ["Ресурс", "База", "Пик", "Текущее", "Итог Δ", "% Δ"],
                    Language::En => ["Resource", "Base", "Peak", "Current", "Net Δ", "% Δ"],
                };
                draw_collapsible_block(ui, vm, "watch_baseline", &base_title, pal, border, |ui| {
                    let diff_rows = diff.filtered_rows(changed_only);
                    if !diff_rows.is_empty() {
                        use super::table::ColumnAlign;
                        const DIFF_COLS: &[ColumnSpec] = &[
                            ColumnSpec::flex("res", 90.0, None, 2.0, ColumnAlign::Left),
                            ColumnSpec::fixed("base", 54.0, ColumnAlign::Right),
                            ColumnSpec::fixed("peak", 54.0, ColumnAlign::Right),
                            ColumnSpec::fixed("cur", 58.0, ColumnAlign::Right),
                            ColumnSpec::fixed("net", 64.0, ColumnAlign::Right),
                            ColumnSpec::fixed("pct", 64.0, ColumnAlign::Right),
                        ];
                        let d_avail = ui.available_width().max(240.0);
                        let d_widths =
                            solve_column_widths(d_avail, DIFF_COLS, BREAKDOWN_TABLE_PARAMS);
                        let d_hdr_style = RowStyle::flat(pal.bg_card_alt, 2);
                        draw_table_header(
                            ui,
                            d_avail,
                            &d_widths,
                            DIFF_COLS,
                            BREAKDOWN_TABLE_PARAMS,
                            d_hdr_style,
                            |ui, col_idx, _| {
                                if let Some(title) = headers.get(col_idx) {
                                    ui.label(
                                        RichText::new(*title)
                                            .small()
                                            .strong()
                                            .color(pal.text_muted),
                                    );
                                }
                            },
                        );
                        for row in diff_rows {
                            let delta_col = if row.unreclaimed_growth {
                                pal.growing
                            } else if row.net_delta < 0 {
                                pal.ok
                            } else {
                                pal.text_muted
                            };
                            draw_table_row(
                                ui,
                                d_avail,
                                &d_widths,
                                DIFF_COLS,
                                BREAKDOWN_TABLE_PARAMS,
                                RowStyle::flat(Color32::TRANSPARENT, 2),
                                |ui, col_idx, _| match col_idx {
                                    0 => {
                                        ui.label(RichText::new(row.kind.as_str()).small());
                                    }
                                    1 => {
                                        ui.label(
                                            RichText::new(row.base_count.to_string())
                                                .monospace()
                                                .small(),
                                        );
                                    }
                                    2 => {
                                        ui.label(
                                            RichText::new(row.peak_count.to_string())
                                                .monospace()
                                                .small(),
                                        );
                                    }
                                    3 => {
                                        ui.label(
                                            RichText::new(row.current_count.to_string())
                                                .monospace()
                                                .small(),
                                        );
                                    }
                                    4 => {
                                        ui.label(
                                            RichText::new(format_signed_i64(row.net_delta))
                                                .monospace()
                                                .small()
                                                .color(delta_col),
                                        );
                                    }
                                    5 => {
                                        ui.label(
                                            RichText::new(format_delta_pct(row.delta_pct))
                                                .monospace()
                                                .small()
                                                .color(delta_col),
                                        );
                                    }
                                    _ => {}
                                },
                            );
                        }
                    }
                });
                ui.add_space(6.0);
            }

            let baseline_marker = vm
                .baseline
                .as_ref()
                .and_then(|b| b.app.as_ref().map(|a| (b.sequence_no, a.total_objects)));

            // Responsive Inspect page layout:
            // - Wide / full window (>= INSPECT_SIDE_BY_SIDE_MIN_WIDTH_PT):
            //     Resource Breakdown (left) and History (right) side by side, Plot full-width below.
            // - Narrow / minimized window (< INSPECT_SIDE_BY_SIDE_MIN_WIDTH_PT):
            //     Resource Breakdown, then History, then Plot directly under History.
            const INSPECT_SIDE_BY_SIDE_MIN_WIDTH_PT: f32 = 1080.0;
            let content_w = ui.available_width().max(240.0);
            if content_w >= INSPECT_SIDE_BY_SIDE_MIN_WIDTH_PT {
                let col_gap = 10.0_f32;
                let usable_w = (content_w - col_gap).max(200.0);
                let left_w = (usable_w * 0.44).clamp(440.0, usable_w * 0.50);
                let right_w = (usable_w - left_w).max(200.0);
                let history_resp = ui
                    .horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = col_gap;
                        ui.allocate_ui_with_layout(
                            egui::vec2(left_w, 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_min_width(left_w);
                                ui.set_max_width(left_w);
                                draw_watch_breakdown_block(
                                    ui,
                                    vm,
                                    state,
                                    record,
                                    record_idx,
                                    is_pinned,
                                    pal,
                                );
                            },
                        );
                        ui.allocate_ui_with_layout(
                            egui::vec2(right_w, 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_min_width(right_w);
                                ui.set_max_width(right_w);
                                draw_watch_history_block(
                                    ui,
                                    vm,
                                    state,
                                    watch_state,
                                    log_buffer,
                                    pal,
                                    actions,
                                )
                            },
                        )
                        .inner
                    })
                    .inner;
                if vm.scroll_to_history_requested {
                    history_resp.scroll_to_me(Some(egui::Align::TOP));
                    vm.scroll_to_history_requested = false;
                }
            } else {
                draw_watch_breakdown_block(ui, vm, state, record, record_idx, is_pinned, pal);
                ui.add_space(6.0);
                let history_resp = draw_watch_history_block(
                    ui,
                    vm,
                    state,
                    watch_state,
                    log_buffer,
                    pal,
                    actions,
                );
                if vm.scroll_to_history_requested {
                    history_resp.scroll_to_me(Some(egui::Align::TOP));
                    vm.scroll_to_history_requested = false;
                }
            }

            ui.add_space(8.0);

            // Plot is ALWAYS placed under History (both wide and minimized modes) and is collapsible.
            let plot_title = match vm.lang {
                Language::Ru => "График ресурсов (клик по точке закрепляет снимок)",
                Language::En => "Resource Plot (click a point to pin snapshot)",
            };
            let selected_seq = vm.selected_history_sequence;
            let enabled_series = vm.enabled_series.clone();
            let mut clicked_plot_seq = None;
            let plot_lang = vm.lang;
            draw_collapsible_block(ui, vm, "watch_plot", plot_title, pal, pal.border, |ui| {
                clicked_plot_seq = draw_multi_series_plot(
                    ui,
                    &state.history,
                    state.generation,
                    &enabled_series,
                    selected_seq,
                    baseline_marker,
                    plot_lang,
                    pal,
                    plot_cache,
                );
            });
            if let Some(clicked_seq) = clicked_plot_seq {
                vm.pin_history_sequence(clicked_seq, &state.history);
            }
        });
}

fn draw_record_lifecycle_tab(ui: &mut Ui, vm: &mut GuiViewModel, client_id: u32, pal: Palette) {
    use super::table::{
        draw_table_header, draw_table_row, solve_column_widths, ColumnAlign, ColumnSpec, RowStyle,
        TableLayoutParams,
    };
    use display_inspector_core::{ConnectionTarget, RecordSession, TraceEventKind};

    const UNFREED_COLS: &[ColumnSpec] = &[
        ColumnSpec::fixed("xid", 94.0, ColumnAlign::Left),
        ColumnSpec::flex("type", 76.0, Some(120.0), 1.0, ColumnAlign::Left),
        ColumnSpec::flex("request", 120.0, None, 2.0, ColumnAlign::Left),
        ColumnSpec::fixed("created", 142.0, ColumnAlign::Left),
        ColumnSpec::fixed("age", 64.0, ColumnAlign::Right),
        ColumnSpec::fixed("status", 96.0, ColumnAlign::Center),
    ];
    const EVENT_COLS: &[ColumnSpec] = &[
        ColumnSpec::fixed("seq", 52.0, ColumnAlign::Right),
        ColumnSpec::fixed("time", 142.0, ColumnAlign::Left),
        ColumnSpec::flex("kind", 96.0, Some(136.0), 1.0, ColumnAlign::Left),
        ColumnSpec::flex("request", 120.0, None, 2.0, ColumnAlign::Left),
        ColumnSpec::fixed("xid", 94.0, ColumnAlign::Left),
        ColumnSpec::flex("type", 76.0, Some(120.0), 1.0, ColumnAlign::Left),
    ];
    const PARAMS: TableLayoutParams = TableLayoutParams {
        col_gap: 6.0,
        frame_h_margin: 6.0,
        reserve_scrollbar: true,
    };

    let (is_running, snapshot) = vm
        .record_session
        .lock()
        .ok()
        .map(|guard| {
            if let Some(ref rec) = *guard {
                (rec.is_running(), Some(rec.snapshot()))
            } else {
                (false, None)
            }
        })
        .unwrap_or((false, None));

    ui.horizontal_wrapped(|ui| {
        let btn_lbl = if is_running {
            match vm.lang {
                Language::Ru => "■ Остановить XID Trace",
                Language::En => "■ Stop XID Trace",
            }
        } else {
            match vm.lang {
                Language::Ru => "● Запустить XID Trace (RECORD)",
                Language::En => "● Start XID Trace (RECORD)",
            }
        };
        if ui
            .button(RichText::new(btn_lbl).strong().color(if is_running {
                pal.orphaned
            } else {
                pal.accent
            }))
            .clicked()
        {
            if is_running {
                vm.stop_record_trace();
                vm.record_last_error = None;
            } else {
                let target = ConnectionTarget {
                    display: vm.active_display_spec.clone(),
                    ..ConnectionTarget::default()
                };
                match RecordSession::start(&target, client_id) {
                    Ok(session) => {
                        vm.record_last_error = None;
                        if let Ok(mut guard) = vm.record_session.lock() {
                            *guard = Some(session);
                        }
                    }
                    Err(err) => {
                        vm.record_last_error = Some(err.to_string());
                    }
                }
            }
        }

        let sort_lbl = match (vm.lang, vm.record_sort_age_desc) {
            (Language::Ru, true) => "Возраст ↓",
            (Language::Ru, false) => "Возраст ↑",
            (Language::En, true) => "Age ↓",
            (Language::En, false) => "Age ↑",
        };
        if ui.small_button(sort_lbl).clicked() {
            vm.record_sort_age_desc = !vm.record_sort_age_desc;
        }
    });

    if let Some(ref err) = vm.record_last_error {
        ui.add_space(4.0);
        Frame::new()
            .fill(pal.orphaned_bg)
            .stroke(Stroke::new(1.0_f32, pal.orphaned))
            .corner_radius(4.0)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.label(
                    RichText::new(format!("RECORD unavailable: {err}"))
                        .color(pal.orphaned)
                        .strong(),
                );
            });
    }

    ui.add_space(6.0);
    let Some(mut snap) = snapshot else {
        let hint = match vm.lang {
            Language::Ru => {
                "Перехват X11 RECORD выключен (opt-in). Нажмите «Запустить XID Trace», чтобы видеть конкретные Create*/Free* запросы и возраст неосвобождённых XID."
            }
            Language::En => {
                "X11 RECORD tracing is opt-in and currently stopped. Click 'Start XID Trace' to capture Create*/Free* requests and unfreed XID ages."
            }
        };
        ui.label(RichText::new(hint).color(pal.text_muted));
        return;
    };

    if !vm.record_sort_age_desc {
        snap.active_xids
            .sort_by(|a, b| a.age_secs.cmp(&b.age_secs).then_with(|| a.xid.cmp(&b.xid)));
    }

    ui.label(
        RichText::new(format!(
            "Tracked since {} | Active unfreed: {} | Events: {} (created={}, freed={}, pre_existing={}, overflow={}, malformed={})",
            snap.tracked_since,
            snap.active_xids.len(),
            snap.total_events,
            snap.created_count,
            snap.freed_count,
            snap.freed_pre_existing_count,
            snap.overflow_dropped_count,
            snap.malformed_packets_count
        ))
        .small()
        .color(pal.text_muted),
    );
    if let Some(ref err) = snap.error {
        ui.label(RichText::new(err).small().color(pal.growing));
    }

    ScrollArea::vertical()
        .id_salt("record_lifecycle_page_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let avail = ui.available_width();
            let unfreed_widths = solve_column_widths(avail, UNFREED_COLS, PARAMS);

            ui.add_space(4.0);
            ui.label(
                RichText::new(match vm.lang {
                    Language::Ru => format!("Неосвобождённые XID ({})", snap.active_xids.len()),
                    Language::En => format!("Unfreed XIDs ({})", snap.active_xids.len()),
                })
                .strong(),
            );
            let hdr_labels: &[&str] = match vm.lang {
                Language::Ru => &["XID", "Тип", "Запрос", "Создан", "Возраст", "Статус"],
                Language::En => &["XID", "Type", "Request", "Created", "Age", "Status"],
            };
            draw_table_header(
                ui,
                avail,
                &unfreed_widths,
                UNFREED_COLS,
                PARAMS,
                RowStyle::flat(pal.bg_card_alt, 3),
                |ui, col, _| {
                    let lbl = hdr_labels.get(col).copied().unwrap_or("");
                    ui.label(RichText::new(lbl).small().strong().color(pal.text_muted));
                },
            );
            for (idx, entry) in snap.active_xids.iter().take(200).enumerate() {
                let bg = if idx % 2 == 0 {
                    pal.bg_card
                } else {
                    pal.bg_card_alt
                };
                let xid_s = format_client_id(entry.xid);
                let age_s = format!("{}s", entry.age_secs);
                let cells: [&str; 6] = [
                    &xid_s,
                    entry.resource_kind.as_str(),
                    entry.request_name,
                    &entry.created_at_display,
                    &age_s,
                    entry.status.as_str(),
                ];
                draw_table_row(
                    ui,
                    avail,
                    &unfreed_widths,
                    UNFREED_COLS,
                    PARAMS,
                    RowStyle::flat(bg, 2),
                    |ui, col, _| {
                        let txt = cells.get(col).copied().unwrap_or("");
                        ui.label(RichText::new(txt).small().color(pal.text_primary));
                    },
                );
            }

            ui.add_space(10.0);
            ui.label(
                RichText::new(match vm.lang {
                    Language::Ru => {
                        format!("Лента запросов (новейшие сверху: {})", snap.events.len())
                    }
                    Language::En => {
                        format!("Live Request Feed (newest first: {})", snap.events.len())
                    }
                })
                .strong(),
            );
            let ev_widths = solve_column_widths(avail, EVENT_COLS, PARAMS);
            let ev_hdr: &[&str] = match vm.lang {
                Language::Ru => &["#", "Время", "Событие", "Запрос", "XID", "Тип"],
                Language::En => &["#", "Time", "Kind", "Request", "XID", "Type"],
            };
            draw_table_header(
                ui,
                avail,
                &ev_widths,
                EVENT_COLS,
                PARAMS,
                RowStyle::flat(pal.bg_card_alt, 3),
                |ui, col, _| {
                    let lbl = ev_hdr.get(col).copied().unwrap_or("");
                    ui.label(RichText::new(lbl).small().strong().color(pal.text_muted));
                },
            );
            for (idx, ev) in snap.events.iter().take(200).enumerate() {
                let bg = if idx % 2 == 0 {
                    pal.bg_card
                } else {
                    pal.bg_card_alt
                };
                let fg = match ev.kind {
                    TraceEventKind::Created => pal.growing,
                    TraceEventKind::Freed => pal.ok,
                    TraceEventKind::FreedPreExisting => pal.text_muted,
                    TraceEventKind::OverflowDropped => pal.orphaned,
                };
                let seq_s = ev.seq.to_string();
                let xid_s = format_client_id(ev.xid);
                let cells: [&str; 6] = [
                    &seq_s,
                    &ev.timestamp_display,
                    ev.kind.as_str(),
                    ev.request_name,
                    &xid_s,
                    ev.resource_kind.as_str(),
                ];
                draw_table_row(
                    ui,
                    avail,
                    &ev_widths,
                    EVENT_COLS,
                    PARAMS,
                    RowStyle::flat(bg, 2),
                    |ui, col, _| {
                        let txt = cells.get(col).copied().unwrap_or("");
                        ui.label(RichText::new(txt).small().color(fg));
                    },
                );
            }
        });
}

fn draw_watch_breakdown_block(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    state: &SharedGuiState,
    record: &display_inspector_core::TickRecord,
    record_idx: usize,
    is_pinned: bool,
    pal: Palette,
) {
    let title = match (vm.lang, is_pinned) {
        (Language::Ru, true) => format!(
            "Разбивка ресурсов — закреплён снимок #{}",
            record.sequence_no
        ),
        (Language::Ru, false) => {
            "Разбивка ресурсов — live (отметьте флажки для графика)".to_owned()
        }
        (Language::En, true) => {
            format!("Resource Breakdown — pinned record #{}", record.sequence_no)
        }
        (Language::En, false) => "Resource Breakdown — live (toggle checkboxes to plot)".to_owned(),
    };
    let total_obj_denom = record.total_objects.max(1) as f64;
    let expanded = vm.is_block_expanded("watch_breakdown");
    let arrow = if expanded { "▼" } else { "▶" };
    let avail_w = ui.available_width().max(160.0);
    let inner_w = (avail_w - 18.0).max(120.0);

    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            if ui
                .add(
                    egui::Button::new(RichText::new(format!("{arrow}  {title}")).strong())
                        .frame(false),
                )
                .clicked()
            {
                vm.toggle_block("watch_breakdown");
            }
            if !expanded {
                return;
            }
            ui.add_space(4.0);
            // Built-in series toggles.
            ui.horizontal_wrapped(|ui| {
                let (total_lbl, mem_lbl) = match vm.lang {
                    Language::Ru => ("График: всего объектов", "График: оц. память (KiB)"),
                    Language::En => ("Plot: Total Objects", "Plot: Est. Mem (KiB)"),
                };
                let mut total_on = vm.enabled_series.contains(&ChartSeriesKey::TotalObjects);
                if ui.checkbox(&mut total_on, total_lbl).changed() {
                    vm.toggle_series(ChartSeriesKey::TotalObjects);
                }
                let mut mem_on = vm.enabled_series.contains(&ChartSeriesKey::MemoryKiB);
                if ui.checkbox(&mut mem_on, mem_lbl).changed() {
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
                    let label = match (vm.lang, col_idx) {
                        (Language::Ru, 0) => "Граф.",
                        (Language::Ru, 1) => "Ресурс",
                        (Language::Ru, 2) => "Кол-во",
                        (Language::Ru, 3) => "Байты",
                        (Language::Ru, 4) => "Δ 1 с",
                        (Language::Ru, 5) => "Δ сесс.",
                        (Language::Ru, 6) => "% об.",
                        (Language::En, 0) => "Plot",
                        (Language::En, 1) => "Resource",
                        (Language::En, 2) => "Count",
                        (Language::En, 3) => "Bytes",
                        (Language::En, 4) => "Δ 1s",
                        (Language::En, 5) => "Δ Sess",
                        (Language::En, 6) => "% Obj",
                        _ => "",
                    };
                    ui.label(RichText::new(label).strong().small());
                },
            );

            let render_breakdown_rows = |ui: &mut Ui, vm: &mut GuiViewModel| {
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
                                if ui.add(egui::Checkbox::without_text(&mut plotted)).changed() {
                                    vm.toggle_series(key);
                                }
                            }
                            1 => {
                                let hover_info = resource_type_hover_info(label, vm.lang);
                                ui.add(egui::Label::new(label).wrap())
                                    .on_hover_text(hover_info);
                            }
                            2 => {
                                ui.label(
                                    RichText::new(entry.count.to_string()).monospace().small(),
                                );
                            }
                            3 => {
                                ui.label(RichText::new(&bytes_str).monospace().small());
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
                                ui.label(RichText::new(format!("{pct:.1}%")).monospace().small());
                            }
                            _ => {}
                        },
                    );
                }
            };

            // Avoid nested scrollbars completely whenever resource rows fit within the
            // right-hand History panel's 20-row visible budget.
            if record.resources.len() <= MIN_VISIBLE_HISTORY_ROWS {
                render_breakdown_rows(ui, vm);
            } else {
                let bd_max_h = history_viewport_height(21.0);
                let bd_scroll_out = ScrollArea::vertical()
                    .id_salt("breakdown_scroll")
                    .max_height(bd_max_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        render_breakdown_rows(ui, vm);
                    });
                isolate_inner_scroll_wheel(
                    ui,
                    bd_scroll_out.inner_rect,
                    bd_scroll_out.content_size.y,
                );
            }
        });
}

fn draw_watch_history_block(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    state: &SharedGuiState,
    watch_state: &WatchState,
    log_buffer: &DebugLogBuffer,
    pal: Palette,
    actions: &mut ViewActions,
) -> egui::Response {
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
    let expanded = vm.is_block_expanded("watch_history");
    let arrow = if expanded { "▼" } else { "▶" };
    let avail_w = ui.available_width().max(160.0);
    let inner_w = (avail_w - 18.0).max(120.0);

    let history_card_resp = Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            ui.horizontal_wrapped(|ui| {
                let heading = match vm.lang {
                    Language::Ru => {
                        if vm.hide_unchanged {
                            format!(
                                "{arrow}  История (показано {visible_len} / {total_len}, скрыто {hidden_count})"
                            )
                        } else {
                            format!("{arrow}  История (новые сверху: {total_len})")
                        }
                    }
                    Language::En => {
                        if vm.hide_unchanged {
                            format!(
                                "{arrow}  History (changed: {visible_len} / {total_len}, hidden: {hidden_count})"
                            )
                        } else {
                            format!("{arrow}  History (newest first: {total_len})")
                        }
                    }
                };
                if ui
                    .add(egui::Button::new(RichText::new(heading).strong()).frame(false))
                    .clicked()
                {
                    vm.toggle_block("watch_history");
                }

                if !expanded {
                    return;
                }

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
                        Language::Ru => {
                            "Вернуться к новейшей записи вверху истории и возобновить Live-обновление"
                        }
                        Language::En => {
                            "Scroll history table back to the newest record and resume Live updates"
                        }
                    })
                    .clicked()
                {
                    vm.history_scroll_to_top_requested = true;
                    vm.return_to_live();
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

            if !expanded {
                return;
            }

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
                ThemeMode::Dark => pal.accent.gamma_multiply(0.14),
                ThemeMode::Light => pal.accent.gamma_multiply(0.12),
            };
            let selected_hover_tint = pal.accent.gamma_multiply(0.28);
            let placeholder_hint = match (vm.lang, vm.hide_unchanged, watch_state) {
                (Language::Ru, true, _) => "Скрыто фильтром без изменений",
                (Language::En, true, _) => "Filtered by unchanged toggle",
                (Language::Ru, false, WatchState::Active) => "Ожидание следующего тика (1с)…",
                (Language::En, false, WatchState::Active) => "Waiting for next 1s sample…",
                (Language::Ru, false, WatchState::PausedByUser) => "Мониторинг на паузе",
                (Language::En, false, WatchState::PausedByUser) => "Watch paused",
                (Language::Ru, false, WatchState::PausedDisconnected { .. }) => {
                    "Соединение разорвано"
                }
                (Language::En, false, WatchState::PausedDisconnected { .. }) => "Disconnected",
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

            let hist_scroll_out =
                hist_scroll.show_rows(ui, hist_row_height, display_rows, |ui, range| {
                for vis_idx in range {
                    if vis_idx >= visible_len {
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
                            |ui, col_idx, _spec| {
                                ui.style_mut().interaction.selectable_labels = false;
                                match col_idx {
                                    0 => {
                                        ui.label(
                                            RichText::new("·").monospace().small().color(muted),
                                        );
                                    }
                                    6 if vis_idx == visible_len => {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(placeholder_hint)
                                                    .small()
                                                    .italics()
                                                    .color(pal.text_muted),
                                            )
                                            .truncate()
                                            .selectable(false),
                                        );
                                    }
                                    _ => {
                                        ui.label(
                                            RichText::new("—").monospace().small().color(muted),
                                        );
                                    }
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
                    let is_selected = vm.selected_history_sequence == Some(rec.sequence_no)
                        || (vm.selected_history_sequence.is_none() && idx == 0);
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
                        pal.accent.gamma_multiply(0.20)
                    } else if vis_idx % 2 == 0 {
                        Color32::TRANSPARENT
                    } else {
                        pal.bg_card_alt.gamma_multiply(0.45)
                    };
                    let r_style = RowStyle {
                        fill: bg,
                        hover_fill: Some(if is_selected {
                            selected_hover_tint
                        } else {
                            hover_tint
                        }),
                        stroke: if is_selected {
                            Stroke::new(1.0_f32, pal.accent.gamma_multiply(0.55))
                        } else {
                            Stroke::NONE
                        },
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
                        |ui, col_idx, _spec| {
                            ui.style_mut().interaction.selectable_labels = false;
                            match col_idx {
                                0 => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(rec.sequence_no.to_string())
                                                .monospace()
                                                .small(),
                                        )
                                        .truncate()
                                        .selectable(false),
                                    );
                                }
                                1 => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&ts_label).monospace().small(),
                                        )
                                        .truncate()
                                        .selectable(false),
                                    );
                                }
                                2 => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(rec.process_status.as_str()).small(),
                                        )
                                        .truncate()
                                        .selectable(false),
                                    );
                                }
                                3 => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(rec.total_objects.to_string())
                                                .monospace()
                                                .small(),
                                        )
                                        .truncate()
                                        .selectable(false),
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
                                        .truncate()
                                        .selectable(false),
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
                                        .truncate()
                                        .selectable(false),
                                    );
                                }
                                6 => {
                                    let lbl = ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(&events_text)
                                                    .small()
                                                    .color(pal.text_muted),
                                            )
                                            .truncate()
                                            .selectable(false)
                                            .sense(egui::Sense::hover()),
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                                    if events_text != "—" {
                                        lbl.on_hover_text(&events_text);
                                    }
                                }
                                _ => {}
                            }
                        },
                    )
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);

                    if resp.clicked() {
                        if idx == 0 {
                            vm.return_to_live();
                        } else {
                            vm.pin_history_sequence(rec.sequence_no, &state.history);
                        }
                    }
                }
            });
            isolate_inner_scroll_wheel(
                ui,
                hist_scroll_out.inner_rect,
                hist_scroll_out.content_size.y,
            );
        });

    history_card_resp.response
}

/// Returns bilingual on-hover documentation for an X11/XRes resource type name.
fn resource_type_hover_info(name: &str, lang: Language) -> String {
    let key = name.trim().to_ascii_uppercase();
    match (lang, key.as_str()) {
        (Language::En, "WINDOW") => concat!(
            "Window — X11 rectangular drawing/event surface on screen (top-level or child widget).\n",
            "Created by: CreateWindow (XCreateWindow / XCreateSimpleWindow / xcb_create_window)\n",
            "Cleared by: DestroyWindow / DestroySubwindows (auto-freed on disconnect unless retained)\n",
            "Tip: Growing count usually means unclosed child widgets, menus, or helper windows."
        )
        .to_owned(),
        (Language::Ru, "WINDOW") => concat!(
            "Window (Окно) — прямоугольная поверхность отрисовки и событий в X11 (верхнего уровня или дочерняя).\n",
            "Создаётся: CreateWindow (XCreateWindow / XCreateSimpleWindow / xcb_create_window)\n",
            "Освобождается: DestroyWindow / DestroySubwindows (освобождается при отключении клиента)\n",
            "Совет: рост обычно означает незакрытые дочерние окна, меню или виджеты."
        )
        .to_owned(),
        (Language::En, "PIXMAP") => concat!(
            "Pixmap — off-screen server-side image buffer (icons, backing stores, double buffers, textures).\n",
            "Created by: CreatePixmap (XCreatePixmap / xcb_create_pixmap / Render/Composite helpers)\n",
            "Cleared by: FreePixmap (XFreePixmap / xcb_free_pixmap)\n",
            "Tip: One of the heaviest memory leak sources; large width×height×depth buffers stay in RAM/VRAM."
        )
        .to_owned(),
        (Language::Ru, "PIXMAP") => concat!(
            "Pixmap — внеэкранный буфер изображения на стороне X-сервера (иконки, буферы, текстуры).\n",
            "Создаётся: CreatePixmap (XCreatePixmap / xcb_create_pixmap)\n",
            "Освобождается: FreePixmap (XFreePixmap / xcb_free_pixmap)\n",
            "Совет: один из самых тяжёлых видов утечек — крупные буферы занимают много RAM/VRAM."
        )
        .to_owned(),
        (Language::En, "GC") => concat!(
            "GC (Graphics Context) — server-side drawing state (colors, line width, clip mask, stipple, font).\n",
            "Created by: CreateGC (XCreateGC / xcb_create_gc)\n",
            "Cleared by: FreeGC (XFreeGC / xcb_free_gc)\n",
            "Tip: Most toolkits reuse a few GCs; monotonic growth signals a missing FreeGC in draw paths."
        )
        .to_owned(),
        (Language::Ru, "GC") => concat!(
            "GC (Графический контекст) — состояние отрисовки на сервере (цвета, линии, маски отсечения, шрифт).\n",
            "Создаётся: CreateGC (XCreateGC / xcb_create_gc)\n",
            "Освобождается: FreeGC (XFreeGC / xcb_free_gc)\n",
            "Совет: обычно переиспользуется; постоянный рост означает пропущенный FreeGC при отрисовке."
        )
        .to_owned(),
        (Language::En, "FONT") => concat!(
            "Font — core X11 server-side bitmap font handle (legacy XLFD fonts).\n",
            "Created by: OpenFont (XLoadFont / XLoadQueryFont / xcb_open_font)\n",
            "Cleared by: CloseFont (XUnloadFont / XFreeFont / xcb_close_font)\n",
            "Tip: Modern apps mostly use client-side FreeType/Fontconfig + XRender GlyphSets instead."
        )
        .to_owned(),
        (Language::Ru, "FONT") => concat!(
            "Font — классический растровый шрифт на стороне X-сервера (XLFD).\n",
            "Создаётся: OpenFont (XLoadFont / XLoadQueryFont / xcb_open_font)\n",
            "Освобождается: CloseFont (XUnloadFont / XFreeFont / xcb_close_font)\n",
            "Совет: современные приложения чаще используют FreeType/Fontconfig + XRender GlyphSet."
        )
        .to_owned(),
        (Language::En, "CURSOR") => concat!(
            "Cursor — mouse pointer shape/animation resource bound to windows.\n",
            "Created by: CreateCursor / CreateGlyphCursor / XRender CreateCursor / CreateAnimCursor\n",
            "Cleared by: FreeCursor (XFreeCursor / xcb_free_cursor)\n",
            "Tip: Very common leak in UI loops that recreate themed/animated cursors without freeing old ones."
        )
        .to_owned(),
        (Language::Ru, "CURSOR") => concat!(
            "Cursor — ресурс указателя мыши (форма/анимация), привязываемый к окнам.\n",
            "Создаётся: CreateCursor / CreateGlyphCursor / XRender CreateCursor / CreateAnimCursor\n",
            "Освобождается: FreeCursor (XFreeCursor / xcb_free_cursor)\n",
            "Совет: частая утечка при повторном создании курсоров без вызова FreeCursor."
        )
        .to_owned(),
        (Language::En, "COLORMAP") => concat!(
            "Colormap — color lookup table mapping pixel values to RGB colors.\n",
            "Created by: CreateColormap (XCreateColormap / xcb_create_colormap)\n",
            "Cleared by: FreeColormap (XFreeColormap / xcb_free_colormap)\n",
            "Tip: Usually 1–2 per app on TrueColor visuals; growth indicates leaking visual/GLX setups."
        )
        .to_owned(),
        (Language::Ru, "COLORMAP") => concat!(
            "Colormap — таблица соответствия значений пикселей цветам RGB.\n",
            "Создаётся: CreateColormap (XCreateColormap / xcb_create_colormap)\n",
            "Освобождается: FreeColormap (XFreeColormap / xcb_free_colormap)\n",
            "Совет: в TrueColor обычно 1–2 на приложение; рост указывает на утечку при создании visual/GLX."
        )
        .to_owned(),
        (Language::En, "PICTURE") => concat!(
            "Picture — XRender compositing object wrapping a Window or Pixmap with alpha/filter/transform.\n",
            "Created by: Render CreatePicture (XRenderCreatePicture / xcb_render_create_picture)\n",
            "Cleared by: Render FreePicture (XRenderFreePicture / xcb_render_free_picture)\n",
            "Tip: Heavily used by Cairo/GTK/Qt/compositors; leaking Pictures often traps backing Pixmaps too."
        )
        .to_owned(),
        (Language::Ru, "PICTURE") => concat!(
            "Picture — объект композитинга XRender поверх Window или Pixmap (альфа-канал, фильтры, трансформации).\n",
            "Создаётся: Render CreatePicture (XRenderCreatePicture / xcb_render_create_picture)\n",
            "Освобождается: Render FreePicture (XRenderFreePicture / xcb_render_free_picture)\n",
            "Совет: активно используется Cairo/GTK/Qt/композиторами; утечка может удерживать связанные Pixmap."
        )
        .to_owned(),
        (Language::En, "GLYPHSET") => concat!(
            "GlyphSet — XRender cache of rasterized font glyphs stored on the server.\n",
            "Created by: Render CreateGlyphSet (XRenderCreateGlyphSet / xcb_render_create_glyph_set)\n",
            "Cleared by: Render FreeGlyphSet (XRenderFreeGlyphSet / xcb_render_free_glyph_set)\n",
            "Tip: Used for anti-aliased text; growth means font caches are created repeatedly without reuse."
        )
        .to_owned(),
        (Language::Ru, "GLYPHSET") => concat!(
            "GlyphSet — серверный кэш растеризованных глифов шрифта в XRender.\n",
            "Создаётся: Render CreateGlyphSet (XRenderCreateGlyphSet / xcb_render_create_glyph_set)\n",
            "Освобождается: Render FreeGlyphSet (XRenderFreeGlyphSet / xcb_render_free_glyph_set)\n",
            "Совет: используется для сглаженного текста; рост означает дублирование кэшей шрифтов."
        )
        .to_owned(),
        (Language::En, "PICTFORMAT") => concat!(
            "PictFormat — XRender pixel format descriptor (channel masks, depth, alpha).\n",
            "Created by: server-defined (queried via Render QueryPictFormats)\n",
            "Cleared by: static server metadata (not directly freed by clients)\n",
            "Tip: Usually small and constant."
        )
        .to_owned(),
        (Language::Ru, "PICTFORMAT") => concat!(
            "PictFormat — дескриптор формата пикселей XRender (маски каналов, глубина, альфа).\n",
            "Создаётся: на стороне сервера (запрашивается через Render QueryPictFormats)\n",
            "Освобождается: статический ресурс сервера (клиентом напрямую не удаляется)\n",
            "Совет: обычно постоянное малое число."
        )
        .to_owned(),
        (Language::En, "SHMSEG") => concat!(
            "ShmSeg — MIT-SHM shared memory segment shared between the app and X server for fast image uploads.\n",
            "Created by: Shm Attach / Shm AttachFd (XShmAttach / xcb_shm_attach)\n",
            "Cleared by: Shm Detach (XShmDetach / xcb_shm_detach) plus shmctl(IPC_RMID)/close()\n",
            "Tip: Forgetting Shm Detach keeps SysV/FD shared memory pinned in server memory."
        )
        .to_owned(),
        (Language::Ru, "SHMSEG") => concat!(
            "ShmSeg — сегмент общей памяти MIT-SHM для быстрой передачи изображений между приложением и X-сервером.\n",
            "Создаётся: Shm Attach / Shm AttachFd (XShmAttach / xcb_shm_attach)\n",
            "Освобождается: Shm Detach (XShmDetach / xcb_shm_detach) + shmctl(IPC_RMID)/close()\n",
            "Совет: утечка удерживает общую память в сервере."
        )
        .to_owned(),
        (Language::En, "DAMAGE") => concat!(
            "Damage — DAMAGE extension tracker notifying when regions of a drawable are redrawn.\n",
            "Created by: Damage Create (XDamageCreate / xcb_damage_create)\n",
            "Cleared by: Damage Destroy (XDamageDestroy / xcb_damage_destroy)\n",
            "Tip: Used by compositors, screen recorders, and remote desktop tools."
        )
        .to_owned(),
        (Language::Ru, "DAMAGE") => concat!(
            "Damage — объект расширения DAMAGE для отслеживания изменённых областей окна/Pixmap.\n",
            "Создаётся: Damage Create (XDamageCreate / xcb_damage_create)\n",
            "Освобождается: Damage Destroy (XDamageDestroy / xcb_damage_destroy)\n",
            "Совет: используется композиторами, записью экрана и VNC/RDP."
        )
        .to_owned(),
        (Language::En, "FENCE") => concat!(
            "Fence — XSync GPU/CPU synchronization fence object.\n",
            "Created by: Sync CreateFence (xcb_sync_create_fence)\n",
            "Cleared by: Sync DestroyFence (xcb_sync_destroy_fence)\n",
            "Tip: Common with DRI3/Present/Vulkan/OpenGL frame synchronization."
        )
        .to_owned(),
        (Language::Ru, "FENCE") => concat!(
            "Fence — объект синхронизации GPU/CPU расширения XSync.\n",
            "Создаётся: Sync CreateFence (xcb_sync_create_fence)\n",
            "Освобождается: Sync DestroyFence (xcb_sync_destroy_fence)\n",
            "Совет: используется в DRI3/Present/Vulkan/OpenGL для синхронизации кадров."
        )
        .to_owned(),
        (Language::En, "SYNCCOUNTER" | "COUNTER") => concat!(
            "SyncCounter — XSync monotonic counter used for frame pacing and compositor sync.\n",
            "Created by: Sync CreateCounter (XSyncCreateCounter / xcb_sync_create_counter)\n",
            "Cleared by: Sync DestroyCounter (XSyncDestroyCounter / xcb_sync_destroy_counter)\n",
            "Tip: Typically 1–2 per top-level window (_NET_WM_SYNC_REQUEST_COUNTER)."
        )
        .to_owned(),
        (Language::Ru, "SYNCCOUNTER" | "COUNTER") => concat!(
            "SyncCounter — счётчик расширения XSync для синхронизации отрисовки с композитором.\n",
            "Создаётся: Sync CreateCounter (XSyncCreateCounter / xcb_sync_create_counter)\n",
            "Освобождается: Sync DestroyCounter (XSyncDestroyCounter / xcb_sync_destroy_counter)\n",
            "Совет: обычно 1–2 на окно верхнего уровня (_NET_WM_SYNC_REQUEST_COUNTER)."
        )
        .to_owned(),
        (Language::En, "ALARM") => concat!(
            "Alarm — XSync alarm triggered when a SyncCounter reaches a threshold.\n",
            "Created by: Sync CreateAlarm (XSyncCreateAlarm / xcb_sync_create_alarm)\n",
            "Cleared by: Sync DestroyAlarm (XSyncDestroyAlarm / xcb_sync_destroy_alarm)\n",
            "Tip: Used by window managers and frame schedulers."
        )
        .to_owned(),
        (Language::Ru, "ALARM") => concat!(
            "Alarm — триггер расширения XSync, срабатывающий при достижении значения SyncCounter.\n",
            "Создаётся: Sync CreateAlarm (XSyncCreateAlarm / xcb_sync_create_alarm)\n",
            "Освобождается: Sync DestroyAlarm (XSyncDestroyAlarm / xcb_sync_destroy_alarm)\n",
            "Совет: используется оконными менеджерами и планировщиками кадров."
        )
        .to_owned(),
        (Language::En, "PASSIVEGRAB") => concat!(
            "PassiveGrab — registered global/window key or button grab waiting for an input event.\n",
            "Created by: GrabKey / GrabButton / XInput2 XIGrabKeycode/Button\n",
            "Cleared by: UngrabKey / UngrabButton / XIUngrab*\n",
            "Tip: Unreleased grabs can block shortcuts or accumulate on window recreation."
        )
        .to_owned(),
        (Language::Ru, "PASSIVEGRAB") => concat!(
            "PassiveGrab — зарегистрированный перехват клавиш или кнопок мыши на окне.\n",
            "Создаётся: GrabKey / GrabButton / XInput2 XIGrabKeycode/Button\n",
            "Освобождается: UngrabKey / UngrabButton / XIUngrab*\n",
            "Совет: незакрытые перехваты могут блокировать горячие клавиши и копиться."
        )
        .to_owned(),
        (Language::En, "REGION") => concat!(
            "Region — XFixes server-side clipping/shape region composed of rectangles.\n",
            "Created by: XFixes CreateRegion (XFixesCreateRegion / xcb_xfixes_create_region)\n",
            "Cleared by: XFixes DestroyRegion (XFixesDestroyRegion / xcb_xfixes_destroy_region)\n",
            "Tip: Used heavily by compositors and UI toolkits for dirty/input regions."
        )
        .to_owned(),
        (Language::Ru, "REGION") => concat!(
            "Region — серверная область расширения XFixes из набора прямоугольников.\n",
            "Создаётся: XFixes CreateRegion (XFixesCreateRegion / xcb_xfixes_create_region)\n",
            "Освобождается: XFixes DestroyRegion (XFixesDestroyRegion / xcb_xfixes_destroy_region)\n",
            "Совет: используется композиторами и UI-тулкитами для областей ввода и перерисовки."
        )
        .to_owned(),
        (Language::En, "DRAWABLE") => concat!(
            "Drawable — base X11 target type representing either a Window or a Pixmap.\n",
            "Created by: CreateWindow / CreatePixmap\n",
            "Cleared by: DestroyWindow / FreePixmap\n",
            "Tip: Generic container tracked by XRes when exact subtype is grouped."
        )
        .to_owned(),
        (Language::Ru, "DRAWABLE") => concat!(
            "Drawable — базовый тип поверхности отрисовки X11 (Window или Pixmap).\n",
            "Создаётся: CreateWindow / CreatePixmap\n",
            "Освобождается: DestroyWindow / FreePixmap\n",
            "Совет: обобщённая категория XRes."
        )
        .to_owned(),
        (Language::En, "CLIENT") => concat!(
            "Client — internal XFixes/XRes client reference entry inside the server.\n",
            "Created by: X11 client connection\n",
            "Cleared by: client disconnect (unless kept alive via RetainPermanent / KillClient)\n",
            "Tip: Persisting after process exit signals a retained/orphaned connection."
        )
        .to_owned(),
        (Language::Ru, "CLIENT") => concat!(
            "Client — внутренняя запись клиента X11 на сервере.\n",
            "Создаётся: при подключении клиента к X-серверу\n",
            "Освобождается: при закрытии соединения (если не удержан RetainPermanent)\n",
            "Совет: сохранение после выхода процесса означает «осиротевшее» соединение."
        )
        .to_owned(),
        (Language::En, _) if key.starts_with("GLX") => format!(
            "{name} — GLX/OpenGL server-side object (context, window, pixmap, or pbuffer).\n\
             Created by: GLX Create* requests (glXCreateContext / glXCreateWindow / glXCreatePbuffer)\n\
             Cleared by: GLX Destroy* requests (glXDestroyContext / glXDestroyWindow / glXDestroyPbuffer)\n\
             Tip: Check GPU/DRM memory alongside this count if it grows."
        ),
        (Language::Ru, _) if key.starts_with("GLX") => format!(
            "{name} — серверный объект GLX/OpenGL (контекст, окно, pixmap или pbuffer).\n\
             Создаётся: запросы GLX Create* (glXCreateContext / glXCreateWindow / glXCreatePbuffer)\n\
             Освобождается: запросы GLX Destroy* (glXDestroyContext / glXDestroyWindow / glXDestroyPbuffer)\n\
             Совет: при росте также проверяйте память GPU/DRM."
        ),
        (Language::En, _) => format!(
            "{name} — X11 extension resource reported dynamically via XRes.\n\
             Created/cleared by: the corresponding X11 extension protocol requests.\n\
             Tip: Watch Δ 1s and Δ Sess; sustained growth usually indicates an unfreed handle."
        ),
        (Language::Ru, _) => format!(
            "{name} — ресурс расширения X11, полученный динамически через XRes.\n\
             Создаётся/освобождается: запросами соответствующего расширения X11.\n\
             Совет: следите за Δ 1s и Δ Sess; постоянный рост указывает на утечку дескриптора."
        ),
    }
}

/// Renders Tab 2 (`System & Display`) backed by `SystemDisplayProfile` (Task 024/025/039).
pub fn draw_system_display_view(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    pal: Palette,
    actions: &mut ViewActions,
) {
    let lang = vm.lang;
    let top_avail_w = ui.available_width().max(220.0);

    // 1. Top action bar (strictly bounded, manual refresh, search, explanations toggle, expand/collapse, export).
    ui.allocate_ui_with_layout(
        egui::vec2(top_avail_w, 0.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_max_width(top_avail_w);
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
                    Language::Ru => "Поиск по категориям, значениям, путям и пояснениям…",
                    Language::En => "Search categories, values, paths, and explanations…",
                };
                let search_w = (top_avail_w * 0.28).clamp(150.0, 260.0);
                ui.add(
                    egui::TextEdit::singleline(&mut vm.sys_display.search_query)
                        .desired_width(search_w)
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

                let expl_lbl = match lang {
                    Language::Ru => "Пояснения",
                    Language::En => "Explanations",
                };
                ui.checkbox(&mut vm.sys_display.show_explanations, expl_lbl);

                ui.separator();

                let expand_lbl = match lang {
                    Language::Ru => "Развернуть все",
                    Language::En => "Expand all",
                };
                if ui.small_button(expand_lbl).clicked() {
                    vm.sys_display.expand_all();
                    for id in ["sys_pipeline_hero", "sys_data_sources", "sys_debug_diag"] {
                        vm.collapsed_blocks.remove(id);
                    }
                }
                let collapse_lbl = match lang {
                    Language::Ru => "Свернуть все",
                    Language::En => "Collapse all",
                };
                if ui.small_button(collapse_lbl).clicked() {
                    vm.sys_display.collapse_all();
                    for id in ["sys_pipeline_hero", "sys_data_sources", "sys_debug_diag"] {
                        vm.collapsed_blocks.insert(id.to_owned());
                    }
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
        },
    );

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
    let mut max_overflow_pt: f32 = 0.0;
    let mut last_outer_w: f32 = 0.0;
    let mut pipeline_cols: usize = 1;

    ScrollArea::vertical()
        .id_salt("sys_display_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let outer_w = (ui.available_width() - SCROLLBAR_RESERVE_PT).max(220.0);
            last_outer_w = outer_w;
            let show_expl = vm.sys_display.show_explanations;

            // 2. Display Pipeline Hero Card (collapsible + mathematically contained via `solve_card_grid`).
            let (hero_used, cols) =
                draw_pipeline_hero_card(ui, outer_w, &profile, lang, pal, &mut vm.collapsed_blocks);
            pipeline_cols = cols;
            max_overflow_pt = max_overflow_pt.max((hero_used - outer_w).max(0.0));
            ui.add_space(10.0);

            // 3. Collapsible categorized sections with inline source-filter badges.
            let cat_margin = 10.0_f32;
            let cat_inner_w = (outer_w - cat_margin * 2.0 - 2.0).max(160.0);
            for cat in InfoCategory::ALL {
                let source_count = profile.sources_by_category(cat).len();
                let is_expanded = vm.sys_display.is_expanded(cat);
                let is_filtered = vm.sys_display.category_filter == Some(cat);
                let cat_badge = category_summary_badge(&profile, cat, lang);

                let resp = Frame::new()
                    .fill(pal.bg_card)
                    .stroke(Stroke::new(
                        1.0_f32,
                        if is_filtered { pal.accent } else { pal.border },
                    ))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(cat_margin as i8))
                    .show(ui, |ui| {
                        ui.set_min_width(cat_inner_w);
                        ui.set_max_width(cat_inner_w);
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
                            let body_ov = draw_category_body(
                                ui,
                                cat_inner_w,
                                &profile,
                                cat,
                                &vm.sys_display,
                                show_expl,
                                lang,
                                pal,
                                actions,
                            );
                            max_overflow_pt = max_overflow_pt.max(body_ov);
                        }
                    });
                max_overflow_pt =
                    max_overflow_pt.max((resp.response.rect.width() - outer_w).max(0.0));
                ui.add_space(6.0);
            }

            ui.add_space(4.0);

            // 4. Interactive Data Sources & Provenance Explorer (collapsible table engine).
            let src_ov = draw_data_sources_section(
                ui,
                outer_w,
                &profile,
                &mut vm.sys_display,
                &mut vm.collapsed_blocks,
                show_expl,
                lang,
                pal,
                actions,
            );
            max_overflow_pt = max_overflow_pt.max(src_ov);

            ui.add_space(8.0);

            // 5. Compact Debug & Diagnostics section (collapsible table engine + layout telemetry).
            let dbg_ov = draw_system_debug_diagnostics(
                ui,
                outer_w,
                pipeline_cols,
                max_overflow_pt,
                &profile,
                &mut vm.collapsed_blocks,
                show_expl,
                lang,
                pal,
                actions,
                &mut toggle_debug_drawer,
            );
            max_overflow_pt = max_overflow_pt.max(dbg_ov);

            ui.add_space(8.0);

            // 6. System Doctor self-check card (task 021, reuses adaptive table engine).
            let doc_ov =
                draw_system_doctor_card(ui, outer_w, &mut vm.sys_display, lang, pal, actions);
            max_overflow_pt = max_overflow_pt.max(doc_ov);
        });

    vm.layout_diag.last_table_label = "SystemDisplay";
    vm.layout_diag.last_table_avail_pt = last_outer_w;
    vm.layout_diag.last_table_used_pt = last_outer_w + max_overflow_pt;

    if toggle_debug_drawer {
        vm.show_debug_drawer = !vm.show_debug_drawer;
    }
}

fn toggle_collapsed_id(collapsed: &mut std::collections::BTreeSet<String>, id: &str) {
    if !collapsed.remove(id) {
        collapsed.insert(id.to_owned());
    }
}

fn draw_pipeline_hero_card(
    ui: &mut Ui,
    outer_w: f32,
    profile: &SystemDisplayProfile,
    lang: Language,
    pal: Palette,
    collapsed: &mut std::collections::BTreeSet<String>,
) -> (f32, usize) {
    let title = match lang {
        Language::Ru => "Как работает вывод на экран на этой машине",
        Language::En => "How Display Output Works on This Machine",
    };
    let expanded = !collapsed.contains("sys_pipeline_hero");
    let arrow = if expanded { "▼" } else { "▶" };
    let margin = 12.0_f32;
    let inner_w = (outer_w - margin * 2.0 - 2.0).max(160.0);
    let stages = &profile.pipeline.stages;
    let arrow_w = 18.0_f32;
    let gap = 6.0_f32;
    // `ui.horizontal` places `gap` before AND after each arrow widget, plus 1 px border per card side.
    let grid = solve_card_grid(inner_w, stages.len(), 145.0, 260.0, gap * 2.0, arrow_w);
    let cols = grid.cols_per_row.max(1);
    let card_outer_w = grid.card_width.max(100.0);
    let card_h_margin = 10.0_f32;
    let card_inner_w = (card_outer_w - card_h_margin * 2.0 - 2.0).max(60.0);

    let resp = Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.accent))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(margin as i8))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(format!("{arrow}  {title}"))
                                .strong()
                                .size(15.0),
                        )
                        .frame(false),
                    )
                    .clicked()
                {
                    toggle_collapsed_id(collapsed, "sys_pipeline_hero");
                }
                ui.separator();
                ui.add(
                    egui::Label::new(
                        RichText::new(profile.pipeline.primary_method.badge(lang))
                            .strong()
                            .size(14.0)
                            .color(pal.accent),
                    )
                    .wrap(),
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
            if !expanded {
                return;
            }
            ui.add(
                egui::Label::new(
                    RichText::new(profile.pipeline.headline(lang)).color(pal.text_primary),
                )
                .wrap(),
            );
            ui.add_space(8.0);

            if !stages.is_empty() {
                for (row_idx, chunk) in stages.chunks(cols).enumerate() {
                    if row_idx > 0 {
                        ui.add_space(6.0);
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for (col_idx, stage) in chunk.iter().enumerate() {
                            if col_idx > 0 {
                                ui.allocate_ui_with_layout(
                                    egui::vec2(arrow_w, 24.0),
                                    egui::Layout::centered_and_justified(
                                        egui::Direction::LeftToRight,
                                    ),
                                    |ui| {
                                        ui.label(RichText::new("→").strong().color(pal.accent));
                                    },
                                );
                            }
                            Frame::new()
                                .fill(pal.bg_card_alt)
                                .stroke(Stroke::new(1.0_f32, pal.border))
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(egui::Margin::symmetric(card_h_margin as i8, 6))
                                .show(ui, |ui| {
                                    ui.set_min_width(card_inner_w);
                                    ui.set_max_width(card_inner_w);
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
                                                    RichText::new(expl)
                                                        .small()
                                                        .color(pal.text_muted),
                                                )
                                                .wrap(),
                                            );
                                        }
                                    });
                                });
                        }
                    });
                }
            }
        });

    (resp.response.rect.width(), cols)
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

fn draw_sys_table_header(
    ui: &mut Ui,
    avail_w: f32,
    widths: &[f32],
    specs: &[ColumnSpec],
    labels: &[&str],
    pal: Palette,
) -> f32 {
    let style = RowStyle {
        fill: pal.bg_card_alt,
        hover_fill: None,
        stroke: Stroke::new(1.0_f32, pal.border),
        corner_radius: CornerRadius::same(3),
        v_margin: 4,
        min_height: 20.0,
    };
    draw_table_header(
        ui,
        avail_w,
        widths,
        specs,
        SYS_TABLE_PARAMS,
        style,
        |ui, col, _spec| {
            let txt = labels.get(col).copied().unwrap_or("");
            ui.add(
                egui::Label::new(RichText::new(txt).small().strong().color(pal.text_muted)).wrap(),
            );
        },
    )
}

fn sys_row_style(row_idx: usize, pal: Palette) -> RowStyle {
    RowStyle::zebra(
        row_idx,
        Color32::TRANSPARENT,
        pal.bg_card_alt.gamma_multiply(0.45),
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_kv_table(
    ui: &mut Ui,
    avail_w: f32,
    param_header: &str,
    rows: &[(String, Option<&str>, String)],
    sys_ui: &SystemDisplayUiState,
    show_expl: bool,
    lang: Language,
    pal: Palette,
    actions: &mut ViewActions,
) -> f32 {
    let specs = if show_expl {
        SYS_KV_COLS
    } else {
        SYS_KV_COLS_COMPACT
    };
    let widths = solve_column_widths(avail_w, specs, SYS_TABLE_PARAMS);
    let headers: Vec<&str> = match (lang, show_expl) {
        (Language::Ru, true) => vec![param_header, "Значение", "Пояснение"],
        (Language::En, true) => vec![param_header, "Value", "Explanation"],
        (Language::Ru, false) => vec![param_header, "Значение"],
        (Language::En, false) => vec![param_header, "Value"],
    };
    let mut max_ov =
        (draw_sys_table_header(ui, avail_w, &widths, specs, &headers, pal) - avail_w).max(0.0);

    let mut row_idx = 0usize;
    for (label, value_opt, expl) in rows {
        let value = value_opt.unwrap_or("—");
        if !sys_ui.matches_text(label) && !sys_ui.matches_text(value) && !sys_ui.matches_text(expl)
        {
            continue;
        }
        let used = draw_table_row(
            ui,
            avail_w,
            &widths,
            specs,
            SYS_TABLE_PARAMS,
            sys_row_style(row_idx, pal),
            |ui, col, _spec| match col {
                0 => {
                    ui.add(
                        egui::Label::new(RichText::new(label).small().color(pal.text_muted)).wrap(),
                    );
                }
                1 => {
                    ui.vertical(|ui| {
                        ui.add(egui::Label::new(RichText::new(value).monospace().small()).wrap());
                        let copy_lbl = match lang {
                            Language::Ru => "Коп.",
                            Language::En => "Copy",
                        };
                        if value_opt.is_some() && ui.small_button(copy_lbl).clicked() {
                            actions.copy_text = Some(value.to_owned());
                        }
                    });
                }
                2 => {
                    ui.add(
                        egui::Label::new(RichText::new(expl).small().color(pal.text_muted)).wrap(),
                    );
                }
                _ => {}
            },
        );
        max_ov = max_ov.max((used - avail_w).max(0.0));
        row_idx += 1;
    }

    if row_idx == 0 {
        ui.label(RichText::new("—").small().color(pal.text_muted));
    }
    max_ov
}

#[allow(clippy::too_many_arguments)]
fn draw_category_body(
    ui: &mut Ui,
    avail_w: f32,
    profile: &SystemDisplayProfile,
    cat: InfoCategory,
    sys_ui: &SystemDisplayUiState,
    show_expl: bool,
    lang: Language,
    pal: Palette,
    actions: &mut ViewActions,
) -> f32 {
    let mut max_ov: f32 = 0.0;
    match cat {
        InfoCategory::OsPlatform => {
            let os = &profile.os;
            let uptime_str = os.uptime_seconds.map(format_uptime_compact);
            let raw: Vec<(&str, &str, Option<&str>)> = match lang {
                Language::Ru => vec![
                    ("distro", "Дистрибутив", os.distro_pretty_name.as_deref()),
                    ("version", "ID / версия", os.distro_version.as_deref()),
                    ("astra_version", "Astra версия", os.astra_version.as_deref()),
                    (
                        "kernel_release",
                        "Ядро (release)",
                        os.kernel_release.as_deref(),
                    ),
                    (
                        "kernel_version",
                        "Ядро (version)",
                        os.kernel_version.as_deref(),
                    ),
                    ("arch", "Архитектура", Some(os.arch)),
                    ("glibc", "glibc", os.glibc_version.as_deref()),
                    ("init", "Init (PID 1)", os.init_process.as_deref()),
                    ("hostname", "Hostname", os.hostname.as_deref()),
                    ("uptime", "Uptime", uptime_str.as_deref()),
                    (
                        "virtualization",
                        "Виртуализация",
                        os.virtualization_hint.as_deref(),
                    ),
                    ("container", "Контейнер", os.container_runtime.as_deref()),
                ],
                Language::En => vec![
                    ("distro", "Distribution", os.distro_pretty_name.as_deref()),
                    ("version", "Version", os.distro_version.as_deref()),
                    (
                        "astra_version",
                        "Astra Version",
                        os.astra_version.as_deref(),
                    ),
                    (
                        "kernel_release",
                        "Kernel Release",
                        os.kernel_release.as_deref(),
                    ),
                    (
                        "kernel_version",
                        "Kernel Version",
                        os.kernel_version.as_deref(),
                    ),
                    ("arch", "Architecture", Some(os.arch)),
                    ("glibc", "glibc", os.glibc_version.as_deref()),
                    ("init", "Init (PID 1)", os.init_process.as_deref()),
                    ("hostname", "Hostname", os.hostname.as_deref()),
                    ("uptime", "Uptime", uptime_str.as_deref()),
                    (
                        "virtualization",
                        "Virtualization",
                        os.virtualization_hint.as_deref(),
                    ),
                    ("container", "Container", os.container_runtime.as_deref()),
                ],
            };
            let rows: Vec<(String, Option<&str>, String)> = raw
                .into_iter()
                .map(|(k, lbl, v)| (lbl.to_owned(), v, explain_os_field(k, v, lang)))
                .collect();
            let param_hdr = if lang == Language::Ru {
                "Параметр"
            } else {
                "Parameter"
            };
            max_ov = max_ov.max(draw_kv_table(
                ui, avail_w, param_hdr, &rows, sys_ui, show_expl, lang, pal, actions,
            ));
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
            let raw: Vec<(&str, &str, Option<&str>)> = match lang {
                Language::Ru => vec![
                    ("uid_gid", "UID / GID", uid_gid.as_deref()),
                    ("username", "Пользователь", sec.username.as_deref()),
                    ("home", "HOME", sec.home_dir.as_deref()),
                    (
                        "xdg_runtime_dir",
                        "XDG_RUNTIME_DIR",
                        sec.xdg_runtime_dir.as_deref(),
                    ),
                    ("proc_hidepid", "/proc hidepid", sec.proc_hidepid.as_deref()),
                    ("parsec", "Astra PARSEC", Some(parsec_txt)),
                    ("digsig", "Astra ЗПС (digsig)", Some(digsig_txt)),
                    ("apparmor", "AppArmor", apparmor_txt),
                    (
                        "apparmor_profile",
                        "AppArmor профиль",
                        sec.apparmor_profile.as_deref(),
                    ),
                    ("selinux", "SELinux", sec.selinux_mode.as_deref()),
                    (
                        "remote_session",
                        "Удалённая сессия",
                        sec.remote_session_kind.as_deref(),
                    ),
                    ("term", "TERM", sec.term.as_deref()),
                ],
                Language::En => vec![
                    ("uid_gid", "UID / GID", uid_gid.as_deref()),
                    ("username", "Username", sec.username.as_deref()),
                    ("home", "HOME", sec.home_dir.as_deref()),
                    (
                        "xdg_runtime_dir",
                        "XDG_RUNTIME_DIR",
                        sec.xdg_runtime_dir.as_deref(),
                    ),
                    ("proc_hidepid", "/proc hidepid", sec.proc_hidepid.as_deref()),
                    ("parsec", "Astra PARSEC", Some(parsec_txt)),
                    ("digsig", "Astra digsig (ЗПС)", Some(digsig_txt)),
                    ("apparmor", "AppArmor", apparmor_txt),
                    (
                        "apparmor_profile",
                        "AppArmor Profile",
                        sec.apparmor_profile.as_deref(),
                    ),
                    ("selinux", "SELinux", sec.selinux_mode.as_deref()),
                    (
                        "remote_session",
                        "Remote Session",
                        sec.remote_session_kind.as_deref(),
                    ),
                    ("term", "TERM", sec.term.as_deref()),
                ],
            };
            let rows: Vec<(String, Option<&str>, String)> = raw
                .into_iter()
                .map(|(k, lbl, v)| (lbl.to_owned(), v, explain_security_field(k, v, lang)))
                .collect();
            let param_hdr = if lang == Language::Ru {
                "Параметр"
            } else {
                "Parameter"
            };
            max_ov = max_ov.max(draw_kv_table(
                ui, avail_w, param_hdr, &rows, sys_ui, show_expl, lang, pal, actions,
            ));
        }
        InfoCategory::DisplayServerAndStack => {
            let ds = &profile.display_stack;
            let mut env_rows: Vec<(String, Option<&str>, String)> = vec![
                ("XDG_SESSION_TYPE", ds.session_type.as_deref()),
                ("XDG_CURRENT_DESKTOP", ds.current_desktop.as_deref()),
                ("DESKTOP_SESSION", ds.desktop_session.as_deref()),
                ("DISPLAY", ds.display_env.as_deref()),
                ("WAYLAND_DISPLAY", ds.wayland_display_env.as_deref()),
                ("XAUTHORITY", ds.xauthority_env.as_deref()),
                ("XDG_SEAT", ds.seat.as_deref()),
                ("XDG_VTNR", ds.vtnr.as_deref()),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v, explain_display_env(k, v, lang)))
            .collect();
            for (k, v) in &ds.toolkit_hints {
                env_rows.push((
                    k.clone(),
                    Some(v.as_str()),
                    explain_display_env(k, Some(v.as_str()), lang),
                ));
            }
            let var_hdr = if lang == Language::Ru {
                "Переменная"
            } else {
                "Variable"
            };
            max_ov = max_ov.max(draw_kv_table(
                ui, avail_w, var_hdr, &env_rows, sys_ui, show_expl, lang, pal, actions,
            ));

            // Processes table
            ui.add_space(8.0);
            let proc_hdr = match lang {
                Language::Ru => format!("Процессы графического стека ({})", ds.processes.len()),
                Language::En => format!("Graphics-Stack Processes ({})", ds.processes.len()),
            };
            ui.label(RichText::new(proc_hdr).strong());
            if ds.processes.is_empty() {
                ui.label(RichText::new("—").small().color(pal.text_muted));
            } else {
                let specs = if show_expl {
                    SYS_PROC_COLS
                } else {
                    SYS_PROC_COLS_COMPACT
                };
                let widths = solve_column_widths(avail_w, specs, SYS_TABLE_PARAMS);
                let headers: Vec<&str> = match (lang, show_expl) {
                    (Language::Ru, true) => {
                        vec!["PID", "Роль", "Процесс", "Команда", "Пояснение"]
                    }
                    (Language::En, true) => {
                        vec!["PID", "Role", "Process", "Command Line", "Explanation"]
                    }
                    (Language::Ru, false) => vec!["PID", "Роль", "Процесс", "Команда"],
                    (Language::En, false) => vec!["PID", "Role", "Process", "Command Line"],
                };
                max_ov = max_ov.max(
                    (draw_sys_table_header(ui, avail_w, &widths, specs, &headers, pal) - avail_w)
                        .max(0.0),
                );
                let mut row_idx = 0usize;
                for p in &ds.processes {
                    let expl = explain_display_process(p, lang);
                    if !sys_ui.matches_text(&p.comm)
                        && !sys_ui.matches_text(&p.cmdline)
                        && !sys_ui.matches_text(p.role.label(lang))
                        && !sys_ui.matches_text(&expl)
                    {
                        continue;
                    }
                    let used = draw_table_row(
                        ui,
                        avail_w,
                        &widths,
                        specs,
                        SYS_TABLE_PARAMS,
                        sys_row_style(row_idx, pal),
                        |ui, col, _spec| match col {
                            0 => {
                                ui.label(RichText::new(p.pid.to_string()).monospace().small());
                            }
                            1 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(p.role.label(lang)).small().color(pal.accent),
                                    )
                                    .wrap(),
                                );
                            }
                            2 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&p.comm).monospace().small().strong(),
                                    )
                                    .wrap(),
                                );
                            }
                            3 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&p.cmdline)
                                            .monospace()
                                            .small()
                                            .color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            4 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&expl).small().color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            _ => {}
                        },
                    );
                    max_ov = max_ov.max((used - avail_w).max(0.0));
                    row_idx += 1;
                }
            }

            // Sockets table
            ui.add_space(8.0);
            let sock_hdr = match lang {
                Language::Ru => format!("Сокеты дисплейных серверов ({})", ds.sockets.len()),
                Language::En => format!("Display Server Sockets ({})", ds.sockets.len()),
            };
            ui.label(RichText::new(sock_hdr).strong());
            if ds.sockets.is_empty() {
                ui.label(RichText::new("—").small().color(pal.text_muted));
            } else {
                let specs = if show_expl {
                    SYS_SOCKET_COLS
                } else {
                    SYS_SOCKET_COLS_COMPACT
                };
                let widths = solve_column_widths(avail_w, specs, SYS_TABLE_PARAMS);
                let headers: Vec<&str> = match (lang, show_expl) {
                    (Language::Ru, true) => vec!["Тип", "Доступ", "Путь сокета", "Пояснение"],
                    (Language::En, true) => vec!["Type", "Access", "Socket Path", "Explanation"],
                    (Language::Ru, false) => vec!["Тип", "Доступ", "Путь сокета"],
                    (Language::En, false) => vec!["Type", "Access", "Socket Path"],
                };
                max_ov = max_ov.max(
                    (draw_sys_table_header(ui, avail_w, &widths, specs, &headers, pal) - avail_w)
                        .max(0.0),
                );
                let mut row_idx = 0usize;
                for s in &ds.sockets {
                    let expl = explain_display_socket(s, lang);
                    if !sys_ui.matches_text(&s.path)
                        && !sys_ui.matches_text(s.kind.label())
                        && !sys_ui.matches_text(&expl)
                    {
                        continue;
                    }
                    let used = draw_table_row(
                        ui,
                        avail_w,
                        &widths,
                        specs,
                        SYS_TABLE_PARAMS,
                        sys_row_style(row_idx, pal),
                        |ui, col, _spec| match col {
                            0 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(s.kind.label()).small().strong(),
                                    )
                                    .wrap(),
                                );
                            }
                            1 => {
                                let (acc_txt, acc_col) = if s.accessible {
                                    ("OK", pal.ok)
                                } else {
                                    ("DENIED", pal.orphaned)
                                };
                                ui.label(RichText::new(acc_txt).small().strong().color(acc_col));
                            }
                            2 => {
                                ui.vertical(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&s.path).monospace().small(),
                                        )
                                        .wrap(),
                                    );
                                    let copy_lbl = match lang {
                                        Language::Ru => "Коп.",
                                        Language::En => "Copy",
                                    };
                                    if ui.small_button(copy_lbl).clicked() {
                                        actions.copy_text = Some(s.path.clone());
                                    }
                                });
                            }
                            3 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&expl).small().color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            _ => {}
                        },
                    );
                    max_ov = max_ov.max((used - avail_w).max(0.0));
                    row_idx += 1;
                }
            }

            // XAUTHORITY table
            ui.add_space(8.0);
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
                let specs = if show_expl {
                    SYS_AUTH_COLS
                } else {
                    SYS_AUTH_COLS_COMPACT
                };
                let widths = solve_column_widths(avail_w, specs, SYS_TABLE_PARAMS);
                let headers: Vec<&str> = match (lang, show_expl) {
                    (Language::Ru, true) => vec!["Статус", "Размер", "Путь к файлу", "Пояснение"],
                    (Language::En, true) => vec!["Status", "Size", "File Path", "Explanation"],
                    (Language::Ru, false) => vec!["Статус", "Размер", "Путь к файлу"],
                    (Language::En, false) => vec!["Status", "Size", "File Path"],
                };
                max_ov = max_ov.max(
                    (draw_sys_table_header(ui, avail_w, &widths, specs, &headers, pal) - avail_w)
                        .max(0.0),
                );
                let mut row_idx = 0usize;
                for a in &ds.auth_candidates {
                    let expl = explain_auth_candidate(a, lang);
                    if !sys_ui.matches_text(&a.path) && !sys_ui.matches_text(&expl) {
                        continue;
                    }
                    let used = draw_table_row(
                        ui,
                        avail_w,
                        &widths,
                        specs,
                        SYS_TABLE_PARAMS,
                        sys_row_style(row_idx, pal),
                        |ui, col, _spec| match col {
                            0 => {
                                ui.label(
                                    RichText::new(a.status.label(lang))
                                        .small()
                                        .strong()
                                        .color(source_status_color(a.status, pal)),
                                );
                            }
                            1 => {
                                let sz = a
                                    .size_bytes
                                    .map_or_else(|| "—".to_owned(), format_bytes_compact);
                                ui.label(
                                    RichText::new(sz).monospace().small().color(pal.text_muted),
                                );
                            }
                            2 => {
                                ui.vertical(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&a.path).monospace().small(),
                                        )
                                        .wrap(),
                                    );
                                    let copy_lbl = match lang {
                                        Language::Ru => "Коп.",
                                        Language::En => "Copy",
                                    };
                                    if ui.small_button(copy_lbl).clicked() {
                                        actions.copy_text = Some(a.path.clone());
                                    }
                                });
                            }
                            3 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&expl).small().color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            _ => {}
                        },
                    );
                    max_ov = max_ov.max((used - avail_w).max(0.0));
                    row_idx += 1;
                }
            }
        }
        InfoCategory::GraphicsAndMonitors => {
            let g = &profile.graphics;

            // GPU adapters table
            let gpu_hdr = match lang {
                Language::Ru => format!("GPU-адаптеры ({})", g.gpus.len()),
                Language::En => format!("GPU Adapters ({})", g.gpus.len()),
            };
            ui.label(RichText::new(gpu_hdr).strong());
            if g.gpus.is_empty() {
                ui.label(RichText::new("—").small().color(pal.text_muted));
            } else {
                let specs = if show_expl {
                    SYS_GPU_COLS
                } else {
                    SYS_GPU_COLS_COMPACT
                };
                let widths = solve_column_widths(avail_w, specs, SYS_TABLE_PARAMS);
                let headers: Vec<&str> = match (lang, show_expl) {
                    (Language::Ru, true) => vec!["Карта", "Драйвер", "PCI / ID", "Пояснение"],
                    (Language::En, true) => vec!["Card", "Driver", "PCI / ID", "Explanation"],
                    (Language::Ru, false) => vec!["Карта", "Драйвер", "PCI / ID"],
                    (Language::En, false) => vec!["Card", "Driver", "PCI / ID"],
                };
                max_ov = max_ov.max(
                    (draw_sys_table_header(ui, avail_w, &widths, specs, &headers, pal) - avail_w)
                        .max(0.0),
                );
                let mut row_idx = 0usize;
                for gpu in &g.gpus {
                    let expl = explain_gpu_adapter(gpu, lang);
                    let drv = gpu.driver.as_deref().unwrap_or("—");
                    if !sys_ui.matches_text(&gpu.card_name)
                        && !sys_ui.matches_text(drv)
                        && !sys_ui.matches_text(&expl)
                    {
                        continue;
                    }
                    let pci_str = format!(
                        "{}\n{}:{}",
                        gpu.pci_id.as_deref().unwrap_or("—"),
                        gpu.vendor_id.as_deref().unwrap_or("?"),
                        gpu.device_id.as_deref().unwrap_or("?"),
                    );
                    let used = draw_table_row(
                        ui,
                        avail_w,
                        &widths,
                        specs,
                        SYS_TABLE_PARAMS,
                        sys_row_style(row_idx, pal),
                        |ui, col, _spec| match col {
                            0 => {
                                ui.label(
                                    RichText::new(&gpu.card_name)
                                        .monospace()
                                        .strong()
                                        .color(pal.accent),
                                );
                            }
                            1 => {
                                ui.add(
                                    egui::Label::new(RichText::new(drv).monospace().small()).wrap(),
                                );
                            }
                            2 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&pci_str)
                                            .monospace()
                                            .small()
                                            .color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            3 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&expl).small().color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            _ => {}
                        },
                    );
                    max_ov = max_ov.max((used - avail_w).max(0.0));
                    row_idx += 1;
                }
            }

            // Connectors / Monitors table
            ui.add_space(8.0);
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
                let specs = if show_expl {
                    SYS_CONNECTOR_COLS
                } else {
                    SYS_CONNECTOR_COLS_COMPACT
                };
                let widths = solve_column_widths(avail_w, specs, SYS_TABLE_PARAMS);
                let headers: Vec<&str> = match (lang, show_expl) {
                    (Language::Ru, true) => vec![
                        "Коннектор (RandR)",
                        "Статус / Enabled / DPMS",
                        "Режим и EDID",
                        "Пояснение",
                    ],
                    (Language::En, true) => vec![
                        "Connector (RandR)",
                        "Status / Enabled / DPMS",
                        "Mode & EDID",
                        "Explanation",
                    ],
                    (Language::Ru, false) => vec![
                        "Коннектор (RandR)",
                        "Статус / Enabled / DPMS",
                        "Режим и EDID",
                    ],
                    (Language::En, false) => vec![
                        "Connector (RandR)",
                        "Status / Enabled / DPMS",
                        "Mode & EDID",
                    ],
                };
                max_ov = max_ov.max(
                    (draw_sys_table_header(ui, avail_w, &widths, specs, &headers, pal) - avail_w)
                        .max(0.0),
                );
                let mut row_idx = 0usize;
                for c in &g.connectors {
                    let alias = c.randr_alias();
                    let expl = explain_connector(c, lang);
                    if !sys_ui.matches_text(&c.name)
                        && !sys_ui.matches_text(&alias)
                        && !sys_ui.matches_text(&c.status)
                        && !sys_ui.matches_text(&expl)
                    {
                        continue;
                    }
                    let connected = c.status.eq_ignore_ascii_case("connected");
                    let edid = c
                        .edid_bytes
                        .map_or_else(|| "—".to_owned(), |b| format!("{b} B"));
                    let state_str = format!(
                        "{}\nEnabled: {} · DPMS: {}",
                        c.status,
                        c.enabled.as_deref().unwrap_or("—"),
                        c.dpms.as_deref().unwrap_or("—")
                    );
                    let mode_str = format!(
                        "{}\nEDID: {edid}",
                        c.preferred_mode.as_deref().unwrap_or("—")
                    );
                    let used =
                        draw_table_row(
                            ui,
                            avail_w,
                            &widths,
                            specs,
                            SYS_TABLE_PARAMS,
                            sys_row_style(row_idx, pal),
                            |ui, col, _spec| match col {
                                0 => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("{} ({alias})", c.name))
                                                .monospace()
                                                .small()
                                                .strong(),
                                        )
                                        .wrap(),
                                    );
                                }
                                1 => {
                                    ui.add(
                                        egui::Label::new(RichText::new(&state_str).small().color(
                                            if connected { pal.ok } else { pal.text_muted },
                                        ))
                                        .wrap(),
                                    );
                                }
                                2 => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&mode_str).monospace().small(),
                                        )
                                        .wrap(),
                                    );
                                }
                                3 => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&expl).small().color(pal.text_muted),
                                        )
                                        .wrap(),
                                    );
                                }
                                _ => {}
                            },
                        );
                    max_ov = max_ov.max((used - avail_w).max(0.0));
                    row_idx += 1;
                }
            }

            // /dev/dri nodes table
            ui.add_space(8.0);
            let dri_hdr = match lang {
                Language::Ru => format!("Устройства /dev/dri ({})", g.dri_nodes.len()),
                Language::En => format!("/dev/dri Nodes ({})", g.dri_nodes.len()),
            };
            ui.label(RichText::new(dri_hdr).strong());
            if g.dri_nodes.is_empty() {
                ui.label(RichText::new("—").small().color(pal.text_muted));
            } else {
                let specs = if show_expl {
                    SYS_DRI_COLS
                } else {
                    SYS_DRI_COLS_COMPACT
                };
                let widths = solve_column_widths(avail_w, specs, SYS_TABLE_PARAMS);
                let headers: Vec<&str> = match (lang, show_expl) {
                    (Language::Ru, true) => vec!["Устройство", "Доступ", "Пояснение"],
                    (Language::En, true) => vec!["Node", "Access", "Explanation"],
                    (Language::Ru, false) => vec!["Устройство", "Доступ"],
                    (Language::En, false) => vec!["Node", "Access"],
                };
                max_ov = max_ov.max(
                    (draw_sys_table_header(ui, avail_w, &widths, specs, &headers, pal) - avail_w)
                        .max(0.0),
                );
                let mut row_idx = 0usize;
                for (node, ok) in &g.dri_nodes {
                    let expl = explain_dri_node(node, *ok, lang);
                    if !sys_ui.matches_text(node) && !sys_ui.matches_text(&expl) {
                        continue;
                    }
                    let used = draw_table_row(
                        ui,
                        avail_w,
                        &widths,
                        specs,
                        SYS_TABLE_PARAMS,
                        sys_row_style(row_idx, pal),
                        |ui, col, _spec| match col {
                            0 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(node).monospace().small().color(if *ok {
                                            pal.ok
                                        } else {
                                            pal.orphaned
                                        }),
                                    )
                                    .wrap(),
                                );
                            }
                            1 => {
                                ui.label(
                                    RichText::new(if *ok { "OK" } else { "DENIED" })
                                        .small()
                                        .strong()
                                        .color(if *ok { pal.ok } else { pal.orphaned }),
                                );
                            }
                            2 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&expl).small().color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            _ => {}
                        },
                    );
                    max_ov = max_ov.max((used - avail_w).max(0.0));
                    row_idx += 1;
                }
            }

            // Framebuffer table
            if !g.framebuffers.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new(format!("Framebuffer ({})", g.framebuffers.len())).strong());
                let specs = if show_expl {
                    SYS_FB_COLS
                } else {
                    SYS_FB_COLS_COMPACT
                };
                let widths = solve_column_widths(avail_w, specs, SYS_TABLE_PARAMS);
                let headers: Vec<&str> = match (lang, show_expl) {
                    (Language::Ru, true) => {
                        vec!["Устройство", "Драйвер", "Размер / BPP", "Пояснение"]
                    }
                    (Language::En, true) => {
                        vec!["Device", "Driver", "Size / BPP", "Explanation"]
                    }
                    (Language::Ru, false) => vec!["Устройство", "Драйвер", "Размер / BPP"],
                    (Language::En, false) => vec!["Device", "Driver", "Size / BPP"],
                };
                max_ov = max_ov.max(
                    (draw_sys_table_header(ui, avail_w, &widths, specs, &headers, pal) - avail_w)
                        .max(0.0),
                );
                let mut row_idx = 0usize;
                for fb in &g.framebuffers {
                    let expl = explain_framebuffer(fb, lang);
                    if !sys_ui.matches_text(&fb.name) && !sys_ui.matches_text(&expl) {
                        continue;
                    }
                    let size_bpp = format!(
                        "{} · {} bpp",
                        fb.virtual_size.as_deref().unwrap_or("—"),
                        fb.bits_per_pixel.as_deref().unwrap_or("—")
                    );
                    let used = draw_table_row(
                        ui,
                        avail_w,
                        &widths,
                        specs,
                        SYS_TABLE_PARAMS,
                        sys_row_style(row_idx, pal),
                        |ui, col, _spec| match col {
                            0 => {
                                ui.label(RichText::new(&fb.name).monospace().small().strong());
                            }
                            1 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(fb.driver_name.as_deref().unwrap_or("—"))
                                            .small(),
                                    )
                                    .wrap(),
                                );
                            }
                            2 => {
                                ui.add(
                                    egui::Label::new(RichText::new(&size_bpp).monospace().small())
                                        .wrap(),
                                );
                            }
                            3 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&expl).small().color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            _ => {}
                        },
                    );
                    max_ov = max_ov.max((used - avail_w).max(0.0));
                    row_idx += 1;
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

            if !g.font_dirs.is_empty() || !g.cyrillic_font_matches.is_empty() {
                let specs = if show_expl {
                    SYS_FONT_COLS
                } else {
                    SYS_FONT_COLS_COMPACT
                };
                let widths = solve_column_widths(avail_w, specs, SYS_TABLE_PARAMS);
                let headers: Vec<&str> = match (lang, show_expl) {
                    (Language::Ru, true) => vec!["Элемент", "Путь / Количество", "Пояснение"],
                    (Language::En, true) => vec!["Item", "Path / Count", "Explanation"],
                    (Language::Ru, false) => vec!["Элемент", "Путь / Количество"],
                    (Language::En, false) => vec!["Item", "Path / Count"],
                };
                max_ov = max_ov.max(
                    (draw_sys_table_header(ui, avail_w, &widths, specs, &headers, pal) - avail_w)
                        .max(0.0),
                );
                let mut row_idx = 0usize;
                for (dir, cnt) in &g.font_dirs {
                    let expl = explain_font_item(dir, true, Some(*cnt), lang);
                    if !sys_ui.matches_text(dir) && !sys_ui.matches_text(&expl) {
                        continue;
                    }
                    let item_lbl = if lang == Language::Ru {
                        "Каталог шрифтов"
                    } else {
                        "Font directory"
                    };
                    let used = draw_table_row(
                        ui,
                        avail_w,
                        &widths,
                        specs,
                        SYS_TABLE_PARAMS,
                        sys_row_style(row_idx, pal),
                        |ui, col, _spec| match col {
                            0 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(item_lbl).small().color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            1 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("{dir} ({cnt})")).monospace().small(),
                                    )
                                    .wrap(),
                                );
                            }
                            2 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&expl).small().color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            _ => {}
                        },
                    );
                    max_ov = max_ov.max((used - avail_w).max(0.0));
                    row_idx += 1;
                }
                for f in g.cyrillic_font_matches.iter().take(12) {
                    let expl = explain_font_item(f, false, None, lang);
                    if !sys_ui.matches_text(f) && !sys_ui.matches_text(&expl) {
                        continue;
                    }
                    let item_lbl = if lang == Language::Ru {
                        "Шрифт (кириллица)"
                    } else {
                        "Cyrillic font"
                    };
                    let used = draw_table_row(
                        ui,
                        avail_w,
                        &widths,
                        specs,
                        SYS_TABLE_PARAMS,
                        sys_row_style(row_idx, pal),
                        |ui, col, _spec| match col {
                            0 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(item_lbl).small().color(pal.accent),
                                    )
                                    .wrap(),
                                );
                            }
                            1 => {
                                ui.add(
                                    egui::Label::new(RichText::new(f).monospace().small()).wrap(),
                                );
                            }
                            2 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&expl).small().color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            _ => {}
                        },
                    );
                    max_ov = max_ov.max((used - avail_w).max(0.0));
                    row_idx += 1;
                }
            }

            // Libraries table
            ui.add_space(8.0);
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
            let specs = if show_expl {
                SYS_LIB_COLS
            } else {
                SYS_LIB_COLS_COMPACT
            };
            let widths = solve_column_widths(avail_w, specs, SYS_TABLE_PARAMS);
            let headers: Vec<&str> = match (lang, show_expl) {
                (Language::Ru, true) => vec!["Библиотека", "Статус / Путь", "Пояснение"],
                (Language::En, true) => vec!["Library", "Status / Path", "Explanation"],
                (Language::Ru, false) => vec!["Библиотека", "Статус / Путь"],
                (Language::En, false) => vec!["Library", "Status / Path"],
            };
            max_ov = max_ov.max(
                (draw_sys_table_header(ui, avail_w, &widths, specs, &headers, pal) - avail_w)
                    .max(0.0),
            );
            let mut row_idx = 0usize;
            for lib in &g.gui_libraries {
                let expl = explain_gui_library(lib, lang);
                if !sys_ui.matches_text(lib.name)
                    && !lib
                        .found_path
                        .as_deref()
                        .is_some_and(|p| sys_ui.matches_text(p))
                    && !sys_ui.matches_text(&expl)
                {
                    continue;
                }
                let used = draw_table_row(
                    ui,
                    avail_w,
                    &widths,
                    specs,
                    SYS_TABLE_PARAMS,
                    sys_row_style(row_idx, pal),
                    |ui, col, _spec| match col {
                        0 => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(lib.name).monospace().small().strong(),
                                )
                                .wrap(),
                            );
                        }
                        1 => match lib.found_path {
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
                        },
                        2 => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&expl).small().color(pal.text_muted),
                                )
                                .wrap(),
                            );
                        }
                        _ => {}
                    },
                );
                max_ov = max_ov.max((used - avail_w).max(0.0));
                row_idx += 1;
            }
        }
    }
    max_ov
}

#[allow(clippy::too_many_arguments)]
fn draw_data_sources_section(
    ui: &mut Ui,
    outer_w: f32,
    profile: &SystemDisplayProfile,
    sys_ui: &mut SystemDisplayUiState,
    collapsed: &mut std::collections::BTreeSet<String>,
    show_expl: bool,
    lang: Language,
    pal: Palette,
    actions: &mut ViewActions,
) -> f32 {
    let filtered = sys_ui.filter_sources(profile, lang);
    let total = profile.sources.len();
    let expanded = !collapsed.contains("sys_data_sources");
    let arrow = if expanded { "▼" } else { "▶" };
    let margin = 10.0_f32;
    let inner_w = (outer_w - margin * 2.0 - 2.0).max(160.0);
    let mut max_ov: f32 = 0.0;

    let resp = Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(margin as i8))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            let hdr = match lang {
                Language::Ru => format!(
                    "{arrow}  Файлы, директории и источники данных  ({} / {})",
                    filtered.len(),
                    total
                ),
                Language::En => format!(
                    "{arrow}  Files, Dirs & Data Sources  ({} / {})",
                    filtered.len(),
                    total
                ),
            };
            if ui
                .add(egui::Button::new(RichText::new(hdr).strong().size(14.0)).frame(false))
                .clicked()
            {
                toggle_collapsed_id(collapsed, "sys_data_sources");
            }
            let popup_state_id = egui::Id::new("sys_source_summary_popup_state");
            let popup_rect_id = egui::Id::new("sys_source_summary_popup_rect");
            if !expanded {
                ui.ctx().data_mut(|d| {
                    d.remove::<(usize, Rect, egui::Pos2, String, String)>(popup_state_id);
                    d.remove::<Rect>(popup_rect_id);
                });
                return;
            }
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

            let specs = if show_expl {
                SYS_SOURCE_COLS
            } else {
                SYS_SOURCE_COLS_COMPACT
            };
            let widths = solve_column_widths(inner_w, specs, SYS_TABLE_PARAMS);
            let headers: Vec<&str> = match (lang, show_expl) {
                (Language::Ru, true) => vec![
                    "Категория / Тип",
                    "Статус / µs",
                    "Путь / Ключ",
                    "Результат",
                    "Пояснение (что даёт)",
                ],
                (Language::En, true) => vec![
                    "Category / Kind",
                    "Status / µs",
                    "Path / Key",
                    "Summary",
                    "Explanation",
                ],
                (Language::Ru, false) => {
                    vec!["Категория / Тип", "Статус / µs", "Путь / Ключ", "Результат"]
                }
                (Language::En, false) => {
                    vec!["Category / Kind", "Status / µs", "Path / Key", "Summary"]
                }
            };
            max_ov = max_ov.max(
                (draw_sys_table_header(ui, inner_w, &widths, specs, &headers, pal) - inner_w)
                    .max(0.0),
            );

            type SrcPopupState = (usize, Rect, egui::Pos2, String, String);
            let prev_state: Option<SrcPopupState> = ui.ctx().data(|d| d.get_temp(popup_state_id));
            let prev_popup_rect: Option<Rect> = ui.ctx().data(|d| d.get_temp(popup_rect_id));
            let pointer_pos = ui.input(|i| i.pointer.hover_pos());
            let mut hovered_state: Option<(usize, Rect, String, String)> = None;

            for (row_idx, src) in filtered.iter().enumerate() {
                let used = draw_table_row(
                    ui,
                    inner_w,
                    &widths,
                    specs,
                    SYS_TABLE_PARAMS,
                    sys_row_style(row_idx, pal),
                    |ui, col, _spec| match col {
                        0 => {
                            ui.vertical(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(src.category.title(lang))
                                            .small()
                                            .color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                                ui.label(RichText::new(src.kind.label(lang)).small().strong());
                            });
                        }
                        1 => {
                            ui.vertical(|ui| {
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
                            });
                        }
                        2 => {
                            ui.vertical(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&src.location).monospace().small(),
                                    )
                                    .wrap(),
                                );
                                let copy_lbl = match lang {
                                    Language::Ru => "Коп.",
                                    Language::En => "Copy",
                                };
                                if ui.small_button(copy_lbl).clicked() {
                                    actions.copy_text = Some(src.location.clone());
                                }
                            });
                        }
                        3 => {
                            let s = if src.summary.is_empty() {
                                "—"
                            } else {
                                &src.summary
                            };
                            let text = if src.is_truncated() {
                                RichText::new(s).monospace().small().underline()
                            } else {
                                RichText::new(s).monospace().small()
                            };
                            let lbl_resp = ui.add(
                                egui::Label::new(text)
                                    .wrap()
                                    .selectable(false)
                                    .sense(egui::Sense::hover()),
                            );
                            if src.is_truncated() && lbl_resp.hovered() {
                                hovered_state = Some((
                                    row_idx,
                                    lbl_resp.rect,
                                    src.location.clone(),
                                    src.full_text().to_owned(),
                                ));
                            }
                        }
                        4 => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(src.purpose(lang))
                                        .small()
                                        .color(pal.text_muted),
                                )
                                .wrap(),
                            );
                        }
                        _ => {}
                    },
                );
                max_ov = max_ov.max((used - inner_w).max(0.0));
            }

            let screen = ui.ctx().screen_rect();
            let popup_w = (screen.width() / 3.0).clamp(260.0, (screen.width() - 24.0).max(260.0));
            let popup_inner_w = (popup_w - 20.0).max(200.0);
            let line_h = ui.text_style_height(&egui::TextStyle::Small).max(13.0);
            let popup_max_h = (line_h * 10.5).clamp(120.0, (screen.height() - 96.0).max(120.0));

            let over_prev_popup = prev_popup_rect
                .is_some_and(|r| pointer_pos.is_some_and(|p| r.expand(10.0).contains(p)));
            let active_popup: Option<SrcPopupState> = if let Some(prev) = prev_state {
                let over_anchor = pointer_pos.is_some_and(|p| prev.1.expand(4.0).contains(p));
                if over_prev_popup || (prev_popup_rect.is_none() && over_anchor) {
                    Some(prev)
                } else {
                    hovered_state.map(|(idx, anchor_rect, location, full_text)| {
                        let pos = compute_source_hover_popup_pos(
                            pointer_pos.unwrap_or(anchor_rect.center()),
                            screen,
                            popup_w,
                            popup_max_h,
                            line_h,
                            &full_text,
                        );
                        (idx, anchor_rect, pos, location, full_text)
                    })
                }
            } else {
                hovered_state.map(|(idx, anchor_rect, location, full_text)| {
                    let pos = compute_source_hover_popup_pos(
                        pointer_pos.unwrap_or(anchor_rect.center()),
                        screen,
                        popup_w,
                        popup_max_h,
                        line_h,
                        &full_text,
                    );
                    (idx, anchor_rect, pos, location, full_text)
                })
            };

            if let Some((active_idx, anchor_rect, popup_pos, location, full_text)) = active_popup {
                let area_resp = egui::Area::new(egui::Id::new("sys_source_summary_popup"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(popup_pos)
                    .show(ui.ctx(), |ui| {
                        Frame::popup(ui.style())
                            .fill(pal.bg_card)
                            .stroke(Stroke::new(1.2_f32, pal.accent.gamma_multiply(0.7)))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_min_width(popup_inner_w);
                                ui.set_max_width(popup_inner_w);
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&location).monospace().small().strong(),
                                        )
                                        .wrap()
                                        .selectable(false),
                                    );
                                    let copy_lbl = match lang {
                                        Language::Ru => "Коп.",
                                        Language::En => "Copy",
                                    };
                                    if ui.small_button(copy_lbl).clicked() {
                                        actions.copy_text = Some(full_text.clone());
                                    }
                                });
                                ui.separator();
                                let scroll_out = ScrollArea::vertical()
                                    .id_salt(("sys_source_full_scroll", active_idx))
                                    .max_height(popup_max_h)
                                    .auto_shrink([false, true])
                                    .scroll_bar_visibility(
                                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                                    )
                                    .show(ui, |ui| {
                                        ui.set_max_width((popup_inner_w - 14.0).max(160.0));
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&full_text).monospace().small(),
                                            )
                                            .wrap()
                                            .selectable(true),
                                        );
                                    });
                                isolate_inner_scroll_wheel(
                                    ui,
                                    scroll_out.inner_rect,
                                    scroll_out.content_size.y,
                                );
                            });
                    });
                ui.ctx().data_mut(|d| {
                    d.insert_temp(
                        popup_state_id,
                        (active_idx, anchor_rect, popup_pos, location, full_text),
                    )
                });
                ui.ctx()
                    .data_mut(|d| d.insert_temp(popup_rect_id, area_resp.response.rect));
            } else {
                ui.ctx().data_mut(|d| {
                    d.remove::<SrcPopupState>(popup_state_id);
                    d.remove::<Rect>(popup_rect_id);
                });
            }
        });
    max_ov = max_ov.max((resp.response.rect.width() - outer_w).max(0.0));
    max_ov
}

fn compute_source_hover_popup_pos(
    pointer_pos: egui::Pos2,
    screen: Rect,
    popup_w: f32,
    scroll_max_h: f32,
    line_h: f32,
    full_text: &str,
) -> egui::Pos2 {
    let est_lines = full_text.lines().count().clamp(1, 10) as f32;
    let est_total_h = (est_lines * line_h + 56.0).min(scroll_max_h + 56.0);
    let min_x = screen.left() + 8.0;
    let max_x = (screen.right() - popup_w - 8.0).max(min_x);
    let min_y = screen.top() + 8.0;
    let max_y = (screen.bottom() - est_total_h - 8.0).max(min_y);
    // Anchor directly under the pointer (slight inset so cursor starts inside the popup frame).
    let x = (pointer_pos.x - 20.0).clamp(min_x, max_x);
    let y = (pointer_pos.y - 14.0).clamp(min_y, max_y);
    egui::pos2(x, y)
}

#[allow(clippy::too_many_arguments)]
fn draw_system_debug_diagnostics(
    ui: &mut Ui,
    outer_w: f32,
    pipeline_cols: usize,
    tab_overflow_pt: f32,
    profile: &SystemDisplayProfile,
    collapsed: &mut std::collections::BTreeSet<String>,
    show_expl: bool,
    lang: Language,
    pal: Palette,
    actions: &mut ViewActions,
    toggle_debug_drawer: &mut bool,
) -> f32 {
    let summary = profile.sources_summary();
    let expanded = !collapsed.contains("sys_debug_diag");
    let arrow = if expanded { "▼" } else { "▶" };
    let title = match lang {
        Language::Ru => "Debug & Diagnostics (статистика проб и предупреждения)",
        Language::En => "Debug & Diagnostics (probe stats & warnings)",
    };
    let margin = 10.0_f32;
    let inner_w = (outer_w - margin * 2.0 - 2.0).max(160.0);
    let mut max_ov: f32 = 0.0;

    let resp = Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(margin as i8))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            draw_split_bar(
                ui,
                "sys_debug_diag_header",
                10.0,
                |ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new(format!("{arrow}  {title}")).strong())
                                .frame(false),
                        )
                        .clicked()
                    {
                        toggle_collapsed_id(collapsed, "sys_debug_diag");
                    }
                },
                |ui| {
                    let drawer_lbl = t(lang, TextKey::DebugPanelTitle);
                    if ui.small_button(drawer_lbl).clicked() {
                        *toggle_debug_drawer = true;
                    }
                },
            );
            if !expanded {
                return;
            }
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
                let specs = if show_expl {
                    SYS_SLOW_COLS
                } else {
                    SYS_SLOW_COLS_COMPACT
                };
                let widths = solve_column_widths(inner_w, specs, SYS_TABLE_PARAMS);
                let headers: Vec<&str> = match (lang, show_expl) {
                    (Language::Ru, true) => vec!["Время µs", "Источник", "Статус", "Пояснение"],
                    (Language::En, true) => vec!["Time µs", "Source", "Status", "Explanation"],
                    (Language::Ru, false) => vec!["Время µs", "Источник", "Статус"],
                    (Language::En, false) => vec!["Time µs", "Source", "Status"],
                };
                max_ov = max_ov.max(
                    (draw_sys_table_header(ui, inner_w, &widths, specs, &headers, pal) - inner_w)
                        .max(0.0),
                );
                for (row_idx, s) in slowest.iter().enumerate() {
                    let used = draw_table_row(
                        ui,
                        inner_w,
                        &widths,
                        specs,
                        SYS_TABLE_PARAMS,
                        sys_row_style(row_idx, pal),
                        |ui, col, _spec| match col {
                            0 => {
                                ui.label(
                                    RichText::new(format!("{} µs", s.duration_us))
                                        .monospace()
                                        .small()
                                        .color(pal.accent),
                                );
                            }
                            1 => {
                                ui.vertical(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&s.location).monospace().small(),
                                        )
                                        .wrap(),
                                    );
                                    let copy_lbl = match lang {
                                        Language::Ru => "Коп.",
                                        Language::En => "Copy",
                                    };
                                    if ui.small_button(copy_lbl).clicked() {
                                        actions.copy_text = Some(s.location.clone());
                                    }
                                });
                            }
                            2 => {
                                ui.label(
                                    RichText::new(s.status.label(lang))
                                        .small()
                                        .strong()
                                        .color(source_status_color(s.status, pal)),
                                );
                            }
                            3 => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(explain_source_status(s.status, lang))
                                            .small()
                                            .color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                            _ => {}
                        },
                    );
                    max_ov = max_ov.max((used - inner_w).max(0.0));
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

            ui.add_space(6.0);
            let layout_txt = format!(
                "Tab 2 layout: width={outer_w:.0} pt · pipeline_cols={pipeline_cols} · overflow={tab_overflow_pt:.1} pt"
            );
            ui.add(
                egui::Label::new(RichText::new(layout_txt).monospace().small().color(
                    if tab_overflow_pt > 0.5 {
                        pal.growing
                    } else {
                        pal.text_muted
                    },
                ))
                .wrap(),
            );
        });
    max_ov = max_ov.max((resp.response.rect.width() - outer_w).max(0.0));
    max_ov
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

fn draw_system_doctor_card(
    ui: &mut Ui,
    outer_w: f32,
    sys_display: &mut SystemDisplayUiState,
    lang: Language,
    pal: Palette,
    actions: &mut ViewActions,
) -> f32 {
    let mut overflow_pt = 0.0_f32;
    let frame_inner_w = (outer_w - 22.0).max(160.0);
    let resp = Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_max_width(frame_inner_w);
            let mut rerun = false;
            let mut copy_report = false;
            draw_split_bar(
                ui,
                "sys_doctor_header",
                8.0,
                |ui| {
                    let title = match lang {
                        Language::Ru => "System Doctor (самодиагностика окружения)",
                        Language::En => "System Doctor (Environment Self-Check)",
                    };
                    ui.label(RichText::new(title).strong().color(pal.accent));
                    if let Some(rep) = sys_display.doctor_report.as_ref() {
                        let status_color = match rep.overall_status {
                            DoctorOverallStatus::Ready => pal.ok,
                            DoctorOverallStatus::ReadyWithWarnings => pal.growing,
                            DoctorOverallStatus::ActionRequired => pal.orphaned,
                        };
                        ui.label(
                            RichText::new(format!(
                                "{} (OK={} WARN={} FAIL={} INFO={})",
                                rep.overall_status.headline(lang),
                                rep.ok_count,
                                rep.warn_count,
                                rep.fail_count,
                                rep.info_count
                            ))
                            .small()
                            .color(status_color),
                        );
                    }
                },
                |ui| {
                    let btn_lbl = match (lang, sys_display.doctor_report.is_some()) {
                        (Language::Ru, false) => "Запустить проверку",
                        (Language::Ru, true) => "Проверить снова",
                        (Language::En, false) => "Run Doctor",
                        (Language::En, true) => "Re-run Doctor",
                    };
                    if ui.small_button(btn_lbl).clicked() {
                        rerun = true;
                    }
                    if sys_display.doctor_report.is_some() {
                        let copy_lbl = match lang {
                            Language::Ru => "Копировать отчёт",
                            Language::En => "Copy Report",
                        };
                        if ui.small_button(copy_lbl).clicked() {
                            copy_report = true;
                        }
                    }
                },
            );
            if rerun {
                sys_display.run_doctor(lang);
            }
            if copy_report {
                if let Some(rep) = sys_display.doctor_report.as_ref() {
                    actions.copy_text = Some(format_doctor_text(rep, lang, false, false));
                }
            }

            if let Some(rep) = sys_display.doctor_report.as_ref() {
                ui.add_space(6.0);
                let cols = [
                    ColumnSpec::fixed("status", 58.0, ColumnAlign::Left),
                    ColumnSpec::flex("check", 110.0, None, 1.2, ColumnAlign::Left),
                    ColumnSpec::flex("result", 160.0, None, 2.5, ColumnAlign::Left),
                ];
                let widths = solve_column_widths(frame_inner_w, &cols, SYS_TABLE_PARAMS);
                let header_style = RowStyle::flat(pal.bg_card_alt, 4);
                let headers = match lang {
                    Language::Ru => ["Статус", "Проверка", "Результат / рекомендация"],
                    Language::En => ["Status", "Check", "Result / Fix"],
                };
                let hdr_used = draw_table_header(
                    ui,
                    frame_inner_w,
                    &widths,
                    &cols,
                    SYS_TABLE_PARAMS,
                    header_style,
                    |ui, idx, _spec| {
                        ui.label(
                            RichText::new(headers[idx])
                                .small()
                                .strong()
                                .color(pal.text_muted),
                        );
                    },
                );
                overflow_pt = overflow_pt.max((hdr_used - frame_inner_w).max(0.0));
                for (row_idx, item) in rep.checks.iter().enumerate() {
                    let badge_color = match item.status {
                        DoctorStatus::Ok => pal.ok,
                        DoctorStatus::Info => pal.accent,
                        DoctorStatus::Warn => pal.growing,
                        DoctorStatus::Fail => pal.orphaned,
                    };
                    let mut detail_text = item.summary.clone();
                    if let Some(rem) = item.remediation.as_deref() {
                        detail_text.push_str("\n→ ");
                        detail_text.push_str(rem);
                    }
                    let bg = if row_idx % 2 == 1 {
                        pal.bg_card_alt
                    } else {
                        pal.bg_card
                    };
                    let row_style = RowStyle::flat(bg, 4);
                    let used = draw_table_row(
                        ui,
                        frame_inner_w,
                        &widths,
                        &cols,
                        SYS_TABLE_PARAMS,
                        row_style,
                        |ui, col_idx, _spec| match col_idx {
                            0 => {
                                ui.label(
                                    RichText::new(item.status.badge())
                                        .monospace()
                                        .small()
                                        .color(badge_color),
                                );
                            }
                            1 => {
                                ui.add(
                                    egui::Label::new(RichText::new(&item.title).small()).wrap(),
                                );
                            }
                            _ => {
                                ui.add(
                                    egui::Label::new(RichText::new(&detail_text).small()).wrap(),
                                );
                            }
                        },
                    );
                    overflow_pt = overflow_pt.max((used - frame_inner_w).max(0.0));
                }
            } else {
                ui.add_space(4.0);
                let hint = match lang {
                    Language::Ru => "Нажмите «Запустить проверку» для быстрой неинтрузивной диагностики ОС, прав, сокетов, DRM и библиотек GUI.",
                    Language::En => "Click \"Run Doctor\" for a fast non-intrusive check of OS, permissions, sockets, DRM, and GUI libraries.",
                };
                ui.add(egui::Label::new(RichText::new(hint).small().color(pal.text_muted)).wrap());
            }
        });
    overflow_pt.max((resp.response.rect.width() - outer_w).max(0.0))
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
            let dbg_title = match lang {
                Language::Ru => format!(
                    "{} (записей: {})",
                    t(lang, TextKey::DebugPanelTitle),
                    log_buffer.len()
                ),
                Language::En => format!(
                    "{} ({} entries)",
                    t(lang, TextKey::DebugPanelTitle),
                    log_buffer.len()
                ),
            };
            ui.label(RichText::new(dbg_title).strong());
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
            let dbg_scroll_out = ScrollArea::vertical()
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
            isolate_inner_scroll_wheel(
                ui,
                dbg_scroll_out.inner_rect,
                dbg_scroll_out.content_size.y,
            );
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
                let monitors_label = srv
                    .monitor_summary
                    .map_or_else(|| "N/A".to_owned(), |m| m.compact_label());
                ui.label(
                    RichText::new(format!(
                        "XRes: {:?} | poll: {} ms | RECORD: {} | RandR: {} | SHM: {} | XFixes: {} | Monitors: {}",
                        srv.extensions.xres_version,
                        srv.poll_duration_ms,
                        srv.extensions.has_record,
                        srv.extensions.has_randr,
                        srv.extensions.has_shm,
                        srv.extensions.has_xfixes,
                        monitors_label,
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
    vm: &mut GuiViewModel,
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
        Language::Ru => format!(
            "Здоровье и лимиты сервера (29-бит XID) [{}]",
            health.level.as_str()
        ),
        Language::En => format!(
            "Server Health & Limits (29-bit XID) [{}]",
            health.level.as_str()
        ),
    };

    draw_collapsible_block(ui, vm, "server_health", &title, pal, level_color, |ui| {
        ui.add(
            egui::Label::new(
                RichText::new(health.format_compact_header())
                    .monospace()
                    .small(),
            )
            .wrap(),
        );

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

/// Data descriptor for a single responsive KPI chip inside [`draw_kpi_chip_grid`].
#[derive(Debug, Clone, Copy)]
struct KpiChip<'a> {
    label: &'a str,
    value: &'a str,
    color: Color32,
}

impl<'a> KpiChip<'a> {
    const fn new(label: &'a str, value: &'a str, color: Color32) -> Self {
        Self {
            label,
            value,
            color,
        }
    }
}

/// Renders a responsive grid of equal-width KPI chips so ALL chips resize proportionally
/// together when the window narrows instead of collapsing only the last chip to 1 char/line.
fn draw_kpi_chip_grid(ui: &mut Ui, pal: Palette, chips: &[KpiChip<'_>]) {
    if chips.is_empty() {
        return;
    }
    let avail_w = ui.available_width().max(120.0);
    let gap = 6.0_f32;
    let grid = solve_card_grid(avail_w, chips.len(), 110.0, 260.0, gap, 0.0);
    let cols = grid.cols_per_row.max(1);
    let chip_w = grid.card_width.max(80.0);

    for row in chips.chunks(cols) {
        let row_cols = row.len();
        let row_chip_w = ((avail_w - gap * (row_cols.saturating_sub(1) as f32))
            / (row_cols.max(1) as f32))
            .clamp(chip_w.min(avail_w), avail_w);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for chip in row {
                let inner_w = (row_chip_w - 16.0 - 2.0).max(40.0);
                Frame::new()
                    .fill(pal.bg_card_alt)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_min_width(inner_w);
                        ui.set_max_width(inner_w);
                        ui.vertical(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{}:", chip.label))
                                        .small()
                                        .color(pal.text_muted),
                                )
                                .truncate(),
                            );
                            let full = format!("{}: {}", chip.label, chip.value);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(chip.value)
                                        .monospace()
                                        .strong()
                                        .color(chip.color),
                                )
                                .truncate(),
                            )
                            .on_hover_text(full);
                        });
                    });
            }
        });
        ui.add_space(4.0);
    }
}

/// Renders a styled card whose body can be expanded/collapsed via its `▼`/`▶` header button.
fn draw_collapsible_block(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    block_id: &str,
    title: &str,
    pal: Palette,
    border_color: Color32,
    add_contents: impl FnOnce(&mut Ui),
) {
    let expanded = vm.is_block_expanded(block_id);
    let arrow = if expanded { "▼" } else { "▶" };
    let avail_w = ui.available_width().max(120.0);
    let inner_w = (avail_w - 18.0).max(80.0);
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0_f32, border_color))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            let btn = ui.add(
                egui::Button::new(RichText::new(format!("{arrow}  {title}")).strong()).frame(false),
            );
            if btn.clicked() {
                vm.toggle_block(block_id);
            }
            if expanded {
                ui.add_space(4.0);
                add_contents(ui);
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
                protocol: display_inspector_core::ClientProtocol::X11,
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
                monitor_summary: None,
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
                protocol: display_inspector_core::ClientProtocol::X11,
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
            gpu_metrics: None,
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

        // Verify wide / full-window side-by-side mode renders without overflow.
        let mut history = HistoryBuffer::new(DEFAULT_MAX_RECORDS);
        for i in 0..5usize {
            history.record_snapshot(
                &make_snap(i as u64),
                1_700_000_000 + i as u64,
                0,
                Vec::new(),
            );
        }
        let wide_state = SharedGuiState {
            mode: SessionMode::AppWatch {
                client_id: 0x0040_0000,
                watch_state: WatchState::Active,
            },
            history,
            generation: 5,
            ..SharedGuiState::default()
        };
        let mut vm = GuiViewModel::new(Language::En, false);
        let mut plot_cache = PlotCache::default();
        let mut actions = ViewActions::default();
        let ctx = egui::Context::default();
        let wide_screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1440.0, 900.0));
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(wide_screen),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(Frame::NONE)
                    .show(ctx, |ui| {
                        draw_app_watch_view(
                            ui,
                            &mut vm,
                            &wide_state,
                            &log_buffer,
                            pal,
                            &mut plot_cache,
                            &mut actions,
                        );
                    });
            },
        );
        assert!(
            vm.layout_diag.last_table_overflow_pt() <= 0.5,
            "wide side-by-side: table `{}` overflowed by {} pt",
            vm.layout_diag.last_table_label,
            vm.layout_diag.last_table_overflow_pt()
        );
        assert_eq!(vm.layout_diag.last_table_label, "History");
    }

    #[test]
    fn collapsible_blocks_and_display_badge_behave_cleanly() {
        let mut vm = GuiViewModel::new(Language::En, false);
        assert!(vm.is_block_expanded("watch_kpi"));
        vm.toggle_block("watch_kpi");
        assert!(!vm.is_block_expanded("watch_kpi"));
        vm.toggle_block("watch_kpi");
        assert!(vm.is_block_expanded("watch_kpi"));

        vm.discovered_displays = vec![display_inspector_core::DiscoveredDisplay {
            display: ":0".to_owned(),
            display_number: Some(0),
            transport: display_inspector_core::DisplayTransport::UnixSocket,
            server_kind: display_inspector_core::DiscoveredServerKind::Unknown,
            owner_uid: Some(1000),
            owner_name: Some("user".to_owned()),
            auth_path: None,
            auth_status: display_inspector_core::AuthFileStatus::Readable,
            availability: display_inspector_core::DisplayAvailability::Available,
            is_current: true,
            hint: None,
        }];
        let badge = vm.resolve_display_badge(":0", None);
        assert_eq!(badge, "X11");
        assert_ne!(badge, "Unknown");
    }

    #[test]
    fn headless_system_display_wayland_xwayland_no_overflow() {
        use display_inspector_core::{
            AuthFileCandidate, DataSourceKind, DataSourceRecord, DisplayPipelineSummary,
            DisplayProcessInfo, DisplayProcessRole, DisplaySocketInfo, DisplaySocketKind,
            DisplayStackInfo, FramebufferInfo, GpuAdapterInfo, GraphicsOutputsInfo,
            LibraryProbeInfo, MonitorConnectorInfo, OsPlatformInfo, PipelineStage,
            PrimaryDisplayMethod, SecurityContextInfo,
        };

        let long_path = format!("/very/long/{}/xauth", "segment".repeat(36));
        assert!(long_path.len() > 250);

        let profile = SystemDisplayProfile {
            collected_at: "2026-12-27 00:00:00".to_owned(),
            total_duration_ms: 12,
            pipeline: DisplayPipelineSummary {
                primary_method: PrimaryDisplayMethod::WaylandWithXWayland,
                headline_en: "Applications render via Wayland compositor with XWayland bridge for legacy X11 clients.".to_owned(),
                headline_ru: "Приложения выводятся через Wayland-композитор с мостом XWayland для X11-клиентов.".to_owned(),
                stages: (1..=6)
                    .map(|i| PipelineStage {
                        stage_en: "Pipeline Stage",
                        stage_ru: "Этап пайплайна",
                        value: format!("stage_{i}_{}", "token".repeat(6)),
                        explanation_en: "Detailed explanation of this display pipeline stage for Wayland + XWayland.".to_owned(),
                        explanation_ru: "Подробное пояснение этапа вывода для Wayland + XWayland.".to_owned(),
                    })
                    .collect(),
            },
            os: OsPlatformInfo {
                distro_pretty_name: Some("Ubuntu 24.04.1 LTS".to_owned()),
                distro_id: Some("ubuntu".to_owned()),
                distro_version: Some("24.04".to_owned()),
                distro_codename: Some("noble".to_owned()),
                astra_version: None,
                kernel_release: Some("6.8.0-generic".to_owned()),
                kernel_version: Some("#1 SMP PREEMPT_DYNAMIC".to_owned()),
                kernel_cmdline: Some("quiet splash".to_owned()),
                arch: "x86_64",
                hostname: Some("testhost".to_owned()),
                uptime_seconds: Some(3600),
                init_process: Some("systemd".to_owned()),
                glibc_version: Some("2.39".to_owned()),
                virtualization_hint: Some("kvm".to_owned()),
                container_runtime: None,
            },
            security: SecurityContextInfo {
                uid: Some(1000),
                gid: Some(1000),
                username: Some("tester".to_owned()),
                home_dir: Some("/home/tester".to_owned()),
                xdg_runtime_dir: Some("/run/user/1000".to_owned()),
                proc_hidepid: Some("2".to_owned()),
                parsec_detected: false,
                parsec_attr: None,
                astra_digsig_dir_present: false,
                apparmor_enabled: Some(true),
                apparmor_profile: Some("unconfined".to_owned()),
                selinux_mode: Some("disabled".to_owned()),
                remote_session_kind: None,
                term: Some("xterm-256color".to_owned()),
            },
            display_stack: DisplayStackInfo {
                session_type: Some("wayland".to_owned()),
                current_desktop: Some("GNOME".to_owned()),
                desktop_session: Some("ubuntu".to_owned()),
                session_desktop: Some("ubuntu".to_owned()),
                seat: Some("seat0".to_owned()),
                vtnr: Some("2".to_owned()),
                display_env: Some(":0".to_owned()),
                wayland_display_env: Some("wayland-0".to_owned()),
                xauthority_env: Some(long_path.clone()),
                toolkit_hints: vec![("QT_QPA_PLATFORM".to_owned(), "xcb".to_owned())],
                processes: vec![DisplayProcessInfo {
                    pid: 4242,
                    role: DisplayProcessRole::DisplayServer,
                    comm: "Xwayland".to_owned(),
                    cmdline: format!("/usr/bin/Xwayland :0 -auth {long_path}"),
                }],
                sockets: vec![DisplaySocketInfo {
                    kind: DisplaySocketKind::X11Filesystem,
                    path: "/tmp/.X11-unix/X0".to_owned(),
                    accessible: true,
                }],
                auth_candidates: vec![AuthFileCandidate {
                    path: long_path.clone(),
                    status: SourceAccessStatus::Read,
                    size_bytes: Some(128),
                }],
            },
            graphics: GraphicsOutputsInfo {
                dri_nodes: vec![
                    ("/dev/dri/card0".to_owned(), true),
                    ("/dev/dri/renderD128".to_owned(), true),
                ],
                gpus: vec![GpuAdapterInfo {
                    card_name: "card0".to_owned(),
                    driver: Some("i915".to_owned()),
                    pci_id: Some("0000:00:02.0".to_owned()),
                    vendor_id: Some("0x8086".to_owned()),
                    device_id: Some("0x46a6".to_owned()),
                }],
                connectors: vec![MonitorConnectorInfo {
                    name: "card0-HDMI-A-1".to_owned(),
                    status: "connected".to_owned(),
                    enabled: Some("enabled".to_owned()),
                    dpms: Some("On".to_owned()),
                    preferred_mode: Some("1920x1080".to_owned()),
                    mode_count: 10,
                    edid_bytes: Some(0),
                }],
                framebuffers: vec![FramebufferInfo {
                    name: "fb0".to_owned(),
                    driver_name: Some("i915drmfb".to_owned()),
                    virtual_size: Some("1920x1080".to_owned()),
                    bits_per_pixel: Some("32".to_owned()),
                }],
                font_dirs: vec![("/usr/share/fonts/truetype".to_owned(), 42)],
                cyrillic_font_matches: vec!["DejaVuSansMono.ttf".to_owned()],
                gui_libraries: vec![LibraryProbeInfo {
                    name: "libGL.so.1",
                    found_path: Some(long_path.clone()),
                    purpose_en: "OpenGL runtime for hardware rendering.",
                    purpose_ru: "OpenGL runtime для аппаратного рендера.",
                }],
            },
            sources: vec![DataSourceRecord {
                category: InfoCategory::DisplayServerAndStack,
                kind: DataSourceKind::File,
                location: long_path.clone(),
                status: SourceAccessStatus::Read,
                purpose_en: "X11 authorization cookie file (masked).",
                purpose_ru: "Файл авторизации X11 (скрыт).",
                summary: "128 B".to_owned(),
                full_summary: None,
                duration_us: 45,
            }],
            warnings: vec![format!("Sample warning with unbroken path: {long_path}")],
        };

        let pal = Palette::for_theme(ThemeMode::Dark);
        let min_w = compute_min_window_size_pt()[0];
        for width in [min_w, 920.0, 1440.0] {
            for show_expl in [true, false] {
                let mut vm = GuiViewModel::new(Language::En, false);
                vm.system_profile = Some(profile.clone());
                vm.sys_display.show_explanations = show_expl;
                let mut actions = ViewActions::default();
                let ctx = egui::Context::default();
                let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(width, 900.0));
                let raw = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };

                let _ = ctx.run(raw, |ctx| {
                    egui::CentralPanel::default()
                        .frame(Frame::NONE)
                        .show(ctx, |ui| {
                            draw_system_display_view(ui, &mut vm, pal, &mut actions);
                        });
                });

                assert_eq!(vm.layout_diag.last_table_label, "SystemDisplay");
                assert!(
                    vm.layout_diag.last_table_overflow_pt() <= 1.0,
                    "width={width} show_expl={show_expl}: overflow {} pt",
                    vm.layout_diag.last_table_overflow_pt()
                );
            }
        }
    }

    #[test]
    fn source_hover_popup_stays_under_pointer_and_clamped_to_screen() {
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1200.0, 800.0));
        let popup_w = screen.width() / 3.0;
        let line_h = 14.0;
        let scroll_max_h = line_h * 10.5;
        let long_text = (0..30)
            .map(|i| format!("line {i}: value"))
            .collect::<Vec<_>>()
            .join("\n");

        for pointer in [
            egui::pos2(500.0, 400.0),
            egui::pos2(1180.0, 780.0),
            egui::pos2(10.0, 10.0),
        ] {
            let pos = compute_source_hover_popup_pos(
                pointer,
                screen,
                popup_w,
                scroll_max_h,
                line_h,
                &long_text,
            );
            let est_h = scroll_max_h + 56.0;
            let rect = Rect::from_min_size(pos, egui::vec2(popup_w, est_h));
            assert!(
                rect.left() >= screen.left() && rect.right() <= screen.right(),
                "popup x out of bounds for {pointer:?}: {rect:?}"
            );
            assert!(
                rect.top() >= screen.top() && rect.bottom() <= screen.bottom(),
                "popup y out of bounds for {pointer:?}: {rect:?}"
            );
            assert!(
                rect.contains(pointer),
                "popup must open under pointer {pointer:?}: {rect:?}"
            );
        }
    }
}
