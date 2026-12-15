//! Suggestions are computed locally from the current workspace's verified records.
//! The result is an editable question. A click never executes company work.
use super::{CompanyHomeProjection, CompanyPulseProjection, first_run::FirstRunEvidence, queue};
use crate::icons;
use company_os_viewport::AttentionKind;

#[derive(Clone, PartialEq)]
pub(super) struct Starter {
    pub icon: &'static str,
    pub label: String,
    pub prompt: String,
}

#[derive(Clone, PartialEq)]
pub(super) struct Starters {
    pub company: Option<String>,
    pub items: Vec<Starter>,
}

impl Default for Starters {
    fn default() -> Self {
        Self {
            company: None,
            items: [
                (icons::CALENDAR, "Set priorities", "Help me prioritize my open tasks and deadlines. Ask what I need to deliver first."),
                (icons::CLOCK_CIRCLE, "Map a workflow", "Ask me about one process that takes too much time. Help me map its steps and find the bottleneck."),
                (icons::PEN_NEW_SQUARE, "Plan a project", "Help me turn an idea into a plan. Start by asking what outcome I want and who it is for."),
            ].into_iter().map(|(icon,label,prompt)| Starter {icon,label:label.into(),prompt:prompt.into()}).collect()
        }
    }
}

// Delegated internal work belongs on the full board, outside business suggestions.
pub(super) fn business_title(title: &str) -> bool {
    let title = title.trim();
    // Generated orchestration rows stay on the full board. Their labels
    // describe how an agent runs, not the outcome the operator asked for.
    let lower = title.to_ascii_lowercase();
    let base = lower.strip_prefix("recovery: ").unwrap_or(&lower);
    !title.is_empty()
        && !base.contains("e2e test goal")
        && ![
            "phase · ",
            "sop playbook · ",
            "governed agent session",
            "company os desktop governed",
            "company os direct tool",
            "heartbeat:",
            "group turn · ",
            "golden dry pass",
            "[grok-remote verification",
        ]
        .iter()
        .any(|prefix| base.starts_with(prefix))
        && !matches!(
            base.split_once(" subagent: "),
            Some(("scout" | "researcher" | "reviewer" | "oracle" | "worker", _))
        )
}

