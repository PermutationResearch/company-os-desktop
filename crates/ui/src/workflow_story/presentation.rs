//! Display-only wording and fallbacks. These never establish authority or evidence.

use company_os_viewport::{
    CompanyWorkflowStoryProjection, WorkflowRunProjection, inspector_items_at,
    provider_display_name,
};
use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};

use super::{InspectorTab, WorkflowStoryPage, label_value, replay_button};

pub(crate) fn readable_label(value: &str) -> String {
    let value = value.trim();
    let label = match value.to_ascii_lowercase().as_str() {
        "success" | "succeeded" | "completed" | "done" => "Completed",
        "running" | "active" | "in_progress" => "In progress",
        "pending" | "queued" => "Queued",
        "requires_human"
        | "needs_human"
        | "needs_review"
        | "awaiting_approval"
        | "approval_required"
        | "waiting_for_approval" => "Needs review",
        "waiting" => "Waiting",
        "paused" | "parked" => "Paused",
        "error" | "failed" => "Failed",
        "cancelled" | "canceled" => "Cancelled",
        "timed_out" | "timeout" => "Timed out",
        "interrupted" => "Interrupted",
        "reclaimed" => "Returned for reassignment",
        "not_started" => "Not started",
        "pass" => "Passed",
        "fail" => "Failed",
        "not_evaluated" => "Not evaluated",
        "unknown" | "" => "Not available",
        "observe run" => "Review the run details and recorded activity",
        "decide approval" => "Review the pending approval",
        "company_os_desktop" => "Company OS desktop",
        _ => {
            // Preserve business prose, acronyms and names. Only expand machine identifiers.
            let words = value.replace('_', " ");
            let mut chars = words.chars();
            return match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Not available".into(),
            };
        }
    };
    label.into()
}

fn is_session_label(value: &str, run: &WorkflowRunProjection) -> bool {
    let value = value.trim().to_ascii_lowercase();
    value.is_empty()
        || value.starts_with("desktop acp session")
        || value == format!("{} workflow", run.provider.to_ascii_lowercase())
        || value == format!("{} workflow", run.backend.to_ascii_lowercase())
}

pub(crate) fn run_title(run: &WorkflowRunProjection) -> String {
    [Some(run.title.as_str()), run.summary.as_deref()]
        .into_iter()
        .flatten()
        .find(|value| !is_session_label(value, run))
        .or_else(|| run.model.as_deref().filter(|name| !name.trim().is_empty()))
        .map(|value| {
            let title = value.split_whitespace().collect::<Vec<_>>().join(" ");
            if title.chars().count() > 120 {
                format!(
                    "{}…",
                    title.chars().take(117).collect::<String>().trim_end()
                )
            } else {
                title
            }
        })
        .unwrap_or_else(|| {
            if run.task_id.is_some() {
                "Task run"
            } else {
                "Agent session"
            }
            .into()
        })
}

pub(crate) fn display_time(value: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(value.trim())
        .or_else(|_| {
            // Run records can use PostgreSQL's space separator and hour-only offset.
            chrono::DateTime::parse_from_str(value.trim(), "%Y-%m-%d %H:%M:%S%.f%#z")
        })
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%b %-d, %Y · %-I:%M %p")
                .to_string()
        })
        .unwrap_or_else(|_| {
            if value.trim().is_empty() {
                "Time not recorded".into()
            } else {
                "Time unavailable".into()
            }
        })
}

fn generic_runtime(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "vendor_cli" | "vendor cli" | "acp" | "company_os_desktop" | "provider not recorded"
    )
}

pub(super) fn runtime_label(value: &str) -> String {
    if generic_runtime(value) {
        "Agent runtime".into()
    } else {
        provider_display_name(value, "")
    }
}

pub(super) fn display_provider(run: &WorkflowRunProjection) -> String {
    // Prefer a recorded worker identity; a generic CLI lane does not identify a vendor.
    [&run.backend, &run.provider, &run.external_system]
        .into_iter()
        .find(|value| !generic_runtime(value))
        .map(|value| runtime_label(value))
        .unwrap_or_else(|| "Agent runtime".into())
}

