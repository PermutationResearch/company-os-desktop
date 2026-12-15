//! Compare the visible picker rows. Prices use a logarithmic scale, so a
//! missing score or a free model stays in the list without an invented point.
use super::*;
use gpui::{Hsla, PathBuilder, canvas, point, rgb};
use std::sync::{Arc, Weak};

#[derive(Clone, Copy)]
struct Sample {
    ix: usize,
    price: f64,
    score: f64,
    speed: f64,
}

fn samples(rows: &[ModelRowData]) -> Vec<Sample> {
    rows.iter()
        .enumerate()
        .filter_map(|(ix, row)| {
            let metrics = pool::metrics(row.harness, &row.model.id);
            let (price, score) = (metrics.price?, metrics.int?);
            (price.is_finite() && price > 0.0 && score.is_finite()).then_some(Sample {
                ix,
                price,
                score,
                speed: metrics.tps.unwrap_or_default(),
            })
        })
        .collect()
}

// At the same price keep only the strongest model. A more expensive point
// joins the line only when it improves on every cheaper score.
fn frontier(samples: &[Sample]) -> Vec<Sample> {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| {
        a.price
            .total_cmp(&b.price)
            .then_with(|| b.score.total_cmp(&a.score))
    });
    let mut best = f64::NEG_INFINITY;
    sorted.retain(|p| {
        if p.score <= best {
            return false;
        }
        best = p.score;
        true
    });
    sorted
}

struct Plot {
    width: f32,
    height: f32,
    log_min: f64,
    log_max: f64,
    low: f64,
    high: f64,
    step: f64,
}

impl Plot {
    fn new(points: &[Sample], width: f32, height: f32) -> Self {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        let mut low = f64::INFINITY;
        let mut high = f64::NEG_INFINITY;
        for p in points {
            min = min.min(p.price.log10());
            max = max.max(p.price.log10());
            low = low.min(p.score);
            high = high.max(p.score);
        }
        let pad = 0.12 + (1.2 - (max - min)).max(0.0) / 2.0;
        let step = if high - low > 34.0 {
            20.0
        } else if high - low > 15.0 {
            10.0
        } else {
            5.0
        };
        let low = ((low - 1.0) / step).floor() * step;
        let high = (high + step * 0.32).max(low + 2.0 * step);
        Self {
            width,
            height,
            log_min: min - pad,
            log_max: max + pad,
            low,
            high,
            step,
        }
    }
    fn x(&self, log_price: f64) -> f32 {
        ((log_price - self.log_min) / (self.log_max - self.log_min)) as f32 * self.width
    }
    fn y(&self, score: f64) -> f32 {
        ((self.high - score) / (self.high - self.low)) as f32 * self.height
    }
    fn position(&self, p: Sample) -> (f32, f32) {
        (self.x(p.price.log10()), self.y(p.score))
    }
}

// The row list changes after search, a selection or a catalog refresh. Hover
// and keyboard navigation reuse the same rows and thus the same scale and line.
pub(super) struct Cache {
    rows: Weak<Vec<ModelRowData>>,
    width: f32,
    height: f32,
    points: Vec<Sample>,
    edge: Vec<Sample>,
    plot: Option<Plot>,
    selected: Option<usize>,
}

impl Cache {
    fn new(
        rows: &Arc<Vec<ModelRowData>>,
        width: f32,
        height: f32,
        selected: Option<usize>,
    ) -> Self {
        let points = samples(rows);
        let edge = frontier(&points);
        let plot = (!points.is_empty()).then(|| Plot::new(&points, width - 62., height - 126.));
        Self {
            rows: Arc::downgrade(rows),
            width,
            height,
            points,
            edge,
            plot,
            selected,
        }
    }

    fn sample(&self, ix: usize) -> Option<Sample> {
        self.points
            .binary_search_by_key(&ix, |p| p.ix)
            .ok()
            .map(|i| self.points[i])
    }

