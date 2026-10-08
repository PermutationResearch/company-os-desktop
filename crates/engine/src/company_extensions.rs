//! Authenticated Company OS extension-registry adapter.

use async_trait::async_trait;
use company_os_viewport::{
    EXTENSION_ADMISSION_SCHEMA, EXTENSION_BROKER_SCHEMA, EXTENSION_DEBUG_SCHEMA,
    EXTENSION_DEV_LINK_SCHEMA, EXTENSION_DOCTOR_SCHEMA, EXTENSION_INSPECTION_SCHEMA,
    EXTENSION_MCP_SCHEMA, EXTENSION_RUNTIME_SCHEMA, EXTENSION_STORE_SCHEMA,
    ExtensionCatalogProjection, ExtensionEndpointProjection, ProjectionError,
    decode_extension_catalog_response, decode_extension_endpoint_response,
};
use serde::{Deserialize, Serialize};
use zeron_harness::company_auth::CompanyOsBinding;
use zeron_rpc::{RpcError, RpcReply, RpcService, methods};

const PRINCIPAL_TOKEN_HEADER: &str = "x-hsm-principal-token";

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransitionCompanyExtensionParams {
    extension_id: String,
    version: String,
    action: ExtensionLifecycleAction,
    expected_generation_epoch: i64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AdmitCompanyExtensionParams {
    manifest: serde_json::Value,
    artifact_id: String,
    artifact_digest: String,
    artifact_size_bytes: u64,
    artifact_media_type: String,
    mode: String,
    #[serde(default)]
    expected_current_version: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExtensionVersionParams {
    extension_id: String,
    version: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExtensionMcpListParams {
    extension_id: String,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeclareExtensionMcpParams {
    extension_id: String,
    version: String,
    name: String,
    transport: String,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env_refs: Vec<String>,
    #[serde(default)]
    requested_capabilities: Vec<String>,
    #[serde(default)]
    expected_generation_epoch: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeclareExtensionContributionParams {
    extension_id: String,
    version: String,
    kind: String,
    contract_schema: String,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    expected_generation_epoch: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkExtensionDevParams {
    extension_id: String,
    version: String,
    source_path: String,
    source_digest: String,
    #[serde(default)]
    hot_reload: bool,
    #[serde(default)]
    expected_generation_epoch: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportExtensionCrashParams {
    extension_id: String,
    version: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    expected_generation_epoch: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SetCompanyExtensionSafeModeParams {
    enabled: bool,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum ExtensionLifecycleAction {
    Review,
    Enable,
    Quarantine,
    Disable,
    Remove,
}

#[derive(Clone)]
pub struct CompanyExtensionsConfig {
    pub api_base: String,
    pub company_id: String,
    pub api_bearer_token: Option<String>,
    pub principal_token: Option<String>,
}

impl CompanyExtensionsConfig {
    fn from_env() -> Result<Self, String> {
        // Finder-launched Company OS has no shell environment. Resolve the
        // same protected local binding used by the ACP host, while keeping
        // bearer/principal material inside this credential-owning adapter.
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
            .or_else(|| binding.as_ref().map(|value| value.principal_token.clone()))
            .ok_or_else(|| {
                "HSM_COMPANY_PRINCIPAL_TOKEN (or HSM_PRINCIPAL_TOKEN) is required".to_owned()
            })?;
        Ok(Self {
            api_base,
            company_id,
            api_bearer_token: env_value("HSM_COMPANY_API_BEARER_TOKEN")
                .or_else(|| env_value("HSM_COMPANY_API_BEARER"))
                .or_else(|| binding.as_ref().map(|value| value.api_bearer_token.clone())),
            principal_token: Some(principal_token),
        })
    }
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[derive(Clone)]
struct CompanyExtensionsClient {
    config: CompanyExtensionsConfig,
    http: reqwest::Client,
}

impl CompanyExtensionsClient {
    fn new(config: CompanyExtensionsConfig) -> Self {
        // Credentials ride every request; never carry them to a redirect.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .expect("Company OS extensions HTTP client");
        Self { config, http }
    }

    fn authenticated(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(token) = &self.config.api_bearer_token {
            request = request.bearer_auth(token);
        }
        if let Some(token) = &self.config.principal_token {
            request = request.header(PRINCIPAL_TOKEN_HEADER, token);
        }
        request
    }

    async fn endpoint_projection(
        &self,
        request: reqwest::RequestBuilder,
        expected_schema: &str,
    ) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        let response = self
            .authenticated(request)
            .send()
            .await
            .map_err(|error| CompanyExtensionsError::Transport(error.to_string()))?;
        if !response.status().is_success() {
            return Err(CompanyExtensionsError::HttpStatus(
                response.status().as_u16(),
            ));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|error| CompanyExtensionsError::Transport(error.to_string()))?;
        decode_extension_endpoint_response(&bytes, &self.config.company_id, expected_schema)
            .map_err(CompanyExtensionsError::Projection)
    }

    async fn list(&self) -> Result<ExtensionCatalogProjection, CompanyExtensionsError> {
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id
        );
        let mut request = self.http.get(endpoint);
        if let Some(token) = &self.config.api_bearer_token {
            request = request.bearer_auth(token);
        }
        if let Some(token) = &self.config.principal_token {
            request = request.header(PRINCIPAL_TOKEN_HEADER, token);
        }
        let response = request
            .send()
            .await
            .map_err(|error| CompanyExtensionsError::Transport(error.to_string()))?;
        if !response.status().is_success() {
            return Err(CompanyExtensionsError::HttpStatus(
                response.status().as_u16(),
            ));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|error| CompanyExtensionsError::Transport(error.to_string()))?;
        decode_extension_catalog_response(&bytes, &self.config.company_id)
            .map_err(CompanyExtensionsError::Projection)
    }

    async fn transition(
        &self,
        params: &TransitionCompanyExtensionParams,
    ) -> Result<ExtensionCatalogProjection, CompanyExtensionsError> {
        let extension_id = params.extension_id.trim();
        if extension_id.is_empty()
            || extension_id
                .chars()
                .any(|character| matches!(character, '/' | '?' | '#'))
            || params.version.trim().is_empty()
        {
            return Err(CompanyExtensionsError::InvalidRequest(
                "extensionId and version must identify one registry entry".into(),
            ));
        }
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/{}/lifecycle",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id,
            extension_id,
        );
        let mut request = self.http.post(endpoint).json(params);
        if let Some(token) = &self.config.api_bearer_token {
            request = request.bearer_auth(token);
        }
        if let Some(token) = &self.config.principal_token {
            request = request.header(PRINCIPAL_TOKEN_HEADER, token);
        }
        let response = request
            .send()
            .await
            .map_err(|error| CompanyExtensionsError::Transport(error.to_string()))?;
        if !response.status().is_success() {
            return Err(CompanyExtensionsError::HttpStatus(
                response.status().as_u16(),
            ));
        }
        self.list().await
    }

    async fn admit(
        &self,
        params: &AdmitCompanyExtensionParams,
    ) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        if !params.manifest.is_object()
            || params.artifact_id.trim().is_empty()
            || !params.artifact_digest.starts_with("sha256:")
            || params.artifact_size_bytes == 0
            || params.artifact_media_type.trim().is_empty()
            || params.mode.trim().is_empty()
        {
            return Err(CompanyExtensionsError::InvalidRequest(
                "signed manifest and complete artifact identity are required".into(),
            ));
        }
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/admissions",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id
        );
        self.endpoint_projection(
            self.http.post(endpoint).json(params),
            EXTENSION_ADMISSION_SCHEMA,
        )
        .await
    }

    async fn inspect(
        &self,
        params: &ExtensionVersionParams,
    ) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        validate_extension_version(params)?;
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/{}/inspection",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id,
            params.extension_id.trim()
        );
        self.endpoint_projection(
            self.http
                .get(endpoint)
                .query(&[("version", params.version.trim())]),
            EXTENSION_INSPECTION_SCHEMA,
        )
        .await
    }

    async fn store(&self) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/store",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id
        );
        self.endpoint_projection(self.http.get(endpoint), EXTENSION_STORE_SCHEMA)
            .await
    }

    async fn doctor(&self) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/doctor",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id
        );
        self.endpoint_projection(self.http.get(endpoint), EXTENSION_DOCTOR_SCHEMA)
            .await
    }

    async fn debug(
        &self,
        params: &ExtensionVersionParams,
    ) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        validate_extension_version(params)?;
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/{}/debug",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id,
            params.extension_id.trim()
        );
        self.endpoint_projection(
            self.http
                .get(endpoint)
                .query(&[("version", params.version.trim())]),
            EXTENSION_DEBUG_SCHEMA,
        )
        .await
    }

    async fn set_safe_mode(
        &self,
        params: &SetCompanyExtensionSafeModeParams,
    ) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/runtime/safe-mode",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id
        );
        self.endpoint_projection(
            self.http.post(endpoint).json(params),
            EXTENSION_RUNTIME_SCHEMA,
        )
        .await
    }

    async fn list_mcp(
        &self,
        params: &ExtensionMcpListParams,
    ) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        validate_extension_id(&params.extension_id)?;
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/{}/mcp-declarations",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id,
            params.extension_id.trim()
        );
        let mut request = self.http.get(endpoint);
        if let Some(version) = params
            .version
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            request = request.query(&[("version", version.trim())]);
        }
        self.endpoint_projection(request, EXTENSION_MCP_SCHEMA)
            .await
    }

    async fn declare_mcp(
        &self,
        params: &DeclareExtensionMcpParams,
    ) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        validate_extension_version(&ExtensionVersionParams {
            extension_id: params.extension_id.clone(),
            version: params.version.clone(),
        })?;
        if params.name.trim().is_empty()
            || !matches!(params.transport.as_str(), "stdio" | "streamable_http")
        {
            return Err(CompanyExtensionsError::InvalidRequest(
                "MCP name and supported transport are required".into(),
            ));
        }
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/{}/mcp-declarations",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id,
            params.extension_id.trim()
        );
        self.endpoint_projection(self.http.post(endpoint).json(params), EXTENSION_MCP_SCHEMA)
            .await
    }

    async fn declare_contribution(
        &self,
        params: &DeclareExtensionContributionParams,
    ) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        validate_extension_version(&ExtensionVersionParams {
            extension_id: params.extension_id.clone(),
            version: params.version.clone(),
        })?;
        if !matches!(params.kind.as_str(), "wasi_hostcall" | "gpui_surface")
            || params.contract_schema.trim().is_empty()
        {
            return Err(CompanyExtensionsError::InvalidRequest(
                "broker contribution kind and contract schema are required".into(),
            ));
        }
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/{}/contributions",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id,
            params.extension_id.trim()
        );
        self.endpoint_projection(
            self.http.post(endpoint).json(params),
            EXTENSION_BROKER_SCHEMA,
        )
        .await
    }

    async fn link_dev(
        &self,
        params: &LinkExtensionDevParams,
    ) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        validate_extension_version(&ExtensionVersionParams {
            extension_id: params.extension_id.clone(),
            version: params.version.clone(),
        })?;
        if params.source_path.trim().is_empty() || !params.source_digest.starts_with("sha256:") {
            return Err(CompanyExtensionsError::InvalidRequest(
                "development links require an absolute source path and SHA-256 digest".into(),
            ));
        }
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/{}/dev-links",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id,
            params.extension_id.trim()
        );
        self.endpoint_projection(
            self.http.post(endpoint).json(params),
            EXTENSION_DEV_LINK_SCHEMA,
        )
        .await
    }

    async fn report_crash(
        &self,
        params: &ReportExtensionCrashParams,
    ) -> Result<ExtensionEndpointProjection, CompanyExtensionsError> {
        validate_extension_version(&ExtensionVersionParams {
            extension_id: params.extension_id.clone(),
            version: params.version.clone(),
        })?;
        let endpoint = format!(
            "{}/api/company/companies/{}/extensions/{}/health/crash",
            self.config.api_base.trim_end_matches('/'),
            self.config.company_id,
            params.extension_id.trim()
        );
        self.endpoint_projection(
            self.http.post(endpoint).json(params),
            company_os_viewport::EXTENSION_RUNTIME_SCHEMA,
        )
        .await
    }
}

