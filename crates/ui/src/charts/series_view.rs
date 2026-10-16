//! Stacked area and line charts over a categorical x axis, with a hover
//! crosshair that reads out every series at the pointer.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, ElementId, Hsla, IntoElement, MouseMoveEvent, ParentElement, PathBuilder, Pixels,
    RenderOnce, SharedString, Styled, TextAlign, TextRun, Window, canvas, div, fill, point,
    prelude::*, px, size,
};

use super::layout::{format_value, label_indices, nice_axis, stack};
use super::spec::{MarkerX, SeriesSpec, ValueFormat};
use super::{child_id, series_color};
use crate::theme::Theme;

const HEIGHT: f32 = 240.0;
const LEFT: f32 = 44.0;
const BOTTOM: f32 = 22.0;
const TOP: f32 = 18.0;
const RIGHT: f32 = 8.0;
const TICKS: usize = 4;

#[derive(IntoElement)]
pub struct SeriesChart {
    id: ElementId,
    spec: SeriesSpec,
    area: bool,
}

impl SeriesChart {
    pub fn new(id: impl Into<ElementId>, spec: SeriesSpec, area: bool) -> Self {
        Self {
            id: id.into(),
            spec,
            area,
        }
    }
}

struct HoverState {
    x: Option<usize>,
    /// Plot origin and width from the last paint, for pointer mapping.
    plot: Rc<Cell<(f32, f32, f32)>>,
}

/// The x position of index `ix` of `len` across `width`.
pub(crate) fn x_at(ix: usize, len: usize, width: f32) -> f32 {
    if len <= 1 {
        width / 2.0
    } else {
        ix as f32 / (len - 1) as f32 * width
    }
}

/// The index nearest to `x` across `width`.
pub(crate) fn index_at(x: f32, len: usize, width: f32) -> Option<usize> {
    if len == 0 || width <= 0.0 || x < -4.0 || x > width + 4.0 {
        return None;
    }
    if len == 1 {
        return Some(0);
    }
    let t = (x / width).clamp(0.0, 1.0);
    Some((t * (len - 1) as f32).round() as usize)
}