    fn visible(&self, plot: &Plot, active: usize) -> Vec<(Sample, f32, f32)> {
        // Paint a representative per small screen area. The keyboard cursor
        // can always bring a crowded model forward from the full list.
        let mut visible = Vec::new();
        let assigned = self.selected.and_then(|ix| self.sample(ix));
        let order = assigned
            .into_iter()
            .chain(self.sample(active))
            .chain(self.edge.iter().copied())
            .chain(self.points.iter().copied());
        for sample in order {
            let (x, y) = plot.position(sample);
            if visible
                .iter()
                .any(|&(_, a, b): &(Sample, f32, f32)| (a - x).abs() < 13. && (b - y).abs() < 13.)
            {
                continue;
            }
            visible.push((sample, x, y));
            if visible.len() == 60 {
                break;
            }
        }
        visible
    }
}

fn family(id: &str) -> (&'static str, Hsla) {
    let id = id.to_ascii_lowercase();
    let (name, color) = if id.contains("deepseek") {
        ("DeepSeek", 0xf1b459)
    } else if id.contains("gpt") || id.contains("openai") {
        ("GPT", 0xed8966)
    } else if id.contains("claude") || id.contains("anthropic") {
        ("Claude", 0x58c7af)
    } else if id.contains("gemini") {
        ("Gemini", 0x72a5f4)
    } else {
        ("Other", 0x94a4bd)
    };
    (name, rgb(color).into())
}

fn axes_and_line(plot: &Plot, edge: &[Sample], theme: &Theme) -> gpui::Div {
    let (left, top) = (39., 58.);
    let mut graph = div()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(plot.width))
        .h(px(plot.height))
        .border_l_1()
        .border_b_1()
        .border_color(theme.border_strong);
    let mut grid = vec![];
    let mut y = plot.low;
    while y <= plot.high {
        let at = plot.y(y);
        if at > 12. {
            graph = graph.child(
                div()
                    .absolute()
                    .top(px(at - 8.))
                    .left(px(-33.))
                    .w(px(26.))
                    .text_right()
                    .child(format!("{y:.0}")),
            );
            if y > plot.low {
                grid.push(((0., at), (plot.width, at)));
            }
        }
        y += plot.step;
    }
    for power in (plot.log_min.ceil() as i32)..=(plot.log_max.floor() as i32) {
        let at = plot.x(power as f64);
        if at < 10. || at > plot.width - 27. {
            continue;
        }
        grid.push(((at, 0.), (at, plot.height)));
        graph = graph.child(
            div()
                .absolute()
                .left(px(at - 22.))
                .top(px(plot.height + 5.))
                .w(px(44.))
                .text_center()
                .child(format!("${}", 10f64.powi(power))),
        );
    }
    let line: Vec<_> = edge.iter().map(|p| plot.position(*p)).collect();
    let stroke = theme.text_muted;
    graph
        .child(
            div()
                .absolute()
                .left(px(-24.))
                .top(px(-4.))
                .text_color(theme.text_faint)
                .child("Int"),
        )
        .child(
            div()
                .absolute()
                .right(px(-9.))
                .top(px(plot.height + 5.))
                .text_color(theme.text_faint)
                .child("$/M"),
        )
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let pos = |(x, y): (f32, f32)| {
                        point(bounds.origin.x + px(x), bounds.origin.y + px(y))
                    };
                    let mut path = PathBuilder::stroke(px(0.8));
                    for &((x, y), (u, v)) in &grid {
                        let len = (u - x) + (v - y);
                        let mut i = 0.;
                        while i < len {
                            let along =
                                |n: f32| pos((x + (u - x) * n / len, y + (v - y) * n / len));
                            path.move_to(along(i));
                            path.line_to(along((i + 3.).min(len)));
                            i += 6.;
                        }
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, stroke.opacity(0.24));
                    }
                    if line.len() > 1 {
                        let mut path = PathBuilder::stroke(px(1.25));
                        path.move_to(pos(line[0]));
                        for &p in &line[1..] {
                            path.line_to(pos(p));
                        }
                        if let Ok(path) = path.build() {
                            window.paint_path(path, stroke);
                        }
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
}