pub(super) fn needs_recovery(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "error" | "failed" | "timed_out" | "timeout" | "interrupted" | "cancelled" | "canceled"
    )
}

pub(super) fn check_label(state: &str) -> &'static str {
    match state {
        "pass" => "Checked · passed",
        "fail" => "Checked · failed",
        "needs_review" => "Needs review",
        "not_evaluated" => "Not checked",
        _ => "Check unavailable",
    }
}

/// Transport errors may include private endpoints and implementation details.
/// The workflow surface gives operators only the current state and a safe next step.
pub(super) fn workflow_load_failure_message(has_last_received_records: bool) -> &'static str {
    if has_last_received_records {
        "Company OS is offline. Your last received records remain available. Choose Refresh to reconnect."
    } else {
        "Company OS is offline. Choose Refresh to reconnect."
    }
}

pub(super) fn workflow_reconnecting_message(has_last_received_records: bool) -> &'static str {
    if has_last_received_records {
        "Live updates are reconnecting. Your last received records remain available."
    } else {
        "Live updates are reconnecting."
    }
}

pub(super) fn workflow_decision_failure_message() -> &'static str {
    "Company OS could not record your decision. It may not have been applied. Refresh before trying again."
}

/// Review guidance describes the recorded state; it never authorizes a retry or an action.
pub(super) fn render_review_context(
    story: &CompanyWorkflowStoryProjection,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    wash: gpui::Hsla,
    cx: &mut Context<WorkflowStoryPage>,
) -> AnyElement {
    let recovery = needs_recovery(&story.run.status);
    let pending_approval = story
        .decisions
        .iter()
        .any(|decision| decision.status == "pending");
    let result_checked = story.trust.outcome_quality.state == "pass";
    let next_step = if pending_approval {
        "Review the exact proposed action below, then approve or reject it."
    } else if story.result_withheld {
        "Open Run checks to see why the result is unavailable."
    } else if recovery {
        "Review Activity and receipts to establish what happened. Confirm any external changes before retrying, so the same action is not performed twice."
    } else if story.run.terminal && !result_checked {
        "Review the recorded result and its evidence before relying on it. A finished run does not establish that the business outcome is correct."
    } else if story.run.terminal {
        "Review the result and the scope of the recorded checks before using it."
    } else {
        "Work is still in progress. Review recorded activity or return when a result is ready."
    };
    div()
        .id("workflow-result-review")
        .mt(px(12.0))
        .p(px(12.0))
        .rounded(px(9.0))
        .bg(wash)
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(16.0))
                .text_size(px(12.0))
                .text_color(ink)
                .child(SharedString::from(format!(
                    "Execution: {}",
                    check_label(&story.trust.execution_integrity.state)
                )))
                .child(SharedString::from(format!(
                    "Result quality: {}",
                    check_label(&story.trust.outcome_quality.state)
                ))),
        )
        .child(label_value("Next step", next_step, ink, muted))
        .child(
            div()
                .mt(px(10.0))
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .child(review_button(
                    "workflow-review-evidence",
                    "Review evidence",
                    InspectorTab::Receipts,
                    ink,
                    cx,
                ))
                .when_some(story.run.task_id.clone(), |el, task_id| {
                    let key_task_id = task_id.clone();
                    el.child(
                        div()
                            .id("workflow-compare-brief")
                            .role(gpui::Role::Button)
                            .aria_label("Compare saved brief with this run")
                            .tab_index(0)
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(ink)
                            .hover(|style| style.bg(ink.opacity(0.08)))
                            .focus_visible(|style| style.bg(ink.opacity(0.08)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.run_checks_open = true;
                                this.split_task(task_id.clone(), cx);
                            }))
                            .on_key_down(cx.listener(
                                move |this, event: &gpui::KeyDownEvent, _, cx| {
                                    if matches!(
                                        event.keystroke.key.as_str(),
                                        "enter" | "space" | " "
                                    ) {
                                        cx.stop_propagation();
                                        this.run_checks_open = true;
                                        this.split_task(key_task_id.clone(), cx);
                                    }
                                },
                            ))
                            .child("Compare saved brief"),
                    )
                })
                .when(recovery, |el| {
                    el.child(review_button(
                        "workflow-review-recovery",
                        "Review what happened",
                        InspectorTab::Trace,
                        ink,
                        cx,
                    ))
                }),
        )
        .into_any_element()
}

