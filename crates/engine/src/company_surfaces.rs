//! Company OS desktop projections and brokered workspace writes.
//!
//! The native app deliberately has no Company OS database client.  This small
//! adapter owns the bearer/principal headers, calls the company-scoped HTTP
//! routes, and reduces every response to the versioned viewport contracts.
//! UI code therefore cannot accidentally persist a second task board or write
//! directly to a checkout.

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use company_os_viewport::{
    ActivityProjection, COMPANY_AGENTS_SCHEMA, COMPANY_CONNECTORS_SCHEMA, COMPANY_EVIDENCE_SCHEMA,
    COMPANY_HOME_SCHEMA, COMPANY_PULSE_SCHEMA, COMPANY_SKILLS_SCHEMA,
    COMPANY_WORKFLOW_DASHBOARD_SCHEMA, CompanyAgentProjection, CompanyAgentsProjection,
    CompanyConnectorAccountProjection, CompanyConnectorProjection, CompanyConnectorsProjection,
    CompanyHomeProjection, CompanyPulseProjection, CompanySkillProjection, CompanySkillsProjection,
    CompanyWorkflowDashboardProjection, EvidenceFileProjection, FollowUpProjection, GoalProjection,
    TaskSessionProjection, WORKSPACE_EDIT_RECEIPT_SCHEMA, WORKSPACE_FILE_SCHEMA,
    WorkspaceEditReceiptProjection, WorkspaceFileProjection, project_activity, project_follow_up,
    redact_json, sanitize_public_text,
};
use futures::{StreamExt, stream::BoxStream};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use zeron_harness::company_auth::CompanyOsBinding;
use zeron_rpc::{
    COMPANY_FIRST_RUN_SCHEMA, CompanyFirstRunProjection, RpcError, RpcReply, RpcService, methods,
};

mod agent_adaptation;
mod agent_builder;
mod beads;
mod connector_sign_in;
mod desktop_control;
pub(crate) mod live_models;
mod openui;
mod outside_agents;
mod records;
mod recurring_overrides;
mod shared_memory;
mod world;

#[cfg(test)]
mod connector_sign_in_tests;
#[cfg(test)]
mod executor_connect_tests;

const PRINCIPAL_TOKEN_HEADER: &str = "x-hsm-principal-token";
const COMPANY_OS_STARTUP_ISSUE_ENV: &str = "COMPANY_OS_DESKTOP_STARTUP_ISSUE_CODE";
/// How many of the newest group rooms the roster list enriches with members
/// and last activity; each costs two Company OS reads.
const GROUP_SUMMARY_LIMIT: usize = 24;

/// A group room's agent members (roster order of membership, names
/// sanitized) and the time of its newest message, or `null` when the room is
/// silent. Only `company_agent` members that are still on the roster count:
/// the human who created the room is not one of its agents.
fn agent_group_summary(
    members: &Value,
    messages: &Value,
    roster: &[CompanyAgentProjection],
) -> (Vec<Value>, Value) {
    let agents = members
        .get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|member| {
            member.get("principal_kind").and_then(Value::as_str) == Some("company_agent")
        })
        .filter_map(|member| {
            let principal = member.get("principal").and_then(Value::as_str)?;
            let agent = roster.iter().find(|agent| agent.agent_id == principal)?;
            Some(serde_json::json!({
                "agentId": agent.agent_id,
                "agentName": sanitize_public_text(&agent.name),
            }))
        })
        .collect();
    let last_activity_at = messages
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|message| message.get("created_at").and_then(Value::as_str))
        .filter_map(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .max()
        .map(|at| Value::String(at.with_timezone(&chrono::Utc).to_rfc3339()))
        .unwrap_or(Value::Null);
    (agents, last_activity_at)
}

#[derive(Clone)]
pub struct CompanySurfacesConfig {
    pub api_base: String,
    pub company_id: String,
    pub api_bearer_token: Option<String>,
    pub principal_token: Option<String>,
}

impl CompanySurfacesConfig {
    fn from_env() -> Result<Self, String> {
        // A headed app does not inherit the shell that normally exports the
        // Company OS binding. Reuse the host-side resolver so the engine can
        // authenticate from the protected local files without putting those
        // files or their contents in the UI/RPC projection. The resolver
        // gives the selected protected binding precedence over launch-time
        // environment values, including after device credential renewal.
        let binding = CompanyOsBinding::from_environment().ok();
        let api_base = binding
            .as_ref()
            .map(|value| value.api_base.clone())
            .or_else(|| env_value("HSM_COMPANY_API_BASE"))
            .or_else(|| env_value("HSM_CONSOLE_URL"))
            .unwrap_or_else(|| "http://127.0.0.1:3847".to_owned());
        let company_id = binding
            .as_ref()
            .map(|value| value.company_id.clone())
            .or_else(|| env_value("HSM_COMPANY_ID"))
            .ok_or_else(|| "HSM_COMPANY_ID is required".to_owned())?;
        uuid::Uuid::parse_str(&company_id)
            .map_err(|_| "HSM_COMPANY_ID must be a UUID".to_owned())?;
        let principal_token = binding
            .as_ref()
            .map(|value| value.principal_token.clone())
            .or_else(|| env_value("HSM_COMPANY_PRINCIPAL_TOKEN"))
            .or_else(|| env_value("HSM_PRINCIPAL_TOKEN"));
        Ok(Self {
            api_base,
            company_id,
            api_bearer_token: binding
                .as_ref()
                .map(|value| value.api_bearer_token.clone())
                .or_else(|| env_value("HSM_COMPANY_API_BEARER_TOKEN"))
                .or_else(|| env_value("HSM_COMPANY_API_BEARER")),
            principal_token,
        })
    }
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn surface_workspace_granted(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

fn find_surface_node<'a>(tree: &'a Value, key: &str) -> Option<&'a Value> {
    let mut pending = vec![(tree, 1_usize)];
    let mut remaining = 128_usize;
    while let Some((node, depth)) = pending.pop() {
        if depth > 8 || remaining == 0 {
            return None;
        }
        remaining -= 1;
        if node.get("key").and_then(Value::as_str) == Some(key) {
            return Some(node);
        }
        if matches!(
            node.get("type").and_then(Value::as_str),
            Some("stack" | "row" | "section")
        ) {
            pending.extend(
                node.get("children")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|child| (child, depth + 1)),
            );
        }
    }
    None
}

fn first_run_issue_code(error: &str) -> &'static str {
    let error = error.to_ascii_lowercase();
    if error.contains("expired") || error.contains("http 401") {
        "principal_expired"
    } else if error.contains("http 403") || error.contains("access") {
        "access_refused"
    } else if error.contains("http 503") || error.contains("database") {
        "database_unavailable"
    } else if error.contains("invalid") || error.contains("different company") {
        "response_invalid"
    } else {
        "api_unavailable"
    }
}

fn startup_issue_code() -> Option<String> {
    let code = env_value(COMPANY_OS_STARTUP_ISSUE_ENV)?;
    matches!(
        code.as_str(),
        "docker_missing" | "installer_failed" | "api_unavailable" | "database_unavailable"
    )
    .then_some(code)
}

fn startup_api_base() -> String {
    env_value("HSM_COMPANY_API_BASE")
        .or_else(|| env_value("HSM_CONSOLE_URL"))
        .or_else(|| {
            CompanyOsBinding::from_environment()
                .ok()
                .map(|binding| binding.api_base)
        })
        .unwrap_or_else(|| "http://127.0.0.1:3847".to_owned())
}

/// A launch-time failure is only a recovery hint while the API is still down.
/// The installer may finish after the desktop's bounded readiness wait.
async fn active_startup_issue(issue_code: Option<String>, api_base: &str) -> Option<String> {
    let issue_code = issue_code?;
    let url = format!("{}/api/company/health", api_base.trim_end_matches('/'));
    let healthy = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(1))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => client
            .get(url)
            .send()
            .await
            .is_ok_and(|response| response.status() == reqwest::StatusCode::OK),
        Err(_) => false,
    };
    (!healthy).then_some(issue_code)
}

// Some releases report only the most recent provider in setup-readiness.
// An unknown quota on that account need not hide another verified route.
// This only informs the setup indicator. Each run still checks its exact route.
fn other_provider_ready(company: &str, unknown: &str, report: &Value, now: DateTime<Utc>) -> bool {
    let snapshot = &report["providerObservationSnapshot"];
    if report["companyId"] != company
        || report["schema"] != "company_resilience_intelligence.v1"
        || snapshot["schema"] != "company_provider_observation_snapshot.v1"
        || snapshot["source"] != "latest_observation_per_provider"
    {
        return false;
    }
    // The API supplies the oldest observation in the snapshot.
    let Some(at) = snapshot["evidenceAsOf"]
        .as_str()
        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
    else {
        return false;
    };
    if at > now || now - at > chrono::Duration::minutes(15) {
        return false;
    }
    snapshot["observations"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|r| r["providerKey"] == unknown && r["health"] == "unknown")
            && rows.iter().any(|r| {
                r["providerKey"]
                    .as_str()
                    .is_some_and(|key| !key.is_empty() && key != unknown)
                    && r["health"] == "healthy"
                    && r["quota"]["status"] == "ready"
            })
    })
}