impl Starters {
    pub fn for_workspace(
        identity: Option<&FirstRunEvidence>,
        home: Option<&CompanyHomeProjection>,
        pulse: Option<&CompanyPulseProjection>,
        focus: Option<&str>,
    ) -> Self {
        let Some(identity) = identity.filter(|i| i.has_authorized_company()) else {
            return Self::default();
        };
        let id = identity.company_id.as_deref().unwrap_or_default();
        let company = identity.company_name.as_deref().unwrap_or_default().trim();
        let mut result = Self {
            company: Some(company.to_string()),
            items: Vec::new(),
        };
        let mut seen = std::collections::HashSet::new();
        let mut add = |icon, verb: &str, title: &str, ask: &str| {
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            if !business_title(&title) {
                return;
            }
            if result.items.len() >= 3 || title.is_empty() || !seen.insert(title.to_lowercase()) {
                return;
            }
            let mut short = title.chars().take(27).collect::<String>();
            if short != title {
                short.push('…');
            }
            result.items.push(Starter {
                icon,
                label: format!("{verb} · {short}"),
                prompt: format!("For {company}, {ask} Use the company record named {title:?}. Leave decisions and changes to me."),
            });
        };
        if let Some(home) = home.filter(|h| h.company_id == id) {
            let mut tasks = queue::ordered_tasks(home);
            tasks
                .retain(|t| t.company_id == id && queue::unfinished(t) && business_title(&t.title));
            if let Some(goal) = focus {
                tasks.sort_by_key(|t| t.primary_goal_id.as_deref() != Some(goal));
            }
            let now = chrono::Utc::now();
            let (urgent, other): (Vec<_>, Vec<_>) = tasks
                .iter()
                .partition(|t| queue::needs_attention(t) || t.due_at.is_some_and(|due| due < now));
            let review = |task: &company_os_viewport::TaskSessionProjection| {
                let (verb, ask) = match task.state.as_str() {
                    "blocked" => (
                        "Unblock",
                        "what is blocking this task? Identify the missing input and draft a follow-up for its owner.",
                    ),
                    "failed" | "error" => (
                        "Inspect",
                        "what went wrong on the last attempt? Suggest a recovery plan without retrying.",
                    ),
                    "requires_human" | "awaiting_approval" | "close_pending" | "waiting_admin" => (
                        "Review",
                        "summarize the pending decision, options and risks. Do not approve or close anything.",
                    ),
                    _ if task.attention == AttentionKind::ApprovalRequired => (
                        "Review",
                        "what needs approval and what evidence supports it? Leave it pending.",
                    ),
                    _ if task.attention == AttentionKind::Exception => (
                        "Inspect",
                        "summarize the exception and identify the next step.",
                    ),
                    _ => (
                        "Follow up on",
                        "check the deadline and latest progress, then draft a follow-up for review.",
                    ),
                };
                (verb, ask)
            };
            if let Some(task) = urgent.first() {
                let (verb, ask) = review(task);
                add(icons::CLOCK_CIRCLE, verb, &task.title, ask);
            }
            let mut goals: Vec<_> = home
                .goals
                .iter()
                .filter(|g| {
                    g.company_id == id
                        && business_title(&g.title)
                        && matches!(
                            g.status.as_str(),
                            "active" | "open" | "in_progress" | "planned"
                        )
                })
                .collect();
            goals.sort_by_key(|g| Some(g.goal_id.as_str()) != focus);
            if let Some(goal) = goals.first() {
                add(
                    icons::CALENDAR,
                    "Plan",
                    &goal.title,
                    "what progress have we made on this goal? Propose the next milestone and the work needed to reach it.",
                );
            }
            let next_step = |state: &str| match state {
                "open" | "queued" | "pending" => (
                    "Start",
                    "what do we need to get started? Identify the owner and first step, then draft a checklist for review.",
                ),
                _ => (
                    "Continue",
                    "summarize the latest progress on this task and prepare the next step for review.",
                ),
            };
            if let Some(task) = other.first() {
                let (verb, ask) = next_step(&task.state);
                add(icons::PEN_NEW_SQUARE, verb, &task.title, ask);
            }
            for task in urgent.iter().skip(1) {
                let (verb, ask) = review(task);
                add(icons::CLOCK_CIRCLE, verb, &task.title, ask);
            }
            for task in other.iter().skip(1) {
                let (verb, ask) = next_step(&task.state);
                add(icons::PEN_NEW_SQUARE, verb, &task.title, ask);
            }
            for goal in goals.iter().skip(1) {
                add(
                    icons::CALENDAR,
                    "Plan",
                    &goal.title,
                    "which next steps would advance this goal this week?",
                );
            }
            for follow_up in &home.follow_ups {
                add(
                    icons::PEN_NEW_SQUARE,
                    "Explore",
                    &follow_up.title,
                    "assess this suggested follow-up and explain whether it is worth pursuing.",
                );
            }
        }
        if let Some(pulse) = pulse.filter(|p| p.company_id == id) {
            for item in &pulse.opportunities {
                add(
                    icons::PEN_NEW_SQUARE,
                    "Explore",
                    &item.title,
                    "check the evidence for this opportunity and suggest a small first step.",
                );
            }
        }
        if result.items.is_empty() {
            result.items.push(Starter {
                icon: icons::CALENDAR,
                label: "Set a goal".into(),
                prompt: format!("Help me set a measurable goal for {company}. Start with what you know about our work, then ask one question about the outcome we need most."),
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use company_os_viewport::project_task;

    fn identity(id: &str) -> FirstRunEvidence {
        FirstRunEvidence {
            company_id: Some(id.into()),
            company_name: Some(id.into()),
            principal_active: true,
            ..Default::default()
        }
    }

    fn studio() -> CompanyHomeProjection {
        CompanyHomeProjection {
            company_id: "studio".into(),
            schema: company_os_viewport::COMPANY_HOME_SCHEMA.into(),
            tasks: vec![
                project_task(
                    "studio",
                    "job",
                    "Client proofs",
                    "awaiting_approval",
                    AttentionKind::ApprovalRequired,
                    None,
                    None,
                ),
                project_task(
                    "studio",
                    "done",
                    "Finished edits",
                    "done",
                    AttentionKind::Overdue,
                    None,
                    None,
                ),
                project_task(
                    "bakery",
                    "bread",
                    "Missing ingredients",
                    "blocked",
                    AttentionKind::Exception,
                    None,
                    None,
                ),
            ],
            goals: vec![],
            activity: vec![],
            follow_ups: vec![],
            memory: None,
        }
    }

    #[test]
    fn new_passport_work_offers_a_first_step_and_keeps_priorities_visible() {
        let mut home = studio();
        home.tasks.clear();
        for title in ["Invoices", "Lease", "Contract"] {
            home.tasks.push(project_task(
                "studio",
                title,
                title,
                "waiting_admin",
                AttentionKind::ApprovalRequired,
                None,
                None,
            ));
        }
        home.tasks.push(project_task(
            "studio",
            "new",
            "Client intake",
            "open",
            AttentionKind::Idle,
            None,
            None,
        ));
        home.goals.push(
            serde_json::from_value(serde_json::json!({
                "companyId":"studio", "goalId":"growth", "title":"Win new clients",
                "status":"active", "cacheOnly":true
            }))
            .unwrap(),
        );
        let starters = Starters::for_workspace(Some(&identity("studio")), Some(&home), None, None);
        assert_eq!(starters.items.len(), 3);
        assert!(starters.items[0].label.starts_with("Review"));
        assert_eq!(starters.items[1].label, "Plan · Win new clients");
        assert_eq!(starters.items[2].label, "Start · Client intake");
    }

    #[test]
    fn workspace_suggestions_skip_test_goals_and_generated_steps() {
        let mut home = studio();
        for title in ["DRI E2E test goal", "Grow repeat bookings"] {
            home.goals.push(
                serde_json::from_value(serde_json::json!({
                    "companyId":"studio", "goalId":title, "title":title,
                    "status":"active", "cacheOnly":true
                }))
                .unwrap(),
            );
        }
        for title in [
            "Phase · Verify & close",
            "Recovery: Governed agent session · ops",
            "SOP playbook · Deploy",
        ] {
            home.tasks.push(project_task(
                "studio",
                title,
                title,
                "open",
                AttentionKind::Idle,
                None,
                None,
            ));
        }
        let result = Starters::for_workspace(Some(&identity("studio")), Some(&home), None, None);
        assert_eq!(
            result
                .items
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            ["Review · Client proofs", "Plan · Grow repeat bookings"]
        );
    }

    #[test]
    fn studio_review_excludes_other_companies_and_finished_tasks() {
        let result =
            Starters::for_workspace(Some(&identity("studio")), Some(&studio()), None, None);
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].label, "Review · Client proofs");
        assert!(result.items[0].prompt.contains("Do not approve"));
    }

    #[test]
    fn internal_delegations_do_not_become_suggested_questions() {
        let mut home = studio();
        home.tasks.push(project_task(
            "studio",
            "child",
            "scout subagent: Return exactly three items",
            "waiting_admin",
            AttentionKind::ApprovalRequired,
            None,
            None,
        ));
        let result = Starters::for_workspace(Some(&identity("studio")), Some(&home), None, None);
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].label, "Review · Client proofs");
    }

    #[test]
    fn switching_company_drops_previous_records_even_before_new_tasks_arrive() {
        let result =
            Starters::for_workspace(Some(&identity("bakery")), Some(&studio()), None, None);
        assert_eq!(result.company.as_deref(), Some("bakery"));
        assert_eq!(result.items[0].label, "Set a goal");
    }

    #[test]
    fn inactive_membership_does_not_display_company_or_task_names() {
        let mut signed_out = identity("studio");
        signed_out.principal_active = false;
        let result = Starters::for_workspace(Some(&signed_out), Some(&studio()), None, None);
        assert!(result.company.is_none());
        assert!(
            result
                .items
                .iter()
                .all(|s| !s.prompt.contains("Client proofs"))
        );
    }
}
