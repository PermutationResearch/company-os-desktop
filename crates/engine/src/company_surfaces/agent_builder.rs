//! Saved conversations propose exact drafts; explicit review uses canonical APIs.
use super::{CompanySurfacesClient, records, sanitize_public_text};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zeron_rpc::*;

mod apply;
mod catalog;
#[cfg(test)]
mod fixture;
mod model;
mod storage;
#[cfg(test)]
mod tests;
mod validation;
use catalog::{Catalog, catalog, context, sync_materials};
use storage::{StoredDraft, get, persist};
use validation::{briefing, digest, hash, safe, text, validate_draft};

const SCHEMA: &str = "company.agent_builder_draft.v1";

#[derive(Default)]
pub(super) struct AgentBuilder {
    gate: tokio::sync::Mutex<()>,
}

impl AgentBuilder {
    pub(super) async fn handle(
        &self,
        client: &CompanySurfacesClient,
        method: &str,
        params: Value,
    ) -> Result<AgentBuilderContext, String> {
        let _guard = self.gate.lock().await;
        records::record_uuid(&client.config.company_id).map_err(str::to_owned)?;
        let catalog = catalog(client).await?;
        if method == methods::READ_COMPANY_AGENT_BUILDER {
            let params: ReadAgentBuilderParams = decode(params)?;
            return self.read(client, params, catalog).await;
        }
        let (edit, action) = match method {
            methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT => {
                (decode::<AgentBuilderEditParams>(params)?, Action::Save)
            }
            methods::CHAT_COMPANY_AGENT_BUILDER => {
                let p: AgentBuilderTurnParams = decode(params)?;
                (p.edit, Action::Chat(p.message))
            }
            methods::PREVIEW_COMPANY_AGENT_BUILDER => {
                let p: PreviewAgentBuilderParams = decode(params)?;
                (p.edit, Action::Preview(p.sample))
            }
            methods::APPLY_COMPANY_AGENT_BUILDER => {
                let p: ApplyAgentBuilderParams = decode(params)?;
                (p.edit, Action::Apply(p.activate))
            }
            _ => return Err("Unknown agent builder operation.".into()),
        };
        let mut stored = self.edit(client, &edit, &catalog).await?;
        if stored.applying_digest.is_some()
            && matches!(action, Action::Chat(_) | Action::Preview(_))
        {
            return Err("A previous apply is awaiting confirmation. Retry that reviewed apply before starting another change.".into());
        }
        match action {
            Action::Save => persist(client, &mut stored).await?,
            Action::Chat(message) => {
                if message.trim().is_empty() || !safe(&message, 4_000) {
                    return Err("Write a message of 1–4,000 characters without credentials.".into());
                }
                if stored.session.messages.len() >= 78 {
                    return Err("This conversation is full. Start a fresh conversation from the reviewed configuration.".into());
                }
                stored.session.messages.push(AgentAdaptMessage {
                    role: "user".into(),
                    content: message,
                });
                stored.session.unsent.clear();
                stored.session.example = None;
                persist(client, &mut stored).await?;
                let reply = model::design(client, &stored, &catalog).await?;
                if let Some(draft) = reply.draft {
                    stored.session.draft = Some(draft);
                }
                stored.session.questions = reply.questions;
                stored.session.messages.push(AgentAdaptMessage {
                    role: "assistant".into(),
                    content: reply.reply,
                });
                sync_materials(client, &mut stored, &catalog).await?;
                persist(client, &mut stored).await?;
            }
            Action::Preview(sample) => {
                if sample.trim().is_empty() || !safe(&sample, 4_000) {
                    return Err("Describe a representative example in 1–4,000 characters.".into());
                }
                if !stored.session.questions.is_empty() {
                    return Err(
                        "Answer the clarification questions before previewing this agent.".into(),
                    );
                }
                let draft = stored
                    .session
                    .draft
                    .as_ref()
                    .ok_or("Describe the agent and review a draft first.")?;
                let draft_digest = digest(draft, &stored.materials);
                let output = model::preview(client, &stored, &sample).await?;
                stored.session.example = Some(BuilderExample {
                    sample,
                    output,
                    draft_digest,
                });
                persist(client, &mut stored).await?;
            }
            Action::Apply(active) => {
                if let Err(error) = apply::apply(client, &mut stored, &catalog, active).await {
                    if storage::definite_refusal(&error) && stored.applying_digest.is_some() {
                        stored.applying_digest = None;
                        // A definite 4xx cannot have saved the agent. Let the person
                        // correct this draft; already imported templates are preserved.
                        let _ = persist(client, &mut stored).await;
                    }
                    return Err(error);
                }
            }
        }
        Ok(context(stored, catalog))
    }