fn apply_setup_readiness(projection: &mut CompanyFirstRunProjection, readiness: &Value) {
    let Some(checks) = readiness.get("checks").and_then(Value::as_array) else {
        projection.issue_code = Some("response_invalid".into());
        return;
    };
    let check = |id: &str| {
        checks
            .iter()
            .find(|value| value.get("id").and_then(Value::as_str) == Some(id))
    };
    projection.model_ready = check("model")
        .and_then(|value| value.get("status"))
        .and_then(Value::as_str)
        == Some("ready");
    if let Some(worker) = check("worker")
        && worker.get("status").and_then(Value::as_str) == Some("ready")
        && let Some(run_id) = worker
            .get("evidence")
            .and_then(|value| value.get("run_id"))
            .and_then(Value::as_str)
            .map(sanitize_public_text)
            .filter(|value| !value.is_empty())
    {
        projection.proof_run_id = Some(run_id.clone());
        projection.receipt_id = Some(format!("run:{run_id}"));
    }
    if !projection.model_ready {
        projection.issue_code = Some("model_not_ready".into());
    } else if projection.proof_run_id.is_none() {
        projection.issue_code = Some("proof_not_ready".into());
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadWorkspaceParams {
    path: String,
}

#[derive(Debug, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ListWorkspaceParams {
    #[serde(default)]
    path: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadEvidenceParams {
    evidence_id: String,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteWorkspaceParams {
    path: String,
    content: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityParams {
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecutorConnectUrlParams {
    /// Executor's provider/source namespace, for example `google_gmail` or
    /// `google_drive`. This is a namespace, never a credential or URL.
    namespace: String,
    /// The current Executor browser integration slug. Company OS verifies it
    /// against the namespace before returning a loopback URL.
    #[serde(default)]
    integration_slug: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
}

/// Registers one MCP server in the company connector catalog.
///
/// `credentialRef` names an environment variable in the Company OS runtime;
/// the desktop never sees, sends, or stores the value behind that name.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddConnectorParams {
    connector_key: String,
    label: String,
    /// A streamable-HTTP endpoint. Mutually exclusive with `command`.
    #[serde(default)]
    endpoint_url: Option<String>,
    /// A local MCP server to spawn over stdio — no listening port. Mutually
    /// exclusive with `endpointUrl`.
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Option<Vec<String>>,
    /// Environment variable NAMES to forward into the spawned child.
    #[serde(default)]
    env_refs: Option<Vec<String>>,
    /// The MCP revision this server speaks, e.g. `2024-11-05`. Omitted means
    /// the runtime default.
    #[serde(default)]
    protocol_version: Option<String>,
    #[serde(default)]
    auth_mode: Option<String>,
    #[serde(default)]
    auth_header: Option<String>,
    #[serde(default)]
    credential_ref: Option<String>,
    #[serde(default)]
    executor_namespace: Option<String>,
    #[serde(default)]
    scopes: Option<Vec<String>>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchMcpDirectoryParams {
    #[serde(default)]
    query: Option<String>,
}

/// Installs a published server by its registry identifier. Where it connects
/// is resolved by Company OS from the directory, never sent from here.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallMcpConnectorParams {
    registry_name: String,
    #[serde(default)]
    connector_key: Option<String>,
    #[serde(default)]
    credential_ref: Option<String>,
    #[serde(default)]
    protocol_version: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrustMcpConnectorParams {
    connector_key: String,
    source_digest: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectorLifecycleParams {
    connector_key: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscoverMcpToolsParams {
    connector_key: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromoteMcpToolParams {
    connector_key: String,
    tool_name: String,
    /// `promoted`, `blocked`, or `unvetted`.
    governance_state: String,
    #[serde(default)]
    effect_class: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecutorSyncParams {
    /// Only this Executor namespace is imported into the Company OS catalog.
    namespace: String,
    /// Tool catalog import is enabled by default so the fresh connection is
    /// immediately usable by governed agent effects.
    #[serde(default = "default_executor_sync_tools")]
    sync_tools: bool,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecutorConnectionsParams {
    integration: String,
}

fn default_executor_sync_tools() -> bool {
    true
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnqueueCompanyChatParams {
    /// Company OS thread identity. Omit on the first enqueue to let Company
    /// OS create the durable thread and return its UUID.
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default = "default_chat_input_kind")]
    input_kind: String,
    content: String,
    idempotency_key: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObtainCompanyChatParams {
    thread_id: String,
    #[serde(default)]
    skill_selection_mode: AgentChatSkillSelectionMode,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateAgentGroupParams {
    title: String,
    agent_ids: Vec<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentGroupParams {
    group_id: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendAgentGroupTurnParams {
    group_id: String,
    content: String,
    idempotency_key: String,
}

fn default_chat_input_kind() -> String {
    "user".to_owned()
}

/// Per-turn Company Skill behavior. This only controls advisory selection and
/// one-turn guidance projection in Company OS AgentChat; it never changes the
/// desktop's selected harness, provider, permissions, or approval authority.
#[derive(Clone, Copy, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum AgentChatSkillSelectionMode {
    Off,
    #[default]
    Recommend,
    AutoLoad,
}

impl AgentChatSkillSelectionMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Recommend => "recommend",
            Self::AutoLoad => "auto_load",
        }
    }
}

#[derive(Debug, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct HomeParams {
    /// Optional Zeron chat/run context. Omitted on the company home; supplied
    /// by transcript follow-ups so activity does not cross session boundaries.
    #[serde(default)]
    chat_id: Option<String>,
}

#[derive(Debug, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PulseParams {
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TraceQueryParams {
    statement: String,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunEvidenceParams {
    run_id: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SurfaceWorkspaceRequestParams {
    surface_id: String,
    node_key: String,
    idempotency_key: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunDiffParams {
    run_id: String,
    from_frame_id: String,
    to_frame_id: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunOperationPreviewParams {
    run_id: String,
    frame_id: String,
    operation: String,
}

#[derive(Debug, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AgentsParams {
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowDashboardParams {
    #[serde(default)]
    selected_run_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowApprovalDecisionParams {
    approval_id: String,
    decision: String,
    #[serde(default)]
    selected_run_id: Option<String>,
    #[serde(default)]
    request_digest: String,
    #[serde(default)]
    presentation_digest: String,
    #[serde(default)]
    subject_digest: String,
    #[serde(default)]
    presentation_revision: i64,
    #[serde(default)]
    source_channel: String,
    #[serde(default)]
    idempotency_key: String,
}

/// Distinguish "field absent" (leave unchanged) from "field null" (clear it):
/// serde collapses both into `None` for a plain `Option`, so nullable patch
/// fields deserialize through this into `Option<Option<T>>`.
fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    serde::Deserialize::deserialize(deserializer).map(Some)
}

/// One governed roster edit. Absent fields stay unchanged; explicit `null`
/// (or an empty string) clears a nullable field. `role`, `adapter_type`, and
/// `adapter_config` are deliberately not editable from the desktop yet —
/// authority and execution changes stay with Company OS' own surfaces.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchAgentParams {
    agent_id: String,
    #[serde(default, deserialize_with = "double_option")]
    title: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    briefing: Option<Option<String>>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    budget_monthly_cents: Option<Option<i64>>,
    #[serde(default, deserialize_with = "double_option")]
    reports_to: Option<Option<String>>,
}

/// A new roster agent. `name` is the immutable identifier (server rule:
/// 1–128 chars of letters/digits/underscore/hyphen, mirrored here to fail
/// fast); role defaults to the server's "worker" when omitted.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateAgentParams {
    name: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    briefing: Option<String>,
    #[serde(default)]
    role: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteAgentParams {
    agent_id: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchAgentSkillsParams {
    agent_id: String,
    #[serde(default)]
    skill_refs: Vec<String>,
}

/// Mirror of the server's `valid_agent_name` so a bad name fails in the app
/// instead of as a round-trip 400.
fn valid_roster_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Reduce a non-success roster mutation response to the operator-facing
/// message: 403 becomes the authority sentence, other failures carry the
/// server's sanitized `error` detail when present.
fn mutation_failure(status: reqwest::StatusCode, text: &str) -> Option<String> {
    if status.as_u16() == 403 {
        return Some(
            "Company OS refused the edit: active owner or admin authority required".to_owned(),
        );
    }
    if status.is_success() {
        return None;
    }
    let detail = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(Value::as_str)
                .map(sanitize_public_text)
        })
        .unwrap_or_default();
    Some(if detail.is_empty() {
        format!("Company OS returned HTTP {}", status.as_u16())
    } else {
        format!("Company OS returned HTTP {}: {detail}", status.as_u16())
    })
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct FollowUpParams {
    follow_up_id: String,
    task_id: String,
    title: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PulseDecisionParams {
    opportunity_id: String,
    decision: String,
    #[serde(default)]
    note: Option<String>,
}

/// The renderer can append a preference event but cannot choose its subject;
/// the authenticated human membership is derived from the verified binding.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AppendHumanPreferenceParams {
    category: String,
    preference_key: String,
    action: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    evidence_ref: Option<String>,
    #[serde(default)]
    evidence_excerpt: Option<String>,
    #[serde(default)]
    predecessor_id: Option<uuid::Uuid>,
}

#[derive(Clone)]
struct CompanySurfacesClient {
    config: CompanySurfacesConfig,
    http: reqwest::Client,
}

impl CompanySurfacesClient {
    fn new(config: CompanySurfacesConfig) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { config, http }
    }

    fn url(&self, suffix: &str) -> String {
        format!(
            "{}/api/company/companies/{}/{}",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id,
            suffix.trim_start_matches('/')
        )
    }

    /// URL for an authenticated Company OS route that is not scoped beneath a
    /// company path. Executor's connect-url broker is global because it only
    /// returns a loopback browser handoff; the subsequent sync is company
    /// scoped through [`Self::url`].
    fn global_url(&self, suffix: &str) -> String {
        format!(
            "{}/api/company/{}",
            self.config.api_base.trim_end_matches('/'),
            suffix.trim_start_matches('/')
        )
    }

    fn task_note_url(&self, task_id: &str) -> String {
        format!(
            "{}/api/company/tasks/{}/stigmergic-note",
            self.config.api_base.trim_end_matches('/'),
            urlencoding(task_id.trim())
        )
    }

    fn auth(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let request = if let Some(token) = &self.config.api_bearer_token {
            request.bearer_auth(token)
        } else {
            request
        };
        if let Some(token) = &self.config.principal_token {
            request.header(PRINCIPAL_TOKEN_HEADER, token)
        } else {
            request
        }
    }

    async fn first_run_projection(&self, live: bool) -> CompanyFirstRunProjection {
        let mut projection = CompanyFirstRunProjection {
            schema: COMPANY_FIRST_RUN_SCHEMA.to_owned(),
            company_id: Some(self.config.company_id.clone()),
            company_name: None,
            principal_active: self.config.principal_token.is_some(),
            model_ready: false,
            proof_run_id: None,
            receipt_id: None,
            issue_code: None,
        };
        if let Some(issue_code) =
            active_startup_issue(startup_issue_code(), &self.config.api_base).await
        {
            projection.issue_code = Some(issue_code);
            return projection;
        }
        if !projection.principal_active {
            projection.issue_code = Some("principal_required".into());
            return projection;
        }

        match self.read_company_identity().await {
            Ok(identity) => projection.company_name = Some(identity.display_name),
            Err(error) => {
                projection.issue_code = Some(first_run_issue_code(&error).into());
                return projection;
            }
        }
        match self.get("setup-readiness").await {
            Ok(readiness) => {
                apply_setup_readiness(&mut projection, &readiness);
                if !live
                    && let Some(provider) = readiness["checks"].as_array().and_then(|checks| {
                        checks
                            .iter()
                            .find(|check| {
                                check["id"] == "model"
                                    && check["status"] == "not_observed"
                                    && check["evidence"]["source"]
                                        == "company_provider_observations"
                            })
                            .and_then(|check| check["evidence"]["provider"].as_str())
                    })
                    && let Ok(Ok(report)) = tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        self.get("intelligence/resilience"),
                    )
                    .await
                    && other_provider_ready(&self.config.company_id, provider, &report, Utc::now())
                {
                    projection.model_ready = true;
                    projection.issue_code = projection
                        .proof_run_id
                        .is_none()
                        .then(|| "proof_not_ready".into());
                }
            }
            Err(error) => projection.issue_code = Some(first_run_issue_code(&error).into()),
        }
        projection
    }

    async fn get(&self, suffix: &str) -> Result<Value, String> {
        Self::read_json_response(self.get_response(suffix).await?).await
    }

    async fn get_response(&self, suffix: &str) -> Result<reqwest::Response, String> {
        let mut response = self
            .auth(self.http.get(self.url(suffix)))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if matches!(response.status().as_u16(), 401 | 403) {
            // The browser and native app share a device authorization, while
            // its principal credential lasts only fifteen minutes. Renew it
            // once from the protected device key, then retry the same read.
            let binding = CompanyOsBinding::from_environment()?
                .ensure_current()
                .await?;
            if binding.company_id != self.config.company_id {
                return Err("Company OS access renewal changed the selected company".into());
            }
            response = self
                .http
                .get(self.url(suffix))
                .bearer_auth(&binding.api_bearer_token)
                .header(PRINCIPAL_TOKEN_HEADER, &binding.principal_token)
                .send()
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(response)
    }

    async fn read_json_response(response: reqwest::Response) -> Result<Value, String> {
        let status = response.status();
        let body = response.text().await.map_err(|error| error.to_string())?;
        if !status.is_success() {
            let code = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|value| value.get("code").and_then(Value::as_str).map(str::to_owned));
            return Err(match code {
                Some(code) => format!("Company OS returned HTTP {} ({code})", status.as_u16()),
                None => format!("Company OS returned HTTP {}", status.as_u16()),
            });
        }
        serde_json::from_str(&body).map_err(|error| format!("invalid Company OS JSON: {error}"))
    }

    /// Resolve the preference subject from Company OS' verified principal
    /// session. A renderer-supplied membership id must never select whose
    /// profile Zeron reads or edits.
    async fn human_membership_id(&self) -> Result<uuid::Uuid, String> {
        let binding = CompanyOsBinding::from_environment()?
            .ensure_current()
            .await?;
        if binding.company_id != self.config.company_id {
            return Err("Company OS access renewal changed the selected company".into());
        }
        let verified = binding.verify().await?;
        let membership = verified
            .principal
            .strip_prefix("human-membership:")
            .ok_or_else(|| {
                "Reviewed working preferences are available only to a verified human member"
                    .to_owned()
            })?;
        uuid::Uuid::parse_str(membership)
            .map_err(|_| "Company OS returned an invalid human membership identity".to_owned())
    }

    async fn read_human_working_preferences(&self) -> Result<Value, String> {
        let membership_id = self.human_membership_id().await?;
        let mut events = Vec::new();
        let mut before_event_seq = None;
        for _ in 0..10 {
            let suffix = match before_event_seq {
                Some(cursor) => {
                    format!("human-preferences/{membership_id}/events?before_event_seq={cursor}")
                }
                None => format!("human-preferences/{membership_id}/events"),
            };
            let page = self.get(&suffix).await?;
            let page_events = page
                .get("events")
                .and_then(Value::as_array)
                .ok_or_else(|| "Company OS returned an invalid preference page".to_owned())?;
            events.extend(page_events.iter().cloned());
            before_event_seq = page.get("next_before_event_seq").and_then(Value::as_i64);
            if before_event_seq.is_none() {
                return Ok(serde_json::json!({"events": events}));
            }
        }
        Err("Preference history exceeds Zeron's 5,000-event review limit; use Company OS to review the full history".into())
    }

    async fn append_human_working_preference(
        &self,
        params: &AppendHumanPreferenceParams,
    ) -> Result<Value, String> {
        let membership_id = self.human_membership_id().await?;
        self.post_company_json(
            &format!("human-preferences/{membership_id}/events"),
            serde_json::json!({
                "category": params.category,
                "preference_key": params.preference_key,
                "action": params.action,
                "value": params.value,
                "evidence_ref": params.evidence_ref,
                "evidence_excerpt": params.evidence_excerpt,
                "predecessor_id": params.predecessor_id,
            }),
        )
        .await
    }

    async fn query_traces(&self, params: &TraceQueryParams) -> Result<Value, String> {
        let statement = params.statement.trim();
        if statement.is_empty() {
            return Err("trace statement is required".to_owned());
        }
        if statement.chars().count() > 4_000 {
            return Err("trace statement exceeds the 4000-character limit".to_owned());
        }
        if statement.contains(';') || statement.chars().any(char::is_control) {
            return Err("trace statement must be one single-line PPL pipeline".to_owned());
        }
        let normalized_source: String = statement
            .split('|')
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|character| !character.is_ascii_whitespace())
            .flat_map(char::to_lowercase)
            .collect();
        if normalized_source != "source=otel-v1-apm-span-*" {
            return Err("trace statement must start with source=otel-v1-apm-span-*".to_owned());
        }

        let response = self
            .auth(
                self.http
                    .post(self.url("traces/query"))
                    .header("content-type", "application/json")
                    .json(&serde_json::json!({
                        "statement": statement,
                        "limit": params.limit.unwrap_or(100).clamp(1, 200),
                    })),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let body = response.text().await.map_err(|error| error.to_string())?;
        let value: Value = serde_json::from_str(&body)
            .map_err(|error| format!("invalid Company OS trace JSON: {error}"))?;
        if !status.is_success() {
            let detail = value
                .get("error")
                .and_then(Value::as_str)
                .map(sanitize_public_text)
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            return Err(format!("Company OS trace query failed: {detail}"));
        }
        public_trace_query_projection(&value, &self.config.company_id)
    }

    async fn read_run_story(&self, params: &RunEvidenceParams) -> Result<Value, String> {
        let run_id = parse_debug_uuid(&params.run_id, "run id")?;
        let value = self.get(&format!("agent-runs/{run_id}/story")).await?;
        public_run_debug_projection(
            value,
            &self.config.company_id,
            &run_id.to_string(),
            "run_story",
            "hsm.company_os.run_story.v1",
        )
    }

    async fn read_run_surfaces(&self, params: &RunEvidenceParams) -> Result<Value, String> {
        let run_id = parse_debug_uuid(&params.run_id, "run id")?;
        let run_id_text = run_id.to_string();
        let value = self
            .get(&format!("surfaces?runId={run_id}&limit=20"))
            .await?;
        let items = value
            .as_array()
            .ok_or("Company OS returned an invalid Surface list")?;
        if items.len() > 20 || value.to_string().len() > 2_800_000 {
            return Err("Company OS Surface list exceeds desktop bounds".into());
        }
        for item in items {
            if item.get("companyId").and_then(Value::as_str)
                != Some(self.config.company_id.as_str())
                || item.pointer("/content/runId").and_then(Value::as_str)
                    != Some(run_id_text.as_str())
                || item.pointer("/content/schema").and_then(Value::as_str)
                    != Some("hsm.company_os.surface.v0")
                || item
                    .pointer("/content/tree")
                    .and_then(Value::as_object)
                    .is_none()
            {
                return Err(
                    "Company OS Surface has an invalid company, run, or schema binding".into(),
                );
            }
        }
        Ok(value)
    }

    async fn activate_surface_workspace_request(
        &self,
        params: &SurfaceWorkspaceRequestParams,
    ) -> Result<Value, String> {
        let surface_id = uuid::Uuid::parse_str(&params.surface_id)
            .map_err(|_| "surfaceId must be a UUID".to_owned())?;
        if params.node_key.is_empty()
            || params.node_key.len() > 64
            || !params
                .node_key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err("nodeKey must be a bounded Surface identity".into());
        }
        if params.idempotency_key.trim().is_empty()
            || params.idempotency_key.len() > 128
            || params.idempotency_key.chars().any(char::is_control)
        {
            return Err("idempotencyKey must be 1–128 printable characters".into());
        }

        // The rendered list is only a hint. Re-read the tenant-scoped document
        // at activation time so stale or client-edited node data cannot choose
        // the operation or its destination.
        let document = self.get(&format!("surfaces/{surface_id}")).await?;
        if document.get("id").and_then(Value::as_str) != Some(surface_id.to_string().as_str())
            || document.get("companyId").and_then(Value::as_str)
                != Some(self.config.company_id.as_str())
            || document.get("lifecycle").and_then(Value::as_str) == Some("archived")
        {
            return Err("Company OS returned an invalid or unavailable Surface".into());
        }
        let revision = document
            .get("revision")
            .and_then(Value::as_i64)
            .filter(|revision| *revision > 0)
            .ok_or_else(|| "Company OS returned an invalid Surface revision".to_owned())?;
        let content = document
            .get("content")
            .and_then(Value::as_object)
            .ok_or_else(|| "Company OS returned an invalid Surface document".to_owned())?;
        if content.get("schema").and_then(Value::as_str) != Some("hsm.company_os.surface.v0") {
            return Err("Company OS returned an unsupported Surface schema".into());
        }
        let tree = content
            .get("tree")
            .ok_or_else(|| "Company OS returned a Surface without a tree".to_owned())?;
        let node = find_surface_node(tree, &params.node_key)
            .ok_or_else(|| "Surface workspace request node no longer exists".to_owned())?;
        if node.get("type").and_then(Value::as_str) != Some("workspaceRequest") {
            return Err("Surface node is not a workspace request".into());
        }
        let operation = node
            .get("operation")
            .and_then(Value::as_str)
            .filter(|operation| matches!(*operation, "open" | "split"))
            .ok_or_else(|| "Surface workspace operation is invalid".to_owned())?;
        let resource_kind = node
            .get("resourceKind")
            .and_then(Value::as_str)
            .filter(|kind| matches!(*kind, "task" | "run"))
            .ok_or_else(|| "Surface workspace resource kind is invalid".to_owned())?;
        let resource_id = node
            .get("resourceId")
            .and_then(Value::as_str)
            .ok_or_else(|| "Surface workspace resource identity is invalid".to_owned())?;
        let parsed_resource_id = uuid::Uuid::parse_str(resource_id)
            .map_err(|_| "Surface workspace resource identity is invalid".to_owned())?;
        if parsed_resource_id.to_string() != resource_id {
            return Err("Surface workspace resource identity is not canonical".into());
        }
        let linked_resource = match resource_kind {
            "task" => content.get("taskId").and_then(Value::as_str),
            "run" => content.get("runId").and_then(Value::as_str),
            _ => None,
        };
        if linked_resource != Some(resource_id) || (operation == "split" && resource_kind != "task")
        {
            return Err("Surface workspace request does not match its linked resource".into());
        }
        let grant = match operation {
            "open" => "HSM_COMPANY_SURFACE_WORKSPACE_OPEN",
            "split" => "HSM_COMPANY_SURFACE_WORKSPACE_SPLIT",
            _ => return Err("Surface workspace operation is invalid".into()),
        };
        if !surface_workspace_granted(env_value(grant).as_deref()) {
            return Err(format!(
                "Desktop workspace operation is disabled; set {grant}=1 to grant it locally"
            ));
        }

        // The server checks the current revision and records a governed
        // surface.action before the UI changes workspace layout.
        let event = self
            .post_company_json(
                &format!("surfaces/{surface_id}/events"),
                serde_json::json!({
                    "idempotencyKey": params.idempotency_key,
                    "expectedRevision": revision,
                    "eventType": "surface.action",
                    "nodeKey": params.node_key,
                }),
            )
            .await?;
        if event.get("surfaceId").and_then(Value::as_str) != Some(surface_id.to_string().as_str())
            || event.get("eventType").and_then(Value::as_str) != Some("surface.action")
        {
            return Err("Company OS did not confirm the Surface action".into());
        }
        Ok(serde_json::json!({
            "operation": operation,
            "resourceKind": resource_kind,
            "resourceId": resource_id,
            "surfaceId": surface_id,
            "revision": event.get("revision").and_then(Value::as_i64),
        }))
    }

    async fn read_run_timeline(&self, params: &RunEvidenceParams) -> Result<Value, String> {
        let run_id = parse_debug_uuid(&params.run_id, "run id")?;
        let value = self
            .get(&format!("agent-runs/{run_id}/workflow-frames/timeline"))
            .await?;
        public_run_debug_projection(
            value,
            &self.config.company_id,
            &run_id.to_string(),
            "timeline",
            "hsm.company_os.workflow_frame_timeline.v1",
        )
    }

    async fn read_run_diff(&self, params: &RunDiffParams) -> Result<Value, String> {
        let run_id = parse_debug_uuid(&params.run_id, "run id")?;
        let from_frame_id = parse_debug_uuid(&params.from_frame_id, "from frame id")?;
        let to_frame_id = parse_debug_uuid(&params.to_frame_id, "to frame id")?;
        if from_frame_id == to_frame_id {
            return Err("frame diff requires two distinct frame ids".into());
        }
        let value = self
            .get(&format!(
                "agent-runs/{run_id}/workflow-frames/diff?from_frame_id={from_frame_id}&to_frame_id={to_frame_id}"
            ))
            .await?;
        public_run_debug_projection(
            value,
            &self.config.company_id,
            &run_id.to_string(),
            "diff",
            "hsm.company_os.workflow_frame_diff.v1",
        )
    }

    async fn preview_run_operation(
        &self,
        params: &RunOperationPreviewParams,
    ) -> Result<Value, String> {
        let run_id = parse_debug_uuid(&params.run_id, "run id")?;
        let frame_id = parse_debug_uuid(&params.frame_id, "frame id")?;
        let operation = params.operation.trim().to_ascii_lowercase();
        if !matches!(operation.as_str(), "rewind" | "fork" | "replay") {
            return Err("operation must be rewind, fork, or replay".into());
        }
        let value = self
            .get(&format!(
                "agent-runs/{run_id}/workflow-frames/{frame_id}/operations/preview?operation={operation}"
            ))
            .await?;
        public_run_debug_projection(
            value,
            &self.config.company_id,
            &run_id.to_string(),
            "operation_preview",
            "hsm.company_os.workflow_frame_operation_preview.v1",
        )
    }

    async fn watch_traces(&self) -> Result<BoxStream<'static, Value>, String> {
        // The ordinary projection client has a 15-second whole-request
        // timeout. A live SSE response intentionally stays open, so retain a
        // bounded connect timeout without applying a body deadline.
        let stream_http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|error| error.to_string())?;
        let response = self
            .auth(
                stream_http
                    .get(self.url("traces/stream"))
                    .header("accept", "text/event-stream"),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!(
                "Company OS trace stream returned HTTP {}",
                status.as_u16()
            ));
        }
        if !response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"))
        {
            return Err("Company OS trace stream returned an unsupported content type".into());
        }

        let expected_company_id = self.config.company_id.clone();
        let bytes = response.bytes_stream().boxed();
        Ok(futures::stream::unfold(
            (bytes, Vec::<u8>::new(), VecDeque::<Value>::new(), false),
            move |(mut bytes, mut buffer, mut pending, mut stopped)| {
                let expected_company_id = expected_company_id.clone();
                async move {
                    loop {
                        if let Some(value) = pending.pop_front() {
                            return Some((value, (bytes, buffer, pending, stopped)));
                        }
                        if stopped {
                            return None;
                        }
                        match bytes.next().await {
                            Some(Ok(chunk)) => {
                                if buffer.len().saturating_add(chunk.len()) > 64 * 1024 {
                                    stopped = true;
                                    pending.push_back(trace_stream_error(
                                        &expected_company_id,
                                        "trace_stream_frame_too_large",
                                    ));
                                    continue;
                                }
                                buffer.extend_from_slice(&chunk);
                                while let Some(boundary) =
                                    buffer.windows(2).position(|window| window == b"\n\n")
                                {
                                    let block: Vec<u8> = buffer.drain(..boundary).collect();
                                    buffer.drain(..2);
                                    let block_text = String::from_utf8_lossy(&block);
                                    let data = block_text
                                        .lines()
                                        .filter_map(|line| line.strip_prefix("data:"))
                                        .map(str::trim_start)
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    if data.is_empty() {
                                        continue;
                                    }
                                    let projected = serde_json::from_str::<Value>(&data)
                                        .map_err(|_| "trace_stream_invalid_json".to_owned())
                                        .and_then(|value| {
                                            public_trace_stream_projection(
                                                &value,
                                                &expected_company_id,
                                            )
                                        });
                                    match projected {
                                        Ok(value) => pending.push_back(value),
                                        Err(_) => {
                                            stopped = true;
                                            pending.push_back(trace_stream_error(
                                                &expected_company_id,
                                                "trace_stream_invalid_event",
                                            ));
                                            break;
                                        }
                                    }
                                }
                            }
                            Some(Err(_)) => {
                                stopped = true;
                                pending.push_back(trace_stream_error(
                                    &expected_company_id,
                                    "trace_stream_transport_failed",
                                ));
                            }
                            None => {
                                stopped = true;
                                pending.push_back(trace_stream_error(
                                    &expected_company_id,
                                    "trace_stream_closed",
                                ));
                            }
                        }
                    }
                }
            },
        )
        .boxed())
    }

    async fn enqueue_company_chat(
        &self,
        params: &EnqueueCompanyChatParams,
    ) -> Result<Value, String> {
        validate_chat_input_kind(&params.input_kind)?;
        validate_chat_content(&params.content)?;
        validate_idempotency_key(&params.idempotency_key)?;
        let thread_id = match params.thread_id.as_deref() {
            Some(value) => Some(parse_company_chat_thread_id(value)?),
            None => None,
        };
        let active = self.get("models/active").await?;
        let active_model = active
            .get("active_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty());
        if active_model.is_none() {
            return Err(
                "No Company model is adopted. Connect a provider, run the model parity check, and adopt an eligible Company model before starting AgentChat."
                    .to_owned(),
            );
        }
        let mut payload = serde_json::json!({
            "operation": "enqueue",
            "message": params.content.trim(),
            "input_kind": params.input_kind.trim(),
            "idempotency_key": params.idempotency_key.trim(),
        });
        if let Some(thread_id) = thread_id {
            payload["thread_id"] = serde_json::json!(thread_id.to_string());
        }
        let value = self
            .post_agent_chat(payload)
            .await
            .map_err(|error| format!("Company OS AgentChat enqueue failed: {error}"))?;
        let returned_thread_id = value
            .get("thread_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "Company OS enqueue returned no thread id".to_owned())?;
        parse_company_chat_thread_id(returned_thread_id)?;
        let input_id = value
            .get("input_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "Company OS enqueue returned no input id".to_owned())?;
        Ok(serde_json::json!({
            "operation": "enqueue",
            "threadId": returned_thread_id,
            "inputId": input_id,
            "idempotentNoop": value
                .get("idempotent_noop")
                .or_else(|| value.get("idempotentNoop"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }))
    }

    async fn obtain_company_chat(&self, params: &ObtainCompanyChatParams) -> Result<Value, String> {
        let thread_id = parse_company_chat_thread_id(&params.thread_id)?;
        let value = self
            .post_agent_chat(serde_json::json!({
                "operation": "obtain",
                "thread_id": thread_id.to_string(),
                "skillSelectionMode": params.skill_selection_mode.as_str(),
            }))
            .await
            .map_err(|error| format!("Company OS AgentChat obtain failed: {error}"))?;
        let reply = value
            .get("reply")
            .and_then(Value::as_str)
            .ok_or_else(|| "Company OS obtain returned no reply".to_owned())?;
        Ok(serde_json::json!({
            "operation": "obtain",
            "threadId": thread_id.to_string(),
            "obtainedInputCount": value
                .get("obtained_input_count")
                .or_else(|| value.get("obtainedInputCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            "reply": sanitize_public_text(reply),
            "skillSelection": Self::project_agent_chat_skill_selection(value.get("skill_selection")),
        }))
    }

    async fn list_agent_groups(&self) -> Result<Value, String> {
        let value = self.get("agent-channels?limit=200").await?;
        let groups = value
            .get("channels")
            .and_then(Value::as_array)
            .ok_or("Company OS returned no channel list")?
            .iter()
            .filter(|channel| channel.get("kind").and_then(Value::as_str) == Some("named"))
            .filter_map(|channel| {
                let name = channel.get("name")?.as_str()?;
                let title = name.strip_prefix("zeron-group:")?.split_once(':')?.1;
                let id = channel.get("id")?.as_str()?;
                uuid::Uuid::parse_str(id).ok()?;
                Some(serde_json::json!({
                    "groupId": id,
                    "title": sanitize_public_text(title),
                    "createdAt": channel.get("created_at"),
                }))
            })
            .collect::<Vec<_>>();
        // The roster list shows who is in each room and when it last moved.
        // The channel list carries neither, so the newest rooms are enriched
        // from their member and message routes; a room whose reads fail keeps
        // its bare row rather than failing the whole list.
        let Ok(roster) = self.agents(&AgentsParams::default()).await else {
            return Ok(serde_json::json!({"groups":groups}));
        };
        let reads = groups
            .iter()
            .take(GROUP_SUMMARY_LIMIT)
            .map(|group| {
                let id = group
                    .get("groupId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                async move {
                    let members = self.get(&format!("agent-channels/{id}/members")).await;
                    let messages = self
                        .get(&format!(
                            "agent-channels/{id}/messages?after_seq=-1&limit=500"
                        ))
                        .await;
                    members.ok().zip(messages.ok())
                }
            })
            .collect::<Vec<_>>();
        let summaries = futures::future::join_all(reads).await;
        let groups = groups
            .into_iter()
            .enumerate()
            .map(|(index, mut group)| {
                if let Some(Some((members, messages))) = summaries.get(index)
                    && let Some(object) = group.as_object_mut()
                {
                    let (agents, last_activity_at) =
                        agent_group_summary(members, messages, &roster.agents);
                    object.insert("agents".into(), Value::Array(agents));
                    object.insert("lastActivityAt".into(), last_activity_at);
                }
                group
            })
            .collect::<Vec<_>>();
        Ok(serde_json::json!({"groups":groups}))
    }

    async fn create_agent_group(&self, params: &CreateAgentGroupParams) -> Result<Value, String> {
        let title = params.title.trim();
        if title.is_empty() || title.chars().count() > 80 || title.chars().any(char::is_control) {
            return Err("Group title must contain 1–80 printable characters".into());
        }
        if params.agent_ids.is_empty() || params.agent_ids.len() > 8 {
            return Err("Select 1–8 company agents".into());
        }
        let roster = self.agents(&AgentsParams::default()).await?;
        let mut member_ids = Vec::new();
        for id in &params.agent_ids {
            uuid::Uuid::parse_str(id).map_err(|_| "Agent ID must be a UUID")?;
            roster
                .agents
                .iter()
                .find(|agent| agent.agent_id == *id && agent.status == "active")
                .ok_or("A selected agent is no longer active in this company")?;
            if member_ids.contains(id) {
                return Err("Select each agent only once".into());
            }
            member_ids.push(id.clone());
        }
        let name = format!("zeron-group:{}:{title}", uuid::Uuid::new_v4());
        let created = self
            .post_company_json(
                "agent-channels",
                serde_json::json!({
                    "kind":"named", "name":name, "initial_agent_ids":member_ids,
                }),
            )
            .await?;
        let id = created
            .pointer("/channel/id")
            .and_then(Value::as_str)
            .ok_or("Company OS returned no group ID")?;
        let id =
            uuid::Uuid::parse_str(id).map_err(|_| "Company OS returned an invalid group ID")?;
        Ok(serde_json::json!({"groupId":id.to_string(),"title":sanitize_public_text(title)}))
    }

    async fn read_agent_group(&self, params: &AgentGroupParams) -> Result<Value, String> {
        let id = uuid::Uuid::parse_str(&params.group_id).map_err(|_| "Group ID must be a UUID")?;
        let groups = self.list_agent_groups().await?;
        let group = groups
            .get("groups")
            .and_then(Value::as_array)
            .and_then(|groups| {
                groups.iter().find(|group| {
                    group.get("groupId").and_then(Value::as_str) == Some(params.group_id.as_str())
                })
            })
            .ok_or("Group is not available to this principal")?;
        let members = self.get(&format!("agent-channels/{id}/members")).await?;
        let messages = self
            .get(&format!(
                "agent-channels/{id}/messages?after_seq=-1&limit=500"
            ))
            .await?;
        let roster = self.agents(&AgentsParams::default()).await?;
        let members = members
            .get("members")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|member| {
                let principal = member
                    .get("principal")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let agent_name = roster
                    .agents
                    .iter()
                    .find(|agent| agent.agent_id == principal)
                    .map(|agent| sanitize_public_text(&agent.name));
                serde_json::json!({
                    "principal":principal,
                    "principal_kind":member.get("principal_kind"),
                    "agentName":agent_name,
                })
            })
            .collect::<Vec<_>>();
        let mut projected = Vec::new();
        for message in messages
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let mut replies = Vec::new();
            for reference in message
                .get("attachment_refs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if reference.get("kind").and_then(Value::as_str) != Some("group_task") {
                    continue;
                }
                let Some(task_id) = reference
                    .get("task_id")
                    .and_then(Value::as_str)
                    .and_then(|raw| uuid::Uuid::parse_str(raw).ok())
                else {
                    continue;
                };
                let Some(agent_id) = reference
                    .get("agent_id")
                    .and_then(Value::as_str)
                    .and_then(|raw| uuid::Uuid::parse_str(raw).ok())
                else {
                    continue;
                };
                let Some(agent) = roster
                    .agents
                    .iter()
                    .find(|agent| agent.agent_id == agent_id.to_string())
                else {
                    continue;
                };
                let task = self.get(&format!("tasks/{task_id}")).await?;
                let task = task
                    .get("task")
                    .ok_or("Company OS returned no group task")?;
                if task.get("owner_persona").and_then(Value::as_str)
                    != Some(agent_id.to_string().as_str())
                {
                    continue;
                }
                let run_id = task
                    .pointer("/run/run_id")
                    .and_then(Value::as_str)
                    .and_then(|raw| uuid::Uuid::parse_str(raw).ok());
                let mut reply = Value::Null;
                let mut status = task
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("queued")
                    .to_owned();
                let mut finished_at = Value::Null;
                let mut receipt_id = Value::Null;
                if let Some(run_id) = run_id {
                    let run = self.get(&format!("agent-runs/{run_id}")).await?;
                    if let Some(run) = run.get("run") {
                        if run.get("company_agent_id").and_then(Value::as_str)
                            == Some(agent_id.to_string().as_str())
                            && run.get("task_id").and_then(Value::as_str)
                                == Some(task_id.to_string().as_str())
                        {
                            status = run
                                .get("status")
                                .and_then(Value::as_str)
                                .unwrap_or("running")
                                .to_owned();
                            reply = run
                                .get("summary")
                                .and_then(Value::as_str)
                                .map(|text| Value::String(sanitize_public_text(text)))
                                .unwrap_or(Value::Null);
                            finished_at = run.get("finished_at").cloned().unwrap_or(Value::Null);
                            if let Ok(story) = self.get(&format!("agent-runs/{run_id}/story")).await
                            {
                                receipt_id = story
                                    .pointer("/receipts/terminal_run_receipts/0/id")
                                    .cloned()
                                    .unwrap_or(Value::Null);
                            }
                        } else {
                            status = "identity_mismatch".into();
                        }
                    }
                }
                replies.push(serde_json::json!({
                    "agentId":agent_id.to_string(),"agentName":sanitize_public_text(&agent.name),
                    "taskId":task_id.to_string(),"runId":run_id.map(|id| id.to_string()),
                    "receiptId":receipt_id,
                    "status":status,"reply":reply,"finishedAt":finished_at,
                }));
            }
            projected.push(serde_json::json!({
                "messageId":message.get("id"),
                "sender":message.get("sender").and_then(Value::as_str).map(sanitize_public_text),
                "body":message.get("body").and_then(Value::as_str).map(sanitize_public_text),
                "createdAt":message.get("created_at"),
                "receiptId":message.get("receipt_id"),
                "replies":replies,
            }));
        }
        Ok(serde_json::json!({
            "groupId":id.to_string(),"title":group.get("title"),
            "members":members,"messages":projected,
        }))
    }

    async fn send_agent_group_turn(
        &self,
        params: &SendAgentGroupTurnParams,
    ) -> Result<Value, String> {
        let id = uuid::Uuid::parse_str(&params.group_id).map_err(|_| "Group ID must be a UUID")?;
        if params.content.trim().is_empty() || params.content.chars().count() > 16_384 {
            return Err("Group message must contain 1–16384 characters".into());
        }
        uuid::Uuid::parse_str(&params.idempotency_key)
            .map_err(|_| "Idempotency key must be a UUID")?;
        self.post_company_json(
            &format!("agent-channels/{id}/group-turns"),
            serde_json::json!({
                "body":params.content,"idempotency_key":params.idempotency_key,
            }),
        )
        .await
    }

    /// Keep the native projection compact and explainable. In particular, never
    /// project a selected skill body: auto-load happens only in the server-owned
    /// AgentChat prompt after Company OS rechecks the signed, trusted artifact.
    fn project_agent_chat_skill_selection(value: Option<&Value>) -> Value {
        let Some(selection) = value.and_then(Value::as_object) else {
            return Value::Null;
        };
        let mode = selection.get("mode").and_then(Value::as_str);
        let status = selection.get("status").and_then(Value::as_str);
        if !matches!(mode, Some("off" | "recommend" | "auto_load"))
            || !matches!(
                status,
                Some("off" | "recommended" | "loaded" | "abstained" | "selection_failed")
            )
        {
            return Value::Null;
        }
        let decision = selection.get("decision").and_then(Value::as_object);
        let selected_skill = decision
            .and_then(|decision| decision.get("selectedSkills"))
            .and_then(Value::as_array)
            .and_then(|skills| skills.first())
            .and_then(Value::as_object)
            .and_then(|skill| {
                let id = skill.get("id")?.as_str()?;
                let slug = skill.get("slug")?.as_str()?;
                let name = skill.get("name")?.as_str()?;
                let version = skill.get("version")?.as_str()?;
                Some(serde_json::json!({
                    "id": sanitize_public_text(id),
                    "slug": sanitize_public_text(slug),
                    "name": sanitize_public_text(name),
                    "version": sanitize_public_text(version),
                }))
            });
        serde_json::json!({
            "mode": mode,
            "status": status,
            "advisoryOnly": true,
            "abstained": decision
                .and_then(|decision| decision.get("abstained"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
            "selectedSkill": selected_skill,
        })
    }

    async fn post_agent_chat(&self, payload: Value) -> Result<Value, String> {
        // Model-backed obtain calls routinely outlive the 15-second projection
        // deadline. Keep redirects disabled, but give the governed AgentChat
        // runtime enough time to return its authoritative response.
        let chat_http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(180))
            .build()
            .map_err(|error| error.to_string())?;
        let mut response = self
            .auth(
                chat_http
                    .post(self.url("agent-chat"))
                    .header("content-type", "application/json")
                    .json(&payload),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().as_u16() == 401 {
            // AgentChat uses its own longer request timeout, so it does not
            // pass through `post_company_json`. Renew the short-lived
            // principal from the protected device binding once, then retry
            // the same operation with the same idempotency key/payload.
            let binding = CompanyOsBinding::from_environment()?
                .ensure_current()
                .await?;
            if binding.company_id != self.config.company_id {
                return Err("Company OS access renewal changed the selected company".into());
            }
            response = chat_http
                .post(self.url("agent-chat"))
                .bearer_auth(&binding.api_bearer_token)
                .header(PRINCIPAL_TOKEN_HEADER, &binding.principal_token)
                .header("content-type", "application/json")
                .json(&payload)
                .send()
                .await
                .map_err(|error| error.to_string())?;
        }
        let status = response.status();
        let body = response.text().await.map_err(|error| error.to_string())?;
        let value: Value = serde_json::from_str(&body)
            .map_err(|error| format!("invalid Company OS AgentChat JSON: {error}"))?;
        if !status.is_success() {
            let detail = value
                .get("error")
                .and_then(Value::as_str)
                .map(sanitize_public_text)
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            return Err(detail);
        }
        Ok(value)
    }

    async fn read_workspace(
        &self,
        params: &ReadWorkspaceParams,
    ) -> Result<WorkspaceFileProjection, String> {
        let path = urlencoding(&params.path);
        let value = self.get(&format!("workspace/file?path={path}")).await?;
        Ok(WorkspaceFileProjection {
            schema: WORKSPACE_FILE_SCHEMA.to_owned(),
            path: string_field(&value, "path").unwrap_or_else(|| params.path.clone()),
            encoding: string_field(&value, "encoding").unwrap_or_else(|| "utf-8".into()),
            content: value
                .get("content")
                .and_then(Value::as_str)
                .map(str::to_owned),
            content_base64: value
                .get("content_base64")
                .or_else(|| value.get("contentBase64"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            mime_type: value
                .get("mime_type")
                .or_else(|| value.get("mimeType"))
                .and_then(Value::as_str)
                .map(sanitize_public_text),
            byte_len: value
                .get("byte_len")
                .or_else(|| value.get("byteLen"))
                .and_then(Value::as_u64)
                .or_else(|| {
                    value
                        .get("content")
                        .and_then(Value::as_str)
                        .map(|s| s.len() as u64)
                })
                .unwrap_or_default(),
        })
    }

    async fn list_workspace(&self, params: &ListWorkspaceParams) -> Result<Value, String> {
        let path = validate_relative_workspace_path(&params.path)?;
        let value = self
            .get(&format!("workspace/list?path={}", urlencoding(&path)))
            .await?;
        public_workspace_listing_projection(&value, &self.config.company_id)
    }

    async fn read_evidence(
        &self,
        params: &ReadEvidenceParams,
    ) -> Result<EvidenceFileProjection, String> {
        const MAX_EVIDENCE_BYTES: usize = 2 * 1024 * 1024;
        let evidence_id = params.evidence_id.trim();
        let evidence_id = evidence_id
            .strip_prefix("artifact://")
            .or_else(|| evidence_id.strip_prefix("artifact:"))
            .unwrap_or(evidence_id);
        let artifact_id = uuid::Uuid::parse_str(evidence_id)
            .map_err(|_| "evidence id is not a Company OS artifact UUID".to_owned())?;
        let response = self
            .auth(
                self.http
                    .get(self.url(&format!("blob-artifacts/{artifact_id}/content"))),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("Company OS returned HTTP {}", status.as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_EVIDENCE_BYTES as u64)
        {
            return Err("evidence artifact exceeds the 2 MiB desktop limit".into());
        }
        let server_digest = response
            .headers()
            .get("x-hsm-artifact-digest")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let mime_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(sanitize_public_text);
        let bytes = response.bytes().await.map_err(|error| error.to_string())?;
        if bytes.len() > MAX_EVIDENCE_BYTES {
            return Err("evidence artifact exceeds the 2 MiB desktop limit".into());
        }
        let actual_digest = format!("sha256:{:x}", Sha256::digest(&bytes));
        if server_digest.as_deref() != Some(actual_digest.as_str()) {
            return Err("Company OS evidence digest verification failed".into());
        }
        if let Some(expected_digest) = params.digest.as_deref().map(str::trim)
            && !expected_digest.is_empty()
            && expected_digest != actual_digest
        {
            return Err("evidence digest no longer matches the activity receipt".into());
        }
        let (encoding, content, content_base64) = match String::from_utf8(bytes.to_vec()) {
            Ok(text) => ("utf-8".to_owned(), Some(text), None),
            Err(_) => (
                "base64".to_owned(),
                None,
                Some(BASE64.encode(bytes.as_ref())),
            ),
        };
        Ok(EvidenceFileProjection {
            schema: COMPANY_EVIDENCE_SCHEMA.to_owned(),
            evidence_id: artifact_id.to_string(),
            path: None,
            encoding,
            content,
            content_base64,
            mime_type,
            byte_len: bytes.len() as u64,
            digest: Some(actual_digest),
        })
    }

    async fn write_workspace(
        &self,
        params: &WriteWorkspaceParams,
    ) -> Result<WorkspaceEditReceiptProjection, String> {
        if params.path.trim().is_empty() {
            return Err("path is required".into());
        }
        if params.content.len() > 2 * 1024 * 1024 {
            return Err("workspace edit exceeds the 2 MiB desktop limit".into());
        }
        let response = self
            .auth(
                self.http
                    .put(self.url("workspace/file"))
                    .header("content-type", "application/json")
                    .json(&serde_json::json!({"path": params.path, "content": params.content})),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let body = response.text().await.map_err(|error| error.to_string())?;
        if !status.is_success() {
            return Err(format!("Company OS returned HTTP {}", status.as_u16()));
        }
        let value: Value = serde_json::from_str(&body).map_err(|error| error.to_string())?;
        let receipt_id = value
            .get("receipt_id")
            .or_else(|| value.get("receiptId"))
            .or_else(|| value.get("intent_id"))
            .or_else(|| value.get("intentId"))
            .and_then(Value::as_str)
            .ok_or_else(|| "Company OS write did not return a receipt id".to_owned())?;
        Ok(WorkspaceEditReceiptProjection {
            schema: WORKSPACE_EDIT_RECEIPT_SCHEMA.to_owned(),
            company_id: self.config.company_id.clone(),
            receipt_id: sanitize_public_text(receipt_id),
            intent_id: value
                .get("intent_id")
                .or_else(|| value.get("intentId"))
                .and_then(Value::as_str)
                .map(sanitize_public_text),
            path: string_field(&value, "path").unwrap_or_else(|| params.path.clone()),
            byte_len: value
                .get("byte_len")
                .or_else(|| value.get("byteLen"))
                .and_then(Value::as_u64)
                .unwrap_or(params.content.len() as u64),
            status: "committed".into(),
            summary: "Company OS committed the workspace edit and recorded a receipt.".into(),
        })
    }

    async fn accept_follow_up(&self, params: &FollowUpParams) -> Result<Value, String> {
        let follow_up_id = params.follow_up_id.trim();
        let task_id = params.task_id.trim();
        let title = sanitize_public_text(params.title.trim());
        if follow_up_id.is_empty() || task_id.is_empty() || title.is_empty() {
            return Err("follow-up id, task id, and title are required".to_owned());
        }
        // Stigmergic notes are the task/action boundary exposed by Company OS:
        // accepting a chip records operator intent in the canonical ledger and
        // returns its governance receipt. The desktop never mutates a local
        // task board or treats the recommendation as authoritative.
        let response = self
            .auth(
                self.http
                    .post(self.task_note_url(task_id))
                    .header("content-type", "application/json")
                    .json(&accepted_follow_up_payload(follow_up_id, &title)),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let body = response.text().await.map_err(|error| error.to_string())?;
        if !status.is_success() {
            return Err(format!("Company OS returned HTTP {}", status.as_u16()));
        }
        let value: Value = serde_json::from_str(&body).map_err(|error| error.to_string())?;
        let receipt_id = value
            .get("receipt_id")
            .or_else(|| value.get("receiptId"))
            .or_else(|| value.get("intent_id"))
            .or_else(|| value.get("intentId"))
            .and_then(Value::as_str)
            .map(sanitize_public_text)
            .unwrap_or_else(|| "recorded".to_owned());
        Ok(serde_json::json!({
            "accepted": true,
            "followUpId": follow_up_id,
            "taskId": task_id,
            "receiptId": receipt_id,
            "status": "recorded",
        }))
    }

    async fn decide_pulse(&self, params: &PulseDecisionParams) -> Result<Value, String> {
        let opportunity_id = params.opportunity_id.trim();
        let decision = params.decision.trim().to_ascii_lowercase();
        if opportunity_id.is_empty() {
            return Err("Pulse opportunity id is required".to_owned());
        }
        if !matches!(decision.as_str(), "accept" | "dismiss") {
            return Err("Pulse decision must be accept or dismiss".to_owned());
        }
        if params.note.as_deref().unwrap_or_default().chars().count() > 1000 {
            return Err("Pulse decision note is too long".to_owned());
        }

        let response = self
            .auth(
                self.http
                    .post(self.url(&format!(
                        "intelligence/outcome-radar/{}/decision",
                        urlencoding(opportunity_id)
                    )))
                    .header("content-type", "application/json")
                    .json(&serde_json::json!({
                        "decision": decision,
                        "note": params.note.as_deref().unwrap_or_default()
                    })),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let body = response.text().await.map_err(|error| error.to_string())?;
        let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        if !status.is_success() {
            let detail = value
                .get("error")
                .and_then(Value::as_str)
                .map(sanitize_public_text)
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            return Err(format!("Pulse decision failed: {detail}"));
        }
        let task_id = value
            .get("task_id")
            .or_else(|| value.get("taskId"))
            .and_then(Value::as_str)
            .map(sanitize_public_text);
        if decision == "accept" && task_id.is_none() {
            return Err("Pulse acceptance returned no task id".to_owned());
        }
        Ok(serde_json::json!({
            "decision": decision,
            "opportunityId": opportunity_id,
            "taskId": task_id,
            "receiptId": value
                .get("decision_receipt_id")
                .or_else(|| value.get("decisionReceiptId"))
                .and_then(Value::as_str)
                .map(sanitize_public_text)
                .unwrap_or_else(|| "recorded".to_owned())
        }))
    }

    async fn inbox(&self) -> Result<Value, String> {
        let response = self
            .get("workflow-approvals?status=pending&limit=200")
            .await?;
        inbox_projection(&self.config.company_id, &response)
    }

    async fn home(&self, params: &HomeParams) -> Result<CompanyHomeProjection, String> {
        let (goals, tasks, activity, recommendations) = tokio::join!(
            self.get("goals"),
            self.get("tasks?limit=100"),
            self.activity_value(params.chat_id.as_deref(), 50),
            self.get("flywheel/recommendations?limit=8"),
        );
        let (goals, tasks, activity) = (goals?, tasks?, activity?);
        let recommendations = recommendations.unwrap_or(Value::Null);
        let goals = parse_goals(&goals, &self.config.company_id);
        let tasks = parse_tasks(&tasks, &self.config.company_id);
        let activity_rows = parse_activity(&activity);
        let follow_ups = parse_follow_ups(&recommendations);
        Ok(CompanyHomeProjection {
            schema: COMPANY_HOME_SCHEMA.into(),
            company_id: self.config.company_id.clone(),
            goals,
            tasks,
            follow_ups,
            activity: activity_rows,
            memory: None,
        })
    }

    async fn operational_health(&self) -> Result<Value, String> {
        let value = self.get("operational-health?window=24h").await?;
        if value.get("schema").and_then(Value::as_str)
            != Some("hsm.company_os.operational_health.v1")
            || value.get("company_id").and_then(Value::as_str)
                != Some(self.config.company_id.as_str())
        {
            return Err("Company OS operational health response is invalid".to_owned());
        }
        Ok(value)
    }

    async fn pulse(&self, params: &PulseParams) -> Result<CompanyPulseProjection, String> {
        let limit = params.limit.unwrap_or(6).clamp(1, 12);
        let value = self
            .get(&format!("intelligence/outcome-radar?limit={limit}"))
            .await?;
        let mut pulse: CompanyPulseProjection = serde_json::from_value(value)
            .map_err(|error| format!("invalid Company OS Pulse JSON: {error}"))?;
        if pulse.schema != COMPANY_PULSE_SCHEMA {
            return Err(format!(
                "unsupported Company OS Pulse schema: {}",
                pulse.schema
            ));
        }
        if pulse.company_id != self.config.company_id {
            return Err("Company OS Pulse belongs to a different company".to_owned());
        }
        for opportunity in &mut pulse.opportunities {
            opportunity.id = sanitize_public_text(&opportunity.id);
            opportunity.kind = sanitize_public_text(&opportunity.kind);
            opportunity.title = sanitize_public_text(&opportunity.title);
            opportunity.summary = sanitize_public_text(&opportunity.summary);
            opportunity.source = sanitize_public_text(&opportunity.source);
            opportunity.next_action = sanitize_public_text(&opportunity.next_action);
            opportunity.owner_persona = opportunity
                .owner_persona
                .as_deref()
                .map(sanitize_public_text);
            opportunity.evidence_refs = opportunity
                .evidence_refs
                .iter()
                .map(|evidence| sanitize_public_text(evidence))
                .collect();
            for factor in [
                &mut opportunity.ranking_factors.impact,
                &mut opportunity.ranking_factors.urgency,
                &mut opportunity.ranking_factors.confidence,
                &mut opportunity.ranking_factors.effort,
                &mut opportunity.ranking_factors.risk,
            ] {
                *factor = if factor.is_finite() {
                    factor.clamp(0.0, 1.0)
                } else {
                    0.0
                };
            }
        }
        pulse.summary.source_families = pulse
            .summary
            .source_families
            .iter()
            .map(|source| sanitize_public_text(source))
            .collect();
        Ok(pulse)
    }

    async fn agents(&self, params: &AgentsParams) -> Result<CompanyAgentsProjection, String> {
        let limit = roster_limit(params.limit);
        let value = self.get(&format!("agents?limit={limit}")).await?;
        Ok(CompanyAgentsProjection {
            schema: COMPANY_AGENTS_SCHEMA.into(),
            company_id: self.config.company_id.clone(),
            agents: parse_agents(&value, &self.config.company_id),
        })
    }

    async fn skills(&self) -> Result<CompanySkillsProjection, String> {
        let value = self.get("skills").await?;
        Ok(CompanySkillsProjection {
            schema: COMPANY_SKILLS_SCHEMA.into(),
            company_id: self.config.company_id.clone(),
            skills: parse_skills(&value, &self.config.company_id),
        })
    }

    async fn connectors(&self) -> Result<CompanyConnectorsProjection, String> {
        let (catalog, accounts) = tokio::try_join!(
            self.get("connectors/catalog"),
            self.get("connector-accounts"),
        )?;
        let summary = catalog.get("summary").unwrap_or(&Value::Null);
        Ok(CompanyConnectorsProjection {
            schema: COMPANY_CONNECTORS_SCHEMA.into(),
            company_id: self.config.company_id.clone(),
            connectors: parse_connectors(&catalog),
            accounts: parse_connector_accounts(&accounts),
            active_sessions: summary
                .get("active_sessions")
                .and_then(Value::as_i64)
                .unwrap_or_default(),
            active_triggers: summary
                .get("active_triggers")
                .and_then(Value::as_i64)
                .unwrap_or_default(),
            mcp_gateway_configured: summary
                .get("mcp_gateway_url")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty()),
        })
    }

    async fn executor_connect_url(
        &self,
        params: &ExecutorConnectUrlParams,
    ) -> Result<Value, String> {
        let namespace = validate_executor_namespace(&params.namespace)?;
        let mut suffix = format!(
            "connectors/executor/connect-url?namespace={}",
            urlencoding(namespace)
        );
        if let Some(integration_slug) = params
            .integration_slug
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let integration_slug = validate_executor_namespace(integration_slug)?;
            suffix.push_str("&integration_slug=");
            suffix.push_str(&urlencoding(integration_slug));
        }
        if let Some(display_name) = params
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let display_name = validate_executor_display_name(display_name)?;
            suffix.push_str("&display_name=");
            suffix.push_str(&urlencoding(display_name));
        }

        let value = self
            .auth(self.http.get(self.global_url(&suffix)))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = value.status();
        let body = value.text().await.map_err(|error| error.to_string())?;
        if !status.is_success() {
            return Err(format!("Company OS returned HTTP {}", status.as_u16()));
        }
        let value: Value = serde_json::from_str(&body)
            .map_err(|error| format!("invalid Company OS Executor JSON: {error}"))?;
        let connect_url = value
            .get("connect_url")
            .or_else(|| value.get("connectUrl"))
            .and_then(Value::as_str)
            .ok_or_else(|| "Company OS returned no Executor connect URL".to_owned())?;
        let connect_url = validate_executor_browser_url(connect_url)?;
        let executor_url = value
            .get("executor_url")
            .or_else(|| value.get("executorUrl"))
            .and_then(Value::as_str)
            .map(validate_executor_browser_url)
            .transpose()?
            .unwrap_or_else(|| executor_origin(&connect_url));
        if executor_origin(&connect_url) != executor_url {
            return Err("Company OS returned a connect URL for a different Executor origin".into());
        }

        let browser_url = reqwest::Url::parse(&connect_url).map_err(|_| "invalid Executor URL")?;
        if browser_url.path() == "/"
            && browser_url
                .query_pairs()
                .all(|(key, _)| matches!(key.as_ref(), "namespace" | "display_name"))
        {
            // Probe only the public landing page, without company credentials
            // or the handoff query. Legacy one-time handoff routes are never
            // consumed here, and redirects remain the browser's responsibility.
            let browser_http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(3))
                .build()
                .map_err(|_| "executor_browser_setup_unavailable")?;
            let response = browser_http
                .get(format!("{executor_url}/"))
                .send()
                .await
                .map_err(|_| "executor_browser_setup_unavailable")?;
            if matches!(response.status().as_u16(), 404 | 410)
                || response.status().is_server_error()
            {
                return Err("executor_browser_setup_unavailable".into());
            }
        }

        let mut handoff = serde_json::json!({
            "namespace": namespace,
            "displayName": params
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(sanitize_public_text),
            "connectUrl": connect_url,
            "executorUrl": executor_url,
        });
        // The current endpoint only prepares browser navigation. Older servers
        // may include a baseline, but its absence says nothing about accounts.
        if let Some(count) = value
            .get("connection_count")
            .or_else(|| value.get("connectionCount"))
            .and_then(Value::as_u64)
        {
            handoff["connectionCount"] = count.into();
        }
        Ok(handoff)
    }

    async fn executor_connections(
        &self,
        params: &ExecutorConnectionsParams,
    ) -> Result<Value, String> {
        let integration = validate_executor_namespace(&params.integration)?;
        let suffix = format!(
            "connectors/executor/connections?integration={}",
            urlencoding(integration)
        );
        let response = self
            .auth(self.http.get(self.global_url(&suffix)))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let body = response.text().await.map_err(|error| error.to_string())?;
        if !status.is_success() {
            return Err(format!("Company OS returned HTTP {}", status.as_u16()));
        }
        let value: Value = serde_json::from_str(&body)
            .map_err(|error| format!("invalid Company OS Executor JSON: {error}"))?;
        let returned_integration = value
            .get("integration")
            .and_then(Value::as_str)
            .ok_or_else(|| "Company OS returned no Executor integration".to_owned())?;
        if returned_integration != integration {
            return Err("Company OS returned a different Executor integration".to_owned());
        }
        let connection_count = value
            .get("connection_count")
            .or_else(|| value.get("connectionCount"))
            .and_then(Value::as_u64)
            .ok_or_else(|| "Company OS returned no Executor connection count".to_owned())?;
        Ok(serde_json::json!({
            "integration": integration,
            "connectionCount": connection_count,
        }))
    }

    async fn sync_executor_connector(&self, params: &ExecutorSyncParams) -> Result<Value, String> {
        let namespace = validate_executor_namespace(&params.namespace)?;
        let response = self
            .auth(
                self.http
                    .post(self.url("connectors/executor/sync"))
                    .header("content-type", "application/json")
                    .json(&serde_json::json!({
                        "sync_tools": params.sync_tools,
                        "namespaces": [namespace],
                    })),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let text = response.text().await.map_err(|error| error.to_string())?;
        if let Some(failure) = mutation_failure(status, &text) {
            return Err(format!("Executor connection sync failed: {failure}"));
        }
        let sync_value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("invalid Company OS Executor sync JSON: {error}"))?;
        let projection = self.connectors().await?;

        Ok(serde_json::json!({
            "synced": true,
            "namespace": namespace,
            "sync": public_executor_sync_summary(&sync_value),
            "projection": projection,
        }))
    }

    async fn workflows(
        &self,
        params: &WorkflowDashboardParams,
    ) -> Result<CompanyWorkflowDashboardProjection, String> {
        let limit = params.limit.unwrap_or(50).clamp(1, 100);
        let runs = self.get(&format!("agent-runs?limit={limit}")).await?;
        let requested = params
            .selected_run_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if let Some(run_id) = requested {
            uuid::Uuid::parse_str(run_id)
                .map_err(|_| "selected run id is not a Company OS run UUID".to_owned())?;
        }
        let selected_run_id = requested.map(str::to_owned).or_else(|| {
            rows(&runs, "runs")
                .first()
                .and_then(|run| string_field(run, "id"))
        });
        let story = match selected_run_id.as_deref() {
            Some(run_id) => {
                let response = self
                    .get_response(&format!("agent-runs/{run_id}/story"))
                    .await?;
                // The catalog is separately authorized. A failed story query
                // must not erase it or leave old approval actions in the UI.
                if response.status().is_server_error() {
                    None
                } else {
                    Some(Self::read_json_response(response).await?)
                }
            }
            None => None,
        };
        crate::company_workflow_story::project_dashboard(
            &self.config.company_id,
            &runs,
            story.as_ref(),
            selected_run_id.as_deref(),
        )
    }

    async fn decide_workflow_approval(
        &self,
        params: &WorkflowApprovalDecisionParams,
    ) -> Result<CompanyWorkflowDashboardProjection, String> {
        // Validate the entire mutation locally before constructing or sending
        // a request. Company OS remains the authority and repeats all policy
        // checks server-side.
        let (approval_id, decision) = validate_workflow_decision(params)?;
        let response = self
            .auth(
                self.http
                    .post(self.url(&format!("workflow-approvals/{approval_id}/decision")))
                    .header("content-type", "application/json")
                    .json(&serde_json::json!({
                        "decision": decision,
                        "request_digest": params.request_digest,
                        "presentation_digest": params.presentation_digest,
                        "subject_digest": params.subject_digest,
                        "presentation_revision": params.presentation_revision,
                        "source_channel": params.source_channel,
                        "idempotency_key": params.idempotency_key,
                    })),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let text = response.text().await.map_err(|error| error.to_string())?;
        if let Some(failure) = mutation_failure(status, &text) {
            return Err(failure);
        }
        self.workflows(&WorkflowDashboardParams {
            selected_run_id: params.selected_run_id.clone(),
            limit: Some(50),
        })
        .await
    }

    async fn patch_agent_skills(
        &self,
        params: &PatchAgentSkillsParams,
    ) -> Result<CompanyAgentProjection, String> {
        let agent_id = uuid::Uuid::parse_str(params.agent_id.trim())
            .map_err(|_| "agent id is not a Company OS agent UUID".to_owned())?;
        let mut seen = std::collections::HashSet::new();
        let skill_refs: Vec<String> = params
            .skill_refs
            .iter()
            .map(|skill_ref| skill_ref.trim())
            .filter(|skill_ref| !skill_ref.is_empty())
            .filter(|skill_ref| seen.insert(skill_ref.to_ascii_lowercase()))
            .map(str::to_owned)
            .collect();
        if skill_refs.len() > 256
            || skill_refs
                .iter()
                .any(|skill_ref| skill_ref.len() > 192 || skill_ref.chars().any(char::is_control))
        {
            return Err("skill refs exceed the Company OS assignment limits".to_owned());
        }
        let response = self
            .auth(
                self.http
                    .patch(self.url(&format!("agents/{agent_id}")))
                    .header("content-type", "application/json")
                    .json(&serde_json::json!({ "skill_refs": skill_refs })),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let text = response.text().await.map_err(|error| error.to_string())?;
        if let Some(failure) = mutation_failure(status, &text) {
            return Err(failure);
        }
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("invalid Company OS JSON: {error}"))?;
        value
            .get("agent")
            .and_then(|row| parse_agent_row(row, &self.config.company_id))
            .ok_or_else(|| "Company OS did not return the updated agent".to_owned())
    }

    async fn patch_agent(
        &self,
        params: &PatchAgentParams,
    ) -> Result<CompanyAgentProjection, String> {
        let agent_id = uuid::Uuid::parse_str(params.agent_id.trim())
            .map_err(|_| "agent id is not a Company OS agent UUID".to_owned())?;
        let body = patch_agent_body(params)?;
        let response = self
            .auth(
                self.http
                    .patch(self.url(&format!("agents/{agent_id}")))
                    .header("content-type", "application/json")
                    .json(&body),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let text = response.text().await.map_err(|error| error.to_string())?;
        if let Some(failure) = mutation_failure(status, &text) {
            return Err(failure);
        }
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("invalid Company OS JSON: {error}"))?;
        value
            .get("agent")
            .and_then(|row| parse_agent_row(row, &self.config.company_id))
            .ok_or_else(|| "Company OS did not return the updated agent".to_owned())
    }

    async fn create_agent(
        &self,
        params: &CreateAgentParams,
    ) -> Result<CompanyAgentProjection, String> {
        let name = params.name.trim();
        if !valid_roster_name(name) {
            return Err(
                "name must be 1–128 characters: letters, digits, underscore, hyphen only".into(),
            );
        }
        let mut body = serde_json::Map::new();
        body.insert("name".into(), Value::String(name.to_owned()));
        if let Some(title) = params
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            body.insert("title".into(), Value::String(title.to_owned()));
        }
        if let Some(briefing) = params
            .briefing
            .as_deref()
            .map(str::trim_end)
            .filter(|b| !b.trim().is_empty())
        {
            body.insert("briefing".into(), Value::String(briefing.to_owned()));
        }
        if let Some(role) = params
            .role
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
        {
            body.insert("role".into(), Value::String(role.to_owned()));
        }
        let response = self
            .auth(
                self.http
                    .post(self.url("agents"))
                    .header("content-type", "application/json")
                    .json(&Value::Object(body)),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let text = response.text().await.map_err(|error| error.to_string())?;
        if let Some(failure) = mutation_failure(status, &text) {
            return Err(failure);
        }
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("invalid Company OS JSON: {error}"))?;
        value
            .get("agent")
            .and_then(|row| parse_agent_row(row, &self.config.company_id))
            .ok_or_else(|| "Company OS did not return the created agent".to_owned())
    }

    async fn delete_agent(&self, params: &DeleteAgentParams) -> Result<Value, String> {
        let agent_id = uuid::Uuid::parse_str(params.agent_id.trim())
            .map_err(|_| "agent id is not a Company OS agent UUID".to_owned())?;
        let response = self
            .auth(self.http.delete(self.url(&format!("agents/{agent_id}"))))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let text = response.text().await.map_err(|error| error.to_string())?;
        if let Some(failure) = mutation_failure(status, &text) {
            return Err(failure);
        }
        Ok(serde_json::json!({ "deleted": true, "agentId": agent_id.to_string() }))
    }

    async fn mcp_registry(&self) -> Result<Value, String> {
        self.get("connectors/registry").await
    }

    async fn add_connector(&self, params: &AddConnectorParams) -> Result<Value, String> {
        let connector_key = validate_connector_key(&params.connector_key)?;
        let label = sanitize_public_text(params.label.trim());
        if label.is_empty() {
            return Err("label is required".to_owned());
        }
        let endpoint_url = params
            .endpoint_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let command = params
            .command
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let (transport, endpoint_url, command) = match (endpoint_url, command) {
            (Some(_), Some(_)) => {
                return Err("give either an endpoint URL or a stdio command, not both".to_owned());
            }
            (None, None) => return Err("an endpoint URL or a stdio command is required".to_owned()),
            (Some(url), None) => ("http", Some(validate_mcp_endpoint(url)?), None),
            (None, Some(cmd)) => ("stdio", None, Some(validate_stdio_command(cmd)?)),
        };
        let auth_mode = params
            .auth_mode
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("none")
            .to_ascii_lowercase();
        if !matches!(auth_mode.as_str(), "none" | "bearer" | "api_key" | "oauth2") {
            return Err("authMode must be none, bearer, api_key, or oauth2".to_owned());
        }
        let credential_ref = params
            .credential_ref
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(validate_credential_ref)
            .transpose()?;
        let executor_namespace = params
            .executor_namespace
            .as_deref()
            .map(validate_executor_namespace)
            .transpose()?;
        if matches!(auth_mode.as_str(), "bearer" | "api_key") && credential_ref.is_none() {
            return Err("a credential reference is required for bearer or api_key auth".to_owned());
        }
        if auth_mode == "oauth2" && executor_namespace.is_none() {
            return Err("oauth2 requires an Executor namespace".to_owned());
        }

        let mut body = serde_json::Map::new();
        body.insert("connector_key".into(), Value::String(connector_key));
        body.insert("label".into(), Value::String(label));
        body.insert("transport".into(), Value::String(transport.to_owned()));
        if let Some(endpoint_url) = endpoint_url {
            body.insert("endpoint_url".into(), Value::String(endpoint_url));
        }
        if let Some(command) = command {
            body.insert("command".into(), Value::String(command));
            let args: Vec<Value> = params
                .args
                .as_ref()
                .map(|args| {
                    args.iter()
                        .map(|arg| arg.trim())
                        .filter(|arg| !arg.is_empty())
                        .map(|arg| Value::String(arg.to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            body.insert("args".into(), Value::Array(args));
            let mut env_refs = Vec::new();
            for reference in params.env_refs.iter().flatten() {
                env_refs.push(Value::String(validate_credential_ref(reference)?));
            }
            body.insert("env_refs".into(), Value::Array(env_refs));
        }
        if let Some(protocol_version) = params
            .protocol_version
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body.insert(
                "protocol_version".into(),
                Value::String(validate_protocol_version(protocol_version)?),
            );
        }
        body.insert("auth_mode".into(), Value::String(auth_mode));
        if let Some(auth_header) = params
            .auth_header
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body.insert(
                "auth_header".into(),
                Value::String(sanitize_public_text(auth_header)),
            );
        }
        if let Some(credential_ref) = credential_ref {
            body.insert("credential_ref".into(), Value::String(credential_ref));
        }
        if let Some(executor_namespace) = executor_namespace {
            body.insert(
                "executor_namespace".into(),
                Value::String(executor_namespace.to_owned()),
            );
        }
        if let Some(scopes) = params.scopes.as_ref() {
            let scopes: Vec<Value> = scopes
                .iter()
                .map(|scope| scope.trim())
                .filter(|scope| !scope.is_empty())
                .map(|scope| Value::String(sanitize_public_text(scope)))
                .collect();
            body.insert("scopes".into(), Value::Array(scopes));
        }
        if let Some(notes) = params
            .notes
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body.insert("notes".into(), Value::String(sanitize_public_text(notes)));
        }

        self.post_company_json("connectors/registry", Value::Object(body))
            .await
    }

    async fn search_mcp_directory(
        &self,
        params: &SearchMcpDirectoryParams,
    ) -> Result<Value, String> {
        let mut suffix = "connectors/registry/directory".to_owned();
        if let Some(query) = params
            .query
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if query.len() > 200 {
                return Err("search query is too long".to_owned());
            }
            suffix.push_str("?q=");
            suffix.push_str(&urlencoding(query));
        }
        self.get(&suffix).await
    }

    async fn install_mcp_connector(
        &self,
        params: &InstallMcpConnectorParams,
    ) -> Result<Value, String> {
        let registry_name = params.registry_name.trim();
        if registry_name.is_empty() || registry_name.len() > 400 {
            return Err("registryName is required".to_owned());
        }
        let mut body = serde_json::Map::new();
        body.insert(
            "registry_name".into(),
            Value::String(registry_name.to_owned()),
        );
        if let Some(connector_key) = params
            .connector_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body.insert(
                "connector_key".into(),
                Value::String(validate_connector_key(connector_key)?),
            );
        }
        if let Some(credential_ref) = params
            .credential_ref
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body.insert(
                "credential_ref".into(),
                Value::String(validate_credential_ref(credential_ref)?),
            );
        }
        if let Some(protocol_version) = params
            .protocol_version
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body.insert(
                "protocol_version".into(),
                Value::String(validate_protocol_version(protocol_version)?),
            );
        }
        self.post_company_json("connectors/registry/install", Value::Object(body))
            .await
    }

    async fn trust_mcp_connector(&self, params: &TrustMcpConnectorParams) -> Result<Value, String> {
        let connector_key = validate_connector_key(&params.connector_key)?;
        let source_digest = params.source_digest.trim();
        let valid_digest = source_digest.len() == 71
            && source_digest.starts_with("sha256:")
            && source_digest[7..]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit());
        if !valid_digest {
            return Err("sourceDigest must be a SHA-256 digest".to_owned());
        }
        self.post_company_json(
            &format!("connectors/registry/{connector_key}/trust"),
            serde_json::json!({"source_digest":source_digest}),
        )
        .await
    }

    async fn authenticate_mcp_connector(
        &self,
        params: &ConnectorLifecycleParams,
    ) -> Result<Value, String> {
        let connector_key = validate_connector_key(&params.connector_key)?;
        self.post_company_json(
            &format!("connectors/registry/{connector_key}/authenticate"),
            Value::Object(serde_json::Map::new()),
        )
        .await
    }

    async fn connect_mcp_connector(
        &self,
        params: &ConnectorLifecycleParams,
    ) -> Result<Value, String> {
        let connector_key = validate_connector_key(&params.connector_key)?;
        self.post_company_json(
            &format!("connectors/registry/{connector_key}/connect"),
            Value::Object(serde_json::Map::new()),
        )
        .await
    }

    async fn discover_mcp_tools(&self, params: &DiscoverMcpToolsParams) -> Result<Value, String> {
        let connector_key = validate_connector_key(&params.connector_key)?;
        self.post_company_json(
            &format!("connectors/registry/{connector_key}/discover"),
            Value::Object(serde_json::Map::new()),
        )
        .await
    }

    async fn promote_mcp_tool(&self, params: &PromoteMcpToolParams) -> Result<Value, String> {
        let connector_key = validate_connector_key(&params.connector_key)?;
        let tool_name = params.tool_name.trim();
        if tool_name.is_empty() || tool_name.len() > 200 || tool_name.contains('/') {
            return Err("toolName must be the discovered tool name".to_owned());
        }
        let governance_state = params.governance_state.trim().to_ascii_lowercase();
        if !matches!(
            governance_state.as_str(),
            "promoted" | "blocked" | "unvetted"
        ) {
            return Err("governanceState must be promoted, blocked, or unvetted".to_owned());
        }
        let mut body = serde_json::Map::new();
        body.insert(
            "governance_state".into(),
            Value::String(governance_state.clone()),
        );
        if let Some(effect_class) = params
            .effect_class
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let effect_class = effect_class.to_ascii_lowercase();
            if !matches!(
                effect_class.as_str(),
                "propose_only" | "read_only" | "effectful"
            ) {
                return Err("effectClass must be propose_only, read_only, or effectful".to_owned());
            }
            body.insert("effect_class".into(), Value::String(effect_class));
        }
        self.post_company_json(
            &format!(
                "connectors/registry/{connector_key}/tools/{}/promote",
                urlencoding(tool_name)
            ),
            Value::Object(body),
        )
        .await
    }

    /// POSTs one JSON body to a company-scoped Company OS route.
    async fn post_company_json(&self, suffix: &str, body: Value) -> Result<Value, String> {
        let mut response = self
            .auth(
                self.http
                    .post(self.url(suffix))
                    .header("content-type", "application/json")
                    .json(&body),
            )
            .send()
            .await
            .map_err(|error| error.to_string())?;
        // A 401 can mean the short-lived principal needs renewal. A 403 is an
        // authenticated authorization refusal; renewing it only obscures the
        // server's permission decision.
        if response.status().as_u16() == 401 {
            let binding = CompanyOsBinding::from_environment()?
                .ensure_current()
                .await?;
            if binding.company_id != self.config.company_id {
                return Err("Company OS access renewal changed the selected company".into());
            }
            response = self
                .http
                .post(self.url(suffix))
                .bearer_auth(&binding.api_bearer_token)
                .header(PRINCIPAL_TOKEN_HEADER, &binding.principal_token)
                .json(&body)
                .send()
                .await
                .map_err(|error| error.to_string())?;
        }
        let status = response.status();
        let text = response.text().await.map_err(|error| error.to_string())?;
        if let Some(failure) = mutation_failure(status, &text) {
            return Err(failure);
        }
        serde_json::from_str(&text).map_err(|error| format!("invalid Company OS JSON: {error}"))
    }

    async fn activity_value(&self, chat_id: Option<&str>, limit: usize) -> Result<Value, String> {
        let mut value = self.get("governance/events").await?;
        if let Some(events) = value.get_mut("events").and_then(Value::as_array_mut) {
            filter_activity_events(events, chat_id, limit);
        }
        Ok(value)
    }

    async fn activity(&self, params: &ActivityParams) -> Result<Vec<ActivityProjection>, String> {
        let value = self
            .activity_value(params.chat_id.as_deref(), params.limit.unwrap_or(50))
            .await?;
        Ok(parse_activity(&value))
    }
}

fn parse_debug_uuid(value: &str, label: &str) -> Result<uuid::Uuid, String> {
    uuid::Uuid::parse_str(value.trim()).map_err(|_| format!("{label} must be a UUID"))
}

fn validate_relative_workspace_path(value: &str) -> Result<String, String> {
    let path = value.trim().replace('\\', "/");
    if path.len() > 1_024 || path.chars().any(char::is_control) {
        return Err("workspace path is invalid".into());
    }
    if path.starts_with('/')
        || path.split('/').any(|component| component == "..")
        || path.contains("://")
    {
        return Err("workspace path must be a relative workspace path".into());
    }
    Ok(path.trim_matches('/').to_owned())
}

fn public_workspace_listing_projection(
    value: &Value,
    expected_company_id: &str,
) -> Result<Value, String> {
    let path = value
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "Company OS workspace listing is missing its path".to_owned())?;
    let path = validate_relative_workspace_path(path)?;
    let source_entries = value
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| "Company OS workspace listing is missing entries".to_owned())?;
    if source_entries.len() > 800 {
        return Err("Company OS workspace listing exceeds the 800-entry limit".into());
    }
    let mut entries = Vec::with_capacity(source_entries.len());
    for source in source_entries {
        let name = source
            .get("name")
            .and_then(Value::as_str)
            .map(sanitize_public_text)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| "Company OS workspace entry is missing its name".to_owned())?;
        let entry_path = source
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| "Company OS workspace entry is missing its path".to_owned())?;
        let entry_path = validate_relative_workspace_path(entry_path)?;
        let kind = source
            .get("kind")
            .and_then(Value::as_str)
            .filter(|kind| matches!(*kind, "file" | "dir"))
            .ok_or_else(|| "Company OS workspace entry has an invalid kind".to_owned())?;
        entries.push(serde_json::json!({
            "name": name,
            "path": entry_path,
            "kind": kind,
            "sizeBytes": source.get("size_bytes").and_then(Value::as_u64),
            "modifiedAt": source
                .get("modified_at")
                .and_then(Value::as_str)
                .map(sanitize_public_text),
        }));
    }
    Ok(serde_json::json!({
        "schema": "hsm.company_os.workspace_listing.v1",
        "companyId": expected_company_id,
        "path": path,
        "truncated": source_entries.len() == 800,
        "entries": entries,
    }))
}

fn public_run_debug_projection(
    value: Value,
    expected_company_id: &str,
    expected_run_id: &str,
    kind: &str,
    expected_schema: &str,
) -> Result<Value, String> {
    if value.get("schema").and_then(Value::as_str) != Some(expected_schema) {
        return Err("Company OS returned unsupported run-debug evidence".into());
    }

    let company_id = value
        .pointer("/scope/company_id")
        .or_else(|| value.get("company_id"))
        .and_then(Value::as_str);
    if company_id.is_some_and(|company_id| company_id != expected_company_id) {
        return Err("Company OS returned run-debug evidence for another company".into());
    }
    let run_id = value
        .pointer("/scope/run_id")
        .or_else(|| value.pointer("/run/id"))
        .or_else(|| value.get("run_id"))
        .or_else(|| value.pointer("/source/run_id"))
        .and_then(Value::as_str);
    if run_id.is_some_and(|run_id| run_id != expected_run_id) {
        return Err("Company OS returned run-debug evidence for another run".into());
    }

    Ok(serde_json::json!({
        "schema": "hsm.company_os.desktop_run_debug_evidence.v1",
        "companyId": expected_company_id,
        "runId": expected_run_id,
        "kind": kind,
        "historyMutated": false,
        "evidence": redact_run_debug_evidence(value),
    }))
}

fn redact_run_debug_evidence(value: Value) -> Value {
    fn strip_raw_model_fields(value: Value) -> Value {
        match value {
            Value::Object(object) => Value::Object(
                object
                    .into_iter()
                    .map(|(key, value)| {
                        let normalized = key
                            .chars()
                            .filter(|character| character.is_ascii_alphanumeric())
                            .collect::<String>()
                            .to_ascii_lowercase();
                        let value = if matches!(
                            normalized.as_str(),
                            "rawprompt"
                                | "rawrequest"
                                | "rawresponse"
                                | "privatereasoning"
                                | "chainofthought"
                        ) {
                            Value::String("[REDACTED]".into())
                        } else {
                            strip_raw_model_fields(value)
                        };
                        (key, value)
                    })
                    .collect(),
            ),
            Value::Array(values) => {
                Value::Array(values.into_iter().map(strip_raw_model_fields).collect())
            }
            other => other,
        }
    }

    strip_raw_model_fields(redact_json(value))
}

fn public_trace_query_projection(
    value: &Value,
    expected_company_id: &str,
) -> Result<Value, String> {
    const SCHEMA: &str = "hsm.company_os.trace_query.v1";
    const SOURCE: &str = "otel-v1-apm-span-*";

    if value.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return Err("Company OS returned an unsupported trace projection".to_owned());
    }
    if value.get("company_id").and_then(Value::as_str) != Some(expected_company_id) {
        return Err("Company OS returned a trace projection for another company".to_owned());
    }
    if value.get("source").and_then(Value::as_str) != Some(SOURCE) {
        return Err("Company OS returned an unsupported trace source".to_owned());
    }
    let limit = value
        .get("limit")
        .and_then(Value::as_u64)
        .filter(|limit| (1..=200).contains(limit))
        .ok_or_else(|| "Company OS returned an invalid trace limit".to_owned())?;
    let columns = value
        .get("columns")
        .and_then(Value::as_array)
        .filter(|columns| columns.len() <= 64)
        .cloned()
        .ok_or_else(|| "Company OS returned invalid trace columns".to_owned())?;
    let rows = value
        .get("rows")
        .and_then(Value::as_array)
        .filter(|rows| rows.len() <= limit as usize && rows.len() <= 200)
        .cloned()
        .ok_or_else(|| "Company OS returned an unbounded trace result".to_owned())?;
    let observed_at = value
        .get("observed_at")
        .and_then(Value::as_str)
        .ok_or_else(|| "Company OS returned no trace observation time".to_owned())?;

    Ok(serde_json::json!({
        "schema": SCHEMA,
        "companyId": expected_company_id,
        "source": SOURCE,
        "limit": limit,
        "rowCount": rows.len(),
        "total": value.get("total").and_then(Value::as_u64),
        "truncated": value.get("truncated").and_then(Value::as_bool).unwrap_or(false),
        "observedAt": observed_at,
        "columns": columns,
        "rows": rows,
    }))
}

fn trace_stream_error(company_id: &str, code: &str) -> Value {
    serde_json::json!({
        "schema": "hsm.company_os.trace_stream_event.v1",
        "companyId": company_id,
        "sequence": 0,
        "observedAt": Utc::now().to_rfc3339(),
        "kind": "error",
        "errorCode": code,
    })
}

fn public_trace_stream_projection(
    value: &Value,
    expected_company_id: &str,
) -> Result<Value, String> {
    const SCHEMA: &str = "hsm.company_os.trace_stream_event.v1";
    if value.to_string().len() > 16 * 1024 {
        return Err("Company OS returned an oversized trace stream event".into());
    }
    if value.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return Err("Company OS returned an unsupported trace stream schema".into());
    }
    if value.get("company_id").and_then(Value::as_str) != Some(expected_company_id) {
        return Err("Company OS returned a trace stream event for another company".into());
    }
    let sequence = value
        .get("sequence")
        .and_then(Value::as_u64)
        .ok_or_else(|| "Company OS returned an invalid trace stream sequence".to_owned())?;
    let kind = value
        .get("kind")
        .and_then(Value::as_str)
        .filter(|kind| {
            matches!(
                *kind,
                "reset"
                    | "run_started"
                    | "span_started"
                    | "span_updated"
                    | "span_ended"
                    | "run_ended"
                    | "heartbeat"
                    | "error"
            )
        })
        .ok_or_else(|| "Company OS returned an invalid trace stream kind".to_owned())?;
    let observed_at = value
        .get("observed_at")
        .and_then(Value::as_str)
        .filter(|value| value.len() <= 64)
        .ok_or_else(|| "Company OS returned no trace stream observation time".to_owned())?;
    let optional_string = |key: &str, maximum: usize| -> Result<Option<String>, String> {
        match value.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) if text.len() <= maximum => {
                Ok(Some(sanitize_public_text(text)))
            }
            _ => Err(format!("Company OS returned an invalid trace stream {key}")),
        }
    };
    let run_id = optional_string("run_id", 36)?;
    if run_id
        .as_deref()
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_err())
    {
        return Err("Company OS returned an invalid trace stream run id".into());
    }
    let task_id = optional_string("task_id", 36)?;
    if task_id
        .as_deref()
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_err())
    {
        return Err("Company OS returned an invalid trace stream task id".into());
    }
    let trace_id = optional_string("trace_id", 32)?;
    if trace_id
        .as_deref()
        .is_some_and(|id| id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err("Company OS returned an invalid live trace id".into());
    }
    let span_id = optional_string("span_id", 16)?;
    if span_id
        .as_deref()
        .is_some_and(|id| id.len() != 16 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err("Company OS returned an invalid live span id".into());
    }
    let parent_span_id = optional_string("parent_span_id", 16)?;
    if parent_span_id
        .as_deref()
        .is_some_and(|id| id.len() != 16 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err("Company OS returned an invalid live parent span id".into());
    }
    let duration = value
        .get("duration_in_nanos")
        .and_then(Value::as_i64)
        .filter(|value| *value >= 0);

    Ok(serde_json::json!({
        "schema": SCHEMA,
        "companyId": expected_company_id,
        "sequence": sequence,
        "observedAt": observed_at,
        "kind": kind,
        "runId": run_id,
        "taskId": task_id,
        "traceId": trace_id,
        "spanId": span_id,
        "parentSpanId": parent_span_id,
        "name": optional_string("name", 120)?,
        "agentName": optional_string("agent_name", 120)?,
        "operation": optional_string("operation", 40)?,
        "status": optional_string("status", 32)?,
        "startedAt": optional_string("started_at", 64)?,
        "endedAt": optional_string("ended_at", 64)?,
        "durationInNanos": duration,
        "toolName": optional_string("tool_name", 120)?,
        "errorCode": optional_string("error_code", 120)?,
    }))
}

