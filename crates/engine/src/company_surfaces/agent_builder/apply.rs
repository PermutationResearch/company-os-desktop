use super::*;

pub(super) async fn agents(client: &CompanySurfacesClient) -> Result<Vec<Value>, String> {
    let value = get(client, "agents?limit=500&offset=0").await?;
    Ok(value
        .get("agents")
        .and_then(Value::as_array)
        .ok_or("The company roster could not be read.")?
        .clone())
}

pub(super) fn matches_agent(row: &Value, draft: &AgentBlueprint, active: bool) -> bool {
    let mut refs = draft.skill_refs.clone();
    refs.extend(draft.new_skills.iter().map(|s| s.slug.clone()));
    refs.sort();
    let mut saved: Vec<_> = row
        .pointer("/adapter_config/paperclip/skills")
        .and_then(Value::as_array)
        .map(|v| {
            v.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    saved.sort();
    text(row, "title") == draft.title
        && text(row, "briefing") == briefing(draft)
        && refs == saved
        && text(row, "status") == if active { "active" } else { "paused" }
        && row.get("budget_monthly_cents").and_then(Value::as_i64) == draft.budget_monthly_cents
        && row.get("reports_to").and_then(Value::as_str) == draft.reports_to.as_deref()
}

pub(super) async fn apply(
    client: &CompanySurfacesClient,
    stored: &mut StoredDraft,
    catalog: &Catalog,
    active: bool,
) -> Result<(), String> {
    let draft = stored
        .session
        .draft
        .clone()
        .ok_or("Describe the agent and review a draft first.")?;
    validate_draft(&draft)?;
    if !stored.session.questions.is_empty() {
        return Err("Answer the designer's clarification before creating the agent.".into());
    }
    let review_digest = digest(&draft, &stored.materials);
    if stored
        .session
        .example
        .as_ref()
        .is_none_or(|e| e.draft_digest != review_digest)
    {
        return Err("Preview an example of this exact draft before applying it.".into());
    }
    if stored
        .applying_digest
        .as_ref()
        .is_some_and(|v| v != &format!("{review_digest}:{active}"))
    {
        return Err(
            "A previous apply may have completed. Reload it before changing this draft.".into(),
        );
    }
    if active
        && draft.account_needs.iter().any(|n| {
            !catalog
                .connections
                .iter()
                .any(|c| c.connected && c.service.eq_ignore_ascii_case(&n.service))
        })
    {
        return Err("Connect the required accounts first, or save this agent paused.".into());
    }
    if draft
        .skill_refs
        .iter()
        .any(|id| !stored.materials.iter().any(|s| s.slug == *id))
    {
        return Err("A selected skill is unavailable or disabled. Remove it or review its lifecycle before applying.".into());
    }
    for reviewed in &stored.materials {
        let current = catalog
            .skills
            .iter()
            .find(|s| s.slug == reviewed.slug)
            .ok_or("A reviewed skill was removed. Refresh the draft.")?;
        let reconciled_import = if stored.applying_digest.is_some()
            && reviewed.source == "library"
            && current.source == "company"
        {
            let current_material = catalog::material(client, current).await?;
            current_material.body.as_deref().map(str::trim)
                == reviewed.body.as_deref().map(str::trim)
        } else {
            false
        };
        if (current.content_sha256 != reviewed.content_sha256 && !reconciled_import)
            || current.readiness == "disabled"
        {
            return Err(
                "A selected skill changed after review. Remove and re-add it, then preview again."
                    .into(),
            );
        }
        if hash(
            reviewed
                .body
                .as_deref()
                .ok_or("Review each selected skill before applying.")?,
        ) != reviewed.content_sha256
        {
            return Err("The reviewed skill content could not be verified.".into());
        }
    }
    let roster = agents(client).await?;
    let existing = if let Some(id) = &stored.session.agent_id {
        Some(
            roster
                .iter()
                .find(|r| text(r, "id") == *id && text(r, "company_id") == client.config.company_id)
                .ok_or("This agent is no longer in the company.")?,
        )
    } else {
        roster.iter().find(|r| {
            r.pointer("/adapter_config/zeron_builder_session_id")
                .and_then(Value::as_str)
                == Some(stored.session.session_id.as_str())
                && text(r, "company_id") == client.config.company_id
        })
    };
    // An uncertain previous request can be acknowledged, but never blindly replayed.
    if let Some(row) = existing {
        if stored.applying_digest.is_some() && matches_agent(row, &draft, active) {
            stored.session.applied_agent_id = Some(text(row, "id"));
            stored.session.notice =
                Some("The reviewed agent was already saved. No duplicate was created.".into());
            return persist(client, stored).await;
        }
        if stored.session.agent_id.is_none() {
            return Err("This conversation already created an agent that has since changed. Open its profile to continue.".into());
        }
        if Some(text(row, "updated_at")).as_ref() != stored.session.base_updated_at.as_ref() {
            return Err("This agent changed after you opened the builder. Start from its latest profile before applying.".into());
        }
        if text(row, "name") != draft.name {
            return Err("An existing agent's identifier cannot be changed in the builder.".into());
        }
    } else if roster.iter().any(|r| text(r, "name") == draft.name) {
        return Err(
            "An agent already uses this name. Choose a different identifier in the draft.".into(),
        );
    }
    // Catch definite naming/content conflicts while the draft is still editable.
    let registered = get(client, "company-skills").await?;
    for skill in &draft.new_skills {
        if let Some(row) = registered
            .get("skills")
            .and_then(Value::as_array)
            .and_then(|rows| rows.iter().find(|r| text(r, "slug") == skill.slug))
        {
            verify_import(row, skill)?;
        }
    }
    stored.applying_digest = Some(format!("{review_digest}:{active}"));
    persist(client, stored).await?;
    let mut imports: Vec<BuilderSkillDraft> = stored
        .materials
        .iter()
        .filter(|s| s.source == "library")
        .map(|s| BuilderSkillDraft {
            slug: s.slug.clone(),
            name: s.name.clone(),
            description: s.description.clone(),
            body: s.body.clone().unwrap_or_default(),
        })
        .collect();
    imports.extend(draft.new_skills.clone());
    for skill in &imports {
        import(client, skill, &stored.session.session_id).await?;
    }
    let mut refs = draft.skill_refs.clone();
    refs.extend(draft.new_skills.iter().map(|s| s.slug.clone()));
    let mut body = serde_json::json!({"title":draft.title,"briefing":briefing(&draft),"skill_refs":refs,
        "budget_monthly_cents":draft.budget_monthly_cents,"reports_to":draft.reports_to,"status":if active {"active"} else {"paused"}});
    let request = if let Some(id) = &stored.session.agent_id {
        body["expected_updated_at"] = serde_json::json!(stored.session.base_updated_at);
        client
            .http
            .patch(client.url(&format!("agents/{id}")))
            .json(&body)
    } else {
        body["name"] = serde_json::json!(draft.name);
        body["role"] = serde_json::json!("worker");
        body["adapter_config"] =
            serde_json::json!({"zeron_builder_session_id":stored.session.session_id});
        client.http.post(client.url("agents")).json(&body)
    };
    let response = storage::json(client, request).await?;
    let row = response
        .get("agent")
        .ok_or("The agent save could not be confirmed. Reload to reconcile the result.")?;
    if text(row, "company_id") != client.config.company_id
        || !matches_agent(row, &draft, active)
        || records::record_uuid(&text(row, "id")).is_err()
    {
        return Err(
            "The saved agent differs from the reviewed draft. Reload before taking another action."
                .into(),
        );
    }
    stored.session.applied_agent_id = Some(text(row, "id"));
    stored.session.notice=Some(if active {"Agent saved and activated. Imported skills remain unvalidated templates; account and tool controls still apply."} else {"Agent saved paused. You can review its setup and activate it from its profile. Imported skills remain unvalidated templates."}.into());
    persist(client, stored).await
}

async fn import(
    client: &CompanySurfacesClient,
    skill: &BuilderSkillDraft,
    session: &str,
) -> Result<(), String> {
    let before = get(client, "company-skills").await?;
    let existing = before
        .get("skills")
        .and_then(Value::as_array)
        .and_then(|rows| rows.iter().find(|r| text(r, "slug") == skill.slug));
    if let Some(row) = existing {
        return verify_import(row, skill);
    }
    storage::json(client,client.http.post(client.url("skills/agentskills/import")).json(&serde_json::json!({
        "dry_run":false,"overwrite":false,"skills":[{"slug":skill.slug,"name":skill.name,"description":skill.description,"body":skill.body,
            "provenance":{"source":"operator_reviewed_agent_builder","pack":session}}]
    }))).await?;
    // Import's count also includes conflicts; confirm exact reviewed material ourselves.
    let after = get(client, "company-skills").await?;
    let row = after
        .get("skills")
        .and_then(Value::as_array)
        .and_then(|rows| rows.iter().find(|r| text(r, "slug") == skill.slug))
        .ok_or("A skill import was not confirmed. Reload before retrying.")?;
    verify_import(row, skill)
}

fn verify_import(row: &Value, skill: &BuilderSkillDraft) -> Result<(), String> {
    if text(row, "body").trim() != skill.body.trim()
        || text(row, "name").trim() != skill.name.trim()
        || text(row, "description").trim() != skill.description.trim()
        || matches!(text(row, "lifecycle").as_str(), "candidate" | "retired")
        || row.pointer("/metadata/enabled").and_then(Value::as_bool) == Some(false)
        || row.pointer("/metadata/trust_state").and_then(Value::as_str) == Some("quarantined")
    {
        return Err("A skill with that name already contains different or disabled material. Rename the new skill and review it again.".into());
    }
    Ok(())
}
