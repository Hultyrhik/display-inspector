//! Fast multi-series real-time chart rendered directly via `egui::Painter`.
//!
//! Uses O(N) min/max bucket downsampling (`viewmodel::downsample_minmax`) cached by
//! `(generation, width_px, enabled_series)` so rendering 10,000 history records takes
//! `< 1 ms` while preserving every brief spike, rendering an interactive hover tooltip
//! with exact `YYYY-MM-DD HH:MM:SS` timestamp, and supporting click-to-pin inspection.

use std::collections::BTreeSet;

use display_inspector_core::{format_local_timestamp, HistoryBuffer, Language};
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2};

use super::theme::Palette;
use super::viewmodel::{downsample_minmax, extract_series_points, ChartSeriesKey, PlotPoint};
use super::visual_vm::tr;

/// Cached downsampled series state avoiding re-computation during mouse hover frames.
#[derive(Debug, Default)]
pub struct PlotCache {
    cached_generation: u64,
    cached_width_bucket: usize,
    cached_series_keys: Vec<ChartSeriesKey>,
    series: Vec<(ChartSeriesKey, String, Vec<PlotPoint>)>,
}

impl PlotCache {
    /// Refreshes downsampled buffers only when history generation, chart width, or selection changed.
    fn refresh_if_needed(
        &mut self,
        history: &HistoryBuffer,
        generation: u64,
        enabled: &BTreeSet<ChartSeriesKey>,
        width_px: f32,
    ) {
        let width_bucket = ((width_px.max(120.0) / 16.0).round() as usize).max(16);
        let keys: Vec<ChartSeriesKey> = enabled.iter().copied().collect();
        if self.cached_generation == generation
            && self.cached_width_bucket == width_bucket
            && self.cached_series_keys == keys
        {
            return;
        }

        let max_output = (width_bucket * 16).clamp(120, 1200);
        self.series.clear();
        for key in &keys {
            let raw = extract_series_points(history, *key);
            let sampled = downsample_minmax(&raw, max_output);
            self.series.push((*key, key.label(history), sampled));
        }
        self.cached_generation = generation;
        self.cached_width_bucket = width_bucket;
        self.cached_series_keys = keys;
    }
}

