//! Custom window title bar (chrome), vector window controls, and 8-way resize hit-testing.
//!
//! Replaces minimal Wayland `FallbackFrame` square buttons with crisp vector icons (`—`, `□`/`❐`,
//! and a traditional `×` close button with red hover highlight) plus localized `RU`/`EN` hover
//! tooltips, title-bar dragging, double-click maximize/restore, and edge/corner resizing.
//!
//! Zero `unsafe` code, zero new crates, zero hard ELF `DT_NEEDED` dependencies (ADR-001).

use display_inspector_core::Language;
use egui::{
    Align2, Color32, CursorIcon, FontId, Id, LayerId, Order, Pos2, Rect, ResizeDirection, Sense,
    Stroke, StrokeKind, Ui, Vec2, ViewportCommand,
};

use super::table::rects_overlap;
use super::theme::Palette;

/// Height of the custom window title bar in egui points.
pub const TITLE_BAR_HEIGHT_PT: f32 = 30.0;

/// Grab border thickness for 8-way window resizing in egui points.
pub const RESIZE_BORDER_PT: f32 = 6.0;

/// Width of each window control button (`—`, `□`/`❐`, `×`) in egui points.
pub const WINDOW_BTN_WIDTH_PT: f32 = 38.0;

/// Returns `true` when the user opted into native OS window decorations via
/// `DISPLAY_INSPECTOR_NATIVE_DECORATIONS=1|true` (useful for tiling WMs like i3/Sway).
#[must_use]
pub fn use_native_decorations() -> bool {
    parse_native_decorations_flag(
        std::env::var("DISPLAY_INSPECTOR_NATIVE_DECORATIONS")
            .ok()
            .as_deref(),
    )
}

/// Pure parser for the `DISPLAY_INSPECTOR_NATIVE_DECORATIONS` environment flag.
#[must_use]
pub fn parse_native_decorations_flag(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

/// Computes the 8-direction resize hit-test for a pointer position inside `window_rect`.
///
/// Returns `None` when `pos` is outside `window_rect`, inside the safe client area, or when
/// `border_px` is non-positive/non-finite.
#[must_use]
pub fn hit_test_resize_direction(
    window_rect: Rect,
    pos: Pos2,
    border_px: f32,
) -> Option<ResizeDirection> {
    if !border_px.is_finite() || border_px <= 0.0 || !window_rect.contains(pos) {
        return None;
    }

    let b = border_px
        .min(window_rect.width() * 0.25)
        .min(window_rect.height() * 0.25);
    let left = pos.x <= window_rect.left() + b;
    let right = pos.x >= window_rect.right() - b;
    let top = pos.y <= window_rect.top() + b;
    let bottom = pos.y >= window_rect.bottom() - b;

    match (left, right, top, bottom) {
        (true, _, true, _) => Some(ResizeDirection::NorthWest),
        (_, true, true, _) => Some(ResizeDirection::NorthEast),
        (true, _, _, true) => Some(ResizeDirection::SouthWest),
        (_, true, _, true) => Some(ResizeDirection::SouthEast),
        (true, _, _, _) => Some(ResizeDirection::West),
        (_, true, _, _) => Some(ResizeDirection::East),
        (_, _, true, _) => Some(ResizeDirection::North),
        (_, _, _, true) => Some(ResizeDirection::South),
        _ => None,
    }
}

/// Maps a [`ResizeDirection`] to its matching mouse cursor icon.
#[must_use]
pub const fn resize_cursor_icon(dir: ResizeDirection) -> CursorIcon {
    match dir {
        ResizeDirection::North | ResizeDirection::South => CursorIcon::ResizeVertical,
        ResizeDirection::East | ResizeDirection::West => CursorIcon::ResizeHorizontal,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::ResizeNwSe,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::ResizeNeSw,
    }
}

/// Renders the subtle 1 px outer window border and handles 8-way edge/corner resizing.
pub fn handle_window_resize_and_border(ctx: &egui::Context, pal: Palette, maximized: bool) {
    if maximized {
        return;
    }

    let screen_rect = ctx.screen_rect();
    let painter = ctx.layer_painter(LayerId::new(
        Order::Foreground,
        Id::new("window_outer_border"),
    ));
    painter.rect_stroke(
        screen_rect.shrink(0.5),
        0.0,
        Stroke::new(1.0_f32, pal.border),
        StrokeKind::Inside,
    );

    let (hover_pos, primary_pressed) = ctx.input(|i| {
        (
            i.pointer.hover_pos(),
            i.pointer.button_pressed(egui::PointerButton::Primary),
        )
    });
    if let Some(pos) = hover_pos {
        if let Some(dir) = hit_test_resize_direction(screen_rect, pos, RESIZE_BORDER_PT) {
            ctx.set_cursor_icon(resize_cursor_icon(dir));
            if primary_pressed {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
            }
        }
    }
}

/// Measured widget rectangles produced by [`draw_window_title_bar`] for layout verification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitleBarMetrics {
    pub bar_rect: Rect,
    pub title_rect: Rect,
    pub min_btn_rect: Rect,
    pub max_btn_rect: Rect,
    pub close_btn_rect: Rect,
}

