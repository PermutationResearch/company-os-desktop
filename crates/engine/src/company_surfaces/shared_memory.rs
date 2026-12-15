use super::*;
use zeron_rpc::{SharedMemoryEntry, SharedMemorySnapshot};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Correction {
    company_id: String,
    id: uuid::Uuid,
    updated_at: String,
    body: String,
}

impl CompanySurfacesClient {
    async fn memory_snapshot(&self) -> Result<SharedMemorySnapshot, RpcError> {
        let page = self
            .get("memory?scope=shared&latest_only=true")
            .await
            .map_err(RpcError::Failed)?;
        let company_id = self.config.company_id.clone();
        let rows = page["entries"]
            .as_array()
            .ok_or_else(|| RpcError::Failed("Invalid memory list".into()))?;
        let entries = rows
            .iter()
            .filter(|row| row["company_id"] == company_id && row["scope"] == "shared")
            .take(200)
            .filter_map(|row| {
                let id = uuid::Uuid::parse_str(row["id"].as_str()?).ok()?.to_string();
                let field = |key: &str| {
                    row[key]
                        .as_str()
                        .map(sanitize_public_text)
                        .filter(|s| !s.trim().is_empty())
                };
                let title = field("title").unwrap_or_else(|| "Untitled memory".into());
                let body = field("body").unwrap_or_default();
                let updated_at = field("updated_at").unwrap_or_default();
                // Never replace original text with a clipped or redacted preview.
                let editable = row["evidence_state"] == "asserted"
                    && !updated_at.is_empty()
                    && !body.is_empty()
                    && row["body"] == body;
                Some(SharedMemoryEntry {
                    id,
                    title,
                    body,
                    updated_at,
                    source: field("source").unwrap_or_else(|| "Shared memory".into()),
                    author: field("written_by"),
                    verified: row["evidence_state"] == "verified",
                    editable,
                })
            })
            .collect();
        Ok(SharedMemorySnapshot {
            company_id,
            entries,
        })
    }

    pub(super) async fn shared_memory(
        &self,
        method: &str,
        params: Value,
    ) -> Result<RpcReply, RpcError> {
        if method == methods::READ_COMPANY_SHARED_MEMORY {
            if params != serde_json::json!({}) {
                return Err(RpcError::BadParams(
                    "Memory uses the active workspace".into(),
                ));
            }
            return RpcReply::value(&self.memory_snapshot().await?);
        }
        let change: Correction = serde_json::from_value(params)
            .map_err(|_| RpcError::BadParams("Invalid correction".into()))?;
        let body = change.body.trim();
        if change.company_id != self.config.company_id
            || body.is_empty()
            || sanitize_public_text(body) != body
        {
            return Err(RpcError::BadParams(
                "Check the company and correction".into(),
            ));
        }
        let id = change.id.to_string();
        let snapshot = self.memory_snapshot().await?;
        if !snapshot.entries.iter().any(|entry| {
            entry.id == id
                && entry.editable
                && entry.updated_at == change.updated_at
                && entry.body.trim() != body
        }) {
            return Err(RpcError::Failed(
                "Refresh the entry before reviewing this change".into(),
            ));
        }
        let response = self
            .auth(self.http.patch(self.url(&format!("memory/{id}"))))
            .json(&serde_json::json!({"body": body}))
            .send()
            .await
            .map_err(|_| RpcError::Failed("Could not confirm the correction".into()))?;
        let receipt = Self::read_json_response(response)
            .await
            .map_err(RpcError::Failed)?;
        let status =
            if receipt["evidence_state"] == "candidate" && receipt["candidate_id"].is_string() {
                "pending"
            } else if receipt["entry"]["id"] == id
                && receipt["entry"]["company_id"] == change.company_id
                && receipt["entry"]["scope"] == "shared"
            {
                "saved"
            } else {
                return Err(RpcError::Failed("Unrecognized memory receipt".into()));
            };
        RpcReply::value(&serde_json::json!({"status":status}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn shared_memory_is_scoped_sanitized_and_read_only_when_verified() {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: format!("http://{}", socket.local_addr().unwrap()),
            company_id: "studio".into(),
            api_bearer_token: None,
            principal_token: None,
        });
        let server = async {
            let (mut stream, _) = socket.accept().await.unwrap();
            let mut bytes = [0; 1024];
            let n = stream.read(&mut bytes).await.unwrap();
            assert!(String::from_utf8_lossy(&bytes[..n]).starts_with(
                "GET /api/company/companies/studio/memory?scope=shared&latest_only=true "
            ));
            let data = json!({"entries":[
                {"id":"00000000-0000-0000-0000-000000000001","company_id":"studio","scope":"shared","title":"Policy","body":"Authorization: Bearer test","evidence_state":"verified"},
                {"id":"00000000-0000-0000-0000-000000000002","company_id":"other","scope":"shared","title":"Other tenant"},
                {"id":"00000000-0000-0000-0000-000000000003","company_id":"studio","scope":"agent","title":"Personal note"}
            ]}).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{data}",
                data.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        };
        let read = rpc.handle("ReadCompanySharedMemory", json!({}));
        let (_, reply) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(server, read)
        })
        .await
        .unwrap();
        let RpcReply::Value(result) = reply.unwrap() else {
            panic!("expected a snapshot")
        };
        assert_eq!(result["entries"].as_array().unwrap().len(), 1);
        assert_eq!(result["entries"][0]["title"], "Policy");
        assert!(!result.to_string().contains("Bearer test"));
        assert_eq!(result["entries"][0]["editable"], false);
    }

    #[tokio::test]
    async fn shared_memory_correction_declines_a_different_company_before_http() {
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: "http://127.0.0.1:0".into(),
            company_id: "studio".into(),
            api_bearer_token: None,
            principal_token: None,
        });
        let change = json!({
            "companyId": "other",
            "id": "00000000-0000-0000-0000-000000000001",
            "updatedAt": "2025-01-01",
            "body": "A correction"
        });
        let result = rpc.handle("CorrectCompanySharedMemory", change).await;
        assert!(matches!(result, Err(RpcError::BadParams(_))));
    }
}
