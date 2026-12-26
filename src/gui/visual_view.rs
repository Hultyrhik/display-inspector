//! `egui` renderer of the `AppWatch` → `Visual Elements` sub-tab (Task 029).
//!
//! All state/logic lives in [`super::visual_vm`]; this file only paints.
//! No horizontal scroll areas: cards and rows wrap (`horizontal_wrapped`).

use std::time::{Duration, Instant};

use display_inspector_core::{
    format_bytes_compact, format_client_id, CapturedImage, ElementLeakState, Language,
    ResourceKind, VisualCaptureStatus, VisualElementEntry,
};
use egui::{
    pos2, vec2, Color32, CornerRadius, Frame, Rect, RichText, ScrollArea, Sense, Stroke,
    TextureOptions, Ui,
};

use super::theme::Palette;
use super::viewmodel::GuiViewModel;
use super::views::ViewActions;
use super::visual_vm::{
    describe_pixels, effective_scale, element_debug_text, opaque_explanation, probe_pixel,
    rgba_hex, tr, BackgroundMode, GalleryRow, VisualFilter, VisualSort, ZoomMode,
};
use super::worker::WorkerCommand;

const AUTO_CAPTURE_INTERVAL: Duration = Duration::from_secs(2);
const CARD_THUMB: f32 = 112.0;

/// Renders the whole visual sub-tab.
pub fn draw_visual_tab(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    client_id: u32,
    pal: Palette,
    actions: &mut ViewActions,
) {
    let lang = vm.lang;

    // First open (or leak-banner jump) triggers exactly one on-demand capture.
    let f5 = ui.input(|i| i.key_pressed(egui::Key::F5));
    let auto_due = vm.visual.auto_capture
        && vm
            .visual
            .last_capture_at
            .is_none_or(|t| t.elapsed() >= AUTO_CAPTURE_INTERVAL);
    if !vm.visual.capture_pending && (vm.visual.snapshot.is_none() || f5 || auto_due) {
        request_capture(vm, client_id, actions);
    }
    if vm.visual.auto_capture {
        ui.ctx().request_repaint_after(AUTO_CAPTURE_INTERVAL);
    }

    draw_top_bar(ui, vm, client_id, pal, actions);
    ui.separator();

    if vm.visual.snapshot.is_none() {
        ui.label(RichText::new(tr(lang, "Capturing…", "Захват…")).color(pal.text_muted));
        return;
    }

    if vm.visual.selected_xid.is_some() {
        draw_lightbox(ui, vm, pal, actions);
        return;
    }

    ScrollArea::vertical()
        .id_salt("visual_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            draw_spotlight(ui, vm, pal);
            draw_window_tree(ui, vm, pal);
            draw_gallery(ui, vm, pal);
        });
}

fn request_capture(vm: &mut GuiViewModel, client_id: u32, actions: &mut ViewActions) {
    vm.visual.capture_pending = true;
    vm.visual.last_capture_at = Some(Instant::now());
    actions.commands.push(WorkerCommand::CaptureVisuals {
        client_id,
        only_leaking: false,
    });
}

