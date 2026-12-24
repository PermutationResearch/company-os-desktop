//! Host-side Company OS authorization for the governed ACP adapter.
//!
//! The desktop may hold a transport bearer and a company-principal token long
//! enough to ask Company OS to validate them. Those secrets never cross the
//! ACP boundary. A successful validation is reduced to the company id,
//! principal name, and the narrow task scope that the ACP runtime understands.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;

use company_os_run_capability::{
    SignedGrant as SignedRunCapabilityGrant, VerificationTime, decode_base64_key_material,
    verify_signed,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::admission_retry::{ReadinessPolicy, error_chain, send_admission};

#[cfg(target_os = "macos")]
mod device_refresh;

const DEFAULT_API_BASE: &str = "http://127.0.0.1:3847";
const TASK_SCOPE: &str = "company_os:tasks";
const ACTIVE_COMPANY_SCHEMA_V1: &str = "hsm.company_os.active_company.v1";
const HOST_MODEL_BINDING_SCHEMA_V1: &str = "hsm.company_os.host_model_binding.v1";
const HOST_MODEL_BINDING_SOURCE: &str = "zeron_selected";
// Finder launches start the managed Company OS API in a sibling process. A
// cold verified-runtime start can take longer than the old ten-second retry
// window while the listener is still being published; keep treating only
// connection establishment failures as startup noise for a bounded minute.
const LOCAL_API_STARTUP_ATTEMPTS: usize = 241;
const LOCAL_API_STARTUP_RETRY_DELAY: Duration = Duration::from_millis(250);
const TURN_RECEIPT_SUMMARY_MAX_BYTES: usize = 16 * 1024;

fn admitted_zeron_provider(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "anthropic"
            | "google"
            | "gemini"
            | "ollama"
            | "openai"
            | "openrouter"
            | "claude"
            | "claude-code"
            | "codex"
            | "pi"
            | "omp"
            | "subs"
            | "subscription"
            | "local"
    )
}

/// Non-secret model authority captured at Zeron run admission. The broker is
/// only allowed to consume this immutable snapshot; it may not infer a model
/// from its ambient environment after launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostModelBinding {
    pub schema: String,
    pub provider: String,
    pub model: String,
    pub source: String,
    pub attestation: HostModelAttestation,
    pub fallback_policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    pub effective_model: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostModelAttestation {
    pub authority: String,
    pub reference: String,
}

impl HostModelBinding {
    /// Construct the only binding permitted when Company OS supplies the
    /// model for a direct policy launch.  This is the attended desktop
    /// equivalent of the server's company-adopted fallback: the model comes
    /// from the parity-gated `company_active_model` projection, while the
    /// provider is inferred from the model's canonical prefix.
    pub(crate) fn company_adopted_fallback(model: &str) -> Result<Self, String> {
        let model = bounded_token("model", model)?;
        let lower_model = model.to_ascii_lowercase();
        let provider = model
            .split_once('/')
            .map(|(provider, _)| provider)
            .filter(|provider| !provider.is_empty())
            .or_else(|| {
                (lower_model.ends_with(":free")
                    || lower_model.contains(":cloud")
                    || lower_model.contains("-cloud"))
                .then_some("openrouter")
            })
            .or_else(|| {
                if lower_model.starts_with("gpt-")
                    || lower_model.starts_with("o1")
                    || lower_model.starts_with("o3")
                {
                    Some("openai")
                } else if lower_model.starts_with("claude-") {
                    Some("anthropic")
                } else if lower_model.starts_with("gemini-") {
                    Some("google")
                } else {
                    None
                }
            })
            .unwrap_or("ollama")
            .to_ascii_lowercase();
        Ok(Self {
            schema: HOST_MODEL_BINDING_SCHEMA_V1.to_owned(),
            provider,
            model: model.clone(),
            source: "company_adopted_fallback".to_owned(),
            attestation: HostModelAttestation {
                authority: "company_os".to_owned(),
                reference: format!("company_active_model:{model}"),
            },
            fallback_policy: "company_adopted".to_owned(),
            fallback_reason: Some(
                "no attended host authority; parity-gated company fallback".to_owned(),
            ),
            requested_model: None,
            effective_model: model,
        })
    }

    pub(crate) fn zeron_selected(
        provider: &str,
        model: &str,
        reference: &str,
    ) -> Result<Self, String> {
        let provider = bounded_token("provider", provider)?;
        if !admitted_zeron_provider(&provider) {
            return Err(
                "Zeron host model binding provider is not an admitted Zeron lane".to_owned(),
            );
        }
        let model = bounded_token("model", model)?;
        let reference = bounded_token("attestation reference", reference)?;
        Ok(Self {
            schema: HOST_MODEL_BINDING_SCHEMA_V1.to_owned(),
            provider,
            model: model.clone(),
            source: HOST_MODEL_BINDING_SOURCE.to_owned(),
            attestation: HostModelAttestation {
                authority: "zeron".to_owned(),
                reference,
            },
            fallback_policy: "deny".to_owned(),
            fallback_reason: None,
            requested_model: Some(model.clone()),
            effective_model: model,
        })
    }

    pub(crate) fn validate(&self, expected_provider: &str) -> Result<(), String> {
        if self.schema != HOST_MODEL_BINDING_SCHEMA_V1
            || self.source != HOST_MODEL_BINDING_SOURCE
            || self.attestation.authority != "zeron"
            || self.fallback_policy != "deny"
        {
            return Err(
                "Zeron host model binding has an unsupported authority or fallback policy"
                    .to_owned(),
            );
        }
        if self.provider != expected_provider {
            return Err(
                "Zeron host model binding provider contradicts the runtime grant".to_owned(),
            );
        }
        bounded_token("provider", &self.provider)?;
        bounded_token("model", &self.model)?;
        bounded_token("effective_model", &self.effective_model)?;
        bounded_token("attestation authority", &self.attestation.authority)?;
        bounded_token("attestation reference", &self.attestation.reference)?;
        if self.model != self.effective_model
            || self.requested_model.as_deref() != Some(self.model.as_str())
        {
            return Err("Zeron host model binding model fields contradict one another".to_owned());
        }
        Ok(())
    }
}

fn bounded_token(field: &str, value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 256
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("Zeron host model binding {field} is invalid"));
    }
    Ok(value.to_owned())
}

/// The verified, non-secret handoff accepted by `hsm_acp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedCompanyAuthorization {
    pub company_id: String,
    pub principal: String,
    pub scopes: String,
    pub role: String,
}

/// Non-secret, server-owned authority for one governed provider run. The
/// desktop may pass this identity to a broker, but it never passes the
/// principal/API tokens that were used to obtain it.
#[derive(Debug, Clone, PartialEq)]
pub struct CompanyOsRuntimeGrant {
    pub company_id: String,
    pub principal: String,
    pub scopes: String,
    pub provider: String,
    pub host_model_binding: HostModelBinding,
    pub run_id: String,
    pub policy_version: Option<String>,
    pub signed_payload: String,
    pub signature: String,
    pub mcp_tools: Vec<String>,
    pub workspace_roots: Vec<String>,
    pub command_prefixes: Vec<String>,
    pub egress_domains: Vec<String>,
    pub allow_subagents: bool,
    pub risk_ceiling: f64,
    pub expires_at_unix: i64,
}

