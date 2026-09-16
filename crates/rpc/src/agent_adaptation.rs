//! A conversation can propose instructions, but cannot grant authority or save them.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentConfigurationDraft {
    pub title: String,
    pub briefing: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentAdaptMessage {
    pub role: String,
    pub content: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProposeCompanyAgentChangeParams {
    pub agent_id: String,
    pub request: String,
    #[serde(default)]
    pub history: Vec<AgentAdaptMessage>,
    pub base_title: Option<String>,
    pub base_briefing: Option<String>,
    #[serde(default)]
    pub draft: Option<AgentConfigurationDraft>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompanyAgentChangeProposal {
    pub agent_id: String,
    pub company_id: String,
    pub reply: String,
    pub draft: Option<AgentConfigurationDraft>,
}