fn draw_top_bar(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    client_id: u32,
    pal: Palette,
    actions: &mut ViewActions,
) {
    let lang = vm.lang;
    ui.horizontal_wrapped(|ui| {
        let busy = vm.visual.capture_pending;
        if ui
            .add_enabled(
                !busy,
                egui::Button::new(tr(lang, "Capture Now (F5)", "Захватить снимок (F5)")),
            )
            .clicked()
        {
            request_capture(vm, client_id, actions);
        }
        ui.checkbox(
            &mut vm.visual.auto_capture,
            tr(lang, "Auto-capture (2s)", "Автозахват (2с)"),
        );
        if let Some(snap) = &vm.visual.snapshot {
            ui.label(
                RichText::new(format!(
                    "{} — {} ms",
                    snap.timestamp, snap.capture_stats.total_duration_ms
                ))
                .color(pal.text_muted),
            );
        }
    });

    let c = vm.visual.counts();
    ui.horizontal_wrapped(|ui| {
        let pills = [
            (
                VisualFilter::All,
                format!("{} ({})", tr(lang, "All", "Все"), c.all),
            ),
            (
                VisualFilter::Leaking,
                format!(
                    "🔥 {} ({})",
                    tr(lang, "Leaking / New", "Утекающие / Новые"),
                    c.leaking
                ),
            ),
            (
                VisualFilter::Orphaned,
                format!("☠ {} ({})", tr(lang, "Orphaned", "Осиротевшие"), c.orphaned),
            ),
            (
                VisualFilter::Windows,
                format!("{} ({})", tr(lang, "Windows", "Окна"), c.windows),
            ),
            (
                VisualFilter::Pixmaps,
                format!("{} ({})", tr(lang, "Pixmaps", "Пиксмапы"), c.pixmaps),
            ),
            (
                VisualFilter::Cursors,
                format!("{} ({})", tr(lang, "Cursors", "Курсоры"), c.cursors),
            ),
            (
                VisualFilter::Other,
                format!("{} ({})", tr(lang, "Other", "Прочие"), c.other),
            ),
        ];
        for (f, label) in pills {
            if ui.selectable_label(vm.visual.filter == f, label).clicked() {
                vm.visual.filter = f;
            }
        }
    });

    ui.horizontal_wrapped(|ui| {
        ui.checkbox(
            &mut vm.visual.group_duplicates,
            tr(
                lang,
                "Group leak duplicates",
                "Группировать дубликаты утечек",
            ),
        );
        let sort_label = |s: VisualSort| match s {
            VisualSort::LeaksFirst => tr(lang, "Leaks first", "Утечки сверху"),
            VisualSort::Size => tr(lang, "Size (bytes)", "Размер (байты)"),
            VisualSort::Age => tr(lang, "Age (newest first)", "Возраст (новые сверху)"),
            VisualSort::Resolution => tr(lang, "Resolution (W×H)", "Разрешение (W×H)"),
            VisualSort::Xid => "XID",
        };
        egui::ComboBox::from_id_salt("visual_sort")
            .selected_text(sort_label(vm.visual.sort))
            .show_ui(ui, |ui| {
                for s in [
                    VisualSort::LeaksFirst,
                    VisualSort::Size,
                    VisualSort::Age,
                    VisualSort::Resolution,
                    VisualSort::Xid,
                ] {
                    ui.selectable_value(&mut vm.visual.sort, s, sort_label(s));
                }
            });
        ui.add(
            egui::TextEdit::singleline(&mut vm.visual.search)
                .hint_text(tr(
                    lang,
                    "Search XID / title / type / method",
                    "Поиск: XID / заголовок / тип / метод",
                ))
                .desired_width(220.0),
        );
    });
}

fn draw_spotlight(ui: &mut Ui, vm: &mut GuiViewModel, pal: Palette) {
    let lang = vm.lang;
    let sp = vm.visual.spotlight();
    if sp.leaking == 0 && sp.orphaned == 0 {
        return;
    }
    Frame::new()
        .fill(pal.bg_card_alt)
        .stroke(Stroke::new(1.2_f32, pal.orphaned))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(tr(
                        lang,
                        "What leaking elements look like",
                        "Как выглядят утекающие элементы",
                    ))
                    .strong()
                    .color(pal.orphaned),
                );
                ui.label(format!(
                    "{}: {} · {}: {} · {}: {}",
                    tr(lang, "leaking", "утекающих"),
                    sp.leaking,
                    tr(lang, "orphaned", "осиротевших"),
                    sp.orphaned,
                    tr(lang, "memory lost", "потеряно"),
                    format_bytes_compact(sp.leaked_bytes)
                ));
            });
            if !sp.top_clusters.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for (xid, count, bytes, w, h) in &sp.top_clusters {
                        if let Some(entry) = vm
                            .visual
                            .snapshot
                            .clone()
                            .and_then(|s| s.elements.iter().find(|e| e.xid == *xid).cloned())
                        {
                            thumbnail(
                                ui,
                                &mut vm.visual.textures,
                                &entry,
                                48.0,
                                vm.visual.background,
                            );
                        }
                        ui.label(format!(
                            "×{count} {w}×{h} — {} {}",
                            format_bytes_compact(*bytes),
                            tr(lang, "wasted", "впустую")
                        ));
                        if ui.small_button(tr(lang, "Open", "Открыть")).clicked() {
                            vm.visual.open(*xid);
                        }
                    }
                });
            }
        });
    ui.add_space(6.0);
}

