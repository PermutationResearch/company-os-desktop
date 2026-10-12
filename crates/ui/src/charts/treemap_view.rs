//! Zoomable nested treemap. Tiles paint on one canvas and the pointer is
//! hit-tested against the last layout, so a map of thousands of files costs
//! one element, not thousands.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, Bounds, ContentMask, ElementId, FontWeight, Hsla, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, RenderOnce, SharedString, Styled,
    TextAlign, TextRun, Window, canvas, div, point, prelude::*, px, quad, size,
};

use super::layout::{self, DIR_HEADER, Rect, Tile};
use super::spec::TreeNode;
use super::{child_id, heat_color, series_color, text_on};
use crate::theme::Theme;

const HEIGHT: f32 = 420.0;
const HOTTEST: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    /// Leaf heat on the cool-to-hot scale.
    Churn,
    /// One color per file extension.
    Type,
}

#[derive(IntoElement)]
pub struct Treemap {
    id: ElementId,
    root: Rc<TreeNode>,
    value_label: Option<String>,
    heat_label: Option<String>,
    color: ColorMode,
    hottest: bool,
}

impl Treemap {
    pub fn new(id: impl Into<ElementId>, root: Rc<TreeNode>) -> Self {
        Self {
            id: id.into(),
            root,
            value_label: None,
            heat_label: None,
            color: ColorMode::Churn,
            hottest: false,
        }
    }

    pub fn value_label(mut self, label: Option<String>) -> Self {
        self.value_label = label;
        self
    }

    pub fn heat_label(mut self, label: Option<String>) -> Self {
        self.heat_label = label;
        self
    }

    pub fn color(mut self, color: ColorMode) -> Self {
        self.color = color;
        self
    }

    /// List the hottest files in view under the map.
    pub fn hottest(mut self, hottest: bool) -> Self {
        self.hottest = hottest;
        self
    }
}

#[derive(Default)]
struct Laid {
    origin: (f32, f32),
    tiles: Vec<Tile>,
    key: Option<(usize, Vec<String>, i32, i32)>,
}

struct MapState {
    zoom: Vec<String>,
    hover: Option<(usize, f32, f32)>,
    laid: Rc<RefCell<Laid>>,
}

/// Extension color for the Type mode, stable per extension.
fn type_color(name: &str, theme: &Theme) -> Hsla {
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    let hash = ext
        .bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
    series_color(hash as usize, ext, theme)
}

fn tile_fill(tile: &Tile, max_heat: f64, mode: ColorMode, theme: &Theme) -> Hsla {
    match mode {
        ColorMode::Churn => heat_color(layout::heat_t(tile.heat, max_heat)),
        ColorMode::Type => type_color(&tile.name, theme),
    }
}

fn plural(count: f64, one: &str) -> String {
    let unit = if (count - 1.0).abs() < f64::EPSILON {
        one.to_owned()
    } else if let Some(stem) = one.strip_suffix('y') {
        format!("{stem}ies")
    } else {
        format!("{one}s")
    };
    format!("{} {unit}", layout::format_value(count, Default::default()))
}

impl RenderOnce for Treemap {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let state = window.use_keyed_state(child_id(&self.id, "state"), cx, |_, _| MapState {
            zoom: Vec::new(),
            hover: None,
            laid: Rc::default(),
        });
        // A zoom path can vanish when the tree changes (tests hidden).
        let zoom = {
            let zoom = state.read(cx).zoom.clone();
            if self.root.descend(&zoom).is_some_and(|n| !n.is_leaf()) {
                zoom
            } else {
                Vec::new()
            }
        };
        let node = self.root.descend(&zoom).unwrap_or(&self.root);
        let max_heat = self.root.max_heat();
        let value_label = self.value_label.clone().unwrap_or_else(|| "value".into());
        let heat_label = self.heat_label.clone();
        let laid = state.read(cx).laid.clone();
        let hover = state.read(cx).hover;
        let mode = self.color;

