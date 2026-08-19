//! The context-window ring: how full the agent's prompt is, as a stroked arc.
//!
//! gpui has no arc primitive, so the ring is painted the way the history
//! graph paints its lanes — a [`canvas`] whose paint closure strokes a
//! [`PathBuilder`] path. The arc is a polyline: at a 24px diameter and a
//! 3.5px stroke, 96 steps around the full circle land well under a pixel
//! apart, which is smoother than the rasterizer can show and far simpler
//! than Bézier arc approximation.

use gpui::{
    AnyElement, App, AppContext as _, Context, Hsla, InteractiveElement as _, IntoElement,
    ParentElement, PathBuilder, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled, Window, canvas, div, point, px,
};
use zeron_proto::view::ContextGauge;

use crate::theme::Theme;

/// Outer diameter of the ring, and the box it is centred in.
const RING_BOX: f32 = 16.0;
const RING_STROKE: f32 = 2.0;
/// Polyline steps around the FULL circle; a partial arc uses its share.
const RING_STEPS: usize = 96;
/// Twelve o'clock, in radians from the +x axis.
const RING_START: f32 = -std::f32::consts::FRAC_PI_2;

/// Stroke an arc of `fraction` turns clockwise from twelve o'clock, inside
/// `bounds`. A zero-length arc paints nothing (`PathBuilder::build` on an
/// empty path errors, and a dot at twelve would read as 1%).
fn stroke_arc(bounds: gpui::Bounds<Pixels>, fraction: f32, color: Hsla, window: &mut gpui::Window) {
    let steps = ((RING_STEPS as f32) * fraction).round() as usize;
    if steps == 0 {
        return;
    }
    let radius = (RING_BOX - RING_STROKE) / 2.0;
    let cx = f32::from(bounds.origin.x) + f32::from(bounds.size.width) / 2.0;
    let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) / 2.0;
    let at = |step: usize| {
        let theta = RING_START + std::f32::consts::TAU * (step as f32 / RING_STEPS as f32);
        point(px(cx + radius * theta.cos()), px(cy + radius * theta.sin()))
    };
    let mut builder = PathBuilder::stroke(px(RING_STROKE));
    builder.move_to(at(0));
    for step in 1..=steps {
        builder.line_to(at(step));
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// The ring alone, sized to its own box.
fn ring(gauge: ContextGauge, theme: &Theme) -> AnyElement {
    let track = crate::theme::ink(0.14);
    let arc = if gauge.over_threshold {
        theme.warning
    } else {
        theme.text_muted
    };
    let fraction = gauge.fraction;
    div()
        .size(px(RING_BOX))
        .flex_none()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    // Track first, full turn, then the used arc over it.
                    stroke_arc(bounds, 1.0, track, window);
                    stroke_arc(bounds, fraction, arc, window);
                },
            )
            .size_full(),
        )
        .into_any_element()
}

/// The composer's context chip: ring + percent, titled with the exact counts.
///
/// Returns `None` when the harness has reported no usable frame — see
/// [`zeron_proto::view::context_gauge`]. A run whose adapter never sends
/// `usage_update` therefore shows nothing at all, which is the honest
/// outcome: zeron cannot estimate the number itself.
pub fn context_chip(
    gauge: Option<ContextGauge>,
    theme: &Theme,
    cx: &mut App,
) -> Option<AnyElement> {
    let gauge = gauge?;
    let _ = cx;
    let tokens = gauge.tokens_label();
    Some(
        div()
            .id("context-window-gauge")
            .h(px(32.0))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .rounded(px(8.0))
            .text_size(px(12.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(if gauge.over_threshold {
                theme.warning
            } else {
                theme.text_muted
            })
            .child(ring(gauge, theme))
            .child(SharedString::from(gauge.percent_label()))
            .tooltip(move |_, cx| {
                cx.new(|_| ContextGaugeTooltip {
                    line: SharedString::from(format!("Context window · {}", tokens)),
                })
                .into()
            })
            .into_any_element(),
    )
}

/// The gauge's hover card: the exact token counts the percentage rounds away.
struct ContextGaugeTooltip {
    line: SharedString,
}

impl Render for ContextGaugeTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        div()
            .h(px(24.0))
            .flex()
            .items_center()
            .px(px(8.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(theme.border_strong)
            .bg(theme.surface_raised)
            .text_size(px(11.0))
            .text_color(theme.text_muted)
            .child(self.line.clone())
    }
}
