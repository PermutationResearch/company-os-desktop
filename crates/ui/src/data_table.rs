//! A sortable table whose rows can open a detail or be selected, drawn through
//! a virtualized list so long tables stay cheap.
//!
//! Ported from Ely GPUI Components' `tables::DataTable`
//! (https://github.com/ZacharyZhang-NY/Ely-GPUI-Components, MIT OR Apache-2.0),
//! trimmed to text, number, tag and duration cells and restyled onto [`Theme`].

mod cell;
mod sort;
#[cfg(test)]
mod tests;

use std::{collections::HashSet, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, ElementId, Entity, FontWeight, KeyDownEvent, ListAlignment,
    ListSizingBehavior, ListState, Pixels, RenderOnce, Role, SharedString, Window, div, list,
    prelude::*, px,
};

use cell::draw;
pub use cell::{Align, Cell, Column, Tone, format_nanos};
use sort::{next_sort, sorted_by};

use crate::theme::Theme;

const ROW_HEIGHT: f32 = 40.0;
const HEADER_HEIGHT: f32 = 34.0;
const DISCLOSURE_WIDTH: f32 = 28.0;
const CELL_PAD: f32 = 10.0;
const FLEX_MIN_WIDTH: f32 = 80.0;
/// Up to this many rows the table grows to fit; past it the body scrolls in place.
const GROW_LIMIT: usize = 12;

/// One row: its key, which the table remembers it by, and a cell per column.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub(crate) key: SharedString,
    pub(crate) cells: Vec<Cell>,
}

impl Row {
    pub fn new(key: impl Into<SharedString>, cells: impl IntoIterator<Item = Cell>) -> Self {
        Self {
            key: key.into(),
            cells: cells.into_iter().collect(),
        }
    }

    pub fn key(&self) -> &SharedString {
        &self.key
    }
}

type Detail = Rc<dyn Fn(&SharedString, &mut Window, &mut App) -> AnyElement>;
type OnSelect = Rc<dyn Fn(&SharedString, &mut Window, &mut App)>;

/// What the table keeps between frames: its sort, its open rows, and the
/// list that scrolls them.
struct View {
    sort: Vec<(SharedString, bool)>,
    open: HashSet<SharedString>,
    list: ListState,
    shown: Vec<SharedString>,
    rows: Rc<Vec<Row>>,
    /// The selected key last scrolled into view.
    revealed: Option<SharedString>,
}

/// Rows under headers. A press on a sortable header sorts rising, then
/// falling, then off; Shift adds it to the sort. With a detail, a press on a
/// row (or Enter/Space) opens it beneath; with `on_select`, it selects it.
#[derive(IntoElement)]
pub struct DataTable {
    id: ElementId,
    columns: Vec<Column>,
    rows: Rc<Vec<Row>>,
    sorts: Vec<(SharedString, bool)>,
    detail: Option<Detail>,
    selected: Option<SharedString>,
    on_select: Option<OnSelect>,
    body_height: Pixels,
    empty: SharedString,
}

impl DataTable {
    pub fn new(id: impl Into<ElementId>, columns: impl IntoIterator<Item = Column>) -> Self {
        Self {
            id: id.into(),
            columns: columns.into_iter().collect(),
            rows: Rc::default(),
            sorts: Vec::new(),
            detail: None,
            selected: None,
            on_select: None,
            body_height: px(ROW_HEIGHT * GROW_LIMIT as f32),
            empty: "Nothing matches.".into(),
        }
    }

    pub fn rows(mut self, rows: impl Into<Rc<Vec<Row>>>) -> Self {
        self.rows = rows.into();
        self
    }

    /// The sort a fresh table starts with, as `(column key, rising)`; header
    /// presses change it from there.
    pub fn sorts<K: Into<SharedString>>(
        mut self,
        keys: impl IntoIterator<Item = (K, bool)>,
    ) -> Self {
        self.sorts = keys
            .into_iter()
            .map(|(key, rising)| (key.into(), rising))
            .collect();
        self
    }

