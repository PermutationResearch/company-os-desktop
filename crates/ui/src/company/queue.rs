//! Home groups recorded task facts; it does not infer priority or permission.
use company_os_viewport::{AttentionKind, CompanyHomeProjection, TaskSessionProjection};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum QueueGroup {
    NeedsYou,
    Review,
    InProgress,
    Queued,
    History,
}

pub(super) fn unfinished(task: &TaskSessionProjection) -> bool {
    !matches!(
        task.state.as_str(),
        "done" | "completed" | "complete" | "closed" | "cancelled" | "canceled"
    )
}

pub(super) fn queue_group(task: &TaskSessionProjection) -> QueueGroup {
    if matches!(task.state.as_str(), "cancelled" | "canceled") {
        return QueueGroup::History;
    }
    if !unfinished(task) {
        return if task.attention == AttentionKind::CompletedUnseen {
            QueueGroup::Review
        } else {
            QueueGroup::History
        };
    }
    if matches!(
        task.state.as_str(),
        "blocked" | "waiting_admin" | "failed" | "error"
    ) || task.attention == AttentionKind::Exception
    {
        QueueGroup::NeedsYou
    } else if matches!(
        task.state.as_str(),
        "requires_human" | "awaiting_approval" | "close_pending"
    ) || matches!(
        task.attention,
        AttentionKind::ApprovalRequired | AttentionKind::CompletedUnseen
    ) {
        QueueGroup::Review
    } else if task.attention == AttentionKind::Overdue {
        QueueGroup::NeedsYou
    } else if matches!(task.state.as_str(), "running" | "in_progress" | "active")
        || task.attention == AttentionKind::Running
    {
        QueueGroup::InProgress
    } else {
        QueueGroup::Queued
    }
}

pub(super) fn needs_attention(task: &TaskSessionProjection) -> bool {
    matches!(queue_group(task), QueueGroup::NeedsYou | QueueGroup::Review)
}

pub(super) fn next_step(task: &TaskSessionProjection) -> &'static str {
    if matches!(task.state.as_str(), "cancelled" | "canceled") {
        return "Cancelled · Open the saved record for context.";
    }
    if !unfinished(task) {
        return if task.attention == AttentionKind::CompletedUnseen {
            "Completion needs review · Open the task to inspect available evidence."
        } else {
            "Task marked complete · Open the record to inspect the result."
        };
    }
    match task.state.as_str() {
        "blocked" => "Work is blocked · Open the brief and check what is missing.",
        "waiting_admin" => "Administrator input needed · Review the recorded request.",
        "failed" | "error" => "Work stopped · Inspect the last run before retrying.",
        "close_pending" => "Completion awaits review · Check the result before closing.",
        "requires_human" | "awaiting_approval" => {
            "Your review is requested · Inspect the proposed action and its effect."
        }
        _ => match task.attention {
            AttentionKind::ApprovalRequired => {
                "A decision is pending · Review the request before work continues."
            }
            AttentionKind::Exception => {
                "An exception was recorded · Inspect the last run before retrying."
            }
            AttentionKind::Overdue => {
                "Marked overdue · Review progress and agree the next step with the owner."
            }
            AttentionKind::CompletedUnseen => {
                "New completion recorded · Open the task to inspect available evidence."
            }
            _ if queue_group(task) == QueueGroup::InProgress => {
                "Work is in progress · Open the latest recorded activity."
            }
            _ if task
                .assigned_agent
                .as_deref()
                .is_none_or(|owner| owner.trim().is_empty()) =>
            {
                "No owner recorded · Review the brief and arrange ownership."
            }
            _ => "Open the brief to review scope and the next step.",
        },
    }
}

/// A short, direct action for the Home queue. Run links only open recorded
/// evidence; they never approve or resume work.
pub(super) fn action_label(task: &TaskSessionProjection, has_run: bool) -> &'static str {
    if !has_run {
        return if needs_attention(task) {
            "Review brief →"
        } else {
            "Open brief →"
        };
    }
    match queue_group(task) {
        QueueGroup::NeedsYou => "Inspect run →",
        QueueGroup::Review if task.attention == AttentionKind::CompletedUnseen => "Review result →",
        QueueGroup::Review => "Review request →",
        QueueGroup::InProgress => "Open activity →",
        QueueGroup::Queued | QueueGroup::History => "Open latest run →",
    }
}

pub(super) fn ordered_tasks(home: &CompanyHomeProjection) -> Vec<TaskSessionProjection> {
    let mut tasks = home.tasks.clone();
    tasks.sort_by(|a, b| {
        (queue_group(a), a.due_at.is_none(), a.due_at, &a.task_id).cmp(&(
            queue_group(b),
            b.due_at.is_none(),
            b.due_at,
            &b.task_id,
        ))
    });
    tasks
}

#[cfg(test)]
mod tests {
    use super::*;
    use company_os_viewport::project_task;
    fn task(id: &str, state: &str, attention: AttentionKind) -> TaskSessionProjection {
        project_task("company", id, id, state, attention, None, None)
    }
    #[test]
    fn terminal_tasks_do_not_keep_stale_overdue_pressure() {
        for state in [
            "done",
            "completed",
            "complete",
            "closed",
            "cancelled",
            "canceled",
        ] {
            assert!(
                !needs_attention(&task("one", state, AttentionKind::Overdue)),
                "{state} must not request overdue action"
            );
        }
    }
    #[test]
    fn unseen_completed_result_is_available_for_review() {
        assert_eq!(
            queue_group(&task("one", "completed", AttentionKind::CompletedUnseen)),
            QueueGroup::Review
        );
        assert_eq!(
            queue_group(&task("two", "cancelled", AttentionKind::CompletedUnseen)),
            QueueGroup::History
        );
    }

    #[test]
    fn home_action_routes_attention_to_review_or_run_without_approving_it() {
        assert_eq!(
            action_label(
                &task(
                    "approval",
                    "requires_human",
                    AttentionKind::ApprovalRequired
                ),
                true
            ),
            "Review request →"
        );
        assert_eq!(
            action_label(&task("failed", "failed", AttentionKind::Exception), true),
            "Inspect run →"
        );
        assert_eq!(
            action_label(
                &task("done", "completed", AttentionKind::CompletedUnseen),
                true
            ),
            "Review result →"
        );
        assert_eq!(
            action_label(&task("blocked", "blocked", AttentionKind::Exception), false),
            "Review brief →"
        );
    }
    #[test]
    fn dated_work_precedes_undated_work_within_a_group() {
        let undated = task("undated", "open", AttentionKind::Idle);
        let mut dated = task("dated", "open", AttentionKind::Idle);
        dated.due_at = Some("2026-09-10T00:00:00Z".parse().unwrap());
        let home = CompanyHomeProjection {
            schema: String::new(),
            company_id: "company".into(),
            goals: vec![],
            tasks: vec![undated, dated],
            follow_ups: vec![],
            activity: vec![],
            memory: None,
        };
        assert_eq!(ordered_tasks(&home)[0].task_id, "dated");
    }
}
