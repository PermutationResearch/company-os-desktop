//! Native charts for ```chart fences in assistant replies and Markdown files.
//!
//! The fence body is one JSON object (see [`spec`]): stacked area and line
//! charts, horizontal, grouped and diverging bars, heatmaps, scatter plots,
//! change factors, progress, small multiples, treemaps, and a `codebase`
//! treemap that Zeron measures from the chat's own checkout. A Markdown table
//! worth charting gets one too, chosen by [`table_chart`]. Everything draws
//! with gpui; no web view or script runs.

mod codebase;
mod compare_view;
mod grid_view;
pub(crate) mod layout;
mod scatter_view;
mod series_view;
pub mod spec;
pub mod table_chart;
mod treemap_view;

#[cfg(test)]
mod table_tests;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, ElementId, FontWeight, Hsla, IntoElement, ParentElement, RenderOnce, Rgba, SharedString,
    Styled, Task, Window, div, prelude::*, px,
};

use crate::theme::Theme;
use spec::{ChartKind, ChartSpec, CodebaseSpec, Stat};

pub use spec::parse;

/// Parsed fence bodies, newest last. A reply re-renders every frame while it
/// is on screen; this keeps a large treemap from being re-parsed each time.
const PARSE_CACHE: usize = 24;

thread_local! {
    static PARSED: RefCell<Vec<(u64, Rc<Result<ChartSpec, String>>)>> =
        const { RefCell::new(Vec::new()) };
}

thread_local! {
    static TABLES: RefCell<Vec<(u64, Option<Rc<Result<ChartSpec, String>>>)>> =
        const { RefCell::new(Vec::new()) };
}

/// The chart a table gets, if any, cached by its cells: settled replies
/// re-render every frame while on screen.
pub fn for_table(
    columns: &[String],
    rows: &[Vec<String>],
) -> Option<Rc<Result<ChartSpec, String>>> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    columns.hash(&mut hasher);
    rows.hash(&mut hasher);
    let key = hasher.finish();
    TABLES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(pos) = cache.iter().position(|(k, _)| *k == key) {
            let entry = cache.remove(pos);
            let chart = entry.1.clone();
            cache.push(entry);
            return chart;
        }
        let chart = table_chart::choose(columns, rows)
            .1
            .map(|spec| Rc::new(Ok(spec)));
        if cache.len() >= PARSE_CACHE {
            cache.remove(0);
        }
        cache.push((key, chart.clone()));
        chart
    })
}

pub fn parse_cached(source: &str) -> Rc<Result<ChartSpec, String>> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    let key = hasher.finish();
    PARSED.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(pos) = cache.iter().position(|(k, _)| *k == key) {
            let entry = cache.remove(pos);
            let parsed = entry.1.clone();
            cache.push(entry);
            return parsed;
        }
        let parsed = Rc::new(parse(source));
        if cache.len() >= PARSE_CACHE {
            cache.remove(0);
        }
        cache.push((key, parsed.clone()));
        parsed
    })
}

const SERIES: [u32; 8] = [
    0x4C7EF3, 0xE8663D, 0x2BAF7F, 0xD9488F, 0x9B6AE8, 0xD9A521, 0x22A6B8, 0xC9463D,
];

fn rgba(hex: u32) -> Rgba {
    gpui::rgb(hex)
}

/// A series color by index; a series named "Other" reads as neutral.
pub(crate) fn series_color(ix: usize, name: &str, theme: &Theme) -> Hsla {
    if name.eq_ignore_ascii_case("other") {
        return theme.text_faint;
    }
    rgba(SERIES[ix % SERIES.len()]).into()
}

/// Cool to hot, for churn: slate, teal, green, yellow, orange, red.
const HEAT: [u32; 6] = [0x2F4B66, 0x23848F, 0x7FB069, 0xE6C35C, 0xEE8A3C, 0xE2405A];

pub(crate) fn heat_color(t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0) * (HEAT.len() - 1) as f32;
    let ix = (t.floor() as usize).min(HEAT.len() - 2);
    lerp(rgba(HEAT[ix]), rgba(HEAT[ix + 1]), t - ix as f32)
}

pub(crate) fn lerp(a: Rgba, b: Rgba, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
    .into()
}

/// Readable text over a filled tile.
pub(crate) fn text_on(fill: Hsla) -> Hsla {
    let c = fill.to_rgb();
    let luminance = 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    if luminance > 0.55 {
        gpui::hsla(0.0, 0.0, 0.08, 0.88)
    } else {
        gpui::hsla(0.0, 0.0, 1.0, 0.92)
    }
}