impl Pickers {
    pub(super) fn frontier_panel(
        &self,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).for_popup();
        let rows = self.model_rows(cx);
        let effective = self.effective_harness(cx);
        let mut cache = self.frontier_cache.borrow_mut();
        if !cache.as_ref().is_some_and(|entry| {
            entry.width == width
                && entry.height == height
                && entry.rows.ptr_eq(&Arc::downgrade(&rows))
        }) {
            let selected = self.selected_model(cx).and_then(|model| {
                rows.iter()
                    .position(|r| Some(r.harness) == effective && r.model.id == model.id)
            });
            *cache = Some(Cache::new(&rows, width, height, selected));
        }
        let chart = cache.as_ref().expect("chart for the visible rows");
        let panel = popover::popover_card_flush(&theme)
            .bg(theme.surface_overlay)
            .id("company-frontier")
            .debug_selector(|| "company-frontier".to_owned())
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(height))
            .overflow_hidden()
            .text_size(px(11.))
            .text_color(theme.text_muted)
            .child(
                div()
                    .absolute()
                    .left(px(16.))
                    .top(px(11.))
                    .text_size(px(18.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child("Frontier"),
            );
        let Some(plot) = chart.plot.as_ref() else {
            return panel
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px(px(24.))
                        .text_center()
                        .child("These models have no comparable price and intelligence scores."),
                )
                .into_any_element();
        };
        let selected = chart.selected;
        let locked = self.harness_locked(cx);
        let violet: Hsla = rgb(0xa084fb).into();
        let mut legend = vec![];
        if selected.and_then(|ix| chart.sample(ix)).is_some() {
            legend.push(("Assigned", violet));
        }
        let edge = &chart.edge;
        let edge_ids: HashSet<_> = edge.iter().map(|p| p.ix).collect();
        let mut graph = axes_and_line(plot, edge, &theme);
        let visible = chart.visible(plot, self.active);
        let mut labels: Vec<(f32, f32, f32)> = vec![];
        let mut dots = Vec::new();
        for &(p, x, y) in &visible {
            let row = &rows[p.ix];
            let ix = p.ix;
            let assigned = Some(ix) == selected;
            let prominent = assigned || ix == self.active || edge_ids.contains(&ix);
            let (name, tint) = family(&row.model.id);
            if !assigned && !legend.iter().any(|&(key, _)| key == name) {
                legend.push((name, tint));
            }
            let color = if assigned { violet } else { tint };
            let text = &row.model.label;
            let info = format!("{} · Int {:.1} · ${:.3}/M", text, p.score, p.price);
            let enabled = !row.selected_only
                && self.confirmed_models.contains(&row.harness)
                && row.model.readiness.selectable()
                && (!locked || Some(row.harness) == effective);
            if prominent && labels.len() < 6 {
                let w = (text.chars().count() as f32 * 6.3 + 8.).min(plot.width * 0.66);
                let places = [
                    (x + 10., y),
                    (x - w - 10., y),
                    (x - w * 0.5, y - 18.),
                    (x - w * 0.5, y + 18.),
                ];
                if let Some((a, b)) = places.into_iter().find(|&(a, b)| {
                    a >= 0.
                        && a + w <= plot.width
                        && b >= 0.
                        && b <= plot.height - 6.
                        && !labels
                            .iter()
                            .any(|&(l, r, h)| a < r + 3. && a + w > l - 3. && (h - b).abs() < 17.)
                        && !visible
                            .iter()
                            .any(|&(_, u, v)| u > a - 8. && u < a + w + 8. && (v - b).abs() < 14.)
                }) {
                    labels.push((a, a + w, b));
                    graph = graph.child(
                        div()
                            .id(("frontier-label", ix))
                            .absolute()
                            .left(px(a))
                            .top(px(b - 8.))
                            .w(px(w))
                            .truncate()
                            .text_size(px(11.))
                            .rounded(px(3.))
                            .bg(theme.surface_overlay.opacity(0.86))
                            .text_color(if assigned {
                                theme.text
                            } else {
                                theme.text_muted
                            })
                            .tooltip(crate::settings::widgets::text_tooltip(info.clone()))
                            .when(enabled, |el| {
                                el.cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.activate_model_index(ix, cx)
                                    }))
                            })
                            .child(text.clone()),
                    );
                }
            }
            let size = if assigned {
                14.
            } else {
                8. + (p.speed as f32 / 45.).clamp(0., 5.)
            };
            let dot = div()
                .id(("frontier-model", ix))
                .debug_selector(move || format!("company-frontier-point-{ix}"))
                .absolute()
                .left(px(x - 9.))
                .top(px(y - 9.))
                .size(px(18.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .aria_label(info.clone())
                .tooltip(crate::settings::widgets::text_tooltip(info))
                .when(enabled, |el| {
                    el.role(gpui::Role::Button)
                        .cursor_pointer()
                        .hover(|s| s.bg(color.opacity(0.28)))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.activate_model_index(ix, cx)),
                        )
                })
                .child(
                    div()
                        .rounded_full()
                        .size(px(size))
                        .bg(if prominent {
                            color
                        } else {
                            color.opacity(0.38)
                        })
                        .when(assigned, |el| el.border_2().border_color(theme.text))
                        .when(!assigned && ix == self.active, |el| {
                            el.border_1().border_color(theme.text)
                        }),
                );
            dots.push(dot);
        }
        graph = graph.children(dots.into_iter().rev());
        panel
            .child(graph)
            .child(legend_row(legend))
            .into_any_element()
    }
}

