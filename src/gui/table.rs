//! Unified DRY layout engine for adaptive tables, card grids, split bars, and window bounds.
//!
//! Zero external crates; all solvers are pure functions enforcing strict containment invariants:
//! - `used_width <= available_width + 0.5` for every table row and header
//! - zero negative or `NaN` column widths even in pathologically narrow viewports
//! - pixel-accurate alignment between sticky headers (outside `ScrollArea`) and scrolled body rows
//! - overlap-free left/right split bars (`SingleRow` or `TwoRows`)
//!
//! Several primitives in this module are the shared foundation consumed by Tasks 036–039.
#![allow(dead_code)]

use egui::{
    Align, Color32, CornerRadius, Frame, Layout, Margin, Rect, Sense, Stroke, TextWrapMode, Ui,
};

/// Reserved width (in egui points) for the vertical scrollbar so headers align with body rows.
pub const SCROLLBAR_RESERVE_PT: f32 = 14.0;

/// Horizontal padding accounted for around central panel tables (in egui points).
pub const PANEL_CHROME_PAD_X_PT: f32 = 32.0;

/// Vertical padding accounted for top bar / margins / status strips (in egui points).
pub const PANEL_CHROME_PAD_Y_PT: f32 = 96.0;

/// Single source of truth for minimum widths (in egui points) across all GUI views.
pub const TOP_BAR_MIN_WIDTH_PT: f32 = 640.0;
pub const APP_WATCH_MIN_WIDTH_PT: f32 = 660.0;
pub const SYSTEM_DISPLAY_MIN_TABLE_WIDTH_PT: f32 = 680.0;

/// Guaranteed minimum width (in egui points) for the right-pinned `Inspect` action column.
pub const INSPECT_COL_MIN_WIDTH: f32 = 68.0;

/// Shared spacing parameters for the `AppList` table (header and body rows).
pub const APP_LIST_TABLE_PARAMS: TableLayoutParams = TableLayoutParams {
    col_gap: 6.0,
    frame_h_margin: 6.0,
    reserve_scrollbar: true,
};

/// Declarative column specification for the `AppList` table (single source of truth).
pub const APP_LIST_COLUMNS: &[ColumnSpec] = &[
    ColumnSpec::flex("app_name", 100.0, None, 3.0, ColumnAlign::Left),
    ColumnSpec::fixed("pid", 48.0, ColumnAlign::Right),
    ColumnSpec::fixed("client_id", 80.0, ColumnAlign::Right),
    ColumnSpec::flex("status", 66.0, Some(126.0), 1.0, ColumnAlign::Left),
    ColumnSpec::fixed("objects", 52.0, ColumnAlign::Right),
    ColumnSpec::fixed("mem", 60.0, ColumnAlign::Right),
    ColumnSpec::flex("top_resource", 78.0, Some(170.0), 1.5, ColumnAlign::Left),
    ColumnSpec::fixed("leak_verdict", 80.0, ColumnAlign::Center),
    ColumnSpec::fixed("action", INSPECT_COL_MIN_WIDTH, ColumnAlign::Center),
];

/// Minimum width (in egui points) required to render `APP_LIST_COLUMNS` without clipping.
#[must_use]
pub fn app_list_min_table_width_pt() -> f32 {
    let min_sum: f32 = APP_LIST_COLUMNS.iter().map(|c| c.min_width).sum();
    min_sum + APP_LIST_TABLE_PARAMS.total_overhead(APP_LIST_COLUMNS.len())
}

/// Shared spacing parameters for the `AppWatch` History table (header and body rows).
pub const HISTORY_TABLE_PARAMS: TableLayoutParams = TableLayoutParams {
    col_gap: 6.0,
    frame_h_margin: 6.0,
    reserve_scrollbar: true,
};

/// Declarative column specification for the `AppWatch` History table (single source of truth).
pub const HISTORY_COLUMNS: &[ColumnSpec] = &[
    ColumnSpec::fixed("seq", 44.0, ColumnAlign::Right),
    ColumnSpec::fixed("timestamp", 142.0, ColumnAlign::Left),
    ColumnSpec::flex("status", 74.0, Some(116.0), 1.0, ColumnAlign::Left),
    ColumnSpec::fixed("objects", 54.0, ColumnAlign::Right),
    ColumnSpec::fixed("delta_obj", 50.0, ColumnAlign::Right),
    ColumnSpec::fixed("memory", 66.0, ColumnAlign::Right),
    ColumnSpec::flex("events", 90.0, None, 3.0, ColumnAlign::Left),
];

/// Minimum width (in egui points) required to render `HISTORY_COLUMNS` without clipping.
#[must_use]
pub fn history_min_table_width_pt() -> f32 {
    let min_sum: f32 = HISTORY_COLUMNS.iter().map(|c| c.min_width).sum();
    min_sum + HISTORY_TABLE_PARAMS.total_overhead(HISTORY_COLUMNS.len())
}

/// Shared spacing parameters for the `AppWatch` Resource Breakdown table (header and body rows).
pub const BREAKDOWN_TABLE_PARAMS: TableLayoutParams = TableLayoutParams {
    col_gap: 6.0,
    frame_h_margin: 6.0,
    reserve_scrollbar: true,
};

/// Declarative column specification for the `AppWatch` Resource Breakdown table.
pub const BREAKDOWN_COLUMNS: &[ColumnSpec] = &[
    ColumnSpec::fixed("plot", 32.0, ColumnAlign::Center),
    ColumnSpec::flex("resource", 100.0, None, 3.0, ColumnAlign::Left),
    ColumnSpec::fixed("count", 60.0, ColumnAlign::Right),
    ColumnSpec::fixed("bytes", 72.0, ColumnAlign::Right),
    ColumnSpec::fixed("delta_1s", 56.0, ColumnAlign::Right),
    ColumnSpec::fixed("delta_sess", 60.0, ColumnAlign::Right),
    ColumnSpec::fixed("pct_obj", 54.0, ColumnAlign::Right),
];

/// Minimum width (in egui points) required to render `BREAKDOWN_COLUMNS` without clipping.
#[must_use]
pub fn breakdown_min_table_width_pt() -> f32 {
    let min_sum: f32 = BREAKDOWN_COLUMNS.iter().map(|c| c.min_width).sum();
    min_sum + BREAKDOWN_TABLE_PARAMS.total_overhead(BREAKDOWN_COLUMNS.len())
}

