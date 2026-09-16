use super::*;

fn agent(name: &str, status: &str) -> CompanyAgentProjection {
    serde_json::from_value(serde_json::json!({
        "agentId": name, "companyId": "company", "name": name,
        "role": "operator", "status": status
    }))
    .unwrap()
}

#[test]
fn company_team_includes_custom_roles_and_paused_agents() {
    let roster = CompanyAgentsProjection {
        schema: "test".into(),
        company_id: "company".into(),
        agents: vec![
            agent("velora_finance_controller", "active"),
            agent("agt_builder", "active"),
            agent("maintenance_coordinator", "paused"),
        ],
    };
    let visible = gallery_agents(&roster);
    assert_eq!(
        visible.len(),
        3,
        "Every company agent must be reachable from the team page"
    );
    assert!(
        visible
            .iter()
            .any(|a| a.name == "velora_finance_controller")
    );
    assert!(
        visible
            .iter()
            .any(|a| a.name == "maintenance_coordinator" && a.status == "paused")
    );
}

#[test]
fn company_team_searches_business_responsibilities() {
    let mut a = agent("velora_finance_controller", "active");
    a.title = Some("Finance Controller".into());
    a.briefing = Some("Review invoices and monthly financial reports.".into());
    assert!(agent_matches_query(&a, "  FINANCE "));
    assert!(agent_matches_query(&a, "invoices"));
    assert!(!agent_matches_query(&a, "maintenance"));
}

#[test]
fn company_skill_assignments_survive_an_empty_catalog() {
    let mut a = agent("velora_chief_of_staff", "active");
    a.skill_refs = vec!["company-operations".into(), "weekly-review".into()];
    let catalog = CompanySkillsProjection {
        schema: "test".into(),
        company_id: "company".into(),
        skills: vec![],
    };
    assert_eq!(
        assigned_skills_outside_catalog(&a, Some(&catalog)),
        a.skill_refs,
        "Assigned skills must remain visible even if the imported catalog is empty"
    );
    assert_eq!(assigned_skills_outside_catalog(&a, None), a.skill_refs);
}

#[test]
fn company_task_status_does_not_relabel_cancelled_or_unknown_work_as_queued() {
    assert_eq!(user_facing_state("cancelled"), "Cancelled");
    assert_eq!(user_facing_state("paused"), "Paused");
    assert_eq!(user_facing_state("requires_human"), "Needs your review");
    assert_eq!(user_facing_state("future_state"), "Status unavailable");
}

#[test]
fn workspace_explorer_keeps_directories_first_and_searches_full_paths() {
    let entries = vec![
        WorkspaceEntry {
            name: "main.rs".into(),
            path: "src/main.rs".into(),
            kind: "file".into(),
            size_bytes: Some(42),
            modified_at: None,
        },
        WorkspaceEntry {
            name: "docs".into(),
            path: "src/docs".into(),
            kind: "dir".into(),
            size_bytes: None,
            modified_at: None,
        },
        WorkspaceEntry {
            name: "guide.md".into(),
            path: "docs/operator/guide.md".into(),
            kind: "file".into(),
            size_bytes: Some(100),
            modified_at: None,
        },
    ];
    let all = filter_workspace_entries(&entries, "");
    assert_eq!(all[0].name, "docs");
    let operator = filter_workspace_entries(&entries, "operator");
    assert_eq!(operator.len(), 1);
    assert_eq!(operator[0].name, "guide.md");
}

#[test]
fn workspace_navigation_never_synthesizes_an_absolute_remote_path() {
    assert_eq!(workspace_parent("src/company"), Some("src".into()));
    assert_eq!(workspace_parent("src"), Some(String::new()));
    assert_eq!(workspace_parent(""), None);
    assert_eq!(
        workspace_breadcrumbs("src/company"),
        vec![
            ("Workspace".into(), String::new()),
            ("src".into(), "src".into()),
            ("company".into(), "src/company".into()),
        ]
    );
}