fn runtime_grant(
    signed: SignedRunCapabilityGrant,
    host_model_binding: HostModelBinding,
) -> CompanyOsRuntimeGrant {
    let claims = signed.claims;
    CompanyOsRuntimeGrant {
        company_id: claims.company_id.to_string(),
        principal: claims.principal,
        scopes: claims.scopes.join(","),
        provider: claims.provider,
        host_model_binding,
        run_id: claims.run_id.to_string(),
        policy_version: claims.policy_version,
        signed_payload: signed.payload,
        signature: signed.signature,
        mcp_tools: claims.mcp_tools,
        workspace_roots: claims.workspace_roots,
        command_prefixes: claims.command_prefixes,
        egress_domains: claims.egress_domains,
        allow_subagents: claims.allow_subagents,
        risk_ceiling: claims.risk_ceiling,
        expires_at_unix: claims.expires_at_unix,
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct NativeActionIntent {
    pub schema: &'static str,
    pub action_id: Uuid,
    pub grant_payload: String,
    pub grant_signature: String,
    pub kind: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress_domain: Option<String>,
    pub risk_score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<NativeActionApproval>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct NativeActionApproval {
    pub binding_digest: String,
    pub decision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct NativeActionDecision {
    pub action_id: Uuid,
    pub decision: String,
    pub binding_digest: String,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct NativeActionStatus {
    pub schema: String,
    pub company_id: String,
    pub run_id: String,
    pub action_id: Uuid,
    pub decision: String,
    pub binding_digest: String,
    pub receipt_event_id: Uuid,
    pub kind: String,
    pub tool_name: String,
    pub command_digest: Option<String>,
}

fn verify_signed_run_capability_grant(
    signed: SignedRunCapabilityGrant,
    verifying_key: &[u8],
    authorization: &VerifiedCompanyAuthorization,
    expected_provider: &str,
    expected_model: &str,
    expected_run_id: &str,
    expected_workspace_root: &str,
) -> Result<SignedRunCapabilityGrant, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "local clock cannot validate the Company OS run capability".to_owned())?
        .as_secs() as i64;
    let claims = verify_signed(verifying_key, &signed, VerificationTime::ActiveAt(now))
        .map_err(|error| format!("Company OS rejected the run capability grant: {error}"))?;
    if claims.company_id.to_string() != authorization.company_id
        || claims.principal != authorization.principal
        || claims.provider != expected_provider
        || claims.model != expected_model
        || claims.run_id.to_string() != expected_run_id
        || claims.workspace_roots != [expected_workspace_root]
        || !claims
            .scopes
            .iter()
            .any(|scope| scope == "company_os:tasks")
        || claims.mcp_tools.is_empty()
    {
        return Err("Company OS run capability contradicts the admitted run".into());
    }
    Ok(signed)
}

/// The local material used to perform the one host-side validation request.
/// This type is deliberately not serializable and is never passed to ACP.
#[derive(Debug, Clone)]
pub struct CompanyOsBinding {
    pub api_base: String,
    pub company_id: String,
    pub principal_token: String,
    pub api_bearer_token: String,
    pub(crate) run_capability_verifying_key: Vec<u8>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct PrincipalSession {
    company_id: String,
    principal: String,
    #[serde(default)]
    principal_kind: Option<String>,
    #[serde(default)]
    role: Option<String>,
}

fn evaluate_provider_runtime_policy(
    policy: &Value,
    provider: &str,
    role: &str,
) -> Result<(), String> {
    let policy = policy.get("policy").unwrap_or(policy);
    if let Some(allowed) = policy
        .get("allowed_providers")
        .or_else(|| policy.get("provider_allowlist"))
        .and_then(Value::as_array)
    {
        let allowed = allowed
            .iter()
            .filter_map(Value::as_str)
            .any(|candidate| candidate.trim().eq_ignore_ascii_case(provider));
        if !allowed {
            return Err(format!(
                "Company OS policy does not allow provider {provider}"
            ));
        }
    }

    let provider_policies = policy
        .get("provider_runtimes")
        .or_else(|| policy.get("provider_runtime"));
    let Some(provider_policies) = provider_policies else {
        return Ok(());
    };

    let Some(provider_policy) = provider_policies.get(provider) else {
        return Err(format!(
            "Company OS policy has no grant for provider {provider}"
        ));
    };
    if provider_policy.as_bool() == Some(false)
        || provider_policy.get("enabled").and_then(Value::as_bool) == Some(false)
        || provider_policy
            .get("decision")
            .and_then(Value::as_str)
            .is_some_and(|decision| {
                matches!(
                    decision.trim().to_ascii_lowercase().as_str(),
                    "deny" | "blocked" | "require_human_approval" | "admin_required"
                )
            })
    {
        return Err(format!("Company OS policy blocked provider {provider}"));
    }

    let requires_admin = provider_policy
        .get("requires_admin")
        .or_else(|| provider_policy.get("admin_required"))
        .and_then(Value::as_bool)
        == Some(true)
        || provider_policy
            .get("required_role")
            .and_then(Value::as_str)
            .is_some_and(|required| matches!(required, "admin" | "owner"));
    if requires_admin && !matches!(role.trim().to_ascii_lowercase().as_str(), "admin" | "owner") {
        return Err(format!(
            "Company OS policy requires an owner or admin principal for provider {provider}"
        ));
    }
    Ok(())
}

fn provider_run_admission_body(
    external_run_id: &str,
    provider: &str,
    binding: &HostModelBinding,
    authorization: &VerifiedCompanyAuthorization,
    policy_version: Option<&str>,
    workspace_root: &str,
    task_id: Option<&str>,
    request_allow_subagents: bool,
    desktop_control_setting: Option<&str>,
) -> Value {
    serde_json::json!({
        "external_run_id": external_run_id,
        "external_system": "zeron-desktop",
        "task_id": task_id,
        "summary": format!("Governed {provider} desktop run"),
        "meta": {
            "execution_mode": "worker",
            "execution_backend": "company_os_provider_broker",
            "runtime_surface": "zeron_desktop",
            "provider": provider,
            "model": binding.effective_model,
            "host_model_binding": binding,
            "principal": authorization.principal,
            "scope": authorization.scopes,
            "policy_version": policy_version,
            "requested_workspace_roots": [workspace_root],
            "request_allow_subagents": request_allow_subagents,
            "request_desktop_control": desktop_control_setting == Some("1"),
        }
    })
}

fn run_admission_error_detail(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let error = value
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let detail = match (error, message) {
        (Some(error), Some(message)) if error != message => format!("{error}: {message}"),
        (Some(error), _) => error.to_owned(),
        (None, Some(message)) => message.to_owned(),
        (None, None) => return None,
    };
    Some(
        detail
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(512)
            .collect(),
    )
}

/// Typed per-turn evidence attached to a Company OS turn receipt. Zero token
/// counts mean "the adapter reported nothing" and are sent as null, so the
/// server never mistakes an unreported turn for a free one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnReceiptUsage {
    pub duration_ms: Option<i32>,
    pub cost_usd: Option<f64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// `server:tool` names observed during the turn, in first-seen order.
    pub tool_calls: Vec<String>,
}

impl TurnReceiptUsage {
    fn prompt_tokens(&self) -> Option<u64> {
        (self.input_tokens > 0).then_some(self.input_tokens)
    }
    fn completion_tokens(&self) -> Option<u64> {
        (self.output_tokens > 0).then_some(self.output_tokens)
    }
    fn total_tokens(&self) -> Option<u64> {
        let total = self.input_tokens.saturating_add(self.output_tokens);
        (total > 0).then_some(total)
    }
}

impl CompanyOsBinding {
    /// Keep the saved company selected while its short-lived device principal
    /// rotates. A revoked device still fails closed at the server exchange.
    pub async fn ensure_current(self) -> Result<Self, String> {
        match self.verify().await {
            Ok(_) => Ok(self),
            Err(error) if error == "Company OS rejected the principal authorization" => {
                #[cfg(target_os = "macos")]
                {
                    match device_refresh::renew(&self).await {
                        Ok(refreshed) => Ok(refreshed),
                        Err(error)
                            if error
                                == "The selected Company OS binding changed during renewal" =>
                        {
                            // Another desktop request renewed the same short-lived
                            // principal while this one was checking it. Reuse that
                            // verified result instead of asking the person to choose
                            // the company or sign in again.
                            let current = Self::from_environment()?;
                            if current.company_id != self.company_id {
                                return Err(error);
                            }
                            current.verify().await?;
                            Ok(current)
                        }
                        Err(error) => Err(error),
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Resolve the explicit environment first, then the repository's protected
    /// local binding and the standard private Company OS bearer file. Missing
    /// material is an ordinary unauthenticated state; the caller can still
    /// launch the deny-all ACP adapter and render its authorization panel.
    pub fn from_environment() -> Result<Self, String> {
        let (binding_file, prefer_binding_file) = resolved_binding_file()?;
        let file_values = binding_file
            .as_deref()
            .map(read_protected_binding)
            .transpose()?;
        let company_id = if prefer_binding_file {
            file_values
                .as_ref()
                .and_then(|v| v.get("HSM_COMPANY_ID").cloned())
                .or_else(|| env_value("HSM_COMPANY_ID"))
        } else {
            env_value("HSM_COMPANY_ID").or_else(|| {
                file_values
                    .as_ref()
                    .and_then(|v| v.get("HSM_COMPANY_ID").cloned())
            })
        }
        .ok_or_else(|| "HSM_COMPANY_ID is not configured".to_owned())?;
        uuid::Uuid::parse_str(&company_id)
            .map_err(|_| "HSM_COMPANY_ID must be a UUID".to_owned())?;
        let environment_principal = || {
            env_value("HSM_COMPANY_PRINCIPAL_TOKEN").or_else(|| env_value("HSM_PRINCIPAL_TOKEN"))
        };
        let principal_token = if prefer_binding_file {
            file_values
                .as_ref()
                .and_then(|v| v.get("HSM_PRINCIPAL_TOKEN").cloned())
                .or_else(environment_principal)
        } else {
            environment_principal().or_else(|| {
                file_values
                    .as_ref()
                    .and_then(|v| v.get("HSM_PRINCIPAL_TOKEN").cloned())
            })
        }
        .ok_or_else(|| "HSM_PRINCIPAL_TOKEN is not configured".to_owned())?;
        let api_bearer_token = env_value("HSM_COMPANY_API_BEARER_TOKEN")
            .or_else(|| env_value("HSM_COMPANY_API_BEARER"))
            .or_else(read_bearer_file)
            .ok_or_else(|| "Company OS API bearer is not configured".to_owned())?;
        let api_base = env_value("HSM_COMPANY_API_BASE")
            .or_else(|| env_value("HSM_CONSOLE_URL"))
            .unwrap_or_else(|| DEFAULT_API_BASE.to_owned());
        Ok(Self {
            api_base: api_base.trim_end_matches('/').to_owned(),
            company_id,
            principal_token,
            api_bearer_token,
            run_capability_verifying_key: read_run_capability_verifying_key()?,
        })
    }

    /// Validate the principal through Company OS' canonical, company-bound
    /// session route. Only the response-derived identity and task scope leave
    /// this host.
    pub async fn verify(&self) -> Result<VerifiedCompanyAuthorization, String> {
        let session = self.verified_principal_session().await?;
        Ok(VerifiedCompanyAuthorization {
            company_id: session.company_id,
            principal: session.principal,
            scopes: TASK_SCOPE.to_owned(),
            role: session.role.unwrap_or_default(),
        })
    }

    async fn verified_principal_session(&self) -> Result<PrincipalSession, String> {
        let url = format!(
            "{}/api/company/companies/{}/work-packages/principal-session",
            self.api_base, self.company_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS authorization client unavailable: {error}"))?;
        // The headed app starts the managed Company OS stack immediately
        // before the picker asks for its model catalog. A localhost connect
        // refusal in that narrow window means "still starting", not "log in".
        // Retry only connection establishment failures; HTTP authorization
        // denials and malformed responses remain immediate fail-closed
        // outcomes.
        let response = {
            let mut attempt = 0;
            loop {
                attempt += 1;
                match client
                    .get(&url)
                    .bearer_auth(&self.api_bearer_token)
                    .header("x-hsm-principal-token", &self.principal_token)
                    .send()
                    .await
                {
                    Ok(response) => break response,
                    Err(error) if error.is_connect() && attempt < LOCAL_API_STARTUP_ATTEMPTS => {
                        tokio::time::sleep(LOCAL_API_STARTUP_RETRY_DELAY).await;
                    }
                    Err(error) => {
                        return Err(format!(
                            "Company OS authorization check failed: {}",
                            error_chain(&error)
                        ));
                    }
                }
            }
        };
        let status = response.status();
        if !status.is_success() {
            return Err(if matches!(status.as_u16(), 401 | 403) {
                "Company OS rejected the principal authorization".to_owned()
            } else {
                format!(
                    "Company OS authorization check returned HTTP {}",
                    status.as_u16()
                )
            });
        }
        let session = response.json::<PrincipalSession>().await.map_err(|error| {
            format!("Company OS returned invalid authorization metadata: {error}")
        })?;
        if session.company_id != self.company_id || session.principal.trim().is_empty() {
            return Err("Company OS returned a mismatched principal authorization".to_owned());
        }
        // The principal-session route has already checked that the token is
        // active and company-bound. It intentionally does not return a caller
        // supplied scope; the desktop grants only the fixed task scope that
        // the governed ACP adapter exposes. Keep role parsing here as a
        // provenance check and never use a caller-provided role to widen it.
        if session
            .role
            .as_deref()
            .is_none_or(|role| role.trim().is_empty())
        {
            return Err("Company OS principal has no active role".to_owned());
        }
        Ok(session)
    }

    /// Human membership credentials remain the selected company's read and
    /// approval authority. Governed runs use a separate, device-issued task
    /// credential kept only in the host runtime, never saved over that binding.
    pub(crate) async fn for_task_runtime(self) -> Result<(Self, bool), String> {
        let current = self.ensure_current().await?;
        let session = current.verified_principal_session().await?;
        if session.principal_kind.as_deref() != Some("human_membership") {
            return Ok((current, false));
        }
        #[cfg(target_os = "macos")]
        {
            device_refresh::desktop_agent(&current)
                .await
                .map(|binding| (binding, true))
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err("Company OS desktop task access requires an authorized device key".into())
        }
    }

    /// Resolve the human-facing company name only after the same company-bound
    /// principal validation used by run admission succeeds. Picker UI may show
    /// this value, but the UUID in the verified grant remains the authority.
    pub async fn verified_company_context(
        &self,
    ) -> Result<(VerifiedCompanyAuthorization, String), String> {
        let authorization = self.verify().await?;
        let url = format!(
            "{}/api/company/companies/{}",
            self.api_base, self.company_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS company-context client unavailable: {error}"))?;
        let response = client
            .get(url)
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Company OS company-context check failed: {}",
                    error_chain(&error)
                )
            })?;
        if !response.status().is_success() {
            return Err(format!(
                "Company OS company-context check returned HTTP {}",
                response.status().as_u16()
            ));
        }
        let body = response.json::<Value>().await.map_err(|error| {
            format!("Company OS returned invalid company-context metadata: {error}")
        })?;
        let returned_company_id = body
            .pointer("/company/id")
            .or_else(|| body.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let display_name = body
            .pointer("/company/display_name")
            .or_else(|| body.get("display_name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty() && value.len() <= 200)
            .ok_or_else(|| "Company OS company context has no display name".to_owned())?;
        if returned_company_id != self.company_id {
            return Err("Company OS company context contradicts the active tenant".to_owned());
        }
        Ok((authorization, display_name.to_owned()))
    }

    async fn active_runtime_policy(&self) -> Result<Option<(Option<String>, Value)>, String> {
        let url = format!(
            "{}/api/company/companies/{}/runtime-policy/active",
            self.api_base, self.company_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS policy client unavailable: {error}"))?;
        let response = client
            .get(url)
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Company OS runtime policy check failed: {}",
                    error_chain(&error)
                )
            })?;
        if !response.status().is_success() {
            return Err(format!(
                "Company OS runtime policy check returned HTTP {}",
                response.status().as_u16()
            ));
        }
        let body = response.json::<Value>().await.map_err(|error| {
            format!("Company OS returned invalid runtime policy metadata: {error}")
        })?;
        let Some(active) = body.get("active_runtime_policy") else {
            return Ok(None);
        };
        if active.is_null() {
            return Ok(None);
        }
        let version = active
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let policy = active.get("policy").cloned().unwrap_or(Value::Null);
        if !policy.is_object() {
            return Err("Company OS active runtime policy is not an object".to_owned());
        }
        Ok(Some((version, policy)))
    }

    /// Picker preflight for the currently verified principal. This is a
    /// read-only hint; run admission repeats the same policy check and issues
    /// the signed grant before any provider process starts.
    pub(crate) async fn check_provider_runtime_policy(
        &self,
        provider: &str,
        role: &str,
    ) -> Result<(), String> {
        if let Some((_, policy)) = self.active_runtime_policy().await? {
            evaluate_provider_runtime_policy(&policy, provider, role)?;
        }
        Ok(())
    }

    /// The company's governed active chat model, adopted through the
    /// model-governance parity gate (`company_active_model`). `Ok(None)` means
    /// the company has not adopted one and the launcher may fall back to its
    /// local provider configuration; an adopted-but-malformed identifier is an
    /// error rather than a silent fallback.
    pub async fn active_governed_model(&self) -> Result<Option<String>, String> {
        let url = format!(
            "{}/api/company/companies/{}/models/active",
            self.api_base, self.company_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS model governance client unavailable: {error}"))?;
        let response = client
            .get(url)
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Company OS active model check failed: {}",
                    error_chain(&error)
                )
            })?;
        if !response.status().is_success() {
            return Err(format!(
                "Company OS active model check returned HTTP {}",
                response.status().as_u16()
            ));
        }
        let body = response.json::<Value>().await.map_err(|error| {
            format!("Company OS returned invalid active model metadata: {error}")
        })?;
        let Some(model) = body.get("active_model").and_then(Value::as_str) else {
            return Ok(None);
        };
        let model = model.trim();
        if model.is_empty() {
            return Ok(None);
        }
        // Same bounds the provider broker enforces on its model channel: the
        // value becomes a child-process environment variable and then argv.
        if model.len() > 256 || model.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err("Company OS active model identifier is invalid".to_owned());
        }
        Ok(Some(model.to_owned()))
    }

    /// Resolve policy, create the server-owned `agent_run`, and return only a
    /// non-secret grant that a provider broker may consume.
    pub async fn admit_provider_runtime(
        &self,
        provider: &str,
    ) -> Result<CompanyOsRuntimeGrant, String> {
        let workspace = std::env::current_dir()
            .map_err(|error| format!("governed workspace is unavailable: {error}"))?;
        self.admit_provider_runtime_with_model(provider, None, workspace.to_string_lossy().as_ref())
            .await
    }

    /// Admit a provider runtime and record its non-secret model selection.
    ///
    /// The model is receipt metadata only: credentials remain in the broker's
    /// credential boundary, and the model is still applied through the
    /// provider's ACP config option after launch. Keeping this separate from
    /// the provider grant preserves compatibility for callers that do not
    /// expose a model picker.
    pub async fn admit_provider_runtime_with_model(
        &self,
        provider: &str,
        model: Option<&str>,
        workspace_root: &str,
    ) -> Result<CompanyOsRuntimeGrant, String> {
        self.admit_provider_runtime_with_options(provider, model, workspace_root, None, false)
            .await
    }

    pub async fn admit_provider_runtime_with_options(
        &self,
        provider: &str,
        model: Option<&str>,
        workspace_root: &str,
        task_id: Option<&str>,
        request_allow_subagents: bool,
    ) -> Result<CompanyOsRuntimeGrant, String> {
        let provider = provider.trim().to_ascii_lowercase();
        if !matches!(
            provider.as_str(),
            "claude-code" | "codex" | "pi" | "omp" | "openrouter"
        ) {
            return Err(format!(
                "Company OS broker does not support provider {provider}"
            ));
        }
        let model = model
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_owned);
        let model = model.ok_or_else(|| {
            "Company OS governed provider requires the model selected in Zeron".to_owned()
        })?;
        bounded_token("model", &model)
            .map_err(|error| format!("model selection is invalid: {error}"))?;
        let workspace_root = Path::new(workspace_root);
        if !workspace_root.is_absolute() {
            return Err("Company OS governed provider requires an absolute workspace root".into());
        }
        let workspace_root = workspace_root
            .to_str()
            .filter(|root| !root.is_empty() && root.len() <= 4096)
            .ok_or_else(|| "Company OS governed workspace root is invalid".to_owned())?
            .to_owned();
        let task_id = task_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| {
                Uuid::parse_str(value)
                    .map(|_| value.to_owned())
                    .map_err(|_| "Company OS governed task id must be a UUID".to_owned())
            })
            .transpose()?;
        // When no existing task is selected, the server atomically creates a
        // visible parent task in the same admission transaction. The desktop
        // never invents a task id or mutates the run after issuance.
        let authorization = self.verify().await?;
        let (policy_version, policy) = match self.active_runtime_policy().await? {
            Some((version, policy)) => (version, Some(policy)),
            None => (None, None),
        };
        if let Some(policy) = policy.as_ref() {
            evaluate_provider_runtime_policy(policy, &provider, &authorization.role)?;
        }
        let external_run_id = format!("zeron-desktop:{}", Uuid::new_v4());
        let host_model_binding =
            HostModelBinding::zeron_selected(&provider, &model, &external_run_id)?;
        let url = format!(
            "{}/api/company/companies/{}/agent-runs",
            self.api_base, self.company_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS run client unavailable: {error}"))?;
        let admission_body = provider_run_admission_body(
            &external_run_id,
            &provider,
            &host_model_binding,
            &authorization,
            policy_version.as_deref(),
            &workspace_root,
            task_id.as_deref(),
            request_allow_subagents,
            std::env::var("COMPANY_OS_DESKTOP_COMPUTER_CONTROL")
                .ok()
                .as_deref(),
        );
        // Every attempt resends this exact body, so the server sees one
        // external_run_id and returns the run it already admitted rather than
        // creating another. That makes it safe to retry after the 8 s timeout
        // or a dropped connection, when the first attempt may have landed.
        let readiness = ReadinessPolicy::for_api_base(&self.api_base);
        let response = send_admission(&client, &readiness, || {
            client
                .post(&url)
                .bearer_auth(&self.api_bearer_token)
                .header("x-hsm-principal-token", &self.principal_token)
                .header("x-hsm-principal-company-id", &self.company_id)
                .json(&admission_body)
                .send()
        })
        .await
        .map_err(|error| format!("Company OS run admission failed: {error}"))?;
        let status = response.status();
        if !status.is_success() {
            let detail = response
                .text()
                .await
                .ok()
                .and_then(|body| run_admission_error_detail(&body));
            return Err(match detail {
                Some(detail) => format!(
                    "Company OS run admission returned HTTP {}: {detail}",
                    status.as_u16()
                ),
                None => format!("Company OS run admission returned HTTP {}", status.as_u16()),
            });
        }
        let body = response.json::<Value>().await.map_err(|error| {
            format!("Company OS returned invalid run admission metadata: {error}")
        })?;
        let run_id = body
            .pointer("/run/id")
            .and_then(Value::as_str)
            .filter(|id| Uuid::parse_str(id).is_ok())
            .ok_or_else(|| "Company OS did not return a server-owned run id".to_owned())?;
        let signed: SignedRunCapabilityGrant = serde_json::from_value(
            body.get("run_capability_grant")
                .cloned()
                .filter(|value| !value.is_null())
                .ok_or_else(|| {
                    "Company OS did not return a signed run capability grant".to_owned()
                })?,
        )
        .map_err(|error| format!("Company OS returned invalid run capability metadata: {error}"))?;
        let signed = verify_signed_run_capability_grant(
            signed,
            &self.run_capability_verifying_key,
            &authorization,
            &provider,
            &model,
            run_id,
            &workspace_root,
        )?;
        Ok(runtime_grant(signed, host_model_binding))
    }

    /// Renew the existing live run, retaining its immutable identity and all
    /// ceilings. The caller supplies a freshly verified host credential; a
    /// genuine authorization refusal is final, never retried as a model turn.
    pub(crate) async fn renew_provider_runtime(
        &self,
        previous: &CompanyOsRuntimeGrant,
    ) -> Result<CompanyOsRuntimeGrant, String> {
        if self.company_id != previous.company_id || previous.workspace_roots.len() != 1 {
            return Err(
                "Company OS runtime renewal changed the admitted company or workspace".into(),
            );
        }
        previous.host_model_binding.validate(&previous.provider)?;
        let external_run_id = &previous.host_model_binding.attestation.reference;
        if !external_run_id.starts_with("zeron-desktop:") {
            return Err("Company OS runtime renewal has no original desktop run identity".into());
        }
        let claims = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(&previous.signed_payload)
                .map_err(|_| "Company OS runtime renewal has invalid original authority")?,
        )
        .map_err(|_| "Company OS runtime renewal has invalid original authority")?;
        let original = SignedRunCapabilityGrant {
            algorithm: "ed25519".into(),
            payload: previous.signed_payload.clone(),
            signature: previous.signature.clone(),
            claims,
        };
        let original_claims = verify_signed(
            &self.run_capability_verifying_key,
            &original,
            VerificationTime::SignatureOnly,
        )
        .map_err(|_| "Company OS runtime renewal has invalid original authority")?;
        let authorization = self.verify().await?;
        if authorization.principal != previous.principal
            || authorization.role != original_claims.role
        {
            return Err(
                "Company OS runtime renewal changed the admitted principal authority".into(),
            );
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| "Company OS runtime renewal is unavailable".to_owned())?;
        let url = format!(
            "{}/api/company/companies/{}/agent-runs",
            self.api_base, self.company_id
        );
        // The server retains the original model/policy/workspace metadata and
        // refuses to renew a terminal run. Every transport retry uses this
        // same idempotency key, without launching another provider.
        let body = serde_json::json!({
            "external_run_id": external_run_id,
            "external_system": "zeron-desktop",
        });
        let response = send_admission(
            &client,
            &ReadinessPolicy::for_api_base(&self.api_base),
            || {
                client
                    .post(&url)
                    .bearer_auth(&self.api_bearer_token)
                    .header("x-hsm-principal-token", &self.principal_token)
                    .header("x-hsm-principal-company-id", &self.company_id)
                    .json(&body)
                    .send()
            },
        )
        .await
        .map_err(|_| "Company OS runtime renewal is temporarily unavailable".to_owned())?;
        if !response.status().is_success() {
            return Err(match response.status().as_u16() {
                401 | 403 => "Company OS authorization could not be renewed; this device needs authorization for the selected company".into(),
                409 => "This Company OS run is no longer active; start a new turn to reconnect".into(),
                429 | 500..=599 => "Company OS runtime renewal is temporarily unavailable".into(),
                404 | 405 => "Update and restart Company OS to renew desktop run authority".into(),
                _ => "Company OS rejected desktop run renewal".into(),
            });
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| "Company OS returned invalid runtime renewal metadata")?;
        if body.get("idempotent").and_then(Value::as_bool) != Some(true)
            || body.pointer("/run/id").and_then(Value::as_str) != Some(previous.run_id.as_str())
        {
            return Err("Company OS runtime renewal did not retain the existing run".into());
        }
        let signed: SignedRunCapabilityGrant = serde_json::from_value(
            body.get("run_capability_grant")
                .cloned()
                .unwrap_or(Value::Null),
        )
        .map_err(|_| "Company OS returned invalid renewed authority")?;
        let signed = verify_signed_run_capability_grant(
            signed,
            &self.run_capability_verifying_key,
            &authorization,
            &previous.provider,
            &previous.host_model_binding.effective_model,
            &previous.run_id,
            &previous.workspace_roots[0],
        )?;
        let mut identity = signed.claims.clone();
        identity.grant_id = original_claims.grant_id;
        identity.issued_at_unix = original_claims.issued_at_unix;
        identity.expires_at_unix = original_claims.expires_at_unix;
        if identity != original_claims {
            return Err(
                "Company OS runtime renewal changed the admitted identity or capability ceilings"
                    .into(),
            );
        }
        Ok(runtime_grant(signed, previous.host_model_binding.clone()))
    }

    pub(crate) async fn authorize_runtime_action(
        &self,
        grant: &CompanyOsRuntimeGrant,
        mut intent: NativeActionIntent,
    ) -> Result<NativeActionDecision, String> {
        if grant.company_id != self.company_id
            || Uuid::parse_str(&grant.run_id).is_err()
            || intent.schema != "hsm.company_os.run_capability_action.v1"
            || intent.action_id.is_nil()
        {
            return Err("invalid Company OS native action authorization".to_owned());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "local clock cannot validate the Company OS run capability".to_owned())?
            .as_secs() as i64;
        if grant.expires_at_unix <= now {
            return Err("Company OS run capability expired before native action".to_owned());
        }
        intent.grant_payload.clone_from(&grant.signed_payload);
        intent.grant_signature.clone_from(&grant.signature);
        let url = format!(
            "{}/api/company/companies/{}/agent-runs/{}/capability-actions/authorize",
            self.api_base, self.company_id, grant.run_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| {
                format!("Company OS native authorization client unavailable: {error}")
            })?;
        let response = client
            .post(url)
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .header("x-hsm-principal-company-id", &self.company_id)
            .json(&intent)
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Company OS native action authorization failed: {}",
                    error_chain(&error)
                )
            })?;
        if !response.status().is_success() {
            return Err(format!(
                "Company OS native action authorization returned HTTP {}",
                response.status().as_u16()
            ));
        }
        let decision = response
            .json::<NativeActionDecision>()
            .await
            .map_err(|error| {
                format!("Company OS returned invalid native authorization: {error}")
            })?;
        if decision.action_id != intent.action_id
            || !matches!(
                decision.decision.as_str(),
                "allow" | "deny" | "require_approval"
            )
            || !decision.binding_digest.starts_with("sha256:")
            || decision.binding_digest.len() != 71
        {
            return Err("Company OS native authorization contradicted the action".to_owned());
        }
        Ok(decision)
    }

    pub(crate) async fn settle_runtime_action(
        &self,
        grant: &CompanyOsRuntimeGrant,
        action_id: Uuid,
        binding_digest: &str,
        outcome: &str,
        result_digest: Option<&str>,
    ) -> Result<(), String> {
        if grant.company_id != self.company_id
            || action_id.is_nil()
            || !matches!(outcome, "success" | "error" | "cancelled")
            || !binding_digest.starts_with("sha256:")
            || binding_digest.len() != 71
        {
            return Err("invalid Company OS native action settlement".to_owned());
        }
        let url = format!(
            "{}/api/company/companies/{}/agent-runs/{}/capability-actions/{}/settle",
            self.api_base, self.company_id, grant.run_id, action_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS native settlement client unavailable: {error}"))?;
        let response = client
            .post(url)
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .header("x-hsm-principal-company-id", &self.company_id)
            .json(&serde_json::json!({
                "schema": "hsm.company_os.run_capability_action.v1",
                "grant_payload": grant.signed_payload,
                "grant_signature": grant.signature,
                "binding_digest": binding_digest,
                "outcome": outcome,
                "result_digest": result_digest,
            }))
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Company OS native action settlement failed: {}",
                    error_chain(&error)
                )
            })?;
        if !response.status().is_success() {
            return Err(format!(
                "Company OS native action settlement returned HTTP {}",
                response.status().as_u16()
            ));
        }
        Ok(())
    }

    pub(crate) async fn runtime_action_status(
        &self,
        grant: &CompanyOsRuntimeGrant,
        action_id: Uuid,
    ) -> Result<NativeActionStatus, String> {
        if grant.company_id != self.company_id || action_id.is_nil() {
            return Err("invalid Company OS native action status lookup".to_owned());
        }
        let url = format!(
            "{}/api/company/companies/{}/agent-runs/{}/capability-actions/{}/status",
            self.api_base, self.company_id, grant.run_id, action_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS native status client unavailable: {error}"))?;
        let response = client
            .get(url)
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .header("x-hsm-principal-company-id", &self.company_id)
            .header("x-hsm-run-capability-grant", &grant.signed_payload)
            .header("x-hsm-run-capability-signature", &grant.signature)
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Company OS native action status failed: {}",
                    error_chain(&error)
                )
            })?;
        if !response.status().is_success() {
            return Err(format!(
                "Company OS native action status returned HTTP {}",
                response.status().as_u16()
            ));
        }
        let status = response
            .json::<NativeActionStatus>()
            .await
            .map_err(|error| {
                format!("Company OS returned invalid native action status: {error}")
            })?;
        if status.schema != "hsm.company_os.native_action_status.v1"
            || status.company_id != grant.company_id
            || status.run_id != grant.run_id
            || status.action_id != action_id
            || status.decision != "deny"
            || !status.binding_digest.starts_with("sha256:")
            || status.binding_digest.len() != 71
        {
            return Err("Company OS native action status contradicted the signed run".to_owned());
        }
        Ok(status)
    }

    /// Record a completed ACP turn while the persistent desktop session stays
    /// alive. This is deliberately nonterminal: `finished_at` remains unset
    /// until the child session actually terminates.
    pub async fn record_runtime_turn(
        &self,
        grant: &CompanyOsRuntimeGrant,
        summary: Option<&str>,
    ) -> Result<(), String> {
        self.record_runtime_turn_outcome(grant, 0, "completed", summary, None)
            .await
    }

    /// Append one immutable, retry-safe ACP turn outcome. Failed and
    /// cancelled turns are events too; only completed turns refresh the
    /// mutable running projection.
    pub async fn record_runtime_turn_outcome(
        &self,
        grant: &CompanyOsRuntimeGrant,
        turn_sequence: u64,
        outcome: &str,
        summary: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), String> {
        self.record_runtime_turn_outcome_with_evidence(
            grant,
            turn_sequence,
            outcome,
            summary,
            error,
            TurnReceiptUsage::default(),
        )
        .await
    }

    /// Same receipt, plus the typed evidence Company OS projects into its
    /// ledger columns and OpenTelemetry spans: token usage under
    /// `receipt.prompt_tokens/completion_tokens/total_tokens` (the server's
    /// embedded-receipt projection reads exactly those keys) and the MCP tools
    /// the turn used under `receipt.tool_calls`. Before this, both lived only
    /// inside the `summary` JSON string, which no server column read, so every
    /// desktop turn looked tool-less and token-less in fleet views.
    pub async fn record_runtime_turn_outcome_with_evidence(
        &self,
        grant: &CompanyOsRuntimeGrant,
        turn_sequence: u64,
        outcome: &str,
        summary: Option<&str>,
        error: Option<&str>,
        usage: TurnReceiptUsage,
    ) -> Result<(), String> {
        if grant.company_id != self.company_id || grant.provider.trim().is_empty() {
            return Err("invalid Company OS runtime turn receipt".to_owned());
        }
        if !matches!(outcome, "completed" | "failed" | "cancelled") {
            return Err("invalid Company OS runtime turn outcome".to_owned());
        }
        grant.host_model_binding.validate(&grant.provider)?;
        if summary.is_some_and(|value| value.len() > TURN_RECEIPT_SUMMARY_MAX_BYTES)
            || error.is_some_and(|value| value.len() > TURN_RECEIPT_SUMMARY_MAX_BYTES)
        {
            return Err("Company OS runtime turn receipt summary is too large".to_owned());
        }
        let run_url = format!(
            "{}/api/company/companies/{}/agent-runs/{}",
            self.api_base, self.company_id, grant.run_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS turn receipt client unavailable: {error}"))?;
        let (event_type, error_code) = match outcome {
            "completed" => ("runtime_turn_completed", None),
            "failed" => ("runtime_turn_failed", Some("desktop_turn_failed")),
            "cancelled" => ("runtime_turn_cancelled", Some("desktop_turn_cancelled")),
            _ => unreachable!("validated above"),
        };
        let idempotency_key = format!("zeron-desktop-turn:{}:{turn_sequence}", grant.run_id);
        let event_response = client
            .post(format!("{run_url}/execution-events"))
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .header("x-hsm-principal-company-id", &self.company_id)
            .json(&serde_json::json!({
                "event_type": event_type,
                "phase": outcome,
                "lane": "zeron_desktop",
                "duration_ms": usage.duration_ms,
                "backend": "company_os_provider_broker",
                "model": grant.host_model_binding.effective_model,
                "error_code": error_code,
                "payload": {
                    "schema": "hsm.company_os.turn_receipt.v1",
                    "receipt_kind": "turn_nonterminal",
                    "run_id": grant.run_id,
                    "turn_sequence": turn_sequence,
                    "outcome": outcome,
                    "idempotency_key": idempotency_key,
                    "summary": summary,
                    "error": error,
                    "receipt": {
                        "provider": grant.provider,
                        "requested_model": grant.host_model_binding.requested_model,
                        "effective_model": grant.host_model_binding.effective_model,
                        "model_source": grant.host_model_binding.source,
                        "fallback_reason": grant.host_model_binding.fallback_reason,
                        "host_model_binding": grant.host_model_binding,
                        "prompt_tokens": usage.prompt_tokens(),
                        "completion_tokens": usage.completion_tokens(),
                        "total_tokens": usage.total_tokens(),
                        "cost_usd": usage.cost_usd,
                        "tool_calls": usage.tool_calls,
                    }
                }
            }))
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Company OS runtime turn event failed: {}",
                    error_chain(&error)
                )
            })?;
        if !event_response.status().is_success() {
            return Err(format!(
                "Company OS runtime turn event returned HTTP {}",
                event_response.status().as_u16()
            ));
        }
        if outcome != "completed" {
            return Ok(());
        }
        let response = client
            .patch(run_url)
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .header("x-hsm-principal-company-id", &self.company_id)
            .json(&serde_json::json!({
                "status": "running",
                "expected_status": "running",
                "finished_at": false,
                "summary": summary,
                "meta": {
                    "runtime_surface": "zeron_desktop",
                    "provider": grant.provider,
                    "model": grant.host_model_binding.effective_model,
                    "host_model_binding": grant.host_model_binding,
                    "run_id": grant.run_id,
                    "receipt": "turn_nonterminal",
                }
            }))
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Company OS runtime turn receipt failed: {}",
                    error_chain(&error)
                )
            })?;
        if !response.status().is_success() {
            return Err(format!(
                "Company OS runtime turn receipt returned HTTP {}",
                response.status().as_u16()
            ));
        }
        Ok(())
    }

    /// Terminally settle a broker-owned run. A successful provider turn is
    /// never reported as governed success if this receipt write fails.
    pub async fn settle_runtime_run(
        &self,
        grant: &CompanyOsRuntimeGrant,
        status: &str,
        summary: Option<&str>,
    ) -> Result<(), String> {
        if grant.company_id != self.company_id
            || !matches!(status, "success" | "error" | "cancelled")
        {
            return Err("invalid Company OS runtime settlement".to_owned());
        }
        grant.host_model_binding.validate(&grant.provider)?;
        let url = format!(
            "{}/api/company/companies/{}/agent-runs/{}",
            self.api_base, self.company_id, grant.run_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS settlement client unavailable: {error}"))?;
        let response = client
            .patch(url)
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .header("x-hsm-principal-company-id", &self.company_id)
            .json(&serde_json::json!({
                "status": status,
                "expected_status": "running",
                "finished_at": true,
                "summary": summary,
                "meta": {
                    "runtime_surface": "zeron_desktop",
                    "provider": grant.provider,
                    "model": grant.host_model_binding.effective_model,
                    "host_model_binding": grant.host_model_binding,
                    "run_id": grant.run_id,
                    "settlement": "host_verified",
                }
            }))
            .send()
            .await
            .map_err(|error| {
                format!(
                    "Company OS runtime settlement failed: {}",
                    error_chain(&error)
                )
            })?;
        if !response.status().is_success() {
            return Err(format!(
                "Company OS runtime settlement returned HTTP {}",
                response.status().as_u16()
            ));
        }
        Ok(())
    }
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn resolved_binding_file() -> Result<(Option<PathBuf>, bool), String> {
    if let Some(path) = env_value("HSM_COMPANY_OS_BINDING_FILE") {
        return Ok((Some(PathBuf::from(path)), true));
    }
    if let Some(path) = active_company_binding_file()? {
        return Ok((Some(path), true));
    }
    if let Some(path) = env_value("HSM_BR_BV_BINDING_FILE") {
        return Ok((Some(PathBuf::from(path)), true));
    }
    if let Some(root) = env_value("HSMII_HOME") {
        let path = PathBuf::from(root).join(".env.br-bv.local");
        if path.exists() {
            return Ok((Some(path), false));
        }
    }
    // Development builds live at repo/external/company-os-desktop; use the
    // compile-time repository root as a convenience without making the app
    // depend on the caller's working directory.
    Ok((
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(4)
            .map(|root| root.join(".env.br-bv.local"))
            .filter(|path| path.exists()),
        false,
    ))
}

fn active_company_binding_file() -> Result<Option<PathBuf>, String> {
    let auth_home = env_value("HSM_COMPANY_OS_AUTH_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".hsmii"))
        });
    auth_home
        .as_deref()
        .map(active_company_binding_file_in)
        .transpose()
        .map(Option::flatten)
}

