//! Reviewable conversational agent design. These drafts confer no authority.
use crate::AgentAdaptMessage;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentBlueprint {
    pub name: String,
    pub title: String,
    pub instructions: String,
    pub outcomes: Vec<String>,
    pub boundaries: Vec<String>,
    pub skill_refs: Vec<String>,
    pub new_skills: Vec<BuilderSkillDraft>,
    pub account_needs: Vec<BuilderAccountNeed>,
    pub budget_monthly_cents: Option<i64>,
    pub reports_to: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuilderSkillDraft {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuilderAccountNeed {
    pub service: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuilderSkill {
    pub slug: String,
    pub name: String,
    pub description: String,
    /// company or library. Never a filesystem path.
    pub source: String,
    pub content_sha256: String,
    pub readiness: String,
    /// Full reviewed material is lazy; present for selected skills only.
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuilderConnection {
    pub service: String,
    pub label: String,
    pub connected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuilderExample {
    pub sample: String,
    pub output: String,
    pub draft_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentBuilderSession {
    pub schema: String,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub revision: u64,
    pub base_updated_at: Option<String>,
    pub messages: Vec<AgentAdaptMessage>,
    pub draft: Option<AgentBlueprint>,
    pub questions: Vec<String>,
    pub example: Option<BuilderExample>,
    pub unsent: String,
    pub applied_agent_id: Option<String>,
    pub notice: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentBuilderContext {
    pub company_id: String,
    pub session: AgentBuilderSession,
    pub skills: Vec<BuilderSkill>,
    pub connections: Vec<BuilderConnection>,
    pub library_notice: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadAgentBuilderParams {
    pub agent_id: Option<String>,
    #[serde(default)]
    pub start_fresh: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentBuilderEditParams {
    pub agent_id: Option<String>,
    pub session_id: String,
    pub revision: u64,
    pub draft: Option<AgentBlueprint>,
    pub unsent: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentBuilderTurnParams {
    pub edit: AgentBuilderEditParams,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewAgentBuilderParams {
    pub edit: AgentBuilderEditParams,
    pub sample: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApplyAgentBuilderParams {
    pub edit: AgentBuilderEditParams,
    pub activate: bool,
}
