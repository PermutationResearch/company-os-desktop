//! Read-only repository work. Beads priorities are never inferred from company tasks.

use chrono::{DateTime, Local};
use gpui::{
    AnyElement, Context, Entity, FontWeight, KeyDownEvent, Render, Role, SharedString, Task,
    Window, div, prelude::*, px,
};
use zeron_rpc::{RepositoryBead, RepositoryBeadsSnapshot, methods};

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum BeadsSort {
    Priority,
    Title,
    Owner,
}

#[derive(Clone, Copy)]
enum ViewControl {
    Status(Option<&'static str>),
    Sort(BeadsSort),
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

pub(super) struct BeadsPanel {
    state: Entity<AppState>,
    snapshot: Option<RepositoryBeadsSnapshot>,
    filter: PriorityFilter,
    status_filter: Option<&'static str>,
    sort: BeadsSort,
    selected: Option<String>,
    visible_limit: usize,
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
            sort: BeadsSort::Priority,
            selected: None,
            visible_limit: 50,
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
                        if panel.selected.as_ref().is_some_and(|id| !snapshot.issues.iter().any(|bead| &bead.id == id)) {
                            panel.selected = None;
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
        self.visible_limit = 50;
        self.selected = None;
        cx.notify();
    }

    fn view_control(
        &self,
        index: usize,
        label: String,
        control: ViewControl,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let selected = match control {
            ViewControl::Status(status) => self.status_filter == status,
            ViewControl::Sort(sort) => self.sort == sort,
        };
        let category = match control {
            ViewControl::Status(_) => "status filter",
            ViewControl::Sort(_) => "sort order",
        };
        div()
            .id(("beads-view-control", index))
            .role(Role::Button)
            .tab_index(0)
            .aria_label(SharedString::from(format!(
                "{label} {category}{}",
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
            .on_click(cx.listener(move |this, _, _, cx| this.set_view_control(control, cx)))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    this.set_view_control(control, cx);
                }
            }))
            .child(SharedString::from(label))
            .into_any_element()
    }

    fn set_view_control(&mut self, control: ViewControl, cx: &mut Context<Self>) {
        match control {
            ViewControl::Status(status) => {
                self.status_filter = status;
                self.selected = None;
            }
            ViewControl::Sort(sort) => self.sort = sort,
        }
        self.visible_limit = 50;
        cx.notify();
    }

    fn row(&self, bead: &RepositoryBead, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let expanded = self.selected.as_deref() == Some(bead.id.as_str());
        let id = bead.id.clone();
        let key_id = id.clone();
        let tone = match bead.priority {
            Some(0) => theme.danger,
            Some(1) => theme.warning,
            Some(2) => theme.text,
            _ => theme.text_muted,
        };
        let badge = bead
            .priority
            .map(|level| format!("P{level}"))
            .unwrap_or_else(|| "Not set".into());
        let meta = format!(
            "{} · {} · {}",
            bead.id,
            status_label(&bead.status),
            owner(bead).unwrap_or("Unassigned")
        );
        div()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .id(SharedString::from(format!("bead-{}", bead.id)))
                    .role(Role::Button)
                    .tab_index(0)
                    .aria_label(SharedString::from(format!(
                        "{}: {}, {}, {}. {} details",
                        bead.id,
                        priority_label(bead.priority),
                        bead.title,
                        status_label(&bead.status),
                        if expanded { "Hide" } else { "Show" }
                    )))
                    .flex()
                    .items_center()
                    .gap(px(14.0))
                    .py(px(14.0))
                    .px(px(8.0))
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.element_hover))
                    .focus_visible(|style| style.bg(theme.element_active))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = if this.selected.as_ref() == Some(&id) {
                            None
                        } else {
                            Some(id.clone())
                        };
                        cx.notify();
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            this.selected = if this.selected.as_ref() == Some(&key_id) {
                                None
                            } else {
                                Some(key_id.clone())
                            };
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .flex_none()
                            .w(px(54.0))
                            .py(px(5.0))
                            .rounded(px(5.0))
                            .text_center()
                            .bg(tone.opacity(0.10))
                            .text_color(tone)
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(badge)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .line_height(px(20.0))
                                    .child(SharedString::from(bead.title.clone())),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .line_height(px(18.0))
                                    .text_color(theme.text_muted)
                                    .child(SharedString::from(meta)),
                            ),
                    )
                    .child(div().text_color(theme.text_muted).child(if expanded {
                        "−"
                    } else {
                        "+"
                    })),
            )
            .when(expanded, |el| {
                el.child(
                    div()
                        .pl(px(76.0))
                        .pr(px(12.0))
                        .pb(px(18.0))
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .child(div().text_size(px(13.0)).line_height(px(20.0)).child(
                            SharedString::from(format!(
                                "Suggested next step: {}",
                                next_action(bead)
                            )),
                        ))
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
                                .child(SharedString::from(
                                    bead.description.clone().unwrap_or_else(|| {
                                        "No description saved for this Bead.".into()
                                    }),
                                )),
                        ),
                )
            })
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
        visible.sort_by_cached_key(|bead| match self.sort {
            BeadsSort::Priority => (bead.priority.unwrap_or(5), String::new(), bead.id.clone()),
            BeadsSort::Title => (0, bead.title.to_lowercase(), bead.id.clone()),
            BeadsSort::Owner => (
                u8::from(owner(bead).is_none()),
                owner(bead).unwrap_or_default().to_lowercase(),
                bead.id.clone(),
            ),
        });
        let shown_count = visible.len().min(self.visible_limit);
        let matching_count = visible.len();
        let rows: Vec<_> = visible
            .iter()
            .take(self.visible_limit)
            .map(|bead| self.row(bead, cx))
            .collect();
        let has_more = visible.len() > self.visible_limit;
        let empty = visible.is_empty();
        let loaded = self.snapshot.is_some();
        let truncated = snapshot.is_some_and(|snapshot| snapshot.truncated);
        let repository = snapshot
            .map(|snapshot| snapshot.repository_name.clone())
            .unwrap_or_else(|| "Repository".into());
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
                            .into_iter().enumerate().map(|(index, status)| {
                                self.view_control(index, status.map(status_label).unwrap_or("All statuses").into(), ViewControl::Status(status), cx)
                            })),
                ).child(
                    div().flex().flex_wrap().items_center().gap(px(6.0))
                        .child(div().text_size(px(12.0)).text_color(theme.text_muted).child("Sort by"))
                        .children([(BeadsSort::Priority, "Priority"), (BeadsSort::Title, "Title"), (BeadsSort::Owner, "Owner")]
                            .into_iter().enumerate().map(|(index, (sort, label))| {
                                self.view_control(index + 10, label.into(), ViewControl::Sort(sort), cx)
                            })),
                ).child(
                    div().text_size(px(12.0)).line_height(px(18.0)).text_color(theme.text_muted)
                        .child(SharedString::from(format!("Showing {shown_count} of {matching_count} matching Beads · Priority counts cover all loaded work. Status comes from Beads; dependency readiness is not checked."))),
                )
            })
            .when(truncated, |el| {
                el.child(div().text_size(px(12.0)).text_color(theme.warning).child(
                    "Showing the first 500 Beads. Filter counts apply to this loaded subset.",
                ))
            })
            .child(div().flex().flex_col().children(rows))
            .when(empty, |el| {
                el.child(
                    div()
                        .py(px(18.0))
                        .text_size(px(13.0))
                        .text_color(theme.text_muted)
                        .child(if self.loading {
                            "Loading Beads…"
                        } else if !loaded {
                            "Repository Beads are unavailable."
                        } else if issues.is_empty() {
                            "No unclosed Beads in this repository."
                        } else {
                            "No Beads match these filters. Choose All priorities and All statuses to see all loaded work."
                        }),
                )
            })
            .when(has_more, |el| {
                el.child(
                    div()
                        .id("beads-show-more")
                        .role(Role::Button)
                        .aria_label("Show more Beads")
                        .tab_index(0)
                        .py(px(10.0))
                        .text_size(px(13.0))
                        .cursor_pointer()
                        .hover(|style| style.text_color(theme.text_muted))
                        .focus_visible(|style| style.bg(theme.element_active))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.visible_limit += 50;
                            cx.notify();
                        }))
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                cx.stop_propagation();
                                this.visible_limit += 50;
                                cx.notify();
                            }
                        }))
                        .child("Show more Beads ↓"),
                )
            })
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
