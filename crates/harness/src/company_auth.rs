//! Host-side Company OS authorization for the governed ACP adapter.
//!
//! The desktop may hold a transport bearer and a company-principal token long
//! enough to ask Company OS to validate them. Those secrets never cross the
//! ACP boundary. A successful validation is reduced to the company id,
//! principal name, and the narrow task scope that the ACP runtime understands.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

const DEFAULT_API_BASE: &str = "http://127.0.0.1:3847";
const TASK_SCOPE: &str = "company_os:tasks";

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanyOsRuntimeGrant {
    pub company_id: String,
    pub principal: String,
    pub scopes: String,
    pub provider: String,
    pub run_id: String,
    pub policy_version: Option<String>,
}

/// The local material used to perform the one host-side validation request.
/// This type is deliberately not serializable and is never passed to ACP.
#[derive(Debug, Clone)]
pub struct CompanyOsBinding {
    pub api_base: String,
    pub company_id: String,
    pub principal_token: String,
    pub api_bearer_token: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct PrincipalSession {
    company_id: String,
    principal: String,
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
    model: Option<&str>,
    authorization: &VerifiedCompanyAuthorization,
    policy_version: Option<&str>,
) -> Value {
    serde_json::json!({
        "external_run_id": external_run_id,
        "external_system": "zeron-desktop",
        "summary": format!("Governed {provider} desktop run"),
        "meta": {
            "execution_mode": "worker",
            "execution_backend": "company_os_provider_broker",
            "runtime_surface": "zeron_desktop",
            "provider": provider,
            "model": model,
            "principal": authorization.principal,
            "scope": authorization.scopes,
            "policy_version": policy_version,
        }
    })
}

impl CompanyOsBinding {
    /// Resolve the explicit environment first, then the repository's protected
    /// local binding and the standard private Company OS bearer file. Missing
    /// material is an ordinary unauthenticated state; the caller can still
    /// launch the deny-all ACP adapter and render its authorization panel.
    pub fn from_environment() -> Result<Self, String> {
        let binding_file = binding_file();
        let file_values = binding_file
            .as_deref()
            .map(read_protected_binding)
            .transpose()?;
        let company_id = env_value("HSM_COMPANY_ID")
            .or_else(|| {
                file_values
                    .as_ref()
                    .and_then(|v| v.get("HSM_COMPANY_ID").cloned())
            })
            .ok_or_else(|| "HSM_COMPANY_ID is not configured".to_owned())?;
        uuid::Uuid::parse_str(&company_id)
            .map_err(|_| "HSM_COMPANY_ID must be a UUID".to_owned())?;
        let principal_token = env_value("HSM_COMPANY_PRINCIPAL_TOKEN")
            .or_else(|| env_value("HSM_PRINCIPAL_TOKEN"))
            .or_else(|| {
                file_values
                    .as_ref()
                    .and_then(|v| v.get("HSM_PRINCIPAL_TOKEN").cloned())
            })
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
        })
    }

    /// Validate the principal through Company OS' canonical, company-bound
    /// session route. Only the response-derived identity and task scope leave
    /// this host.
    pub async fn verify(&self) -> Result<VerifiedCompanyAuthorization, String> {
        let url = format!(
            "{}/api/company/companies/{}/work-packages/principal-session",
            self.api_base, self.company_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS authorization client unavailable: {error}"))?;
        let response = client
            .get(url)
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .send()
            .await
            .map_err(|error| format!("Company OS authorization check failed: {error}"))?;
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
        Ok(VerifiedCompanyAuthorization {
            company_id: session.company_id,
            principal: session.principal,
            scopes: TASK_SCOPE.to_owned(),
            role: session.role.unwrap_or_default(),
        })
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
            .map_err(|error| format!("Company OS runtime policy check failed: {error}"))?;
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
            .map_err(|error| format!("Company OS active model check failed: {error}"))?;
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
        self.admit_provider_runtime_with_model(provider, None).await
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
    ) -> Result<CompanyOsRuntimeGrant, String> {
        let provider = provider.trim().to_ascii_lowercase();
        if !matches!(provider.as_str(), "claude-code" | "codex" | "pi" | "omp") {
            return Err(format!(
                "Company OS broker does not support provider {provider}"
            ));
        }
        let model = model
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_owned);
        if model
            .as_deref()
            .is_some_and(|model| model.len() > 256 || model.chars().any(char::is_control))
        {
            return Err("Company OS provider model selection is invalid".to_owned());
        }
        let authorization = self.verify().await?;
        let (policy_version, policy) = match self.active_runtime_policy().await? {
            Some((version, policy)) => (version, Some(policy)),
            None => (None, None),
        };
        if let Some(policy) = policy.as_ref() {
            evaluate_provider_runtime_policy(policy, &provider, &authorization.role)?;
        }
        let external_run_id = format!("zeron-desktop:{}", Uuid::new_v4());
        let url = format!(
            "{}/api/company/companies/{}/agent-runs",
            self.api_base, self.company_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS run client unavailable: {error}"))?;
        let response = client
            .post(url)
            .bearer_auth(&self.api_bearer_token)
            .header("x-hsm-principal-token", &self.principal_token)
            .header("x-hsm-principal-company-id", &self.company_id)
            .json(&provider_run_admission_body(
                &external_run_id,
                &provider,
                model.as_deref(),
                &authorization,
                policy_version.as_deref(),
            ))
            .send()
            .await
            .map_err(|error| format!("Company OS run admission failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "Company OS run admission returned HTTP {}",
                response.status().as_u16()
            ));
        }
        let body = response.json::<Value>().await.map_err(|error| {
            format!("Company OS returned invalid run admission metadata: {error}")
        })?;
        let run_id = body
            .pointer("/run/id")
            .and_then(Value::as_str)
            .filter(|id| Uuid::parse_str(id).is_ok())
            .ok_or_else(|| "Company OS did not return a server-owned run id".to_owned())?;
        Ok(CompanyOsRuntimeGrant {
            company_id: authorization.company_id,
            principal: authorization.principal,
            scopes: authorization.scopes,
            provider,
            run_id: run_id.to_owned(),
            policy_version,
        })
    }

    /// Record a completed ACP turn while the persistent desktop session stays
    /// alive. This is deliberately nonterminal: `finished_at` remains unset
    /// until the child session actually terminates.
    pub async fn record_runtime_turn(
        &self,
        grant: &CompanyOsRuntimeGrant,
        summary: Option<&str>,
    ) -> Result<(), String> {
        if grant.company_id != self.company_id || grant.provider.trim().is_empty() {
            return Err("invalid Company OS runtime turn receipt".to_owned());
        }
        let url = format!(
            "{}/api/company/companies/{}/agent-runs/{}",
            self.api_base, self.company_id, grant.run_id
        );
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|error| format!("Company OS turn receipt client unavailable: {error}"))?;
        let response = client
            .patch(url)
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
                    "run_id": grant.run_id,
                    "receipt": "turn_nonterminal",
                }
            }))
            .send()
            .await
            .map_err(|error| format!("Company OS runtime turn receipt failed: {error}"))?;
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
                    "run_id": grant.run_id,
                    "settlement": "host_verified",
                }
            }))
            .send()
            .await
            .map_err(|error| format!("Company OS runtime settlement failed: {error}"))?;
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