fn draw_window_tree(ui: &mut Ui, vm: &mut GuiViewModel, pal: Palette) {
    let lang = vm.lang;
    let Some(snap) = vm.visual.snapshot.clone() else {
        return;
    };
    let windows: Vec<&VisualElementEntry> = snap
        .elements
        .iter()
        .filter(|e| e.resource_kind == ResourceKind::Window)
        .collect();
    egui::CollapsingHeader::new(format!(
        "{} ({})",
        tr(
            lang,
            "Program output (windows and sub-windows)",
            "Вывод программы (окна и под-окна)"
        ),
        windows.len()
    ))
    .default_open(true)
    .show(ui, |ui| {
        if windows.is_empty() {
            ui.label(
                RichText::new(tr(
                    lang,
                    "No windows: native Wayland client or windowless X11 client.",
                    "Окон нет: нативный Wayland-клиент или X11-клиент без окон.",
                ))
                .color(pal.text_muted),
            );
            return;
        }
        let ids: Vec<u32> = windows.iter().map(|w| w.xid).collect();
        let roots: Vec<u32> = windows
            .iter()
            .filter(|w| w.parent_xid.is_none_or(|p| !ids.contains(&p)))
            .map(|w| w.xid)
            .collect();
        for r in roots {
            draw_tree_node(ui, vm, &windows, r, 0, pal);
        }
    });
    ui.add_space(6.0);
}

fn draw_tree_node(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    windows: &[&VisualElementEntry],
    xid: u32,
    depth: usize,
    pal: Palette,
) {
    let lang = vm.lang;
    let Some(w) = windows.iter().find(|w| w.xid == xid) else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        ui.add_space(14.0 * depth as f32);
        let geo = w.geometry.map_or_else(String::new, |g| {
            let state = match (g.mapped, g.override_redirect) {
                (_, Some(true)) => "OverrideRedirect",
                (Some(true), _) => "Mapped",
                (Some(false), _) => "Unmapped",
                _ => "",
            };
            format!("({}, {}) {}×{} {state}", g.x, g.y, g.width, g.height)
        });
        let method = match &w.capture_status {
            VisualCaptureStatus::Captured { method, .. } => method.as_str(),
            other => other.badge(),
        };
        if ui
            .link(format!(
                "{} {}",
                format_client_id(w.xid),
                if w.title_or_label.is_empty() {
                    tr(lang, "(untitled)", "(без названия)")
                } else {
                    &w.title_or_label
                }
            ))
            .clicked()
        {
            vm.visual.open(w.xid);
        }
        ui.label(RichText::new(geo).color(pal.text_muted));
        ui.label(
            RichText::new(format!("[{method}]"))
                .small()
                .color(pal.accent),
        );
    });
    if depth < 16 {
        let children: Vec<u32> = windows
            .iter()
            .filter(|c| c.parent_xid == Some(xid))
            .map(|c| c.xid)
            .collect();
        for c in children {
            draw_tree_node(ui, vm, windows, c, depth + 1, pal);
        }
    }
}

