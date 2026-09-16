//! Recent work attributed by Company OS to one exact agent identity.
//! This body panel reads a bounded company history; navigation belongs to the shell.

use company_os_viewport::{
    COMPANY_WORKFLOW_DASHBOARD_SCHEMA, CompanyWorkflowDashboardProjection, WorkflowRunProjection,
};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, KeyDownEvent, Render, Role,
    SharedString, Task, Window, div, prelude::*, px,
};
use zeron_rpc::methods;

use crate::state::AppState;
use crate::theme::Theme;
use crate::workflow_story::{display_time, readable_label, run_title};

#[derive(Debug, Clone)]
pub(crate) enum AgentWorkEvent {
    OpenRun(String),
    OpenConnectors,
}

pub(super) struct AgentWorkPanel {
    state: Entity<AppState>,
    agent_id: String,
    runs: Vec<WorkflowRunProjection>,
    loading: bool,
    stale: bool,
    error: Option<&'static str>,
    load_task: Option<Task<()>>,
}

impl EventEmitter<AgentWorkEvent> for AgentWorkPanel {}

impl AgentWorkPanel {
    pub(super) fn new(state: Entity<AppState>, agent_id: String, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            state,
            agent_id,
            runs: Vec::new(),
            loading: false,
            stale: false,
            error: None,
            load_task: None,
        };
        panel.load(cx);
        panel
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if self.agent_id.trim().is_empty() {
            self.error = Some("Select an agent to view recent work.");
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Connect to Company OS, then choose Refresh.");
            cx.notify();
            return;
        };
        self.loading = true;
        self.error = None;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::READ_COMPANY_WORKFLOWS, serde_json::json!({}))
                .await
                // Transport errors can contain addresses and server diagnostics.
                .map_err(|_| "Recent work could not be loaded. Choose Refresh to try again.")
                .and_then(|value| {
                    serde_json::from_value::<CompanyWorkflowDashboardProjection>(value)
                        .map_err(|_| "Recent work could not be read. Choose Refresh to try again.")
                })
                .and_then(|dashboard| {
                    if dashboard.schema == COMPANY_WORKFLOW_DASHBOARD_SCHEMA {
                        Ok(dashboard)
                    } else {
                        Err("Recent work could not be read. Choose Refresh to try again.")
                    }
                });
            let _ = this.update(cx, |panel, cx| {
                panel.loading = false;
                match result {
                    Ok(dashboard) => {
                        panel.stale = dashboard.stale;
                        // Preserve the server's recent-run order. Names, roles, and
                        // conversation IDs never establish ownership here.
                        panel.runs = dashboard
                            .runs
                            .into_iter()
                            .filter(|run| {
                                run.company_agent_id.as_deref() == Some(panel.agent_id.as_str())
                                    && !run.run_id.trim().is_empty()
                            })
                            .take(4)
                            .collect();
                        panel.error = None;
                    }
                    Err(message) => panel.error = Some(message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn run_row(&self, run: &WorkflowRunProjection, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let run_id = run.run_id.clone();
        let key_run_id = run_id.clone();
        let title = run_title(run);
        let status = readable_label(&run.status);
        let tone = match run.status.as_str() {
            "running" | "active" | "in_progress" => theme.busy,
            "success" | "succeeded" | "completed" | "done" => theme.success,
            "error" | "failed" | "timed_out" | "timeout" => theme.danger,
            "requires_human" | "needs_review" | "awaiting_approval" => theme.warning,
            _ => theme.text_faint,
        };
        div()
            .id(SharedString::from(format!("agent-work-run-{}", run.run_id)))
            .role(Role::Button)
            .aria_label(SharedString::from(format!("Open run: {title}, {status}")))
            .tab_index(0)
            .w_full()
            .min_w_0()
            .px(px(Theme::SPACE_SM))
            .py(px(Theme::SPACE_MD))
            .border_b_1()
            .border_color(theme.border)
            .cursor_pointer()
            .hover(|style| style.bg(theme.element_hover))
            .focus_visible(|style| {
                style
                    .border_color(theme.border_strong)
                    .bg(theme.element_hover)
            })
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(AgentWorkEvent::OpenRun(run_id.clone()));
            }))
            .on_key_down(cx.listener(move |_, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    cx.emit(AgentWorkEvent::OpenRun(key_run_id.clone()));
                }
            }))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(14.0))
                            .line_height(px(20.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(SharedString::from(title)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.0))
                            .line_height(px(20.0))
                            .text_color(theme.text_muted)
                            .child("View run →"),
                    ),
            )
            .child(
                div()
                    .mt(px(5.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(theme.text_muted)
                    .child(div().size(px(5.0)).flex_none().rounded_full().bg(tone))
                    .child(SharedString::from(status))
                    .child(div().text_color(theme.text_faint).child("·"))
                    .child(
                        div()
                            .text_color(theme.text_faint)
                            .child(SharedString::from(display_time(&run.started_at))),
                    ),
            )
            .into_any_element()
    }
}

impl Render for AgentWorkPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let notice = if self.loading {
            Some(if self.runs.is_empty() {
                "Loading recent work…"
            } else {
                "Refreshing recent work…"
            })
        } else if let Some(error) = self.error {
            Some(error)
        } else if self.stale {
            Some("Showing last received records. Choose Refresh to check for updates.")
        } else if self.runs.is_empty() {
            Some("No work for this agent in recent company history.")
        } else {
            None
        };
        div()
            .id("company-agent-recent-work")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(Theme::SPACE_SM))
            .pt(px(20.0))
            .border_t_1()
            .border_color(theme.border)
            .text_color(theme.text)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child("Recent work"),
                    )
                    .child(
                        div()
                            .id("agent-work-refresh")
                            .role(Role::Button)
                            .aria_label(if self.loading {
                                "Refreshing recent work"
                            } else {
                                "Refresh recent work"
                            })
                            .tab_index(0)
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(Theme::CONTROL_RADIUS))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .focus_visible(|style| {
                                style.bg(theme.element_active).text_color(theme.text)
                            })
                            .when(!self.loading, |el| {
                                el.cursor_pointer().hover(|style| {
                                    style.bg(theme.element_hover).text_color(theme.text)
                                })
                            })
                            .on_click(cx.listener(|panel, _, _, cx| panel.load(cx)))
                            .on_key_down(cx.listener(|panel, event: &KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    panel.load(cx);
                                }
                            }))
                            .child(if self.loading {
                                "Refreshing…"
                            } else {
                                "Refresh"
                            }),
                    ),
            )
            .when_some(notice, |el, notice| {
                el.child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(19.0))
                        .text_color(theme.text_muted)
                        .child(notice),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .children(self.runs.iter().map(|run| self.run_row(run, cx))),
            )
    }
}
