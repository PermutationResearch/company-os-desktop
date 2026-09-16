use super::super::{CompanySurfacesConfig, CompanySurfacesRpc};
use super::*;
use serde_json::json;
use std::{
    collections::VecDeque,
    future::Future,
    sync::{Arc, Mutex},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) const COMPANY: &str = "00000000-0000-0000-0000-000000000001";
pub(super) const AGENT: &str = "00000000-0000-0000-0000-000000000002";

#[derive(Default)]
pub(super) struct State {
    pub sessions: Vec<Value>,
    pub skills: Vec<Value>,
    pub agents: Vec<Value>,
    pub completions: VecDeque<Value>,
    pub requests: Vec<(String, String, Value)>,
    pub library_body: String,
    pub library_slug: String,
    pub lose_create: bool,
}

pub(super) async fn run<F, Fut>(initial: State, test: F)
where
    F: FnOnce(CompanySurfacesRpc, Arc<Mutex<State>>) -> Fut,
    Fut: Future<Output = ()>,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = CompanySurfacesConfig {
        api_base: format!("http://{}", listener.local_addr().unwrap()),
        company_id: COMPANY.into(),
        api_bearer_token: Some("fixture".into()),
        principal_token: Some("fixture".into()),
    };
    let state = Arc::new(Mutex::new(initial));
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let client = async {
        test(CompanySurfacesRpc::new(config), state.clone()).await;
        drop(stop);
    };
    let server = async {
        loop {
            let accepted = tokio::select! {result=listener.accept()=>result,_=&mut stopped=>break};
            let (mut socket, _) = accepted.unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 4096];
            let end = loop {
                let n = socket.read(&mut buffer).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buffer[..n]);
                if let Some(i) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let header = String::from_utf8(bytes[..end].to_vec()).unwrap();
            let lower = header.to_lowercase();
            assert!(lower.contains("authorization: bearer fixture\r\n"));
            assert!(lower.contains("x-hsm-principal-token: fixture\r\n"));
            let length = lower
                .lines()
                .find_map(|v| {
                    v.strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            while bytes.len() < end + length {
                let n = socket.read(&mut buffer).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buffer[..n]);
            }
            let body = if length == 0 {
                Value::Null
            } else {
                serde_json::from_slice(&bytes[end..end + length]).unwrap()
            };
            let mut request = header.lines().next().unwrap().split_whitespace();
            let method = request.next().unwrap();
            let path = request
                .next()
                .unwrap()
                .strip_prefix(&format!("/api/company/companies/{COMPANY}/"))
                .unwrap();
            let (status, response) = respond(&mut state.lock().unwrap(), method, path, body);
            let body = response.to_string();
            socket.write_all(format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(25), async {
        tokio::join!(client, server);
    })
    .await
    .expect("all HTTP fixture work is owned and joined");
}

fn respond(state: &mut State, method: &str, path: &str, body: Value) -> (u16, Value) {
    state
        .requests
        .push((method.into(), path.into(), body.clone()));
    let response = match (method, path) {
        ("GET", "company-skills") => json!({"skills":state.skills}),
        ("GET", "skills/library") => {
            let slug = if state.library_slug.is_empty() {
                "summarize-work"
            } else {
                &state.library_slug
            };
            json!({"company_id":COMPANY,"agent_builder_contract":"hsm.agent_builder.v1","skills":if state.library_body.is_empty(){vec![]}else{vec![json!({"slug":slug,"name":"Summarize work","description":"Prepare a concise work summary","content_sha256":hash(&state.library_body)})]}})
        }
        ("GET", path) if path.starts_with("skills/library/entry?slug=") => {
            let slug = if state.library_slug.is_empty() {
                "summarize-work"
            } else {
                &state.library_slug
            };
            assert_eq!(
                path,
                format!(
                    "skills/library/entry?slug={}",
                    super::super::urlencoding(slug)
                )
            );
            json!({"company_id":COMPANY,"skill":{"slug":slug,"body":state.library_body}})
        }
        ("GET", "connectors/catalog") => json!({"connectors":[],"summary":{}}),
        ("GET", "connector-accounts") => json!({"accounts":[]}),
        ("GET", "agents?limit=500&offset=0") => json!({"agents":state.agents}),
        ("GET", "thread-sessions") => json!({"sessions":state.sessions}),
        ("PUT", "thread-sessions") => {
            let index = state
                .sessions
                .iter()
                .position(|v| v["session_key"] == body["session_key"]);
            let revision = index
                .and_then(|i| {
                    state.sessions[i]
                        .pointer("/state/revision")
                        .and_then(Value::as_u64)
                })
                .unwrap_or(0);
            if body["expected_state_revision"] != revision
                || body["state"]["revision"] != revision + 1
            {
                return (409, json!({"reason_code":"stale_thread_session_revision"}));
            }
            let mut row = body;
            row["company_id"] = json!(COMPANY);
            if let Some(i) = index {
                state.sessions.remove(i);
            }
            state.sessions.insert(0, row.clone());
            json!({"session":row})
        }
        ("GET", "models/active") => json!({"active_model":"openai/fixture-model"}),
        ("POST", "runtime/v1/chat/completions") => {
            assert!(
                body.get("tools").is_none(),
                "designer and preview must not execute tools"
            );
            assert_eq!(
                body["host_model_binding"]["effective_model"],
                "openai/fixture-model"
            );
            json!({"choices":[{"finish_reason":"stop","message":{"content":state.completions.pop_front().expect("unexpected model call").to_string()}}]})
        }
        ("POST", "skills/agentskills/import") => {
            assert_eq!(
                body["overwrite"], false,
                "reviewed imports cannot overwrite existing skills"
            );
            for item in body["skills"].as_array().unwrap() {
                if !state.skills.iter().any(|s| s["slug"] == item["slug"]) {
                    let mut row = item.clone();
                    row["company_id"] = json!(COMPANY);
                    row["body"] = json!(text(item, "body").trim());
                    row["lifecycle"] = json!("imported");
                    state.skills.push(row);
                }
            }
            json!({"imported":body["skills"].as_array().unwrap().len()})
        }
        ("POST", "agents") => {
            let mut row = body;
            row["id"] = json!(AGENT);
            row["company_id"] = json!(COMPANY);
            row["updated_at"] = json!("v1");
            row["adapter_config"]["paperclip"] = json!({"skills":row["skill_refs"]});
            state.agents.push(row.clone());
            if state.lose_create {
                state.lose_create = false;
                return (503, json!({"error":"uncertain create fixture"}));
            }
            json!({"agent":row})
        }
        ("PATCH", p) if p == format!("agents/{AGENT}") => {
            let row = state.agents.iter_mut().find(|r| r["id"] == AGENT).unwrap();
            if row["updated_at"] != body["expected_updated_at"] {
                return (409, json!({"reason_code":"stale_agent_revision"}));
            }
            for key in [
                "title",
                "briefing",
                "reports_to",
                "budget_monthly_cents",
                "status",
            ] {
                row[key] = body[key].clone();
            }
            row["adapter_config"]["paperclip"] = json!({"skills":body["skill_refs"]});
            row["updated_at"] = json!("v2");
            json!({"agent":row})
        }
        _ => panic!("unexpected builder HTTP operation {method} {path}"),
    };
    (200, response)
}

pub(super) async fn call<T: serde::Serialize>(
    rpc: &CompanySurfacesRpc,
    method: &str,
    params: T,
) -> Result<AgentBuilderContext, RpcError> {
    match rpc
        .handle(method, serde_json::to_value(params).unwrap())
        .await?
    {
        RpcReply::Value(value) => Ok(serde_json::from_value(value).unwrap()),
        _ => panic!("builder RPC must be unary"),
    }
}
pub(super) fn edit(ctx: &AgentBuilderContext) -> AgentBuilderEditParams {
    AgentBuilderEditParams {
        agent_id: ctx.session.agent_id.clone(),
        session_id: ctx.session.session_id.clone(),
        revision: ctx.session.revision,
        draft: ctx.session.draft.clone(),
        unsent: ctx.session.unsent.clone(),
    }
}
pub(super) fn read() -> ReadAgentBuilderParams {
    ReadAgentBuilderParams {
        agent_id: None,
        start_fresh: false,
    }
}
pub(super) fn blueprint() -> AgentBlueprint {
    AgentBlueprint {
        name: "work-assistant".into(),
        title: "Work assistant".into(),
        instructions: "Prepare drafts from supplied data. Ask before sending.".into(),
        outcomes: vec!["A concise daily summary".into()],
        boundaries: vec!["Ask when required data is missing".into()],
        skill_refs: vec![],
        new_skills: vec![],
        account_needs: vec![],
        budget_monthly_cents: None,
        reports_to: None,
    }
}
