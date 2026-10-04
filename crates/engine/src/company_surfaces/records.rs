//! Narrow native record reads. The HTTP record can contain operational logs,
//! settings and attachment paths; only these typed projections reach the UI.

use super::{CompanyOsBinding, CompanySurfacesClient, DateTime, Utc, Value, sanitize_public_text};
use zeron_rpc::{
    COMPANY_TASK_DETAIL_SCHEMA, CompanyIdentity, CompanyTaskDetail, CompanyTaskRunSummary,
};

const MAX_RECORD_BYTES: usize = 512 * 1024;
const MAX_SPEC_CHARS: usize = 8_192;
const HIDDEN: &str = "[Sensitive content hidden]";
const INVALID_RECORD: &str = "Company OS returned an invalid record";
const SCOPE_MISMATCH: &str = "Company OS returned a record outside this task or company";

/// Accept only a non-nil, hyphenated UUID. URNs, whitespace and path/query
/// fragments must never become part of a scoped record URL.
pub(super) fn record_uuid(value: &str) -> Result<uuid::Uuid, &'static str> {
    if value.len() != 36
        || value.bytes().enumerate().any(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte != b'-'
            } else {
                !byte.is_ascii_hexdigit()
            }
        })
    {
        return Err("A canonical UUID is required");
    }
    let id = uuid::Uuid::parse_str(value).map_err(|_| "A canonical UUID is required")?;
    if id.is_nil() {
        return Err("A non-empty UUID is required");
    }
    Ok(id)
}

impl CompanySurfacesClient {
    /// The record reader is bounded and refuses redirects. In particular the
    /// principal header cannot be carried to a destination returned by a server.
    async fn read_record(&self, url: String) -> Result<Value, String> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "Company OS connection is unavailable".to_owned())?;
        let mut response = self
            .auth(http.get(&url))
            .send()
            .await
            .map_err(|_| "Company OS connection is unavailable".to_owned())?;
        if matches!(response.status().as_u16(), 401 | 403) {
            // Record pages can stay open beyond the device principal's
            // lifetime. Renew the selected binding before treating a stale
            // principal as a company permission denial. A failed renewal keeps
            // the original response, so its diagnostics never reach the UI.
            let renewed = match CompanyOsBinding::from_environment() {
                Ok(binding) => binding.ensure_current().await.ok(),
                Err(_) => None,
            };
            if let Some(binding) =
                renewed.filter(|binding| binding.company_id == self.config.company_id)
            {
                response = http
                    .get(&url)
                    .bearer_auth(&binding.api_bearer_token)
                    .header(super::PRINCIPAL_TOKEN_HEADER, &binding.principal_token)
                    .send()
                    .await
                    .map_err(|_| "Company OS connection is unavailable".to_owned())?;
            }
        }
        // Never echo URLs, headers, response bodies or transport diagnostics.
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err("Company OS access is required to read this record".into()),
            404 => return Err("This record is no longer available in this company".into()),
            _ => return Err("Company OS could not load this record. Try again".into()),
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RECORD_BYTES as u64)
        {
            return Err("This record is too large for the desktop reader".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Company OS could not finish reading this record".to_owned())?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_RECORD_BYTES {
                return Err("This record is too large for the desktop reader".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| INVALID_RECORD.into())
    }

    pub(super) async fn read_company_identity(&self) -> Result<CompanyIdentity, String> {
        let company_id = record_uuid(&self.config.company_id)
            .map_err(|_| "Company OS company binding is invalid".to_owned())?;
        let value = self
            .read_record(self.global_url(&format!("companies/{company_id}")))
            .await?;
        identity_projection(&value, company_id)
    }

    pub(super) async fn read_task_detail(
        &self,
        task_id: &str,
    ) -> Result<CompanyTaskDetail, String> {
        let task_id = record_uuid(task_id).map_err(str::to_owned)?;
        let company_id = record_uuid(&self.config.company_id)
            .map_err(|_| "Company OS company binding is invalid".to_owned())?;
        let value = self
            .read_record(self.global_url(&format!("companies/{company_id}/tasks/{task_id}")))
            .await?;
        task_projection(&value, company_id, task_id)
    }
}