fn review_button(
    id: &'static str,
    label: &'static str,
    tab: InspectorTab,
    ink: gpui::Hsla,
    cx: &mut Context<WorkflowStoryPage>,
) -> AnyElement {
    let open_review = move |page: &mut WorkflowStoryPage, cx: &mut Context<WorkflowStoryPage>| {
        page.inspector_tab = tab;
        if tab == InspectorTab::Receipts {
            page.run_checks_open = true;
        }
        cx.notify();
    };
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(label)
        .tab_index(0)
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(7.0))
        .bg(ink.opacity(0.06))
        .cursor_pointer()
        .hover(|style| style.bg(ink.opacity(0.10)))
        .focus_visible(|style| style.bg(ink.opacity(0.10)))
        .on_click(cx.listener(move |page, _, _, cx| open_review(page, cx)))
        .on_key_down(cx.listener(move |page, event: &gpui::KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                cx.stop_propagation();
                open_review(page, cx);
            }
        }))
        .text_size(px(12.0))
        .text_color(ink)
        .child(label)
        .into_any_element()
}

pub(super) fn render_run_result(
    story: &CompanyWorkflowStoryProjection,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    red: gpui::Hsla,
) -> AnyElement {
    let interrupted = needs_recovery(&story.run.status);
    let summary = story.run.summary.as_deref().filter(|summary| {
        !summary.trim().is_empty() && (interrupted || !is_session_label(summary, &story.run))
    });
    let blocker = story
        .controller
        .blocker
        .as_deref()
        .filter(|text| !text.trim().is_empty());
    let record = if story.result_withheld {
        Some((
            "Result unavailable",
            "Company OS has withheld the result. Review any pending approval and Run checks.",
        ))
    } else if let Some(summary) = summary {
        Some((
            if story.run.terminal {
                "Recorded result"
            } else {
                "Progress"
            },
            summary,
        ))
    } else if interrupted {
        Some((
            "Result",
            blocker.unwrap_or(
                "No failure details were supplied. Review Activity for recorded events.",
            ),
        ))
    } else if story.nodes.is_empty() && story.conversation.is_empty() {
        Some((
            "Run update",
            "No summary was supplied. Refresh to check for recorded updates.",
        ))
    } else {
        None
    };
    div()
        .id("workflow-run-result")
        .min_w_0()
        .max_h(px(240.0))
        .overflow_y_scroll()
        .when_some(record, |el, (title, text)| {
            el.child(label_value(
                title,
                text,
                if interrupted { red } else { ink },
                muted,
            ))
        })
        .when_some(
            blocker.filter(|blocker| record.is_none_or(|(_, text)| text != *blocker)),
            |el, blocker| {
                el.child(label_value(
                    if interrupted {
                        "Failure details"
                    } else {
                        "Needs attention"
                    },
                    blocker,
                    red,
                    muted,
                ))
            },
        )
        .into_any_element()
}