// The desktop gets the decision index only. The authoritative run view
// supplies the exact action and controls after a separate authenticated read.
fn inbox_projection(company: &str, response: &Value) -> Result<Value, String> {
    if response["schema"] != "hsm.company_os.workflow_approvals.v1"
        || response["company_id"] != company
    {
        return Err("Approval list does not match this workspace".into());
    }
    let now = Utc::now();
    let mut approvals = Vec::new();
    for row in response["approvals"]
        .as_array()
        .ok_or("Missing approval list")?
    {
        if row["company_id"] != company || row["status"] != "pending" {
            continue;
        }
        // The ledger can retain pending status past the deadline. A closed
        // decision window is history and cannot be acted on from this Inbox.
        if let Some(deadline) = row["expires_at"].as_str()
            && deadline.parse::<DateTime<Utc>>().is_ok_and(|at| at <= now)
        {
            continue;
        }
        let uuid = |v: &Value| {
            uuid::Uuid::parse_str(v.as_str()?)
                .ok()
                .map(|id| id.to_string())
        };
        let Some(id) = uuid(&row["id"]) else { continue };
        let label = |key: &str| row[key].as_str().map(sanitize_public_text);
        approvals.push(serde_json::json!({
            "id": id, "action": label("action_type"), "reason": label("policy_reason"),
            "risk": label("risk_level"), "runId": uuid(&row["workflow"]["run_id"]),
            "taskId": uuid(&row["workflow"]["task_id"]), "expiresAt": label("expires_at"),
        }));
    }
    Ok(serde_json::json!({
        "companyId": company, "approvals": approvals,
        "more": response["page"]["next_offset"].is_number(),
    }))
}