fn legend_row(mut legend: Vec<(&'static str, Hsla)>) -> gpui::Div {
    let mut footer = div()
        .absolute()
        .bottom(px(12.))
        .left(px(15.))
        .right(px(10.))
        .flex()
        .gap(px(12.))
        .items_center();
    legend.sort_by_key(|(name, _)| match *name {
        "Assigned" => 0,
        "GPT" => 1,
        "DeepSeek" => 2,
        "Claude" => 3,
        "Gemini" => 4,
        _ => 5,
    });
    for (name, color) in legend {
        footer = footer.child(
            div()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(div().size(px(7.)).flex_none().rounded_full().bg(color))
                .child(div().truncate().child(name)),
        );
    }
    footer
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(ix: usize, price: f64, score: f64) -> Sample {
        Sample {
            ix,
            price,
            score,
            speed: 0.,
        }
    }
    #[test]
    fn frontier_skips_dominated_and_equal_scores_at_greater_prices() {
        let points = [
            sample(0, 1., 40.),
            sample(1, 1., 42.),
            sample(2, 2., 42.),
            sample(3, 4., 30.),
            sample(4, 5., 54.),
            sample(5, 0.5, 25.),
        ];
        assert_eq!(
            frontier(&points).iter().map(|p| p.ix).collect::<Vec<_>>(),
            vec![5, 1, 4]
        );
    }
    #[test]
    fn price_decades_are_evenly_spaced_and_single_models_stay_visible() {
        let points = [sample(0, 0.1, 27.), sample(1, 1., 45.), sample(2, 10., 50.)];
        let axes = Plot::new(&points, 240., 200.);
        assert!(((axes.x(-1.) + axes.x(1.)) * 0.5 - axes.x(0.)).abs() < 0.01);
        let single = Plot::new(&points[..1], 240., 200.);
        let (x, y) = single.position(points[0]);
        assert!(x > 0. && x < 240. && y > 0. && y < 200.);
    }
}
