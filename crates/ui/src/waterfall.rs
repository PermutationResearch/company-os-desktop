//! A trace waterfall: each span as a bar placed by when it started and sized
//! by how long it ran, on one time axis shared by the whole trace.

use chrono::{DateTime, Utc};
use gpui::{
    App, ElementId, FontWeight, IntoElement, ParentElement, RenderOnce, SharedString, Styled,
    Window, div, prelude::*, px, relative,
};

use crate::data_table::{Tone, format_nanos};
use crate::theme::Theme;

const LABEL_WIDTH: f32 = 220.0;
const DURATION_WIDTH: f32 = 72.0;
const ROW_HEIGHT: f32 = 24.0;
const MAX_HEIGHT: f32 = 360.0;

/// One span to draw. A span without an end is still running.
#[derive(Clone, Debug, PartialEq)]
pub struct WaterfallSpan {
    pub key: SharedString,
    pub label: SharedString,
    pub start: DateTime<Utc>,
    pub end: Option<DateTime<Utc>>,
    pub tone: Tone,
}

/// Where a span's bar sits on the axis, as fractions of the whole trace.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Bar {
    pub key: SharedString,
    pub label: SharedString,
    pub offset: f32,
    pub width: f32,
    pub running: bool,
    pub nanos: Option<i64>,
    pub tone: Tone,
}

fn nanos_between(from: DateTime<Utc>, to: DateTime<Utc>) -> i64 {
    (to - from).num_nanoseconds().unwrap_or(i64::MAX)
}

/// Bars for `spans` in their given order, and the axis length in nanoseconds.
/// The axis runs from the earliest start to the latest start or end; a
/// running span stretches to the axis end.
pub(crate) fn layout(spans: &[WaterfallSpan]) -> (Vec<Bar>, i64) {
    let Some(origin) = spans.iter().map(|span| span.start).min() else {
        return (Vec::new(), 0);
    };
    let horizon = spans
        .iter()
        .map(|span| span.end.unwrap_or(span.start).max(span.start))
        .max()
        .unwrap_or(origin);
    let total = nanos_between(origin, horizon).max(1);
    let bars = spans
        .iter()
        .map(|span| {
            let from = nanos_between(origin, span.start);
            let to = span
                .end
                .map_or(total, |end| nanos_between(origin, end))
                .max(from);
            Bar {
                key: span.key.clone(),
                label: span.label.clone(),
                offset: from as f32 / total as f32,
                width: (to - from) as f32 / total as f32,
                running: span.end.is_none(),
                nanos: span.end.map(|end| nanos_between(span.start, end).max(0)),
                tone: span.tone,
            }
        })
        .collect();
    (bars, total)
}

/// Spans as bars on a shared time axis, with the selected one highlighted.
#[derive(IntoElement)]
pub struct Waterfall {
    id: ElementId,
    spans: Vec<WaterfallSpan>,
    selected: Option<SharedString>,
}

impl Waterfall {
    pub fn new(id: impl Into<ElementId>, spans: Vec<WaterfallSpan>) -> Self {
        Self {
            id: id.into(),
            spans,
            selected: None,
        }
    }

    pub fn selected(mut self, key: Option<SharedString>) -> Self {
        self.selected = key;
        self
    }
}

impl RenderOnce for Waterfall {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let (bars, total) = layout(&self.spans);
        let axis = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .h(px(28.0))
            .border_b_1()
            .border_color(theme.border)
            .text_color(theme.text_muted)
            .font_weight(FontWeight::MEDIUM)
            .child(div().w(px(LABEL_WIDTH)).flex_none().child("Span"))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .justify_between()
                    .child("0")
                    .child(SharedString::from(format_nanos(total))),
            )
            .child(
                div()
                    .w(px(DURATION_WIDTH))
                    .flex_none()
                    .text_right()
                    .child("Duration"),
            );
        let rows = bars.into_iter().map(|bar| {
            let chosen = self.selected.as_ref() == Some(&bar.key);
            let color = bar.tone.color(&theme);
            let duration: SharedString = match bar.nanos {
                Some(nanos) => format_nanos(nanos).into(),
                None => "running".into(),
            };
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .px(px(10.0))
                .h(px(ROW_HEIGHT))
                .when(chosen, |el| el.bg(theme.element_active))
                .child(
                    div()
                        .w(px(LABEL_WIDTH))
                        .flex_none()
                        .min_w_0()
                        .truncate()
                        .child(bar.label),
                )
                .child(
                    div()
                        .flex_1()
                        .h(px(10.0))
                        .relative()
                        .rounded(px(3.0))
                        .bg(theme.element_hover)
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(relative(bar.offset))
                                .w(relative(bar.width))
                                .min_w(px(2.0))
                                .rounded(px(3.0))
                                .bg(color.opacity(if bar.running { 0.45 } else { 0.85 })),
                        ),
                )
                .child(
                    div()
                        .w(px(DURATION_WIDTH))
                        .flex_none()
                        .text_right()
                        .text_color(theme.text_muted)
                        .child(duration),
                )
        });
        div()
            .id(self.id)
            .w_full()
            .max_h(px(MAX_HEIGHT))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .text_size(px(11.0))
            .text_color(theme.text)
            .child(axis)
            .children(rows)
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(millis: i64) -> DateTime<Utc> {
        Utc.timestamp_millis_opt(millis).unwrap()
    }

    fn span(key: &'static str, start: i64, end: Option<i64>) -> WaterfallSpan {
        WaterfallSpan {
            key: key.into(),
            label: key.into(),
            start: at(start),
            end: end.map(at),
            tone: Tone::Neutral,
        }
    }

    #[test]
    fn bars_sit_where_their_spans_ran_on_one_axis() {
        let (bars, total) = layout(&[span("root", 0, Some(1_000)), span("tool", 250, Some(750))]);
        assert_eq!(total, 1_000_000_000, "the axis spans the whole trace");
        assert_eq!((bars[0].offset, bars[0].width), (0.0, 1.0));
        assert_eq!((bars[1].offset, bars[1].width), (0.25, 0.5));
        assert_eq!(bars[1].nanos, Some(500_000_000));
    }

    #[test]
    fn a_running_span_stretches_to_the_axis_end() {
        let (bars, _) = layout(&[span("done", 0, Some(400)), span("live", 200, None)]);
        assert!(bars[1].running);
        assert_eq!(bars[1].nanos, None, "a running span has no duration yet");
        assert_eq!((bars[1].offset, bars[1].width), (0.5, 0.5));
    }

    #[test]
    fn a_zero_length_trace_still_draws() {
        let (bars, total) = layout(&[span("a", 100, Some(100)), span("b", 100, None)]);
        assert_eq!(total, 1, "the axis never divides by zero");
        assert_eq!((bars[0].offset, bars[0].width), (0.0, 0.0));
        assert_eq!((bars[1].offset, bars[1].width), (0.0, 1.0));
    }

    #[test]
    fn an_end_before_its_start_draws_as_a_point() {
        let (bars, _) = layout(&[span("a", 0, Some(1_000)), span("skewed", 600, Some(500))]);
        assert_eq!(bars[1].width, 0.0);
        assert_eq!(bars[1].nanos, Some(0));
    }

    #[test]
    fn no_spans_no_bars() {
        assert_eq!(layout(&[]), (Vec::new(), 0));
    }
}