/// Renders the interactive multi-series chart and returns `Some(sequence_no)` if the user clicked a point.
///
/// When `baseline_marker` is `Some((seq_opt, base_total_objects))`, draws a vertical dashed line at
/// the baseline capture sequence and a horizontal dashed line at the baseline total objects level.
#[allow(clippy::too_many_arguments)]
pub fn draw_multi_series_plot(
    ui: &mut Ui,
    history: &HistoryBuffer,
    generation: u64,
    enabled: &BTreeSet<ChartSeriesKey>,
    pinned_sequence: Option<u64>,
    baseline_marker: Option<(Option<u64>, u64)>,
    lang: Language,
    pal: Palette,
    cache: &mut PlotCache,
) -> Option<u64> {
    let desired_height = 220.0_f32;
    let available_width = ui.available_width().max(160.0);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(available_width, desired_height),
        Sense::click_and_drag(),
    );

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, pal.bg_card);
    painter.rect_stroke(
        rect,
        6.0,
        Stroke::new(1.0_f32, pal.border),
        StrokeKind::Inside,
    );

    if history.is_empty() || enabled.is_empty() {
        let msg = if history.is_empty() {
            tr(lang, "Waiting for samples…", "Ожидание данных…")
        } else {
            tr(
                lang,
                "Enable at least one series checkbox in the table above to plot",
                "Включите хотя бы один флажок серии в таблице выше для построения графика",
            )
        };
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            msg,
            FontId::proportional(13.0),
            pal.text_muted,
        );
        return None;
    }

    let pad_left = 56.0_f32;
    let pad_right = 16.0_f32;
    let pad_top = 28.0_f32;
    let pad_bottom = 26.0_f32;
    let plot_rect = Rect::from_min_max(
        Pos2::new(rect.left() + pad_left, rect.top() + pad_top),
        Pos2::new(
            (rect.right() - pad_right).max(rect.left() + pad_left + 10.0),
            (rect.bottom() - pad_bottom).max(rect.top() + pad_top + 10.0),
        ),
    );

    cache.refresh_if_needed(history, generation, enabled, plot_rect.width());

    let mut min_seq = u64::MAX;
    let mut max_seq = 0_u64;
    let mut max_val = 1.0_f64;
    let mut min_val = 0.0_f64;

    for (_, _, pts) in &cache.series {
        for p in pts {
            min_seq = min_seq.min(p.sequence_no);
            max_seq = max_seq.max(p.sequence_no);
            max_val = max_val.max(p.value);
            min_val = min_val.min(p.value);
        }
    }
    if min_seq > max_seq {
        return None;
    }
    let y_max = (max_val * 1.12).max(min_val + 1.0);
    let y_min = if min_val < 0.0 { min_val * 1.08 } else { 0.0 };
    let y_span = (y_max - y_min).max(1.0);
    let x_span = (max_seq.saturating_sub(min_seq)).max(1) as f64;

    let to_screen = |seq: u64, val: f64| -> Pos2 {
        let tx = if max_seq == min_seq {
            0.5
        } else {
            ((seq.saturating_sub(min_seq)) as f64 / x_span) as f32
        };
        let ty = ((val - y_min) / y_span) as f32;
        Pos2::new(
            plot_rect.left() + tx * plot_rect.width(),
            plot_rect.bottom() - ty * plot_rect.height(),
        )
    };

    // Legend strip along the top edge.
    let mut lx = plot_rect.left();
    let ly = rect.top() + 14.0;
    for (idx, (_, label, _)) in cache.series.iter().enumerate() {
        let color = pal.series[idx % pal.series.len()];
        painter.line_segment(
            [Pos2::new(lx, ly), Pos2::new(lx + 14.0, ly)],
            Stroke::new(2.2_f32, color),
        );
        let galley =
            painter.layout_no_wrap(label.clone(), FontId::proportional(11.5), pal.text_primary);
        let text_w = galley.size().x;
        painter.galley(
            Pos2::new(lx + 18.0, ly - galley.size().y * 0.5),
            galley,
            pal.text_primary,
        );
        lx += text_w + 32.0;
        if lx > rect.right() - 60.0 {
            break;
        }
    }

    // Horizontal grid + Y-axis labels.
    let y_ticks = 4usize;
    for i in 0..=y_ticks {
        let frac = (i as f64) / (y_ticks as f64);
        let val = y_min + frac * y_span;
        let y = plot_rect.bottom() - (frac as f32) * plot_rect.height();
        painter.line_segment(
            [
                Pos2::new(plot_rect.left(), y),
                Pos2::new(plot_rect.right(), y),
            ],
            Stroke::new(1.0_f32, pal.grid),
        );
        let lbl = if val >= 10_000.0 {
            format!("{:.1}k", val / 1000.0)
        } else if val.fract().abs() < 0.05 {
            format!("{val:.0}")
        } else {
            format!("{val:.1}")
        };
        painter.text(
            Pos2::new(plot_rect.left() - 6.0, y),
            Align2::RIGHT_CENTER,
            lbl,
            FontId::monospace(10.5),
            pal.text_muted,
        );
    }

    // X-axis boundary timestamps.
    if let Some(oldest) = history.oldest() {
        painter.text(
            Pos2::new(plot_rect.left(), rect.bottom() - 12.0),
            Align2::LEFT_CENTER,
            oldest.local_timestamp(),
            FontId::monospace(10.0),
            pal.text_muted,
        );
    }
    if let Some(newest) = history.latest() {
        painter.text(
            Pos2::new(plot_rect.right(), rect.bottom() - 12.0),
            Align2::RIGHT_CENTER,
            newest.local_timestamp(),
            FontId::monospace(10.0),
            pal.text_muted,
        );
    }

    // Optional Baseline vertical + horizontal dashed reference lines (task 013).
    if let Some((base_seq_opt, base_total_objects)) = baseline_marker {
        let base_color = pal.accent.gamma_multiply(0.85);
        let dash_stroke = Stroke::new(1.2_f32, base_color);
        let by = to_screen(min_seq, base_total_objects as f64).y;
        if by >= plot_rect.top() && by <= plot_rect.bottom() {
            let mut x = plot_rect.left();
            while x < plot_rect.right() {
                let x_end = (x + 6.0).min(plot_rect.right());
                painter.line_segment([Pos2::new(x, by), Pos2::new(x_end, by)], dash_stroke);
                x += 10.0;
            }
            painter.text(
                Pos2::new(
                    plot_rect.left() + 4.0,
                    (by - 3.0).max(plot_rect.top() + 8.0),
                ),
                Align2::LEFT_BOTTOM,
                format!("{}: {base_total_objects}", tr(lang, "Base", "База")),
                FontId::monospace(9.5),
                base_color,
            );
        }
        if let Some(bseq) = base_seq_opt {
            if bseq >= min_seq && bseq <= max_seq {
                let bx = to_screen(bseq, y_min).x;
                let mut y = plot_rect.top();
                while y < plot_rect.bottom() {
                    let y_end = (y + 5.0).min(plot_rect.bottom());
                    painter.line_segment([Pos2::new(bx, y), Pos2::new(bx, y_end)], dash_stroke);
                    y += 9.0;
                }
            }
        }
    }

    // Pinned historical snapshot marker (anchored by immutable sequence_no).
    if let Some(pinned_seq) = pinned_sequence {
        if history.find_index_by_sequence(pinned_seq).is_some()
            && pinned_seq >= min_seq
            && pinned_seq <= max_seq
        {
            let x = to_screen(pinned_seq, y_min).x;
            painter.line_segment(
                [
                    Pos2::new(x, plot_rect.top()),
                    Pos2::new(x, plot_rect.bottom()),
                ],
                Stroke::new(1.5_f32, pal.growing),
            );
        }
    }

    // Draw series polylines.
    for (idx, (_, _, pts)) in cache.series.iter().enumerate() {
        let color = pal.series[idx % pal.series.len()];
        if pts.len() == 1 {
            let p = to_screen(pts[0].sequence_no, pts[0].value);
            painter.circle_filled(p, 3.0, color);
        } else {
            let screen_pts: Vec<Pos2> = pts
                .iter()
                .map(|p| to_screen(p.sequence_no, p.value))
                .collect();
            painter.add(egui::Shape::line(screen_pts, Stroke::new(1.8_f32, color)));
        }
    }

    // Interactive hover crosshair & tooltip + click-to-pin.
    let mut clicked_sequence = None;
    if let Some(hover_pos) = response.hover_pos() {
        if plot_rect.contains(hover_pos) {
            let rel_x = ((hover_pos.x - plot_rect.left()) / plot_rect.width()).clamp(0.0, 1.0);
            let target_seq = min_seq as f64 + (rel_x as f64) * x_span;

            // Find closest sampled point on the first series to anchor timestamp.
            let anchor = cache
                .series
                .first()
                .and_then(|(_, _, pts)| {
                    pts.iter().min_by(|a, b| {
                        let da = (a.sequence_no as f64 - target_seq).abs();
                        let db = (b.sequence_no as f64 - target_seq).abs();
                        da.total_cmp(&db)
                    })
                })
                .copied();

            if let Some(ref anchor_pt) = anchor {
                let x = to_screen(anchor_pt.sequence_no, y_min).x;
                painter.line_segment(
                    [
                        Pos2::new(x, plot_rect.top()),
                        Pos2::new(x, plot_rect.bottom()),
                    ],
                    Stroke::new(1.0_f32, Color32::from_gray(190).gamma_multiply(0.6)),
                );

                let ts_str = format_local_timestamp(anchor_pt.unix_secs, anchor_pt.utc_offset_secs);
                egui::show_tooltip_at_pointer(
                    ui.ctx(),
                    ui.layer_id(),
                    ui.id().with("plot_hover_tooltip"),
                    |ui| {
                        ui.label(
                            egui::RichText::new(format!("#{}  {ts_str}", anchor_pt.sequence_no))
                                .monospace()
                                .strong(),
                        );
                        for (idx, (_, label, pts)) in cache.series.iter().enumerate() {
                            if let Some(pt) = pts.iter().min_by(|a, b| {
                                let da = a.sequence_no.abs_diff(anchor_pt.sequence_no);
                                let db = b.sequence_no.abs_diff(anchor_pt.sequence_no);
                                da.cmp(&db)
                            }) {
                                let color = pal.series[idx % pal.series.len()];
                                let val_str = if pt.value.fract().abs() < 0.05 {
                                    format!("{:.0}", pt.value)
                                } else {
                                    format!("{:.2}", pt.value)
                                };
                                ui.horizontal(|ui| {
                                    ui.colored_label(color, "●");
                                    ui.label(format!("{label}: {val_str}"));
                                });
                            }
                        }
                        ui.small(tr(
                            lang,
                            "Click to pin this record",
                            "Нажмите, чтобы закрепить этот снимок",
                        ));
                    },
                );

                if response.clicked() {
                    clicked_sequence = Some(anchor_pt.sequence_no);
                }
            }
        }
    }

    clicked_sequence
}