    /// What an open row shows beneath it.
    pub fn detail(
        mut self,
        detail: impl Fn(&SharedString, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.detail = Some(Rc::new(detail));
        self
    }

    /// Highlights the row with this key, scrolling it into view when it changes.
    pub fn selected(mut self, key: Option<SharedString>) -> Self {
        self.selected = key;
        self
    }

    /// Called with a row's key when it is pressed (or gets Enter/Space). A
    /// table either selects rows or opens them, not both.
    pub fn on_select(
        mut self,
        on_select: impl Fn(&SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_select = Some(Rc::new(on_select));
        self
    }

    /// How tall the body stands once it holds more rows than it grows to fit.
    pub fn body_height(mut self, height: Pixels) -> Self {
        self.body_height = height;
        self
    }

    /// What the body says when there are no rows.
    pub fn empty(mut self, message: impl Into<SharedString>) -> Self {
        self.empty = message.into();
        self
    }
}

/// Row indices in the order `sort` gives; keys naming no column are skipped.
pub(crate) fn ordered(
    rows: &[Row],
    columns: &[Column],
    sort: &[(SharedString, bool)],
) -> Vec<usize> {
    let keys: Vec<(usize, bool)> = sort
        .iter()
        .filter_map(|(key, rising)| {
            columns
                .iter()
                .position(|column| column.key == *key && column.sortable)
                .map(|col| (col, *rising))
        })
        .collect();
    let order = (0..rows.len()).collect();
    if keys.is_empty() {
        order
    } else {
        sorted_by(rows, order, &keys)
    }
}

/// Gives a cell its column's width: fixed, or a share of what is left.
fn sized<E: Styled>(el: E, column: &Column) -> E {
    let el = match column.width {
        Some(width) => el.w(width).flex_none(),
        None => el.flex_1().min_w(px(FLEX_MIN_WIDTH)),
    };
    match column.align {
        Align::End => el.justify_end(),
        Align::Start => el,
    }
}

fn child_id(id: &ElementId, name: String) -> ElementId {
    ElementId::NamedChild(Arc::new(id.clone()), name.into())
}

fn activates(event: &KeyDownEvent) -> bool {
    matches!(event.keystroke.key.as_str(), "enter" | "space" | " ")
}

/// Enter or Space on a row opens or closes it.
fn toggle_on_key(
    view: Entity<View>,
    key: SharedString,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    move |event, _, cx| {
        if activates(event) {
            cx.stop_propagation();
            toggle(&view, &key, cx);
        }
    }
}

/// Enter or Space on a row selects it.
fn select_on_key(
    on_select: OnSelect,
    key: SharedString,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    move |event, window, cx| {
        if activates(event) {
            cx.stop_propagation();
            on_select(&key, window, cx);
        }
    }
}

fn resort(view: &Entity<View>, key: &SharedString, join: bool, cx: &mut App) {
    view.update(cx, |view, cx| {
        view.sort = next_sort(&view.sort, key, join);
        tracing::debug!(sort = ?view.sort, "data table sorted");
        cx.notify();
    });
}

fn toggle(view: &Entity<View>, key: &SharedString, cx: &mut App) {
    view.update(cx, |view, cx| {
        if !view.open.remove(key) {
            view.open.insert(key.clone());
        }
        if let Some(at) = view.shown.iter().position(|shown| shown == key) {
            view.list.remeasure_items(at..at + 1);
        }
        cx.notify();
    });
}

fn header_cell(
    id: &ElementId,
    view: &Entity<View>,
    column: &Column,
    sort: &[(SharedString, bool)],
    theme: &Theme,
) -> AnyElement {
    let place = sort.iter().position(|(key, _)| *key == column.key);
    let mark = place.map(|place| {
        let arrow = if sort[place].1 { "↑" } else { "↓" };
        if sort.len() > 1 {
            format!("{arrow}{}", place + 1)
        } else {
            arrow.to_string()
        }
    });
    let cell = sized(
        div()
            .id(child_id(id, format!("head-{}", column.key)))
            .h_full()
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(CELL_PAD)),
        column,
    )
    .child(div().min_w_0().truncate().child(column.title.clone()))
    .children(mark.map(|mark| {
        div()
            .flex_none()
            .text_color(theme.text)
            .child(SharedString::from(mark))
    }));
    if !column.sortable {
        return cell.into_any_element();
    }
    let state = match place {
        None => "not sorted",
        Some(place) if sort[place].1 => "sorted ascending",
        Some(_) => "sorted descending",
    };
    let (click_view, key_view) = (view.clone(), view.clone());
    let (click_key, key_key) = (column.key.clone(), column.key.clone());
    let text = theme.text;
    let active = theme.element_active;
    cell.role(Role::Button)
        .tab_index(0)
        .aria_label(SharedString::from(format!(
            "{}, {state}. Press to change the sort",
            column.title
        )))
        .cursor_pointer()
        .hover(move |style| style.text_color(text))
        .focus_visible(move |style| style.bg(active))
        .on_click(move |event, _, cx| resort(&click_view, &click_key, event.modifiers().shift, cx))
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            if activates(event) {
                cx.stop_propagation();
                resort(&key_view, &key_key, event.keystroke.modifiers.shift, cx);
            }
        })
        .into_any_element()
}