        let breadcrumb = {
            let mut crumbs = vec![(self.root.name.clone(), 0usize)];
            crumbs.extend(
                zoom.iter()
                    .enumerate()
                    .map(|(ix, name)| (name.clone(), ix + 1)),
            );
            let last = crumbs.len() - 1;
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.0))
                .text_size(px(12.0))
                .font_family(theme.font_mono.clone())
                .children(
                    crumbs
                        .into_iter()
                        .enumerate()
                        .flat_map(|(ix, (name, depth))| {
                            let state = state.clone();
                            let sep = (ix > 0).then(|| {
                                div()
                                    .text_color(theme.text_faint)
                                    .child("/")
                                    .into_any_element()
                            });
                            let crumb = div()
                                .id(("crumb", ix))
                                .text_color(if ix == last {
                                    theme.text
                                } else {
                                    theme.text_muted
                                })
                                .when(ix != last, |el| {
                                    el.cursor_pointer()
                                        .hover(|el| el.text_color(theme.text))
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            state.update(cx, |state, cx| {
                                                state.zoom.truncate(depth);
                                                state.hover = None;
                                                cx.notify();
                                            });
                                        })
                                })
                                .child(SharedString::from(name))
                                .into_any_element();
                            sep.into_iter().chain(std::iter::once(crumb))
                        }),
                )
        };

        let canvas_el = {
            let root = self.root.clone();
            let zoom = zoom.clone();
            let laid = laid.clone();
            let theme = theme.clone();
            let mono = gpui::font(theme.font_mono.clone());
            let laid_pre = laid.clone();
            let value_label = value_label.clone();
            canvas(
                move |bounds: Bounds<Pixels>, _, _| {
                    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    let mut laid = laid_pre.borrow_mut();
                    laid.origin = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                    let key = (Rc::as_ptr(&root) as usize, zoom.clone(), w as i32, h as i32);
                    if laid.key.as_ref() != Some(&key) {
                        let node = root.descend(&zoom).unwrap_or(&root);
                        laid.tiles = layout::nest(node, Rect::new(0.0, 0.0, w, h));
                        laid.key = Some(key);
                    }
                },
                move |bounds, (), window, cx| {
                    let laid = laid.borrow();
                    let origin = bounds.origin;
                    let at = |r: &Rect| {
                        Bounds::new(
                            point(origin.x + px(r.x), origin.y + px(r.y)),
                            size(px(r.w), px(r.h)),
                        )
                    };
                    let dir_fill = theme.ink(0.06);
                    for (ix, tile) in laid.tiles.iter().enumerate() {
                        let fill = if tile.dir {
                            dir_fill
                        } else {
                            tile_fill(tile, max_heat, mode, &theme)
                        };
                        let r = Rect::new(
                            tile.rect.x + 0.5,
                            tile.rect.y + 0.5,
                            (tile.rect.w - 1.0).max(0.5),
                            (tile.rect.h - 1.0).max(0.5),
                        );
                        let hovered = hover.is_some_and(|(h, _, _)| h == ix);
                        window.paint_quad(quad(
                            at(&r),
                            px(1.5),
                            fill,
                            px(if hovered { 1.5 } else { 0.0 }),
                            theme.text,
                            gpui::BorderStyle::Solid,
                        ));
                        let (text, color, size_px) = if tile.dir {
                            if !tile.labeled {
                                continue;
                            }
                            (format!("{}/", tile.name), theme.text_muted, 10.5)
                        } else {
                            if tile.rect.w < 40.0 || tile.rect.h < 15.0 {
                                continue;
                            }
                            (tile.name.clone(), text_on(fill), 10.5)
                        };
                        let mask = ContentMask {
                            bounds: at(&Rect::new(r.x + 3.0, r.y, (r.w - 6.0).max(0.0), r.h)),
                        };
                        let run = |len: usize, color: Hsla| TextRun {
                            len,
                            font: mono.clone(),
                            color,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let line = window.text_system().shape_line(
                            text.clone().into(),
                            px(size_px),
                            &[run(text.len(), color)],
                            None,
                        );
                        let sub = (!tile.dir && tile.rect.h >= 32.0).then(|| {
                            let sub = plural(tile.value, value_label.trim_end_matches('s'));
                            window.text_system().shape_line(
                                sub.clone().into(),
                                px(10.0),
                                &[run(sub.len(), color.opacity(0.72))],
                                None,
                            )
                        });
                        window.with_content_mask(Some(mask), |window| {
                            let top = if tile.dir { r.y + 1.5 } else { r.y + 3.0 };
                            let _ = line.paint(
                                point(origin.x + px(r.x + 4.0), origin.y + px(top)),
                                px(DIR_HEADER - 2.0),
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                            if let Some(sub) = sub {
                                let _ = sub.paint(
                                    point(origin.x + px(r.x + 4.0), origin.y + px(top + 14.0)),
                                    px(13.0),
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                            }
                        });
                    }
                },
            )
            .size_full()
        };

        let tooltip = hover.and_then(|(ix, x, y)| {
            let laid = laid.borrow();
            let tile = laid.tiles.get(ix)?;
            let mut path = zoom.clone();
            path.extend(tile.path.iter().cloned());
            let mut detail = plural(tile.value, value_label.trim_end_matches('s'));
            if !tile.dir
                && let Some(label) = &heat_label
            {
                detail.push_str(&format!(
                    " · {} {label}",
                    layout::format_value(tile.heat, Default::default())
                ));
            }
            if tile.test {
                detail.push_str(" · test");
            }
            Some(
                div()
                    .absolute()
                    .left(px((x + 14.0).min(f32::MAX)))
                    .top(px(y + 14.0))
                    .max_w(px(420.0))
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.border_strong)
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.text)
                            .child(SharedString::from(format!(
                                "{}{}",
                                path.join("/"),
                                if tile.dir { "/" } else { "" }
                            ))),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(detail)),
                    ),
            )
        });

        let map = {
            let move_state = state.clone();
            let down_state = state.clone();
            let right_state = state.clone();
            let leave_state = state.clone();
            let laid_move = laid.clone();
            let laid_down = laid.clone();
            div()
                .id(child_id(&self.id, "map"))
                .relative()
                .w_full()
                .h(px(HEIGHT))
                .rounded(px(6.0))
                .overflow_hidden()
                .cursor_pointer()
                .child(canvas_el)
                .children(tooltip)
                .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
                    let laid = laid_move.borrow();
                    let x = f32::from(event.position.x) - laid.origin.0;
                    let y = f32::from(event.position.y) - laid.origin.1;
                    let hit = layout::hit(&laid.tiles, x, y).map(|ix| (ix, x, y));
                    drop(laid);
                    move_state.update(cx, |state, cx| {
                        if state.hover != hit {
                            state.hover = hit;
                            cx.notify();
                        }
                    });
                })
                .on_hover(move |hovered, _, cx| {
                    if !hovered {
                        leave_state.update(cx, |state, cx| {
                            state.hover = None;
                            cx.notify();
                        });
                    }
                })
                .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let laid = laid_down.borrow();
                    let x = f32::from(event.position.x) - laid.origin.0;
                    let y = f32::from(event.position.y) - laid.origin.1;
                    let Some(ix) = layout::hit(&laid.tiles, x, y) else {
                        return;
                    };
                    let tile = &laid.tiles[ix];
                    // Zoom into the deepest directory under the pointer.
                    let mut target = tile.path.clone();
                    if !tile.dir {
                        target.pop();
                    }
                    drop(laid);
                    if target.is_empty() {
                        return;
                    }
                    down_state.update(cx, |state, cx| {
                        state.zoom.extend(target);
                        state.hover = None;
                        cx.notify();
                    });
                })
                .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                    cx.stop_propagation();
                    right_state.update(cx, |state, cx| {
                        state.zoom.pop();
                        state.hover = None;
                        cx.notify();
                    });
                })
        };

        let legend =
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .when(mode == ColorMode::Churn && max_heat > 0.0, |el| {
                    el.child("0")
                        .child(
                            div()
                                .flex()
                                .w(px(120.0))
                                .h(px(8.0))
                                .rounded(px(4.0))
                                .overflow_hidden()
                                .children((0..24).map(|i| {
                                    div().flex_1().h_full().bg(heat_color(i as f32 / 23.0))
                                })),
                        )
                        .child(SharedString::from(format!(
                            "{} {}",
                            layout::format_value(max_heat, Default::default()),
                            heat_label.clone().unwrap_or_default()
                        )))
                })
                .child(div().flex_1())
                .child("Click to zoom in. Right click to zoom out.");

        let hottest = (self.hottest && max_heat > 0.0).then(|| {
            let mut leaves = Vec::new();
            collect_leaves(node, &mut Vec::new(), &mut leaves);
            leaves.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            leaves.truncate(HOTTEST);
            let top = leaves.first().map_or(1.0, |l| l.1).max(1.0);
            let prefix = if zoom.is_empty() {
                String::new()
            } else {
                format!("{}/", zoom.join("/"))
            };
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child("Hottest files here"),
                )
                .children(
                    leaves
                        .into_iter()
                        .filter(|l| l.1 > 0.0)
                        .map(|(path, heat)| {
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
                                        .child(SharedString::from(format!("{prefix}{path}"))),
                                )
                                .child(
                                    div().w(px(180.0)).flex_none().h(px(6.0)).child(
                                        div()
                                            .h_full()
                                            .rounded(px(3.0))
                                            .w(gpui::relative((heat / top) as f32))
                                            .bg(heat_color(layout::heat_t(heat, max_heat))),
                                    ),
                                )
                                .child(
                                    div()
                                        .w(px(36.0))
                                        .flex_none()
                                        .text_right()
                                        .font_family(theme.font_mono.clone())
                                        .text_color(theme.text)
                                        .child(SharedString::from(layout::format_value(
                                            heat,
                                            Default::default(),
                                        ))),
                                )
                        }),
                )
        });

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(breadcrumb)
            .child(map)
            .child(legend)
            .children(hottest)
    }
}

fn collect_leaves(node: &TreeNode, path: &mut Vec<String>, out: &mut Vec<(String, f64)>) {
    for child in &node.children {
        path.push(child.name.clone());
        if child.is_leaf() {
            out.push((path.join("/"), child.heat.unwrap_or(0.0)));
        } else {
            collect_leaves(child, path, out);
        }
        path.pop();
    }
}