fn binding_file() -> Option<PathBuf> {
    if let Some(path) =
        env_value("HSM_COMPANY_OS_BINDING_FILE").or_else(|| env_value("HSM_BR_BV_BINDING_FILE"))
    {
        return Some(PathBuf::from(path));
    }
    if let Some(root) = env_value("HSMII_HOME") {
        let path = PathBuf::from(root).join(".env.br-bv.local");
        if path.exists() {
            return Some(path);
        }
    }
    // Development builds live at repo/external/company-os-desktop; use the
    // compile-time repository root as a convenience without making the app
    // depend on the caller's working directory.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(4)
        .map(|root| root.join(".env.br-bv.local"))
        .filter(|path| path.exists())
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

    #[derive(Debug)]
    struct CapturedRequest {
        method: String,
        path: String,
        body: Value,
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
                    .send(CapturedRequest { method, path, body })
                    .await
                    .unwrap();

                let response = serde_json::to_vec(&response_body).unwrap();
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
        });
        (format!("http://{address}"), request_rx, task)
    }

    fn binding(api_base: String) -> CompanyOsBinding {
        CompanyOsBinding {
            api_base,
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal_token: "principal-secret".into(),
            api_bearer_token: "api-secret".into(),
        }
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
            Some("openai-codex/gpt-5.5"),
            &authorization,
            Some("policy-v1"),
        );

        assert_eq!(body["meta"]["execution_mode"], "worker");
        assert_eq!(
            body["meta"]["execution_backend"],
            "company_os_provider_broker"
        );
        assert_eq!(body["meta"]["runtime_surface"], "zeron_desktop");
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
            .admit_provider_runtime_with_model("omp", Some("openai-codex/gpt-5.5"))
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
            .admit_provider_runtime_with_model("omp", Some("openai-codex/gpt-5.5"))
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
    async fn admitted_model_flows_into_distinct_turn_and_terminal_receipts() {
        let run_id = "00000000-0000-4000-8000-000000000002";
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
            (201, serde_json::json!({ "run": { "id": run_id } })),
            (200, serde_json::json!({ "run": { "id": run_id } })),
            (200, serde_json::json!({ "run": { "id": run_id } })),
        ])
        .await;
        let company_os = binding(api_base);

        let grant = company_os
            .admit_provider_runtime_with_model("omp", Some("openai-codex/gpt-5.5"))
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
        while let Some(request) = requests.recv().await {
            captured.push(request);
        }
        server.await.unwrap();
        assert_eq!(captured.len(), 5);
        let admission = &captured[2];
        assert_eq!(admission.method, "POST");
        assert!(admission.path.ends_with("/agent-runs"));
        assert_eq!(admission.body["meta"]["model"], "openai-codex/gpt-5.5");
        assert_eq!(admission.body["meta"]["policy_version"], "allow-v1");

        let turn = &captured[3];
        assert_eq!(turn.method, "PATCH");
        assert_eq!(turn.body["status"], "running");
        assert_eq!(turn.body["finished_at"], false);
        assert_eq!(turn.body["meta"]["receipt"], "turn_nonterminal");

        let terminal = &captured[4];
        assert_eq!(terminal.method, "PATCH");
        assert_eq!(terminal.body["status"], "success");
        assert_eq!(terminal.body["finished_at"], true);
        assert_eq!(terminal.body["meta"]["settlement"], "host_verified");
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
            run_id: run_id.into(),
            policy_version: Some("allow-v1".into()),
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
}