/// Scrolls a newly selected row into view, and again after the rows reorder.
/// A key not shown yet (still loading) is tried again on the next frame.
fn reveal(view: &mut View, selected: Option<SharedString>, reset: bool) {
    let Some(key) = selected else {
        view.revealed = None;
        return;
    };
    if !reset && view.revealed.as_ref() == Some(&key) {
        return;
    }
    if let Some(at) = view.shown.iter().position(|shown| *shown == key) {
        view.list.scroll_to_reveal_item(at);
        view.revealed = Some(key);
    }
}

/// What drawing one list item needs, shared with the list's render callback.
struct Body {
    id: ElementId,
    view: Entity<View>,
    columns: Rc<Vec<Column>>,
    rows: Rc<Vec<Row>>,
    order: Vec<usize>,
    detail: Option<Detail>,
    selected: Option<SharedString>,
    on_select: Option<OnSelect>,
}

impl Body {
    /// A row read aloud, column by column.
    fn spoken(&self, row: &Row) -> String {
        self.columns
            .iter()
            .zip(&row.cells)
            .map(|(column, cell)| format!("{}: {}", column.title, column.spoken(cell)))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn row(&self, at: usize, window: &mut Window, cx: &mut App) -> AnyElement {
        let row = &self.rows[self.order[at]];
        let theme = Theme::of(cx).clone();
        let open = self.detail.is_some() && self.view.read(cx).open.contains(&row.key);
        let chosen = self.selected.as_ref() == Some(&row.key);
        let cells = self.columns.iter().zip(&row.cells).map(|(column, cell)| {
            sized(div().flex().items_center().px(px(CELL_PAD)), column)
                .child(draw(cell, column, &theme))
        });
        let line = div()
            .id(child_id(&self.id, format!("row-{}", row.key)))
            .w_full()
            .flex()
            .items_center()
            .min_h(px(ROW_HEIGHT))
            .py(px(6.0))
            .rounded(px(Theme::CONTROL_RADIUS))
            .when(chosen, |el| el.bg(theme.element_active))
            .children(cells);
        let line = match (&self.detail, &self.on_select) {
            (None, None) => line,
            (None, Some(on_select)) => {
                let (pressed, key) = (on_select.clone(), row.key.clone());
                line.role(Role::Button)
                    .tab_index(0)
                    .aria_label(SharedString::from(format!(
                        "{}. {}",
                        self.spoken(row),
                        if chosen { "Selected" } else { "Select" }
                    )))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.element_hover))
                    .focus_visible(|style| style.bg(theme.element_active))
                    .on_click(move |_, window, cx| pressed(&key, window, cx))
                    .on_key_down(select_on_key(on_select.clone(), row.key.clone()))
            }
            (Some(_), _) => {
                let spoken = self.spoken(row);
                let (click_view, click_key) = (self.view.clone(), row.key.clone());
                line.role(Role::Button)
                    .tab_index(0)
                    .aria_label(SharedString::from(format!(
                        "{spoken}. {} details",
                        if open { "Hide" } else { "Show" }
                    )))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.element_hover))
                    .focus_visible(|style| style.bg(theme.element_active))
                    .on_click(move |_, _, cx| toggle(&click_view, &click_key, cx))
                    .on_key_down(toggle_on_key(self.view.clone(), row.key.clone()))
                    .child(
                        div()
                            .flex_none()
                            .w(px(DISCLOSURE_WIDTH))
                            .flex()
                            .justify_center()
                            .text_color(theme.text_muted)
                            .child(if open { "−" } else { "+" }),
                    )
            }
        };
        let detail = match (&self.detail, open) {
            (Some(detail), true) => Some(detail(&row.key, window, cx)),
            _ => None,
        };
        // A list lays out each item as its own root, which would otherwise
        // shrink to its content and pull the columns out of line.
        div()
            .w_full()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(theme.border)
            .child(line)
            .children(detail.map(|detail| {
                div()
                    .pl(px(CELL_PAD))
                    .pr(px(DISCLOSURE_WIDTH + CELL_PAD))
                    .pt(px(4.0))
                    .pb(px(16.0))
                    .child(detail)
            }))
            .into_any_element()
    }
}