fn required_id(value: &Value, field: &str) -> Result<uuid::Uuid, String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| INVALID_RECORD.to_owned())
        .and_then(|id| record_uuid(id).map_err(|_| INVALID_RECORD.to_owned()))
}

fn identity_projection(value: &Value, company_id: uuid::Uuid) -> Result<CompanyIdentity, String> {
    let company = value
        .get("company")
        .filter(|row| row.is_object())
        .ok_or_else(|| INVALID_RECORD.to_owned())?;
    if required_id(company, "id")? != company_id {
        return Err(SCOPE_MISMATCH.into());
    }
    let name = company
        .get("display_name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| INVALID_RECORD.to_owned())?;
    Ok(CompanyIdentity {
        company_id: company_id.to_string(),
        display_name: public_record_text(name, 160, false).0,
    })
}

fn task_projection(
    value: &Value,
    company_id: uuid::Uuid,
    task_id: uuid::Uuid,
) -> Result<CompanyTaskDetail, String> {
    let task = value
        .get("task")
        .filter(|row| row.is_object())
        .ok_or_else(|| INVALID_RECORD.to_owned())?;
    if required_id(task, "company_id")? != company_id || required_id(task, "id")? != task_id {
        return Err(SCOPE_MISMATCH.into());
    }
    let specification = task
        .get("specification")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(|text| public_record_text(text, MAX_SPEC_CHARS, true));
    let specification_truncated = specification
        .as_ref()
        .is_some_and(|(_, truncated)| *truncated);
    let run = match task.get("run").filter(|run| !run.is_null()) {
        Some(run) if run.is_object() => Some(CompanyTaskRunSummary {
            run_id: match run.get("run_id").filter(|id| !id.is_null()) {
                Some(_) => Some(required_id(run, "run_id")?.to_string()),
                None => None,
            },
            status: known_state(run.get("status").and_then(Value::as_str), true),
            updated_at: timestamp(run, "updated_at")?,
            finished_at: timestamp(run, "finished_at")?,
        }),
        Some(_) => return Err(INVALID_RECORD.into()),
        None => None,
    };
    Ok(CompanyTaskDetail {
        schema: COMPANY_TASK_DETAIL_SCHEMA.into(),
        company_id: company_id.to_string(),
        task_id: task_id.to_string(),
        display_number: task
            .get("display_number")
            .and_then(Value::as_u64)
            .and_then(|number| u32::try_from(number).ok())
            .filter(|number| *number > 0),
        title: task
            .get("title")
            .and_then(Value::as_str)
            .filter(|title| !title.trim().is_empty())
            .map(|title| public_record_text(title, 320, false).0)
            .unwrap_or_else(|| "Untitled task".into()),
        specification: specification.map(|(text, _)| text),
        specification_truncated,
        owner: task
            .get("owner_persona")
            .and_then(Value::as_str)
            .filter(|owner| !owner.trim().is_empty())
            .map(|owner| public_record_text(owner, 160, false).0),
        state: known_state(task.get("state").and_then(Value::as_str), false),
        requires_human: task
            .get("requires_human")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        due_at: timestamp(task, "due_at")?,
        run,
    })
}

fn timestamp(value: &Value, key: &str) -> Result<Option<String>, String> {
    value
        .get(key)
        .filter(|value| !value.is_null())
        .map(|value| {
            value
                .as_str()
                .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                .map(|date| date.with_timezone(&Utc).to_rfc3339())
                .ok_or_else(|| INVALID_RECORD.to_owned())
        })
        .transpose()
}

/// Unknown state strings never become success labels (or free-text channels).
fn known_state(state: Option<&str>, run: bool) -> String {
    let state = state.unwrap_or("unknown").to_ascii_lowercase();
    let known = if run {
        matches!(
            state.as_str(),
            "queued"
                | "pending"
                | "starting"
                | "running"
                | "success"
                | "succeeded"
                | "completed"
                | "failed"
                | "error"
                | "cancelled"
                | "canceled"
                | "paused"
                | "parked"
                | "blocked"
                | "requires_human"
                | "timeout"
                | "timed_out"
                | "settlement_pending"
                | "reclaimed"
                | "abandoned"
        )
    } else {
        matches!(
            state.as_str(),
            "open"
                | "queued"
                | "pending"
                | "waiting_admin"
                | "close_pending"
                | "closed"
                | "active"
                | "in_progress"
                | "blocked"
                | "requires_human"
                | "paused"
                | "parked"
                | "done"
                | "completed"
                | "complete"
                | "cancelled"
                | "canceled"
                | "failed"
                | "error"
        )
    };
    if known { state } else { "unknown".into() }
}

/// Reuse Company OS redaction, also rejecting credential-shaped material and
/// control characters in user-authored record fields. Redact the whole field
/// for a secret: a multiline key must not leak its continuation lines.
pub(super) fn public_record_text(text: &str, limit: usize, multiline: bool) -> (String, bool) {
    let lower = text.to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let sensitive = [
        "bearer ",
        "authorization:",
        "authorization=",
        "-----begin",
        "private reasoning",
        "chain of thought",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
        || lower
            .split(|character: char| {
                !character.is_ascii_alphanumeric() && !matches!(character, '-' | '_' | '.')
            })
            .any(|word| {
                [
                    "sk-",
                    "sk_live_",
                    "sk_test_",
                    "ghp_",
                    "gho_",
                    "github_pat_",
                    "xoxb-",
                    "xoxp-",
                ]
                .iter()
                .any(|prefix| word.starts_with(prefix))
                    || (word.starts_with("eyj") && word.matches('.').count() == 2)
            })
        || [
            "password",
            "secret",
            "client_secret",
            "client-secret",
            "access_token",
            "access-token",
            "refresh_token",
            "refresh-token",
            "api_key",
            "api-key",
            "apikey",
            "token",
        ]
        .iter()
        .any(|key| {
            [
                format!("{key}="),
                format!("{key}:"),
                format!("\"{key}\":"),
                format!("'{key}':"),
            ]
            .iter()
            .any(|marker| compact.contains(marker))
        });
    if sensitive {
        return (HIDDEN.into(), false);
    }
    let clean: String = text.chars().filter(|character| {
        (!character.is_control() || (multiline && matches!(*character, '\n' | '\t')))
            && !matches!(*character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200b}' | '\u{feff}')
    }).collect();
    let clean = if multiline {
        clean.trim().to_owned()
    } else {
        clean.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let truncated = clean.chars().count() > limit;
    let mut bounded = sanitize_public_text(&clean.chars().take(limit).collect::<String>());
    if truncated && !multiline {
        bounded.push('…');
    }
    (bounded, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::company_surfaces::{CompanySurfacesConfig, CompanySurfacesRpc};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use zeron_rpc::{RpcError, RpcReply, RpcService, methods};

    const COMPANY: &str = "00000000-0000-0000-0000-000000000001";
    const TASK: &str = "00000000-0000-0000-0000-000000000002";
    const OTHER: &str = "00000000-0000-0000-0000-000000000003";

    fn task_record() -> Value {
        serde_json::json!({"task": {
            "id": TASK, "company_id": COMPANY, "display_number": 46,
            "title": "Prepare the monthly owner report",
            "specification": "Summarize rent collection.\nInclude outstanding maintenance.",
            "owner_persona": "Velora Chief of Staff", "state": "in_progress",
            "requires_human": true, "due_at": "2026-09-10T17:00:00-04:00",
            "workspace_attachment_paths": ["/private/internal/tenant-documents"],
            "capability_refs": [{"secret": "not-public"}],
            "run": {"run_id": OTHER, "status": "running", "updated_at": "2026-09-07T01:00:00Z",
                "finished_at": null, "log_tail": "private-execution-log",
                "tool_calls": [{"token": "private-tool-payload"}]}
        }})
    }

    // Both sides are awaited together: there are no detached fixture tasks.
    async fn fixture_read(
        method: &str,
        params: Value,
        body: Value,
        status: u16,
    ) -> (Result<RpcReply, RpcError>, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: format!("http://{address}"),
            company_id: COMPANY.into(),
            api_bearer_token: Some("fixture-bearer".into()),
            principal_token: Some("fixture-principal".into()),
        });
        let server = async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(
                    count > 0 && request.len() < 16_384,
                    "fixture request did not finish"
                );
                request.extend_from_slice(&buffer[..count]);
            }
            let body = body.to_string();
            socket.write_all(format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            String::from_utf8(request).unwrap()
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(rpc.handle(method, params), server)
        })
        .await
        .expect("record fixture timed out")
    }

    #[tokio::test]
    async fn task_record_rpc_uses_scoped_authenticated_route_and_omits_private_payloads() {
        let (result, request) = fixture_read(
            methods::READ_COMPANY_TASK_DETAIL,
            serde_json::json!({"taskId": TASK}),
            task_record(),
            200,
        )
        .await;
        let RpcReply::Value(value) = result.unwrap() else {
            panic!("expected unary task record")
        };
        assert!(request.starts_with(&format!(
            "GET /api/company/companies/{COMPANY}/tasks/{TASK} HTTP/1.1\r\n"
        )));
        let headers = request.to_ascii_lowercase();
        assert!(headers.contains("authorization: bearer fixture-bearer\r\n"));
        assert!(headers.contains("x-hsm-principal-token: fixture-principal\r\n"));
        let detail: CompanyTaskDetail = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(detail.owner.as_deref(), Some("Velora Chief of Staff"));
        assert_eq!(detail.due_at.as_deref(), Some("2026-09-10T21:00:00+00:00"));
        assert_eq!(detail.run.unwrap().status, "running");
        for private in [
            "log_tail",
            "private-execution-log",
            "private-tool-payload",
            "capability_refs",
            "/private/internal/",
        ] {
            assert!(
                !value.to_string().contains(private),
                "private field crossed: {private}"
            );
        }
    }

    #[tokio::test]
    async fn company_identity_rpc_is_exact_and_does_not_expose_settings() {
        let (result, request) = fixture_read(methods::READ_COMPANY_IDENTITY, serde_json::json!({}), serde_json::json!({"company": {
            "id": COMPANY, "display_name": "Gestion Velora", "webhook_url": "https://private.invalid/?token=secret",
            "hsmii_home": "/private/company", "context_markdown": "private context"
        }}), 200).await;
        let RpcReply::Value(value) = result.unwrap() else {
            panic!("expected unary company identity")
        };
        assert_eq!(
            value,
            serde_json::json!({"companyId": COMPANY, "displayName": "Gestion Velora"})
        );
        assert!(request.starts_with(&format!(
            "GET /api/company/companies/{COMPANY} HTTP/1.1\r\n"
        )));
    }

    #[tokio::test]
    async fn record_rpc_rejects_foreign_company_and_wrong_task() {
        for field in ["company_id", "id"] {
            let mut body = task_record();
            body["task"][field] = serde_json::json!(OTHER);
            let (result, _) = fixture_read(
                methods::READ_COMPANY_TASK_DETAIL,
                serde_json::json!({"taskId": TASK}),
                body,
                200,
            )
            .await;
            assert!(
                matches!(result, Err(RpcError::Failed(message)) if message == SCOPE_MISMATCH),
                "must reject mismatched {field}"
            );
        }
        let (result, _) = fixture_read(
            methods::READ_COMPANY_IDENTITY,
            serde_json::json!({}),
            serde_json::json!({"company": {"id": OTHER, "display_name": "Another company"}}),
            200,
        )
        .await;
        assert!(matches!(result, Err(RpcError::Failed(message)) if message == SCOPE_MISMATCH));
    }

    #[tokio::test]
    async fn record_rpc_rejects_path_injection_and_company_overrides_before_network() {
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: "invalid:must-not-be-called".into(),
            company_id: COMPANY.into(),
            api_bearer_token: None,
            principal_token: None,
        });
        for task_id in [
            "",
            "../tasks",
            "00000000000000000000000000000002",
            "00000000-0000-0000-0000-000000000000",
            "00000000-0000-0000-0000-000000000002?company=other",
            " 00000000-0000-0000-0000-000000000002",
        ] {
            let result = rpc
                .handle(
                    methods::READ_COMPANY_TASK_DETAIL,
                    serde_json::json!({"taskId": task_id}),
                )
                .await;
            assert!(
                matches!(result, Err(RpcError::BadParams(_))),
                "accepted malformed task id"
            );
        }
        for (method, params) in [
            (
                methods::READ_COMPANY_TASK_DETAIL,
                serde_json::json!({"taskId": TASK, "companyId": OTHER}),
            ),
            (
                methods::READ_COMPANY_IDENTITY,
                serde_json::json!({"companyId": OTHER}),
            ),
        ] {
            assert!(matches!(
                rpc.handle(method, params).await,
                Err(RpcError::BadParams(_))
            ));
        }
    }

    #[test]
    fn task_record_redacts_credentials_bounds_prose_and_keeps_unknown_states_unknown() {
        let mut body = task_record();
        body["task"]["specification"] =
            serde_json::json!("Company password = sensitive-value\ncontinuation-secret");
        body["task"]["owner_persona"] = serde_json::json!("Authorization: Bearer sensitive-value");
        body["task"]["state"] = serde_json::json!("future-state");
        body["task"]["run"]["status"] = serde_json::json!("future-run-state");
        let detail = task_projection(
            &body,
            record_uuid(COMPANY).unwrap(),
            record_uuid(TASK).unwrap(),
        )
        .unwrap();
        assert_eq!(detail.specification.as_deref(), Some(HIDDEN));
        assert_eq!(detail.owner.as_deref(), Some(HIDDEN));
        assert_eq!(detail.state, "unknown");
        assert_eq!(detail.run.unwrap().status, "unknown");
        body["task"]["specification"] = serde_json::json!("é".repeat(MAX_SPEC_CHARS + 10));
        let detail = task_projection(
            &body,
            record_uuid(COMPANY).unwrap(),
            record_uuid(TASK).unwrap(),
        )
        .unwrap();
        assert!(detail.specification_truncated);
        assert_eq!(
            detail.specification.unwrap().chars().count(),
            MAX_SPEC_CHARS
        );
    }

    #[tokio::test]
    async fn record_rpc_preserves_company_task_review_and_terminal_states() {
        for state in ["waiting_admin", "close_pending", "closed"] {
            let mut body = task_record();
            body["task"]["state"] = serde_json::json!(state);
            let (result, _) = fixture_read(
                methods::READ_COMPANY_TASK_DETAIL,
                serde_json::json!({"taskId": TASK}),
                body,
                200,
            )
            .await;
            let RpcReply::Value(value) = result.unwrap() else {
                panic!("expected task record");
            };
            assert_eq!(
                value["state"], state,
                "canonical task state must survive the desktop read"
            );
        }
    }

    #[tokio::test]
    async fn record_rpc_errors_never_echo_server_diagnostics() {
        let (result, _) = fixture_read(
            methods::READ_COMPANY_TASK_DETAIL,
            serde_json::json!({"taskId": TASK}),
            serde_json::json!({"error": "private database path; token=secret"}),
            403,
        )
        .await;
        assert!(
            matches!(result, Err(RpcError::Failed(message)) if message == "Company OS access is required to read this record")
        );
    }
}
