//! Authenticated interactive visuals. The renderer never selects a tenant or URL.
use super::*;
use serde_json::json;

const REQUEST_LIMIT: usize = 300 * 1024;
const RESPONSE_LIMIT: usize = 1024 * 1024;

fn validate_request(params: &Value) -> Result<&str, String> {
    let object = params
        .as_object()
        .ok_or("Expected a visual request object")?;
    let allowed = [
        "operation",
        "source",
        "isStreaming",
        "surfaceId",
        "formId",
        "values",
        "expectedRevision",
        "idempotencyKey",
        "runId",
        "title",
        "taskId",
        "state",
    ];
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("Visual requests do not accept target or company overrides".into());
    }
    if serde_json::to_vec(params)
        .map_err(|_| "Invalid visual request")?
        .len()
        > REQUEST_LIMIT
    {
        return Err("Visual request exceeds the size limit".into());
    }
    let operation = params
        .get("operation")
        .and_then(Value::as_str)
        .ok_or("Missing visual operation")?;
    if !matches!(
        operation,
        "compile" | "publish" | "read" | "save" | "submit"
    ) {
        return Err("Unsupported visual operation".into());
    }
    for key in ["surfaceId", "runId", "taskId"] {
        if let Some(value) = params.get(key) {
            uuid::Uuid::parse_str(value.as_str().ok_or("Invalid visual record identity")?)
                .map_err(|_| "Invalid visual record identity")?;
        }
    }
    if matches!(operation, "compile" | "publish") {
        let source = params
            .get("source")
            .and_then(Value::as_str)
            .ok_or("Missing visual source")?;
        if source.len() > 256 * 1024 {
            return Err("Visual source exceeds the size limit".into());
        }
    } else if params.get("surfaceId").is_none() {
        return Err("Missing visual Surface identity".into());
    }
    if let Some(value) = params.get("isStreaming") {
        if !value.is_boolean() {
            return Err("Invalid streaming flag".into());
        }
    }
    if matches!(operation, "publish" | "save" | "submit") {
        let key = params
            .get("idempotencyKey")
            .and_then(Value::as_str)
            .ok_or("Missing visual retry identity")?;
        if key.is_empty() || key.len() > 128 {
            return Err("Invalid visual retry identity".into());
        }
    }
    if matches!(operation, "save" | "submit") {
        let revision = params
            .get("expectedRevision")
            .and_then(Value::as_u64)
            .ok_or("Missing visual revision")?;
        if revision == 0 || revision > 9_007_199_254_740_991 {
            return Err("Invalid visual revision".into());
        }
        let form = params
            .get("formId")
            .and_then(Value::as_str)
            .ok_or("Missing form identity")?;
        if form.is_empty() || form.len() > 48 || !params.get("values").is_some_and(Value::is_object)
        {
            return Err("Invalid visual form input".into());
        }
    }
    Ok(operation)
}

fn validate_result(operation: &str, value: &Value, company_id: &str) -> Result<(), String> {
    if !value.is_object() {
        return Err("Invalid visual response".into());
    }
    if matches!(operation, "compile" | "read") {
        let document = value.get("document").ok_or("Missing compiled visual")?;
        if document.get("version").and_then(Value::as_str) != Some("company-os-openui.v2")
            || !document.get("bindings").is_some_and(Value::is_object)
            || !document
                .get("root")
                .is_some_and(|root| root.is_null() || root.is_object())
            || serde_json::to_vec(document)
                .map_err(|_| "Invalid compiled visual")?
                .len()
                > 256 * 1024
        {
            return Err("Invalid compiled visual envelope".into());
        }
    }
    if operation == "read" {
        let surface = value.get("surface").ok_or("Missing visual Surface")?;
        if surface.get("companyId").and_then(Value::as_str) != Some(company_id)
            || !surface
                .get("revision")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > 0 && n <= 9_007_199_254_740_991)
            || !value.get("state").is_some_and(Value::is_object)
        {
            return Err("Invalid selected-company visual Surface".into());
        }
    }
    if matches!(operation, "publish" | "save" | "submit") {
        let identity = if operation == "publish" {
            "id"
        } else {
            "surfaceId"
        };
        uuid::Uuid::parse_str(
            value
                .get(identity)
                .and_then(Value::as_str)
                .ok_or("Missing visual response identity")?,
        )
        .map_err(|_| "Invalid visual response identity")?;
        if !value
            .get("revision")
            .and_then(Value::as_u64)
            .is_some_and(|revision| revision > 0 && revision <= 9_007_199_254_740_991)
        {
            return Err("Invalid visual response revision".into());
        }
        if operation == "submit" {
            uuid::Uuid::parse_str(
                value
                    .get("threadId")
                    .and_then(Value::as_str)
                    .ok_or("Missing governed visual thread")?,
            )
            .map_err(|_| "Invalid governed visual thread")?;
        }
        if operation == "publish"
            && value.get("companyId").and_then(Value::as_str) != Some(company_id)
        {
            return Err("Invalid selected-company published visual".into());
        }
    }
    Ok(())
}