impl TitleBarMetrics {
    /// Returns the number of pairwise overlaps among title bar regions.
    #[must_use]
    pub fn overlap_count(&self) -> usize {
        let items = [
            self.title_rect,
            self.min_btn_rect,
            self.max_btn_rect,
            self.close_btn_rect,
        ];
        let mut overlaps = 0usize;
        for i in 0..items.len() {
            for j in (i + 1)..items.len() {
                if rects_overlap(items[i], items[j], 0.5) {
                    overlaps += 1;
                }
            }
        }
        overlaps
    }
}

/// Renders the custom window title bar with drag, double-click maximize, and vector buttons.
pub fn draw_window_title_bar(
    ui: &mut Ui,
    lang: Language,
    version: &str,
    active_display: &str,
    server_badge: &str,
    maximized: bool,
    pal: Palette,
) -> TitleBarMetrics {
    let full_width = ui.available_width().max(WINDOW_BTN_WIDTH_PT * 3.0);
    let (bar_rect, _) =
        ui.allocate_exact_size(Vec2::new(full_width, TITLE_BAR_HEIGHT_PT), Sense::hover());

    // Paint subtle background and bottom divider.
    let painter = ui.painter();
    painter.rect_filled(bar_rect, 0.0, pal.bg_card);
    painter.line_segment(
        [
            Pos2::new(bar_rect.left(), bar_rect.bottom()),
            Pos2::new(bar_rect.right(), bar_rect.bottom()),
        ],
        Stroke::new(1.0_f32, pal.border),
    );

    // Strictly partition buttons from right to left so nothing can ever overlap.
    let close_btn_rect = Rect::from_min_max(
        Pos2::new(bar_rect.right() - WINDOW_BTN_WIDTH_PT, bar_rect.top()),
        Pos2::new(bar_rect.right(), bar_rect.bottom()),
    );
    let max_btn_rect = Rect::from_min_max(
        Pos2::new(close_btn_rect.left() - WINDOW_BTN_WIDTH_PT, bar_rect.top()),
        Pos2::new(close_btn_rect.left(), bar_rect.bottom()),
    );
    let min_btn_rect = Rect::from_min_max(
        Pos2::new(max_btn_rect.left() - WINDOW_BTN_WIDTH_PT, bar_rect.top()),
        Pos2::new(max_btn_rect.left(), bar_rect.bottom()),
    );
    let title_rect = Rect::from_min_max(
        bar_rect.min,
        Pos2::new(min_btn_rect.left().max(bar_rect.left()), bar_rect.bottom()),
    );

    // Drag and double-click maximize region on the title area.
    let drag_resp = ui.interact(
        title_rect,
        ui.id().with("title_bar_drag"),
        Sense::click_and_drag(),
    );
    if drag_resp.double_clicked() {
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if drag_resp.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }

    // Draw title text clipped cleanly to `title_rect`.
    let title_painter = ui
        .painter()
        .with_clip_rect(title_rect.shrink2(Vec2::new(8.0, 0.0)));
    let text_left = title_rect.left() + 10.0;
    let center_y = title_rect.center().y;
    let title_text = format!("display-inspector v{version}");
    let title_galley =
        title_painter.layout_no_wrap(title_text, FontId::proportional(12.5), pal.text_primary);
    let title_w = title_galley.size().x;
    title_painter.galley(
        Pos2::new(text_left, center_y - title_galley.size().y * 0.5),
        title_galley,
        pal.text_primary,
    );

    let badge_text = format!("{active_display} [{server_badge}]");
    let badge_x = text_left + title_w + 10.0;
    if badge_x + 24.0 < title_rect.right() - 8.0 {
        title_painter.text(
            Pos2::new(badge_x, center_y),
            Align2::LEFT_CENTER,
            badge_text,
            FontId::monospace(11.0),
            pal.text_muted,
        );
    }

    // 1. Minimize button (`—`).
    let min_tip = match lang {
        Language::Ru => "Свернуть окно",
        Language::En => "Minimize window",
    };
    let min_resp = ui
        .interact(min_btn_rect, ui.id().with("win_btn_min"), Sense::click())
        .on_hover_text(min_tip);
    if min_resp.hovered() {
        ui.painter().rect_filled(min_btn_rect, 0.0, pal.bg_card_alt);
    }
    let min_color = if min_resp.hovered() {
        pal.text_primary
    } else {
        pal.text_muted
    };
    let mc = min_btn_rect.center();
    ui.painter().line_segment(
        [
            Pos2::new(mc.x - 5.0, mc.y + 0.5),
            Pos2::new(mc.x + 5.0, mc.y + 0.5),
        ],
        Stroke::new(1.5_f32, min_color),
    );
    if min_resp.clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
    }

    // 2. Maximize / Restore button (`□` / `❐`).
    let max_tip = match (lang, maximized) {
        (Language::Ru, false) => "Развернуть окно (или двойной клик по заголовку)",
        (Language::Ru, true) => "Восстановить размер окна",
        (Language::En, false) => "Maximize window (or double-click title bar)",
        (Language::En, true) => "Restore window size",
    };
    let max_resp = ui
        .interact(max_btn_rect, ui.id().with("win_btn_max"), Sense::click())
        .on_hover_text(max_tip);
    if max_resp.hovered() {
        ui.painter().rect_filled(max_btn_rect, 0.0, pal.bg_card_alt);
    }
    let max_color = if max_resp.hovered() {
        pal.text_primary
    } else {
        pal.text_muted
    };
    let xc = max_btn_rect.center();
    let max_stroke = Stroke::new(1.3_f32, max_color);
    if maximized {
        // Restore icon (`❐`): back offset square + front square.
        let back = Rect::from_center_size(Pos2::new(xc.x + 1.5, xc.y - 1.5), Vec2::splat(8.0));
        let front = Rect::from_center_size(Pos2::new(xc.x - 1.5, xc.y + 1.5), Vec2::splat(8.0));
        let fill = if max_resp.hovered() {
            pal.bg_card_alt
        } else {
            pal.bg_card
        };
        ui.painter()
            .rect_stroke(back, 0.0, max_stroke, StrokeKind::Middle);
        ui.painter().rect_filled(front, 0.0, fill);
        ui.painter()
            .rect_stroke(front, 0.0, max_stroke, StrokeKind::Middle);
    } else {
        // Maximize icon (`□`).
        let sq = Rect::from_center_size(xc, Vec2::splat(9.5));
        ui.painter()
            .rect_stroke(sq, 0.0, max_stroke, StrokeKind::Middle);
    }
    if max_resp.clicked() {
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    }

    // 3. Close button (`×` — traditional crisp cross, red hover background).
    let close_tip = match lang {
        Language::Ru => "Закрыть окно (Alt+F4)",
        Language::En => "Close window (Alt+F4)",
    };
    let close_resp = ui
        .interact(
            close_btn_rect,
            ui.id().with("win_btn_close"),
            Sense::click(),
        )
        .on_hover_text(close_tip);
    let close_icon_color = if close_resp.hovered() {
        ui.painter().rect_filled(close_btn_rect, 0.0, pal.orphaned);
        Color32::WHITE
    } else {
        pal.text_muted
    };
    let cc = close_btn_rect.center();
    let d = 4.8_f32;
    let close_stroke = Stroke::new(1.55_f32, close_icon_color);
    ui.painter().line_segment(
        [Pos2::new(cc.x - d, cc.y - d), Pos2::new(cc.x + d, cc.y + d)],
        close_stroke,
    );
    ui.painter().line_segment(
        [Pos2::new(cc.x - d, cc.y + d), Pos2::new(cc.x + d, cc.y - d)],
        close_stroke,
    );
    if close_resp.clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
    }

    TitleBarMetrics {
        bar_rect,
        title_rect,
        min_btn_rect,
        max_btn_rect,
        close_btn_rect,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::theme::ThemeMode;
    use egui::pos2;

    #[test]
    fn parse_native_decorations_flag_accepts_truthy_values() {
        assert!(!parse_native_decorations_flag(None));
        assert!(!parse_native_decorations_flag(Some("")));
        assert!(!parse_native_decorations_flag(Some("0")));
        assert!(!parse_native_decorations_flag(Some("false")));
        assert!(parse_native_decorations_flag(Some("1")));
        assert!(parse_native_decorations_flag(Some("true")));
        assert!(parse_native_decorations_flag(Some("TRUE")));
        assert!(parse_native_decorations_flag(Some(" yes ")));
    }

    #[test]
    fn hit_test_resize_direction_covers_all_eight_zones_and_interior() {
        let win = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0));
        let b = 6.0;

        // 4 corners.
        assert_eq!(
            hit_test_resize_direction(win, pos2(1.0, 1.0), b),
            Some(ResizeDirection::NorthWest)
        );
        assert_eq!(
            hit_test_resize_direction(win, pos2(799.0, 1.0), b),
            Some(ResizeDirection::NorthEast)
        );
        assert_eq!(
            hit_test_resize_direction(win, pos2(1.0, 599.0), b),
            Some(ResizeDirection::SouthWest)
        );
        assert_eq!(
            hit_test_resize_direction(win, pos2(799.0, 599.0), b),
            Some(ResizeDirection::SouthEast)
        );

        // 4 edges.
        assert_eq!(
            hit_test_resize_direction(win, pos2(400.0, 2.0), b),
            Some(ResizeDirection::North)
        );
        assert_eq!(
            hit_test_resize_direction(win, pos2(400.0, 598.0), b),
            Some(ResizeDirection::South)
        );
        assert_eq!(
            hit_test_resize_direction(win, pos2(2.0, 300.0), b),
            Some(ResizeDirection::West)
        );
        assert_eq!(
            hit_test_resize_direction(win, pos2(798.0, 300.0), b),
            Some(ResizeDirection::East)
        );

        // Interior & outside & invalid border.
        assert_eq!(hit_test_resize_direction(win, pos2(400.0, 300.0), b), None);
        assert_eq!(hit_test_resize_direction(win, pos2(-5.0, 300.0), b), None);
        assert_eq!(hit_test_resize_direction(win, pos2(805.0, 300.0), b), None);
        assert_eq!(hit_test_resize_direction(win, pos2(1.0, 1.0), 0.0), None);
        assert_eq!(
            hit_test_resize_direction(win, pos2(1.0, 1.0), f32::NAN),
            None
        );
    }

    #[test]
    fn title_bar_headless_has_no_overlap_and_proper_button_order() {
        let pal = Palette::for_theme(ThemeMode::Dark);
        for lang in [Language::En, Language::Ru] {
            for maximized in [false, true] {
                for width in [360.0_f32, 712.0, 720.0, 786.0, 1024.0, 1440.0] {
                    let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(width, 600.0));
                    let ctx = egui::Context::default();
                    let mut metrics = None;
                    for _ in 0..2 {
                        let raw = egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        };
                        let _ = ctx.run(raw, |ctx| {
                            egui::TopBottomPanel::top("test_title_bar")
                                .frame(egui::Frame::NONE)
                                .show(ctx, |ui| {
                                    metrics = Some(draw_window_title_bar(
                                        ui,
                                        lang,
                                        "0.1",
                                        ":0",
                                        "Wayland + XWayland",
                                        maximized,
                                        pal,
                                    ));
                                });
                        });
                    }
                    let m = metrics.expect("title bar metrics must be captured");
                    assert_eq!(
                        m.overlap_count(),
                        0,
                        "title bar overlap at width={width}, lang={lang:?}, max={maximized}: {m:?}"
                    );
                    assert!(
                        m.min_btn_rect.right() <= m.max_btn_rect.left() + 0.5,
                        "Minimize must be strictly left of Maximize"
                    );
                    assert!(
                        m.max_btn_rect.right() <= m.close_btn_rect.left() + 0.5,
                        "Maximize must be strictly left of Close"
                    );
                    assert!(
                        m.close_btn_rect.right() <= screen.right() + 0.5,
                        "Close button overflows screen right edge"
                    );
                }
            }
        }
    }
}
