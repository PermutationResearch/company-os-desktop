//! Read-only Company OS projections for the native desktop viewport.
//!
//! Company OS remains authoritative for identity, task state, approvals,
//! evidence, receipts, and terminal outcomes. These types are deliberately
//! separate from Zeron's persistent `Space` and `Chat` records: the desktop
//! may cache this projection, but it cannot promote cached state into business
//! truth or manufacture authority.

mod business_cards;
pub use business_cards::{BusinessCard, BusinessCards, CARD_KINDS, project_business_cards};
mod source_sync;
pub use source_sync::{CompanySourceSync, SourceSync, project_source_sync};
pub mod workflow_story;
pub use workflow_story::*;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::Path;
use zeron_proto::{AgentEvent, DoneStatus, ToolCall, ToolDiff, UserInputQuestion};

pub const PROJECTION_SCHEMA: &str = "company_os.viewport_projection.v1";
pub const EVENT_SCHEMA: &str = "company_os.viewport_event.v1";
pub const EXTENSION_REGISTRY_SCHEMA: &str = "hsm.company_os.extension_registry.v1";
pub const EXTENSION_ADMISSION_SCHEMA: &str = "hsm.company_os.extension_admission.v1";
pub const EXTENSION_INSPECTION_SCHEMA: &str = "hsm.company_os.extension_inspection.v1";
pub const EXTENSION_STORE_SCHEMA: &str = "hsm.company_os.extension_store.v1";
pub const EXTENSION_DOCTOR_SCHEMA: &str = "hsm.company_os.extension_doctor.v1";
pub const EXTENSION_DEBUG_SCHEMA: &str = "hsm.company_os.extension_debug.v1";
pub const EXTENSION_RUNTIME_SCHEMA: &str = "hsm.company_os.extension_runtime.v1";
pub const EXTENSION_MCP_SCHEMA: &str = "hsm.company_os.extension_mcp_declaration.v1";
pub const EXTENSION_BROKER_SCHEMA: &str = "hsm.company_os.extension_broker_contribution.v1";
pub const EXTENSION_DEV_LINK_SCHEMA: &str = "hsm.company_os.extension_dev_link.v1";
/// Versioned projections used by the native Company OS home and activity
/// surfaces.  These are read-only views; mutations still cross the governed
/// Company OS HTTP adapter and return a receipt.
pub const COMPANY_HOME_SCHEMA: &str = "company_os.desktop_home.v1";
pub const ACTIVITY_SCHEMA: &str = "company_os.desktop_activity.v1";
pub const FOLLOW_UP_SCHEMA: &str = "company_os.desktop_follow_up.v1";
pub const WORKSPACE_FILE_SCHEMA: &str = "company_os.desktop_workspace_file.v1";
pub const COMPANY_EVIDENCE_SCHEMA: &str = "company_os.desktop_evidence_file.v1";
pub const WORKSPACE_EDIT_RECEIPT_SCHEMA: &str = "company_os.desktop_workspace_edit_receipt.v1";
pub const MEMORY_HEALTH_SCHEMA: &str = "company_os.desktop_memory_health.v1";
pub const COMPANY_AGENTS_SCHEMA: &str = "company_os.desktop_agents.v1";
pub const COMPANY_SKILLS_SCHEMA: &str = "company_os.desktop_skills.v1";
pub const COMPANY_CONNECTORS_SCHEMA: &str = "company_os.desktop_connectors.v1";
/// The ranked, evidence-backed decision queue. The server owns ranking and
/// source eligibility; the desktop only renders this read model and forwards
/// governed decisions.
pub const COMPANY_PULSE_SCHEMA: &str = "company_os.outcome_radar.v1";

const MAX_PUBLIC_TEXT_CHARS: usize = 8_192;
const REDACTED: &str = "[redacted by Company OS]";

/// Secret-free, read-only projection of Company OS' canonical extension
/// registry. This is the only extension shape allowed to cross from the
/// authenticated engine into RPC/UI state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionCatalogProjection {
    pub company_id: String,
    #[serde(default)]
    pub extensions: Vec<ExtensionProjection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionProjection {
    pub extension_id: String,
    pub version: String,
    pub publisher: String,
    pub status: String,
    pub generation_epoch: i64,
    #[serde(default)]
    pub requested_capabilities: Vec<String>,
    #[serde(default)]
    pub granted_capabilities: Vec<String>,
}

/// Forward-compatible, secret-free response from one of Company OS'
/// extension admission, discovery, inspection, or diagnostic endpoints.
///
/// Endpoint-specific fields remain JSON so the desktop can render additive
/// catalog metadata without becoming a second source of extension truth. The
/// decoder below validates the company/schema boundary and removes private
/// manifest, signature, credential, and reasoning fields recursively before
/// this value is allowed across RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionEndpointProjection {
    pub schema: String,
    pub company_id: String,
    #[serde(flatten)]
    pub public: Map<String, Value>,
}

