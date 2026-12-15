//! Comparison charts drawn as ordinary elements: side-by-side bars, bars
//! around zero, factors against a baseline, scores out of a total, and small
//! multiples. All stay small (bounded rows), with per-bar tooltips.

use gpui::{
    AnyElement, ElementId, Hsla, IntoElement, ParentElement, SharedString, Styled, div, prelude::*,
    px, relative,
};

use super::layout::{change_label, format_value};
use super::spec::{BarSpec, ChangeSpec, MultiplesSpec, Panel, ProgressSpec, ValueFormat};
use super::{child_id, series_color};
use crate::settings::widgets::text_tooltip;
use crate::theme::Theme;

const LABEL_WIDTH: f32 = 128.0;
const VALUE_WIDTH: f32 = 72.0;

fn row_label(text: &str, theme: &Theme) -> gpui::Div {
    div()
        .w(px(LABEL_WIDTH))
        .flex_none()
        .truncate()
        .text_size(px(12.0))
        .text_color(theme.text)
        .child(SharedString::from(text.to_owned()))
}

fn value_text(text: String, width: f32, theme: &Theme) -> gpui::Div {
    div()
        .w(px(width))
        .flex_none()
        .text_right()
        .font_family(theme.font_mono.clone())
        .text_size(px(11.5))
        .text_color(theme.text)
        .child(SharedString::from(text))
}

fn legend(names: impl Iterator<Item = (usize, String)>, theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .gap_x(px(14.0))
        .gap_y(px(4.0))
        .text_size(px(11.5))
        .text_color(theme.text_muted)
        .children(names.map(|(ix, name)| {
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .size(px(9.0))
                        .rounded(px(2.0))
                        .bg(series_color(ix, &name, theme)),
                )
                .child(SharedString::from(name))
        }))
}

/// Paired or grouped bars: one thin bar per series under each category, all
/// on one scale from zero.
pub fn grouped(id: &ElementId, spec: &BarSpec, theme: &Theme) -> AnyElement {
    let format = spec.value_format;
    let top = spec
        .series
        .iter()
        .flat_map(|s| s.values.iter().flatten().copied())
        .fold(0.0, f64::max)
        .max(f64::EPSILON);
    let rows = spec.categories.iter().enumerate().map(|(c, category)| {
        let bars = spec.series.iter().enumerate().map(move |(s_ix, s)| {
            let value = s.values[c];
            let color = series_color(s_ix, &s.name, theme);
            let text = s.label(c, format).unwrap_or_else(|| "–".into());
            div()
                .id(("grouped", c * 64 + s_ix))
                .flex()
                .items_center()
                .gap(px(8.0))
                .tooltip(text_tooltip(format!("{category} · {}: {text}", s.name)))
                .child(
                    div().flex_1().h(px(10.0)).child(
                        div()
                            .h_full()
                            .rounded(px(2.0))
                            .w(relative(
                                (value.unwrap_or(0.0).max(0.0) / top).clamp(0.0, 1.0) as f32,
                            ))
                            .bg(color),
                    ),
                )
                .child(value_text(text, VALUE_WIDTH, theme))
        });
        div()
            .flex()
            .items_start()
            .gap(px(10.0))
            .child(row_label(category, theme))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .children(bars),
            )
    });
    div()
        .id(child_id(id, "grouped"))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(legend(
            spec.series
                .iter()
                .enumerate()
                .map(|(ix, s)| (ix, s.name.clone())),
            theme,
        ))
        .children(rows)
        .into_any_element()
}