fn draw_gallery(ui: &mut Ui, vm: &mut GuiViewModel, pal: Palette) {
    let lang = vm.lang;
    let Some(snap) = vm.visual.snapshot.clone() else {
        return;
    };
    for w in &snap.warnings {
        ui.colored_label(pal.suspected, w);
    }
    let rows = vm.visual.gallery_rows();
    if rows.is_empty() {
        ui.label(
            RichText::new(tr(
                lang,
                "No elements match the current filter (the client may have no leaks).",
                "Нет элементов по текущему фильтру (у клиента может не быть утечек).",
            ))
            .color(pal.text_muted),
        );
        return;
    }
    ui.horizontal_wrapped(|ui| {
        for row in rows {
            match row {
                GalleryRow::Single(i) => draw_card(ui, vm, &snap.elements[i], pal),
                GalleryRow::Group { key, indices } => {
                    let first = &snap.elements[indices[0]];
                    let total: u64 = indices
                        .iter()
                        .map(|&i| snap.elements[i].server_bytes.unwrap_or(0))
                        .sum();
                    let (w, h) = first.geometry.map_or((0, 0), |g| (g.width, g.height));
                    let expanded = vm.visual.expanded_groups.contains(&key);
                    Frame::new()
                        .fill(pal.bg_card_alt)
                        .stroke(Stroke::new(1.5_f32, pal.suspected))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_width(CARD_THUMB + 40.0);
                            thumbnail(
                                ui,
                                &mut vm.visual.textures,
                                first,
                                CARD_THUMB,
                                vm.visual.background,
                            );
                            ui.label(
                                RichText::new(format!(
                                    "×{} {} {w}×{h}",
                                    indices.len(),
                                    first.resource_kind.as_str()
                                ))
                                .strong(),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{} {}",
                                    format_bytes_compact(total),
                                    tr(lang, "wasted", "впустую")
                                ))
                                .color(pal.suspected),
                            );
                            let lbl = if expanded {
                                tr(lang, "Collapse", "Свернуть")
                            } else {
                                tr(lang, "Show all XIDs", "Показать все XID")
                            };
                            if ui.small_button(lbl).clicked() {
                                vm.visual.toggle_group(key);
                            }
                        });
                    if expanded {
                        for &i in &indices {
                            draw_card(ui, vm, &snap.elements[i], pal);
                        }
                    }
                }
            }
        }
    });
}

fn leak_color(state: ElementLeakState, pal: Palette) -> Color32 {
    match state {
        ElementLeakState::OrphanedLeak => pal.orphaned,
        ElementLeakState::SuspectedLeak | ElementLeakState::NewSinceBaseline => pal.suspected,
        _ => pal.border,
    }
}

fn draw_card(ui: &mut Ui, vm: &mut GuiViewModel, e: &VisualElementEntry, pal: Palette) {
    let lang = vm.lang;
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.5_f32, leak_color(e.leak_state, pal)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            ui.set_width(CARD_THUMB + 40.0);
            ui.vertical(|ui| {
                if e.image.is_some() {
                    thumbnail(
                        ui,
                        &mut vm.visual.textures,
                        e,
                        CARD_THUMB,
                        vm.visual.background,
                    );
                } else {
                    ui.label(
                        RichText::new(format!("⛔ {}", e.resource_kind.as_str()))
                            .size(16.0)
                            .color(pal.text_muted),
                    );
                    ui.label(
                        RichText::new(opaque_explanation(e, lang))
                            .small()
                            .color(pal.text_muted),
                    );
                }
                if e.leak_state.is_leaking_or_new() {
                    ui.label(
                        RichText::new(format!("{} +{}s", e.leak_state.as_str(), e.age_seconds))
                            .small()
                            .strong()
                            .color(leak_color(e.leak_state, pal)),
                    );
                }
                ui.label(format!(
                    "{} {}",
                    e.resource_kind.as_str(),
                    format_client_id(e.xid)
                ));
                if let Some(g) = e.geometry {
                    ui.label(format!("{}×{}", g.width, g.height));
                }
                if let Some(b) = e.server_bytes {
                    ui.label(RichText::new(format_bytes_compact(b)).color(pal.text_muted));
                }
                if e.image.is_some()
                    && ui
                        .small_button(tr(lang, "Open 1:1 / Full Size", "Открыть 1:1"))
                        .clicked()
                {
                    vm.visual.open(e.xid);
                }
            });
        });
}