fn active_company_binding_file_in(auth_home: &Path) -> Result<Option<PathBuf>, String> {
    let active_path = auth_home.join("company-os-active-company.env");
    let metadata = match std::fs::symlink_metadata(&active_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "active Company OS selection cannot be inspected: {error}"
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err("active Company OS selection must be a regular non-symlink file".to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o777 != 0o600 {
            return Err("active Company OS selection must have mode 600".to_owned());
        }
    }
    let raw = std::fs::read_to_string(&active_path)
        .map_err(|error| format!("active Company OS selection cannot be read: {error}"))?;
    let mut schema = None;
    let mut company_id = None;
    for line in raw.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "HSM_ACTIVE_COMPANY_SCHEMA" => schema = Some(value.trim()),
            "HSM_COMPANY_ID" => company_id = Some(value.trim()),
            _ => {}
        }
    }
    if schema != Some(ACTIVE_COMPANY_SCHEMA_V1) {
        return Err("active Company OS selection has an unsupported schema".to_owned());
    }
    let company_id =
        company_id.ok_or_else(|| "active Company OS selection has no company id".to_owned())?;
    uuid::Uuid::parse_str(company_id)
        .map_err(|_| "active Company OS selection company id must be a UUID".to_owned())?;
    let binding_path = auth_home
        .join("company-os-tenants")
        .join(format!("{}.env", company_id.to_ascii_lowercase()));
    let values = read_protected_binding(&binding_path)?;
    if values.get("HSM_COMPANY_ID").map(String::as_str) != Some(company_id) {
        return Err(
            "active Company OS selection contradicts its tenant principal binding".to_owned(),
        );
    }
    Ok(Some(binding_path))
}