/// One chart fence, laid out to the width of the reply.
#[derive(IntoElement)]
pub struct Chart {
    id: ElementId,
    spec: Rc<Result<ChartSpec, String>>,
    workspace_root: Option<SharedString>,
    flush: bool,
}

impl Chart {
    /// `spec` must be an `Ok` parse; callers show the source for errors.
    pub fn new(
        id: impl Into<ElementId>,
        spec: Rc<Result<ChartSpec, String>>,
        workspace_root: Option<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            spec,
            workspace_root,
            flush: false,
        }
    }

    /// No side padding: the chart lines up with the table it was drawn from.
    pub fn flush(mut self) -> Self {
        self.flush = true;
        self
    }
}

pub(crate) fn child_id(id: &ElementId, name: &str) -> ElementId {
    ElementId::NamedChild(Arc::new(id.clone()), name.to_owned().into())
}

impl RenderOnce for Chart {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let Ok(spec) = self.spec.as_ref() else {
            return div().into_any_element();
        };
        let body = match &spec.kind {
            ChartKind::Area(series) => {
                series_view::SeriesChart::new(child_id(&self.id, "area"), series.clone(), true)
                    .into_any_element()
            }
            ChartKind::Line(series) => {
                series_view::SeriesChart::new(child_id(&self.id, "line"), series.clone(), false)
                    .into_any_element()
            }
            ChartKind::Bar(bar) => grid_view::bars(&self.id, bar, &theme),
            ChartKind::Heatmap(heat) => grid_view::heatmap(&self.id, heat, &theme),
            ChartKind::Treemap(tree) => treemap_view::Treemap::new(
                child_id(&self.id, "treemap"),
                Rc::new(tree.root.clone()),
            )
            .value_label(tree.value_label.clone())
            .heat_label(tree.heat_label.clone())
            .into_any_element(),
            ChartKind::Grouped(bar) => compare_view::grouped(&self.id, bar, &theme),
            ChartKind::Diverging(bar) => compare_view::diverging(&self.id, bar, &theme),
            ChartKind::Change(change) => compare_view::change(&self.id, change, &theme),
            ChartKind::Progress(progress) => compare_view::progress(&self.id, progress, &theme),
            ChartKind::Multiples(multiples) => compare_view::multiples(&self.id, multiples, &theme),
            ChartKind::Scatter(scatter) => {
                scatter_view::Scatter::new(child_id(&self.id, "scatter"), scatter.clone())
                    .into_any_element()
            }
            ChartKind::Codebase(codebase) => {
                return chart_frame(
                    spec,
                    codebase_body(&self.id, codebase, self.workspace_root, window, cx),
                    Vec::new(),
                    &theme,
                )
                .into_any_element();
            }
        };
        let frame = chart_frame(spec, body, spec.stats.clone(), &theme);
        if self.flush {
            frame.px_0().pb_0().into_any_element()
        } else {
            frame.into_any_element()
        }
    }
}

fn chart_frame(
    spec: &ChartSpec,
    body: gpui::AnyElement,
    stats: Vec<Stat>,
    theme: &Theme,
) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(14.0))
        .when_some(spec.title.clone(), |el, title| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(title),
                    )
                    .when_some(spec.subtitle.clone(), |el, subtitle| {
                        el.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .child(subtitle),
                        )
                    }),
            )
        })
        .when(!stats.is_empty(), |el| el.child(stat_row(&stats, theme)))
        .child(body)
        .when_some(spec.note.clone(), |el, note| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme.text_muted)
                    .child(note),
            )
        })
}