/// Shared spacing parameters for Tab 2 ("System & Display") tables.
pub const SYS_TABLE_PARAMS: TableLayoutParams = TableLayoutParams {
    col_gap: 8.0,
    frame_h_margin: 6.0,
    reserve_scrollbar: false,
};

pub const SYS_KV_COLS: &[ColumnSpec] = &[
    ColumnSpec::flex("param", 108.0, Some(185.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("value", 120.0, None, 1.8, ColumnAlign::Left),
    ColumnSpec::flex("explanation", 150.0, None, 2.2, ColumnAlign::Left),
];
pub const SYS_KV_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::flex("param", 120.0, Some(220.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("value", 160.0, None, 3.0, ColumnAlign::Left),
];

pub const SYS_PROC_COLS: &[ColumnSpec] = &[
    ColumnSpec::fixed("pid", 48.0, ColumnAlign::Right),
    ColumnSpec::flex("role", 82.0, Some(140.0), 0.9, ColumnAlign::Left),
    ColumnSpec::flex("comm", 72.0, Some(125.0), 0.8, ColumnAlign::Left),
    ColumnSpec::flex("cmdline", 110.0, None, 1.8, ColumnAlign::Left),
    ColumnSpec::flex("explanation", 130.0, None, 1.9, ColumnAlign::Left),
];
pub const SYS_PROC_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::fixed("pid", 48.0, ColumnAlign::Right),
    ColumnSpec::flex("role", 90.0, Some(150.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("comm", 80.0, Some(140.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("cmdline", 140.0, None, 3.0, ColumnAlign::Left),
];

pub const SYS_SOCKET_COLS: &[ColumnSpec] = &[
    ColumnSpec::flex("kind", 76.0, Some(115.0), 0.7, ColumnAlign::Left),
    ColumnSpec::fixed("access", 56.0, ColumnAlign::Center),
    ColumnSpec::flex("path", 120.0, None, 1.8, ColumnAlign::Left),
    ColumnSpec::flex("explanation", 140.0, None, 1.9, ColumnAlign::Left),
];
pub const SYS_SOCKET_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::flex("kind", 84.0, Some(125.0), 0.8, ColumnAlign::Left),
    ColumnSpec::fixed("access", 58.0, ColumnAlign::Center),
    ColumnSpec::flex("path", 160.0, None, 3.0, ColumnAlign::Left),
];

pub const SYS_AUTH_COLS: &[ColumnSpec] = &[
    ColumnSpec::fixed("status", 76.0, ColumnAlign::Center),
    ColumnSpec::fixed("size", 58.0, ColumnAlign::Right),
    ColumnSpec::flex("path", 120.0, None, 1.8, ColumnAlign::Left),
    ColumnSpec::flex("explanation", 140.0, None, 1.9, ColumnAlign::Left),
];
pub const SYS_AUTH_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::fixed("status", 80.0, ColumnAlign::Center),
    ColumnSpec::fixed("size", 62.0, ColumnAlign::Right),
    ColumnSpec::flex("path", 160.0, None, 3.0, ColumnAlign::Left),
];

pub const SYS_GPU_COLS: &[ColumnSpec] = &[
    ColumnSpec::fixed("card", 64.0, ColumnAlign::Left),
    ColumnSpec::flex("driver", 70.0, Some(120.0), 0.8, ColumnAlign::Left),
    ColumnSpec::flex("pci", 100.0, Some(170.0), 1.1, ColumnAlign::Left),
    ColumnSpec::flex("explanation", 150.0, None, 2.3, ColumnAlign::Left),
];
pub const SYS_GPU_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::fixed("card", 70.0, ColumnAlign::Left),
    ColumnSpec::flex("driver", 90.0, Some(160.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("pci", 130.0, None, 2.2, ColumnAlign::Left),
];

pub const SYS_CONNECTOR_COLS: &[ColumnSpec] = &[
    ColumnSpec::flex("connector", 96.0, Some(165.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("state", 96.0, Some(160.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("mode", 96.0, Some(160.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("explanation", 140.0, None, 2.2, ColumnAlign::Left),
];
pub const SYS_CONNECTOR_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::flex("connector", 110.0, Some(190.0), 1.1, ColumnAlign::Left),
    ColumnSpec::flex("state", 110.0, Some(190.0), 1.1, ColumnAlign::Left),
    ColumnSpec::flex("mode", 120.0, None, 1.8, ColumnAlign::Left),
];

pub const SYS_DRI_COLS: &[ColumnSpec] = &[
    ColumnSpec::flex("node", 100.0, Some(180.0), 1.1, ColumnAlign::Left),
    ColumnSpec::fixed("access", 62.0, ColumnAlign::Center),
    ColumnSpec::flex("explanation", 160.0, None, 2.6, ColumnAlign::Left),
];
pub const SYS_DRI_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::flex("node", 140.0, None, 2.5, ColumnAlign::Left),
    ColumnSpec::fixed("access", 74.0, ColumnAlign::Center),
];

pub const SYS_FB_COLS: &[ColumnSpec] = &[
    ColumnSpec::fixed("device", 62.0, ColumnAlign::Left),
    ColumnSpec::flex("driver", 76.0, Some(140.0), 0.9, ColumnAlign::Left),
    ColumnSpec::flex("size_bpp", 92.0, Some(150.0), 0.9, ColumnAlign::Left),
    ColumnSpec::flex("explanation", 150.0, None, 2.2, ColumnAlign::Left),
];
pub const SYS_FB_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::fixed("device", 68.0, ColumnAlign::Left),
    ColumnSpec::flex("driver", 100.0, Some(180.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("size_bpp", 120.0, None, 1.8, ColumnAlign::Left),
];

pub const SYS_FONT_COLS: &[ColumnSpec] = &[
    ColumnSpec::flex("item", 90.0, Some(145.0), 0.8, ColumnAlign::Left),
    ColumnSpec::flex("path", 130.0, None, 1.9, ColumnAlign::Left),
    ColumnSpec::flex("explanation", 140.0, None, 2.0, ColumnAlign::Left),
];
pub const SYS_FONT_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::flex("item", 100.0, Some(170.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("path", 160.0, None, 2.8, ColumnAlign::Left),
];

pub const SYS_LIB_COLS: &[ColumnSpec] = &[
    ColumnSpec::flex("library", 100.0, Some(175.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("status_path", 120.0, None, 1.8, ColumnAlign::Left),
    ColumnSpec::flex("explanation", 150.0, None, 2.2, ColumnAlign::Left),
];
pub const SYS_LIB_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::flex("library", 120.0, Some(210.0), 1.0, ColumnAlign::Left),
    ColumnSpec::flex("status_path", 160.0, None, 2.8, ColumnAlign::Left),
];

pub const SYS_SOURCE_COLS: &[ColumnSpec] = &[
    ColumnSpec::flex("category_kind", 90.0, Some(150.0), 0.9, ColumnAlign::Left),
    ColumnSpec::fixed("status_us", 78.0, ColumnAlign::Center),
    ColumnSpec::flex("location", 110.0, None, 1.6, ColumnAlign::Left),
    ColumnSpec::flex("summary", 96.0, None, 1.2, ColumnAlign::Left),
    ColumnSpec::flex("explanation", 120.0, None, 1.7, ColumnAlign::Left),
];
pub const SYS_SOURCE_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::flex("category_kind", 100.0, Some(165.0), 1.0, ColumnAlign::Left),
    ColumnSpec::fixed("status_us", 80.0, ColumnAlign::Center),
    ColumnSpec::flex("location", 130.0, None, 2.0, ColumnAlign::Left),
    ColumnSpec::flex("summary", 120.0, None, 1.6, ColumnAlign::Left),
];

pub const SYS_SLOW_COLS: &[ColumnSpec] = &[
    ColumnSpec::fixed("time_us", 66.0, ColumnAlign::Right),
    ColumnSpec::flex("source", 120.0, None, 2.0, ColumnAlign::Left),
    ColumnSpec::fixed("status", 76.0, ColumnAlign::Center),
    ColumnSpec::flex("explanation", 130.0, None, 1.8, ColumnAlign::Left),
];
pub const SYS_SLOW_COLS_COMPACT: &[ColumnSpec] = &[
    ColumnSpec::fixed("time_us", 68.0, ColumnAlign::Right),
    ColumnSpec::flex("source", 160.0, None, 2.6, ColumnAlign::Left),
    ColumnSpec::fixed("status", 80.0, ColumnAlign::Center),
];

/// Minimum readable content area height (in egui points).
pub const MIN_CONTENT_HEIGHT_PT: f32 = 420.0;

/// Comfortable default content size (in egui points) at `100%` user zoom.
pub const DEFAULT_CONTENT_WIDTH_PT: f32 = 920.0;
pub const DEFAULT_CONTENT_HEIGHT_PT: f32 = 600.0;

/// Safe upper caps (in OS logical pixels) so high zoom cannot lock the window off-screen.
pub const SAFE_MIN_WINDOW_MAX_W_PX: f32 = 1220.0;
pub const SAFE_MIN_WINDOW_MAX_H_PX: f32 = 720.0;
pub const SAFE_DEFAULT_WINDOW_MAX_W_PX: f32 = 1600.0;
pub const SAFE_DEFAULT_WINDOW_MAX_H_PX: f32 = 960.0;

/// Computes the minimum required inner window size in egui points.
#[must_use]
pub fn compute_min_window_size_pt() -> [f32; 2] {
    let min_w = TOP_BAR_MIN_WIDTH_PT
        .max(app_list_min_table_width_pt())
        .max(APP_WATCH_MIN_WIDTH_PT)
        .max(SYSTEM_DISPLAY_MIN_TABLE_WIDTH_PT)
        + PANEL_CHROME_PAD_X_PT;
    let min_h = MIN_CONTENT_HEIGHT_PT + PANEL_CHROME_PAD_Y_PT + super::chrome::TITLE_BAR_HEIGHT_PT;
    [min_w, min_h]
}

/// Converts the minimum inner window size into OS logical pixels for `effective_scale`.
///
/// Capped at [`SAFE_MIN_WINDOW_MAX_W_PX`] × [`SAFE_MIN_WINDOW_MAX_H_PX`] so laptops (`1280×720`,
/// `1366×768`) can always display the window even at `150%`–`200%` user zoom.
#[must_use]
pub fn compute_min_window_size_px(effective_scale: f32) -> [f32; 2] {
    let scale = if effective_scale.is_finite() && effective_scale > 0.0 {
        effective_scale
    } else {
        1.0
    };
    let [pt_w, pt_h] = compute_min_window_size_pt();
    [
        (pt_w * scale).ceil().min(SAFE_MIN_WINDOW_MAX_W_PX),
        (pt_h * scale).ceil().min(SAFE_MIN_WINDOW_MAX_H_PX),
    ]
}

/// Computes the comfortable startup inner window size in OS logical pixels for `effective_scale`.
#[must_use]
pub fn compute_default_window_size_px(effective_scale: f32) -> [f32; 2] {
    let scale = if effective_scale.is_finite() && effective_scale > 0.0 {
        effective_scale
    } else {
        1.0
    };
    let [min_w, min_h] = compute_min_window_size_px(scale);
    let w = (DEFAULT_CONTENT_WIDTH_PT * scale)
        .ceil()
        .clamp(min_w, SAFE_DEFAULT_WINDOW_MAX_W_PX);
    let h = (DEFAULT_CONTENT_HEIGHT_PT * scale)
        .ceil()
        .clamp(min_h, SAFE_DEFAULT_WINDOW_MAX_H_PX);
    [w, h]
}

/// Horizontal alignment of a table cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnAlign {
    #[default]
    Left,
    Right,
    Center,
}

impl ColumnAlign {
    /// Maps to [`egui::Align`].
    #[must_use]
    pub const fn to_egui(self) -> Align {
        match self {
            Self::Left => Align::Min,
            Self::Right => Align::Max,
            Self::Center => Align::Center,
        }
    }
}

/// Declarative column specification for [`solve_column_widths`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnSpec {
    pub id: &'static str,
    pub min_width: f32,
    pub max_width: Option<f32>,
    /// Growth weight for surplus space (`0.0` = fixed, `> 0.0` = flexible).
    pub weight: f32,
    pub align: ColumnAlign,
}

impl ColumnSpec {
    /// Creates a fixed-width column (`weight = 0.0`).
    #[must_use]
    pub const fn fixed(id: &'static str, width: f32, align: ColumnAlign) -> Self {
        Self {
            id,
            min_width: width,
            max_width: Some(width),
            weight: 0.0,
            align,
        }
    }

    /// Creates a flexible column that shares surplus width proportionally to `weight`.
    #[must_use]
    pub const fn flex(
        id: &'static str,
        min_width: f32,
        max_width: Option<f32>,
        weight: f32,
        align: ColumnAlign,
    ) -> Self {
        Self {
            id,
            min_width,
            max_width,
            weight,
            align,
        }
    }
}

/// Spacing and padding parameters used consistently by solver and renderer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TableLayoutParams {
    pub col_gap: f32,
    pub frame_h_margin: f32,
    pub reserve_scrollbar: bool,
}

impl Default for TableLayoutParams {
    fn default() -> Self {
        Self {
            col_gap: 8.0,
            frame_h_margin: 8.0,
            reserve_scrollbar: false,
        }
    }
}

impl TableLayoutParams {
    /// Effective scrollbar reservation width in points.
    #[must_use]
    pub const fn scrollbar_width(&self) -> f32 {
        if self.reserve_scrollbar {
            SCROLLBAR_RESERVE_PT
        } else {
            0.0
        }
    }

    /// Total non-column horizontal overhead (margins, scrollbar reserve, inter-column gaps).
    #[must_use]
    pub fn total_overhead(&self, col_count: usize) -> f32 {
        let gaps = if col_count > 1 {
            self.col_gap.max(0.0) * ((col_count - 1) as f32)
        } else {
            0.0
        };
        self.frame_h_margin.max(0.0) * 2.0 + self.scrollbar_width() + gaps
    }
}

/// Solves column widths strictly within `available_width`.
///
/// Invariant: `sum(widths) + params.total_overhead(specs.len()) <= available_width + 0.5`
/// (whenever `available_width >= params.total_overhead(specs.len())`, and `0.0` otherwise).
#[must_use]
pub fn solve_column_widths(
    available_width: f32,
    specs: &[ColumnSpec],
    params: TableLayoutParams,
) -> Vec<f32> {
    if specs.is_empty() {
        return Vec::new();
    }
    let avail = if available_width.is_finite() && available_width > 0.0 {
        available_width
    } else {
        0.0
    };
    let content_budget = (avail - params.total_overhead(specs.len())).max(0.0);
    if content_budget <= 0.0 {
        return vec![0.0; specs.len()];
    }

    let mut widths: Vec<f32> = specs
        .iter()
        .map(|s| {
            let min = if s.min_width.is_finite() && s.min_width > 0.0 {
                s.min_width
            } else {
                0.0
            };
            match s.max_width {
                Some(max) if max.is_finite() && max >= 0.0 => min.min(max),
                _ => min,
            }
        })
        .collect();

    let min_sum: f32 = widths.iter().sum();

    if min_sum > content_budget {
        // Deficit mode: compress flexible columns first, preserving fixed action columns.
        let mut deficit = min_sum - content_budget;
        let flex_sum: f32 = specs
            .iter()
            .zip(widths.iter())
            .filter(|(s, _)| s.weight > 0.0)
            .map(|(_, &w)| w)
            .sum();

        if flex_sum > 0.0 {
            let take = deficit.min(flex_sum);
            for (s, w) in specs.iter().zip(widths.iter_mut()) {
                if s.weight > 0.0 && *w > 0.0 {
                    let reduction = (take * (*w / flex_sum)).min(*w);
                    *w = (*w - reduction).max(0.0);
                }
            }
            let new_sum: f32 = widths.iter().sum();
            deficit = (new_sum - content_budget).max(0.0);
        }

        if deficit > 0.0 {
            let cur_sum: f32 = widths.iter().sum();
            if cur_sum > 0.0 {
                let scale = (content_budget / cur_sum).clamp(0.0, 1.0);
                for w in &mut widths {
                    *w *= scale;
                }
            }
        }
        return widths;
    }

    // Surplus mode: distribute extra space proportionally to `weight`, respecting `max_width`.
    let mut remaining = (content_budget - min_sum).max(0.0);
    let mut active: Vec<bool> = specs
        .iter()
        .zip(widths.iter())
        .map(|(s, &w)| {
            s.weight > 0.0
                && s.weight.is_finite()
                && s.max_width
                    .is_none_or(|m| m.is_finite() && w + f32::EPSILON < m)
        })
        .collect();

    for _ in 0..specs.len() {
        if remaining <= 0.01 {
            break;
        }
        let weight_sum: f32 = specs
            .iter()
            .zip(active.iter())
            .filter(|(_, &is_active)| is_active)
            .map(|(s, _)| s.weight)
            .sum();
        if weight_sum <= 0.0 {
            break;
        }

        let mut capped_any = false;
        let round_pool = remaining;
        for (i, (s, w)) in specs.iter().zip(widths.iter_mut()).enumerate() {
            if !active[i] {
                continue;
            }
            let share = round_pool * (s.weight / weight_sum);
            if let Some(max) = s.max_width {
                if *w + share >= max {
                    let used = (max - *w).max(0.0);
                    *w = max;
                    remaining = (remaining - used).max(0.0);
                    active[i] = false;
                    capped_any = true;
                    continue;
                }
            }
            *w += share;
            remaining = (remaining - share).max(0.0);
        }

        if !capped_any {
            break;
        }
    }

    // Final safety clamp against floating-point drift.
    let final_sum: f32 = widths.iter().sum();
    if final_sum > content_budget + 0.25 && final_sum > 0.0 {
        let scale = content_budget / final_sum;
        for w in &mut widths {
            *w *= scale;
        }
    }

    widths
}

/// Visual options for a table row or header frame.
#[derive(Debug, Clone, Copy)]
pub struct RowStyle {
    pub fill: Color32,
    pub hover_fill: Option<Color32>,
    pub stroke: Stroke,
    pub corner_radius: CornerRadius,
    pub v_margin: i8,
    pub min_height: f32,
}

impl RowStyle {
    /// Creates a flat row style with optional subtle border.
    #[must_use]
    pub const fn flat(fill: Color32, v_margin: i8) -> Self {
        Self {
            fill,
            hover_fill: None,
            stroke: Stroke::NONE,
            corner_radius: CornerRadius::ZERO,
            v_margin,
            min_height: 0.0,
        }
    }

    /// Creates a zebra-striped body row style.
    #[must_use]
    pub const fn zebra(row_index: usize, even_fill: Color32, odd_fill: Color32) -> Self {
        let fill = if row_index % 2 == 0 {
            even_fill
        } else {
            odd_fill
        };
        Self::flat(fill, 4)
    }
}

/// Renders a full-width sticky table header using pre-solved column widths.
///
/// Each cell is strictly constrained to its column width with `TextWrapMode::Wrap`.
pub fn draw_table_header<F>(
    ui: &mut Ui,
    available_width: f32,
    widths: &[f32],
    specs: &[ColumnSpec],
    params: TableLayoutParams,
    style: RowStyle,
    mut render_cell: F,
) -> f32
where
    F: FnMut(&mut Ui, usize, &ColumnSpec),
{
    draw_table_row(
        ui,
        available_width,
        widths,
        specs,
        params,
        style,
        &mut render_cell,
    )
}

/// Renders a full-width table row using pre-solved column widths.
///
/// Returns the actual outer width rendered so callers can record `LayoutDiagnostics`.
pub fn draw_table_row<F>(
    ui: &mut Ui,
    available_width: f32,
    widths: &[f32],
    specs: &[ColumnSpec],
    params: TableLayoutParams,
    style: RowStyle,
    mut render_cell: F,
) -> f32
where
    F: FnMut(&mut Ui, usize, &ColumnSpec),
{
    let target_w = available_width.max(0.0);
    let h_margin = params.frame_h_margin.round().clamp(0.0, i8::MAX as f32) as i8;
    let right_margin = (params.frame_h_margin + params.scrollbar_width())
        .round()
        .clamp(0.0, i8::MAX as f32) as i8;

    let inner = Frame::new()
        .fill(style.fill)
        .corner_radius(style.corner_radius)
        .inner_margin(Margin {
            left: h_margin,
            right: right_margin,
            top: style.v_margin,
            bottom: style.v_margin,
        })
        .show(ui, |ui| {
            let inner_w = (target_w - f32::from(h_margin) - f32::from(right_margin)).max(0.0);
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            if style.min_height > 0.0 {
                ui.set_min_height(style.min_height);
            }

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = params.col_gap.max(0.0);
                for (i, (spec, &col_w)) in specs.iter().zip(widths.iter()).enumerate() {
                    let safe_w = col_w.max(0.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(safe_w, style.min_height.max(16.0)),
                        Layout::left_to_right(Align::Center).with_main_align(spec.align.to_egui()),
                        |ui| {
                            ui.set_min_width(safe_w);
                            ui.set_max_width(safe_w);
                            ui.style_mut().wrap_mode = Some(TextWrapMode::Wrap);
                            render_cell(ui, i, spec);
                        },
                    );
                }
            });
        });

    if style.stroke.width > 0.0 {
        ui.painter().rect_stroke(
            inner.response.rect,
            style.corner_radius,
            style.stroke,
            egui::StrokeKind::Inside,
        );
    }

    inner.response.rect.width()
}

/// Consumes vertical scroll-wheel input when a hovered inner `ScrollArea` is actually scrollable,
/// preventing nested `ScrollArea`s from scrolling both themselves and an enclosing page scroll.
///
/// Call this right after the inner `ScrollArea::show` / `show_rows` returns (before the outer
/// `ScrollArea` finishes its pass and inspects the frame's wheel delta).
pub fn isolate_inner_scroll_wheel(ui: &Ui, inner_rect: Rect, content_size_y: f32) {
    let is_scrollable = content_size_y > inner_rect.height() + 1.0;
    if should_consume_inner_scroll(is_scrollable, ui.rect_contains_pointer(inner_rect)) {
        ui.ctx().input_mut(|i| {
            i.smooth_scroll_delta.y = 0.0;
            i.raw_scroll_delta.y = 0.0;
            i.events.retain(|ev| {
                !matches!(
                    ev,
                    egui::Event::MouseWheel {
                        delta, modifiers, ..
                    } if delta.y.abs() > 0.0 && !modifiers.ctrl && !modifiers.command
                )
            });
        });
    }
}

/// Pure predicate deciding whether an inner scroll container should consume vertical wheel input.
#[must_use]
pub const fn should_consume_inner_scroll(is_scrollable: bool, pointer_inside: bool) -> bool {
    is_scrollable && pointer_inside
}

/// Renders a fixed-height table row suitable for virtualized `ScrollArea::show_rows`.
///
/// Uses `style.min_height` (minimum `16.0 pt`) as the exact row height.
pub fn draw_table_row_fixed_height<F>(
    ui: &mut Ui,
    available_width: f32,
    widths: &[f32],
    specs: &[ColumnSpec],
    params: TableLayoutParams,
    style: RowStyle,
    mut render_cell: F,
) -> egui::Response
where
    F: FnMut(&mut Ui, usize, &ColumnSpec),
{
    let target_w = available_width.max(0.0);
    let h_margin = params.frame_h_margin.round().clamp(0.0, i8::MAX as f32) as i8;
    let right_margin = (params.frame_h_margin + params.scrollbar_width())
        .round()
        .clamp(0.0, i8::MAX as f32) as i8;

    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(target_w, style.min_height.max(16.0)),
        Sense::hover(),
    );

    if ui.is_rect_visible(rect) {
        let is_hovered = ui.rect_contains_pointer(rect);
        let fill = if is_hovered {
            style.hover_fill.unwrap_or(style.fill)
        } else {
            style.fill
        };
        ui.painter().rect(
            rect,
            style.corner_radius,
            fill,
            style.stroke,
            egui::StrokeKind::Inside,
        );

        let content_rect = Rect::from_min_max(
            egui::pos2(rect.left() + f32::from(h_margin), rect.top()),
            egui::pos2(
                (rect.right() - f32::from(right_margin)).max(rect.left() + f32::from(h_margin)),
                rect.bottom(),
            ),
        );

        let mut x = content_rect.left();
        let gap = params.col_gap.max(0.0);
        for (i, (spec, &col_w)) in specs.iter().zip(widths.iter()).enumerate() {
            let safe_w = col_w.max(0.0);
            let cell_rect = Rect::from_min_max(
                egui::pos2(x, content_rect.top()),
                egui::pos2(
                    (x + safe_w).min(content_rect.right()),
                    content_rect.bottom(),
                ),
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(cell_rect).layout(
                Layout::left_to_right(Align::Center).with_main_align(spec.align.to_egui()),
            ));
            child.style_mut().wrap_mode = Some(TextWrapMode::Truncate);
            render_cell(&mut child, i, spec);
            x += safe_w + gap;
        }
    }

    response
}

/// Result of solving an adaptive card grid layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardGridLayout {
    pub cols_per_row: usize,
    pub card_width: f32,
}

/// Solves how many cards fit per row and each card's width within `available_width`.
///
/// Guarantees: `cols_per_row * card_width + (cols_per_row - 1) * (gap + connector_w) <= available_width + 0.5`.
#[must_use]
pub fn solve_card_grid(
    available_width: f32,
    item_count: usize,
    min_card_w: f32,
    max_card_w: f32,
    gap: f32,
    connector_w: f32,
) -> CardGridLayout {
    if item_count == 0 {
        return CardGridLayout {
            cols_per_row: 1,
            card_width: 0.0,
        };
    }
    let avail = if available_width.is_finite() && available_width > 0.0 {
        available_width
    } else {
        0.0
    };
    let safe_min = min_card_w.max(1.0);
    let safe_max = max_card_w.max(safe_min);
    let step_gap = gap.max(0.0) + connector_w.max(0.0);

    let max_fit = if avail <= safe_min {
        1
    } else {
        let raw = ((avail + step_gap) / (safe_min + step_gap)).floor() as usize;
        raw.max(1)
    };
    let cols_per_row = max_fit.min(item_count).max(1);
    let total_gaps = step_gap * ((cols_per_row - 1) as f32);
    let per_card = ((avail - total_gaps) / (cols_per_row as f32)).max(0.0);
    let card_width = per_card.min(safe_max);

    CardGridLayout {
        cols_per_row,
        card_width,
    }
}

/// Layout mode chosen for a two-sided split bar (left + right groups).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitBarMode {
    /// Both groups fit on one row with at least `gap` between them.
    SingleRow,
    /// Groups stack vertically on two separate rows to guarantee zero overlap.
    TwoRows,
}

/// Decides whether a left/right split bar fits cleanly on a single row or must wrap to two rows.
#[must_use]
pub fn plan_split_bar_layout(
    available_width: f32,
    left_w: f32,
    right_w: f32,
    gap: f32,
) -> SplitBarMode {
    let avail = if available_width.is_finite() && available_width > 0.0 {
        available_width
    } else {
        0.0
    };
    let needed = left_w.max(0.0) + right_w.max(0.0) + gap.max(0.0);
    if needed <= avail + 0.5 {
        SplitBarMode::SingleRow
    } else {
        SplitBarMode::TwoRows
    }
}

/// Renders an overlap-free split bar using disjoint `Rect` partitioning (zero `right_to_left`).
///
/// Measures previous frame widths via egui temp memory so row-wrapping and flush-right
/// alignment converge cleanly on the next frame with zero chance of widget overlap.
pub fn draw_split_bar<L, R>(
    ui: &mut Ui,
    id_salt: &str,
    gap: f32,
    mut draw_left: L,
    mut draw_right: R,
) -> SplitBarMode
where
    L: FnMut(&mut Ui),
    R: FnMut(&mut Ui),
{
    let avail = ui.available_width().max(0.0);
    let safe_gap = gap.max(4.0);
    let id_left = ui.id().with((id_salt, "left_w"));
    let id_right = ui.id().with((id_salt, "right_w"));
    let id_height = ui.id().with((id_salt, "row_h"));
    let prev_left_w: f32 = ui.ctx().data(|d| d.get_temp(id_left).unwrap_or(0.0));
    let prev_right_w: f32 = ui.ctx().data(|d| d.get_temp(id_right).unwrap_or(0.0));
    let min_row_h = ui.spacing().interact_size.y.max(22.0);
    let prev_row_h: f32 = ui
        .ctx()
        .data(|d| d.get_temp(id_height).unwrap_or(min_row_h));
    let has_prev = prev_left_w > 0.0 || prev_right_w > 0.0;
    let mode = if has_prev {
        plan_split_bar_layout(avail, prev_left_w, prev_right_w, safe_gap)
    } else {
        // First frame before measurements: start safe in `TwoRows` or `SingleRow` when wide.
        if avail >= 560.0 {
            SplitBarMode::SingleRow
        } else {
            SplitBarMode::TwoRows
        }
    };

    let (measured_left, measured_right, measured_h) = match mode {
        SplitBarMode::SingleRow => {
            let row_h = prev_row_h.max(min_row_h);
            let (row_rect, _) = ui.allocate_exact_size(egui::vec2(avail, row_h), Sense::hover());

            // Right rect is strictly pinned to the right edge without crossing `left_rect`.
            let max_right = (avail - prev_left_w - safe_gap).max(0.0);
            let est_right = if prev_right_w > 0.0 {
                prev_right_w.min(max_right)
            } else {
                (avail * 0.45).min(avail - safe_gap).max(0.0)
            };
            let right_left_x = (row_rect.right() - est_right).max(row_rect.left());
            let left_right_x = (right_left_x - safe_gap).max(row_rect.left());

            let left_rect =
                Rect::from_min_max(row_rect.min, egui::pos2(left_right_x, row_rect.bottom()));
            let right_rect =
                Rect::from_min_max(egui::pos2(right_left_x, row_rect.top()), row_rect.max);

            let left_resp = ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(left_rect)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    draw_left(ui);
                },
            );
            let right_resp = ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(right_rect)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    draw_right(ui);
                },
            );

            let lw = left_resp.response.rect.width().max(0.0);
            let rw = right_resp.response.rect.width().max(0.0);
            let rh = left_resp
                .response
                .rect
                .height()
                .max(right_resp.response.rect.height())
                .max(min_row_h);
            (lw, rw, rh)
        }
        SplitBarMode::TwoRows => {
            let left_resp = ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                draw_left(ui);
            });
            let right_resp = ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                draw_right(ui);
            });
            let lw = left_resp.response.rect.width().max(0.0);
            let rw = right_resp.response.rect.width().max(0.0);
            let rh = min_row_h;
            (lw, rw, rh)
        }
    };

    let changed = (measured_left - prev_left_w).abs() > 1.0
        || (measured_right - prev_right_w).abs() > 1.0
        || (measured_h - prev_row_h).abs() > 1.0;

    ui.ctx().data_mut(|d| {
        d.insert_temp(id_left, measured_left);
        d.insert_temp(id_right, measured_right);
        d.insert_temp(id_height, measured_h);
    });
    if changed {
        ui.ctx().request_repaint();
    }

    mode
}

