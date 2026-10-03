//! Read-only repository work. Beads priorities are never inferred from company tasks.

use std::rc::Rc;

use chrono::{DateTime, Local};
use gpui::{
    AnyElement, Context, Entity, FontWeight, KeyDownEvent, Render, Role, SharedString, Task,
    Window, div, prelude::*, px,
};
use zeron_rpc::{RepositoryBead, RepositoryBeadsSnapshot, methods};

use crate::data_table::{Cell, Column, DataTable, Row, Tone};
use crate::state::AppState;
use crate::theme::Theme;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PriorityFilter {
    All,
    Level(u8),
    Unknown,
}

impl PriorityFilter {
    fn matches(self, bead: &RepositoryBead) -> bool {
        match self {
            Self::All => true,
            Self::Level(level) => bead.priority == Some(level),
            Self::Unknown => bead.priority.is_none(),
        }
    }

    fn label(self) -> String {
        match self {
            Self::All => "All".into(),
            Self::Level(level) => format!("P{level}"),
            Self::Unknown => "Not set".into(),
        }
    }
}

fn priority_label(priority: Option<u8>) -> &'static str {
    match priority {
        Some(0) => "P0 · Critical",
        Some(1) => "P1 · High",
        Some(2) => "P2 · Medium",
        Some(3) => "P3 · Low",
        Some(4) => "P4 · Backlog",
        _ => "Priority · Not set",
    }
}

fn priority_tone(priority: Option<u8>) -> Tone {
    match priority {
        Some(0) => Tone::Danger,
        Some(1) => Tone::Warning,
        Some(2) => Tone::Neutral,
        _ => Tone::Muted,
    }
}

fn owner(bead: &RepositoryBead) -> Option<&str> {
    bead.assignee
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

fn next_action(bead: &RepositoryBead) -> &'static str {
    match bead.status.as_str() {
        "blocked" => "Review the blocker in Beads before starting work.",
        "deferred" => "Review when this should return to active work.",
        "draft" => "Clarify the scope before committing to this work.",
        "closed" => "Review the completed work in Beads.",
        "open" | "in_progress" if owner(bead).is_none() => {
            "Assign an owner in Beads so someone can move this forward."
        }
        "in_progress" => "Check the latest progress with the owner.",
        "open" => "Confirm dependencies and the next step with the owner.",
        _ => "Review the source status in Beads before acting.",
    }
}

fn status_label(status: &str) -> &'static str {
    match status {
        "open" => "Open",
        "in_progress" => "In progress",
        "blocked" => "Blocked",
        "deferred" => "Deferred",
        "draft" => "Draft",
        "closed" => "Closed",
        _ => "Status unavailable",
    }
}

/// A status's tone, and its place in the workflow, which the Status column sorts by.
fn status_cell(status: &str) -> Cell {
    let (tone, rank) = match status {
        "in_progress" => (Tone::Accent, 0.0),
        "open" => (Tone::Neutral, 1.0),
        "blocked" => (Tone::Danger, 2.0),
        "draft" => (Tone::Muted, 3.0),
        "deferred" => (Tone::Muted, 4.0),
        "closed" => (Tone::Success, 5.0),
        _ => (Tone::Muted, 6.0),
    };
    Cell::tag(status_label(status), tone).ranked(rank)
}

fn columns() -> [Column; 5] {
    [
        Column::new("priority", "Priority")
            .width(px(84.0))
            .placeholder("Not set"),
        Column::new("id", "ID").width(px(152.0)).mono(),
        Column::new("title", "Title"),
        Column::new("status", "Status").width(px(124.0)),
        Column::new("owner", "Owner")
            .width(px(136.0))
            .placeholder("Unassigned"),
    ]
}

fn bead_row(bead: &RepositoryBead) -> Row {
    let priority = match bead.priority {
        Some(level) => {
            Cell::tag(format!("P{level}"), priority_tone(bead.priority)).ranked(f64::from(level))
        }
        None => Cell::Empty,
    };
    Row::new(
        bead.id.clone(),
        [
            priority,
            bead.id.clone().into(),
            bead.title.clone().into(),
            status_cell(&bead.status),
            owner(bead).map(str::to_string).into(),
        ],
    )
}