fn validate_workflow_decision(
    params: &WorkflowApprovalDecisionParams,
) -> Result<(uuid::Uuid, String), String> {
    let approval_id = uuid::Uuid::parse_str(params.approval_id.trim())
        .map_err(|_| "approval id is not a Company OS approval UUID".to_owned())?;
    let decision = params.decision.trim().to_ascii_lowercase();
    if !matches!(decision.as_str(), "approved" | "rejected") {
        return Err("decision must be approved or rejected".to_owned());
    }
    Ok((approval_id, decision))
}

fn urlencoding(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn validate_executor_namespace(value: &str) -> Result<&str, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("Executor namespace is required".to_owned());
    }
    if value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return Err("Executor namespace contains unsupported characters".to_owned());
    }
    Ok(value)
}

/// Connector keys address a catalog row in a URL path, so they stay in the
/// character set the server's own check constraint accepts.
fn validate_connector_key(value: &str) -> Result<String, String> {
    let value = value.trim().to_ascii_lowercase();
    if value.is_empty() {
        return Err("connectorKey is required".to_owned());
    }
    if value.len() > 64
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
        || value
            .bytes()
            .next()
            .is_some_and(|byte| !byte.is_ascii_alphanumeric())
    {
        return Err(
            "connectorKey must be lowercase letters, digits, underscore or hyphen".to_owned(),
        );
    }
    Ok(value)
}