fn validate_extension_version(
    params: &ExtensionVersionParams,
) -> Result<(), CompanyExtensionsError> {
    validate_extension_id(&params.extension_id)?;
    if params.version.trim().is_empty() {
        return Err(CompanyExtensionsError::InvalidRequest(
            "extensionId and version must identify one extension version".into(),
        ));
    }
    Ok(())
}

fn validate_extension_id(extension_id: &str) -> Result<(), CompanyExtensionsError> {
    if extension_id.trim().is_empty()
        || extension_id
            .chars()
            .any(|character| matches!(character, '/' | '?' | '#'))
    {
        return Err(CompanyExtensionsError::InvalidRequest(
            "extensionId must identify one registry entry".into(),
        ));
    }
    Ok(())
}

#[derive(Debug)]
enum CompanyExtensionsError {
    InvalidRequest(String),
    Transport(String),
    HttpStatus(u16),
    Projection(ProjectionError),
}

impl std::fmt::Display for CompanyExtensionsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRequest(error) => write!(formatter, "Invalid extension command: {error}"),
            Self::Transport(error) => write!(formatter, "Company OS request failed: {error}"),
            Self::HttpStatus(status) => {
                write!(
                    formatter,
                    "Company OS extension registry returned HTTP {status}"
                )
            }
            Self::Projection(error) => write!(formatter, "Company OS response rejected: {error}"),
        }
    }
}

