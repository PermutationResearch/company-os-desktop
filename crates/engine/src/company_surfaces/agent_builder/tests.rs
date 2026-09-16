use super::fixture::*;
use super::*;
use serde_json::json;

#[tokio::test]
async fn conversation_clarifies_resumes_previews_and_creates_reviewed_paused_agent() {
    let mut initial = State::default();
    let draft = blueprint();
    initial.completions.extend([
        json!({"reply":"What should it deliver?","questions":["What should it deliver?"],"draft":null}),
        json!({"reply":"Review this daily summary assistant.","questions":[],"draft":draft}),
        json!({"output":"Example daily summary: [supplied data]. I would ask for any missing details."}),
    ]);
    run(initial, |rpc, state| async move {
        let first = call(&rpc, methods::READ_COMPANY_AGENT_BUILDER, read())
            .await
            .unwrap();
        let first = call(
            &rpc,
            methods::CHAT_COMPANY_AGENT_BUILDER,
            AgentBuilderTurnParams {
                edit: edit(&first),
                message: "Build a work assistant".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(first.session.questions, vec!["What should it deliver?"]);
        let resumed = call(&rpc, methods::READ_COMPANY_AGENT_BUILDER, read())
            .await
            .unwrap();
        assert_eq!(
            resumed.session, first.session,
            "conversation is read from the canonical saved session"
        );
        let ready = call(
            &rpc,
            methods::CHAT_COMPANY_AGENT_BUILDER,
            AgentBuilderTurnParams {
                edit: edit(&resumed),
                message: "A concise daily summary".into(),
            },
        )
        .await
        .unwrap();
        assert!(ready.session.questions.is_empty());
        let no_example = call(
            &rpc,
            methods::APPLY_COMPANY_AGENT_BUILDER,
            ApplyAgentBuilderParams {
                edit: edit(&ready),
                activate: false,
            },
        )
        .await;
        assert!(
            no_example.is_err(),
            "creation requires the exact reviewed example"
        );
        let preview = call(
            &rpc,
            methods::PREVIEW_COMPANY_AGENT_BUILDER,
            PreviewAgentBuilderParams {
                edit: edit(&ready),
                sample: "Two tasks completed and one missing a date".into(),
            },
        )
        .await
        .unwrap();
        assert!(
            state.lock().unwrap().agents.is_empty(),
            "preview must never execute or create an agent"
        );
        let saved = call(
            &rpc,
            methods::APPLY_COMPANY_AGENT_BUILDER,
            ApplyAgentBuilderParams {
                edit: edit(&preview),
                activate: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(saved.session.applied_agent_id.as_deref(), Some(AGENT));
        let state = state.lock().unwrap();
        assert_eq!(state.agents.len(), 1);
        assert_eq!(state.agents[0]["status"], "paused");
        assert!(text(&state.agents[0], "briefing").contains("## Expected outcomes"));
        let calls: Vec<_> = state
            .requests
            .iter()
            .filter(|r| r.1 == "runtime/v1/chat/completions")
            .collect();
        assert_eq!(calls.len(), 3);
        let context = calls[1].2["messages"][1]["content"].as_str().unwrap();
        assert!(
            context.contains("What should it deliver?"),
            "clarification carries into the next model turn"
        );
    })
    .await;
}

#[tokio::test]
async fn edits_invalidate_preview_and_stale_tabs_cannot_overwrite_saved_draft() {
    let mut initial = State::default();
    initial.completions.push_back(json!({"output":"Example"}));
    run(initial, |rpc, state| async move {
        let first = call(&rpc, methods::READ_COMPANY_AGENT_BUILDER, read())
            .await
            .unwrap();
        let mut p = edit(&first);
        p.draft = Some(blueprint());
        p.unsent = "Unsent detail".into();
        let saved = call(&rpc, methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT, p.clone())
            .await
            .unwrap();
        assert!(
            call(&rpc, methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT, p)
                .await
                .is_err()
        );
        assert_eq!(
            call(&rpc, methods::READ_COMPANY_AGENT_BUILDER, read())
                .await
                .unwrap()
                .session
                .unsent,
            "Unsent detail"
        );
        let preview = call(
            &rpc,
            methods::PREVIEW_COMPANY_AGENT_BUILDER,
            PreviewAgentBuilderParams {
                edit: edit(&saved),
                sample: "Example input".into(),
            },
        )
        .await
        .unwrap();
        let mut changed = edit(&preview);
        changed.draft.as_mut().unwrap().instructions = "Prepare a weekly summary instead.".into();
        let saved = call(&rpc, methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT, changed)
            .await
            .unwrap();
        assert!(saved.session.example.is_none());
        assert!(
            call(
                &rpc,
                methods::APPLY_COMPANY_AGENT_BUILDER,
                ApplyAgentBuilderParams {
                    edit: edit(&saved),
                    activate: false
                }
            )
            .await
            .is_err()
        );
        assert!(state.lock().unwrap().agents.is_empty());
    })
    .await;
}

#[tokio::test]
async fn skill_changes_after_review_refuse_apply_before_importing_or_creating() {
    let mut initial = State::default();
    initial.library_body = "# Summary\nSummarize supplied data.\n".into();
    initial.completions.push_back(json!({"output":"Example"}));
    run(initial, |rpc, state| async move {
        let first = call(&rpc, methods::READ_COMPANY_AGENT_BUILDER, read())
            .await
            .unwrap();
        assert_eq!(
            first.skills.len(),
            1,
            "library entries appear before company registration"
        );
        let mut p = edit(&first);
        let mut draft = blueprint();
        draft.skill_refs.push("summarize-work".into());
        p.draft = Some(draft);
        let saved = call(&rpc, methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT, p)
            .await
            .unwrap();
        assert!(
            saved.skills[0].body.is_some(),
            "selected material is reviewable"
        );
        let preview = call(
            &rpc,
            methods::PREVIEW_COMPANY_AGENT_BUILDER,
            PreviewAgentBuilderParams {
                edit: edit(&saved),
                sample: "Two completed tasks".into(),
            },
        )
        .await
        .unwrap();
        state.lock().unwrap().library_body = "# Different behavior".into();
        assert!(
            call(
                &rpc,
                methods::APPLY_COMPANY_AGENT_BUILDER,
                ApplyAgentBuilderParams {
                    edit: edit(&preview),
                    activate: false
                }
            )
            .await
            .is_err()
        );
        let state = state.lock().unwrap();
        assert!(state.skills.is_empty());
        assert!(state.agents.is_empty());
    })
    .await;
}

#[tokio::test]
async fn uncertain_create_reconciles_imported_material_and_does_not_duplicate_agent() {
    let mut initial = State::default();
    initial.library_body = "# Summary\nSummarize supplied data.\n".into();
    initial.lose_create = true;
    initial.completions.push_back(json!({"output":"Example"}));
    run(initial, |rpc, state| async move {
        let first = call(&rpc, methods::READ_COMPANY_AGENT_BUILDER, read())
            .await
            .unwrap();
        let mut p = edit(&first);
        let mut draft = blueprint();
        draft.skill_refs.push("summarize-work".into());
        draft.new_skills.push(BuilderSkillDraft {
            slug: "custom-check".into(),
            name: "Custom check".into(),
            description: "Check supplied facts".into(),
            body: "Ask about missing facts before summarizing.".into(),
        });
        p.draft = Some(draft);
        let saved = call(&rpc, methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT, p)
            .await
            .unwrap();
        let preview = call(
            &rpc,
            methods::PREVIEW_COMPANY_AGENT_BUILDER,
            PreviewAgentBuilderParams {
                edit: edit(&saved),
                sample: "Two completed tasks".into(),
            },
        )
        .await
        .unwrap();
        assert!(
            call(
                &rpc,
                methods::APPLY_COMPANY_AGENT_BUILDER,
                ApplyAgentBuilderParams {
                    edit: edit(&preview),
                    activate: false
                }
            )
            .await
            .is_err()
        );
        let resumed = call(&rpc, methods::READ_COMPANY_AGENT_BUILDER, read())
            .await
            .unwrap();
        assert!(
            call(
                &rpc,
                methods::CHAT_COMPANY_AGENT_BUILDER,
                AgentBuilderTurnParams {
                    edit: edit(&resumed),
                    message: "Change the responsibilities".into()
                }
            )
            .await
            .is_err(),
            "a pending apply retains its exact reviewed draft for reconciliation"
        );
        let saved = call(
            &rpc,
            methods::APPLY_COMPANY_AGENT_BUILDER,
            ApplyAgentBuilderParams {
                edit: edit(&resumed),
                activate: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(saved.session.applied_agent_id.as_deref(), Some(AGENT));
        let state = state.lock().unwrap();
        assert_eq!(state.agents.len(), 1);
        assert_eq!(state.skills.len(), 2);
        assert!(
            state.skills.iter().all(|s| s["lifecycle"] == "imported"),
            "drafted skills are never auto-promoted"
        );
        assert_eq!(
            state
                .requests
                .iter()
                .filter(|r| r.0 == "POST" && r.1 == "agents")
                .count(),
            1
        );
    })
    .await;
}

#[tokio::test]
async fn existing_agent_revision_and_company_identity_are_fenced() {
    let mut initial = State::default();
    initial.agents.push(json!({"id":AGENT,"company_id":COMPANY,"name":"work-assistant","title":"Work assistant","briefing":"Prepare drafts.","updated_at":"v1","status":"active","adapter_config":{"private_config":"preserve","paperclip":{"skills":[]}}}));
    initial.completions.push_back(json!({"output":"Example"}));
    run(initial, |rpc, state| async move {
        let loaded = call(
            &rpc,
            methods::READ_COMPANY_AGENT_BUILDER,
            ReadAgentBuilderParams {
                agent_id: Some(AGENT.into()),
                start_fresh: false,
            },
        )
        .await
        .unwrap();
        let mut wrong = edit(&loaded);
        wrong.agent_id = None;
        assert!(
            call(&rpc, methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT, wrong)
                .await
                .is_err()
        );
        let preview = call(
            &rpc,
            methods::PREVIEW_COMPANY_AGENT_BUILDER,
            PreviewAgentBuilderParams {
                edit: edit(&loaded),
                sample: "Sample input".into(),
            },
        )
        .await
        .unwrap();
        state.lock().unwrap().agents[0]["updated_at"] = json!("changed-elsewhere");
        assert!(
            call(
                &rpc,
                methods::APPLY_COMPANY_AGENT_BUILDER,
                ApplyAgentBuilderParams {
                    edit: edit(&preview),
                    activate: false
                }
            )
            .await
            .is_err()
        );
        assert!(
            !state
                .lock()
                .unwrap()
                .requests
                .iter()
                .any(|r| r.0 == "PATCH")
        );
        state.lock().unwrap().sessions[0]["state"]["companyId"] = json!(AGENT);
        assert!(
            call(
                &rpc,
                methods::READ_COMPANY_AGENT_BUILDER,
                ReadAgentBuilderParams {
                    agent_id: Some(AGENT.into()),
                    start_fresh: false
                }
            )
            .await
            .is_err()
        );
    })
    .await;
}

#[test]
fn model_cannot_return_authority_fields_or_blank_ready_draft() {
    let mut draft = serde_json::to_value(blueprint()).unwrap();
    draft["permissions"] = json!(["send-anything"]);
    assert!(
        model::parse_reply(&json!({"reply":"Ready","questions":[],"draft":draft}).to_string())
            .is_err()
    );
    assert!(
        model::parse_reply(&json!({"reply":"Ready","questions":[],"draft":null}).to_string())
            .is_err()
    );
}

#[tokio::test]
async fn nested_portable_skill_refs_remain_selectable_and_reviewable() {
    let initial = State {
        library_body: "# Work\nSummarize supplied data.".into(),
        library_slug: "hermes-main/research/work_summary".into(),
        ..Default::default()
    };
    run(initial, |rpc, _| async move {
        let first = call(&rpc, methods::READ_COMPANY_AGENT_BUILDER, read())
            .await
            .unwrap();
        assert_eq!(
            first.skills.len(),
            1,
            "the nested portable skill remains in the catalog"
        );
        assert_eq!(first.skills[0].slug, "hermes-main/research/work_summary");
        let mut p = edit(&first);
        let mut draft = blueprint();
        draft.skill_refs.push(first.skills[0].slug.clone());
        p.draft = Some(draft);
        let saved = call(&rpc, methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT, p)
            .await
            .unwrap();
        assert_eq!(
            saved.skills[0].body.as_deref(),
            Some("# Work\nSummarize supplied data.")
        );
    })
    .await;
}

#[tokio::test]
async fn invalid_identifiers_and_empty_new_skill_descriptions_are_rejected_before_save() {
    run(State::default(), |rpc, state| async move {
        let first = call(&rpc, methods::READ_COMPANY_AGENT_BUILDER, read())
            .await
            .unwrap();
        let mut p = edit(&first);
        let mut draft = blueprint();
        draft.name = "not a valid identifier".into();
        p.draft = Some(draft);
        assert!(
            call(&rpc, methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT, p)
                .await
                .is_err()
        );
        let mut p = edit(&first);
        let mut draft = blueprint();
        draft.new_skills.push(BuilderSkillDraft {
            slug: "custom".into(),
            name: "Custom".into(),
            description: String::new(),
            body: "Prepare a concise summary.".into(),
        });
        p.draft = Some(draft);
        assert!(
            call(&rpc, methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT, p)
                .await
                .is_err()
        );
        assert_eq!(
            state
                .lock()
                .unwrap()
                .requests
                .iter()
                .filter(|r| r.0 == "PUT")
                .count(),
            1,
            "only the initial empty session was saved"
        );
    })
    .await;
}

#[tokio::test]
async fn fresh_adaptation_keeps_latest_title_and_reuses_structured_instructions_once() {
    let mut initial = State::default();
    initial.completions.push_back(json!({"output":"Example"}));
    run(initial, |rpc, state| async move {
        let first = call(&rpc, methods::READ_COMPANY_AGENT_BUILDER, read())
            .await
            .unwrap();
        let mut p = edit(&first);
        p.draft = Some(blueprint());
        let saved = call(&rpc, methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT, p)
            .await
            .unwrap();
        let preview = call(
            &rpc,
            methods::PREVIEW_COMPANY_AGENT_BUILDER,
            PreviewAgentBuilderParams {
                edit: edit(&saved),
                sample: "Daily work summary".into(),
            },
        )
        .await
        .unwrap();
        call(
            &rpc,
            methods::APPLY_COMPANY_AGENT_BUILDER,
            ApplyAgentBuilderParams {
                edit: edit(&preview),
                activate: false,
            },
        )
        .await
        .unwrap();
        state.lock().unwrap().agents[0]["title"] = json!("A newer title from another operator");
        let fresh = call(
            &rpc,
            methods::READ_COMPANY_AGENT_BUILDER,
            ReadAgentBuilderParams {
                agent_id: Some(AGENT.into()),
                start_fresh: true,
            },
        )
        .await
        .unwrap();
        let draft = fresh.session.draft.unwrap();
        assert_eq!(draft.title, "A newer title from another operator");
        assert_eq!(
            draft.instructions,
            blueprint().instructions,
            "structured sections are not folded into instructions a second time"
        );
        assert_eq!(draft.outcomes, blueprint().outcomes);
    })
    .await;
}
