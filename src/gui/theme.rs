//! Dark and Light GUI themes with high-contrast semantic colors for leak severity.

use display_inspector_core::LeakStatus;
use egui::{Color32, CornerRadius, Stroke, Visuals};

/// User-selectable color theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    /// Returns the opposite theme.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

/// Semantic color tokens used consistently across cards, tables, banners, and charts.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg_card: Color32,
    pub bg_card_alt: Color32,
    pub border: Color32,
    pub text_primary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub ok: Color32,
    pub growing: Color32,
    pub suspected: Color32,
    pub orphaned: Color32,
    pub orphaned_bg: Color32,
    pub live_badge: Color32,
    pub paused_badge: Color32,
    pub grid: Color32,
    pub series: [Color32; 8],
}

impl Palette {
    /// Returns the semantic palette for the active theme.
    #[must_use]
    pub const fn for_theme(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self {
                bg_card: Color32::from_rgb(24, 30, 42),
                bg_card_alt: Color32::from_rgb(30, 38, 53),
                border: Color32::from_rgb(56, 68, 92),
                text_primary: Color32::from_rgb(232, 238, 248),
                text_muted: Color32::from_rgb(148, 163, 184),
                accent: Color32::from_rgb(56, 189, 248),
                ok: Color32::from_rgb(52, 211, 153),
                growing: Color32::from_rgb(251, 191, 36),
                suspected: Color32::from_rgb(251, 146, 60),
                orphaned: Color32::from_rgb(248, 113, 113),
                orphaned_bg: Color32::from_rgb(80, 20, 28),
                live_badge: Color32::from_rgb(16, 185, 129),
                paused_badge: Color32::from_rgb(245, 158, 11),
                grid: Color32::from_rgba_premultiplied(71, 85, 105, 90),
                series: [
                    Color32::from_rgb(56, 189, 248),
                    Color32::from_rgb(248, 113, 113),
                    Color32::from_rgb(251, 191, 36),
                    Color32::from_rgb(52, 211, 153),
                    Color32::from_rgb(192, 132, 252),
                    Color32::from_rgb(251, 146, 60),
                    Color32::from_rgb(45, 212, 191),
                    Color32::from_rgb(244, 114, 182),
                ],
            },
            ThemeMode::Light => Self {
                bg_card: Color32::from_rgb(244, 247, 251),
                bg_card_alt: Color32::from_rgb(233, 239, 247),
                border: Color32::from_rgb(203, 213, 225),
                text_primary: Color32::from_rgb(15, 23, 42),
                text_muted: Color32::from_rgb(71, 85, 105),
                accent: Color32::from_rgb(2, 132, 199),
                ok: Color32::from_rgb(5, 150, 105),
                growing: Color32::from_rgb(180, 83, 9),
                suspected: Color32::from_rgb(194, 65, 12),
                orphaned: Color32::from_rgb(185, 28, 28),
                orphaned_bg: Color32::from_rgb(254, 226, 226),
                live_badge: Color32::from_rgb(5, 150, 105),
                paused_badge: Color32::from_rgb(180, 83, 9),
                grid: Color32::from_rgba_premultiplied(148, 163, 184, 90),
                series: [
                    Color32::from_rgb(2, 132, 199),
                    Color32::from_rgb(220, 38, 38),
                    Color32::from_rgb(217, 119, 6),
                    Color32::from_rgb(5, 150, 105),
                    Color32::from_rgb(124, 58, 237),
                    Color32::from_rgb(234, 88, 12),
                    Color32::from_rgb(13, 148, 136),
                    Color32::from_rgb(219, 39, 119),
                ],
            },
        }
    }

    /// Maps a [`LeakStatus`] to its semantic foreground color.
    #[must_use]
    pub const fn leak_color(self, status: LeakStatus) -> Color32 {
        match status {
            LeakStatus::Ok => self.ok,
            LeakStatus::Growing => self.growing,
            LeakStatus::SuspectedLeak => self.suspected,
            LeakStatus::OrphanedLeak => self.orphaned,
        }
    }
}

/// Applies the chosen theme and subtle crisp spacing/rounding to an `egui::Context`.
pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    let mut visuals = match mode {
        ThemeMode::Dark => Visuals::dark(),
        ThemeMode::Light => Visuals::light(),
    };
    let pal = Palette::for_theme(mode);
    visuals.panel_fill = match mode {
        ThemeMode::Dark => Color32::from_rgb(15, 20, 30),
        ThemeMode::Light => Color32::from_rgb(255, 255, 255),
    };
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, pal.border);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(5);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(5);
    visuals.widgets.active.corner_radius = CornerRadius::same(5);
    visuals.selection.bg_fill = pal.accent.gamma_multiply(0.32);
    ctx.set_visuals(visuals);
}