/// Narrow RPC module for the extension catalog and governed lifecycle command.
/// It owns the only adapter that sees Company OS credentials and returns only
/// the safe viewport projection.
pub struct CompanyExtensionsRpc {
    client: Result<CompanyExtensionsClient, String>,
    /// The live binding's host must prove its identity before each request
    /// carries credentials (`zeron_harness::company_auth::ensure_host_identity`).
    verify_host: bool,
}

impl CompanyExtensionsRpc {
    pub fn new(config: CompanyExtensionsConfig) -> Self {
        Self {
            client: Ok(CompanyExtensionsClient::new(config)),
            verify_host: false,
        }
    }

    pub fn from_env() -> Self {
        Self {
            client: CompanyExtensionsConfig::from_env().map(CompanyExtensionsClient::new),
            verify_host: true,
        }
    }

    pub fn handles(method: &str) -> bool {
        matches!(
            method,
            methods::LIST_COMPANY_EXTENSIONS
                | methods::TRANSITION_COMPANY_EXTENSION
                | methods::ADMIT_COMPANY_EXTENSION
                | methods::INSPECT_COMPANY_EXTENSION
                | methods::LIST_COMPANY_EXTENSION_STORE
                | methods::GET_COMPANY_EXTENSION_DOCTOR
                | methods::GET_COMPANY_EXTENSION_DEBUG
                | methods::SET_COMPANY_EXTENSION_SAFE_MODE
                | methods::LIST_COMPANY_EXTENSION_MCP
                | methods::DECLARE_COMPANY_EXTENSION_MCP
                | methods::DECLARE_COMPANY_EXTENSION_CONTRIBUTION
                | methods::LINK_COMPANY_EXTENSION_DEV
                | methods::REPORT_COMPANY_EXTENSION_CRASH
        )
    }
}