/// Uploads (once) and returns the texture for an element.
fn texture_for(
    ctx: &egui::Context,
    cache: &mut super::visual_vm::BoundedCache<super::visual_vm::GpuTexture>,
    xid: u32,
    img: &CapturedImage,
) -> egui::TextureId {
    if let Some(t) = cache.get(xid) {
        return t.0.id();
    }
    let color = egui::ColorImage::from_rgba_unmultiplied(
        [img.width as usize, img.height as usize],
        &img.rgba,
    );
    let opts = TextureOptions {
        magnification: egui::TextureFilter::Nearest,
        minification: egui::TextureFilter::Linear,
        ..TextureOptions::default()
    };
    let handle = ctx.load_texture(format!("visual_{xid:08x}"), color, opts);
    let id = handle.id();
    cache.insert(xid, super::visual_vm::GpuTexture(handle));
    id
}

fn paint_background(painter: &egui::Painter, rect: Rect, mode: BackgroundMode) {
    let area = rect.intersect(painter.clip_rect());
    match mode {
        BackgroundMode::Dark => {
            painter.rect_filled(area, 0.0, Color32::from_gray(24));
        }
        BackgroundMode::Light => {
            painter.rect_filled(area, 0.0, Color32::from_gray(235));
        }
        BackgroundMode::Checker => {
            let tile = 8.0_f32;
            painter.rect_filled(area, 0.0, Color32::from_gray(200));
            let x0 = ((area.min.x - rect.min.x) / tile).floor() as i32;
            let x1 = ((area.max.x - rect.min.x) / tile).ceil() as i32;
            let y0 = ((area.min.y - rect.min.y) / tile).floor() as i32;
            let y1 = ((area.max.y - rect.min.y) / tile).ceil() as i32;
            for ty in y0..y1 {
                for tx in x0..x1 {
                    if (tx + ty) % 2 == 0 {
                        continue;
                    }
                    let r = Rect::from_min_size(
                        rect.min + vec2(tx as f32 * tile, ty as f32 * tile),
                        vec2(tile, tile),
                    )
                    .intersect(area);
                    if r.is_positive() {
                        painter.rect_filled(r, 0.0, Color32::from_gray(150));
                    }
                }
            }
        }
    }
}

fn thumbnail(
    ui: &mut Ui,
    cache: &mut super::visual_vm::BoundedCache<super::visual_vm::GpuTexture>,
    e: &VisualElementEntry,
    size: f32,
    bg: BackgroundMode,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size * 0.75), Sense::hover());
    let painter = ui.painter_at(rect);
    paint_background(&painter, rect, bg);
    if let Some(img) = &e.image {
        if img.width == 0 || img.height == 0 {
            return;
        }
        let id = texture_for(ui.ctx(), cache, e.xid, img);
        let scale = (rect.width() / img.width as f32)
            .min(rect.height() / img.height as f32)
            .min(1.0);
        let draw = Rect::from_center_size(
            rect.center(),
            vec2(img.width as f32 * scale, img.height as f32 * scale),
        );
        painter.image(
            id,
            draw,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }
}