/// An MCP endpoint the operator typed. Refused before it reaches Company OS
/// when it carries URL credentials — a password in a URL is a secret in the
/// one place everything logs.
fn validate_mcp_endpoint(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("endpointUrl is required".to_owned());
    }
    if value.len() > 2000 || value.chars().any(char::is_control) {
        return Err("endpointUrl is oversized or contains control characters".to_owned());
    }
    // Parsed the same way as the Executor handoff URL, so this crate keeps its
    // dependency surface and both seams agree on what a URL is.
    let (scheme, remainder) = value
        .split_once("://")
        .ok_or_else(|| "endpointUrl must use an HTTP scheme".to_owned())?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return Err("endpointUrl must use http or https".to_owned());
    }
    let authority = remainder
        .split(['/', '?', '#'])
        .next()
        .filter(|authority| !authority.is_empty())
        .ok_or_else(|| "endpointUrl has no host".to_owned())?;
    if authority.contains('@') || authority.contains('\\') {
        return Err("endpointUrl must carry no URL credentials or path escape".to_owned());
    }
    if let Some((host, port)) = authority.rsplit_once(':') {
        if host.is_empty() || port.is_empty() || port.parse::<u16>().is_err() {
            return Err("endpointUrl has an invalid host or port".to_owned());
        }
    }
    Ok(value.to_owned())
}

/// An MCP protocol revision is a dated version string such as `2024-11-05`.
///
/// Servers pin different revisions, and the transport offers exactly one, so a
/// mistyped value here surfaces as a negotiation refusal much later. Checking
/// the shape at the point of entry keeps that failure legible.
fn validate_protocol_version(value: &str) -> Result<String, String> {
    let value = value.trim();
    let shaped = value.len() == 10
        && value.bytes().enumerate().all(|(index, byte)| {
            if index == 4 || index == 7 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        });
    if shaped {
        Ok(value.to_owned())
    } else {
        Err("protocolVersion must be an MCP revision date such as 2024-11-05".to_owned())
    }
}

/// A stdio command is an executable, not a shell line.
///
/// The desktop refuses spaces, operators, substitutions and path escapes here
/// so a pasted shell line never reaches a spawn — the server enforces the same
/// shape, and the database refuses the row on top of that.
fn validate_stdio_command(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("command is required".to_owned());
    }
    if value.len() > 512 {
        return Err("command is too long".to_owned());
    }
    if value.contains("..") {
        return Err("command cannot contain a path escape".to_owned());
    }
    if !value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'/' | b'@' | b'+' | b'-')
    }) {
        return Err(
            "command must be an executable name or path — put flags in args, not the command"
                .to_owned(),
        );
    }
    Ok(value.to_owned())
}

/// A credential *reference* is an environment-variable name. Anything that
/// looks like a value — punctuation, whitespace, length — is refused here so a
/// pasted secret never leaves the desktop.
fn validate_credential_ref(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("credentialRef is required".to_owned());
    }
    if value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        || value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_digit())
    {
        return Err(
            "credentialRef must name an environment variable, not carry a secret value".to_owned(),
        );
    }
    Ok(value.to_owned())
}

fn validate_executor_display_name(value: &str) -> Result<&str, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("Executor display name cannot be empty".to_owned());
    }
    if value.chars().count() > 128 || value.chars().any(char::is_control) {
        return Err("Executor display name is too long or contains control characters".to_owned());
    }
    Ok(value)
}

/// Browser handoffs are deliberately constrained to the local Executor. The
/// URL comes from Company OS, but validating the returned authority here keeps
/// a compromised or misconfigured Company OS response from turning a desktop
/// connector button into an arbitrary external navigation.
fn validate_executor_browser_url(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 8 * 1024 || value.chars().any(char::is_control) {
        return Err(
            "Executor connect URL is empty, oversized, or contains control characters".into(),
        );
    }
    let (scheme, remainder) = value
        .split_once("://")
        .ok_or_else(|| "Executor connect URL must use an HTTP scheme".to_owned())?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return Err("Executor connect URL must use http or https".to_owned());
    }
    let authority = remainder
        .split(['/', '?', '#'])
        .next()
        .filter(|authority| !authority.is_empty())
        .ok_or_else(|| "Executor connect URL has no host".to_owned())?;
    if authority.contains('@') || authority.contains('\\') {
        return Err("Executor connect URL cannot contain credentials or a path escape".into());
    }
    let host = if let Some((host, port)) = authority.rsplit_once(':') {
        if port.is_empty() || port.parse::<u16>().is_err() {
            return Err("Executor connect URL has an invalid port".into());
        }
        host
    } else {
        authority
    };
    if !matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost"
    ) {
        return Err("Executor connect URL must target the local Executor".into());
    }
    Ok(value.to_owned())
}

fn executor_origin(value: &str) -> String {
    let (scheme, remainder) = value
        .split_once("://")
        .expect("executor_origin is only called after URL validation");
    let authority = remainder
        .split(['/', '?', '#'])
        .next()
        .expect("validated Executor URL always has an authority");
    format!(
        "{}://{}",
        scheme.to_ascii_lowercase(),
        authority.to_ascii_lowercase()
    )
}

fn public_executor_sync_summary(value: &Value) -> Value {
    let sync = value.get("sync").unwrap_or(value);
    let count = |snake: &str, camel: &str| {
        sync.get(snake)
            .or_else(|| sync.get(camel))
            .and_then(Value::as_u64)
            .unwrap_or_default()
    };
    let list =
        |snake: &str, camel: &str| public_string_list(sync.get(snake).or_else(|| sync.get(camel)));
    serde_json::json!({
        "toolCount": count("tool_count", "toolCount"),
        "toolsSynced": count("tools_synced", "toolsSynced"),
        "namespacesFound": list("namespaces_found", "namespacesFound"),
        "connectorsUpserted": list("connectors_upserted", "connectorsUpserted"),
        "accountsUpserted": list("accounts_upserted", "accountsUpserted"),
        "skippedNamespaces": list("skipped_namespaces", "skippedNamespaces"),
    })
}

fn parse_company_chat_thread_id(value: &str) -> Result<uuid::Uuid, String> {
    uuid::Uuid::parse_str(value.trim())
        .map_err(|_| "thread id is not a Company OS chat thread UUID".to_owned())
}

fn validate_chat_input_kind(kind: &str) -> Result<(), String> {
    if matches!(
        kind.trim(),
        "user" | "tool" | "webhook" | "timer" | "context"
    ) {
        Ok(())
    } else {
        Err("AgentChat input kind must be user, tool, webhook, timer, or context".to_owned())
    }
}

fn validate_chat_content(content: &str) -> Result<(), String> {
    if content.trim().is_empty() {
        return Err("AgentChat content is required".to_owned());
    }
    if content.len() > 256 * 1024 {
        return Err("AgentChat content exceeds the 256 KiB desktop limit".to_owned());
    }
    Ok(())
}

fn validate_idempotency_key(key: &str) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("AgentChat idempotency key is required".to_owned());
    }
    if key.len() > 256 {
        return Err("AgentChat idempotency key exceeds the 256 byte desktop limit".to_owned());
    }
    Ok(())
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .or_else(|| value.get(key.replace('_', "")))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn rows<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// The roster request must stay inside the server's 1..=500 clamp so an
/// oversized UI request cannot turn into a 4xx surprise.
fn roster_limit(requested: Option<usize>) -> usize {
    requested.unwrap_or(200).clamp(1, 500)
}

fn agent_skill_refs(row: &Value) -> Vec<String> {
    let configured = row
        .get("adapter_config")
        .or_else(|| row.get("adapterConfig"))
        .and_then(|config| config.get("paperclip"))
        .and_then(|paperclip| paperclip.get("skills"))
        .and_then(Value::as_array)
        .map(|skills| skills.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let refs: Vec<&str> = if configured.is_empty() {
        row.get("capabilities")
            .and_then(Value::as_str)
            .map(|capabilities| capabilities.split(['\n', ',', ';', '|']).collect())
            .unwrap_or_default()
    } else {
        configured
    };
    let mut seen = std::collections::HashSet::new();
    refs.into_iter()
        .map(str::trim)
        .filter(|skill_ref| !skill_ref.is_empty())
        .filter(|skill_ref| seen.insert(skill_ref.to_ascii_lowercase()))
        .take(256)
        .map(sanitize_public_text)
        .collect()
}

/// Reduce one roster row to the projection. `adapter_config` (which can carry
/// credentials) and timestamps are dropped here at the host seam so they can
/// never reach RPC/UI state; free-text fields cross only sanitized.
fn parse_agent_row(row: &Value, company_id: &str) -> Option<CompanyAgentProjection> {
    let agent_id = string_field(row, "id")?;
    let name = string_field(row, "name")?;
    let title = row
        .get("title")
        .and_then(Value::as_str)
        .map(sanitize_public_text)
        .filter(|title| !title.is_empty());
    let briefing = row
        .get("briefing")
        .and_then(Value::as_str)
        .map(sanitize_public_text)
        .filter(|briefing| !briefing.is_empty());
    let reports_to = row
        .get("reports_to")
        .or_else(|| row.get("reportsTo"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let adapter_type = row
        .get("adapter_type")
        .or_else(|| row.get("adapterType"))
        .and_then(Value::as_str)
        .map(sanitize_public_text)
        .filter(|adapter| !adapter.is_empty());
    let budget_monthly_cents = row
        .get("budget_monthly_cents")
        .or_else(|| row.get("budgetMonthlyCents"))
        .and_then(Value::as_i64);
    let sort_order = row
        .get("sort_order")
        .or_else(|| row.get("sortOrder"))
        .and_then(Value::as_i64)
        .unwrap_or(0) as i32;
    Some(CompanyAgentProjection {
        agent_id,
        company_id: company_id.to_owned(),
        name: sanitize_public_text(&name),
        role: string_field(row, "role")
            .map(|role| sanitize_public_text(&role))
            .unwrap_or_else(|| "member".to_owned()),
        title,
        briefing,
        reports_to,
        adapter_type,
        budget_monthly_cents,
        status: string_field(row, "status").unwrap_or_else(|| "active".to_owned()),
        sort_order,
        skill_refs: agent_skill_refs(row),
    })
}

fn parse_agents(value: &Value, company_id: &str) -> Vec<CompanyAgentProjection> {
    rows(value, "agents")
        .iter()
        .filter_map(|row| parse_agent_row(row, company_id))
        .collect()
}

fn parse_skills(value: &Value, company_id: &str) -> Vec<CompanySkillProjection> {
    rows(value, "skills")
        .iter()
        .filter_map(|row| {
            Some(CompanySkillProjection {
                skill_id: string_field(row, "id")?,
                company_id: company_id.to_owned(),
                slug: sanitize_public_text(&string_field(row, "slug")?),
                name: sanitize_public_text(&string_field(row, "name")?),
                description: row
                    .get("description")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .unwrap_or_default(),
                skill_path: string_field(row, "skill_path")
                    .map(|value| sanitize_public_text(&value))
                    .unwrap_or_default(),
                source: string_field(row, "source")
                    .map(|value| sanitize_public_text(&value))
                    .unwrap_or_default(),
                updated_at: string_field(row, "updated_at")
                    .map(|value| sanitize_public_text(&value))
                    .unwrap_or_default(),
            })
        })
        .collect()
}

fn public_string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(sanitize_public_text)
        .filter(|value| !value.is_empty())
        .take(128)
        .collect()
}

fn parse_connectors(value: &Value) -> Vec<CompanyConnectorProjection> {
    rows(value, "templates")
        .iter()
        .filter_map(|row| {
            Some(CompanyConnectorProjection {
                key: sanitize_public_text(&string_field(row, "key")?),
                label: sanitize_public_text(&string_field(row, "label")?),
                category: string_field(row, "category")
                    .map(|value| sanitize_public_text(&value))
                    .unwrap_or_else(|| "other".into()),
                provider_key: row
                    .get("provider_key")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .unwrap_or_default(),
                auth_mode: row
                    .get("auth_mode")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .unwrap_or_else(|| "external".into()),
                native_runtime: row
                    .get("native_runtime")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .unwrap_or_default(),
                executor_namespace: row
                    .get("executor_namespace")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .filter(|value| !value.is_empty()),
                notes: row
                    .get("notes")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .unwrap_or_default(),
                trigger_kinds: public_string_list(row.get("trigger_kinds")),
                configured_connectors: row
                    .get("configured_connectors")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
                linked_accounts: row
                    .get("linked_accounts")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
                catalog_tools: row
                    .get("catalog_tools")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
                native_tool_count: row
                    .get("native_tool_count")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
            })
        })
        .collect()
}

fn parse_connector_accounts(value: &Value) -> Vec<CompanyConnectorAccountProjection> {
    rows(value, "accounts")
        .iter()
        .filter_map(|row| {
            Some(CompanyConnectorAccountProjection {
                account_id: sanitize_public_text(&string_field(row, "id")?),
                provider: sanitize_public_text(&string_field(row, "provider")?),
                account_ref: row
                    .get("account_ref")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .unwrap_or_default(),
                account_label: row
                    .get("account_label")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .filter(|value| !value.is_empty()),
                connector_key: row
                    .get("connector_key")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .filter(|value| !value.is_empty()),
                status: string_field(row, "status")
                    .map(|value| sanitize_public_text(&value))
                    .unwrap_or_else(|| "unknown".into()),
                scopes: public_string_list(row.get("scopes")),
                has_auth_state: row
                    .get("has_auth_state")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                token_refresh_status: row
                    .get("token_refresh_status")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .filter(|value| !value.is_empty()),
                last_success_at: row
                    .get("last_success_at")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text),
                last_failure_at: row
                    .get("last_failure_at")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text),
                last_error: row
                    .get("last_error")
                    .and_then(Value::as_str)
                    .map(sanitize_public_text)
                    .filter(|value| !value.is_empty()),
            })
        })
        .collect()
}

/// Build the governed PATCH body from the desktop's edit params. Only fields
/// the operator actually changed are sent; an explicit JSON `null` clears a
/// nullable field (the server's `opt_*_patch` contract). Fails closed on an
/// empty patch and on malformed values so a bad edit never reaches the wire.
fn patch_agent_body(params: &PatchAgentParams) -> Result<Value, String> {
    let mut body = serde_json::Map::new();
    if let Some(title) = &params.title {
        body.insert(
            "title".into(),
            match title.as_deref().map(str::trim) {
                None | Some("") => Value::Null,
                Some(text) => Value::String(text.to_owned()),
            },
        );
    }
    if let Some(briefing) = &params.briefing {
        body.insert(
            "briefing".into(),
            match briefing.as_deref().map(str::trim_end) {
                None | Some("") => Value::Null,
                Some(text) => Value::String(text.to_owned()),
            },
        );
    }
    if let Some(status) = &params.status {
        let status = status.trim();
        if status.is_empty() {
            return Err("status cannot be empty".into());
        }
        body.insert("status".into(), Value::String(status.to_owned()));
    }
    if let Some(budget) = &params.budget_monthly_cents {
        match budget {
            None => {
                body.insert("budget_monthly_cents".into(), Value::Null);
            }
            Some(cents) => {
                if *cents < 0 {
                    return Err("budget cannot be negative".into());
                }
                let cents = i32::try_from(*cents)
                    .map_err(|_| "budget exceeds the supported range".to_owned())?;
                body.insert("budget_monthly_cents".into(), Value::from(cents));
            }
        }
    }
    if let Some(reports_to) = &params.reports_to {
        match reports_to.as_deref().map(str::trim) {
            None | Some("") => {
                body.insert("reports_to".into(), Value::Null);
            }
            Some(manager) => {
                let manager = uuid::Uuid::parse_str(manager)
                    .map_err(|_| "reports_to must be an agent id".to_owned())?;
                body.insert("reports_to".into(), Value::String(manager.to_string()));
            }
        }
    }
    if body.is_empty() {
        return Err("nothing to save".into());
    }
    Ok(Value::Object(body))
}