/// One signed series: negatives grow left of the zero line, positives right.
pub fn diverging(id: &ElementId, spec: &BarSpec, theme: &Theme) -> AnyElement {
    let series = &spec.series[0];
    let format = spec.value_format;
    let widest = series
        .values
        .iter()
        .flatten()
        .map(|v| v.abs())
        .fold(0.0, f64::max)
        .max(f64::EPSILON);
    let (up, down) = (series_color(0, "", theme), series_color(1, "", theme));
    let rows = spec.categories.iter().enumerate().map(|(c, category)| {
        let value = series.values[c].unwrap_or(0.0);
        let share = (value.abs() / widest).clamp(0.0, 1.0) as f32;
        let text = series.label(c, format).unwrap_or_else(|| "–".into());
        let bar = |fill: Hsla| div().h_full().rounded(px(2.0)).w(relative(share)).bg(fill);
        div()
            .id(("diverging", c))
            .flex()
            .items_center()
            .gap(px(10.0))
            .tooltip(text_tooltip(format!("{category}: {text}")))
            .child(row_label(category, theme))
            .child(
                div()
                    .flex_1()
                    .h(px(14.0))
                    .flex()
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .flex()
                            .justify_end()
                            .when(value < 0.0, |el| el.child(bar(down))),
                    )
                    .child(div().w(px(1.0)).h_full().bg(theme.ink(0.22)))
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .flex()
                            .when(value > 0.0, |el| el.child(bar(up))),
                    ),
            )
            .child(value_text(text, VALUE_WIDTH, theme))
    });
    div()
        .id(child_id(id, "diverging"))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .children(rows)
        .into_any_element()
}

/// Decades shown either side of 1× on a change chart: enough for the largest
/// factor, at least one.
pub(crate) fn change_decades(spec: &ChangeSpec) -> u32 {
    let widest = spec
        .rows
        .iter()
        .filter(|row| row.base > 0.0 && row.value > 0.0)
        .map(|row| (row.value / row.base).log10().abs())
        .fold(0.0, f64::max);
    (widest.ceil() as u32).clamp(1, 4)
}

/// Each row's value as a factor of its baseline, on a log axis centred on 1×,
/// so mixed units (minutes, GB, counts) compare on one scale.
pub fn change(id: &ElementId, spec: &ChangeSpec, theme: &Theme) -> AnyElement {
    let decades = change_decades(spec);
    let domain = f64::from(decades);
    let color = series_color(6, "", theme);
    let rows = spec.rows.iter().enumerate().map(|(ix, row)| {
        let label = change_label(row.base, row.value);
        let log = (row.base > 0.0 && row.value > 0.0)
            .then(|| (row.value / row.base).log10().clamp(-domain, domain));
        let share = log.map_or(0.0, |l| (l.abs() / domain) as f32);
        let bar = || div().h_full().rounded(px(2.0)).w(relative(share)).bg(color);
        let base = row
            .base_text
            .clone()
            .unwrap_or_else(|| format_value(row.base, ValueFormat::Number));
        let value = row
            .value_text
            .clone()
            .unwrap_or_else(|| format_value(row.value, ValueFormat::Number));
        let detail = format!("{base} → {value}");
        div()
            .id(("change", ix))
            .flex()
            .items_center()
            .gap(px(10.0))
            .tooltip(text_tooltip(format!(
                "{}: {} {base}, {} {value}",
                row.label, spec.base_label, spec.value_label
            )))
            .child(row_label(&row.label, theme))
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.0))
                    .h(px(16.0))
                    .flex()
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .flex()
                            .justify_end()
                            .when(log.is_some_and(|l| l < 0.0), |el| el.child(bar())),
                    )
                    .child(div().w(px(1.0)).h_full().bg(theme.ink(0.35)))
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .flex()
                            .when(log.is_some_and(|l| l > 0.0), |el| el.child(bar())),
                    ),
            )
            .child(value_text(
                label.unwrap_or_else(|| "n/a".into()),
                VALUE_WIDTH,
                theme,
            ))
            .child(
                div()
                    .w(px(150.0))
                    .flex_none()
                    .truncate()
                    .font_family(theme.font_mono.clone())
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(detail)),
            )
    });
    let tick = |power: i32| match power {
        0 => "1×".to_owned(),
        p if p < 0 => format!("÷{}", 10u64.pow(p.unsigned_abs())),
        p => format!("×{}", 10u64.pow(p as u32)),
    };
    let ticks = (-(decades as i32)..=decades as i32).map(|power| {
        div()
            .flex_1()
            .text_size(px(10.0))
            .text_color(theme.text_faint)
            .when(power < 0, |el| el.text_left())
            .when(power == 0, |el| el.text_center())
            .when(power > 0, |el| el.text_right())
            .child(SharedString::from(tick(power)))
    });
    let axis = div()
        .flex()
        .gap(px(10.0))
        .child(div().w(px(LABEL_WIDTH)).flex_none())
        .child(div().flex_1().min_w(px(120.0)).flex().children(ticks))
        .child(div().w(px(VALUE_WIDTH + 150.0 + 10.0)).flex_none());
    div()
        .id(child_id(id, "change"))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(theme.text_muted)
                .child(SharedString::from(format!(
                    "{} against {}",
                    spec.value_label, spec.base_label
                ))),
        )
        .children(rows)
        .child(axis)
        .into_any_element()
}