fn draw_lightbox(ui: &mut Ui, vm: &mut GuiViewModel, pal: Palette, actions: &mut ViewActions) {
    let lang = vm.lang;
    let Some(snap) = vm.visual.snapshot.clone() else {
        return;
    };
    let Some(entry) = vm.visual.selected_entry().cloned() else {
        vm.visual.close();
        return;
    };

    ui.horizontal_wrapped(|ui| {
        if ui
            .button(format!("← {}", tr(lang, "Back to gallery", "К галерее")))
            .clicked()
        {
            vm.visual.close();
        }
        if ui.button(tr(lang, "← Previous", "← Предыдущий")).clicked() {
            vm.visual.navigate(-1);
        }
        if ui.button(tr(lang, "Next →", "Следующий →")).clicked() {
            vm.visual.navigate(1);
        }
        for (label, mode) in [
            ("1:1 Native", ZoomMode::Native),
            ("Fit", ZoomMode::Fit),
            ("50%", ZoomMode::Scale(0.5)),
            ("200%", ZoomMode::Scale(2.0)),
            ("400%", ZoomMode::Scale(4.0)),
            ("800%", ZoomMode::Scale(8.0)),
        ] {
            if ui.selectable_label(vm.visual.zoom == mode, label).clicked() {
                vm.visual.zoom = mode;
            }
        }
        for (label, mode) in [
            (tr(lang, "Checker", "Шахматка"), BackgroundMode::Checker),
            (tr(lang, "Dark", "Тёмный"), BackgroundMode::Dark),
            (tr(lang, "Light", "Светлый"), BackgroundMode::Light),
        ] {
            if ui
                .selectable_label(vm.visual.background == mode, label)
                .clicked()
            {
                vm.visual.background = mode;
            }
        }
        ui.checkbox(
            &mut vm.visual.show_pixel_grid,
            tr(lang, "Pixel grid", "Сетка"),
        );
    });
    ui.separator();

    // Side info panel (wraps, no horizontal scroll).
    egui::SidePanel::right("visual_lightbox_info")
        .resizable(true)
        .default_width(300.0)
        .show_inside(ui, |ui| {
            ScrollArea::vertical()
                .id_salt("visual_info_scroll")
                .show(ui, |ui| {
                    draw_info_panel(ui, vm, &entry, &snap, pal, actions);
                });
        });

    let Some(img) = entry.image.clone() else {
        ui.label(RichText::new(opaque_explanation(&entry, lang)).color(pal.text_muted));
        return;
    };

    let avail = ui.available_size();
    let scale = effective_scale(
        vm.visual.zoom,
        img.width,
        img.height,
        avail.x - 8.0,
        avail.y - 8.0,
    );
    let tex = texture_for(ui.ctx(), &mut vm.visual.textures, entry.xid, &img);
    let bg = vm.visual.background;
    let grid = vm.visual.show_pixel_grid;
    let mut probe: Option<(u32, u32, [u8; 4])> = None;
    let mut wheel_zoom = 1.0_f32;

    ScrollArea::both()
        .id_salt("visual_lightbox_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let size = vec2(img.width as f32 * scale, img.height as f32 * scale);
            let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
            let painter = ui.painter_at(rect);
            paint_background(&painter, rect, bg);
            painter.image(
                tex,
                rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            if grid && scale >= 8.0 {
                let clip = painter.clip_rect().intersect(rect);
                let stroke = Stroke::new(1.0_f32, Color32::from_black_alpha(70));
                let mut x = ((clip.min.x - rect.min.x) / scale).floor() * scale + rect.min.x;
                while x <= clip.max.x {
                    painter.line_segment([pos2(x, clip.min.y), pos2(x, clip.max.y)], stroke);
                    x += scale;
                }
                let mut y = ((clip.min.y - rect.min.y) / scale).floor() * scale + rect.min.y;
                while y <= clip.max.y {
                    painter.line_segment([pos2(clip.min.x, y), pos2(clip.max.x, y)], stroke);
                    y += scale;
                }
            }
            if let Some((hx, hy)) = img.hotspot {
                let c =
                    rect.min + vec2((f32::from(hx) + 0.5) * scale, (f32::from(hy) + 0.5) * scale);
                let stroke = Stroke::new(1.0_f32, Color32::RED);
                painter.line_segment([pos2(rect.min.x, c.y), pos2(rect.max.x, c.y)], stroke);
                painter.line_segment([pos2(c.x, rect.min.y), pos2(c.x, rect.max.y)], stroke);
            }
            if let Some(p) = resp.hover_pos() {
                probe = probe_pixel(&img, p.x - rect.min.x, p.y - rect.min.y, scale);
                wheel_zoom = ui.input(|i| i.zoom_delta());
            }
        });

    if (wheel_zoom - 1.0).abs() > f32::EPSILON {
        vm.visual.zoom = ZoomMode::Scale((scale * wheel_zoom).clamp(0.1, 32.0));
    }

    // Live pixel inspector under the canvas.
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!("{}%", (scale * 100.0).round() as u32)).color(pal.text_muted),
        );
        if let Some((x, y, p)) = probe {
            let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
            ui.painter().rect_filled(
                rect,
                2.0,
                Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]),
            );
            ui.label(
                RichText::new(format!(
                    "({x}, {y})  RGBA({}, {}, {}, {})  {}",
                    p[0],
                    p[1],
                    p[2],
                    p[3],
                    rgba_hex(p)
                ))
                .monospace(),
            );
        } else {
            ui.label(
                RichText::new(tr(
                    lang,
                    "Hover over the image to probe pixels",
                    "Наведите курсор на изображение",
                ))
                .color(pal.text_muted),
            );
        }
    });
}