pub(crate) fn stat_row(stats: &[Stat], theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .gap_x(px(28.0))
        .gap_y(px(8.0))
        .children(stats.iter().map(|stat| {
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .font_family(theme.font_mono.clone())
                        .text_size(px(20.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child(stat.value.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.text_muted)
                        .child(stat.label.clone()),
                )
        }))
}

/// Measured state of one codebase fence: the scan, and the viewer's toggles.
struct CodebaseState {
    result: Option<
        Result<
            (
                Arc<codebase::CodebaseMap>,
                Rc<spec::TreeNode>,
                Option<Rc<spec::TreeNode>>,
            ),
            String,
        >,
    >,
    show_tests: bool,
    color: treemap_view::ColorMode,
    _task: Option<Task<()>>,
}

fn codebase_body(
    id: &ElementId,
    request: &CodebaseSpec,
    workspace_root: Option<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    let theme = Theme::of(cx).clone();
    let request = request.clone();
    let state = window.use_keyed_state(child_id(id, "codebase"), cx, move |_, cx| {
        let dir = codebase::resolve_dir(
            workspace_root.as_deref().unwrap_or_default(),
            request.path.as_deref(),
        );
        let task = match dir {
            Err(error) => {
                return CodebaseState {
                    result: Some(Err(error)),
                    show_tests: true,
                    color: treemap_view::ColorMode::Churn,
                    _task: None,
                };
            }
            Ok(dir) => cx.spawn(async move |this, cx| {
                let scanned =
                    cx.background_executor()
                        .spawn(async move {
                            codebase::scan_cached(&dir, request.days, &request.extensions)
                        })
                        .await;
                let _ = this.update(cx, |state: &mut CodebaseState, cx| {
                    state.result = Some(scanned.map(|map| {
                        let full = Rc::new(map.tree.clone());
                        let without = map.tree.without_tests().map(Rc::new);
                        (map, full, without)
                    }));
                    cx.notify();
                });
            }),
        };
        CodebaseState {
            result: None,
            show_tests: true,
            color: treemap_view::ColorMode::Churn,
            _task: Some(task),
        }
    });
    let current = state.read(cx);
    let (map, full, without) = match &current.result {
        None => {
            return div()
                .h(px(120.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child("Measuring this checkout…")
                .into_any_element();
        }
        Some(Err(error)) => {
            return div()
                .py(px(16.0))
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(error.clone()))
                .into_any_element();
        }
        Some(Ok(result)) => result.clone(),
    };
    let show_tests = current.show_tests;
    let color = current.color;
    let test_share = if map.lines > 0 {
        (map.test_lines as f64 / map.lines as f64 * 100.0).round()
    } else {
        0.0
    };
    let stats = vec![
        Stat {
            value: layout::compact(map.lines as f64),
            label: "lines of code".into(),
        },
        Stat {
            value: layout::group_thousands(map.files as i64),
            label: "files".into(),
        },
        Stat {
            value: format!("{test_share:.0}%"),
            label: "of lines are tests".into(),
        },
        Stat {
            value: layout::group_thousands(map.edits as i64),
            label: format!("file edits, last {} days", map.days),
        },
    ];
    let root = if show_tests {
        full
    } else {
        without.unwrap_or(full)
    };
    let toggle = |label: &'static str, active: bool, on_click: Rc<dyn Fn(&mut App)>| {
        let fade = format!("{label}-chip");
        div()
            .id(SharedString::from(fade))
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .text_size(px(11.5))
            .text_color(if active { theme.text } else { theme.text_muted })
            .when(active, |el| el.bg(theme.ink(0.08)))
            .hover(|el| el.bg(theme.ink(0.06)))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                on_click(cx);
            })
            .child(label)
    };
    let set_color = |mode: treemap_view::ColorMode| -> Rc<dyn Fn(&mut App)> {
        let state = state.clone();
        Rc::new(move |cx: &mut App| {
            state.update(cx, |state, cx| {
                state.color = mode;
                cx.notify();
            })
        })
    };
    let flip_tests: Rc<dyn Fn(&mut App)> = {
        let state = state.clone();
        Rc::new(move |cx: &mut App| {
            state.update(cx, |state, cx| {
                state.show_tests = !state.show_tests;
                cx.notify();
            })
        })
    };
    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(stat_row(&stats, &theme))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(12.0))
                        .font_family(theme.font_mono.clone())
                        .text_color(theme.text_muted)
                        .child(SharedString::from(map.name.clone())),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.text_faint)
                        .child("Color"),
                )
                .child(toggle(
                    "Churn",
                    color == treemap_view::ColorMode::Churn,
                    set_color(treemap_view::ColorMode::Churn),
                ))
                .child(toggle(
                    "Type",
                    color == treemap_view::ColorMode::Type,
                    set_color(treemap_view::ColorMode::Type),
                ))
                .child(div().w(px(1.0)).h(px(14.0)).mx(px(4.0)).bg(theme.border))
                .child(toggle("Tests", show_tests, flip_tests)),
        )
        .child(
            treemap_view::Treemap::new(child_id(id, "codebase-map"), root)
                .value_label(Some("lines".into()))
                .heat_label(Some(format!("edits in {} days", map.days)))
                .color(color)
                .hottest(true),
        )
        .into_any_element()
}