impl CompanySurfacesClient {
    pub(super) async fn openui(&self, params: Value) -> Result<Value, String> {
        let operation = validate_request(&params)?.to_owned();
        let mut body = params;
        body["companyId"] = json!(self.config.company_id);
        let mut response = self
            .auth(self.http.post(self.url("openui")).json(&body))
            .send()
            .await
            .map_err(|_| "Interactive visual service is unavailable")?;
        if response.status().as_u16() == 401 {
            let binding = CompanyOsBinding::from_environment()?
                .ensure_current()
                .await?;
            if binding.company_id != self.config.company_id {
                return Err("Company OS renewal changed the selected company".into());
            }
            response = self
                .http
                .post(self.url("openui"))
                .bearer_auth(&binding.api_bearer_token)
                .header(PRINCIPAL_TOKEN_HEADER, &binding.principal_token)
                .json(&body)
                .send()
                .await
                .map_err(|_| "Interactive visual service is unavailable")?;
        }
        let status = response.status().as_u16();
        if response
            .content_length()
            .is_some_and(|length| length > RESPONSE_LIMIT as u64)
        {
            return Err("Visual response exceeds the size limit".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Could not read visual response")?
        {
            if bytes.len() + chunk.len() > RESPONSE_LIMIT {
                return Err("Visual response exceeds the size limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let result: Value =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid interactive visual response")?;
        if !(200..300).contains(&status) {
            let error = result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Company OS refused the visual request");
            let error: String = sanitize_public_text(error).chars().take(2048).collect();
            return Ok(json!({"ok":false,"status":status,"error":error}));
        }
        validate_result(&operation, &result, &self.config.company_id)?;
        if matches!(operation.as_str(), "read" | "save" | "submit") {
            let actual = if operation == "read" {
                result.get("surface").and_then(|surface| surface.get("id"))
            } else {
                result.get("surfaceId")
            };
            if actual != body.get("surfaceId") {
                return Err("Interactive response changed the selected Surface".into());
            }
        }
        Ok(json!({"ok":true,"result":result}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use zeron_rpc::{RpcReply, RpcService, methods};

    async fn invoke(params: Value, status: u16, response: Value) -> Value {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: format!("http://{address}"),
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            api_bearer_token: Some("fixture-bearer".into()),
            principal_token: Some("fixture-principal".into()),
        });
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0_u8; 4096];
            let header_end = loop {
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0 && bytes.len() < REQUEST_LIMIT);
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8(bytes[..header_end].to_vec())
                .unwrap()
                .to_ascii_lowercase();
            assert!(headers.starts_with("post /api/company/companies/00000000-0000-0000-0000-000000000001/openui http/1.1\r\n"), "request must use the selected company route");
            assert!(headers.contains("authorization: bearer fixture-bearer\r\n"));
            assert!(headers.contains("x-hsm-principal-token: fixture-principal\r\n"));
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while bytes.len() < header_end + length {
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
            }
            let body: Value =
                serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap();
            assert_eq!(body["companyId"], "00000000-0000-0000-0000-000000000001");
            assert_eq!(
                body["idempotencyKey"], params["idempotencyKey"],
                "retry identity must survive transport"
            );
            let body = response.to_string();
            socket.write_all(format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        };
        let (reply, ()) = tokio::join!(rpc.handle(methods::COMPANY_OPENUI, params.clone()), server);
        let RpcReply::Value(value) = reply.unwrap() else {
            panic!("Expected unary visual reply");
        };
        assert!(!value.to_string().contains("fixture-bearer"));
        assert!(!value.to_string().contains("fixture-principal"));
        value
    }

    #[tokio::test]
    async fn compile_uses_authenticated_selected_company_and_returns_document() {
        let document = json!({"version":"company-os-openui.v2","root":null,"bindings":{}});
        let result = invoke(
            json!({"operation":"compile","source":"","isStreaming":true}),
            200,
            json!({"document":document}),
        )
        .await;
        assert_eq!(result, json!({"ok":true,"result":{"document":document}}));
    }

    #[tokio::test]
    async fn submission_preserves_conflict_status_and_retry_identity() {
        let result = invoke(json!({"operation":"submit","surfaceId":"00000000-0000-0000-0000-000000000002","formId":"f","values":{"name":"Ada"},"expectedRevision":2,"idempotencyKey":"stable-retry"}), 409, json!({"error":"Surface changed; refresh"})).await;
        assert_eq!(
            result,
            json!({"ok":false,"status":409,"error":"Surface changed; refresh"})
        );
    }

    #[tokio::test]
    async fn public_rpc_rejects_renderer_company_override() {
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: "http://127.0.0.1:1".into(),
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            api_bearer_token: None,
            principal_token: None,
        });
        let error = match rpc
            .handle(
                methods::COMPANY_OPENUI,
                json!({"operation":"compile","source":"","companyId":"override"}),
            )
            .await
        {
            Err(error) => error.to_string(),
            Ok(_) => panic!("Renderer company override was accepted"),
        };
        assert!(
            error.contains("do not accept target or company overrides"),
            "Expected local authority refusal, got {error}"
        );
    }
}
