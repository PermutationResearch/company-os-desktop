use super::*;

pub(super) struct Catalog {
    pub skills: Vec<BuilderSkill>,
    pub connections: Vec<BuilderConnection>,
    pub notice: Option<String>,
}

pub(super) async fn catalog(client: &CompanySurfacesClient) -> Result<Catalog, String> {
    let company = get(client, "company-skills").await?;
    let mut skills = Vec::new();
    for row in company
        .get("skills")
        .and_then(Value::as_array)
        .ok_or("The company skill catalog could not be read.")?
    {
        if text(row, "company_id") != client.config.company_id {
            continue;
        }
        let body = text(row, "body");
        let lifecycle = text(row, "lifecycle");
        let disabled = row.pointer("/metadata/enabled").and_then(Value::as_bool) == Some(false)
            || row.pointer("/metadata/trust_state").and_then(Value::as_str) == Some("quarantined")
            || matches!(lifecycle.as_str(), "retired" | "candidate");
        skills.push(BuilderSkill {
            slug: text(row, "slug"),
            name: sanitize_public_text(&text(row, "name")),
            description: sanitize_public_text(&text(row, "description")),
            source: "company".into(),
            content_sha256: hash(&body),
            readiness: if disabled {
                "disabled".into()
            } else {
                lifecycle
            },
            body: None,
        });
    }
    let mut notice = None;
    match get(client, "skills/library").await {
        Ok(library) if text(&library, "company_id") == client.config.company_id => {
            if text(&library, "agent_builder_contract") != "hsm.agent_builder.v1" {
                return Err("Update the Company OS API to use saved agent drafts and safe create/update controls.".into());
            }
            if let Some(rows) = library.get("skills").and_then(Value::as_array) {
                for row in rows.iter().take(1_000) {
                    let id = text(row, "slug");
                    if skills.iter().any(|s| s.slug == id) || !validation::skill_ref(&id) {
                        continue;
                    }
                    skills.push(BuilderSkill {
                        slug: id,
                        name: sanitize_public_text(&text(row, "name")),
                        description: {
                            let description = sanitize_public_text(&text(row, "description"));
                            if description.trim().is_empty() {
                                "Imported AgentSkill".into()
                            } else {
                                description
                            }
                        },
                        source: "library".into(),
                        content_sha256: text(row, "content_sha256"),
                        readiness: "library".into(),
                        body: None,
                    });
                }
            }
        }
        _ => return Err(
            "The agent builder API is unavailable. Start the updated Company OS API and reconnect."
                .into(),
        ),
    }
    skills.sort_by_key(|s| s.name.to_lowercase());
    let connections = match client.connectors().await {
        Ok(value) => value
            .connectors
            .into_iter()
            .map(|c| BuilderConnection {
                service: c.key,
                label: c.label,
                connected: c.linked_accounts > 0,
            })
            .collect(),
        Err(_) => {
            notice = Some("Account status could not be checked. Open Connections before activating the agent.".into());
            vec![]
        }
    };
    Ok(Catalog {
        skills,
        connections,
        notice,
    })
}

pub(super) async fn material(
    client: &CompanySurfacesClient,
    skill: &BuilderSkill,
) -> Result<BuilderSkill, String> {
    let row = if skill.source == "library" {
        let value = get(
            client,
            &format!(
                "skills/library/entry?slug={}",
                super::super::urlencoding(&skill.slug)
            ),
        )
        .await?;
        if text(&value, "company_id") != client.config.company_id {
            return Err("The skill belongs to a different company.".into());
        }
        value
            .get("skill")
            .cloned()
            .ok_or("The selected skill could not be read.")?
    } else {
        let value = get(client, "company-skills").await?;
        value
            .get("skills")
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter().find(|r| {
                    text(r, "slug") == skill.slug
                        && text(r, "company_id") == client.config.company_id
                })
            })
            .cloned()
            .ok_or("A selected skill is no longer available.")?
    };
    let body = text(&row, "body");
    if hash(&body) != skill.content_sha256 {
        return Err(
            "A selected skill changed. Remove it and add it again to review the latest version."
                .into(),
        );
    }
    if !safe(&body, 64_000) {
        return Err("This skill is too large or contains protected text. Choose another skill or review it through the skill library.".into());
    }
    let mut result = skill.clone();
    result.body = Some(body);
    Ok(result)
}

pub(super) async fn sync_materials(
    client: &CompanySurfacesClient,
    stored: &mut StoredDraft,
    catalog: &Catalog,
) -> Result<(), String> {
    let Some(draft) = &stored.session.draft else {
        stored.materials.clear();
        return Ok(());
    };
    stored
        .materials
        .retain(|s| draft.skill_refs.contains(&s.slug));
    for id in &draft.skill_refs {
        let Some(available) = catalog.skills.iter().find(|s| s.slug == *id) else {
            continue;
        };
        if available.readiness == "disabled" {
            continue;
        }
        if !stored.materials.iter().any(|s| s.slug == *id) {
            stored.materials.push(material(client, available).await?);
        }
    }
    stored.materials.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(())
}

pub(super) fn context(stored: StoredDraft, mut catalog: Catalog) -> AgentBuilderContext {
    if let Some(draft) = &stored.session.draft {
        for id in &draft.skill_refs {
            if !catalog.skills.iter().any(|s| s.slug == *id) {
                catalog.skills.push(BuilderSkill { slug:id.clone(),name:id.clone(),description:"This assigned skill is unavailable. Remove it or restore it in the skill library before applying.".into(),source:"company".into(),content_sha256:String::new(),readiness:"unavailable".into(),body:None });
            }
        }
    }
    for skill in &mut catalog.skills {
        if let Some(reviewed) = stored.materials.iter().find(|s| s.slug == skill.slug) {
            skill.body = reviewed.body.clone();
            // Show the version actually reviewed; apply separately rechecks the current digest.
            skill.content_sha256 = reviewed.content_sha256.clone();
        }
    }
    AgentBuilderContext {
        company_id: stored.company_id,
        session: stored.session,
        skills: catalog.skills,
        connections: catalog.connections,
        library_notice: catalog.notice,
    }
}