/// Decode a versioned Company OS extension endpoint response and retain only
/// public catalog/diagnostic fields. Unknown schemas, cross-company payloads,
/// and non-object responses fail closed.
pub fn decode_extension_endpoint_response(
    bytes: &[u8],
    expected_company_id: &str,
    expected_schema: &str,
) -> Result<ExtensionEndpointProjection, ProjectionError> {
    let supported = matches!(
        expected_schema,
        EXTENSION_ADMISSION_SCHEMA
            | EXTENSION_INSPECTION_SCHEMA
            | EXTENSION_STORE_SCHEMA
            | EXTENSION_DOCTOR_SCHEMA
            | EXTENSION_DEBUG_SCHEMA
            | EXTENSION_RUNTIME_SCHEMA
            | EXTENSION_MCP_SCHEMA
            | EXTENSION_BROKER_SCHEMA
            | EXTENSION_DEV_LINK_SCHEMA
    );
    if !supported {
        return Err(ProjectionError::UnsupportedExtensionEndpointSchema {
            expected: "known Company OS extension endpoint schema".to_owned(),
            actual: expected_schema.to_owned(),
        });
    }

    let mut object = serde_json::from_slice::<Value>(bytes)
        .map_err(|error| ProjectionError::Decode(error.to_string()))?
        .as_object()
        .cloned()
        .ok_or_else(|| ProjectionError::Decode("extension response must be an object".into()))?;
    let schema = object
        .remove("schema")
        .and_then(|value| value.as_str().map(ToOwned::to_owned))
        .ok_or_else(|| ProjectionError::Decode("extension response lacks schema".into()))?;
    if schema != expected_schema {
        return Err(ProjectionError::UnsupportedExtensionEndpointSchema {
            expected: expected_schema.to_owned(),
            actual: schema,
        });
    }
    let company_id = object
        .remove("companyId")
        .and_then(|value| value.as_str().map(ToOwned::to_owned))
        .ok_or_else(|| ProjectionError::Decode("extension response lacks companyId".into()))?;
    if company_id != expected_company_id {
        return Err(ProjectionError::CompanyMismatch {
            expected: expected_company_id.to_owned(),
            actual: company_id,
        });
    }

    let Value::Object(public) = sanitize_extension_public_value(Value::Object(object)) else {
        unreachable!("object sanitization preserves the outer shape")
    };
    Ok(ExtensionEndpointProjection {
        schema: expected_schema.to_owned(),
        company_id: expected_company_id.to_owned(),
        public,
    })
}

