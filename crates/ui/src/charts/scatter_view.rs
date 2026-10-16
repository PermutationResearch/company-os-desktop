//! Two continuous measures per item: one point each, labelled when there are
//! few enough to read.

use std::rc::Rc;

use gpui::{
    Bounds, ElementId, Hsla, IntoElement, ParentElement, Pixels, RenderOnce, SharedString, Styled,
    TextAlign, TextRun, Window, canvas, div, fill, point, prelude::*, px, size,
};

use super::layout::{format_value, nice_range};
use super::spec::ScatterSpec;
use super::{child_id, series_color};
use crate::theme::Theme;

const HEIGHT: f32 = 260.0;
const LEFT: f32 = 52.0;
const BOTTOM: f32 = 24.0;
const TOP: f32 = 12.0;
const RIGHT: f32 = 12.0;
const TICKS: usize = 4;
/// Above this many points, labels would overlap into noise.
const LABELLED: usize = 14;
const DOT: f32 = 7.0;

#[derive(IntoElement)]
pub struct Scatter {
    id: ElementId,
    spec: Rc<ScatterSpec>,
}

impl Scatter {
    pub fn new(id: impl Into<ElementId>, spec: ScatterSpec) -> Self {
        Self {
            id: id.into(),
            spec: Rc::new(spec),
        }
    }
}

fn run(len: usize, font: &gpui::Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

impl RenderOnce for Scatter {
    fn render(self, _window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let spec = self.spec;
        let span = |pick: fn(&super::spec::ScatterPoint) -> f64| {
            spec.points
                .iter()
                .map(pick)
                .fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)))
        };
        let (x_lo, x_hi) = span(|p| p.x);
        let (y_lo, y_hi) = span(|p| p.y);
        let (x_min, x_max, x_step) = nice_range(x_lo, x_hi, TICKS);
        let (y_min, y_max, y_step) = nice_range(y_lo, y_hi, TICKS);
        let color = series_color(0, "", &theme);
        let plot = {
            let spec = spec.clone();
            let theme = theme.clone();
            let font = gpui::font(theme.font_sans.clone());
            canvas(
                move |_, _, _| {},
                move |bounds: Bounds<Pixels>, (), window, cx| {
                    let ox = f32::from(bounds.origin.x) + LEFT;
                    let oy = f32::from(bounds.origin.y) + TOP;
                    let w = (f32::from(bounds.size.width) - LEFT - RIGHT).max(1.0);
                    let h = (f32::from(bounds.size.height) - TOP - BOTTOM).max(1.0);
                    let x_px =
                        |v: f64| ox + ((v - x_min) / (x_max - x_min)).clamp(0.0, 1.0) as f32 * w;
                    let y_px = |v: f64| {
                        oy + h - ((v - y_min) / (y_max - y_min)).clamp(0.0, 1.0) as f32 * h
                    };
                    let label = |text: String,
                                 at: (f32, f32),
                                 color: Hsla,
                                 window: &mut Window,
                                 cx: &mut gpui::App,
                                 align_right: bool| {
                        let line = window.text_system().shape_line(
                            text.clone().into(),
                            px(10.0),
                            &[run(text.len(), &font, color)],
                            None,
                        );
                        let x = if align_right {
                            at.0 - f32::from(line.width())
                        } else {
                            at.0
                        };
                        let _ = line.paint(
                            point(px(x), px(at.1)),
                            px(14.0),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    };

                    // Horizontal grid and y ticks.
                    let mut tick = y_min;
                    while tick <= y_max + y_step * 0.01 {
                        let y = y_px(tick);
                        window.paint_quad(fill(
                            Bounds::new(point(px(ox), px(y)), size(px(w), px(1.0))),
                            theme.ink(if tick.abs() < y_step * 0.01 {
                                0.16
                            } else {
                                0.07
                            }),
                        ));
                        label(
                            format_value(tick, spec.y_format),
                            (ox - 6.0, y - 7.0),
                            theme.text_faint,
                            window,
                            cx,
                            true,
                        );
                        tick += y_step;
                    }
                    // X ticks along the bottom.
                    let mut tick = x_min;
                    while tick <= x_max + x_step * 0.01 {
                        let x = x_px(tick);
                        window.paint_quad(fill(
                            Bounds::new(point(px(x), px(oy)), size(px(1.0), px(h))),
                            theme.ink(if tick.abs() < x_step * 0.01 {
                                0.16
                            } else {
                                0.04
                            }),
                        ));
                        label(
                            format_value(tick, spec.x_format),
                            (x - 8.0, oy + h + 6.0),
                            theme.text_faint,
                            window,
                            cx,
                            false,
                        );
                        tick += x_step;
                    }
                    let labelled = spec.points.len() <= LABELLED;
                    for p in spec.points.iter() {
                        let (x, y) = (x_px(p.x), y_px(p.y));
                        window.paint_quad(
                            fill(
                                Bounds::new(
                                    point(px(x - DOT / 2.0), px(y - DOT / 2.0)),
                                    size(px(DOT), px(DOT)),
                                ),
                                color.opacity(0.9),
                            )
                            .corner_radii(gpui::Corners::all(px(DOT / 2.0))),
                        );
                        if labelled {
                            // Points in the right third label leftward so text
                            // stays inside the plot.
                            let right = x > ox + w * 0.66;
                            label(
                                p.label.clone(),
                                (if right { x - 6.0 } else { x + 6.0 }, y - 7.0),
                                theme.text_muted,
                                window,
                                cx,
                                right,
                            );
                        }
                    }
                },
            )
            .size_full()
        };
        let axis_name = |text: Option<String>| {
            div()
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .children(text.map(SharedString::from))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(axis_name(spec.y_label.clone().map(|y| format!("↑ {y}"))))
            .child(
                div()
                    .id(child_id(&self.id, "scatter"))
                    .relative()
                    .w_full()
                    .h(px(HEIGHT))
                    .child(plot),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .child(axis_name(spec.x_label.clone().map(|x| format!("{x} →")))),
            )
    }
}
