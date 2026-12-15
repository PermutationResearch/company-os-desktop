//! Real host event loop with synthetic external HTTP and ACP processes.
#![cfg(unix)]

use base64::Engine as _;
use company_os_run_capability::{GrantRequest, issue};
use futures::{FutureExt, StreamExt};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{mpsc, oneshot},
};
use uuid::Uuid;
use zeron_harness::{AcpHarness, CancellationToken, Harness, RunControls, SteerMessage};
use zeron_proto::{AgentEvent, DoneStatus, HarnessId, RunRequest, SandboxLevel};

const COMPANY: &str = "00000000-0000-4000-8000-000000000011";
const RUN: &str = "00000000-0000-4000-8000-000000000012";
const MODEL: &str = "claude-fable-5";
const KEY: [u8; 32] = [53; 32];

struct Environment(Vec<(&'static str, Option<std::ffi::OsString>)>);
impl Environment {
    fn set(values: Vec<(&'static str, String)>) -> Self {
        // This integration binary has one test. Child processes inherit its
        // synthetic authority; no shared lib-test process is modified.
        let saved = values
            .iter()
            .map(|(key, _)| (*key, std::env::var_os(key)))
            .collect();
        for (key, value) in values {
            unsafe {
                std::env::set_var(key, value);
            }
        }
        Self(saved)
    }
}
impl Drop for Environment {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

fn records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

async fn request(stream: &mut tokio::net::TcpStream) -> (String, String, Value) {
    let mut bytes = Vec::new();
    let end = loop {
        let mut buffer = [0; 4096];
        let count = stream.read(&mut buffer).await.unwrap();
        assert!(count > 0);
        bytes.extend_from_slice(&buffer[..count]);
        if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let headers = String::from_utf8_lossy(&bytes[..end]);
    let length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    let mut parts = headers.lines().next().unwrap().split_whitespace();
    let method = parts.next().unwrap().to_owned();
    let path = parts.next().unwrap().to_owned();
    while bytes.len() < end + length {
        let mut buffer = [0; 4096];
        let count = stream.read(&mut buffer).await.unwrap();
        assert!(count > 0);
        bytes.extend_from_slice(&buffer[..count]);
    }
    let body = if length == 0 {
        Value::Null
    } else {
        serde_json::from_slice(&bytes[end..end + length]).unwrap()
    };
    (method, path, body)
}

#[tokio::test]
async fn governed_in_place_turn_renews_idle_authority_without_restarting_provider() {
    use std::os::unix::fs::PermissionsExt;
    let temporary = tempfile::tempdir().unwrap();
    let broker = temporary.path().join("company-os-provider-broker");
    std::fs::write(&broker, include_str!("fixtures/fake-renewal-broker.py")).unwrap();
    std::fs::set_permissions(&broker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let binding = temporary.path().join("binding.env");
    std::fs::write(
        &binding,
        format!("HSM_COMPANY_ID={COMPANY}\nHSM_PRINCIPAL_TOKEN=synthetic-worker-token\n"),
    )
    .unwrap();
    std::fs::set_permissions(&binding, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let _environment = Environment::set(vec![
        (
            "HSM_COMPANY_OS_BINDING_FILE",
            binding.to_string_lossy().into_owned(),
        ),
        ("HSM_COMPANY_API_BASE", api),
        ("HSM_COMPANY_API_BEARER_TOKEN", "synthetic-api-token".into()),
        (
            "HSM_RUN_CAPABILITY_VERIFYING_KEY",
            format!(
                "base64:{}",
                base64::engine::general_purpose::STANDARD.encode(
                    company_os_run_capability::verifying_key_from_signing_key(&KEY).unwrap()
                )
            ),
        ),
    ]);
    let admissions = Arc::new(Mutex::new(Vec::<Value>::new()));
    let recorded = admissions.clone();
    let workspace = temporary.path().to_string_lossy().into_owned();
    let server_workspace = workspace.clone();
    let stop_server = CancellationToken::new();
    let server_stop = stop_server.clone();
    let server = tokio::spawn(async move {
        let mut original: Option<Value> = None;
        loop {
            let accepted = tokio::select! { _ = server_stop.cancelled() => break, accepted = listener.accept() => accepted.unwrap() };
            let (mut stream, _) = accepted;
            let (method, path, body) = request(&mut stream).await;
            let response = if (method == "HEAD" && path == "/") || path == "/api/company/health" {
                json!({"ok":true})
            } else if path.ends_with("/principal-session") {
                json!({"company_id":COMPANY,"principal":"synthetic-worker","role":"worker","principal_kind":"company_agent"})
            } else if path.ends_with("/runtime-policy/active") {
                json!({})
            } else if method == "GET" && path.ends_with(COMPANY) {
                json!({"company":{"id":COMPANY,"display_name":"Synthetic renewal company"}})
            } else if method == "POST" && path.ends_with("/agent-runs") {
                let idempotent = original.is_some();
                if idempotent {
                    assert_eq!(
                        body["external_run_id"],
                        original.as_ref().unwrap()["external_run_id"]
                    );
                    assert!(body.get("meta").is_none());
                } else {
                    original = Some(body.clone());
                }
                recorded.lock().unwrap().push(body);
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64;
                let grant = issue(
                    &KEY,
                    GrantRequest {
                        company_id: Uuid::parse_str(COMPANY).unwrap(),
                        principal: "synthetic-worker".into(),
                        role: "worker".into(),
                        run_id: Uuid::parse_str(RUN).unwrap(),
                        task_id: None,
                        provider: "claude-code".into(),
                        model: MODEL.into(),
                        workspace_roots: vec![server_workspace.clone()],
                        policy_version: None,
                        allow_subagents: false,
                        budget_monthly_cents: None,
                        guardrail_contract_digest: None,
                        issued_at_unix: now,
                        expires_at_unix: now + if idempotent { 900 } else { 124 },
                    },
                )
                .unwrap();
                json!({"idempotent":idempotent,"run":{"id":RUN},"run_capability_grant":grant})
            } else if method == "POST" && path.ends_with("/execution-events")
                || method == "PATCH" && path.ends_with(RUN)
            {
                json!({"ok":true})
            } else {
                panic!("unexpected synthetic Company OS request {method} {path}");
            };
            let bytes = serde_json::to_vec(&response).unwrap();
            stream.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",bytes.len()).as_bytes()).await.unwrap();
            stream.write_all(&bytes).await.unwrap();
        }
    });
    let (steer, steering) = mpsc::channel(8);
    let interrupt = CancellationToken::new();
    let controls = RunControls {
        realtime: None,
        execution_lease: None,
        steering,
        interrupt: interrupt.clone(),
        turn: Default::default(),
        request_input: Box::new(|_| {
            let (sender, receiver) = oneshot::channel();
            let _ = sender.send(Vec::new());
            receiver
        }),
    };
    let harness = AcpHarness::governed(HarnessId::ClaudeCode)
        .unwrap()
        .with_executable(&broker)
        .with_graces(Duration::from_millis(50), Duration::from_millis(50));
    let run_request = RunRequest {
        execution_ceiling: None,
        mcp: None,
        prompt: "First synthetic renewal turn".into(),
        harness: None,
        model: Some(MODEL.into()),
        reasoning: None,
        model_options: Default::default(),
        cwd: workspace,
        sandbox: SandboxLevel::WorkspaceWrite,
        auto_approve: true,
        attachments: Vec::new(),
        worktree: None,
        resume: None,
    };
    let started =
        tokio::time::timeout(Duration::from_secs(15), harness.run(run_request, controls)).await;
    let mut events = match started {
        Ok(Ok(events)) => events,
        failure => {
            interrupt.cancel();
            stop_server.cancel();
            server.await.unwrap();
            panic!(
                "synthetic governed run did not start: {}",
                match failure {
                    Ok(Err(error)) => error.to_string(),
                    Err(error) => error.to_string(),
                    Ok(Ok(_)) => unreachable!(),
                }
            );
        }
    };
    let outcome = tokio::time::timeout(
        Duration::from_secs(12),
        std::panic::AssertUnwindSafe(async {
            let mut completed = 0;
            let mut text = String::new();
            while let Some(event) = events.next().await {
                let event = event.expect("provider event");
                assert!(
                    !matches!(&event, AgentEvent::Error { .. }),
                    "unexpected provider error: {event:?}"
                );
                if let AgentEvent::TextDelta { text: delta } = &event {
                    text.push_str(delta);
                }
                if let AgentEvent::Done { status, .. } = event {
                    assert_eq!(status, DoneStatus::Completed);
                    completed += 1;
                    if completed == 1 {
                        break;
                    }
                }
            }
            assert_eq!(completed, 1);
            let log = temporary.path().join("provider.jsonl");
            let initial = records(&log)
                .into_iter()
                .find(|record| record["event"] == "prompt")
                .unwrap();
            let grant_path = initial["grant_path"].as_str().unwrap();
            // Only the public host timer can replace the private broker file.
            loop {
                let file: Value =
                    serde_json::from_slice(&std::fs::read(grant_path).unwrap()).unwrap();
                let claims: Value = serde_json::from_slice(
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .decode(file["payload"].as_str().unwrap())
                        .unwrap(),
                )
                .unwrap();
                if claims["grant_id"] != initial["grant_id"] {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            steer
                .send(SteerMessage::text("Second synthetic renewal turn"))
                .await
                .unwrap();
            while let Some(event) = events.next().await {
                let event = event.unwrap();
                assert!(
                    !matches!(&event, AgentEvent::Error { .. }),
                    "unexpected second-turn error: {event:?}"
                );
                if let AgentEvent::TextDelta { text: delta } = &event {
                    text.push_str(delta);
                }
                if let AgentEvent::Done { status, .. } = event {
                    assert_eq!(status, DoneStatus::Completed);
                    completed += 1;
                    break;
                }
            }
            assert_eq!(completed, 2);
            assert!(
                text.contains("renewal-output-1") && text.contains("renewal-output-2"),
                "both actual provider replies must reach the public event stream: {text}"
            );
            let prompts: Vec<Value> = records(&log)
                .into_iter()
                .filter(|record| record["event"] == "prompt")
                .collect();
            assert_eq!(
                prompts.len(),
                2,
                "renewal must not start an extra model turn"
            );
            assert_eq!(prompts[0]["pid"], prompts[1]["pid"]);
            assert_eq!(prompts[0]["session"], prompts[1]["session"]);
            assert_eq!(prompts[0]["model"], prompts[1]["model"]);
            assert_eq!(prompts[0]["run_id"], prompts[1]["run_id"]);
            assert_ne!(
                prompts[0]["grant_id"], prompts[1]["grant_id"],
                "the second prompt must read fresh signed authority"
            );
            assert_eq!(admissions.lock().unwrap().len(), 2);
            (log, grant_path.to_owned())
        })
        .catch_unwind(),
    )
    .await;
    // Always own and join external work, including a red regression run.
    interrupt.cancel();
    drop(steer);
    let shutdown = tokio::time::timeout(Duration::from_secs(5), async {
        while events.next().await.is_some() {}
    })
    .await;
    drop(events);
    stop_server.cancel();
    server.await.unwrap();
    shutdown.expect("provider event loop joins shutdown");
    let (log, grant_path) = outcome
        .expect("idle timer must renew before the second in-place turn")
        .expect("observable renewal assertions failed");
    let final_records = records(&log);
    assert_eq!(
        final_records
            .iter()
            .filter(|record| record["event"] == "start")
            .count(),
        1
    );
    assert!(
        final_records
            .iter()
            .any(|record| record["event"] == "shutdown")
    );
    assert!(
        !Path::new(&grant_path).exists(),
        "private run authority is removed only after session shutdown"
    );
}
