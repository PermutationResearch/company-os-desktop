//! Horizontal bars and heatmaps. Both stay small (bounded cells), so they
//! draw as ordinary elements with per-cell tooltips.

use gpui::{
    AnyElement, ElementId, IntoElement, ParentElement, SharedString, Styled, div, prelude::*, px,
    relative,
};

use super::layout::{format_value, label_indices};
use super::spec::{BarSpec, HeatmapSpec, ValueFormat};
use super::{child_id, lerp, series_color, text_on};
use crate::settings::widgets::text_tooltip;
use crate::theme::Theme;

const LABEL_WIDTH: f32 = 128.0;

pub fn bars(id: &ElementId, spec: &BarSpec, theme: &Theme) -> AnyElement {
    if spec.series.len() == 1 {
        return ranked(id, spec, theme);
    }
    let format = if spec.percent {
        ValueFormat::Percent
    } else {
        spec.value_format
    };
    let totals: Vec<f64> = (0..spec.categories.len())
        .map(|c| {
            spec.series
                .iter()
                .map(|s| s.values[c].unwrap_or(0.0).max(0.0))
                .sum()
        })
        .collect();
    let widest = totals.iter().copied().fold(0.0, f64::max).max(f64::EPSILON);
    let legend = div()
        .flex()
        .flex_wrap()
        .gap_x(px(14.0))
        .gap_y(px(4.0))
        .text_size(px(11.5))
        .text_color(theme.text_muted)
        .children(spec.series.iter().enumerate().map(|(ix, s)| {
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .size(px(9.0))
                        .rounded(px(2.0))
                        .bg(series_color(ix, &s.name, theme)),
                )
                .child(SharedString::from(s.name.clone()))
        }));
    let rows = spec.categories.iter().enumerate().map(|(c, category)| {
        let total = totals[c];
        let scale = if spec.percent { total } else { widest };
        let segments = spec.series.iter().enumerate().filter_map(|(s_ix, s)| {
            let raw = s.values[c]?.max(0.0);
            if raw <= 0.0 || scale <= 0.0 {
                return None;
            }
            let share = raw / scale;
            let shown = if spec.percent {
                raw / total * 100.0
            } else {
                raw
            };
            let color = series_color(s_ix, &s.name, theme);
            let text = if spec.percent {
                format_value(shown, format)
            } else {
                s.label(c, format)
                    .unwrap_or_else(|| format_value(shown, format))
            };
            Some(
                div()
                    .id(("segment", c * 64 + s_ix))
                    .h_full()
                    .w(relative(share as f32))
                    .bg(color)
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .text_size(px(11.0))
                    .text_color(text_on(color))
                    .when(share >= 0.07, |el| {
                        el.child(SharedString::from(text.clone()))
                    })
                    .tooltip(text_tooltip(format!("{category} · {}: {text}", s.name))),
            )
        });
        div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .w(px(LABEL_WIDTH))
                    .flex_none()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(theme.text)
                    .child(SharedString::from(category.clone())),
            )
            .child(
                div()
                    .flex_1()
                    .h(px(26.0))
                    .rounded(px(4.0))
                    .overflow_hidden()
                    .flex()
                    .children(segments),
            )
    });
    div()
        .id(child_id(id, "bars"))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(legend)
        .children(rows)
        .into_any_element()
}

/// One series: a ranked list with a bar per row, like "hottest files".
fn ranked(id: &ElementId, spec: &BarSpec, theme: &Theme) -> AnyElement {
    let series = &spec.series[0];
    let top = series
        .values
        .iter()
        .flatten()
        .copied()
        .fold(0.0, f64::max)
        .max(f64::EPSILON);
    let color = series_color(0, &series.name, theme);
    div()
        .id(child_id(id, "ranked"))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .children(spec.categories.iter().zip(&series.values).enumerate().map(
            |(ix, (category, value))| {
                let text = series
                    .label(ix, spec.value_format)
                    .unwrap_or_else(|| "–".into());
                let value = value.unwrap_or(0.0);
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .text_size(px(11.5))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.text_muted)
                            .child(SharedString::from(category.clone())),
                    )
                    .child(
                        div().w(relative(0.35)).flex_none().h(px(6.0)).child(
                            div()
                                .h_full()
                                .rounded(px(3.0))
                                .w(relative((value.max(0.0) / top) as f32))
                                .bg(color),
                        ),
                    )
                    .child(
                        div()
                            .w(px(72.0))
                            .flex_none()
                            .text_right()
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.text)
                            .child(SharedString::from(text)),
                    )
            },
        ))
        .into_any_element()
}

pub fn heatmap(id: &ElementId, spec: &HeatmapSpec, theme: &Theme) -> AnyElement {
    let values = spec.values.iter().flatten().flatten().copied();
    let (lo, hi) = values.fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
    let span = (hi - lo).max(f64::EPSILON);
    let low = theme.surface.blend(theme.accent.opacity(0.10)).to_rgb();
    let high = theme.accent.to_rgb();
    let shade = |t: f32| lerp(low, high, t);
    let label_cols = label_indices(spec.columns.len(), 12);
    // Short row labels (weekdays) stay tight; names get room.
    let row_width = if spec.rows.iter().any(|row| row.chars().count() > 4) {
        96.0
    } else {
        40.0
    };
    let header = div()
        .flex()
        .gap(px(2.0))
        .child(div().w(px(row_width)).flex_none())
        .children(spec.columns.iter().enumerate().map(|(ix, column)| {
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(10.0))
                .text_color(theme.text_faint)
                .when(label_cols.contains(&ix), |el| {
                    el.child(SharedString::from(column.clone()))
                })
        }));
    let rows = spec
        .rows
        .iter()
        .zip(&spec.values)
        .enumerate()
        .map(|(r, (row, cells))| {
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(
                    div()
                        .w(px(row_width))
                        .flex_none()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(row.clone())),
                )
                .children(cells.iter().enumerate().map(|(c, value)| {
                    let fill = value.map_or(theme.ink(0.03), |v| shade(((v - lo) / span) as f32));
                    let text =
                        value.map_or("no data".into(), |v| format_value(v, spec.value_format));
                    div()
                        .id(("cell", r * 1024 + c))
                        .flex_1()
                        .h(px(22.0))
                        .rounded(px(2.0))
                        .bg(fill)
                        .tooltip(text_tooltip(format!("{row} {} · {text}", spec.columns[c])))
                }))
        });
    let legend = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .pl(px(row_width + 2.0))
        .text_size(px(10.5))
        .text_color(theme.text_faint)
        .child(SharedString::from(
            spec.low_label.clone().unwrap_or_else(|| "fewer".into()),
        ))
        .children((0..10).map(|i| {
            div()
                .size(px(10.0))
                .rounded(px(2.0))
                .bg(shade(i as f32 / 9.0))
        }))
        .child(SharedString::from(
            spec.high_label.clone().unwrap_or_else(|| "more".into()),
        ));
    div()
        .id(child_id(id, "heatmap"))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(header)
        .children(rows)
        .child(div().h(px(6.0)))
        .child(legend)
        .into_any_element()
}