/// Scores out of a total, one track per item.
pub fn progress(id: &ElementId, spec: &ProgressSpec, theme: &Theme) -> AnyElement {
    let color = series_color(0, "", theme);
    let rows = spec.items.iter().enumerate().map(|(ix, item)| {
        let share = (item.value / item.total).clamp(0.0, 1.0) as f32;
        let text = format!(
            "{}/{}",
            format_value(item.value, ValueFormat::Number),
            format_value(item.total, ValueFormat::Number)
        );
        div()
            .id(("progress", ix))
            .flex()
            .items_center()
            .gap(px(10.0))
            .tooltip(text_tooltip(format!(
                "{}: {text} ({:.0}%)",
                item.label,
                share * 100.0
            )))
            .child(row_label(&item.label, theme))
            .child(
                div()
                    .flex_1()
                    .h(px(8.0))
                    .rounded(px(4.0))
                    .bg(theme.ink(0.08))
                    .overflow_hidden()
                    .child(div().h_full().w(relative(share)).bg(color)),
            )
            .child(value_text(text, VALUE_WIDTH, theme))
    });
    div()
        .id(child_id(id, "progress"))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .children(rows)
        .into_any_element()
}

fn panel(id: usize, panel: &Panel, color: Hsla, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let top = panel
        .values
        .iter()
        .flatten()
        .copied()
        .fold(0.0, f64::max)
        .max(f64::EPSILON);
    let rows = panel.categories.iter().enumerate().map(|(ix, category)| {
        let value = panel.values[ix];
        let text = panel
            .labels
            .get(ix)
            .filter(|label| !label.is_empty())
            .cloned()
            .or_else(|| value.map(|v| format_value(v, panel.value_format)))
            .unwrap_or_else(|| "–".into());
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(px(11.5))
            .child(
                div()
                    .w(relative(0.34))
                    .flex_none()
                    .truncate()
                    .text_color(theme.text_muted)
                    .child(SharedString::from(category.clone())),
            )
            .child(
                div().flex_1().h(px(6.0)).child(
                    div()
                        .h_full()
                        .rounded(px(3.0))
                        .w(relative(
                            (value.unwrap_or(0.0).max(0.0) / top).clamp(0.0, 1.0) as f32,
                        ))
                        .bg(color),
                ),
            )
            .child(value_text(text, 64.0, theme))
    });
    div()
        .id(("panel", id))
        .flex_1()
        .min_w(px(240.0))
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.text)
                .child(SharedString::from(panel.title.clone())),
        )
        .children(rows)
}

/// One small ranked chart per measure; each keeps its own unit and scale.
pub fn multiples(id: &ElementId, spec: &MultiplesSpec, theme: &Theme) -> AnyElement {
    div()
        .id(child_id(id, "multiples"))
        .flex()
        .flex_wrap()
        .gap_x(px(24.0))
        .gap_y(px(16.0))
        .children(
            spec.panels
                .iter()
                .enumerate()
                .map(|(ix, p)| panel(ix, p, series_color(ix, &p.title, theme), theme)),
        )
        .into_any_element()
}