fn sanitize_extension_public_value(value: Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .filter_map(|(key, value)| {
                    let normalized = key
                        .chars()
                        .filter(|character| character.is_ascii_alphanumeric())
                        .collect::<String>()
                        .to_ascii_lowercase();
                    let private = [
                        "token",
                        "apikey",
                        "authorization",
                        "cookie",
                        "password",
                        "secret",
                        "privatekey",
                        "filonekey",
                        "filonebucket",
                        "objectkey",
                        "sourcepath",
                        "manifest",
                        "signature",
                        "rawinput",
                        "privatereasoning",
                        "chainofthought",
                    ]
                    .iter()
                    .any(|needle| normalized.contains(needle));
                    (!private).then(|| (key, sanitize_extension_public_value(value)))
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(sanitize_extension_public_value)
                .collect(),
        ),
        Value::String(text) => Value::String(sanitize_public_text(&text)),
        other => other,
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExtensionRegistryResponse {
    schema: String,
    company_id: String,
    extensions: Vec<ExtensionRegistryWireEntry>,
    count: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExtensionRegistryWireEntry {
    company_id: String,
    extension_id: String,
    version: String,
    publisher: String,
    status: String,
    generation_epoch: i64,
    #[serde(default)]
    requested_capabilities: Vec<String>,
    #[serde(default)]
    granted_capabilities: Vec<String>,
}

/// Decode and validate the versioned Company OS registry response at the host
/// seam. Raw registry rows (including manifests and internal identifiers) are
/// deliberately discarded here rather than carried through the desktop.
pub fn decode_extension_catalog_response(
    bytes: &[u8],
    expected_company_id: &str,
) -> Result<ExtensionCatalogProjection, ProjectionError> {
    let response = serde_json::from_slice::<ExtensionRegistryResponse>(bytes)
        .map_err(|error| ProjectionError::Decode(error.to_string()))?;
    if response.schema != EXTENSION_REGISTRY_SCHEMA {
        return Err(ProjectionError::UnsupportedExtensionRegistrySchema(
            response.schema,
        ));
    }
    if response.company_id != expected_company_id {
        return Err(ProjectionError::CompanyMismatch {
            expected: expected_company_id.to_owned(),
            actual: response.company_id,
        });
    }
    if response.count != response.extensions.len() {
        return Err(ProjectionError::Decode(format!(
            "extension registry count {} does not match {} entries",
            response.count,
            response.extensions.len()
        )));
    }

    let mut extensions = Vec::with_capacity(response.extensions.len());
    for entry in response.extensions {
        if entry.company_id != expected_company_id {
            return Err(ProjectionError::CompanyMismatch {
                expected: expected_company_id.to_owned(),
                actual: entry.company_id,
            });
        }
        extensions.push(ExtensionProjection {
            extension_id: sanitize_public_text(&entry.extension_id),
            version: sanitize_public_text(&entry.version),
            publisher: sanitize_public_text(&entry.publisher),
            status: sanitize_public_text(&entry.status),
            generation_epoch: entry.generation_epoch,
            requested_capabilities: entry
                .requested_capabilities
                .into_iter()
                .map(|capability| sanitize_public_text(&capability))
                .collect(),
            granted_capabilities: entry
                .granted_capabilities
                .into_iter()
                .map(|capability| sanitize_public_text(&capability))
                .collect(),
        });
    }

    Ok(ExtensionCatalogProjection {
        company_id: expected_company_id.to_owned(),
        extensions,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedAuthority {
    pub company_id: String,
    pub principal: String,
    #[serde(default)]
    pub scopes: Vec<String>,
}

impl VerifiedAuthority {
    pub fn new(
        company_id: impl Into<String>,
        principal: impl Into<String>,
        scopes: Vec<String>,
    ) -> Result<Self, ProjectionError> {
        let company_id = company_id.into();
        let principal = principal.into();
        if company_id.trim().is_empty() || principal.trim().is_empty() {
            return Err(ProjectionError::MissingVerifiedAuthority);
        }
        Ok(Self {
            company_id,
            principal,
            scopes,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    Running,
    ApprovalRequired,
    Overdue,
    Exception,
    CompletedUnseen,
    Idle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyWorkspaceProjection {
    pub viewport_space_id: String,
    pub company_id: String,
    pub name: String,
    pub cache_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSessionProjection {
    pub viewport_session_id: String,
    pub task_id: String,
    pub company_id: String,
    pub title: String,
    pub state: String,
    pub attention: AttentionKind,
    pub assigned_agent: Option<String>,
    pub due_at: Option<DateTime<Utc>>,
    pub cache_only: bool,
    /// Canonical Company OS goal link.  Kept optional for older projections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_goal_id: Option<String>,
}

/// A goal row projected from the Company OS ledger.  The desktop may select
/// and filter these rows but never persists a local kanban copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalProjection {
    pub goal_id: String,
    pub company_id: String,
    pub title: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_goal_id: Option<String>,
    /// Purpose supplied by the canonical goal ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub cache_only: bool,
}

/// Advisory next-step chip.  A chip is not a local task: accepting it must
/// call a Company OS task/feedback route and receive a receipt-bound result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowUpProjection {
    pub follow_up_id: String,
    pub title: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub advisory_only: bool,
    /// `true` only when Company OS explicitly projects this item from the
    /// current chat/turn.  The flywheel recommendation feed is global and
    /// therefore remains `false` even when it is displayed from the desktop.
    #[serde(default)]
    pub response_linked: bool,
}

/// Sanitized activity row for the native timeline.  It intentionally has no
/// model text, tool input, provider stream event, or arbitrary payload field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityProjection {
    /// Attribution from governance columns; actor text alone does not verify
    /// that an event belongs to the signed-in user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub event_id: String,
    pub kind: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    pub summary: String,
    pub occurred_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryHealthProjection {
    pub schema: String,
    /// Estimated resident bytes owned by warm document handles.
    pub resident_bytes: u64,
    /// Budget for warm document handles, not the whole native process.
    pub budget_bytes: u64,
    pub warm_documents: u32,
    /// Current process footprint when the host can sample it. Optional for
    /// compatibility with older engines and unsupported platforms.
    #[serde(default)]
    pub process_resident_bytes: Option<u64>,
    /// Current macOS physical footprint used for whole-process pressure
    /// classification. Absent on platforms without an equivalent sampler.
    #[serde(default)]
    pub process_physical_footprint_bytes: Option<u64>,
    /// Process high-water footprint for diagnosis of allocator/GPU churn.
    #[serde(default)]
    pub process_peak_resident_bytes: Option<u64>,
    /// Lifetime macOS physical-footprint high-water mark when available.
    #[serde(default)]
    pub process_peak_physical_footprint_bytes: Option<u64>,
    /// Soft whole-process budget used for pressure classification.
    #[serde(default)]
    pub process_budget_bytes: Option<u64>,
    pub pressure: String,
    pub mitigation: Option<String>,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyHomeProjection {
    pub schema: String,
    pub company_id: String,
    #[serde(default)]
    pub goals: Vec<GoalProjection>,
    #[serde(default)]
    pub tasks: Vec<TaskSessionProjection>,
    #[serde(default)]
    pub follow_ups: Vec<FollowUpProjection>,
    #[serde(default)]
    pub activity: Vec<ActivityProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryHealthProjection>,
}

/// One ranked opportunity from Company OS' Outcome Radar. This is deliberately
/// a proposal, not an executable instruction: accepting it must create a
/// canonical task and record a decision receipt server-side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PulseOpportunityProjection {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub summary: String,
    pub source: String,
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub owner_persona: Option<String>,
    pub priority: i32,
    pub next_action: String,
    pub requires_human: bool,
    pub ranking_factors: PulseRankingFactors,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PulseRankingFactors {
    pub impact: f64,
    pub urgency: f64,
    pub confidence: f64,
    pub effort: f64,
    pub risk: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PulseSummaryProjection {
    pub count: usize,
    pub proposal_only: bool,
    #[serde(default)]
    pub source_families: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CompanyPulseProjection {
    pub schema: String,
    pub company_id: String,
    pub opportunities: Vec<PulseOpportunityProjection>,
    pub summary: PulseSummaryProjection,
    pub generated_at: String,
}

/// One workforce agent projected from the governed `company_agents` roster.
/// Adapter configuration (which can carry credentials) never crosses this
/// seam; operational fields the roster editor owns — title, briefing, status,
/// budget, reports-to — do. Mutations still cross the admission-checked
/// Company OS HTTP routes and record receipts server-side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyAgentProjection {
    pub agent_id: String,
    pub company_id: String,
    pub name: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Sanitized persona text (the roster's `briefing` column).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub briefing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports_to: Option<String>,
    /// Which execution adapter runs this agent (type only — never its config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_monthly_cents: Option<i64>,
    pub status: String,
    #[serde(default)]
    pub sort_order: i32,
    /// Secret-free refs extracted from `adapter_config.paperclip.skills` (or
    /// the legacy capabilities fallback) at the engine boundary.
    #[serde(default)]
    pub skill_refs: Vec<String>,
}

/// The read-only workforce gallery projection for the native Agents surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyAgentsProjection {
    pub schema: String,
    pub company_id: String,
    #[serde(default)]
    pub agents: Vec<CompanyAgentProjection>,
}

/// One imported Company OS skill template. The native surface intentionally
/// receives catalog metadata only; full SKILL.md instructions remain lazy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanySkillProjection {
    pub skill_id: String,
    pub company_id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub skill_path: String,
    pub source: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanySkillsProjection {
    pub schema: String,
    pub company_id: String,
    #[serde(default)]
    pub skills: Vec<CompanySkillProjection>,
}

/// One connector template from the governed Company OS catalog. This mirrors
/// the integrations.sh registry model (service + supported runtime facts),
/// while keeping account credentials and provider configuration engine-side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyConnectorProjection {
    pub key: String,
    pub label: String,
    pub category: String,
    pub provider_key: String,
    pub auth_mode: String,
    pub native_runtime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_namespace: Option<String>,
    pub notes: String,
    #[serde(default)]
    pub trigger_kinds: Vec<String>,
    #[serde(default)]
    pub configured_connectors: i64,
    #[serde(default)]
    pub linked_accounts: i64,
    #[serde(default)]
    pub catalog_tools: i64,
    /// Reviewed tools that are installed when an account is connected.
    #[serde(default)]
    pub native_tool_count: i64,
}

/// Secret-free identity for a linked connector account. `auth_state`, access
/// tokens, refresh tokens, credential-provider payloads, and endpoint config
/// are deliberately absent from the viewport contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyConnectorAccountProjection {
    pub account_id: String,
    pub provider: String,
    pub account_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_key: Option<String>,
    pub status: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub has_auth_state: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_refresh_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyConnectorsProjection {
    pub schema: String,
    pub company_id: String,
    #[serde(default)]
    pub connectors: Vec<CompanyConnectorProjection>,
    #[serde(default)]
    pub accounts: Vec<CompanyConnectorAccountProjection>,
    #[serde(default)]
    pub active_sessions: i64,
    #[serde(default)]
    pub active_triggers: i64,
    #[serde(default)]
    pub mcp_gateway_configured: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileProjection {
    pub schema: String,
    pub path: String,
    pub encoding: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub byte_len: u64,
}

/// Bounded, authenticated content returned for a Company OS evidence artifact.
/// The desktop receives bytes only after the server has checked tenant scope,
/// the indexed size, and the server-owned content digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceFileProjection {
    pub schema: String,
    pub evidence_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub encoding: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub byte_len: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEditReceiptProjection {
    pub schema: String,
    pub company_id: String,
    pub receipt_id: String,
    pub intent_id: Option<String>,
    pub path: String,
    pub byte_len: u64,
    pub status: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceReceiptProjection {
    pub receipt_id: String,
    pub task_id: String,
    pub label: String,
    pub source: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalProjection {
    pub approval_id: String,
    pub task_id: String,
    pub title: String,
    pub status: String,
    pub review_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposedChangeProjection {
    pub task_id: String,
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewportSnapshot {
    pub schema: String,
    pub generated_at: DateTime<Utc>,
    /// Always false. Only Company OS may own authoritative business state.
    pub authoritative: bool,
    pub authority: VerifiedAuthority,
    #[serde(default)]
    pub companies: Vec<CompanyWorkspaceProjection>,
    #[serde(default)]
    pub tasks: Vec<TaskSessionProjection>,
    #[serde(default)]
    pub evidence: Vec<EvidenceReceiptProjection>,
    #[serde(default)]
    pub approvals: Vec<ApprovalProjection>,
    #[serde(default)]
    pub proposed_changes: Vec<ProposedChangeProjection>,
}

impl ViewportSnapshot {
    pub fn new(authority: VerifiedAuthority) -> Self {
        Self {
            schema: PROJECTION_SCHEMA.to_owned(),
            generated_at: Utc::now(),
            authoritative: false,
            authority,
            companies: Vec::new(),
            tasks: Vec::new(),
            evidence: Vec::new(),
            approvals: Vec::new(),
            proposed_changes: Vec::new(),
        }
    }

    pub fn validate_cache_boundary(&self) -> Result<(), ProjectionError> {
        if self.schema != PROJECTION_SCHEMA {
            return Err(ProjectionError::UnsupportedSchema(self.schema.clone()));
        }
        if self.authoritative {
            return Err(ProjectionError::LocalAuthorityForbidden);
        }
        if self.authority.company_id.trim().is_empty() || self.authority.principal.trim().is_empty()
        {
            return Err(ProjectionError::MissingVerifiedAuthority);
        }
        Ok(())
    }
}

/// Read a host-produced projection cache. Deserialization is followed by the
/// authority-boundary validation; a forged `authoritative: true` cache is
/// rejected rather than rendered.
pub fn load_viewport_cache(path: &Path) -> Result<ViewportSnapshot, ProjectionError> {
    let bytes = std::fs::read(path).map_err(|error| ProjectionError::Io(error.to_string()))?;
    let snapshot = serde_json::from_slice::<ViewportSnapshot>(&bytes)
        .map_err(|error| ProjectionError::Decode(error.to_string()))?;
    snapshot.validate_cache_boundary()?;
    Ok(snapshot)
}

/// Persist only a validated read-only projection. This is deliberately a
/// plain cache file, not a write into Comet's `Space`/`Chat` Loro documents.
pub fn save_viewport_cache(
    path: &Path,
    snapshot: &ViewportSnapshot,
) -> Result<(), ProjectionError> {
    snapshot.validate_cache_boundary()?;
    let parent = path.parent().ok_or_else(|| {
        ProjectionError::Io("viewport cache path has no parent directory".to_owned())
    })?;
    std::fs::create_dir_all(parent).map_err(|error| ProjectionError::Io(error.to_string()))?;
    let temporary = path.with_extension("tmp");
    let bytes =
        serde_json::to_vec(snapshot).map_err(|error| ProjectionError::Decode(error.to_string()))?;
    std::fs::write(&temporary, bytes).map_err(|error| ProjectionError::Io(error.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| ProjectionError::Io(error.to_string()))?;
    }
    std::fs::rename(&temporary, path).map_err(|error| ProjectionError::Io(error.to_string()))
}

/// Sidebar order: approvals, overdue work and exceptions demand attention;
/// running work follows, then unseen completions and idle tasks.
pub fn sidebar_tasks(snapshot: &ViewportSnapshot) -> Vec<&TaskSessionProjection> {
    let mut tasks = snapshot.tasks.iter().collect::<Vec<_>>();
    tasks.sort_by_key(|task| {
        let rank = match task.attention {
            AttentionKind::ApprovalRequired => 0,
            AttentionKind::Overdue => 1,
            AttentionKind::Exception => 2,
            AttentionKind::Running => 3,
            AttentionKind::CompletedUnseen => 4,
            AttentionKind::Idle => 5,
        };
        (rank, task.due_at, task.title.to_ascii_lowercase())
    });
    tasks
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CompanyOsEvent {
    Trace {
        label: String,
    },
    ToolStarted {
        call_id: String,
        name: String,
        #[serde(default)]
        input: Value,
    },
    ToolCompleted {
        call_id: String,
        success: bool,
        #[serde(default)]
        output: String,
    },
    ApprovalRequired {
        approval_id: String,
        title: String,
        reason: String,
        review_url: String,
    },
    Evidence {
        receipt_id: String,
        label: String,
        source: String,
        summary: String,
    },
    ProposedDiff {
        call_id: String,
        path: String,
        old_text: Option<String>,
        new_text: String,
    },
    Final {
        reply: String,
        success: bool,
    },
    Interrupted {
        reason: String,
    },
}

impl CompanyOsEvent {
    /// Convert a governed event into the existing Comet transcript model.
    /// Private reasoning and raw secret-shaped fields are removed before an
    /// event reaches the UI or its local cache.
    pub fn into_agent_events(self) -> Vec<AgentEvent> {
        match self {
            Self::Trace { label } => vec![AgentEvent::ReasoningDelta {
                text: sanitize_public_text(&label),
            }],
            Self::ToolStarted {
                call_id,
                name,
                input,
            } => vec![AgentEvent::ToolCall {
                id: call_id,
                call: ToolCall::Unknown {
                    name: sanitize_public_text(&name),
                    input: Some(redact_json(input)),
                },
            }],
            Self::ToolCompleted {
                call_id,
                success,
                output,
            } => vec![AgentEvent::ToolResult {
                id: call_id,
                is_error: !success,
                output: Some(sanitize_public_text(&output)),
                diff: None,
            }],
            Self::ApprovalRequired {
                approval_id,
                title,
                reason,
                review_url,
            } => vec![AgentEvent::InputRequested {
                request_id: approval_id.clone(),
                questions: vec![UserInputQuestion {
                    id: approval_id,
                    header: "Authorization required".to_owned(),
                    question: format!(
                        "{}\n\n{}\n\nReview in Company OS: {}",
                        sanitize_public_text(&title),
                        sanitize_public_text(&reason),
                        sanitize_public_text(&review_url)
                    ),
                    // Deliberately no local “Approve” option. The signed
                    // mutation must re-enter through Company OS authorization.
                    options: vec![
                        "Review in Company OS".to_owned(),
                        "Cancel governed work".to_owned(),
                    ],
                    multi_select: false,
                    multiline: false,
                    prefill: None,
                }],
            }],
            Self::Evidence {
                receipt_id,
                label,
                source,
                summary,
            } => vec![
                AgentEvent::ToolCall {
                    id: receipt_id.clone(),
                    call: ToolCall::Unknown {
                        name: "evidence_receipt".to_owned(),
                        input: Some(serde_json::json!({
                            "label": sanitize_public_text(&label),
                            "source": sanitize_public_text(&source),
                        })),
                    },
                },
                AgentEvent::ToolResult {
                    id: receipt_id,
                    is_error: false,
                    output: Some(sanitize_public_text(&summary)),
                    diff: None,
                },
            ],
            Self::ProposedDiff {
                call_id,
                path,
                old_text,
                new_text,
            } => {
                let path = sanitize_public_text(&path);
                vec![
                    AgentEvent::ToolCall {
                        id: call_id.clone(),
                        call: ToolCall::ApplyPatch {
                            path: Some(path.clone()),
                            paths: Vec::new(),
                        },
                    },
                    AgentEvent::ToolResult {
                        id: call_id,
                        is_error: false,
                        output: Some(
                            "Proposed change; Company OS approval remains authoritative."
                                .to_owned(),
                        ),
                        diff: Some(ToolDiff {
                            path,
                            old_text: old_text.map(|text| sanitize_public_text(&text)),
                            new_text: sanitize_public_text(&new_text),
                        }),
                    },
                ]
            }
            Self::Final { reply, success } => vec![
                AgentEvent::TextDelta {
                    text: sanitize_public_text(&reply),
                },
                AgentEvent::Done {
                    status: if success {
                        DoneStatus::Completed
                    } else {
                        DoneStatus::Errored
                    },
                    result: None,
                    error: (!success)
                        .then(|| "Company OS reported a failed terminal outcome".into()),
                    session_id: None,
                    error_class: None,
                },
            ],
            Self::Interrupted { reason } => vec![AgentEvent::Done {
                status: DoneStatus::Interrupted,
                result: None,
                error: Some(sanitize_public_text(&reason)),
                session_id: None,
                error_class: None,
            }],
        }
    }
}

/// Decode the additive Company OS ACP extension. Standard ACP agents ignore
/// this update kind; Company OS Desktop recognizes it before falling back to
/// Comet's normal ACP mapper.
pub fn events_from_acp_update(update: &Value) -> Option<Vec<AgentEvent>> {
    let event = if update.get("sessionUpdate").and_then(Value::as_str) == Some("company_os_event") {
        update.get("event")
    } else {
        update
            .get("_meta")
            .and_then(|meta| meta.get("companyOsEvent"))
    }?;
    serde_json::from_value::<CompanyOsEvent>(event.clone())
        .ok()
        .map(CompanyOsEvent::into_agent_events)
}

/// Last-mile safety gate for standard ACP updates. This keeps secret-shaped
/// fields and private reasoning out of transcript/cache even if an upstream
/// adapter accidentally includes them in a normal tool or message update.
pub fn sanitize_agent_events(events: Vec<AgentEvent>) -> Vec<AgentEvent> {
    events
        .into_iter()
        .map(|event| {
            let value = serde_json::to_value(&event).expect("AgentEvent must serialize");
            serde_json::from_value(redact_json(value))
                .expect("redaction preserves AgentEvent shape")
        })
        .collect()
}

pub fn project_company(company_id: &str, name: &str) -> CompanyWorkspaceProjection {
    CompanyWorkspaceProjection {
        viewport_space_id: format!("company:{company_id}"),
        company_id: company_id.to_owned(),
        name: sanitize_public_text(name),
        cache_only: true,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn project_task(
    company_id: &str,
    task_id: &str,
    title: &str,
    state: &str,
    attention: AttentionKind,
    assigned_agent: Option<String>,
    due_at: Option<DateTime<Utc>>,
) -> TaskSessionProjection {
    TaskSessionProjection {
        viewport_session_id: format!("task:{task_id}"),
        task_id: task_id.to_owned(),
        company_id: company_id.to_owned(),
        title: sanitize_public_text(title),
        state: state.to_owned(),
        attention,
        assigned_agent: assigned_agent.map(|agent| sanitize_public_text(&agent)),
        due_at,
        cache_only: true,
        primary_goal_id: None,
    }
}

/// Build a bounded activity row from a Company OS governance/event envelope.
/// The caller passes only already-classified metadata; this function is the
/// last line of defence against accidental transcript/model leakage.
pub fn project_activity(
    event_id: &str,
    kind: &str,
    status: &str,
    tool_name: Option<&str>,
    summary: &str,
    occurred_at: DateTime<Utc>,
    receipt_id: Option<&str>,
    evidence_id: Option<&str>,
    source_path: Option<&str>,
    digest: Option<&str>,
) -> ActivityProjection {
    ActivityProjection {
        actor: None,
        action: None,
        subject_type: None,
        subject_id: None,
        origin: None,
        event_id: sanitize_public_text(event_id),
        kind: sanitize_public_text(kind),
        status: sanitize_public_text(status),
        tool_name: tool_name.map(sanitize_public_text),
        summary: sanitize_public_text(summary),
        occurred_at,
        receipt_id: receipt_id.map(sanitize_public_text),
        evidence_id: evidence_id.map(sanitize_public_text),
        source_path: source_path.map(sanitize_public_text),
        digest: digest.map(sanitize_public_text),
    }
}

pub fn project_follow_up(
    follow_up_id: &str,
    title: &str,
    kind: &str,
    task_id: Option<&str>,
) -> FollowUpProjection {
    FollowUpProjection {
        follow_up_id: sanitize_public_text(follow_up_id),
        title: sanitize_public_text(title),
        kind: sanitize_public_text(kind),
        task_id: task_id.map(sanitize_public_text),
        advisory_only: true,
        response_linked: false,
    }
}

/// Human-facing title for an advisory follow-up. Company OS task identifiers
/// are useful for receipts and acceptance payloads, but they are noise in a
/// transcript chip (for example `hsm-verified-…: Move mutation…`). Strip only
/// the machine-shaped prefix and bound the display string; callers must keep
/// the original projection title for governed mutations.
pub fn compact_follow_up_title(title: &str) -> String {
    const MAX_CHARS: usize = 96;
    let title = title.trim();
    let title = title
        .split_once(": ")
        .filter(|(prefix, rest)| {
            prefix.starts_with("hsm-") && prefix.len() >= 16 && !rest.trim().is_empty()
        })
        .map(|(_, rest)| rest.trim())
        .unwrap_or(title);
    let mut compact: String = title.chars().take(MAX_CHARS).collect();
    if title.chars().count() > MAX_CHARS {
        compact.push('…');
    }
    compact
}

pub fn sanitize_public_text(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if [
        "authorization:",
        "bearer ",
        "private reasoning",
        "chain of thought",
        "sk-or-",
        "sk-proj-",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return REDACTED.to_owned();
    }
    text.chars().take(MAX_PUBLIC_TEXT_CHARS).collect()
}

pub fn redact_json(value: Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(redact_object(object)),
        Value::Array(values) => Value::Array(values.into_iter().map(redact_json).collect()),
        Value::String(text) => Value::String(sanitize_public_text(&text)),
        other => other,
    }
}

fn redact_object(object: Map<String, Value>) -> Map<String, Value> {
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
                "token"
                    | "apikey"
                    | "authorization"
                    | "cookie"
                    | "password"
                    | "secret"
                    | "rawinput"
                    | "privatereasoning"
                    | "chainofthought"
            ) {
                Value::String(REDACTED.to_owned())
            } else {
                redact_json(value)
            };
            (key, value)
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionError {
    MissingVerifiedAuthority,
    LocalAuthorityForbidden,
    UnsupportedSchema(String),
    UnsupportedExtensionRegistrySchema(String),
    UnsupportedExtensionEndpointSchema { expected: String, actual: String },
    CompanyMismatch { expected: String, actual: String },
    Io(String),
    Decode(String),
}

impl std::fmt::Display for ProjectionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingVerifiedAuthority => {
                formatter.write_str("a verified company and principal are required")
            }
            Self::LocalAuthorityForbidden => {
                formatter.write_str("the viewport cache cannot be authoritative")
            }
            Self::UnsupportedSchema(schema) => {
                write!(formatter, "unsupported projection schema {schema}")
            }
            Self::UnsupportedExtensionRegistrySchema(schema) => {
                write!(formatter, "unsupported extension registry schema {schema}")
            }
            Self::UnsupportedExtensionEndpointSchema { expected, actual } => write!(
                formatter,
                "unsupported extension endpoint schema: expected {expected}, received {actual}"
            ),
            Self::CompanyMismatch { expected, actual } => write!(
                formatter,
                "extension registry company mismatch: expected {expected}, received {actual}"
            ),
            Self::Io(error) => write!(formatter, "viewport cache I/O failed: {error}"),
            Self::Decode(error) => write!(formatter, "viewport cache decode failed: {error}"),
        }
    }
}

impl std::error::Error for ProjectionError {}

#[cfg(test)]
mod tests {
    use super::*;

    const EXTENSION_REGISTRY_RESPONSE: &str = r#"{
        "schema": "hsm.company_os.extension_registry.v1",
        "companyId": "3f79d8d7-56e8-4e3a-912a-e5819608ab7b",
        "count": 1,
        "extensions": [{
            "id": "fa8707a9-2d72-4593-a68d-6b4915f49077",
            "companyId": "3f79d8d7-56e8-4e3a-912a-e5819608ab7b",
            "extensionId": "com.acme.invoice-helper",
            "version": "2.4.1",
            "publisher": "Acme Finance",
            "manifestHash": "sha256:known",
            "status": "trusted",
            "generationEpoch": 7,
            "requestedCapabilities": ["company.tasks.read", "company.files.write"],
            "grantedCapabilities": ["company.tasks.read"],
            "manifest": {"extension_id": "com.acme.invoice-helper"},
            "createdAt": "2026-08-16T10:00:00Z",
            "updatedAt": "2026-08-16T11:00:00Z"
        }]
    }"#;

    fn authority() -> VerifiedAuthority {
        VerifiedAuthority::new("company-1", "owner", vec!["company_os:tasks".to_owned()]).unwrap()
    }

    #[test]
    fn extension_endpoint_projection_validates_authority_and_drops_private_fields() {
        let response = serde_json::json!({
            "schema": EXTENSION_INSPECTION_SCHEMA,
            "companyId": "3f79d8d7-56e8-4e3a-912a-e5819608ab7b",
            "extensionId": "com.acme.invoice-helper",
            "version": "2.4.1",
            "artifact": {
                "digest": "sha256:known",
                "mediaType": "application/wasm",
                "token": "must-not-cross-rpc"
            },
            "manifest": {"privateReasoning": "must-not-cross-rpc"},
            "doctor": {"healthy": true}
        });
        let projection = decode_extension_endpoint_response(
            response.to_string().as_bytes(),
            "3f79d8d7-56e8-4e3a-912a-e5819608ab7b",
            EXTENSION_INSPECTION_SCHEMA,
        )
        .unwrap();

        assert_eq!(projection.schema, EXTENSION_INSPECTION_SCHEMA);
        assert_eq!(
            projection.company_id,
            "3f79d8d7-56e8-4e3a-912a-e5819608ab7b"
        );
        assert_eq!(projection.public["extensionId"], "com.acme.invoice-helper");
        assert_eq!(projection.public["artifact"]["digest"], "sha256:known");
        assert_eq!(projection.public["doctor"]["healthy"], true);
        let serialized = serde_json::to_string(&projection)
            .unwrap()
            .to_ascii_lowercase();
        for forbidden in [
            "must-not-cross-rpc",
            "manifest",
            "token",
            "privatereasoning",
        ] {
            assert!(!serialized.contains(forbidden), "leaked {forbidden}");
        }
    }

    #[test]
    fn extension_endpoint_projection_rejects_schema_or_company_drift() {
        let response = serde_json::json!({
            "schema": EXTENSION_DOCTOR_SCHEMA,
            "companyId": "3f79d8d7-56e8-4e3a-912a-e5819608ab7b",
            "healthy": true
        });
        assert!(matches!(
            decode_extension_endpoint_response(
                response.to_string().as_bytes(),
                "3f79d8d7-56e8-4e3a-912a-e5819608ab7b",
                EXTENSION_DEBUG_SCHEMA,
            ),
            Err(ProjectionError::UnsupportedExtensionEndpointSchema { .. })
        ));
        assert!(matches!(
            decode_extension_endpoint_response(
                response.to_string().as_bytes(),
                "0ee0b1a8-5446-411a-906d-2c41e7070cc1",
                EXTENSION_DOCTOR_SCHEMA,
            ),
            Err(ProjectionError::CompanyMismatch { .. })
        ));
    }

    #[test]
    fn extension_catalog_decodes_at_the_company_os_read_seam() {
        let catalog = decode_extension_catalog_response(
            EXTENSION_REGISTRY_RESPONSE.as_bytes(),
            "3f79d8d7-56e8-4e3a-912a-e5819608ab7b",
        )
        .unwrap();

        assert_eq!(catalog.company_id, "3f79d8d7-56e8-4e3a-912a-e5819608ab7b");
        assert_eq!(catalog.extensions.len(), 1);
        let extension = &catalog.extensions[0];
        assert_eq!(extension.extension_id, "com.acme.invoice-helper");
        assert_eq!(extension.version, "2.4.1");
        assert_eq!(extension.publisher, "Acme Finance");
        assert_eq!(extension.status, "trusted");
        assert_eq!(extension.generation_epoch, 7);
        assert_eq!(
            extension.requested_capabilities,
            vec!["company.tasks.read", "company.files.write"]
        );
        assert_eq!(extension.granted_capabilities, vec!["company.tasks.read"]);

        let serialized = serde_json::to_string(&catalog)
            .unwrap()
            .to_ascii_lowercase();
        for forbidden in ["token", "bearer", "authorization", "manifest"] {
            assert!(!serialized.contains(forbidden), "leaked {forbidden} field");
        }
    }

    #[test]
    fn extension_catalog_rejects_schema_or_company_drift() {
        let wrong_schema = EXTENSION_REGISTRY_RESPONSE.replace(
            "hsm.company_os.extension_registry.v1",
            "hsm.company_os.extension_registry.v2",
        );
        assert!(matches!(
            decode_extension_catalog_response(
                wrong_schema.as_bytes(),
                "3f79d8d7-56e8-4e3a-912a-e5819608ab7b"
            ),
            Err(ProjectionError::UnsupportedExtensionRegistrySchema(_))
        ));

        assert_eq!(
            decode_extension_catalog_response(
                EXTENSION_REGISTRY_RESPONSE.as_bytes(),
                "0ee0b1a8-5446-411a-906d-2c41e7070cc1"
            ),
            Err(ProjectionError::CompanyMismatch {
                expected: "0ee0b1a8-5446-411a-906d-2c41e7070cc1".into(),
                actual: "3f79d8d7-56e8-4e3a-912a-e5819608ab7b".into(),
            })
        );
    }

    #[test]
    fn snapshot_is_cache_only_and_contains_no_token_field() {
        let snapshot = ViewportSnapshot::new(authority());
        snapshot.validate_cache_boundary().unwrap();
        let serialized = serde_json::to_string(&snapshot).unwrap();
        assert!(!serialized.to_ascii_lowercase().contains("bearer"));
        assert!(!serialized.to_ascii_lowercase().contains("principal_token"));
        assert!(serialized.contains("\"authoritative\":false"));
    }

    #[test]
    fn a_local_authority_claim_is_rejected() {
        let mut snapshot = ViewportSnapshot::new(authority());
        snapshot.authoritative = true;
        assert_eq!(
            snapshot.validate_cache_boundary(),
            Err(ProjectionError::LocalAuthorityForbidden)
        );
    }

    #[test]
    fn company_and_task_ids_are_stable_projection_keys() {
        assert_eq!(
            project_company("c-1", "Gestion Velora").viewport_space_id,
            "company:c-1"
        );
        assert_eq!(
            project_task(
                "c-1",
                "t-9",
                "Prepare AGM",
                "in_progress",
                AttentionKind::Running,
                None,
                None,
            )
            .viewport_session_id,
            "task:t-9"
        );
    }

    #[test]
    fn compact_follow_up_title_hides_machine_prefix_and_bounds_text() {
        assert_eq!(
            compact_follow_up_title(
                "hsm-verified-local-identity-ledger-convergence-tbh.1.2.5.3: Move mutation serialization"
            ),
            "Move mutation serialization"
        );
        let long = format!("hsm-recommendation-prefix: {}", "x".repeat(120));
        let compact = compact_follow_up_title(&long);
        assert!(compact.ends_with('…'));
        assert_eq!(compact.chars().count(), 97);
        assert_eq!(
            compact_follow_up_title("Review the budget"),
            "Review the budget"
        );
    }

    #[test]
    fn pulse_projection_decodes_the_authoritative_radar_shape() {
        let projection: CompanyPulseProjection = serde_json::from_value(serde_json::json!({
            "schema": COMPANY_PULSE_SCHEMA,
            "company_id": "company-1",
            "opportunities": [{
                "id": "quality:opportunity-1",
                "kind": "data_quality",
                "title": "Fix stale customer data",
                "summary": "A quality check needs review.",
                "source": "company_data_quality_checks",
                "evidence_refs": ["company_data_quality_check:check-1"],
                "owner_persona": "operator",
                "priority": 90,
                "next_action": "Review the failing check",
                "requires_human": true,
                "ranking_factors": {
                    "impact": 0.9,
                    "urgency": 0.8,
                    "confidence": 0.95,
                    "effort": 0.2,
                    "risk": 0.1
                },
                "created_at": "2026-08-31T12:00:00Z"
            }],
            "summary": {
                "count": 1,
                "proposal_only": true,
                "source_families": ["company_data_quality_checks"]
            },
            "generated_at": "2026-08-31T12:01:00Z"
        }))
        .unwrap();

        assert_eq!(projection.schema, COMPANY_PULSE_SCHEMA);
        assert_eq!(projection.opportunities[0].ranking_factors.impact, 0.9);
        assert!(projection.summary.proposal_only);
    }

    #[test]
    fn private_fields_are_removed_before_rendering() {
        let value = serde_json::json!({
            "query": "safe",
            "authorization": "Bearer secret",
            "nested": { "api_key": "sk-or-secret", "visible": "ok" }
        });
        let redacted = redact_json(value);
        assert_eq!(redacted["query"], "safe");
        assert_eq!(redacted["authorization"], REDACTED);
        assert_eq!(redacted["nested"]["api_key"], REDACTED);
        assert_eq!(redacted["nested"]["visible"], "ok");
    }

    #[test]
    fn approval_panel_cannot_approve_from_local_cache() {
        let events = CompanyOsEvent::ApprovalRequired {
            approval_id: "a-1".into(),
            title: "Approve contract".into(),
            reason: "Owner signature required".into(),
            review_url: "http://127.0.0.1:3050/workspace/approvals".into(),
        }
        .into_agent_events();
        let AgentEvent::InputRequested { questions, .. } = &events[0] else {
            panic!("approval must render as an input panel");
        };
        assert!(
            !questions[0]
                .options
                .iter()
                .any(|option| option.eq_ignore_ascii_case("approve"))
        );
    }

    #[test]
    fn proposed_diff_reuses_the_existing_diff_pane_contract() {
        let events = CompanyOsEvent::ProposedDiff {
            call_id: "d-1".into(),
            path: "budget.md".into(),
            old_text: Some("old".into()),
            new_text: "new".into(),
        }
        .into_agent_events();
        let AgentEvent::ToolResult { diff, .. } = &events[1] else {
            panic!("second event must settle the proposed diff");
        };
        assert_eq!(diff.as_ref().unwrap().path, "budget.md");
    }

    #[test]
    fn company_os_acp_extension_maps_to_sanitized_trace() {
        let update = serde_json::json!({
            "sessionUpdate": "company_os_event",
            "event": { "type": "trace", "label": "Checking invoice evidence" }
        });
        assert_eq!(
            events_from_acp_update(&update),
            Some(vec![AgentEvent::ReasoningDelta {
                text: "Checking invoice evidence".into()
            }])
        );
    }

    #[test]
    fn standard_acp_events_are_redacted_before_cache() {
        let events = sanitize_agent_events(vec![AgentEvent::ToolCall {
            id: "tool-1".into(),
            call: ToolCall::Unknown {
                name: "lookup".into(),
                input: Some(serde_json::json!({ "apiKey": "sk-or-secret", "query": "safe" })),
            },
        }]);
        let serialized = serde_json::to_string(&events).unwrap();
        assert!(!serialized.contains("sk-or-secret"));
        assert!(serialized.contains("safe"));
    }

    #[test]
    fn projection_cache_round_trips_without_promoting_local_authority() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("viewport.json");
        let snapshot = ViewportSnapshot::new(authority());
        save_viewport_cache(&path, &snapshot).unwrap();
        let loaded = load_viewport_cache(&path).unwrap();
        assert!(!loaded.authoritative);
        assert_eq!(loaded.authority.company_id, "company-1");
    }

    #[test]
    fn sidebar_attention_order_is_governance_first() {
        let mut snapshot = ViewportSnapshot::new(authority());
        snapshot.tasks = vec![
            project_task(
                "company-1",
                "idle",
                "Later",
                "open",
                AttentionKind::Idle,
                None,
                None,
            ),
            project_task(
                "company-1",
                "approval",
                "Contract approval",
                "blocked",
                AttentionKind::ApprovalRequired,
                None,
                None,
            ),
            project_task(
                "company-1",
                "overdue",
                "Overdue evidence",
                "open",
                AttentionKind::Overdue,
                None,
                None,
            ),
        ];
        assert_eq!(
            sidebar_tasks(&snapshot)
                .into_iter()
                .map(|task| task.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["approval", "overdue", "idle"]
        );
    }
}