#[async_trait]
impl RpcService for CompanyExtensionsRpc {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        if !Self::handles(method) {
            return Err(RpcError::UnknownMethod(method.to_owned()));
        }
        let client = self
            .client
            .as_ref()
            .map_err(|error| RpcError::Failed(error.clone()))?;
        if self.verify_host {
            let binding = CompanyOsBinding::from_environment().map_err(|error| {
                RpcError::Failed(format!(
                    "Company OS host identity cannot be checked ({error}); no credentials were sent"
                ))
            })?;
            zeron_harness::company_auth::ensure_host_identity(
                &client.config.api_base,
                binding.host_identity_key(),
            )
            .await
            .map_err(RpcError::Failed)?;
        }
        let projection = match method {
            methods::LIST_COMPANY_EXTENSIONS => {
                let catalog = client
                    .list()
                    .await
                    .map_err(|error| RpcError::Failed(error.to_string()))?;
                return RpcReply::value(&catalog);
            }
            methods::TRANSITION_COMPANY_EXTENSION => {
                let params = serde_json::from_value::<TransitionCompanyExtensionParams>(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                let catalog = client
                    .transition(&params)
                    .await
                    .map_err(|error| RpcError::Failed(error.to_string()))?;
                return RpcReply::value(&catalog);
            }
            methods::ADMIT_COMPANY_EXTENSION => {
                let params = serde_json::from_value::<AdmitCompanyExtensionParams>(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                client.admit(&params).await
            }
            methods::INSPECT_COMPANY_EXTENSION => {
                let params = serde_json::from_value::<ExtensionVersionParams>(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                client.inspect(&params).await
            }
            methods::LIST_COMPANY_EXTENSION_STORE => client.store().await,
            methods::GET_COMPANY_EXTENSION_DOCTOR => client.doctor().await,
            methods::GET_COMPANY_EXTENSION_DEBUG => {
                let params = serde_json::from_value::<ExtensionVersionParams>(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                client.debug(&params).await
            }
            methods::SET_COMPANY_EXTENSION_SAFE_MODE => {
                let params = serde_json::from_value::<SetCompanyExtensionSafeModeParams>(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                client.set_safe_mode(&params).await
            }
            methods::LIST_COMPANY_EXTENSION_MCP => {
                let params = serde_json::from_value::<ExtensionMcpListParams>(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                client.list_mcp(&params).await
            }
            methods::DECLARE_COMPANY_EXTENSION_MCP => {
                let params = serde_json::from_value::<DeclareExtensionMcpParams>(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                client.declare_mcp(&params).await
            }
            methods::DECLARE_COMPANY_EXTENSION_CONTRIBUTION => {
                let params = serde_json::from_value::<DeclareExtensionContributionParams>(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                client.declare_contribution(&params).await
            }
            methods::LINK_COMPANY_EXTENSION_DEV => {
                let params = serde_json::from_value::<LinkExtensionDevParams>(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                client.link_dev(&params).await
            }
            methods::REPORT_COMPANY_EXTENSION_CRASH => {
                let params = serde_json::from_value::<ReportExtensionCrashParams>(params)
                    .map_err(|error| RpcError::BadParams(error.to_string()))?;
                client.report_crash(&params).await
            }
            _ => unreachable!("method was checked above"),
        }
        .map_err(|error| RpcError::Failed(error.to_string()))?;
        RpcReply::value(&projection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use zeron_rpc::{memory_client, methods};

    const COMPANY_ID: &str = "3f79d8d7-56e8-4e3a-912a-e5819608ab7b";

    #[test]
    fn extension_rpc_owns_the_governed_catalog_method_set() {
        for method in [
            methods::LIST_COMPANY_EXTENSIONS,
            methods::TRANSITION_COMPANY_EXTENSION,
            methods::ADMIT_COMPANY_EXTENSION,
            methods::INSPECT_COMPANY_EXTENSION,
            methods::LIST_COMPANY_EXTENSION_STORE,
            methods::GET_COMPANY_EXTENSION_DOCTOR,
            methods::GET_COMPANY_EXTENSION_DEBUG,
            methods::SET_COMPANY_EXTENSION_SAFE_MODE,
            methods::LIST_COMPANY_EXTENSION_MCP,
            methods::DECLARE_COMPANY_EXTENSION_MCP,
            methods::DECLARE_COMPANY_EXTENSION_CONTRIBUTION,
            methods::LINK_COMPANY_EXTENSION_DEV,
            methods::REPORT_COMPANY_EXTENSION_CRASH,
        ] {
            assert!(CompanyExtensionsRpc::handles(method), "missing {method}");
        }
    }

    #[tokio::test]
    async fn signed_admission_stays_in_the_credential_owning_engine() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind Company OS stub");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (request_tx, request_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = vec![0_u8; 16384];
            let read = stream.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..read]).into_owned();
            let _ = request_tx.send(request);
            let body = format!(
                r#"{{"schema":"hsm.company_os.extension_admission.v1","companyId":"{COMPANY_ID}","extensionId":"com.acme.invoice-helper","version":"2.5.0","status":"staged","manifest":{{"token":"must-not-cross-rpc"}}}}"#
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });

        let service = Arc::new(CompanyExtensionsRpc::new(CompanyExtensionsConfig {
            api_base: base_url,
            company_id: COMPANY_ID.into(),
            api_bearer_token: Some("transport-secret".into()),
            principal_token: Some("principal-secret".into()),
        }));
        let client = memory_client(service);
        let value = client
            .call(
                methods::ADMIT_COMPANY_EXTENSION,
                serde_json::json!({
                    "manifest": {
                        "schema": "hsm.extension_manifest.v1",
                        "extensionId": "com.acme.invoice-helper",
                        "version": "2.5.0",
                        "publisher": "Acme Finance",
                        "signature": "ed25519:signed"
                    },
                    "artifactId": "artifact-25",
                    "artifactDigest": "sha256:known",
                    "artifactSizeBytes": 4096,
                    "artifactMediaType": "application/wasm",
                    "mode": "production",
                    "expectedCurrentVersion": "2.4.1"
                }),
            )
            .await
            .expect("AdmitCompanyExtension RPC");

        let request = request_rx.await.unwrap().to_ascii_lowercase();
        assert!(request.starts_with(&format!(
            "post /api/company/companies/{company_id}/extensions/admissions ",
            company_id = COMPANY_ID
        )));
        assert!(request.contains("authorization: bearer transport-secret"));
        assert!(request.contains("x-hsm-principal-token: principal-secret"));
        assert!(request.contains(r#""artifactdigest":"sha256:known""#));
        assert!(request.contains(r#""expectedcurrentversion":"2.4.1""#));

        let response = value.to_string().to_ascii_lowercase();
        assert!(response.contains("com.acme.invoice-helper"));
        for forbidden in [
            "transport-secret",
            "principal-secret",
            "must-not-cross-rpc",
            "manifest",
            "token",
        ] {
            assert!(!response.contains(forbidden), "RPC leaked {forbidden}");
        }
    }

    #[tokio::test]
    async fn inspection_discovery_and_diagnostics_use_planned_read_routes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind Company OS stub");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (request_tx, mut request_rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            for (schema, body_fields) in [
                (
                    "hsm.company_os.extension_inspection.v1",
                    r#""extensionId":"com.acme.invoice-helper","version":"2.5.0""#,
                ),
                (
                    "hsm.company_os.extension_store.v1",
                    r#""extensions":[{"extensionId":"com.acme.invoice-helper","version":"2.5.0"}]"#,
                ),
                (
                    "hsm.company_os.extension_doctor.v1",
                    r#""healthy":true,"findings":[]"#,
                ),
                (
                    "hsm.company_os.extension_debug.v1",
                    r#""extensionId":"com.acme.invoice-helper","version":"2.5.0","events":[]"#,
                ),
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = vec![0_u8; 16384];
                let read = stream.read(&mut bytes).await.unwrap();
                request_tx
                    .send(String::from_utf8_lossy(&bytes[..read]).into_owned())
                    .unwrap();
                let body =
                    format!(r#"{{"schema":"{schema}","companyId":"{COMPANY_ID}",{body_fields}}}"#);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let service = Arc::new(CompanyExtensionsRpc::new(CompanyExtensionsConfig {
            api_base: base_url,
            company_id: COMPANY_ID.into(),
            api_bearer_token: Some("transport-secret".into()),
            principal_token: Some("principal-secret".into()),
        }));
        let client = memory_client(service);
        let calls = [
            (
                methods::INSPECT_COMPANY_EXTENSION,
                serde_json::json!({
                    "extensionId": "com.acme.invoice-helper",
                    "version": "2.5.0"
                }),
                "hsm.company_os.extension_inspection.v1",
            ),
            (
                methods::LIST_COMPANY_EXTENSION_STORE,
                serde_json::json!({}),
                "hsm.company_os.extension_store.v1",
            ),
            (
                methods::GET_COMPANY_EXTENSION_DOCTOR,
                serde_json::json!({}),
                "hsm.company_os.extension_doctor.v1",
            ),
            (
                methods::GET_COMPANY_EXTENSION_DEBUG,
                serde_json::json!({
                    "extensionId": "com.acme.invoice-helper",
                    "version": "2.5.0"
                }),
                "hsm.company_os.extension_debug.v1",
            ),
        ];
        for (method, params, schema) in calls {
            let value = client.call(method, params).await.expect(method);
            assert_eq!(value["schema"], schema);
            assert_eq!(value["companyId"], COMPANY_ID);
        }

        let inspection = request_rx.recv().await.unwrap().to_ascii_lowercase();
        assert!(inspection.starts_with(&format!(
            "get /api/company/companies/{company_id}/extensions/com.acme.invoice-helper/inspection?version=2.5.0 ",
            company_id = COMPANY_ID
        )));
        let store = request_rx.recv().await.unwrap().to_ascii_lowercase();
        assert!(store.starts_with(&format!(
            "get /api/company/companies/{company_id}/extensions/store ",
            company_id = COMPANY_ID
        )));
        let doctor = request_rx.recv().await.unwrap().to_ascii_lowercase();
        assert!(doctor.starts_with(&format!(
            "get /api/company/companies/{company_id}/extensions/doctor ",
            company_id = COMPANY_ID
        )));
        let debug = request_rx.recv().await.unwrap().to_ascii_lowercase();
        assert!(debug.starts_with(&format!(
            "get /api/company/companies/{company_id}/extensions/com.acme.invoice-helper/debug?version=2.5.0 ",
            company_id = COMPANY_ID
        )));
        for request in [inspection, store, doctor, debug] {
            assert!(request.contains("authorization: bearer transport-secret"));
            assert!(request.contains("x-hsm-principal-token: principal-secret"));
        }
    }

    #[tokio::test]
    async fn safe_mode_is_a_governed_runtime_command() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind Company OS stub");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (request_tx, request_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = vec![0_u8; 16384];
            let read = stream.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..read]).into_owned();
            let _ = request_tx.send(request);
            let body = format!(
                r#"{{"schema":"hsm.company_os.extension_runtime.v1","companyId":"{COMPANY_ID}","safeMode":true,"reason":"operator diagnostic"}}"#
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });

        let service = Arc::new(CompanyExtensionsRpc::new(CompanyExtensionsConfig {
            api_base: base_url,
            company_id: COMPANY_ID.into(),
            api_bearer_token: Some("transport-secret".into()),
            principal_token: Some("principal-secret".into()),
        }));
        let client = memory_client(service);
        let value = client
            .call(
                methods::SET_COMPANY_EXTENSION_SAFE_MODE,
                serde_json::json!({
                    "enabled": true,
                    "reason": "operator diagnostic"
                }),
            )
            .await
            .expect("SetCompanyExtensionSafeMode RPC");
        assert_eq!(value["safeMode"], true);

        let request = request_rx.await.unwrap().to_ascii_lowercase();
        assert!(request.starts_with(&format!(
            "post /api/company/companies/{company_id}/extensions/runtime/safe-mode ",
            company_id = COMPANY_ID
        )));
        assert!(request.contains(r#""enabled":true"#));
        assert!(request.contains(r#""reason":"operator diagnostic""#));
        assert!(request.contains("authorization: bearer transport-secret"));
        assert!(request.contains("x-hsm-principal-token: principal-secret"));
    }

    #[tokio::test]
    async fn list_company_extensions_rpc_keeps_credentials_in_the_engine() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind Company OS stub");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (request_tx, request_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = vec![0_u8; 8192];
            let read = stream.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..read]).into_owned();
            let _ = request_tx.send(request);
            let body = format!(
                r#"{{"schema":"hsm.company_os.extension_registry.v1","companyId":"{COMPANY_ID}","count":1,"extensions":[{{"id":"fa8707a9-2d72-4593-a68d-6b4915f49077","companyId":"{COMPANY_ID}","extensionId":"com.acme.invoice-helper","version":"2.4.1","publisher":"Acme Finance","manifestHash":"sha256:known","status":"trusted","generationEpoch":7,"requestedCapabilities":["company.tasks.read"],"grantedCapabilities":["company.tasks.read"],"manifest":{{"token":"must-not-cross-rpc"}},"createdAt":"2026-08-16T10:00:00Z","updatedAt":"2026-08-16T11:00:00Z"}}]}}"#
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });

        let service = Arc::new(CompanyExtensionsRpc::new(CompanyExtensionsConfig {
            api_base: base_url,
            company_id: COMPANY_ID.into(),
            api_bearer_token: Some("transport-secret".into()),
            principal_token: Some("principal-secret".into()),
        }));
        let client = memory_client(service);
        let value = client
            .call(methods::LIST_COMPANY_EXTENSIONS, serde_json::json!({}))
            .await
            .expect("ListCompanyExtensions RPC");
        let catalog: ExtensionCatalogProjection =
            serde_json::from_value(value.clone()).expect("catalog projection");

        assert_eq!(catalog.company_id, COMPANY_ID);
        assert_eq!(catalog.extensions[0].status, "trusted");
        let request = request_rx.await.unwrap().to_ascii_lowercase();
        assert!(request.starts_with(&format!(
            "get /api/company/companies/{company_id}/extensions ",
            company_id = COMPANY_ID
        )));
        assert!(request.contains("authorization: bearer transport-secret"));
        assert!(request.contains("x-hsm-principal-token: principal-secret"));

        let response = value.to_string().to_ascii_lowercase();
        for forbidden in [
            "transport-secret",
            "principal-secret",
            "must-not-cross-rpc",
            "manifest",
            "token",
        ] {
            assert!(!response.contains(forbidden), "RPC leaked {forbidden}");
        }
    }

    #[tokio::test]
    async fn transition_company_extension_rpc_sends_fenced_command_and_returns_fresh_catalog() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind Company OS stub");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (request_tx, mut request_rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            for request_number in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = vec![0_u8; 8192];
                let read = stream.read(&mut bytes).await.unwrap();
                let request = String::from_utf8_lossy(&bytes[..read]).into_owned();
                request_tx.send(request).unwrap();
                let body = if request_number == 0 {
                    r#"{"schema":"hsm.company_os.extension_lifecycle.v1"}"#.to_owned()
                } else {
                    format!(
                        r#"{{"schema":"hsm.company_os.extension_registry.v1","companyId":"{COMPANY_ID}","count":1,"extensions":[{{"id":"fa8707a9-2d72-4593-a68d-6b4915f49077","companyId":"{COMPANY_ID}","extensionId":"com.acme.invoice-helper","version":"2.4.1","publisher":"Acme Finance","manifestHash":"sha256:known","status":"reviewed","generationEpoch":8,"requestedCapabilities":["company.tasks.read"],"grantedCapabilities":[],"manifest":{{"token":"must-not-cross-rpc"}},"createdAt":"2026-08-16T10:00:00Z","updatedAt":"2026-08-16T11:00:00Z"}}]}}"#
                    )
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let service = Arc::new(CompanyExtensionsRpc::new(CompanyExtensionsConfig {
            api_base: base_url,
            company_id: COMPANY_ID.into(),
            api_bearer_token: Some("transport-secret".into()),
            principal_token: Some("principal-secret".into()),
        }));
        let client = memory_client(service);
        let value = client
            .call(
                methods::TRANSITION_COMPANY_EXTENSION,
                serde_json::json!({
                    "extensionId": "com.acme.invoice-helper",
                    "version": "2.4.1",
                    "action": "review",
                    "expectedGenerationEpoch": 7,
                }),
            )
            .await
            .expect("TransitionCompanyExtension RPC");
        let catalog: ExtensionCatalogProjection =
            serde_json::from_value(value.clone()).expect("catalog projection");
        assert_eq!(catalog.extensions[0].status, "reviewed");
        assert_eq!(catalog.extensions[0].generation_epoch, 8);

        let post = request_rx.recv().await.unwrap().to_ascii_lowercase();
        assert!(post.starts_with(&format!(
            "post /api/company/companies/{company_id}/extensions/com.acme.invoice-helper/lifecycle ",
            company_id = COMPANY_ID
        )));
        assert!(post.contains("authorization: bearer transport-secret"));
        assert!(post.contains("x-hsm-principal-token: principal-secret"));
        assert!(post.contains(r#""version":"2.4.1""#));
        assert!(post.contains(r#""action":"review""#));
        assert!(post.contains(r#""expectedgenerationepoch":7"#));
        let get = request_rx.recv().await.unwrap().to_ascii_lowercase();
        assert!(get.starts_with(&format!(
            "get /api/company/companies/{company_id}/extensions ",
            company_id = COMPANY_ID
        )));

        let response = value.to_string().to_ascii_lowercase();
        for forbidden in [
            "transport-secret",
            "principal-secret",
            "must-not-cross-rpc",
            "manifest",
            "token",
        ] {
            assert!(!response.contains(forbidden), "RPC leaked {forbidden}");
        }
    }
}
