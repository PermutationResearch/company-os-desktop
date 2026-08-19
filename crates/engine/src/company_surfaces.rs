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
    ActivityProjection, COMPANY_AGENTS_SCHEMA, COMPANY_EVIDENCE_SCHEMA, COMPANY_HOME_SCHEMA,
    CompanyAgentProjection, CompanyAgentsProjection, CompanyHomeProjection, EvidenceFileProjection,
    FollowUpProjection, GoalProjection, TaskSessionProjection, WORKSPACE_EDIT_RECEIPT_SCHEMA,
    WORKSPACE_FILE_SCHEMA, WorkspaceEditReceiptProjection, WorkspaceFileProjection,
    project_activity, project_follow_up, sanitize_public_text,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zeron_harness::company_auth::CompanyOsBinding;
use zeron_rpc::{RpcError, RpcReply, RpcService, methods};

const PRINCIPAL_TOKEN_HEADER: &str = "x-hsm-principal-token";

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
        // files or their contents in the UI/RPC projection. Explicit env
        // values remain authoritative when supplied.
        let binding = CompanyOsBinding::from_environment().ok();
        let api_base = env_value("HSM_COMPANY_API_BASE")
            .or_else(|| env_value("HSM_CONSOLE_URL"))
            .or_else(|| binding.as_ref().map(|value| value.api_base.clone()))
            .unwrap_or_else(|| "http://127.0.0.1:3847".to_owned());
        let company_id = env_value("HSM_COMPANY_ID")
            .or_else(|| binding.as_ref().map(|value| value.company_id.clone()))
            .ok_or_else(|| "HSM_COMPANY_ID is required".to_owned())?;
        uuid::Uuid::parse_str(&company_id)
            .map_err(|_| "HSM_COMPANY_ID must be a UUID".to_owned())?;
        let principal_token = env_value("HSM_COMPANY_PRINCIPAL_TOKEN")
            .or_else(|| env_value("HSM_PRINCIPAL_TOKEN"))
            .or_else(|| binding.as_ref().map(|value| value.principal_token.clone()));
        Ok(Self {
            api_base,
            company_id,
            api_bearer_token: env_value("HSM_COMPANY_API_BEARER_TOKEN")
                .or_else(|| env_value("HSM_COMPANY_API_BEARER"))
                .or_else(|| binding.as_ref().map(|value| value.api_bearer_token.clone())),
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

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadWorkspaceParams {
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
struct AgentsParams {
    #[serde(default)]
    limit: Option<usize>,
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

#[derive(Clone)]
struct CompanySurfacesClient {
    config: CompanySurfacesConfig,
    http: reqwest::Client,
}

impl CompanySurfacesClient {
    fn new(config: CompanySurfacesConfig) -> Self {
        let http = reqwest::Client::builder()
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

    async fn get(&self, suffix: &str) -> Result<Value, String> {
        let response = self
            .auth(self.http.get(self.url(suffix)))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let body = response.text().await.map_err(|error| error.to_string())?;
        if !status.is_success() {
            return Err(format!("Company OS returned HTTP {}", status.as_u16()));
        }
        serde_json::from_str(&body).map_err(|error| format!("invalid Company OS JSON: {error}"))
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

    async fn home(&self, params: &HomeParams) -> Result<CompanyHomeProjection, String> {
        let goals = self.get("goals").await?;
        let tasks = self.get("tasks?limit=100").await?;
        let activity = self.activity_value(params.chat_id.as_deref(), 50).await?;
        let recommendations = self
            .get("flywheel/recommendations?limit=8")
            .await
            .unwrap_or_else(|_| serde_json::json!({"recommendations": []}));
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

    async fn agents(&self, params: &AgentsParams) -> Result<CompanyAgentsProjection, String> {
        let limit = roster_limit(params.limit);
        let value = self.get(&format!("agents?limit={limit}")).await?;
        Ok(CompanyAgentsProjection {
            schema: COMPANY_AGENTS_SCHEMA.into(),
            company_id: self.config.company_id.clone(),
            agents: parse_agents(&value, &self.config.company_id),
        })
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
    })
}

fn parse_agents(value: &Value, company_id: &str) -> Vec<CompanyAgentProjection> {
    rows(value, "agents")
        .iter()
        .filter_map(|row| parse_agent_row(row, company_id))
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
                    .then_some(subject_id)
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
                "goal_created" | "goal_updated" => "Company OS goal changed".into(),
                "task_created" | "task_updated" => "Company OS task changed".into(),
                _ if let Some(tool_name) = tool_name.as_deref() => {
                    format!("Tool call recorded: {}", sanitize_public_text(tool_name))
                }
                _ if kind == "evidence" => "Evidence recorded".into(),
                _ if kind == "trace" => "Trace recorded".into(),
                _ => format!("Company OS recorded {}", sanitize_public_text(&action)),
            };
            let receipt = (row.get("origin").and_then(Value::as_str) == Some("system"))
                .then(|| event_id.clone());
            let digest = payload_string(&payload, &["digest", "content_digest"]).or_else(|| {
                payload
                    .get("metadata")
                    .and_then(|metadata| payload_string(metadata, &["digest", "content_digest"]))
            });
            Some(project_activity(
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
            ))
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

pub struct CompanySurfacesRpc {
    client: Result<CompanySurfacesClient, String>,
}

impl CompanySurfacesRpc {
    pub fn from_env() -> Self {
        Self {
            client: CompanySurfacesConfig::from_env().map(CompanySurfacesClient::new),
        }
    }

    pub fn new(config: CompanySurfacesConfig) -> Self {
        Self {
            client: Ok(CompanySurfacesClient::new(config)),
        }
    }

    pub fn handles(method: &str) -> bool {
        matches!(
            method,
            methods::READ_COMPANY_HOME
                | methods::READ_COMPANY_ACTIVITY
                | methods::WATCH_COMPANY_ACTIVITY
                | methods::READ_WORKSPACE_FILE
                | methods::READ_COMPANY_EVIDENCE
                | methods::WRITE_WORKSPACE_FILE
                | methods::ACCEPT_COMPANY_FOLLOW_UP
                | methods::READ_COMPANY_AGENTS
                | methods::PATCH_COMPANY_AGENT
                | methods::CREATE_COMPANY_AGENT
                | methods::DELETE_COMPANY_AGENT
        )
    }
}

#[async_trait]
impl RpcService for CompanySurfacesRpc {
    async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        let client = self
            .client
            .as_ref()
            .map_err(|error| RpcError::Failed(error.clone()))?;
        match method {
            methods::READ_COMPANY_HOME => {
                let params: HomeParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(&client.home(&params).await.map_err(RpcError::Failed)?)
            }
            methods::READ_COMPANY_ACTIVITY | methods::WATCH_COMPANY_ACTIVITY => {
                let params: ActivityParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(&client.activity(&params).await.map_err(RpcError::Failed)?)
            }
            methods::READ_WORKSPACE_FILE => {
                let params: ReadWorkspaceParams = serde_json::from_value(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                RpcReply::value(
                    &client
                        .read_workspace(&params)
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
            methods::WRITE_WORKSPACE_FILE => {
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
            _ => Err(RpcError::UnknownMethod(method.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> CompanySurfacesClient {
        CompanySurfacesClient::new(CompanySurfacesConfig {
            api_base: "http://127.0.0.1:3050".into(),
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            api_bearer_token: None,
            principal_token: None,
        })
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