fn bearer_file_path(
    explicit_file: Option<&Path>,
    auth_home: Option<&Path>,
    hsmii_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    explicit_file
        .map(Path::to_path_buf)
        .or_else(|| auth_home.map(|root| root.join("company-os-api.bearer")))
        // HSMII_HOME is also used by the headed desktop as a code/resource
        // root. Keep the stable private auth home ahead of it so that the
        // desktop does not silently select a second transport bearer.
        .or_else(|| home.map(|root| root.join(".hsmii/company-os-api.bearer")))
        .or_else(|| hsmii_home.map(|root| root.join("company-os-api.bearer")))
}

fn read_bearer_file() -> Option<String> {
    let explicit_file = env_value("HSM_COMPANY_API_BEARER_FILE").map(PathBuf::from);
    let auth_home = env_value("HSM_COMPANY_OS_AUTH_HOME").map(PathBuf::from);
    let hsmii_home = env_value("HSMII_HOME").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path = bearer_file_path(
        explicit_file.as_deref(),
        auth_home.as_deref(),
        hsmii_home.as_deref(),
        home.as_deref(),
    )?;
    read_private_value(&path)
}

fn read_run_capability_verifying_key() -> Result<Vec<u8>, String> {
    let value = if let Some(value) = env_value("HSM_RUN_CAPABILITY_VERIFYING_KEY") {
        value
    } else {
        let path = env_value("HSM_RUN_CAPABILITY_VERIFYING_KEY_FILE")
            .map(PathBuf::from)
            .or_else(|| {
                env_value("HSM_COMPANY_OS_AUTH_HOME")
                    .map(PathBuf::from)
                    .map(|root| root.join("company-os-run-capability-signing.pub"))
            })
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|home| home.join(".hsmii/company-os-run-capability-signing.pub"))
            })
            .ok_or_else(|| {
                "Company OS run capability verifying key is not configured".to_owned()
            })?;
        read_private_value(&path).ok_or_else(|| {
            "Company OS run capability verifying key file is missing or not mode 600".to_owned()
        })?
    };
    let key = decode_base64_key_material(&value, "run capability verifying key")?;
    if key.len() != 32 {
        return Err("run capability verifying key must contain exactly 32 bytes".to_owned());
    }
    Ok(key)
}