/// Returns `true` when rectangles `a` and `b` overlap by more than `epsilon` on both axes.
#[must_use]
pub fn rects_overlap(a: Rect, b: Rect, epsilon: f32) -> bool {
    let eps = epsilon.max(0.0);
    let x_overlap = a.right().min(b.right()) - a.left().max(b.left());
    let y_overlap = a.bottom().min(b.bottom()) - a.top().max(b.top());
    x_overlap > eps && y_overlap > eps
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_SPECS: &[ColumnSpec] = &[
        ColumnSpec::flex("name", 140.0, None, 2.0, ColumnAlign::Left),
        ColumnSpec::fixed("pid", 64.0, ColumnAlign::Right),
        ColumnSpec::fixed("id", 96.0, ColumnAlign::Right),
        ColumnSpec::flex("status", 90.0, Some(160.0), 1.0, ColumnAlign::Left),
        ColumnSpec::fixed("action", 76.0, ColumnAlign::Center),
    ];

    #[test]
    fn solve_column_widths_respects_bounds_across_viewport_sizes() {
        let params = TableLayoutParams {
            col_gap: 8.0,
            frame_h_margin: 8.0,
            reserve_scrollbar: true,
        };
        let overhead = params.total_overhead(SAMPLE_SPECS.len());

        for avail in [0.0, 40.0, 320.0, 720.0, 980.0, 1400.0, 2560.0] {
            let widths = solve_column_widths(avail, SAMPLE_SPECS, params);
            assert_eq!(widths.len(), SAMPLE_SPECS.len());
            for &w in &widths {
                assert!(w.is_finite() && w >= 0.0, "invalid width {w} for {avail}");
            }
            let sum: f32 = widths.iter().sum();
            let used = sum + overhead;
            if avail >= overhead {
                assert!(
                    used <= avail + 0.5,
                    "overflow at avail={avail}: used={used} > avail"
                );
            }
            // On wide enough screens with an uncapped flex column, fill 100% of available width.
            if avail >= 980.0 {
                assert!(
                    (used - avail).abs() <= 1.0,
                    "underfill at avail={avail}: used={used}"
                );
            }
        }
    }

    #[test]
    fn solve_column_widths_handles_nan_and_empty_specs() {
        let params = TableLayoutParams::default();
        assert!(solve_column_widths(800.0, &[], params).is_empty());
        let w = solve_column_widths(f32::NAN, SAMPLE_SPECS, params);
        assert_eq!(w, vec![0.0; SAMPLE_SPECS.len()]);
    }

    #[test]
    fn solve_column_widths_respects_max_width_and_redistributes() {
        let specs = [
            ColumnSpec::flex("capped", 50.0, Some(100.0), 1.0, ColumnAlign::Left),
            ColumnSpec::flex("open", 50.0, None, 1.0, ColumnAlign::Left),
        ];
        let params = TableLayoutParams {
            col_gap: 0.0,
            frame_h_margin: 0.0,
            reserve_scrollbar: false,
        };
        let widths = solve_column_widths(500.0, &specs, params);
        assert!((widths[0] - 100.0).abs() <= 0.1);
        assert!((widths[1] - 400.0).abs() <= 0.1);
    }

    #[test]
    fn solve_card_grid_never_overflows_for_one_to_eight_cards() {
        for count in 1..=8 {
            for avail in [120.0, 320.0, 640.0, 980.0, 1600.0] {
                let grid = solve_card_grid(avail, count, 140.0, 260.0, 8.0, 18.0);
                assert!(grid.cols_per_row >= 1 && grid.cols_per_row <= count);
                assert!(grid.card_width.is_finite() && grid.card_width >= 0.0);
                let row_w = (grid.cols_per_row as f32) * grid.card_width
                    + ((grid.cols_per_row - 1) as f32) * (8.0 + 18.0);
                if avail >= 140.0 {
                    assert!(
                        row_w <= avail + 0.5,
                        "card grid overflow: count={count} avail={avail} row_w={row_w}"
                    );
                }
            }
        }
    }

    #[test]
    fn split_bar_and_rects_overlap_behave_correctly() {
        assert_eq!(
            plan_split_bar_layout(800.0, 300.0, 400.0, 12.0),
            SplitBarMode::SingleRow
        );
        assert_eq!(
            plan_split_bar_layout(700.0, 300.0, 400.0, 12.0),
            SplitBarMode::TwoRows
        );
        assert_eq!(
            plan_split_bar_layout(f32::NAN, 100.0, 100.0, 8.0),
            SplitBarMode::TwoRows
        );

        let a = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 40.0));
        let adjacent = Rect::from_min_max(egui::pos2(100.0, 0.0), egui::pos2(200.0, 40.0));
        let overlapping = Rect::from_min_max(egui::pos2(95.0, 10.0), egui::pos2(150.0, 50.0));
        assert!(!rects_overlap(a, adjacent, 0.5));
        assert!(rects_overlap(a, overlapping, 0.5));
    }

    #[test]
    fn window_size_calculations_cover_min_table_widths() {
        let min_pt = compute_min_window_size_pt();
        let app_list_min = app_list_min_table_width_pt();
        assert!(min_pt[0] >= app_list_min + PANEL_CHROME_PAD_X_PT);
        assert!(min_pt[0] >= SYSTEM_DISPLAY_MIN_TABLE_WIDTH_PT + PANEL_CHROME_PAD_X_PT);
        assert!(min_pt[1] >= MIN_CONTENT_HEIGHT_PT + PANEL_CHROME_PAD_Y_PT);

        for scale in [0.75, 1.0, 1.5, 2.25, 3.0] {
            let min_px = compute_min_window_size_px(scale);
            let def_px = compute_default_window_size_px(scale);
            assert!(min_px[0] <= def_px[0]);
            assert!(min_px[1] <= def_px[1]);
            assert!(min_px[0] <= SAFE_MIN_WINDOW_MAX_W_PX);
            assert!(min_px[1] <= SAFE_MIN_WINDOW_MAX_H_PX);
        }
    }

    #[test]
    fn app_list_columns_fill_100_percent_and_preserve_inspect_column() {
        let min_w = app_list_min_table_width_pt();
        let overhead = APP_LIST_TABLE_PARAMS.total_overhead(APP_LIST_COLUMNS.len());

        for avail in [min_w, 780.0, 980.0, 1200.0, 1920.0, 2560.0] {
            let widths = solve_column_widths(avail, APP_LIST_COLUMNS, APP_LIST_TABLE_PARAMS);
            assert_eq!(widths.len(), APP_LIST_COLUMNS.len());

            let used = widths.iter().sum::<f32>() + overhead;
            assert!(
                (used - avail).abs() <= 0.5,
                "avail={avail}: expected used ({used}) == avail within 0.5 pt"
            );
            assert!(
                (used - avail).max(0.0) <= 0.01 || used <= avail + 0.5,
                "avail={avail}: overflow detected: used={used}"
            );

            let action_idx = APP_LIST_COLUMNS.len() - 1;
            assert!(
                widths[action_idx] >= INSPECT_COL_MIN_WIDTH - 0.1,
                "avail={avail}: Inspect col too narrow: {}",
                widths[action_idx]
            );

            let mut x = APP_LIST_TABLE_PARAMS.frame_h_margin;
            for (i, &w) in widths.iter().enumerate() {
                if i > 0 {
                    x += APP_LIST_TABLE_PARAMS.col_gap;
                }
                x += w;
            }
            let right_edge_with_reserve =
                x + APP_LIST_TABLE_PARAMS.frame_h_margin + APP_LIST_TABLE_PARAMS.scrollbar_width();
            assert!(
                right_edge_with_reserve <= avail + 0.5,
                "avail={avail}: right edge {right_edge_with_reserve} exceeds available width"
            );
        }
    }

    #[test]
    fn history_and_breakdown_columns_fit_without_overflow() {
        for (name, specs, params, min_w) in [
            (
                "history",
                HISTORY_COLUMNS,
                HISTORY_TABLE_PARAMS,
                history_min_table_width_pt(),
            ),
            (
                "breakdown",
                BREAKDOWN_COLUMNS,
                BREAKDOWN_TABLE_PARAMS,
                breakdown_min_table_width_pt(),
            ),
        ] {
            let overhead = params.total_overhead(specs.len());
            assert!(
                min_w <= APP_WATCH_MIN_WIDTH_PT,
                "{name} min_w ({min_w}) exceeds APP_WATCH_MIN_WIDTH_PT ({APP_WATCH_MIN_WIDTH_PT})"
            );
            for avail in [min_w, 660.0, 920.0, 1280.0, 1920.0] {
                let widths = solve_column_widths(avail, specs, params);
                assert_eq!(widths.len(), specs.len());
                let used = widths.iter().sum::<f32>() + overhead;
                assert!(
                    used <= avail + 0.5,
                    "{name} avail={avail}: overflow used={used} > avail"
                );
                assert!(
                    (used - avail).abs() <= 0.5,
                    "{name} avail={avail}: expected 100% width fill, used={used}"
                );
            }
        }
    }

    #[test]
    fn sys_display_tables_and_pipeline_grid_never_overflow() {
        let tables: &[(&str, &[ColumnSpec])] = &[
            ("SYS_KV_COLS", SYS_KV_COLS),
            ("SYS_KV_COLS_COMPACT", SYS_KV_COLS_COMPACT),
            ("SYS_PROC_COLS", SYS_PROC_COLS),
            ("SYS_PROC_COLS_COMPACT", SYS_PROC_COLS_COMPACT),
            ("SYS_SOCKET_COLS", SYS_SOCKET_COLS),
            ("SYS_SOCKET_COLS_COMPACT", SYS_SOCKET_COLS_COMPACT),
            ("SYS_AUTH_COLS", SYS_AUTH_COLS),
            ("SYS_AUTH_COLS_COMPACT", SYS_AUTH_COLS_COMPACT),
            ("SYS_GPU_COLS", SYS_GPU_COLS),
            ("SYS_GPU_COLS_COMPACT", SYS_GPU_COLS_COMPACT),
            ("SYS_CONNECTOR_COLS", SYS_CONNECTOR_COLS),
            ("SYS_CONNECTOR_COLS_COMPACT", SYS_CONNECTOR_COLS_COMPACT),
            ("SYS_DRI_COLS", SYS_DRI_COLS),
            ("SYS_DRI_COLS_COMPACT", SYS_DRI_COLS_COMPACT),
            ("SYS_FB_COLS", SYS_FB_COLS),
            ("SYS_FB_COLS_COMPACT", SYS_FB_COLS_COMPACT),
            ("SYS_FONT_COLS", SYS_FONT_COLS),
            ("SYS_FONT_COLS_COMPACT", SYS_FONT_COLS_COMPACT),
            ("SYS_LIB_COLS", SYS_LIB_COLS),
            ("SYS_LIB_COLS_COMPACT", SYS_LIB_COLS_COMPACT),
            ("SYS_SOURCE_COLS", SYS_SOURCE_COLS),
            ("SYS_SOURCE_COLS_COMPACT", SYS_SOURCE_COLS_COMPACT),
            ("SYS_SLOW_COLS", SYS_SLOW_COLS),
            ("SYS_SLOW_COLS_COMPACT", SYS_SLOW_COLS_COMPACT),
        ];

        for &(name, specs) in tables {
            let overhead = SYS_TABLE_PARAMS.total_overhead(specs.len());
            for avail in [
                200.0,
                360.0,
                SYSTEM_DISPLAY_MIN_TABLE_WIDTH_PT,
                920.0,
                1440.0,
                2560.0,
            ] {
                let widths = solve_column_widths(avail, specs, SYS_TABLE_PARAMS);
                assert_eq!(widths.len(), specs.len(), "{name}");
                for &w in &widths {
                    assert!(
                        w.is_finite() && w >= 0.0,
                        "{name} avail={avail}: bad width {w}"
                    );
                }
                let used = widths.iter().sum::<f32>() + overhead;
                if avail >= overhead {
                    assert!(
                        used <= avail + 0.5,
                        "{name} avail={avail}: overflow used={used} > avail"
                    );
                }
            }
        }

        // 6-stage Wayland + XWayland pipeline card grid containment check.
        for avail in [160.0, 320.0, 660.0, 920.0, 1440.0, 2560.0] {
            let grid = solve_card_grid(avail, 6, 145.0, 260.0, 6.0, 18.0);
            assert!((1..=6).contains(&grid.cols_per_row));
            let row_w = (grid.cols_per_row as f32) * grid.card_width
                + ((grid.cols_per_row - 1) as f32) * (6.0 + 18.0);
            assert!(
                row_w <= avail + 0.5,
                "pipeline grid overflow at avail={avail}: row_w={row_w}"
            );
        }
    }

    #[test]
    fn should_consume_inner_scroll_only_when_scrollable_and_hovered() {
        assert!(should_consume_inner_scroll(true, true));
        assert!(!should_consume_inner_scroll(false, true));
        assert!(!should_consume_inner_scroll(true, false));
        assert!(!should_consume_inner_scroll(false, false));
    }
}