fn parse_goals(value: &Value, company_id: &str) -> Vec<GoalProjection> {
    rows(value, "goals")
        .iter()
        .filter_map(|row| {
            let id = string_field(row, "id")?;
            Some(GoalProjection {
                goal_id: id,
                company_id: company_id.into(),
                title: sanitize_public_text(
                    string_field(row, "title").as_deref().unwrap_or("Goal"),
                ),
                status: sanitize_public_text(
                    string_field(row, "status").as_deref().unwrap_or("active"),
                ),
                parent_goal_id: row
                    .get("parent_goal_id")
                    .or_else(|| row.get("parentGoalId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                description: string_field(row, "description")
                    .map(|text| sanitize_public_text(&text)),
                cache_only: true,
            })
        })
        .collect()
}

fn parse_tasks(value: &Value, company_id: &str) -> Vec<TaskSessionProjection> {
    rows(value, "tasks")
        .iter()
        .filter_map(|row| {
            let id = string_field(row, "id")?;
            let state =
                sanitize_public_text(string_field(row, "state").as_deref().unwrap_or("unknown"));
            let attention = match state.as_str() {
                "in_progress" => company_os_viewport::AttentionKind::Running,
                "waiting_admin" => company_os_viewport::AttentionKind::ApprovalRequired,
                "blocked" => company_os_viewport::AttentionKind::Exception,
                "done" | "closed" => company_os_viewport::AttentionKind::CompletedUnseen,
                _ => company_os_viewport::AttentionKind::Idle,
            };
            Some(TaskSessionProjection {
                viewport_session_id: format!("task:{id}"),
                task_id: id,
                company_id: company_id.into(),
                title: sanitize_public_text(
                    string_field(row, "title").as_deref().unwrap_or("Task"),
                ),
                state,
                attention,
                assigned_agent: row
                    .get("owner_persona")
                    .or_else(|| row.get("ownerPersona"))
                    .and_then(Value::as_str)
                    .map(sanitize_public_text),
                due_at: row
                    .get("due_at")
                    .or_else(|| row.get("dueAt"))
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.with_timezone(&Utc)),
                cache_only: true,
                primary_goal_id: row
                    .get("primary_goal_id")
                    .or_else(|| row.get("primaryGoalId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
        })
        .collect()
}

fn parse_follow_ups(value: &Value) -> Vec<FollowUpProjection> {
    let source = value
        .get("recommendations")
        .and_then(Value::as_array)
        .or_else(|| value.get("tasks").and_then(Value::as_array));
    source
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let id = row
                .get("task_id")
                .or_else(|| row.get("taskId"))
                .or_else(|| row.get("id"))
                .and_then(Value::as_str)?;
            Some(project_follow_up(
                &format!("follow-up:{id}"),
                string_field(row, "title")
                    .as_deref()
                    .unwrap_or("Review recommended work"),
                "recommendation",
                Some(id),
            ))
        })
        .collect()
}

fn parse_activity(value: &Value) -> Vec<ActivityProjection> {
    rows(value, "events")
        .iter()
        .filter_map(|row| {
            let event_id = string_field(row, "id")?;
            let action = string_field(row, "action").unwrap_or_else(|| "activity".into());
            let occurred_at = string_field(row, "created_at")
                .or_else(|| string_field(row, "createdAt"))
                .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(Utc::now);
            let payload = row.get("payload").cloned().unwrap_or(Value::Null);
            let tool_name = payload_string(&payload, &["tool_name", "toolName"]);
            let subject_type = string_field(row, "subject_type").unwrap_or_default();
            let subject_id = string_field(row, "subject_id");
            // Blob-backed evidence receipts identify the readable artifact in
            // the governance subject columns, not in the sanitized payload.
            // Keep payload evidence ids supported for older event writers, but
            // promote only the Company OS artifact subject into a clickable
            // desktop evidence source.
            let evidence_id =
                payload_string(&payload, &["evidence_id", "evidenceId"]).or_else(|| {
                    matches!(
                        subject_type.to_ascii_lowercase().as_str(),
                        "blob_artifact" | "evidence_artifact"
                    )
                    .then_some(subject_id.clone())
                    .flatten()
                    .map(|id| sanitize_public_text(&id))
                });
            let path = payload
                .pointer("/result/path")
                .or_else(|| payload.get("path"))
                .and_then(Value::as_str);
            let source_path = payload_string(
                &payload,
                &["source_path", "sourcePath", "artifact_path", "artifactPath"],
            )
            .or_else(|| path.map(sanitize_public_text));
            let action_lower = action.to_ascii_lowercase();
            let kind = if evidence_id.is_some() || action_lower.contains("evidence") {
                "evidence"
            } else if tool_name.is_some() || action_lower.contains("tool") {
                "tool"
            } else if action_lower.contains("trace") {
                "trace"
            } else {
                "governance"
            };
            let status = payload
                .get("status")
                .or_else(|| payload.get("outcome"))
                .and_then(Value::as_str)
                .map(sanitize_public_text)
                .or_else(|| {
                    payload.get("success").and_then(Value::as_bool).map(|ok| {
                        if ok {
                            "succeeded".to_owned()
                        } else {
                            "failed".to_owned()
                        }
                    })
                })
                .unwrap_or_else(|| "recorded".to_owned());
            let summary = match action.as_str() {
                "workspace_file_written" => path
                    .map(|path| format!("Workspace file updated: {}", sanitize_public_text(path)))
                    .unwrap_or_else(|| "Workspace file updated".into()),
                "workspace_file_trashed" => "Workspace file moved to recycle".into(),
                "goal_created" => "Company OS goal created".into(),
                "goal_updated" => "Company OS goal updated".into(),
                "task_created" => "Company OS task created".into(),
                "task_updated" => "Company OS task updated".into(),
                "run_feedback_recorded" => "Feedback recorded for agent run".into(),
                _ => {
                    if let Some(tool_name) = tool_name.as_deref() {
                        format!("Tool call recorded: {}", sanitize_public_text(tool_name))
                    } else if kind == "evidence" {
                        "Evidence recorded".into()
                    } else if kind == "trace" {
                        "Trace recorded".into()
                    } else {
                        format!("Company OS recorded {}", sanitize_public_text(&action))
                    }
                }
            };
            let receipt = (row.get("origin").and_then(Value::as_str) == Some("system"))
                .then(|| event_id.clone());
            let digest = payload_string(&payload, &["digest", "content_digest"]).or_else(|| {
                payload
                    .get("metadata")
                    .and_then(|metadata| payload_string(metadata, &["digest", "content_digest"]))
            });
            let mut projected = project_activity(
                &event_id,
                kind,
                &status,
                tool_name.as_deref(),
                &summary,
                occurred_at,
                receipt.as_deref(),
                evidence_id.as_deref(),
                source_path.as_deref(),
                digest.as_deref(),
            );
            projected.actor = string_field(row, "actor").map(|text| sanitize_public_text(&text));
            projected.action = string_field(row, "action").map(|text| sanitize_public_text(&text));
            projected.subject_type =
                string_field(row, "subject_type").map(|text| sanitize_public_text(&text));
            projected.subject_id = subject_id.map(|text| sanitize_public_text(&text));
            projected.origin = string_field(row, "origin").map(|text| sanitize_public_text(&text));
            Some(projected)
        })
        .collect()
}

fn payload_string(payload: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| payload.get(*key).and_then(Value::as_str))
        .map(sanitize_public_text)
}

/// Governance payloads are treated as an index, never surfaced as raw JSON.
/// Only explicit chat/session/run identity keys participate in the transcript
/// context filter; arbitrary payload strings must not make an unrelated event
/// appear to belong to a chat.
fn event_matches_chat(value: &Value, chat_id: &str) -> bool {
    const CONTEXT_KEYS: &[&str] = &[
        "chat_id",
        "chatId",
        "session_id",
        "sessionId",
        "run_id",
        "runId",
    ];
    match value {
        Value::Object(object) => object.iter().any(|(key, child)| {
            (CONTEXT_KEYS.iter().any(|candidate| key == candidate)
                && child.as_str() == Some(chat_id))
                || event_matches_chat(child, chat_id)
        }),
        Value::Array(values) => values
            .iter()
            .any(|child| event_matches_chat(child, chat_id)),
        _ => false,
    }
}

fn filter_activity_events(events: &mut Vec<Value>, chat_id: Option<&str>, limit: usize) {
    if let Some(chat_id) = chat_id.map(str::trim).filter(|id| !id.is_empty()) {
        events.retain(|event| event_matches_chat(event, chat_id));
    }
    events.truncate(limit.min(200));
}

fn accepted_follow_up_payload(follow_up_id: &str, title: &str) -> Value {
    serde_json::json!({
        "text": format!("Accepted Company OS follow-up: {title}"),
        "meta": {
            "kind": "company_os_desktop_follow_up",
            "follow_up_id": follow_up_id,
        },
    })
}

fn workflow_watch_stream(
    client: CompanySurfacesClient,
    params: WorkflowDashboardParams,
) -> BoxStream<'static, Value> {
    futures::stream::unfold(
        (client, params, None, false, true),
        |(client, params, mut last, mut stale, first)| async move {
            let mut first_attempt = first;
            loop {
                if !first_attempt {
                    let summary_only =
                        last.as_ref()
                            .is_some_and(|d: &CompanyWorkflowDashboardProjection| {
                                !d.runs.is_empty() && d.selected_story.is_none()
                            });
                    tokio::time::sleep(std::time::Duration::from_secs(if summary_only {
                        10
                    } else {
                        1
                    }))
                    .await;
                }
                first_attempt = false;
                match client.workflows(&params).await {
                    Ok(mut dashboard) => {
                        let changed = last.as_ref().is_none_or(
                            |previous: &CompanyWorkflowDashboardProjection| {
                                previous.revision != dashboard.revision
                                    || previous.selected_story.is_some()
                                        != dashboard.selected_story.is_some()
                                    || previous.runs != dashboard.runs
                            },
                        );
                        if changed || stale {
                            dashboard.base_revision = last.as_ref().map(|value| value.revision);
                            dashboard.stale = false;
                            last = Some(dashboard.clone());
                            stale = false;
                            let item = serde_json::to_value(dashboard).ok()?;
                            return Some((item, (client, params, last, stale, first_attempt)));
                        }
                    }
                    Err(_) if !stale => {
                        let mut cached =
                            last.clone()
                                .unwrap_or_else(|| CompanyWorkflowDashboardProjection {
                                    schema: COMPANY_WORKFLOW_DASHBOARD_SCHEMA.into(),
                                    company_id: client.config.company_id.clone(),
                                    revision: 0,
                                    base_revision: None,
                                    stale: true,
                                    runs: Vec::new(),
                                    selected_story: None,
                                });
                        cached.base_revision = last.as_ref().map(|value| value.revision);
                        cached.stale = true;
                        last = Some(cached.clone());
                        stale = true;
                        let item = serde_json::to_value(cached).ok()?;
                        return Some((item, (client, params, last, stale, first_attempt)));
                    }
                    Err(_) => {}
                }
            }
        },
    )
    .boxed()
}

pub struct CompanySurfacesRpc {
    live_models: live_models::LiveModels,
    client: Result<CompanySurfacesClient, String>,
    reload_binding: bool,
    connector_sign_in: connector_sign_in::ConnectorSignIn,
    agent_builder: agent_builder::AgentBuilder,
}

impl CompanySurfacesRpc {
    pub(crate) fn observe_picker(
        &self,
        company: &str,
        id: zeron_proto::HarnessId,
        rows: &[zeron_proto::Model],
    ) {
        self.live_models.observe(company, id, rows);
    }

    pub(crate) fn with_registry(
        mut self,
        registry: std::sync::Arc<crate::registry::HarnessRegistry>,
    ) -> Self {
        self.live_models.registry = Some(registry);
        self
    }

    pub fn from_env() -> Self {
        Self {
            client: CompanySurfacesConfig::from_env().map(CompanySurfacesClient::new),
            reload_binding: true,
            live_models: Default::default(),
            connector_sign_in: Default::default(),
            agent_builder: Default::default(),
        }
    }

    pub fn new(config: CompanySurfacesConfig) -> Self {
        Self {
            client: Ok(CompanySurfacesClient::new(config)),
            reload_binding: false,
            live_models: Default::default(),
            connector_sign_in: Default::default(),
            agent_builder: Default::default(),
        }
    }

    fn resolved_client(&self) -> Result<CompanySurfacesClient, String> {
        if self.reload_binding {
            CompanySurfacesConfig::from_env().map(CompanySurfacesClient::new)
        } else {
            self.client.clone()
        }
    }

    pub fn handles(method: &str) -> bool {
        matches!(
            method,
            methods::READ_COMPANY_HOME
                | methods::READ_COMPANY_INBOX
                | methods::READ_OPERATIONAL_HEALTH
                | methods::READ_COMPANY_WORLD
                | methods::MUTATE_COMPANY_WORLD
                | methods::READ_COMPANY_FIRST_RUN
                | methods::READ_REPOSITORY_BEADS
                | methods::READ_COMPANY_IDENTITY
                | methods::READ_HUMAN_WORKING_PREFERENCES
                | methods::APPEND_HUMAN_WORKING_PREFERENCE
                | methods::READ_OUTSIDE_AGENTS
                | methods::REVOKE_OUTSIDE_AGENT
                | methods::READ_COMPANY_TASK_DETAIL
                | methods::READ_COMPANY_PULSE
                | methods::QUERY_COMPANY_TRACES
                | methods::WATCH_COMPANY_TRACES
                | methods::READ_COMPANY_RUN_STORY
                | methods::READ_COMPANY_RUN_SURFACES
                | methods::COMPANY_OPENUI
                | methods::ACTIVATE_COMPANY_SURFACE_WORKSPACE_REQUEST
                | methods::READ_COMPANY_RUN_TIMELINE
                | methods::READ_COMPANY_RUN_DIFF
                | methods::PREVIEW_COMPANY_RUN_OPERATION
                | methods::READ_COMPANY_SHARED_MEMORY
                | methods::CORRECT_COMPANY_SHARED_MEMORY
                | methods::READ_COMPANY_RECURRING_OVERRIDES
                | methods::READ_COMPANY_ACTIVITY
                | methods::ENQUEUE_COMPANY_CHAT
                | methods::OBTAIN_COMPANY_CHAT
                | methods::LIST_COMPANY_AGENT_GROUPS
                | methods::CREATE_COMPANY_AGENT_GROUP
                | methods::READ_COMPANY_AGENT_GROUP
                | methods::SEND_COMPANY_AGENT_GROUP_TURN
                | methods::WATCH_COMPANY_ACTIVITY
                | methods::LIST_WORKSPACE_FILES
                | methods::READ_COMPANY_WORKSPACE_FILE
                | methods::READ_COMPANY_EVIDENCE
                | methods::WRITE_COMPANY_WORKSPACE_FILE
                | methods::ACCEPT_COMPANY_FOLLOW_UP
                | methods::DECIDE_COMPANY_PULSE
                | methods::READ_COMPANY_AGENTS
                | methods::READ_COMPANY_SKILLS
                | methods::GET_COMPANY_DESKTOP_CONTROL_STATUS
                | methods::READ_COMPANY_CONNECTORS
                | methods::READ_COMPANY_BUSINESS_CARDS
                | methods::READ_COMPANY_SOURCE_SYNC
                | methods::START_COMPANY_CONNECTOR_SIGN_IN
                | methods::READ_COMPANY_CONNECTOR_SIGN_IN_SETUP
                | methods::READ_COMPANY_CONNECTOR_SIGN_IN
                | methods::CANCEL_COMPANY_CONNECTOR_SIGN_IN
                | methods::GET_COMPANY_EXECUTOR_CONNECT_URL
                | methods::READ_COMPANY_EXECUTOR_CONNECTIONS
                | methods::SYNC_COMPANY_EXECUTOR_CONNECTOR
                | methods::READ_COMPANY_MCP_REGISTRY
                | methods::ADD_COMPANY_CONNECTOR
                | methods::SEARCH_COMPANY_MCP_DIRECTORY
                | methods::INSTALL_COMPANY_MCP_CONNECTOR
                | methods::TRUST_COMPANY_MCP_CONNECTOR
                | methods::AUTHENTICATE_COMPANY_MCP_CONNECTOR
                | methods::CONNECT_COMPANY_MCP_CONNECTOR
                | methods::DISCOVER_COMPANY_MCP_TOOLS
                | methods::PROMOTE_COMPANY_MCP_TOOL
                | methods::READ_COMPANY_WORKFLOWS
                | methods::WATCH_COMPANY_WORKFLOWS
                | methods::DECIDE_COMPANY_WORKFLOW_APPROVAL
                | methods::PATCH_COMPANY_AGENT
                | methods::PROPOSE_COMPANY_AGENT_CHANGE
                | methods::READ_COMPANY_AGENT_BUILDER
                | methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT
                | methods::CHAT_COMPANY_AGENT_BUILDER
                | methods::PREVIEW_COMPANY_AGENT_BUILDER
                | methods::APPLY_COMPANY_AGENT_BUILDER
                | methods::PATCH_COMPANY_AGENT_SKILLS
                | methods::CREATE_COMPANY_AGENT
                | methods::DELETE_COMPANY_AGENT
        )
    }
}

#[async_trait]
impl RpcService for CompanySurfacesRpc {
    async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        // Repository work can be read before a Company OS tenant is connected.
        if method == methods::READ_REPOSITORY_BEADS {
            if !params.as_object().is_some_and(|object| object.is_empty()) {
                return Err(RpcError::BadParams(
                    "Repository Beads does not accept a repository override".into(),
                ));
            }
            return RpcReply::value(
                &beads::read_repository_beads()
                    .await
                    .map_err(RpcError::Failed)?,
            );
        }
        if method == methods::READ_COMPANY_FIRST_RUN {
            let defer = params == serde_json::json!({"deferModelCheck": true});
            if !defer && !params.as_object().is_some_and(|object| object.is_empty()) {
                return Err(RpcError::BadParams(
                    "Guided first run does not accept a company override".into(),
                ));
            }
            // Native launch must repair an expired principal without making
            // the operator visit the browser or select this company again.
            if let Ok(binding) = CompanyOsBinding::from_environment() {
                let selected_company_id = binding.company_id.clone();
                if let Err(error) = binding.ensure_current().await {
                    return RpcReply::value(&CompanyFirstRunProjection {
                        schema: COMPANY_FIRST_RUN_SCHEMA.to_owned(),
                        company_id: Some(selected_company_id),
                        company_name: None,
                        principal_active: false,
                        model_ready: false,
                        proof_run_id: None,
                        receipt_id: None,
                        issue_code: Some(first_run_issue_code(&error).into()),
                    });
                }
            }
            let mut projection = match self.resolved_client() {
                Ok(client) => {
                    client
                        .first_run_projection(self.live_models.registry.is_some())
                        .await
                }
                Err(_) => CompanyFirstRunProjection {
                    schema: COMPANY_FIRST_RUN_SCHEMA.to_owned(),
                    company_id: None,
                    company_name: None,
                    principal_active: false,
                    model_ready: false,
                    proof_run_id: None,
                    receipt_id: None,
                    issue_code: active_startup_issue(startup_issue_code(), &startup_api_base())
                        .await
                        .or_else(|| Some("company_required".into())),
                },
            };
            self.live_models.refresh(&mut projection, defer).await;
            return RpcReply::value(&projection);
        }
        let client = self.resolved_client().map_err(RpcError::Failed)?;
        match method {
            methods::COMPANY_OPENUI => {
                RpcReply::value(&client.openui(params).await.map_err(RpcError::Failed)?)
            }
            methods::READ_COMPANY_WORLD => {
                if params != serde_json::json!({}) {
                    return Err(RpcError::BadParams(
                        "World read accepts no target override".into(),
                    ));
                }
                RpcReply::value(
                    &client
                        .read_world_controls()
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::MUTATE_COMPANY_WORLD => {
                let action = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .mutate_world_controls(action)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_IDENTITY => {
                if !params.as_object().is_some_and(|object| object.is_empty()) {
                    return Err(RpcError::BadParams(
                        "Company identity does not accept a company override".into(),
                    ));
                }
                RpcReply::value(
                    &client
                        .read_company_identity()
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_HUMAN_WORKING_PREFERENCES => {
                if !params.as_object().is_some_and(|object| object.is_empty()) {
                    return Err(RpcError::BadParams(
                        "Working preferences do not accept a membership override".into(),
                    ));
                }
                RpcReply::value(
                    &client
                        .read_human_working_preferences()
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_OUTSIDE_AGENTS => {
                if !params.as_object().is_some_and(|object| object.is_empty()) {
                    return Err(RpcError::BadParams(
                        "Outside agents accept no company or membership override".into(),
                    ));
                }
                RpcReply::value(&client.outside_agents().await.map_err(RpcError::Failed)?)
            }
            methods::REVOKE_OUTSIDE_AGENT => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                struct Params {
                    grant_id: uuid::Uuid,
                }
                let params: Params = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .revoke_outside_agent(params.grant_id)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::APPEND_HUMAN_WORKING_PREFERENCE => {
                let params: AppendHumanPreferenceParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .append_human_working_preference(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_TASK_DETAIL => {
                let params: zeron_rpc::ReadCompanyTaskDetailParams = serde_json::from_value(params)
                    .map_err(|_| {
                        RpcError::BadParams("Task details require only a taskId UUID".into())
                    })?;
                records::record_uuid(&params.task_id).map_err(|_| {
                    RpcError::BadParams("Task details require a taskId UUID".into())
                })?;
                RpcReply::value(
                    &client
                        .read_task_detail(&params.task_id)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_INBOX => {
                if params != serde_json::json!({}) {
                    return Err(RpcError::BadParams(
                        "Inbox uses the current workspace".into(),
                    ));
                }
                RpcReply::value(&client.inbox().await.map_err(RpcError::Failed)?)
            }
            methods::READ_COMPANY_HOME => {
                let params: HomeParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(&client.home(&params).await.map_err(RpcError::Failed)?)
            }
            methods::READ_OPERATIONAL_HEALTH => {
                if !params.as_object().is_some_and(|object| object.is_empty()) {
                    return Err(RpcError::BadParams(
                        "Operational health accepts no company override".into(),
                    ));
                }
                RpcReply::value(
                    &client
                        .operational_health()
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_PULSE => {
                let params: PulseParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(&client.pulse(&params).await.map_err(RpcError::Failed)?)
            }
            methods::QUERY_COMPANY_TRACES => {
                let params: TraceQueryParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .query_traces(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::WATCH_COMPANY_TRACES => {
                if !params.as_object().is_some_and(|object| object.is_empty()) {
                    return Err(RpcError::BadParams(
                        "Live trace streaming does not accept a company override".into(),
                    ));
                }
                Ok(RpcReply::Stream(
                    client.watch_traces().await.map_err(RpcError::Failed)?,
                ))
            }
            methods::READ_COMPANY_RUN_STORY => {
                let params: RunEvidenceParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .read_run_story(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_RUN_SURFACES => {
                let params: RunEvidenceParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .read_run_surfaces(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::ACTIVATE_COMPANY_SURFACE_WORKSPACE_REQUEST => {
                let params: SurfaceWorkspaceRequestParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .activate_surface_workspace_request(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_RUN_TIMELINE => {
                let params: RunEvidenceParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .read_run_timeline(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_RUN_DIFF => {
                let params: RunDiffParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .read_run_diff(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::PREVIEW_COMPANY_RUN_OPERATION => {
                let params: RunOperationPreviewParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .preview_run_operation(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_SHARED_MEMORY | methods::CORRECT_COMPANY_SHARED_MEMORY => {
                client.shared_memory(method, params).await
            }
            methods::READ_COMPANY_RECURRING_OVERRIDES => {
                if !params.as_object().is_some_and(|object| object.is_empty()) {
                    return Err(RpcError::BadParams(
                        "Recurring overrides does not accept a company override".into(),
                    ));
                }
                RpcReply::value(
                    &client
                        .read_company_recurring_overrides()
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_ACTIVITY | methods::WATCH_COMPANY_ACTIVITY => {
                let params: ActivityParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(&client.activity(&params).await.map_err(RpcError::Failed)?)
            }
            methods::ENQUEUE_COMPANY_CHAT => {
                let params: EnqueueCompanyChatParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .enqueue_company_chat(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::OBTAIN_COMPANY_CHAT => {
                let params: ObtainCompanyChatParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .obtain_company_chat(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::LIST_COMPANY_AGENT_GROUPS => {
                if !params.as_object().is_some_and(|object| object.is_empty()) {
                    return Err(RpcError::BadParams("Group list takes no parameters".into()));
                }
                RpcReply::value(&client.list_agent_groups().await.map_err(RpcError::Failed)?)
            }
            methods::CREATE_COMPANY_AGENT_GROUP => {
                let params: CreateAgentGroupParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .create_agent_group(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_AGENT_GROUP => {
                let params: AgentGroupParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .read_agent_group(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::SEND_COMPANY_AGENT_GROUP_TURN => {
                let params: SendAgentGroupTurnParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .send_agent_group_turn(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_WORKSPACE_FILE => {
                let params: ReadWorkspaceParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .read_workspace(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::LIST_WORKSPACE_FILES => {
                let params: ListWorkspaceParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .list_workspace(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_EVIDENCE => {
                let params: ReadEvidenceParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .read_evidence(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::WRITE_COMPANY_WORKSPACE_FILE => {
                let params: WriteWorkspaceParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .write_workspace(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_AGENTS => {
                let params: AgentsParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(&client.agents(&params).await.map_err(RpcError::Failed)?)
            }
            methods::PROPOSE_COMPANY_AGENT_CHANGE => {
                let params: zeron_rpc::ProposeCompanyAgentChangeParams =
                    serde_json::from_value(params).map_err(|_| {
                        RpcError::BadParams(
                        "Agent adaptation accepts only the agent, request and configuration draft."
                            .into(),
                    )
                    })?;
                agent_adaptation::validate_request(&params).map_err(RpcError::BadParams)?;
                RpcReply::value(
                    &client
                        .propose_agent_change(&params)
                        .await
                        .map_err(|message| {
                            RpcError::Failed(format!("Agent adaptation: {message}"))
                        })?,
                )
            }
            methods::READ_COMPANY_AGENT_BUILDER
            | methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT
            | methods::CHAT_COMPANY_AGENT_BUILDER
            | methods::PREVIEW_COMPANY_AGENT_BUILDER
            | methods::APPLY_COMPANY_AGENT_BUILDER => RpcReply::value(
                &self
                    .agent_builder
                    .handle(&client, method, params)
                    .await
                    .map_err(|message| RpcError::Failed(format!("Agent builder: {message}")))?,
            ),
            methods::READ_COMPANY_SKILLS => {
                RpcReply::value(&client.skills().await.map_err(RpcError::Failed)?)
            }
            methods::GET_COMPANY_DESKTOP_CONTROL_STATUS => {
                if !params.as_object().is_some_and(|object| object.is_empty()) {
                    return Err(RpcError::BadParams(
                        "Computer status does not accept target or company overrides".into(),
                    ));
                }
                RpcReply::value(
                    &desktop_control::read(&client)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_BUSINESS_CARDS => {
                let mut result = company_os_viewport::BusinessCards {
                    company_id: client.config.company_id.clone(),
                    ..Default::default()
                };
                // Each list is independently permissioned. Never fill a denied
                // category from a less restricted summary or another workspace.
                let client = &client;
                let reads = company_os_viewport::CARD_KINDS.map(|kind| async move {
                    let response = client
                        .get(&format!("intelligence/business-data/entities/{kind}"))
                        .await
                        .ok()?;
                    company_os_viewport::project_business_cards(kind, &response)
                });
                for cards in futures::future::join_all(reads).await {
                    if let Some(cards) = cards {
                        result.cards.extend(cards);
                    } else {
                        result.partial = true;
                    }
                }
                RpcReply::value(&result)
            }
            methods::READ_COMPANY_SOURCE_SYNC => {
                let response = client
                    .get_response("intelligence/business-data")
                    .await
                    .map_err(RpcError::Failed)?;
                if response.status() == reqwest::StatusCode::FORBIDDEN {
                    return RpcReply::value(&company_os_viewport::CompanySourceSync {
                        company_id: client.config.company_id.clone(),
                        restricted: true,
                        sources: Vec::new(),
                    });
                }
                let summary = CompanySurfacesClient::read_json_response(response)
                    .await
                    .map_err(RpcError::Failed)?;
                let sync = company_os_viewport::project_source_sync(&client.config.company_id, &summary)
                    .ok_or_else(|| RpcError::Failed("Invalid source status response".into()))?;
                RpcReply::value(&sync)
            }
            methods::READ_COMPANY_CONNECTORS => {
                RpcReply::value(&client.connectors().await.map_err(RpcError::Failed)?)
            }
            methods::GET_COMPANY_EXECUTOR_CONNECT_URL => {
                let params: ExecutorConnectUrlParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .executor_connect_url(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_CONNECTOR_SIGN_IN_SETUP => {
                let params = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &self
                        .connector_sign_in
                        .setup(&client, params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::START_COMPANY_CONNECTOR_SIGN_IN => {
                let params = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &self
                        .connector_sign_in
                        .start(&client, params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_CONNECTOR_SIGN_IN => {
                let params = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &self
                        .connector_sign_in
                        .read(&client, params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::CANCEL_COMPANY_CONNECTOR_SIGN_IN => {
                let params = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &self
                        .connector_sign_in
                        .cancel(&client, params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_EXECUTOR_CONNECTIONS => {
                let params: ExecutorConnectionsParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .executor_connections(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::SYNC_COMPANY_EXECUTOR_CONNECTOR => {
                let params: ExecutorSyncParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .sync_executor_connector(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_MCP_REGISTRY => {
                RpcReply::value(&client.mcp_registry().await.map_err(RpcError::Failed)?)
            }
            methods::ADD_COMPANY_CONNECTOR => {
                let params: AddConnectorParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .add_connector(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::SEARCH_COMPANY_MCP_DIRECTORY => {
                let params: SearchMcpDirectoryParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .search_mcp_directory(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::INSTALL_COMPANY_MCP_CONNECTOR => {
                let params: InstallMcpConnectorParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .install_mcp_connector(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::TRUST_COMPANY_MCP_CONNECTOR => {
                let params: TrustMcpConnectorParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .trust_mcp_connector(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::AUTHENTICATE_COMPANY_MCP_CONNECTOR => {
                let params: ConnectorLifecycleParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .authenticate_mcp_connector(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::CONNECT_COMPANY_MCP_CONNECTOR => {
                let params: ConnectorLifecycleParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .connect_mcp_connector(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::DISCOVER_COMPANY_MCP_TOOLS => {
                let params: DiscoverMcpToolsParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .discover_mcp_tools(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::PROMOTE_COMPANY_MCP_TOOL => {
                let params: PromoteMcpToolParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .promote_mcp_tool(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::READ_COMPANY_WORKFLOWS => {
                let params: WorkflowDashboardParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(&client.workflows(&params).await.map_err(RpcError::Failed)?)
            }
            methods::WATCH_COMPANY_WORKFLOWS => {
                let params: WorkflowDashboardParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                Ok(RpcReply::Stream(workflow_watch_stream(
                    client.clone(),
                    params,
                )))
            }
            methods::DECIDE_COMPANY_WORKFLOW_APPROVAL => {
                let params: WorkflowApprovalDecisionParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .decide_workflow_approval(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::PATCH_COMPANY_AGENT => {
                let params: PatchAgentParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .patch_agent(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::PATCH_COMPANY_AGENT_SKILLS => {
                let params: PatchAgentSkillsParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .patch_agent_skills(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::CREATE_COMPANY_AGENT => {
                let params: CreateAgentParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .create_agent(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::DELETE_COMPANY_AGENT => {
                let params: DeleteAgentParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .delete_agent(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::ACCEPT_COMPANY_FOLLOW_UP => {
                let params: FollowUpParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .accept_follow_up(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            methods::DECIDE_COMPANY_PULSE => {
                let params: PulseDecisionParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .decide_pulse(&params)
                        .await
                        .map_err(RpcError::Failed)?,
                )
            }
            _ => Err(RpcError::UnknownMethod(method.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_workspace_actions_require_an_exact_local_opt_in() {
        assert!(!surface_workspace_granted(None));
        assert!(!surface_workspace_granted(Some("true")));
        assert!(!surface_workspace_granted(Some("1,open")));
        assert!(surface_workspace_granted(Some("1")));
        assert!(surface_workspace_granted(Some(" 1 ")));
    }

    #[test]
    fn surface_workspace_lookup_is_limited_to_the_closed_tree() {
        let tree = serde_json::json!({
            "type":"stack","key":"root","children":[
                {"type":"section","key":"details","title":"Details","children":[
                    {"type":"workspaceRequest","key":"open-task","operation":"open"}
                ]}
            ]
        });
        assert_eq!(
            find_surface_node(&tree, "open-task")
                .and_then(|node| node.get("type"))
                .and_then(Value::as_str),
            Some("workspaceRequest")
        );
        assert!(find_surface_node(&tree, "missing").is_none());
    }

    #[test]
    fn group_summary_lists_roster_agents_and_the_newest_message_time() {
        let agent = |id: &str, name: &str| CompanyAgentProjection {
            agent_id: id.into(),
            company_id: "c".into(),
            name: name.into(),
            role: "worker".into(),
            title: None,
            briefing: None,
            reports_to: None,
            adapter_type: None,
            budget_monthly_cents: None,
            status: "active".into(),
            sort_order: 0,
            skill_refs: Vec::new(),
        };
        let roster = [agent("a-1", "Hermes"), agent("a-2", "Berdy")];
        let members = serde_json::json!({"members": [
            {"principal": "owner@example.com", "principal_kind": "human"},
            {"principal": "a-2", "principal_kind": "company_agent"},
            {"principal": "a-9", "principal_kind": "company_agent"},
            {"principal": "a-1", "principal_kind": "company_agent"},
        ]});
        let messages = serde_json::json!({"messages": [
            {"created_at": "2026-10-03T10:00:00Z"},
            {"created_at": "2026-10-03T12:30:00+00:00"},
            {"created_at": "2026-10-03T11:00:00Z"},
        ]});
        let (agents, last) = agent_group_summary(&members, &messages, &roster);
        let names = agents
            .iter()
            .map(|agent| agent["agentName"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            ["Berdy", "Hermes"],
            "humans and agents no longer on the roster are not group agents"
        );
        assert_eq!(last, Value::String("2026-10-03T12:30:00+00:00".into()));
        let (_, silent) = agent_group_summary(&members, &serde_json::json!({}), &roster);
        assert_eq!(silent, Value::Null, "a silent room has no activity time");
    }

    #[test]
    fn inbox_retains_only_pending_current_company_decisions() {
        let id = "00000000-0000-0000-0000-000000000001";
        let response = serde_json::json!({
            "schema":"hsm.company_os.workflow_approvals.v1", "company_id":"studio",
            "approvals":[
                {"company_id":"studio","status":"pending","action_type":"dispatch","id":id,"request_payload":"private"},
                {"company_id":"studio","status":"pending","id":id,"expires_at":"2001-01-01T00:00:00Z"},
                {"company_id":"other","status":"pending","id":id},
                {"company_id":"studio","status":"approved","id":id}
            ]
        });
        let page = inbox_projection("studio", &response).unwrap();
        assert_eq!(page["approvals"].as_array().unwrap().len(), 1);
        assert_eq!(page["approvals"][0]["action"], "dispatch");
        assert!(!page.to_string().contains("private"));
        assert!(inbox_projection("other", &response).is_err());
    }

    #[tokio::test]
    async fn workflow_catalog_survives_a_story_outage() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: format!("http://{}", listener.local_addr().unwrap()),
            ..client().config
        });
        let server = async {
            for (status, body) in [
                (
                    "200 OK",
                    r#"{"runs":[{"id":"00000000-0000-0000-0000-000000000002","status":"completed"}]}"#,
                ),
                ("500 Server Error", "{}"),
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 512];
                stream.read(&mut request).await.unwrap();
                let response = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        };
        let read = rpc.handle(methods::READ_COMPANY_WORKFLOWS, serde_json::json!({}));
        let (_, reply) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(server, read)
        })
        .await
        .unwrap();
        let RpcReply::Value(view) = reply.unwrap() else {
            panic!("expected a workflow snapshot")
        };
        assert_eq!(view["runs"][0]["status"], "completed");
        assert!(
            view["selectedStory"].is_null(),
            "no decision authority without a story"
        );
    }

    #[tokio::test]
    async fn startup_issue_clears_when_the_api_recovers() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await
                .unwrap();
        });
        assert_eq!(
            active_startup_issue(Some("api_unavailable".into()), &api_base).await,
            None
        );
        server.await.unwrap();
    }

    fn client() -> CompanySurfacesClient {
        CompanySurfacesClient::new(CompanySurfacesConfig {
            api_base: "http://127.0.0.1:3050".into(),
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            api_bearer_token: None,
            principal_token: None,
        })
    }

    #[test]
    fn agent_chat_skill_selection_defaults_to_recommend() {
        let params: ObtainCompanyChatParams = serde_json::from_value(serde_json::json!({
            "threadId": "00000000-0000-4000-8000-000000000001"
        }))
        .expect("the existing obtain payload remains valid");

        assert_eq!(
            params.skill_selection_mode.as_str(),
            "recommend",
            "desktop AgentChat should make trusted guidance advisory by default"
        );
    }

    #[test]
    fn agent_chat_skill_selection_projection_is_summary_only() {
        let projected =
            CompanySurfacesClient::project_agent_chat_skill_selection(Some(&serde_json::json!({
                "mode": "auto_load",
                "status": "loaded",
                "decision": {
                    "abstained": false,
                    "selectedSkills": [{
                        "id": "skill-incident-triage",
                        "slug": "incident-triage",
                        "name": "Incident triage",
                        "version": "1.2.0",
                        "content": "never expose this playbook body",
                        "contentHash": "sha256:must-not-cross"
                    }]
                }
            })));

        assert_eq!(projected["mode"], "auto_load");
        assert_eq!(projected["status"], "loaded");
        assert_eq!(projected["selectedSkill"]["name"], "Incident triage");
        assert!(projected["selectedSkill"].get("content").is_none());
        assert!(projected["selectedSkill"].get("contentHash").is_none());
        assert!(!projected.to_string().contains("must-not-cross"));
    }

    #[test]
    fn agent_chat_skill_selection_projection_rejects_unknown_shapes() {
        let projected =
            CompanySurfacesClient::project_agent_chat_skill_selection(Some(&serde_json::json!({
                "mode": "surprise",
                "status": "loaded"
            })));

        assert!(projected.is_null());
    }

    #[test]
    fn first_run_projection_requires_fresh_scoped_alternative_route() {
        let now = Utc::now();
        let report = serde_json::json!({
            "schema":"company_resilience_intelligence.v1",
            "companyId":"a",
            "providerObservationSnapshot":{
                "schema":"company_provider_observation_snapshot.v1",
                "source":"latest_observation_per_provider",
                "evidenceAsOf":now,
                "observations":[{"providerKey":"claude-code","health":"unknown"},
                    {"providerKey":"codex","health":"healthy","quota":{"status":"ready"}}]
            }
        });
        assert!(other_provider_ready("a", "claude-code", &report, now));
        assert!(!other_provider_ready("b", "claude-code", &report, now));
        assert!(!other_provider_ready("a", "codex", &report, now));
        assert!(!other_provider_ready(
            "a",
            "claude-code",
            &report,
            now + chrono::Duration::minutes(16)
        ));
    }

    #[test]
    fn first_run_projection_requires_fresh_model_and_worker_evidence() {
        let mut projection = CompanyFirstRunProjection {
            schema: COMPANY_FIRST_RUN_SCHEMA.into(),
            company_id: Some("00000000-0000-0000-0000-000000000001".into()),
            company_name: Some("Acme".into()),
            principal_active: true,
            model_ready: false,
            proof_run_id: None,
            receipt_id: None,
            issue_code: None,
        };
        apply_setup_readiness(
            &mut projection,
            &serde_json::json!({
                "checks": [
                    {"id":"model","status":"ready","evidence":{"provider":"openrouter"}},
                    {"id":"worker","status":"ready","evidence":{"run_id":"51d2e9a5-6f5c-4ddc-8c67-8f0be3454431"}}
                ]
            }),
        );

        assert!(projection.model_ready);
        assert_eq!(
            projection.proof_run_id.as_deref(),
            Some("51d2e9a5-6f5c-4ddc-8c67-8f0be3454431")
        );
        assert_eq!(
            projection.receipt_id.as_deref(),
            Some("run:51d2e9a5-6f5c-4ddc-8c67-8f0be3454431")
        );
        assert_eq!(projection.issue_code, None);
    }

    #[test]
    fn first_run_projection_never_treats_failed_worker_as_receipt() {
        let mut projection = CompanyFirstRunProjection {
            schema: COMPANY_FIRST_RUN_SCHEMA.into(),
            company_id: Some("00000000-0000-0000-0000-000000000001".into()),
            company_name: Some("Acme".into()),
            principal_active: true,
            model_ready: false,
            proof_run_id: None,
            receipt_id: None,
            issue_code: None,
        };
        apply_setup_readiness(
            &mut projection,
            &serde_json::json!({
                "checks": [
                    {"id":"model","status":"ready","evidence":{}},
                    {"id":"worker","status":"failed","evidence":{"run_id":"51d2e9a5-6f5c-4ddc-8c67-8f0be3454431"}}
                ]
            }),
        );

        assert!(projection.model_ready);
        assert_eq!(projection.proof_run_id, None);
        assert_eq!(projection.receipt_id, None);
        assert_eq!(projection.issue_code.as_deref(), Some("proof_not_ready"));
    }

    #[test]
    fn workflow_methods_are_registered() {
        assert!(CompanySurfacesRpc::handles(methods::QUERY_COMPANY_TRACES));
        assert!(CompanySurfacesRpc::handles(methods::WATCH_COMPANY_TRACES));
        assert!(CompanySurfacesRpc::handles(methods::READ_COMPANY_RUN_STORY));
        assert!(CompanySurfacesRpc::handles(
            methods::READ_COMPANY_RUN_TIMELINE
        ));
        assert!(CompanySurfacesRpc::handles(methods::READ_COMPANY_RUN_DIFF));
        assert!(CompanySurfacesRpc::handles(
            methods::PREVIEW_COMPANY_RUN_OPERATION
        ));
        assert!(CompanySurfacesRpc::handles(methods::READ_COMPANY_WORKFLOWS));
        assert!(CompanySurfacesRpc::handles(
            methods::WATCH_COMPANY_WORKFLOWS
        ));
        assert!(CompanySurfacesRpc::handles(
            methods::DECIDE_COMPANY_WORKFLOW_APPROVAL
        ));
    }

    #[tokio::test]
    async fn workspace_listing_is_registered_and_rejects_path_escape_before_network_io() {
        assert!(CompanySurfacesRpc::handles(methods::LIST_WORKSPACE_FILES));
        assert!(CompanySurfacesRpc::handles(
            methods::READ_COMPANY_WORKSPACE_FILE
        ));
        assert!(CompanySurfacesRpc::handles(
            methods::WRITE_COMPANY_WORKSPACE_FILE
        ));
        // Device-local file RPCs belong to the engine's workspace service; a
        // Company OS claim here sends every Files-panel read to the server.
        assert!(!CompanySurfacesRpc::handles(methods::READ_WORKSPACE_FILE));
        assert!(!CompanySurfacesRpc::handles(methods::WRITE_WORKSPACE_FILE));
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: "http://127.0.0.1:1".into(),
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            api_bearer_token: None,
            principal_token: None,
        });
        let result = rpc
            .handle(
                methods::LIST_WORKSPACE_FILES,
                serde_json::json!({"path": "../another-company"}),
            )
            .await;
        assert!(matches!(
            result,
            Err(RpcError::Failed(message)) if message.contains("relative")
        ));
    }

    #[test]
    fn workspace_listing_projection_is_bounded_and_secret_free() {
        let company_id = "00000000-0000-0000-0000-000000000001";
        let projected = public_workspace_listing_projection(
            &serde_json::json!({
                "hsmii_home": "/secret/remote/path",
                "path": "src",
                "entries": [
                    {"name":"main.rs","path":"src/main.rs","kind":"file","size_bytes":42,"modified_at":"2026-09-15T12:00:00Z","secret":"no"},
                    {"name":"nested","path":"src/nested","kind":"dir","size_bytes":null,"modified_at":null}
                ]
            }),
            company_id,
        )
        .unwrap();
        assert_eq!(projected["companyId"], company_id);
        assert_eq!(projected["entries"].as_array().unwrap().len(), 2);
        assert!(!projected.to_string().contains("/secret/remote/path"));
        assert!(!projected.to_string().contains("\"secret\""));
    }

    #[test]
    fn trace_projection_is_company_bound_bounded_and_drops_principal_identity() {
        let company_id = "00000000-0000-0000-0000-000000000001";
        let value = public_trace_query_projection(
            &serde_json::json!({
                "schema": "hsm.company_os.trace_query.v1",
                "company_id": company_id,
                "authenticated_principal": "must-not-cross",
                "source": "otel-v1-apm-span-*",
                "limit": 100,
                "row_count": 1,
                "total": 1,
                "truncated": false,
                "columns": [{"name": "traceId", "type": "string"}],
                "rows": [{"traceId": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}],
                "observed_at": "2026-09-15T12:00:00Z"
            }),
            company_id,
        )
        .unwrap();
        assert_eq!(value["companyId"], company_id);
        assert_eq!(value["rowCount"], 1);
        assert!(!value.to_string().contains("must-not-cross"));

        let wrong_company = serde_json::json!({
            "schema": "hsm.company_os.trace_query.v1",
            "company_id": "00000000-0000-0000-0000-000000000002",
            "source": "otel-v1-apm-span-*",
            "limit": 100,
            "columns": [],
            "rows": [],
            "observed_at": "2026-09-15T12:00:00Z"
        });
        assert!(public_trace_query_projection(&wrong_company, company_id).is_err());
    }

    #[test]
    fn live_trace_projection_is_company_bound_and_drops_unknown_payloads() {
        let company_id = "00000000-0000-0000-0000-000000000001";
        let value = public_trace_stream_projection(
            &serde_json::json!({
                "schema":"hsm.company_os.trace_stream_event.v1",
                "company_id":company_id,
                "sequence":4,
                "observed_at":"2026-09-15T12:00:00Z",
                "kind":"span_started",
                "run_id":"11111111-1111-4111-8111-111111111111",
                "trace_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "span_id":"bbbbbbbbbbbbbbbb",
                "status":"running",
                "raw_prompt":"must-not-cross",
                "tool_payload":{"secret":"must-not-cross"}
            }),
            company_id,
        )
        .unwrap();
        assert_eq!(value["kind"], "span_started");
        assert_eq!(value["status"], "running");
        assert!(!value.to_string().contains("must-not-cross"));

        let mut wrong = serde_json::json!({
            "schema":"hsm.company_os.trace_stream_event.v1",
            "company_id":"00000000-0000-0000-0000-000000000002",
            "sequence":0,
            "observed_at":"2026-09-15T12:00:00Z",
            "kind":"reset"
        });
        assert!(public_trace_stream_projection(&wrong, company_id).is_err());
        wrong["company_id"] = serde_json::json!(company_id);
        assert!(public_trace_stream_projection(&wrong, company_id).is_ok());
    }

    #[tokio::test]
    async fn trace_query_refuses_unscoped_statements_before_network_io() {
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: "http://127.0.0.1:1".into(),
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            api_bearer_token: None,
            principal_token: None,
        });
        let result = rpc
            .handle(
                methods::QUERY_COMPANY_TRACES,
                serde_json::json!({"statement": "source=another-index-* | head 1"}),
            )
            .await;
        assert!(matches!(
            result,
            Err(RpcError::Failed(message)) if message.contains("otel-v1-apm-span-*")
        ));
    }

    #[tokio::test]
    async fn run_debug_methods_reject_invalid_ids_and_operations_before_network_io() {
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: "http://127.0.0.1:1".into(),
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            api_bearer_token: None,
            principal_token: None,
        });

        let invalid_story = rpc
            .handle(
                methods::READ_COMPANY_RUN_STORY,
                serde_json::json!({"runId": "not-a-run"}),
            )
            .await;
        assert!(matches!(
            invalid_story,
            Err(RpcError::Failed(message)) if message == "run id must be a UUID"
        ));

        let repeated_frame = rpc
            .handle(
                methods::READ_COMPANY_RUN_DIFF,
                serde_json::json!({
                    "runId": "11111111-1111-4111-8111-111111111111",
                    "fromFrameId": "22222222-2222-4222-8222-222222222222",
                    "toFrameId": "22222222-2222-4222-8222-222222222222"
                }),
            )
            .await;
        assert!(matches!(
            repeated_frame,
            Err(RpcError::Failed(message)) if message == "frame diff requires two distinct frame ids"
        ));

        let unsupported_operation = rpc
            .handle(
                methods::PREVIEW_COMPANY_RUN_OPERATION,
                serde_json::json!({
                    "runId": "11111111-1111-4111-8111-111111111111",
                    "frameId": "22222222-2222-4222-8222-222222222222",
                    "operation": "execute"
                }),
            )
            .await;
        assert!(matches!(
            unsupported_operation,
            Err(RpcError::Failed(message)) if message == "operation must be rewind, fork, or replay"
        ));
    }

    #[test]
    fn run_debug_projection_is_bound_to_company_and_run_and_never_mutates_history() {
        let company_id = "00000000-0000-0000-0000-000000000001";
        let run_id = "11111111-1111-4111-8111-111111111111";
        let projected = public_run_debug_projection(
            serde_json::json!({
                "schema": "hsm.company_os.run_story.v1",
                "scope": {"company_id": company_id, "run_id": run_id},
                "run": {"id": run_id, "status": "error"},
                "raw_prompt": "must-not-cross"
            }),
            company_id,
            run_id,
            "run_story",
            "hsm.company_os.run_story.v1",
        )
        .unwrap();
        assert_eq!(projected["historyMutated"], false);
        assert_eq!(projected["companyId"], company_id);
        assert_eq!(projected["runId"], run_id);
        assert!(!projected.to_string().contains("must-not-cross"));

        let wrong_company = serde_json::json!({
            "schema": "hsm.company_os.run_story.v1",
            "scope": {
                "company_id": "00000000-0000-0000-0000-000000000002",
                "run_id": run_id
            }
        });
        assert!(
            public_run_debug_projection(
                wrong_company,
                company_id,
                run_id,
                "run_story",
                "hsm.company_os.run_story.v1"
            )
            .is_err()
        );

        let wrong_run = serde_json::json!({
            "schema": "hsm.company_os.run_story.v1",
            "scope": {
                "company_id": company_id,
                "run_id": "33333333-3333-4333-8333-333333333333"
            }
        });
        assert!(
            public_run_debug_projection(
                wrong_run,
                company_id,
                run_id,
                "run_story",
                "hsm.company_os.run_story.v1"
            )
            .is_err()
        );

        let wrong_schema = serde_json::json!({
            "schema": "hsm.company_os.run_story.v0",
            "scope": {"company_id": company_id, "run_id": run_id}
        });
        assert!(
            public_run_debug_projection(
                wrong_schema,
                company_id,
                run_id,
                "run_story",
                "hsm.company_os.run_story.v1"
            )
            .is_err()
        );
    }

    #[test]
    fn executor_connector_methods_are_registered_and_validate_locally() {
        assert!(CompanySurfacesRpc::handles(
            methods::GET_COMPANY_EXECUTOR_CONNECT_URL
        ));
        assert!(CompanySurfacesRpc::handles(
            methods::READ_COMPANY_EXECUTOR_CONNECTIONS
        ));
        assert!(CompanySurfacesRpc::handles(
            methods::SYNC_COMPANY_EXECUTOR_CONNECTOR
        ));
        assert_eq!(
            validate_executor_namespace(" google_drive ").unwrap(),
            "google_drive"
        );
        assert!(CompanySurfacesRpc::handles(
            methods::READ_COMPANY_MCP_REGISTRY
        ));
        assert!(CompanySurfacesRpc::handles(methods::ADD_COMPANY_CONNECTOR));
        assert!(CompanySurfacesRpc::handles(
            methods::DISCOVER_COMPANY_MCP_TOOLS
        ));
        assert!(CompanySurfacesRpc::handles(
            methods::PROMOTE_COMPANY_MCP_TOOL
        ));
        assert!(CompanySurfacesRpc::handles(
            methods::SEARCH_COMPANY_MCP_DIRECTORY
        ));
        assert!(CompanySurfacesRpc::handles(
            methods::TRUST_COMPANY_MCP_CONNECTOR
        ));
        assert!(CompanySurfacesRpc::handles(
            methods::AUTHENTICATE_COMPANY_MCP_CONNECTOR
        ));
        assert!(CompanySurfacesRpc::handles(
            methods::CONNECT_COMPANY_MCP_CONNECTOR
        ));
        assert!(CompanySurfacesRpc::handles(
            methods::INSTALL_COMPANY_MCP_CONNECTOR
        ));
        assert!(validate_executor_namespace(" ").is_err());
        assert!(validate_executor_namespace("google/drive").is_err());
        assert!(validate_executor_display_name("Google Drive").is_ok());
        assert!(validate_executor_display_name("bad\nname").is_err());
    }

    #[test]
    fn mcp_registry_add_is_validated_before_anything_leaves_the_desktop() {
        assert_eq!(validate_connector_key(" Acme_MCP ").unwrap(), "acme_mcp");
        assert!(validate_connector_key("acme/mcp").is_err());
        assert!(validate_connector_key("").is_err());
        assert!(validate_connector_key("-leading").is_err());

        assert!(validate_mcp_endpoint("https://mcp.example.com/mcp").is_ok());
        assert!(validate_mcp_endpoint("http://127.0.0.1:3849/mcp").is_ok());
        assert!(validate_mcp_endpoint("ftp://mcp.example.com/mcp").is_err());
        // URL credentials are a secret in the one place everything logs.
        assert!(validate_mcp_endpoint("https://user:secret@mcp.example.com/mcp").is_err());

        assert_eq!(
            validate_credential_ref(" ACME_TOKEN ").unwrap(),
            "ACME_TOKEN"
        );

        assert_eq!(
            validate_protocol_version(" 2024-11-05 ").unwrap(),
            "2024-11-05"
        );
        assert!(validate_protocol_version("2025-06-18").is_ok());
        assert!(validate_protocol_version("latest").is_err());
        assert!(validate_protocol_version("2024-11-5").is_err());
        assert!(validate_protocol_version("").is_err());
        // A pasted secret never gets past this seam.
        assert!(validate_credential_ref("sk-live-abc.def").is_err());
        assert!(validate_credential_ref("token with spaces").is_err());
        assert!(validate_credential_ref("3TOKEN").is_err());
    }

    #[test]
    fn executor_browser_handoff_is_loopback_only_and_origin_bound() {
        assert_eq!(
            validate_executor_browser_url(
                "http://127.0.0.1:4788/connect/google_drive?tab=accounts&addAccount=1"
            )
            .unwrap(),
            "http://127.0.0.1:4788/connect/google_drive?tab=accounts&addAccount=1"
        );
        assert_eq!(
            executor_origin("http://127.0.0.1:4788/path?x=1"),
            "http://127.0.0.1:4788"
        );
        for url in [
            "https://accounts.google.com/oauth",
            "http://user:pass@127.0.0.1:4788/",
            "file:///tmp/executor",
            "http://127.0.0.1:not-a-port/",
        ] {
            assert!(
                validate_executor_browser_url(url).is_err(),
                "unexpectedly accepted {url}"
            );
        }
    }

    #[test]
    fn executor_sync_summary_is_secret_free_and_whitelisted() {
        let summary = public_executor_sync_summary(&serde_json::json!({
            "sync": {
                "tool_count": 4,
                "namespaces_found": ["google_drive"],
                "connectors_upserted": ["google_drive"],
                "accounts_upserted": ["executor:google_drive"],
                "tools_synced": 4,
                "skipped_namespaces": [],
                "access_token": "must-not-cross"
            },
            "secret": "must-not-cross"
        }));
        assert_eq!(summary["toolCount"], 4);
        assert_eq!(summary["accountsUpserted"][0], "executor:google_drive");
        assert!(!summary.to_string().contains("must-not-cross"));
        assert!(!summary.to_string().contains("access_token"));
    }

    #[tokio::test]
    async fn agent_chat_methods_are_registered_and_validate_before_network_io() {
        assert!(CompanySurfacesRpc::handles(methods::ENQUEUE_COMPANY_CHAT));
        assert!(CompanySurfacesRpc::handles(methods::OBTAIN_COMPANY_CHAT));
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: "http://127.0.0.1:3050".into(),
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            api_bearer_token: None,
            principal_token: None,
        });
        let invalid = rpc
            .handle(
                methods::ENQUEUE_COMPANY_CHAT,
                serde_json::json!({
                    "content": "",
                    "idempotencyKey": "desktop-message-1"
                }),
            )
            .await;
        assert!(matches!(
            invalid,
            Err(RpcError::Failed(message)) if message == "AgentChat content is required"
        ));
        assert!(validate_chat_input_kind("tool").is_ok());
        assert!(validate_chat_input_kind("model").is_err());
        assert!(validate_chat_content("hello").is_ok());
        assert!(validate_chat_content(" ").is_err());
        assert!(validate_idempotency_key("desktop-message-1").is_ok());
        assert!(validate_idempotency_key(" ").is_err());
        assert!(parse_company_chat_thread_id("00000000-0000-0000-0000-000000000001").is_ok());
        assert!(parse_company_chat_thread_id("local-chat-id").is_err());
    }

    #[test]
    fn workflow_decision_validation_fails_before_network_io() {
        let invalid_id = WorkflowApprovalDecisionParams {
            approval_id: "not-an-approval".into(),
            decision: "approved".into(),
            selected_run_id: None,
            ..Default::default()
        };
        assert_eq!(
            validate_workflow_decision(&invalid_id).unwrap_err(),
            "approval id is not a Company OS approval UUID"
        );

        let invalid_decision = WorkflowApprovalDecisionParams {
            approval_id: "33333333-3333-3333-3333-333333333333".into(),
            decision: "bypass".into(),
            selected_run_id: None,
            ..Default::default()
        };
        assert_eq!(
            validate_workflow_decision(&invalid_decision).unwrap_err(),
            "decision must be approved or rejected"
        );

        let valid = WorkflowApprovalDecisionParams {
            approval_id: "33333333-3333-3333-3333-333333333333".into(),
            decision: " APPROVED ".into(),
            selected_run_id: None,
            ..Default::default()
        };
        let (_, decision) = validate_workflow_decision(&valid).unwrap();
        assert_eq!(decision, "approved");
    }

    #[test]
    fn follow_up_uses_canonical_task_note_route_and_body() {
        assert_eq!(
            client().task_note_url("task/1"),
            "http://127.0.0.1:3050/api/company/tasks/task%2F1/stigmergic-note"
        );
        let body = accepted_follow_up_payload("follow-up-1", "Review the run");
        assert_eq!(
            body["text"],
            "Accepted Company OS follow-up: Review the run"
        );
        assert_eq!(body["meta"]["kind"], "company_os_desktop_follow_up");
        assert_eq!(body["meta"]["follow_up_id"], "follow-up-1");
        assert!(body.get("note").is_none());
    }

    #[test]
    fn agents_projection_is_summary_only_and_sanitized() {
        let company_id = "00000000-0000-0000-0000-000000000001";
        let agents = parse_agents(
            &serde_json::json!({
                "agents": [
                    {
                        "id": "a-1", "name": "builder", "role": "admin",
                        "title": "Practical partner", "status": "active", "sort_order": 2,
                        "briefing": "Implements product work directly.",
                        "adapter_type": "claude-code",
                        "adapter_config": {"api_key": "sk-or-secret", "endpoint": "http://x"},
                        "budget_monthly_cents": 120000,
                        "reports_to": "a-0"
                    },
                    {
                        "id": "a-2", "name": "berdy", "role": "member",
                        "status": "paused", "sort_order": 1,
                        "briefing": "Authorization: Bearer sk-or-v1-leaked"
                    },
                    {"name": "no-id-row", "role": "member"}
                ]
            }),
            company_id,
        );
        assert_eq!(agents.len(), 2, "a row without an id must be dropped");
        assert_eq!(agents[0].agent_id, "a-1");
        assert_eq!(agents[0].company_id, company_id);
        assert_eq!(agents[0].adapter_type.as_deref(), Some("claude-code"));
        assert_eq!(agents[0].reports_to.as_deref(), Some("a-0"));
        assert_eq!(agents[0].sort_order, 2);
        assert_eq!(agents[1].status, "paused");
        // The briefing that contained credential-shaped text crosses redacted.
        assert!(
            !agents[1]
                .briefing
                .as_deref()
                .unwrap_or("")
                .contains("sk-or-")
        );
        // The budget is an operational field the roster editor owns…
        assert_eq!(agents[0].budget_monthly_cents, Some(120_000));
        // …but the projection has no adapter-config surface at all.
        let serialized = serde_json::to_string(&agents).unwrap();
        assert!(!serialized.contains("adapterConfig"));
        assert!(!serialized.contains("sk-or-secret"));
        assert!(!serialized.contains("endpoint"));
    }

    #[test]
    fn patch_body_distinguishes_unchanged_cleared_and_set_fields() {
        // Absent fields never enter the body; explicit null (and empty
        // strings) clear; values are forwarded with edge whitespace trimmed.
        let params: PatchAgentParams = serde_json::from_value(serde_json::json!({
            "agentId": "00000000-0000-0000-0000-000000000009",
            "title": null,
            "briefing": "Persona text.  ",
            "budgetMonthlyCents": 120000,
            "reportsTo": ""
        }))
        .unwrap();
        let body = patch_agent_body(&params).unwrap();
        assert_eq!(body["title"], Value::Null);
        assert_eq!(body["briefing"], "Persona text.");
        assert_eq!(body["budget_monthly_cents"], 120000);
        assert_eq!(body["reports_to"], Value::Null);
        assert!(body.get("status").is_none(), "absent field must not cross");

        let unchanged: PatchAgentParams = serde_json::from_value(serde_json::json!({
            "agentId": "00000000-0000-0000-0000-000000000009"
        }))
        .unwrap();
        assert_eq!(patch_agent_body(&unchanged).unwrap_err(), "nothing to save");
    }

    #[test]
    fn roster_name_rule_mirrors_the_server() {
        assert!(valid_roster_name("agt_builder"));
        assert!(valid_roster_name("push-back2"));
        assert!(!valid_roster_name(""));
        assert!(!valid_roster_name("has space"));
        assert!(!valid_roster_name("Agt. Builder"));
        assert!(!valid_roster_name(&"x".repeat(129)));
    }

    #[test]
    fn mutation_failures_map_to_operator_messages() {
        use reqwest::StatusCode;
        assert_eq!(mutation_failure(StatusCode::OK, ""), None);
        assert_eq!(mutation_failure(StatusCode::CREATED, "{}"), None);
        assert!(
            mutation_failure(StatusCode::FORBIDDEN, "{}")
                .unwrap()
                .contains("owner or admin authority required")
        );
        assert_eq!(
            mutation_failure(
                StatusCode::CONFLICT,
                r#"{"error":"agent name already exists in this company"}"#
            )
            .unwrap(),
            "Company OS returned HTTP 409: agent name already exists in this company"
        );
        assert_eq!(
            mutation_failure(StatusCode::INTERNAL_SERVER_ERROR, "not json").unwrap(),
            "Company OS returned HTTP 500"
        );
    }

    #[test]
    fn patch_body_fails_closed_on_malformed_values() {
        let agent_id = "00000000-0000-0000-0000-000000000009";
        let bad_manager = PatchAgentParams {
            agent_id: agent_id.into(),
            reports_to: Some(Some("the-boss".into())),
            ..Default::default()
        };
        assert!(patch_agent_body(&bad_manager).is_err());
        let negative_budget = PatchAgentParams {
            agent_id: agent_id.into(),
            budget_monthly_cents: Some(Some(-5)),
            ..Default::default()
        };
        assert!(patch_agent_body(&negative_budget).is_err());
        let blank_status = PatchAgentParams {
            agent_id: agent_id.into(),
            status: Some("  ".into()),
            ..Default::default()
        };
        assert!(patch_agent_body(&blank_status).is_err());
    }

    #[test]
    fn agents_request_clamps_the_roster_limit() {
        assert_eq!(roster_limit(None), 200);
        assert_eq!(roster_limit(Some(0)), 1);
        assert_eq!(roster_limit(Some(2_000)), 500);
    }

    #[test]
    fn roster_projection_extracts_only_skill_refs_from_adapter_config() {
        let row = serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000009",
            "name": "builder",
            "role": "worker",
            "status": "active",
            "adapter_config": {
                "token": "must-not-cross",
                "paperclip": {"skills": ["research", "writing", "Research"]}
            }
        });
        let agent = parse_agent_row(&row, "00000000-0000-0000-0000-000000000001").unwrap();
        assert_eq!(agent.skill_refs, vec!["research", "writing"]);
        let serialized = serde_json::to_string(&agent).unwrap();
        assert!(!serialized.contains("must-not-cross"));
        assert!(!serialized.contains("adapter_config"));
    }

    #[test]
    fn company_skill_catalog_is_reduced_to_public_metadata() {
        let skills = parse_skills(
            &serde_json::json!({"skills": [{
                "id": "00000000-0000-0000-0000-000000000010",
                "slug": "research",
                "name": "Research",
                "description": "Find and verify evidence.",
                "body": "private lazy instructions",
                "skill_path": "skills/research/SKILL.md",
                "source": "agentskills",
                "updated_at": "2026-08-20T00:00:00Z"
            }]}),
            "00000000-0000-0000-0000-000000000001",
        );
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].slug, "research");
        assert!(
            !serde_json::to_string(&skills)
                .unwrap()
                .contains("private lazy instructions")
        );
    }

    #[test]
    fn connector_projection_keeps_identity_facts_and_drops_credentials() {
        let connectors = parse_connectors(&serde_json::json!({
            "templates": [{
                "key": "github", "label": "GitHub", "category": "dev",
                "provider_key": "github", "auth_mode": "bearer",
                "native_runtime": "native_or_mcp", "notes": "Code hosting.",
                "executor_namespace": "github_rest",
                "trigger_kinds": ["webhook", "poll"],
                "configured_connectors": 1, "linked_accounts": 1, "catalog_tools": 12,
                "token": "must-not-cross"
            }]
        }));
        let accounts = parse_connector_accounts(&serde_json::json!({
            "accounts": [{
                "id": "account-1", "provider": "github", "account_ref": "octo",
                "account_label": "Work", "connector_key": "github", "status": "active",
                "scopes": ["repo", "issues"], "has_auth_state": true,
                "token_refresh_status": "healthy", "last_success_at": "2026-08-20T00:00:00Z",
                "auth_state": {"access_token": "secret"}, "access_token_hint": "[redacted]"
            }]
        }));
        assert_eq!(connectors.len(), 1);
        assert_eq!(connectors[0].catalog_tools, 12);
        assert_eq!(
            connectors[0].executor_namespace.as_deref(),
            Some("github_rest")
        );
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].account_ref, "octo");
        assert!(accounts[0].has_auth_state);
        let serialized = serde_json::to_string(&(connectors, accounts)).unwrap();
        assert!(!serialized.contains("must-not-cross"));
        assert!(!serialized.contains("access_token"));
        assert!(!serialized.contains("secret"));
    }

    #[test]
    fn goal_context_preserves_description_without_inventing_success_criteria() {
        let goals = parse_goals(
            &serde_json::json!({"goals": [
                {"id": "g1", "title": "Launch", "description": "Help operators finish their work"},
                {"id": "g2", "title": "Older goal"}
            ]}),
            "company",
        );
        let projected = serde_json::to_value(goals).unwrap();
        assert_eq!(
            projected[0]["description"],
            "Help operators finish their work"
        );
        assert!(projected[1].get("description").is_none());
        assert!(projected[0].get("successCriteria").is_none());
    }

    #[test]
    fn contribution_context_uses_governance_columns_only() {
        let activity = parse_activity(&serde_json::json!({"events": [{
            "id": "event-1", "actor": "operator-7", "action": "run_feedback_recorded",
            "origin": "external",
            "subject_type": "task", "subject_id": "task-3",
            "payload": {"actor": "forged-actor", "brief": "private brief"}
        }, {
            "id": "event-2", "payload": {"actor": "forged-actor", "action": "approved"}
        }]}));
        let projected = serde_json::to_value(activity).unwrap();
        assert_eq!(projected[0]["actor"], "operator-7");
        assert_eq!(projected[0]["origin"], "external");
        assert_eq!(projected[0]["action"], "run_feedback_recorded");
        assert_eq!(projected[0]["summary"], "Feedback recorded for agent run");
        assert_eq!(projected[0]["subjectType"], "task");
        assert_eq!(projected[0]["subjectId"], "task-3");
        assert!(projected[1].get("actor").is_none());
        assert!(projected[1].get("action").is_none());
        assert!(!projected.to_string().contains("private brief"));
        assert!(!projected.to_string().contains("forged-actor"));
    }

    #[test]
    fn activity_projection_drops_model_payloads() {
        let value = parse_activity(&serde_json::json!({
            "events": [
                {
                    "id": "r1", "action": "workspace_file_written",
                    "createdAt": "2026-08-17T12:00:00Z", "origin": "system",
                    "payload": {"result": {"path": "notes/a.md"}, "privateReasoning": "secret"}
                },
                {
                    "id": "tool-1", "action": "tool_call_completed",
                    "createdAt": "2026-08-17T12:01:00Z", "payload": {
                        "tool_name": "shell", "success": true,
                        "rawInput": {"command": "cat secret"}
                    }
                },
                {
                    "id": "evidence-1", "action": "evidence_recorded",
                    "createdAt": "2026-08-17T12:02:00Z", "payload": {
                        "evidence_id": "e-1", "digest": "sha256:known"
                    }
                },
                {
                    "id": "trace-1", "action": "trace_step_recorded",
                    "createdAt": "2026-08-17T12:03:00Z", "payload": {}
                }
            ]
        }));
        assert_eq!(value.len(), 4);
        assert_eq!(value[0].receipt_id.as_deref(), Some("r1"));
        assert_eq!(value[0].source_path.as_deref(), Some("notes/a.md"));
        assert_eq!(value[1].kind, "tool");
        assert_eq!(value[1].tool_name.as_deref(), Some("shell"));
        assert_eq!(value[1].status, "succeeded");
        assert_eq!(value[2].kind, "evidence");
        assert_eq!(value[2].evidence_id.as_deref(), Some("e-1"));
        assert_eq!(value[2].source_path, None);
        assert_eq!(value[2].digest.as_deref(), Some("sha256:known"));
        assert_eq!(value[3].kind, "trace");
        assert!(
            !serde_json::to_string(&value)
                .unwrap()
                .contains("privateReasoning")
        );
        assert!(!serde_json::to_string(&value).unwrap().contains("rawInput"));
    }

    #[test]
    fn blob_artifact_subject_becomes_clickable_verified_evidence() {
        let artifact_id = "00000000-0000-0000-0000-000000000001";
        let value = parse_activity(&serde_json::json!({
            "events": [{
                "id": "spill-1",
                "action": "agent_tool_result_spilled",
                "subject_type": "blob_artifact",
                "subject_id": artifact_id,
                "createdAt": "2026-08-17T12:04:00Z",
                "payload": {
                    "schema": "company_os.agent_tool_result_spill.v1",
                    "content_digest": "sha256:known"
                }
            }]
        }));

        assert_eq!(value.len(), 1);
        assert_eq!(value[0].kind, "evidence");
        assert_eq!(value[0].evidence_id.as_deref(), Some(artifact_id));
        assert_eq!(value[0].digest.as_deref(), Some("sha256:known"));
    }

    #[test]
    fn activity_context_matches_only_explicit_chat_identity() {
        let mut value = serde_json::json!({
            "events": [
                {"id": "same", "payload": {"chatId": "chat-a"}},
                {"id": "nested", "payload": {"meta": {"session_id": "chat-a"}}},
                {"id": "different", "payload": {"message": "chat-a"}},
                {"id": "other", "payload": {"chat_id": "chat-b"}}
            ]
        });
        let events = value
            .get_mut("events")
            .and_then(Value::as_array_mut)
            .expect("fixture events");
        events.retain(|event| event_matches_chat(event, "chat-a"));
        assert_eq!(
            events
                .iter()
                .filter_map(|event| event.get("id").and_then(Value::as_str))
                .collect::<Vec<_>>(),
            vec!["same", "nested"]
        );
    }

    #[test]
    fn activity_context_filters_before_applying_limit() {
        let mut events = vec![
            serde_json::json!({"id": "other", "payload": {"chatId": "chat-b"}}),
            serde_json::json!({"id": "same", "payload": {"chatId": "chat-a"}}),
        ];
        filter_activity_events(&mut events, Some("chat-a"), 1);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["id"], "same");
    }
}