    async fn read(
        &self,
        client: &CompanySurfacesClient,
        params: ReadAgentBuilderParams,
        catalog: Catalog,
    ) -> Result<AgentBuilderContext, String> {
        if let Some(id) = &params.agent_id {
            records::record_uuid(id).map_err(str::to_owned)?;
        }
        let sessions = storage::sessions(client).await?;
        if !params.start_fresh {
            if let Some(stored) = sessions
                .iter()
                .find(|s| s.session.agent_id == params.agent_id)
            {
                return Ok(context(stored.clone(), catalog));
            }
        }
        let mut base_updated_at = None;
        let draft = if let Some(id) = &params.agent_id {
            let roster = apply::agents(client).await?;
            let row = roster
                .iter()
                .find(|r| text(r, "id") == *id && text(r, "company_id") == client.config.company_id)
                .ok_or("This agent is no longer available in the company.")?;
            let updated = text(row, "updated_at");
            if updated.is_empty() {
                return Err("Update the Company OS API to safely edit this agent.".into());
            }
            base_updated_at = Some(updated);
            let previous = sessions
                .iter()
                .filter_map(|s| {
                    s.session.draft.as_ref().filter(|d| {
                        s.session.applied_agent_id.as_ref() == Some(id)
                            && briefing(d) == text(row, "briefing")
                    })
                })
                .next();
            let mut draft = previous.cloned().unwrap_or_else(|| AgentBlueprint {
                name: text(row, "name"),
                title: text(row, "title"),
                instructions: text(row, "briefing"),
                outcomes: vec![],
                boundaries: vec![],
                skill_refs: vec![],
                new_skills: vec![],
                account_needs: vec![],
                budget_monthly_cents: None,
                reports_to: None,
            });
            draft.name = text(row, "name");
            draft.title = text(row, "title");
            draft.skill_refs = row
                .pointer("/adapter_config/paperclip/skills")
                .and_then(Value::as_array)
                .map(|v| {
                    v.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            draft.new_skills.clear();
            draft.budget_monthly_cents = row.get("budget_monthly_cents").and_then(Value::as_i64);
            draft.reports_to = row
                .get("reports_to")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if draft.title.is_empty() {
                draft.title = draft.name.clone();
            }
            if draft.instructions.is_empty() {
                draft.instructions =
                    "Help define this agent's responsibilities and deliverables.".into();
            }
            validate_draft(&draft)?;
            Some(draft)
        } else {
            None
        };
        let mut stored = StoredDraft {
            company_id: client.config.company_id.clone(),
            revision: 0,
            materials: vec![],
            applying_digest: None,
            session: AgentBuilderSession {
                schema: SCHEMA.into(),
                session_id: uuid::Uuid::new_v4().to_string(),
                agent_id: params.agent_id,
                revision: 0,
                base_updated_at,
                messages: vec![],
                draft,
                questions: vec![],
                example: None,
                unsent: String::new(),
                applied_agent_id: None,
                notice: None,
            },
        };
        sync_materials(client, &mut stored, &catalog).await?;
        persist(client, &mut stored).await?;
        Ok(context(stored, catalog))
    }

    async fn edit(
        &self,
        client: &CompanySurfacesClient,
        edit: &AgentBuilderEditParams,
        catalog: &Catalog,
    ) -> Result<StoredDraft, String> {
        records::record_uuid(&edit.session_id).map_err(str::to_owned)?;
        let mut stored = storage::sessions(client)
            .await?
            .into_iter()
            .find(|s| s.session.session_id == edit.session_id)
            .ok_or("This draft is no longer available. Reload the saved conversation.")?;
        if stored.revision != edit.revision || stored.session.agent_id != edit.agent_id {
            return Err(
                "This conversation changed elsewhere. Reload the saved draft before continuing."
                    .into(),
            );
        }
        if stored.session.applied_agent_id.is_some() {
            return Err(
                "This draft was already applied. Start a new conversation to make further changes."
                    .into(),
            );
        }
        if !safe(&edit.unsent, 4_000) {
            return Err(
                "Keep the draft message within 4,000 characters and omit credentials.".into(),
            );
        }
        if let Some(draft) = &edit.draft {
            validate_draft(draft)?;
        }
        if stored.session.draft != edit.draft {
            if stored.applying_digest.is_some() {
                return Err(
                    "An apply is awaiting reconciliation. Reload before editing this draft.".into(),
                );
            }
            stored.session.example = None;
            stored.session.draft = edit.draft.clone();
        }
        stored.session.unsent = edit.unsent.clone();
        stored.session.notice = None;
        sync_materials(client, &mut stored, catalog).await?;
        Ok(stored)
    }
}

enum Action {
    Save,
    Chat(String),
    Preview(String),
    Apply(bool),
}
fn decode<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params)
        .map_err(|_| "The builder request contains unsupported fields.".into())
}