pub(super) struct BeadsPanel {
    state: Entity<AppState>,
    snapshot: Option<RepositoryBeadsSnapshot>,
    filter: PriorityFilter,
    status_filter: Option<&'static str>,
    loading: bool,
    error: Option<&'static str>,
    loaded_at: Option<DateTime<Local>>,
    load_task: Option<Task<()>>,
}

impl BeadsPanel {
    pub(super) fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            state,
            snapshot: None,
            filter: PriorityFilter::All,
            status_filter: None,
            loading: false,
            error: None,
            loaded_at: None,
            load_task: None,
        };
        panel.refresh(cx);
        panel
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Connect to the desktop runtime, then refresh Beads.");
            cx.notify();
            return;
        };
        self.loading = true;
        self.error = None;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(methods::READ_REPOSITORY_BEADS, serde_json::json!({})).await
                .map_err(|_| "Could not read repository Beads. Check that this desktop host has a configured repository and br installed, then refresh.")
                .and_then(|value| serde_json::from_value::<RepositoryBeadsSnapshot>(value)
                    .map_err(|_| "The Beads response could not be read. Update the desktop runtime, then refresh."));
            let _ = this.update(cx, |panel, cx| {
                panel.loading = false;
                match result {
                    Ok(mut snapshot) => {
                        // Missing or invalid priority remains explicit; display sorting puts it after P4.
                        for bead in &mut snapshot.issues {
                            bead.priority = bead.priority.filter(|level| *level <= 4);
                        }
                        panel.snapshot = Some(snapshot);
                        panel.loaded_at = Some(Local::now());
                        panel.error = None;
                    }
                    Err(message) => panel.error = Some(message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn select_filter(&mut self, filter: PriorityFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    fn select_status(&mut self, status: Option<&'static str>, cx: &mut Context<Self>) {
        self.status_filter = status;
        cx.notify();
    }

    fn status_control(
        &self,
        index: usize,
        status: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let label = status.map(status_label).unwrap_or("All statuses");
        let selected = self.status_filter == status;
        div()
            .id(("beads-view-control", index))
            .role(Role::Button)
            .tab_index(0)
            .aria_label(SharedString::from(format!(
                "{label} status filter{}",
                if selected { ", selected" } else { "" }
            )))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if selected {
                theme.text_muted
            } else {
                theme.border
            })
            .bg(if selected {
                theme.element_active
            } else {
                gpui::transparent_black()
            })
            .text_size(px(12.0))
            .text_color(if selected {
                theme.text
            } else {
                theme.text_muted
            })
            .cursor_pointer()
            .hover(|style| style.bg(theme.element_hover))
            .focus_visible(|style| style.bg(theme.element_active))
            .on_click(cx.listener(move |this, _, _, cx| this.select_status(status, cx)))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    this.select_status(status, cx);
                }
            }))
            .child(label)
            .into_any_element()
    }

    /// What an open row shows: the next step, the priority, and the description.
    fn detail(&self, id: &str, theme: &Theme) -> AnyElement {
        let Some(bead) = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.issues.iter().find(|bead| bead.id == id))
        else {
            return div().into_any_element();
        };
        let tone = match bead.priority {
            Some(0) => theme.danger,
            Some(1) => theme.warning,
            Some(2) => theme.text,
            _ => theme.text_muted,
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .line_height(px(20.0))
                    .child(SharedString::from(format!(
                        "Suggested next step: {}",
                        next_action(bead)
                    ))),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(tone)
                    .child(priority_label(bead.priority)),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("Description preview"),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .line_height(px(21.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(bead.description.clone().unwrap_or_else(
                        || "No description saved for this Bead.".into(),
                    ))),
            )
            .into_any_element()
    }
}

