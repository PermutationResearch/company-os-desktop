//! Narrow, human-authenticated world governance. Renderer never chooses a URL or principal.
use super::*;
use serde_json::json;

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum WorldAction {
    Definition {
        version_id: String,
        decision: String,
    },
    IssueGrant {
        agent_id: String,
        name: String,
        key_prefix: String,
        ttl_seconds: i64,
        call_budget: i64,
        write_budget: i64,
        expected_snapshot: Value,
    },
    RevokeGrant {
        grant_id: String,
    },
    Undo {
        event_id: String,
    },
    NativeApproval {
        approval_request_id: String,
        decision: String,
    },
    Approval {
        approval_key: String,
        decision: String,
        reason: Option<String>,
    },
}
impl WorldAction {
    fn request(self) -> Result<(String, Value), String> {
        let id = |value: &str| records::record_uuid(value).map_err(str::to_owned);
        Ok(match self {
            Self::Definition {
                version_id,
                decision,
            } => {
                if !matches!(decision.as_str(), "accept" | "reject") {
                    return Err("Choose accept or reject".into());
                }
                (
                    format!("world/definitions/{}/decision", id(&version_id)?),
                    json!({"decision":decision}),
                )
            }
            Self::IssueGrant {
                agent_id,
                name,
                key_prefix,
                ttl_seconds,
                call_budget,
                write_budget,
                expected_snapshot,
            } => {
                if name.trim().is_empty()
                    || name.len() > 512
                    || key_prefix.is_empty()
                    || key_prefix.len() > 512
                    || !(1..=86400).contains(&ttl_seconds)
                    || !(1..=100000).contains(&call_budget)
                    || !(1..=1000000).contains(&write_budget)
                {
                    return Err(
                        "Enter a definition, key prefix, and positive bounded duration and budgets"
                            .into(),
                    );
                }
                let snapshot = expected_snapshot
                    .as_object()
                    .ok_or_else(|| "Refresh before issuing a grant".to_owned())?;
                if snapshot.is_empty()
                    || snapshot
                        .values()
                        .any(|v| v.as_str().is_none_or(|v| records::record_uuid(v).is_err()))
                {
                    return Err("Refresh before issuing a grant".into());
                }
                (
                    "world/grants".into(),
                    json!({"agent_id":id(&agent_id)?,"name":name,"key_prefix":key_prefix,"ttl_seconds":ttl_seconds,"call_budget":call_budget,"write_budget":write_budget,"expected_snapshot":expected_snapshot}),
                )
            }
            Self::RevokeGrant { grant_id } => {
                (format!("world/grants/{}/revoke", id(&grant_id)?), json!({}))
            }
            Self::Undo { event_id } => (format!("world/calls/{}/undo", id(&event_id)?), json!({})),
            Self::NativeApproval {
                approval_request_id,
                decision,
            } => {
                if !matches!(decision.as_str(), "approve" | "reject") {
                    return Err("Invalid native action approval decision".into());
                }
                (
                    format!(
                        "native-action-approvals/{}/decision",
                        id(&approval_request_id)?
                    ),
                    json!({"decision":decision}),
                )
            }
            Self::Approval {
                approval_key,
                decision,
                reason,
            } => {
                let hash = approval_key.strip_prefix("approval:v1:").unwrap_or("");
                if hash.len() != 64
                    || !hash
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                    || !matches!(decision.as_str(), "approve" | "reject")
                    || reason.as_ref().is_some_and(|r| r.len() > 1024)
                {
                    return Err("Invalid exact approval decision".into());
                }
                (
                    "tool-call-approvals/decision".into(),
                    json!({"approval_key":approval_key,"decision":decision,"reason":reason}),
                )
            }
        })
    }
}
impl CompanySurfacesClient {
    async fn world_json(mut response: reqwest::Response) -> Result<Value, String> {
        const LIMIT: usize = 2 * 1024 * 1024;
        if response.content_length().is_some_and(|n| n > LIMIT as u64) {
            return Err("World record exceeds the desktop review limit".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Company OS could not finish the world record".to_owned())?
        {
            if bytes.len().saturating_add(chunk.len()) > LIMIT {
                return Err("World record exceeds the desktop review limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| "Company OS returned an invalid world record".into())
    }
    async fn world_read(&self, path: &str) -> Result<Value, String> {
        let mut response = self
            .auth(self.http.get(self.url(path)))
            .send()
            .await
            .map_err(|_| "Company OS connection is unavailable".to_owned())?;
        if response.status().as_u16() == 401 {
            if let Ok(binding) = CompanyOsBinding::from_environment() {
                if let Ok(binding) = binding.ensure_current().await {
                    if binding.company_id != self.config.company_id {
                        return Err("Company OS renewal changed the selected company".into());
                    }
                    response = self
                        .http
                        .get(self.url(path))
                        .bearer_auth(binding.api_bearer_token)
                        .header(PRINCIPAL_TOKEN_HEADER, binding.principal_token)
                        .send()
                        .await
                        .map_err(|_| "Company OS connection is unavailable".to_owned())?;
                }
            }
        }
        let status = response.status();
        let value = Self::world_json(response).await?;
        if !status.is_success() {
            return Err(format!(
                "Company OS refused world review (HTTP {}): {}",
                status.as_u16(),
                value["code"]
                    .as_str()
                    .map(sanitize_public_text)
                    .unwrap_or_default()
            ));
        }
        Ok(value)
    }
    pub(super) async fn read_world_controls(&self) -> Result<Value, String> {
        let active = self.world_read("world").await?;
        let expected_company = uuid::Uuid::parse_str(&self.config.company_id).ok();
        let actual_company = active["company_id"]
            .as_str()
            .and_then(|id| uuid::Uuid::parse_str(id).ok());
        if expected_company.is_none() || actual_company != expected_company {
            return Err("World record belongs to another company".into());
        }
        let definitions = self.world_read("world/definitions?limit=100").await?;
        let grants = self.world_read("world/grants").await?;
        let events = self.world_read("world/events?limit=50").await?;
        let approvals = self.world_read("world/approvals").await?;
        Ok(redact_json(
            json!({"schema":"hsm.company_os.world_controls.v1","company_id":self.config.company_id,"versions":definitions["versions"],"active_definitions":active["definitions"],"snapshot":active["snapshot"],"grants":grants["grants"],"events":events["events"],"approvals":approvals["requests"]}),
        ))
    }
    pub(super) async fn mutate_world_controls(&self, action: WorldAction) -> Result<Value, String> {
        let (path, body) = action.request()?;
        let mut request = self.auth(self.http.post(self.url(&path)).json(&body));
        // Human controls may stay open beyond the device token lifetime. Renew
        // before a write, never retry an uncertain mutation after transport.
        if let Ok(binding) = CompanyOsBinding::from_environment() {
            if binding.company_id == self.config.company_id {
                let binding = binding.ensure_current().await.map_err(|_| {
                    "Reconnect Company OS before submitting this decision".to_owned()
                })?;
                if binding.company_id != self.config.company_id {
                    return Err("Company OS renewal changed the selected company".into());
                }
                request = request
                    .bearer_auth(binding.api_bearer_token)
                    .header(PRINCIPAL_TOKEN_HEADER, binding.principal_token);
            }
        }
        let response = request
            .send()
            .await
            .map_err(|_| "Company OS connection is unavailable".to_owned())?;
        let status = response.status();
        let value = Self::world_json(response).await?;
        // Refusals are data: retain the exact code and pending request id instead of
        // rewriting every 403 as an authority error. Never expose request credentials.
        Ok(json!({"ok":status.is_success(),"status":status.as_u16(),"receipt":redact_json(value)}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    #[tokio::test]
    async fn world_rpc_rejects_target_override_before_transport() {
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: "http://127.0.0.1:1".into(),
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            api_bearer_token: None,
            principal_token: None,
        });
        assert!(matches!(
            rpc.handle(methods::READ_COMPANY_WORLD, json!({"company_id":"other"}))
                .await,
            Err(RpcError::BadParams(_))
        ));
        assert!(matches!(
            rpc.handle(
                methods::MUTATE_COMPANY_WORLD,
                json!({"action":"undo","event_id":"../other"})
            )
            .await,
            Err(RpcError::Failed(_))
        ));
    }
    #[tokio::test]
    async fn world_rpc_preserves_exact_refusal_and_uses_selected_human_headers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let company = "00000000-0000-0000-0000-000000000001";
        let event = "00000000-0000-0000-0000-000000000002";
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: format!("http://{}", listener.local_addr().unwrap()),
            company_id: company.into(),
            api_bearer_token: Some("fixture-bearer".into()),
            principal_token: Some("fixture-human".into()),
        });
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.windows(4).any(|b| b == b"\r\n\r\n") {
                let n = socket.read(&mut buffer).await.unwrap();
                assert!(n > 0 && request.len() < 16384);
                request.extend_from_slice(&buffer[..n]);
            }
            let request = String::from_utf8(request).unwrap().to_lowercase();
            assert!(request.starts_with(&format!(
                "post /api/company/companies/{company}/world/calls/{event}/undo http/1.1"
            )));
            assert!(request.contains("authorization: bearer fixture-bearer"));
            assert!(request.contains("x-hsm-principal-token: fixture-human"));
            let body=json!({"code":"world_undo_conflict","error":"A later write prevents undo","approval_request_id":event}).to_string();
            socket.write_all(format!("HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(
                rpc.handle(
                    methods::MUTATE_COMPANY_WORLD,
                    json!({"action":"undo","event_id":event})
                ),
                server
            )
        })
        .await
        .unwrap();
        let RpcReply::Value(value) = result.unwrap() else {
            panic!("expected receipt")
        };
        assert_eq!(value["ok"], false);
        assert_eq!(value["status"], 403);
        assert_eq!(value["receipt"]["code"], "world_undo_conflict");
        assert_eq!(value["receipt"]["approval_request_id"], event);
        assert!(!value.to_string().contains("fixture-human"));
    }
}
