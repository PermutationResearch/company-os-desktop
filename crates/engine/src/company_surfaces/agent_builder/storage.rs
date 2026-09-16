use super::*;

const ACCESS_REFUSED: &str =
    "Company OS rejected this step: check your connection and permissions.";
const CONFLICT_REFUSED: &str = "Company OS rejected this step: the record changed elsewhere or its name conflicts. Reload the saved draft.";
const INVALID_REFUSED: &str = "Company OS rejected this draft. Review its fields and operating limits, then reload before trying again.";

pub(super) fn definite_refusal(message: &str) -> bool {
    matches!(message, ACCESS_REFUSED | CONFLICT_REFUSED | INVALID_REFUSED)
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StoredDraft {
    pub company_id: String,
    pub revision: u64,
    pub session: AgentBuilderSession,
    pub materials: Vec<BuilderSkill>,
    pub applying_digest: Option<String>,
}

pub(super) async fn json(
    client: &CompanySurfacesClient,
    request: reqwest::RequestBuilder,
) -> Result<Value, String> {
    let mut response = client.auth(request).send().await.map_err(|_| "Company OS could not be reached. Your draft is retained; reload before retrying an uncertain save.".to_owned())?;
    if !response.status().is_success() {
        return Err(match response.status().as_u16() {
            401 | 403 => ACCESS_REFUSED,
            409 => CONFLICT_REFUSED,
            400 | 422 => INVALID_REFUSED,
            404 => "This record or builder API is unavailable. Refresh the company connection.",
            _ => "Company OS could not complete this step. Your draft is retained; reload before retrying.",
        }.into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        "The Company OS response was interrupted. Reload before retrying.".to_owned()
    })? {
        if bytes.len() + chunk.len() > 4_194_304 {
            return Err("The company response is too large for the agent builder.".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| "Company OS returned an unreadable builder response.".into())
}

pub(super) async fn get(client: &CompanySurfacesClient, route: &str) -> Result<Value, String> {
    json(client, client.http.get(client.url(route))).await
}

pub(super) fn key(id: &str) -> String {
    format!("zeron-agent-builder-{id}")
}

pub(super) async fn sessions(client: &CompanySurfacesClient) -> Result<Vec<StoredDraft>, String> {
    let value = get(client, "thread-sessions").await?;
    let mut result = Vec::new();
    for row in value
        .get("sessions")
        .and_then(Value::as_array)
        .ok_or("The saved builder conversations could not be read.")?
    {
        if !text(row, "session_key").starts_with("zeron-agent-builder-") {
            continue;
        }
        if text(row, "company_id") != client.config.company_id {
            continue;
        }
        let stored: StoredDraft = serde_json::from_value(
            row.get("state").cloned().unwrap_or(Value::Null),
        )
        .map_err(|_| {
            "A saved builder conversation uses an unsupported format. It was preserved.".to_owned()
        })?;
        if stored.company_id != client.config.company_id
            || key(&stored.session.session_id) != text(row, "session_key")
            || stored.revision != stored.session.revision
            || stored.session.schema != SCHEMA
            || records::record_uuid(&stored.session.session_id).is_err()
            || stored.session.messages.len() > 80
            || !safe(&stored.session.unsent, 4_000)
            || stored.session.messages.iter().any(|m| {
                !matches!(m.role.as_str(), "user" | "assistant") || !safe(&m.content, 4_000)
            })
        {
            return Err(
                "A saved builder conversation could not be verified. It was preserved.".into(),
            );
        }
        if let Some(draft) = &stored.session.draft {
            validate_draft(draft)?;
        }
        result.push(stored);
    }
    Ok(result)
}

pub(super) async fn persist(
    client: &CompanySurfacesClient,
    stored: &mut StoredDraft,
) -> Result<(), String> {
    let expected = stored.revision;
    let mut next = stored.clone();
    next.revision += 1;
    next.session.revision = next.revision;
    let value = json(client, client.http.put(client.url("thread-sessions")).json(&serde_json::json!({
        "session_key": key(&next.session.session_id),
        "title": next.session.draft.as_ref().map(|d| d.title.as_str()).unwrap_or("New agent"),
        "state": next, "participants": [], "is_active": next.session.applied_agent_id.is_none(),
        "expected_state_revision": expected,
    }))).await?;
    let saved: StoredDraft = serde_json::from_value(
        value
            .pointer("/session/state")
            .cloned()
            .unwrap_or(Value::Null),
    )
    .map_err(|_| "The draft save could not be confirmed. Reload before continuing.".to_owned())?;
    if saved.company_id != next.company_id
        || saved.session != next.session
        || saved.revision != next.revision
    {
        return Err("The draft save could not be confirmed. Reload before continuing.".into());
    }
    *stored = next;
    Ok(())
}