impl RenderOnce for DataTable {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let count = self.columns.len();
        for row in self.rows.iter() {
            assert_eq!(
                row.cells.len(),
                count,
                "row {} needs a cell per column",
                row.key
            );
        }
        assert!(
            !(self.detail.is_some() && self.on_select.is_some()),
            "a table either opens rows or selects them"
        );
        let seed = self.sorts;
        let first_rows = self.rows.clone();
        let view = window.use_keyed_state(child_id(&self.id, "view".into()), cx, |_, _| View {
            sort: seed,
            open: HashSet::new(),
            list: ListState::new(0, ListAlignment::Top, px(ROW_HEIGHT * 8.0)),
            shown: Vec::new(),
            rows: first_rows,
            revealed: None,
        });
        let order = ordered(&self.rows, &self.columns, &view.read(cx).sort);
        let keys: Vec<SharedString> = order.iter().map(|ix| self.rows[*ix].key.clone()).collect();
        let rows = self.rows.clone();
        let selected = self.selected.clone();
        view.update(cx, |view, _| {
            let reset = view.shown != keys;
            if reset {
                view.list.reset(keys.len());
                view.shown = keys;
            } else if !Rc::ptr_eq(&view.rows, &rows) && view.rows != rows {
                view.list.remeasure();
            }
            view.rows = rows;
            let shown = &view.shown;
            view.open.retain(|key| shown.contains(key));
            reveal(view, selected, reset);
        });

        let theme = Theme::of(cx).clone();
        let sort = view.read(cx).sort.clone();
        let has_detail = self.detail.is_some();
        let header = div()
            .flex()
            .items_center()
            .h(px(HEADER_HEIGHT))
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text_muted)
            .children(
                self.columns
                    .iter()
                    .map(|column| header_cell(&self.id, &view, column, &sort, &theme)),
            )
            .when(has_detail, |el| {
                el.child(div().flex_none().w(px(DISCLOSURE_WIDTH)))
            });

        let item_count = order.len();
        let body: AnyElement = if item_count == 0 {
            div()
                .py(px(18.0))
                .px(px(CELL_PAD))
                .text_color(theme.text_muted)
                .child(self.empty)
                .into_any_element()
        } else {
            let body = Rc::new(Body {
                id: self.id.clone(),
                view: view.clone(),
                columns: Rc::new(self.columns),
                rows: self.rows,
                order,
                detail: self.detail,
                selected: self.selected,
                on_select: self.on_select,
            });
            let rows = list(view.read(cx).list.clone(), move |at, window, cx| {
                body.row(at, window, cx)
            })
            .w_full();
            if item_count <= GROW_LIMIT {
                rows.with_sizing_behavior(ListSizingBehavior::Infer)
                    .into_any_element()
            } else {
                rows.h(self.body_height).into_any_element()
            }
        };

        div()
            .id(self.id)
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .text_size(px(13.0))
            .line_height(px(20.0))
            .text_color(theme.text)
            .child(header)
            .child(body)
    }
}
