//! Human-authorized connection management. No device or principal credential
//! crosses into the renderer; Company OS owns consent and revocation.
use super::CompanySurfacesClient;
use serde_json::{Value, json};

impl CompanySurfacesClient {
    pub(super) async fn outside_agents(&self) -> Result<Value, String> {
        self.human_membership_id().await?;
        let value = self.get("human-access/outside-agents").await?;
        let grants = value
            .get("grants")
            .and_then(Value::as_array)
            .ok_or_else(|| "Company OS returned invalid outside agent connections".to_owned())?;
        // Explicit public projection prevents future host credential fields
        // accidentally becoming native UI state.
        let grants: Vec<_> = grants
            .iter()
            .map(|grant| {
                let mut row = json!({});
                for key in [
                    "id",
                    "client_id",
                    "client_name",
                    "mode",
                    "project_ids",
                    "device_id",
                    "expires_at",
                    "revoked_at",
                ] {
                    row[key] = grant.get(key).cloned().unwrap_or(Value::Null);
                }
                row
            })
            .collect();
        let configured_url = safe_url(value.get("mcp_url"));
        let ready = match configured_url.as_deref() {
            Some(url) => self.outside_agent_endpoint_ready(url).await,
            None => false,
        };
        Ok(json!({
            "mcp_url": configured_url.filter(|_| ready),
            "connection_status": if ready { "ready" } else if value.get("mcp_url").and_then(Value::as_str).is_some() { "unavailable" } else { "unconfigured" },
            "management_url": safe_url(value.get("management_url")),
            "grants": grants,
            "pending_count": value.get("requests").and_then(Value::as_array).map_or(0, Vec::len),
        }))
    }

    async fn outside_agent_endpoint_ready(&self, endpoint: &str) -> bool {
        // Probe public discovery only. Native bearer/principal tokens must
        // never be sent to a configured MCP URL.
        let Ok(url) = reqwest::Url::parse(endpoint) else {
            return false;
        };
        let Ok(response) = self
            .http
            .get(url.clone())
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await
        else {
            return false;
        };
        if response.status() != reqwest::StatusCode::UNAUTHORIZED {
            return false;
        }
        let Some(challenge) = response
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|header| header.to_str().ok())
        else {
            return false;
        };
        let mut metadata = url;
        let resource_path = metadata.path().to_owned();
        metadata.set_path(&format!(
            "/.well-known/oauth-protected-resource{resource_path}"
        ));
        challenge.starts_with("Bearer ")
            && challenge.contains(&format!("resource_metadata=\"{metadata}\""))
    }

    pub(super) async fn revoke_outside_agent(&self, id: uuid::Uuid) -> Result<Value, String> {
        self.human_membership_id().await?;
        self.post_company_json(
            &format!("human-access/outside-agents/grants/{id}/revoke"),
            json!({}),
        )
        .await?;
        Ok(json!({"revoked": true}))
    }
}

fn safe_url(value: Option<&Value>) -> Option<String> {
    let url = reqwest::Url::parse(value?.as_str()?).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    (url.scheme() == "https" || url.scheme() == "http" && local).then(|| url.to_string())
}