fn draw_info_panel(
    ui: &mut Ui,
    vm: &mut GuiViewModel,
    e: &VisualElementEntry,
    snap: &display_inspector_core::ClientVisualSnapshot,
    pal: Palette,
    actions: &mut ViewActions,
) {
    let lang = vm.lang;
    ui.heading(format!(
        "{} {}",
        e.resource_kind.as_str(),
        format_client_id(e.xid)
    ));
    ui.label(
        RichText::new(e.leak_state.as_str())
            .strong()
            .color(leak_color(e.leak_state, pal)),
    );
    if !e.title_or_label.is_empty() {
        ui.label(&e.title_or_label);
    }
    ui.label(format!(
        "{}: {} (PID {}, {})",
        tr(lang, "Owner", "Владелец"),
        snap.app_name,
        snap.pid.map_or_else(|| "?".to_owned(), |p| p.to_string()),
        format_client_id(snap.client_id)
    ));
    ui.label(format!(
        "{}: {} · {}: {}s",
        tr(lang, "First seen", "Впервые"),
        e.first_seen_at,
        tr(lang, "age", "возраст"),
        e.age_seconds
    ));
    if e.duplicate_count > 1 {
        ui.label(format!(
            "×{} {}",
            e.duplicate_count,
            tr(lang, "identical elements", "одинаковых элементов")
        ));
    }
    if let Some(g) = e.geometry {
        ui.label(format!(
            "({}, {}, {}×{}) depth {}",
            g.x, g.y, g.width, g.height, g.depth
        ));
    }
    if let Some(b) = e.server_bytes {
        ui.label(format_bytes_compact(b));
    }
    match &e.capture_status {
        VisualCaptureStatus::Captured { method, latency_us } => {
            ui.label(format!("{} · {latency_us} µs", method.as_str()));
        }
        _ => {
            ui.label(RichText::new(opaque_explanation(e, lang)).color(pal.text_muted));
        }
    }
    if let Some(img) = &e.image {
        ui.label(format!("hash {:016x}", img.content_hash));
        ui.label(describe_pixels(img));
        if let Some((x, y)) = img.hotspot {
            ui.label(format!("hotspot ({x}, {y})"));
        }
    }
    for n in &e.debug_notes {
        ui.label(RichText::new(n).small().color(pal.text_muted));
    }
    ui.add_space(6.0);
    if let Some(img) = &e.image {
        if ui
            .button(tr(lang, "Save PNG (1:1)", "Сохранить PNG (1:1)"))
            .clicked()
        {
            let (msg, path, is_err) = save_png(e, img, lang);
            vm.set_toast(msg, path, is_err);
        }
    }
    if ui
        .button(tr(lang, "Copy Debug Info", "Копировать Debug Info"))
        .clicked()
    {
        actions.copy_text = Some(element_debug_text(e, snap));
    }
}

fn save_png(
    e: &VisualElementEntry,
    img: &CapturedImage,
    lang: Language,
) -> (String, Option<std::path::PathBuf>, bool) {
    let dir = std::env::var_os("XDG_DOWNLOAD_DIR")
        .or_else(|| std::env::var_os("HOME"))
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let path = dir.join(format!(
        "{}_{}_{}x{}.png",
        e.resource_kind.as_str().to_ascii_lowercase(),
        format_client_id(e.xid),
        img.width,
        img.height
    ));
    match img
        .to_png()
        .map_err(|err| err.to_string())
        .and_then(|png| std::fs::write(&path, png).map_err(|err| err.to_string()))
    {
        Ok(()) => (
            format!("{}: {}", tr(lang, "Saved", "Сохранено"), path.display()),
            Some(path),
            false,
        ),
        Err(err) => (format!("PNG: {err}"), None, true),
    }
}