pub(super) fn inspector_empty_message(
    tab: InspectorTab,
    records_exist: bool,
    replay_seq: Option<i64>,
    include_future: bool,
) -> &'static str {
    if records_exist && replay_seq.is_some() && !include_future {
        return "No records at this point in the replay. Step forward or choose Show all records to include later activity.";
    }
    match tab {
        InspectorTab::Conversation => {
            "No conversation records were supplied. Review the run summary above or open Activity for recorded events."
        }
        InspectorTab::Trace => "No activity records were supplied. Refresh to check for updates.",
        InspectorTab::Receipts => {
            "No receipts or artifacts were supplied. Refresh to check for updates; Run checks shows the available verification."
        }
        InspectorTab::Overview => {
            "No run details are available. Refresh to request the latest records."
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_run_fallback(
    story: &CompanyWorkflowStoryProjection,
    replay_seq: Option<i64>,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    wash: gpui::Hsla,
    cx: &mut Context<WorkflowStoryPage>,
) -> AnyElement {
    let conversation = inspector_items_at(&story.conversation, replay_seq, false);
    let activity = inspector_items_at(&story.trace, replay_seq, false);
    let receipts = inspector_items_at(&story.receipts, replay_seq, false);
    let has_records = !conversation.is_empty() || !activity.is_empty() || !receipts.is_empty();
    div()
        .min_w_0()
        .text_size(px(13.0))
        .line_height(px(20.0))
        .text_color(muted)
        .when(!story.result_withheld, |el| {
            el.when_some(conversation.last().copied(), |el, item| {
                el.child(label_value("Latest conversation record in this view", &item.summary, ink, muted))
            })
        })
        .child(
            div().mt(px(16.0)).flex().flex_wrap().gap(px(8.0))
                .when(!conversation.is_empty(), |el| {
                    el.child(replay_button("workflow-summary-conversation", format!("Conversation ({})", conversation.len()),
                        cx.listener(|this, _, _, cx| { this.inspector_tab = InspectorTab::Conversation; cx.notify(); }), wash, ink))
                })
                .when(!activity.is_empty(), |el| {
                    el.child(replay_button("workflow-summary-activity", format!("Activity ({})", activity.len()),
                        cx.listener(|this, _, _, cx| { this.inspector_tab = InspectorTab::Trace; cx.notify(); }), wash, ink))
                })
                .when(!receipts.is_empty(), |el| {
                    el.child(replay_button("workflow-summary-receipts", format!("Receipts ({})", receipts.len()),
                        cx.listener(|this, _, _, cx| { this.inspector_tab = InspectorTab::Receipts; cx.notify(); }), wash, ink))
                }),
        )
        .child(div().mt(px(12.0)).child(SharedString::from(
            if has_records {
                "Open these records in Run details. Workflow creation and editing are not available in this view."
            } else {
                "Use Refresh to check for new records. Workflow creation and editing are not available in this view."
            }
        )))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{
        display_time, workflow_decision_failure_message, workflow_load_failure_message,
        workflow_reconnecting_message,
    };

    #[test]
    fn database_run_dates_match_the_same_rfc3339_instant() {
        let rfc3339 = display_time("2026-09-03T22:02:12.172392Z");
        assert_eq!(display_time("2026-09-03 22:02:12.172392+00"), rfc3339);
        assert_eq!(display_time("2026-09-03 18:02:12.172392-04"), rfc3339);
        assert!(
            rfc3339.contains("2026 · "),
            "expected a human date: {rfc3339}"
        );
        assert!(
            !rfc3339.contains(".172392"),
            "fractional seconds should not crowd the label"
        );
    }

    #[test]
    fn missing_or_invalid_dates_do_not_render_raw_values() {
        assert_eq!(display_time(" "), "Time not recorded");
        assert_eq!(display_time("2026-99-03 22:02:12+00"), "Time unavailable");
        assert_eq!(display_time("not-a-timestamp"), "Time unavailable");
    }

    #[test]
    fn transport_failures_use_safe_operator_guidance() {
        let messages = [
            workflow_load_failure_message(true),
            workflow_load_failure_message(false),
            workflow_reconnecting_message(true),
            workflow_reconnecting_message(false),
            workflow_decision_failure_message(),
        ];

        for message in messages {
            let normalized = message.to_ascii_lowercase();
            for forbidden in ["http", "127.0.0.1", "/api/", "error sending request"] {
                assert!(
                    !normalized.contains(forbidden),
                    "operator copy leaked transport detail {forbidden:?}: {message}"
                );
            }
        }
        assert!(workflow_load_failure_message(true).contains("Choose Refresh"));
        assert!(workflow_reconnecting_message(true).contains("last received records"));
        assert!(workflow_decision_failure_message().contains("may not have been applied"));
    }
}