fn read_protected_binding(path: &Path) -> Result<HashMap<String, String>, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Company OS binding cannot be read: {error}"))?;
    if metadata.file_type().is_symlink() {
        return Err("Company OS binding must not be a symlink".to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o777 != 0o600 {
            return Err("Company OS binding must have mode 600".to_owned());
        }
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|error| format!("Company OS binding cannot be read: {error}"))?;
    let mut values = HashMap::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if !matches!(key, "HSM_COMPANY_ID" | "HSM_PRINCIPAL_TOKEN") {
            continue;
        }
        let value = value.trim().trim_matches(['\'', '"']).trim();
        if !value.is_empty() {
            values.insert(key.to_owned(), value.to_owned());
        }
    }
    Ok(values)
}

fn read_private_value(path: &Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o777 != 0o600 {
            return None;
        }
    }
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    // The signed fixtures use this root lexically only; nothing opens it. A
    // slash-prefixed UNC path is absolute on Windows and accepted by the
    // shared grant issuer.
    #[cfg(windows)]
    const TEST_WORKSPACE: &str = "//fixture/share/workspace";
    #[cfg(not(windows))]
    const TEST_WORKSPACE: &str = "/private/tmp";
    const TEST_API_BEARER: &str = "api-secret-long-enough";
    const TEST_SIGNING_KEY: [u8; 32] = *b"0123456789abcdef0123456789abcdef";
    /// `mock_company_os` status that reads the request and closes the
    /// connection without answering, as a crashed or restarting server does.
    const HANG_UP: u16 = 0;

    #[derive(Debug)]
    struct CapturedRequest {
        method: String,
        path: String,
        body: Value,
        principal_token: Option<String>,
    }

    async fn mock_company_os(
        responses: Vec<(u16, Value)>,
    ) -> (
        String,
        mpsc::Receiver<CapturedRequest>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (request_tx, request_rx) = mpsc::channel(responses.len().max(1));
        let task = tokio::spawn(async move {
            for (status, response_body) in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0_u8; 4096];
                let header_end = loop {
                    let count = stream.read(&mut buffer).await.unwrap();
                    assert!(count > 0, "client closed before sending HTTP headers");
                    bytes.extend_from_slice(&buffer[..count]);
                    if let Some(position) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                        break position + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                while bytes.len() < header_end + content_length {
                    let count = stream.read(&mut buffer).await.unwrap();
                    assert!(count > 0, "client closed before sending HTTP body");
                    bytes.extend_from_slice(&buffer[..count]);
                }
                let request_line = headers.lines().next().unwrap();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap().to_owned();
                let path = parts.next().unwrap().to_owned();
                let body = if content_length == 0 {
                    Value::Null
                } else {
                    serde_json::from_slice(&bytes[header_end..header_end + content_length]).unwrap()
                };
                request_tx
                    .send(CapturedRequest {
                        method,
                        path,
                        body,
                        principal_token: headers.lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("x-hsm-principal-token")
                                .then(|| value.trim().to_owned())
                        }),
                    })
                    .await
                    .unwrap();
                respond(&mut stream, status, &response_body).await;
            }
        });
        (format!("http://{address}"), request_rx, task)
    }

    /// Write one JSON response, or close without answering for `HANG_UP`.
    async fn respond(stream: &mut tokio::net::TcpStream, status: u16, body: &Value) {
        if status == HANG_UP {
            return;
        }
        let response = serde_json::to_vec(body).unwrap();
        let reason = match status {
            200 => "OK",
            201 => "Created",
            403 => "Forbidden",
            500 => "Internal Server Error",
            _ => "Response",
        };
        stream
            .write_all(
                format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    response.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        stream.write_all(&response).await.unwrap();
    }

    fn binding(api_base: String) -> CompanyOsBinding {
        CompanyOsBinding {
            api_base,
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal_token: "principal-secret".into(),
            api_bearer_token: TEST_API_BEARER.into(),
            run_capability_verifying_key:
                company_os_run_capability::verifying_key_from_signing_key(&TEST_SIGNING_KEY)
                    .unwrap()
                    .to_vec(),
        }
    }

    #[tokio::test]
    async fn existing_agent_binding_is_preserved_for_task_runtime() {
        let session = serde_json::json!({
            "company_id": "00000000-0000-4000-8000-000000000001",
            "principal": "legacy-worker",
            "principal_kind": "company_agent",
            "role": "worker"
        });
        let (api_base, mut requests, server) =
            mock_company_os(vec![(200, session.clone()), (200, session)]).await;
        let original = binding(api_base);
        let token = original.principal_token.clone();
        let (task_binding, device_issued) = original.for_task_runtime().await.unwrap();
        server.await.unwrap();
        assert_eq!(task_binding.principal_token, token);
        assert!(
            !device_issued,
            "existing agent bindings keep their protected legacy sidecar path"
        );
        while let Some(request) = requests.recv().await {
            assert_eq!(request.method, "GET");
            assert!(request.path.ends_with("/work-packages/principal-session"));
            assert_eq!(request.principal_token.as_deref(), Some(token.as_str()));
        }
    }

    fn signed_run_grant(
        run_id: &str,
        provider: &str,
        model: &str,
        workspace_root: &str,
        policy_version: Option<&str>,
    ) -> Value {
        use company_os_run_capability::{GrantRequest, issue};

        let issued_at_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        serde_json::to_value(
            issue(
                &TEST_SIGNING_KEY,
                GrantRequest {
                    company_id: Uuid::parse_str("00000000-0000-4000-8000-000000000001").unwrap(),
                    principal: "owner".into(),
                    role: "owner".into(),
                    run_id: Uuid::parse_str(run_id).unwrap(),
                    task_id: None,
                    provider: provider.into(),
                    model: model.into(),
                    workspace_roots: vec![workspace_root.into()],
                    policy_version: policy_version.map(str::to_owned),
                    allow_subagents: false,
                    budget_monthly_cents: None,
                    guardrail_contract_digest: None,
                    issued_at_unix,
                    expires_at_unix: issued_at_unix + 900,
                },
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn renewal_keeps_the_existing_run_and_immutable_model_before_next_turn() {
        let run_id = "00000000-0000-4000-8000-000000000002";
        let session = serde_json::json!({
            "company_id": "00000000-0000-4000-8000-000000000001",
            "principal": "owner", "role": "owner"
        });
        let first = signed_run_grant(run_id, "omp", "openai-codex/gpt-5.5", TEST_WORKSPACE, None);
        let second = signed_run_grant(run_id, "omp", "openai-codex/gpt-5.5", TEST_WORKSPACE, None);
        let (api_base, mut requests, mut server) = mock_company_os(vec![
            (200, session.clone()),
            (200, serde_json::json!({})),
            (201, serde_json::json!({"run":{"id":run_id},"run_capability_grant":first})),
            (200, session),
            (200, serde_json::json!({"run":{"id":run_id},"idempotent":true,"run_capability_grant":second})),
        ]).await;
        let binding = binding(api_base);
        let first = binding
            .admit_provider_runtime_with_model("omp", Some("openai-codex/gpt-5.5"), TEST_WORKSPACE)
            .await
            .unwrap();
        let renewed = binding.renew_provider_runtime(&first).await;
        let served = tokio::time::timeout(Duration::from_secs(2), &mut server).await;
        if served.is_err() {
            server.abort();
            let _ = server.await;
        } else {
            served.unwrap().unwrap();
        }
        let renewed = renewed.expect("the next turn needs fresh authority for the existing run");
        assert_eq!(renewed.run_id, first.run_id);
        assert_eq!(renewed.host_model_binding, first.host_model_binding);
        assert_ne!(renewed.signed_payload, first.signed_payload);
        let mut posts = Vec::new();
        while let Some(request) = requests.recv().await {
            if request.method == "POST" {
                posts.push(request);
            }
        }
        assert_eq!(
            posts.len(),
            2,
            "renewal must not create or prompt another provider"
        );
        assert_eq!(
            posts[1].body["external_run_id"],
            posts[0].body["external_run_id"]
        );
        assert_eq!(posts[1].body["external_system"], "zeron-desktop");
        assert!(
            posts[1].body.get("meta").is_none(),
            "the server retains its immutable original metadata"
        );
    }

    async fn renewal_refusal_fixture(
        status: u16,
        response: Value,
    ) -> (
        CompanyOsBinding,
        CompanyOsRuntimeGrant,
        mpsc::Receiver<CapturedRequest>,
        tokio::task::JoinHandle<()>,
    ) {
        let run_id = "00000000-0000-4000-8000-000000000002";
        let session = serde_json::json!({"company_id":"00000000-0000-4000-8000-000000000001","principal":"owner","role":"owner"});
        let first = signed_run_grant(run_id, "omp", "openai-codex/gpt-5.5", TEST_WORKSPACE, None);
        let (base, requests, server) = mock_company_os(vec![
            (200, session.clone()),
            (200, serde_json::json!({})),
            (
                201,
                serde_json::json!({"run":{"id":run_id},"run_capability_grant":first}),
            ),
            (200, session),
            (status, response),
        ])
        .await;
        let binding = binding(base);
        let first = binding
            .admit_provider_runtime_with_model("omp", Some("openai-codex/gpt-5.5"), TEST_WORKSPACE)
            .await;
        if first.is_err() {
            server.abort();
            let _ = server.await;
            panic!("initial fixture admission failed: {first:?}");
        }
        (binding, first.unwrap(), requests, server)
    }

    #[tokio::test]
    async fn renewal_authorization_refusal_does_not_retry_or_expose_transport_errors() {
        let (binding, grant, mut requests, server) = renewal_refusal_fixture(
            401,
            serde_json::json!({"error":"hsmp_private_server_detail"}),
        )
        .await;
        let result = binding.renew_provider_runtime(&grant).await;
        server.await.unwrap();
        let error =
            result.expect_err("revoked run authority must stop before another provider turn");
        assert!(error.contains("needs authorization"), "{error}");
        assert!(!error.contains("401") && !error.contains("hsmp_private_server_detail"));
        let mut posts = Vec::new();
        while let Some(request) = requests.recv().await {
            if request.method == "POST" {
                posts.push(request);
            }
        }
        assert_eq!(
            posts.len(),
            2,
            "one initial admission and one refused renewal, with no authorization retry"
        );
        assert_eq!(
            posts[0].body["external_run_id"],
            posts[1].body["external_run_id"]
        );
    }

    #[tokio::test]
    async fn renewal_refuses_a_validly_signed_different_model() {
        let run_id = "00000000-0000-4000-8000-000000000002";
        let changed = signed_run_grant(
            run_id,
            "omp",
            "openai-codex/different-model",
            TEST_WORKSPACE,
            None,
        );
        let (binding,grant,_requests,server)=renewal_refusal_fixture(200,serde_json::json!({"run":{"id":run_id},"idempotent":true,"run_capability_grant":changed})).await;
        let result = binding.renew_provider_runtime(&grant).await;
        server.await.unwrap();
        let error = result.expect_err("renewal must never change the selected model");
        assert!(error.contains("contradicts the admitted run"), "{error}");
    }

    #[test]
    fn active_company_pointer_resolves_the_matching_private_tenant_binding() {
        let auth_home = tempfile::tempdir().unwrap();
        let company_id = "11111111-1111-4111-8111-111111111111";
        let tenants = auth_home.path().join("company-os-tenants");
        std::fs::create_dir(&tenants).unwrap();
        let active = auth_home.path().join("company-os-active-company.env");
        let tenant = tenants.join(format!("{company_id}.env"));
        std::fs::write(
            &active,
            format!(
                "HSM_ACTIVE_COMPANY_SCHEMA={ACTIVE_COMPANY_SCHEMA_V1}\nHSM_COMPANY_ID={company_id}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            &tenant,
            format!("HSM_COMPANY_ID={company_id}\nHSM_PRINCIPAL_TOKEN=principal\n"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&active, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::set_permissions(&tenant, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        assert_eq!(
            active_company_binding_file_in(auth_home.path()).unwrap(),
            Some(tenant)
        );
    }

    #[test]
    fn active_company_pointer_fails_closed_on_tenant_mismatch() {
        let auth_home = tempfile::tempdir().unwrap();
        let selected = "11111111-1111-4111-8111-111111111111";
        let bound = "22222222-2222-4222-8222-222222222222";
        let tenants = auth_home.path().join("company-os-tenants");
        std::fs::create_dir(&tenants).unwrap();
        let active = auth_home.path().join("company-os-active-company.env");
        let tenant = tenants.join(format!("{selected}.env"));
        std::fs::write(
            &active,
            format!(
                "HSM_ACTIVE_COMPANY_SCHEMA={ACTIVE_COMPANY_SCHEMA_V1}\nHSM_COMPANY_ID={selected}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            &tenant,
            format!("HSM_COMPANY_ID={bound}\nHSM_PRINCIPAL_TOKEN=principal\n"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&active, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::set_permissions(&tenant, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let error = active_company_binding_file_in(auth_home.path())
            .expect_err("a mismatched tenant binding must not fall back to ambient authority");
        assert!(error.contains("contradicts"));
    }

    #[test]
    fn binding_parser_ignores_unrelated_and_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binding.env");
        std::fs::write(
            &path,
            "# comment\nHSM_COMPANY_ID = \"00000000-0000-0000-0000-000000000001\"\nHSM_PRINCIPAL_TOKEN=principal\nOTHER=ignored\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let values = read_protected_binding(&path).unwrap();
        assert_eq!(
            values.get("HSM_COMPANY_ID").map(String::as_str),
            Some("00000000-0000-0000-0000-000000000001")
        );
        assert_eq!(
            values.get("HSM_PRINCIPAL_TOKEN").map(String::as_str),
            Some("principal")
        );
        assert!(!values.contains_key("OTHER"));
    }

    #[test]
    fn bearer_resolution_keeps_repository_root_from_shadowing_user_private_auth_home() {
        let home = tempfile::tempdir().unwrap();
        let repository_root = tempfile::tempdir().unwrap();

        let resolved =
            bearer_file_path(None, None, Some(repository_root.path()), Some(home.path()));

        assert_eq!(
            resolved,
            Some(home.path().join(".hsmii/company-os-api.bearer"))
        );
    }

    #[test]
    fn verified_handoff_is_fixed_to_tasks_scope() {
        let auth = VerifiedCompanyAuthorization {
            company_id: "company".into(),
            principal: "owner".into(),
            scopes: TASK_SCOPE.into(),
            role: "owner".into(),
        };
        assert_eq!(auth.scopes, "company_os:tasks");
    }

    #[test]
    fn provider_policy_is_deterministic_and_fail_closed_when_explicit() {
        let policy = serde_json::json!({
            "provider_runtimes": {
                "claude-code": { "decision": "deny" },
                "codex": { "requires_admin": true },
            }
        });
        assert!(evaluate_provider_runtime_policy(&policy, "claude-code", "owner").is_err());
        assert!(evaluate_provider_runtime_policy(&policy, "codex", "member").is_err());
        assert!(evaluate_provider_runtime_policy(&policy, "codex", "admin").is_ok());
        assert!(evaluate_provider_runtime_policy(&policy, "pi", "member").is_err());
    }

    #[test]
    fn provider_run_admission_uses_canonical_worker_execution_mode() {
        let authorization = VerifiedCompanyAuthorization {
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            principal: "owner".into(),
            scopes: TASK_SCOPE.into(),
            role: "owner".into(),
        };

        let body = provider_run_admission_body(
            "zeron-desktop:test",
            "omp",
            &HostModelBinding::zeron_selected("omp", "openai-codex/gpt-5.5", "zeron-desktop:test")
                .unwrap(),
            &authorization,
            Some("policy-v1"),
            TEST_WORKSPACE,
            Some("00000000-0000-4000-8000-000000000009"),
            true,
            Some("1"),
        );

        assert_eq!(body["meta"]["request_desktop_control"], true);
        assert_eq!(body["meta"]["execution_mode"], "worker");
        assert_eq!(
            body["meta"]["execution_backend"],
            "company_os_provider_broker"
        );
        assert_eq!(body["meta"]["runtime_surface"], "zeron_desktop");
        assert_eq!(body["task_id"], "00000000-0000-4000-8000-000000000009");
        assert_eq!(body["meta"]["request_allow_subagents"], true);
        assert!(
            body["meta"].get("model_source").is_none(),
            "model provenance is derived by Company OS admission, never asserted by the desktop"
        );
    }

    #[test]
    fn desktop_control_admission_requires_explicit_installation_setting() {
        let authorization = VerifiedCompanyAuthorization {
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            principal: "owner".into(),
            scopes: TASK_SCOPE.into(),
            role: "owner".into(),
        };
        let binding =
            HostModelBinding::zeron_selected("omp", "openai-codex/gpt-5.5", "zeron-desktop:test")
                .unwrap();
        for (setting, expected) in [
            (None, false),
            (Some(""), false),
            (Some("0"), false),
            (Some("true"), false),
            (Some("1 "), false),
            (Some("1"), true),
        ] {
            let body = provider_run_admission_body(
                "zeron-desktop:test",
                "omp",
                &binding,
                &authorization,
                Some("policy-v1"),
                TEST_WORKSPACE,
                None,
                false,
                setting,
            );
            assert_eq!(
                body["meta"]["request_desktop_control"], expected,
                "unexpected admission request for installation setting {setting:?}"
            );
        }
    }

    #[test]
    fn zeron_binding_accepts_broker_identities_used_by_the_provider_picker() {
        for provider in ["claude", "claude-code", "codex"] {
            let binding = HostModelBinding::zeron_selected(
                provider,
                "provider/selected-model",
                "zeron-desktop:test",
            )
            .expect("broker identity should be an admitted Zeron lane");
            binding
                .validate(provider)
                .expect("binding remains self-consistent");
        }
    }

    #[tokio::test]
    async fn malformed_host_model_refuses_before_authorization_or_admission() {
        let company_os = binding("http://127.0.0.1:1".to_owned());
        let error = company_os
            .admit_provider_runtime_with_model("omp", Some("openai/gpt-5 secret"), TEST_WORKSPACE)
            .await
            .expect_err("whitespace-bearing model must fail locally");
        assert!(error.contains("model selection is invalid"));
    }

    #[tokio::test]
    async fn active_governed_model_reads_the_model_governance_route() {
        let (api_base, mut requests, server) = mock_company_os(vec![(
            200,
            serde_json::json!({ "active_model": "qwen/qwen3-coder", "adopted_by": "owner", "forced": false }),
        )])
        .await;

        let model = binding(api_base)
            .active_governed_model()
            .await
            .expect("adopted model resolves");

        assert_eq!(model.as_deref(), Some("qwen/qwen3-coder"));
        let request = requests.recv().await.unwrap();
        assert_eq!(request.method, "GET");
        assert!(request.path.ends_with("/models/active"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn verified_company_context_requires_matching_principal_and_company_identity() {
        let company_id = "00000000-0000-4000-8000-000000000001";
        let (api_base, mut requests, server) = mock_company_os(vec![
            (
                200,
                serde_json::json!({
                    "company_id": company_id,
                    "principal": "owner",
                    "role": "owner"
                }),
            ),
            (
                200,
                serde_json::json!({
                    "company": {
                        "id": company_id,
                        "display_name": "Gestion Velora Inc."
                    }
                }),
            ),
        ])
        .await;

        let (authorization, display_name) = binding(api_base)
            .verified_company_context()
            .await
            .expect("verified tenant context resolves");
        assert_eq!(authorization.company_id, company_id);
        assert_eq!(display_name, "Gestion Velora Inc.");
        assert!(
            requests
                .recv()
                .await
                .unwrap()
                .path
                .ends_with("/work-packages/principal-session")
        );
        assert!(
            requests
                .recv()
                .await
                .unwrap()
                .path
                .ends_with(&format!("/api/company/companies/{company_id}"))
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn principal_verification_waits_for_the_managed_local_api_to_start() {
        let reservation =
            std::net::TcpListener::bind("127.0.0.1:0").expect("reserve a local startup port");
        let address = reservation.local_addr().unwrap();
        drop(reservation);
        let company_id = "00000000-0000-4000-8000-000000000001";
        let server = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(75)).await;
            let listener = TcpListener::bind(address)
                .await
                .expect("start delayed Company OS listener");
            // A running Zeron app's preview discovery probes freshly bound
            // loopback ports with a bare `HEAD /`; answer those and keep
            // waiting for the desktop's principal-session request.
            let mut stream = loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0_u8; 4096];
                while !bytes.windows(4).any(|part| part == b"\r\n\r\n") {
                    let count = stream.read(&mut buffer).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..count]);
                }
                if String::from_utf8_lossy(&bytes).contains("/principal-session") {
                    break stream;
                }
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
            };
            let body = serde_json::to_vec(&serde_json::json!({
                "company_id": company_id,
                "principal": "owner",
                "role": "owner"
            }))
            .unwrap();
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            stream.write_all(&body).await.unwrap();
        });

        let authorization = binding(format!("http://{address}"))
            .verify()
            .await
            .expect("desktop startup should absorb the local API listen race");

        assert_eq!(authorization.company_id, company_id);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn company_without_adopted_model_resolves_to_no_override() {
        let (api_base, _requests, server) =
            mock_company_os(vec![(200, serde_json::json!({ "active_model": null }))]).await;

        let model = binding(api_base)
            .active_governed_model()
            .await
            .expect("an unadopted model is an ordinary state");

        assert_eq!(model, None);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn malformed_adopted_model_is_an_error_not_a_silent_fallback() {
        let (api_base, _requests, server) = mock_company_os(vec![(
            200,
            serde_json::json!({ "active_model": "bad model\nwith control" }),
        )])
        .await;

        let error = binding(api_base)
            .active_governed_model()
            .await
            .expect_err("a malformed adopted model must fail closed");

        assert!(error.contains("active model identifier is invalid"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn principal_rejection_prevents_policy_lookup_and_run_admission() {
        let (api_base, mut requests, server) =
            mock_company_os(vec![(403, serde_json::json!({ "error": "denied" }))]).await;

        let error = binding(api_base)
            .admit_provider_runtime_with_model("omp", Some("openai-codex/gpt-5.5"), TEST_WORKSPACE)
            .await
            .expect_err("authorization denial must fail closed");

        assert!(error.contains("rejected the principal authorization"));
        let request = requests.recv().await.unwrap();
        assert_eq!(request.method, "GET");
        assert!(request.path.ends_with("/work-packages/principal-session"));
        server.await.unwrap();
        assert!(
            requests.recv().await.is_none(),
            "no downstream request is allowed"
        );
    }

    #[tokio::test]
    async fn policy_denial_prevents_run_admission() {
        let (api_base, mut requests, server) = mock_company_os(vec![
            (
                200,
                serde_json::json!({
                    "company_id": "00000000-0000-4000-8000-000000000001",
                    "principal": "owner",
                    "role": "owner"
                }),
            ),
            (
                200,
                serde_json::json!({
                    "active_runtime_policy": {
                        "version": "deny-v1",
                        "policy": { "provider_runtimes": { "omp": { "decision": "deny" } } }
                    }
                }),
            ),
        ])
        .await;

        let error = binding(api_base)
            .admit_provider_runtime_with_model("omp", Some("openai-codex/gpt-5.5"), TEST_WORKSPACE)
            .await
            .expect_err("policy denial must fail before admission");

        assert!(error.contains("policy blocked provider omp"));
        let first = requests.recv().await.unwrap();
        let second = requests.recv().await.unwrap();
        assert!(first.path.ends_with("/work-packages/principal-session"));
        assert!(second.path.ends_with("/runtime-policy/active"));
        server.await.unwrap();
        assert!(
            requests.recv().await.is_none(),
            "denial must prevent POST /agent-runs"
        );
    }

    #[tokio::test]
    async fn run_admission_failure_surfaces_the_server_owned_reason() {
        let (api_base, _requests, server) = mock_company_os(vec![
            (
                200,
                serde_json::json!({
                    "company_id": "00000000-0000-4000-8000-000000000001",
                    "principal": "owner",
                    "role": "owner"
                }),
            ),
            (
                200,
                serde_json::json!({
                    "active_runtime_policy": {
                        "version": "allow-v1",
                        "policy": { "provider_runtimes": { "omp": { "decision": "allow" } } }
                    }
                }),
            ),
            (
                500,
                serde_json::json!({
                    "error": "effective_guardrail_contract_seal_failed",
                    "message": "required policy-contract schema is unavailable"
                }),
            ),
        ])
        .await;

        let error = binding(api_base)
            .admit_provider_runtime_with_model("omp", Some("openai-codex/gpt-5.5"), TEST_WORKSPACE)
            .await
            .expect_err("failed admission must retain the server-owned reason");

        assert!(error.contains("HTTP 500"), "{error}");
        assert!(
            error.contains("effective_guardrail_contract_seal_failed"),
            "{error}"
        );
        assert!(
            error.contains("policy-contract schema is unavailable"),
            "{error}"
        );
        server.await.unwrap();
    }

    /// A dropped admission connection used to surface as "Company OS run
    /// admission failed: error sending request for url (...)". The admission
    /// must instead wait for health and resend the identical body, so the
    /// server deduplicates on external_run_id and the run proceeds.
    #[tokio::test]
    async fn dropped_run_admission_is_resent_with_the_same_external_run_id() {
        let run_id = "00000000-0000-4000-8000-000000000002";
        let run_capability_grant = signed_run_grant(
            run_id,
            "omp",
            "openai-codex/gpt-5.5",
            TEST_WORKSPACE,
            Some("allow-v1"),
        );
        let (api_base, mut requests, server) = mock_company_os(vec![
            (
                200,
                serde_json::json!({
                    "company_id": "00000000-0000-4000-8000-000000000001",
                    "principal": "owner",
                    "role": "owner"
                }),
            ),
            (
                200,
                serde_json::json!({
                    "active_runtime_policy": {
                        "version": "allow-v1",
                        "policy": { "provider_runtimes": { "omp": { "decision": "allow" } } }
                    }
                }),
            ),
            (HANG_UP, Value::Null),
            (200, serde_json::json!({ "probe_ok": true })),
            (
                200,
                serde_json::json!({
                    "run": { "id": run_id },
                    "run_capability_grant": run_capability_grant,
                }),
            ),
        ])
        .await;

        let grant = binding(api_base)
            .admit_provider_runtime_with_model("omp", Some("openai-codex/gpt-5.5"), TEST_WORKSPACE)
            .await
            .expect("a dropped admission must be retried, not surfaced");
        server.await.unwrap();

        assert_eq!(grant.run_id, run_id);
        let captured: Vec<_> = std::iter::from_fn(|| requests.try_recv().ok()).collect();
        let paths: Vec<_> = captured
            .iter()
            .map(|request| request.path.as_str())
            .collect();
        assert!(paths[2].ends_with("/agent-runs"), "{paths:?}");
        assert_eq!(paths[3], "/api/company/health", "{paths:?}");
        assert!(paths[4].ends_with("/agent-runs"), "{paths:?}");
        assert_eq!(
            captured[2].body["external_run_id"], captured[4].body["external_run_id"],
            "a retry must reuse the external_run_id the server deduplicates on"
        );
        assert!(captured[2].body["external_run_id"].is_string());
    }

    #[tokio::test]
    async fn admitted_model_flows_into_distinct_turn_and_terminal_receipts() {
        let run_id = "00000000-0000-4000-8000-000000000002";
        let run_capability_grant = signed_run_grant(
            run_id,
            "omp",
            "openai-codex/gpt-5.5",
            TEST_WORKSPACE,
            Some("allow-v1"),
        );
        let (api_base, mut requests, server) = mock_company_os(vec![
            (
                200,
                serde_json::json!({
                    "company_id": "00000000-0000-4000-8000-000000000001",
                    "principal": "owner",
                    "role": "owner"
                }),
            ),
            (
                200,
                serde_json::json!({
                    "active_runtime_policy": {
                        "version": "allow-v1",
                        "policy": { "provider_runtimes": { "omp": { "decision": "allow" } } }
                    }
                }),
            ),
            (
                201,
                serde_json::json!({
                    "run": { "id": run_id },
                    "run_capability_grant": run_capability_grant,
                }),
            ),
            (201, serde_json::json!({ "event": { "run_id": run_id } })),
            (200, serde_json::json!({ "run": { "id": run_id } })),
            (200, serde_json::json!({ "run": { "id": run_id } })),
        ])
        .await;
        let company_os = binding(api_base);

        let grant = company_os
            .admit_provider_runtime_with_model("omp", Some("openai-codex/gpt-5.5"), TEST_WORKSPACE)
            .await
            .expect("allowed run is admitted");
        company_os
            .record_runtime_turn(&grant, Some("ACP turn completed"))
            .await
            .expect("turn receipt succeeds");
        company_os
            .settle_runtime_run(&grant, "success", Some("desktop ACP session ended"))
            .await
            .expect("terminal settlement succeeds");

        let mut captured = Vec::new();
        for _ in 0..6 {
            captured.push(
                tokio::time::timeout(Duration::from_secs(1), requests.recv())
                    .await
                    .expect("all receipt requests should arrive")
                    .expect("mock request stream should remain open"),
            );
        }
        server.await.unwrap();
        assert_eq!(captured.len(), 6);
        let admission = &captured[2];
        assert_eq!(admission.method, "POST");
        assert!(admission.path.ends_with("/agent-runs"));
        assert_eq!(admission.body["meta"]["model"], "openai-codex/gpt-5.5");
        assert_eq!(admission.body["meta"]["policy_version"], "allow-v1");

        let turn_event = &captured[3];
        assert_eq!(turn_event.method, "POST");
        assert!(
            turn_event
                .path
                .ends_with(&format!("/agent-runs/{run_id}/execution-events"))
        );
        assert_eq!(turn_event.body["event_type"], "runtime_turn_completed");
        assert_eq!(turn_event.body["phase"], "completed");
        assert_eq!(turn_event.body["lane"], "zeron_desktop");
        assert_eq!(turn_event.body["backend"], "company_os_provider_broker");
        assert_eq!(turn_event.body["model"], "openai-codex/gpt-5.5");
        assert_eq!(
            turn_event.body["payload"]["schema"],
            "hsm.company_os.turn_receipt.v1"
        );
        assert_eq!(
            turn_event.body["payload"]["receipt_kind"],
            "turn_nonterminal"
        );
        assert_eq!(turn_event.body["payload"]["summary"], "ACP turn completed");
        assert_eq!(turn_event.body["payload"]["turn_sequence"], 0);
        assert_eq!(turn_event.body["payload"]["outcome"], "completed");
        assert_eq!(
            turn_event.body["payload"]["idempotency_key"],
            format!("zeron-desktop-turn:{run_id}:0")
        );
        assert_eq!(
            turn_event.body["payload"]["receipt"]["host_model_binding"],
            admission.body["meta"]["host_model_binding"]
        );

        let turn = &captured[4];
        assert_eq!(turn.method, "PATCH");
        assert_eq!(turn.body["status"], "running");
        assert_eq!(turn.body["finished_at"], false);
        assert_eq!(turn.body["meta"]["receipt"], "turn_nonterminal");

        let terminal = &captured[5];
        assert_eq!(terminal.method, "PATCH");
        assert_eq!(terminal.body["status"], "success");
        assert_eq!(terminal.body["finished_at"], true);
        assert_eq!(terminal.body["meta"]["settlement"], "host_verified");
    }

    #[tokio::test]
    async fn failed_and_cancelled_turns_append_events_without_projection_patches() {
        let run_id = "00000000-0000-4000-8000-000000000002";
        let (api_base, mut requests, server) = mock_company_os(vec![
            (201, serde_json::json!({ "event": { "run_id": run_id } })),
            (201, serde_json::json!({ "event": { "run_id": run_id } })),
        ])
        .await;
        let company_os = binding(api_base);
        let grant = CompanyOsRuntimeGrant {
            company_id: company_os.company_id.clone(),
            principal: "owner".into(),
            scopes: TASK_SCOPE.into(),
            provider: "omp".into(),
            host_model_binding: HostModelBinding::zeron_selected(
                "omp",
                "openai-codex/gpt-5.5",
                "zeron-desktop:test",
            )
            .unwrap(),
            run_id: run_id.into(),
            policy_version: Some("allow-v1".into()),
            signed_payload: "signed-payload".into(),
            signature: "signed-signature".into(),
            mcp_tools: vec!["company_os_health".into()],
            workspace_roots: vec!["/workspace".into()],
            command_prefixes: vec!["git status".into()],
            egress_domains: vec!["localhost".into()],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };

        company_os
            .record_runtime_turn_outcome(
                &grant,
                4,
                "failed",
                Some("mcp_tool_count=0"),
                Some("provider unavailable"),
            )
            .await
            .expect("failed turn event");
        company_os
            .record_runtime_turn_outcome(&grant, 5, "cancelled", Some("mcp_tool_count=0"), None)
            .await
            .expect("cancelled turn event");

        let failed = requests.recv().await.expect("failed event request");
        let cancelled = requests.recv().await.expect("cancelled event request");
        server.await.unwrap();
        assert_eq!(failed.method, "POST");
        assert_eq!(failed.body["event_type"], "runtime_turn_failed");
        assert_eq!(failed.body["phase"], "failed");
        assert_eq!(failed.body["error_code"], "desktop_turn_failed");
        assert_eq!(failed.body["payload"]["error"], "provider unavailable");
        assert_eq!(
            failed.body["payload"]["idempotency_key"],
            format!("zeron-desktop-turn:{run_id}:4")
        );
        assert_eq!(cancelled.method, "POST");
        assert_eq!(cancelled.body["event_type"], "runtime_turn_cancelled");
        assert_eq!(cancelled.body["phase"], "cancelled");
        assert_eq!(cancelled.body["error_code"], "desktop_turn_cancelled");
        assert_eq!(
            cancelled.body["payload"]["idempotency_key"],
            format!("zeron-desktop-turn:{run_id}:5")
        );
        assert!(
            requests.try_recv().is_err(),
            "no PATCH projection is expected"
        );
    }

    #[tokio::test]
    async fn terminal_settlement_rejection_is_reported_as_an_error() {
        let run_id = "00000000-0000-4000-8000-000000000002";
        let (api_base, mut requests, server) = mock_company_os(vec![(
            500,
            serde_json::json!({ "error": "ledger unavailable" }),
        )])
        .await;
        let company_os = binding(api_base);
        let grant = CompanyOsRuntimeGrant {
            company_id: company_os.company_id.clone(),
            principal: "owner".into(),
            scopes: TASK_SCOPE.into(),
            provider: "omp".into(),
            host_model_binding: HostModelBinding::zeron_selected(
                "omp",
                "openai-codex/gpt-5.5",
                "zeron-desktop:test",
            )
            .unwrap(),
            run_id: run_id.into(),
            policy_version: Some("allow-v1".into()),
            signed_payload: "signed-payload".into(),
            signature: "signed-signature".into(),
            mcp_tools: vec!["company_os_health".into()],
            workspace_roots: vec!["/workspace".into()],
            command_prefixes: vec!["git status".into()],
            egress_domains: vec!["localhost".into()],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };

        let error = company_os
            .settle_runtime_run(&grant, "success", Some("desktop ACP session ended"))
            .await
            .expect_err("a rejected settlement must not look successful");

        assert!(error.contains("settlement returned HTTP 500"));
        let request = requests.recv().await.unwrap();
        assert_eq!(request.method, "PATCH");
        assert_eq!(request.body["status"], "success");
        assert_eq!(request.body["expected_status"], "running");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn native_action_approval_and_settlement_keep_one_exact_binding() {
        let run_id = "00000000-0000-4000-8000-000000000002";
        let action_id = Uuid::parse_str("00000000-0000-4000-8000-000000000004").unwrap();
        let binding_digest = format!("sha256:{}", "a".repeat(64));
        let (api_base, mut requests, server) = mock_company_os(vec![
            (
                202,
                serde_json::json!({
                    "action_id": action_id,
                    "decision": "require_approval",
                    "binding_digest": binding_digest,
                    "reason": "approval required"
                }),
            ),
            (
                200,
                serde_json::json!({
                    "action_id": action_id,
                    "decision": "allow",
                    "binding_digest": binding_digest,
                    "reason": "approved"
                }),
            ),
            (200, serde_json::json!({ "settled": true })),
        ])
        .await;
        let company_os = binding(api_base);
        let grant = CompanyOsRuntimeGrant {
            company_id: company_os.company_id.clone(),
            principal: "owner".into(),
            scopes: TASK_SCOPE.into(),
            provider: "omp".into(),
            host_model_binding: HostModelBinding::zeron_selected(
                "omp",
                "openai-codex/gpt-5.5",
                "zeron-desktop:test",
            )
            .unwrap(),
            run_id: run_id.into(),
            policy_version: Some("allow-v1".into()),
            signed_payload: "signed-payload".into(),
            signature: "signed-signature".into(),
            mcp_tools: vec!["company_os_health".into()],
            workspace_roots: vec!["/workspace".into()],
            command_prefixes: vec!["git status".into()],
            egress_domains: vec!["localhost".into()],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        let mut intent = NativeActionIntent {
            schema: "hsm.company_os.run_capability_action.v1",
            action_id,
            grant_payload: String::new(),
            grant_signature: String::new(),
            kind: "file_write".into(),
            tool_name: "edit_file".into(),
            targets: vec!["/workspace/src/lib.rs".into()],
            command: None,
            egress_domain: None,
            risk_score: 0.55,
            approval: None,
        };

        let pending = company_os
            .authorize_runtime_action(&grant, intent.clone())
            .await
            .expect("authorization request succeeds");
        assert_eq!(pending.decision, "require_approval");
        intent.approval = Some(NativeActionApproval {
            binding_digest: pending.binding_digest.clone(),
            decision: "allow_once".into(),
            option_id: Some("once".into()),
        });
        let allowed = company_os
            .authorize_runtime_action(&grant, intent)
            .await
            .expect("exact approval succeeds");
        assert_eq!(allowed.binding_digest, pending.binding_digest);
        company_os
            .settle_runtime_action(&grant, action_id, &allowed.binding_digest, "success", None)
            .await
            .expect("exact action settles");

        let first = requests.recv().await.unwrap();
        let second = requests.recv().await.unwrap();
        let third = requests.recv().await.unwrap();
        assert!(first.path.ends_with("/capability-actions/authorize"));
        assert_eq!(first.body["grant_payload"], "signed-payload");
        assert_eq!(second.body["approval"]["binding_digest"], binding_digest);
        assert!(
            third
                .path
                .ends_with(&format!("/capability-actions/{action_id}/settle"))
        );
        assert_eq!(third.body["binding_digest"], binding_digest);
        server.await.unwrap();
    }
}