fn text_run(len: usize, font: &gpui::Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

impl RenderOnce for SeriesChart {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let state = window.use_keyed_state(child_id(&self.id, "hover"), cx, |_, _| HoverState {
            x: None,
            plot: Rc::new(Cell::new((0.0, 0.0, 0.0))),
        });
        let hover_x = state.read(cx).x;
        let plot_cell = state.read(cx).plot.clone();
        let spec = Rc::new(self.spec);
        let stacked = spec.stacked.unwrap_or(self.area);
        let raw: Vec<Vec<Option<f64>>> = spec.series.iter().map(|s| s.values.clone()).collect();
        let bands = Rc::new(stack(&raw, stacked, spec.percent));
        let format = if spec.percent {
            ValueFormat::Percent
        } else {
            spec.y_format
        };
        let top = bands
            .iter()
            .flat_map(|band| band.iter().map(|(_, hi)| *hi))
            .fold(0.0, f64::max);
        let (y_max, step) = if spec.percent {
            (100.0, 25.0)
        } else {
            nice_axis(top, TICKS)
        };
        let colors: Vec<Hsla> = spec
            .series
            .iter()
            .enumerate()
            .map(|(ix, s)| series_color(ix, &s.name, &theme))
            .collect();
        let markers: Vec<(usize, String)> = spec
            .markers
            .iter()
            .filter_map(|m| {
                let ix = match &m.x {
                    MarkerX::Index(ix) => Some(*ix),
                    MarkerX::Label(label) => spec.x.iter().position(|x| x == label),
                }?;
                (ix < spec.x.len()).then(|| (ix, m.label.clone()))
            })
            .collect();

        let legend = div()
            .flex()
            .flex_wrap()
            .gap_x(px(14.0))
            .gap_y(px(4.0))
            .text_size(px(11.5))
            .text_color(theme.text_muted)
            .children(spec.series.iter().zip(&colors).map(|(s, color)| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().size(px(9.0)).rounded(px(2.0)).bg(*color))
                    .child(SharedString::from(s.name.clone()))
            }));

        let plot = {
            let spec = spec.clone();
            let bands = bands.clone();
            let colors = colors.clone();
            let theme = theme.clone();
            let area = self.area;
            let font = gpui::font(theme.font_sans.clone());
            let plot_cell = plot_cell.clone();
            canvas(
                move |_, _, _| {},
                move |bounds: Bounds<Pixels>, (), window, cx| {
                    let ox = f32::from(bounds.origin.x) + LEFT;
                    let oy = f32::from(bounds.origin.y) + TOP;
                    let w = (f32::from(bounds.size.width) - LEFT - RIGHT).max(1.0);
                    let h = (f32::from(bounds.size.height) - TOP - BOTTOM).max(1.0);
                    plot_cell.set((ox, oy, w));
                    let len = spec.x.len();
                    let y_px = |v: f64| oy + h - (v / y_max).clamp(0.0, 1.0) as f32 * h;
                    let x_px = |ix: usize| ox + x_at(ix, len, w);

                    // Grid and y labels.
                    let mut tick = 0.0;
                    while tick <= y_max + step * 0.01 {
                        let y = y_px(tick);
                        window.paint_quad(fill(
                            Bounds::new(point(px(ox), px(y)), size(px(w), px(1.0))),
                            theme.ink(if tick == 0.0 { 0.16 } else { 0.07 }),
                        ));
                        let label = format_value(tick, format);
                        let line = window.text_system().shape_line(
                            label.clone().into(),
                            px(10.0),
                            &[text_run(label.len(), &font, theme.text_faint)],
                            None,
                        );
                        let _ = line.paint(
                            point(px(ox - 6.0 - f32::from(line.width())), px(y - 7.0)),
                            px(14.0),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                        tick += step;
                    }

                    // X labels, thinned to fit.
                    let room = (w / 72.0).floor().max(1.0) as usize;
                    for ix in label_indices(len, room) {
                        let label = &spec.x[ix];
                        let line = window.text_system().shape_line(
                            label.clone().into(),
                            px(10.0),
                            &[text_run(label.len(), &font, theme.text_faint)],
                            None,
                        );
                        let x = (x_px(ix) - f32::from(line.width()) / 2.0)
                            .clamp(ox - 4.0, ox + w - f32::from(line.width()) + 4.0);
                        let _ = line.paint(
                            point(px(x), px(oy + h + 6.0)),
                            px(14.0),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }

                    // Series: stacked areas paint bottom band first.
                    for (s_ix, (band, color)) in bands.iter().zip(&colors).enumerate() {
                        if area {
                            let mut path = PathBuilder::fill();
                            path.move_to(point(px(x_px(0)), px(y_px(band[0].1))));
                            for (ix, (_, hi)) in band.iter().enumerate().skip(1) {
                                path.line_to(point(px(x_px(ix)), px(y_px(*hi))));
                            }
                            for (ix, (lo, _)) in band.iter().enumerate().rev() {
                                path.line_to(point(px(x_px(ix)), px(y_px(*lo))));
                            }
                            path.close();
                            if let Ok(path) = path.build() {
                                window.paint_path(path, color.opacity(0.88));
                            }
                        }
                        // Line segments, broken at gaps in the raw data.
                        let mut path = PathBuilder::stroke(px(if area { 1.0 } else { 2.0 }));
                        let mut open = false;
                        let raw = &spec.series[s_ix].values;
                        for (ix, (_, hi)) in band.iter().enumerate() {
                            if raw.get(ix).copied().flatten().is_none() && !area {
                                open = false;
                                continue;
                            }
                            let p = point(px(x_px(ix)), px(y_px(*hi)));
                            if open {
                                path.line_to(p);
                            } else {
                                path.move_to(p);
                                open = true;
                            }
                        }
                        if let Ok(path) = path.build() {
                            window.paint_path(
                                path,
                                if area { theme.bg.opacity(0.5) } else { *color },
                            );
                        }
                    }

                    // Markers.
                    for (ix, label) in &markers {
                        let x = x_px(*ix);
                        window.paint_quad(fill(
                            Bounds::new(point(px(x), px(oy - 4.0)), size(px(1.0), px(h + 4.0))),
                            theme.text.opacity(0.8),
                        ));
                        let line = window.text_system().shape_line(
                            label.clone().into(),
                            px(10.5),
                            &[text_run(label.len(), &font, theme.text)],
                            None,
                        );
                        let lx = if x + 6.0 + f32::from(line.width()) > ox + w {
                            x - 6.0 - f32::from(line.width())
                        } else {
                            x + 6.0
                        };
                        let _ = line.paint(
                            point(px(lx), px(oy - 16.0)),
                            px(14.0),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }

                    if let Some(ix) = hover_x {
                        window.paint_quad(fill(
                            Bounds::new(point(px(x_px(ix)), px(oy)), size(px(1.0), px(h))),
                            theme.text.opacity(0.5),
                        ));
                    }
                },
            )
            .size_full()
        };

        let tooltip = hover_x.map(|ix| {
            let (_, _, w) = plot_cell.get();
            let x = LEFT + x_at(ix, spec.x.len(), w);
            let flip = x > LEFT + w * 0.6;
            let rows: Vec<_> = spec
                .series
                .iter()
                .zip(&colors)
                .enumerate()
                .rev()
                .map(|(s_ix, (s, color))| {
                    let (lo, hi) = bands[s_ix][ix];
                    let value = s.values[ix].map(|_| hi - lo);
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().size(px(8.0)).rounded(px(2.0)).bg(*color))
                        .child(div().flex_1().child(SharedString::from(s.name.clone())))
                        .child(
                            div()
                                .pl(px(10.0))
                                .font_family(theme.font_mono.clone())
                                .text_color(theme.text)
                                .child(SharedString::from(
                                    value.map_or("–".into(), |v| format_value(v, format)),
                                )),
                        )
                })
                .collect();
            div()
                .absolute()
                .top(px(TOP))
                .when(flip, |el| el.right(px(LEFT + w + RIGHT - x + 10.0)))
                .when(!flip, |el| el.left(px(x + 10.0)))
                .min_w(px(150.0))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(theme.surface_raised)
                .border_1()
                .border_color(theme.border_strong)
                .shadow_md()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .child(
                    div()
                        .text_color(theme.text)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(SharedString::from(spec.x[ix].clone())),
                )
                .children(rows)
        });

        let len = spec.x.len();
        let move_state = state.clone();
        let leave_state = state.clone();
        let plot_for_move = state.read(cx).plot.clone();
        div().flex().flex_col().gap(px(10.0)).child(legend).child(
            div()
                .id(child_id(&self.id, "plot"))
                .relative()
                .w_full()
                .h(px(HEIGHT))
                .child(plot)
                .children(tooltip)
                .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
                    let (ox, _, w) = plot_for_move.get();
                    let hit = index_at(f32::from(event.position.x) - ox, len, w);
                    move_state.update(cx, |state, cx| {
                        if state.x != hit {
                            state.x = hit;
                            cx.notify();
                        }
                    });
                })
                .on_hover(move |hovered, _, cx| {
                    if !hovered {
                        leave_state.update(cx, |state, cx| {
                            state.x = None;
                            cx.notify();
                        });
                    }
                }),
        )
    }
}