impl Render for BeadsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let snapshot = self.snapshot.as_ref();
        let issues = snapshot
            .map(|snapshot| snapshot.issues.as_slice())
            .unwrap_or_default();
        let filters = [
            PriorityFilter::All,
            PriorityFilter::Level(0),
            PriorityFilter::Level(1),
            PriorityFilter::Level(2),
            PriorityFilter::Level(3),
            PriorityFilter::Level(4),
            PriorityFilter::Unknown,
        ];
        let mut visible: Vec<_> = issues
            .iter()
            .filter(|bead| {
                self.filter.matches(bead)
                    && self
                        .status_filter
                        .is_none_or(|status| bead.status == status)
            })
            .collect();
        // Priority, then id: the order rows fall back to when every column sort is off.
        visible.sort_by_cached_key(|bead| (bead.priority.unwrap_or(5), bead.id.clone()));
        let matching_count = visible.len();
        let rows: Rc<Vec<Row>> = Rc::new(visible.iter().map(|bead| bead_row(bead)).collect());
        let loaded = self.snapshot.is_some();
        let truncated = snapshot.is_some_and(|snapshot| snapshot.truncated);
        let repository = snapshot
            .map(|snapshot| snapshot.repository_name.clone())
            .unwrap_or_else(|| "Repository".into());
        let empty_message = if self.loading {
            "Loading Beads…"
        } else if !loaded {
            "Repository Beads are unavailable."
        } else if issues.is_empty() {
            "No unclosed Beads in this repository."
        } else {
            "No Beads match these filters. Choose All priorities and All statuses to see all loaded work."
        };
        let panel = cx.entity();
        let table = DataTable::new("repository-beads-table", columns())
            .rows(rows)
            .sorts([("priority", true)])
            .body_height(px(520.0))
            .empty(empty_message)
            .detail(move |id, _, cx| {
                let theme = Theme::of(cx).clone();
                panel.read(cx).detail(id, &theme)
            });
        div()
            .id("repository-beads")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .text_color(theme.text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Beads"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.text_muted)
                                    .child(SharedString::from(format!(
                                        "{repository} · Read-only Beads source · Unclosed work"
                                    ))),
                            ),
                    )
                    .child(
                        div()
                            .id("refresh-repository-beads")
                            .role(Role::Button)
                            .aria_label("Refresh Beads")
                            .tab_index(0)
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(theme.border)
                            .text_size(px(12.0))
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.element_hover))
                            .focus_visible(|style| style.bg(theme.element_active))
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    this.refresh(cx);
                                }
                            }))
                            .child(if self.loading {
                                "Refreshing…"
                            } else {
                                "Refresh"
                            }),
                    ),
            )
            .when_some(self.error, |el, error| {
                el.child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(19.0))
                        .text_color(theme.warning)
                        .child(SharedString::from(format!(
                            "{error}{}",
                            if loaded {
                                " Showing the last successful read; priorities may have changed."
                            } else {
                                ""
                            }
                        ))),
                )
            })
            .when(loaded, |el| {
                el.child(
                    div().text_size(px(12.0)).text_color(theme.text_muted)
                        .child("Priority: P0 Critical · P1 High · P2 Medium · P3 Low · P4 Backlog"),
                ).child(
                    div().flex().flex_wrap().gap(px(6.0)).children(
                        filters
                            .into_iter()
                            .enumerate()
                            .filter_map(|(index, filter)| {
                                let count =
                                    issues.iter().filter(|bead| filter.matches(bead)).count();
                                if filter == PriorityFilter::Unknown && count == 0 && self.filter != filter {
                                    return None;
                                }
                                let selected = self.filter == filter;
                                let label = format!("{} · {count}", filter.label());
                                Some(
                                    div()
                                        .id(("beads-priority-filter", index))
                                        .role(Role::Button)
                                        .tab_index(0)
                                        .aria_label(SharedString::from(format!(
                                            "{} priority filter, {count} Beads{}",
                                            filter.label(),
                                            if selected { ", selected" } else { "" }
                                        )))
                                        .px(px(12.0))
                                        .py(px(7.0))
                                        .rounded(px(16.0))
                                        .border_1()
                                        .border_color(if selected {
                                            theme.text_muted
                                        } else {
                                            theme.border
                                        })
                                        .bg(if selected {
                                            theme.element_active
                                        } else {
                                            gpui::transparent_black()
                                        })
                                        .text_size(px(12.0))
                                        .text_color(if selected {
                                            theme.text
                                        } else {
                                            theme.text_muted
                                        })
                                        .cursor_pointer()
                                        .hover(|style| style.bg(theme.element_hover))
                                        .focus_visible(|style| style.bg(theme.element_active))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.select_filter(filter, cx)
                                        }))
                                        .on_key_down(cx.listener(
                                            move |this, event: &KeyDownEvent, _, cx| {
                                                if matches!(
                                                    event.keystroke.key.as_str(),
                                                    "enter" | "space" | " "
                                                ) {
                                                    cx.stop_propagation();
                                                    this.select_filter(filter, cx);
                                                }
                                            },
                                        ))
                                        .child(SharedString::from(label)),
                                )
                            }),
                    ),
                )
            })
            .when(loaded, |el| {
                el.child(
                    div().flex().flex_wrap().items_center().gap(px(6.0))
                        .child(div().text_size(px(12.0)).text_color(theme.text_muted).child("Status"))
                        .children([None, Some("open"), Some("in_progress"), Some("blocked"), Some("deferred"), Some("draft")]
                            .into_iter().enumerate().map(|(index, status)| self.status_control(index, status, cx))),
                ).child(
                    div().text_size(px(12.0)).line_height(px(18.0)).text_color(theme.text_muted)
                        .child(SharedString::from(format!("{matching_count} matching Beads · Press a column header to sort; Shift adds a second sort. Priority counts cover all loaded work. Status comes from Beads; dependency readiness is not checked."))),
                )
            })
            .when(truncated, |el| {
                el.child(div().text_size(px(12.0)).text_color(theme.warning).child(
                    "Showing the first 500 Beads. Filter counts apply to this loaded subset.",
                ))
            })
            .child(table)
            .when_some(self.loaded_at, |el, at| {
                el.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(format!(
                            "Read from Beads at {} · Refresh to check for changes",
                            at.format("%-I:%M:%S %p")
                        ))),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bead(
        id: &str,
        priority: Option<u8>,
        status: &str,
        assignee: Option<&str>,
    ) -> RepositoryBead {
        RepositoryBead {
            id: id.into(),
            title: format!("Title {id}"),
            status: status.into(),
            priority,
            issue_type: "task".into(),
            assignee: assignee.map(Into::into),
            description: None,
        }
    }

    #[test]
    fn a_bead_row_has_one_cell_per_column_keyed_by_its_id() {
        let row = bead_row(&bead("hsm-1", Some(1), "in_progress", Some("  ")));
        assert_eq!(row.key().as_ref(), "hsm-1");
        assert_eq!(row.cells.len(), columns().len());
        assert_eq!(
            row.cells[4],
            Cell::Empty,
            "a blank assignee reads as unassigned"
        );
    }

    #[test]
    fn missing_priority_is_empty_so_it_sorts_after_p4() {
        let rows = vec![
            bead_row(&bead("a", None, "open", None)),
            bead_row(&bead("b", Some(4), "open", None)),
            bead_row(&bead("c", Some(0), "open", None)),
        ];
        let order = crate::data_table::ordered(&rows, &columns(), &[("priority".into(), true)]);
        let keys: Vec<_> = order.iter().map(|ix| rows[*ix].key().to_string()).collect();
        assert_eq!(keys, ["c", "b", "a"]);
    }

    #[test]
    fn status_sorts_by_workflow_not_alphabet() {
        let rows = vec![
            bead_row(&bead("blocked", Some(2), "blocked", None)),
            bead_row(&bead("open", Some(2), "open", None)),
            bead_row(&bead("active", Some(2), "in_progress", None)),
        ];
        let order = crate::data_table::ordered(&rows, &columns(), &[("status".into(), true)]);
        let keys: Vec<_> = order.iter().map(|ix| rows[*ix].key().to_string()).collect();
        assert_eq!(keys, ["active", "open", "blocked"]);
    }
}
