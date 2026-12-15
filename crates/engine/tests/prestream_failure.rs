//! A harness failure before it returns an event stream must still become a
//! durable assistant error entry. Publishing only to the transient session
//! hub leaves the user's prompt looking unanswered after admission/spawn
//! failures (the Company OS HTTP-500 incident).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;

use zeron_doc::{MessagePart, MessageRole, MessageStatus, SessionCommandPayload};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::{
    AgentEvent, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel, SteeringMode,
};

const CHAT: &str = "chat-prestream-failure";
const FAILURE: &str = "Company OS run admission returned HTTP 500";

struct AdmissionFailureHarness;

#[async_trait]
impl Harness for AdmissionFailureHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }

    fn display_name(&self) -> &str {
        "Admission failure"
    }

    fn supports_steering(&self) -> bool {
        false
    }

    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }

    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[ReasoningLevel::Medium]
    }

    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(Vec::new())
    }

    async fn run(
        &self,
        _request: RunRequest,
        _controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        Err(HarnessError::Protocol(FAILURE.into()))
    }
}

async fn wait_for_run_to_settle(core: &EngineCore) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let entries = core
            .doc_host
            .open(CHAT)
            .expect("open chat")
            .doc()
            .read_entries()
            .expect("read entries");
        if entries.iter().any(|entry| entry.role == MessageRole::User)
            && core.sessions.watch_sessions().borrow().is_empty()
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for failed run to settle"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn prestream_harness_failure_is_persisted_as_visible_assistant_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(AdmissionFailureHarness));
    let core = EngineCore::assemble(
        &tmp.path().join("data"),
        Arc::new(registry),
        HarnessId::Mock,
        None,
    )
    .expect("engine core assembles");

    let client = zeron_rpc::memory_client(core.rpc_service());
    client
        .call(
            zeron_rpc::methods::MUTATE,
            serde_json::json!({
                "op": "createChat",
                "chatId": CHAT,
                "deviceId": core.device_id,
            }),
        )
        .await
        .expect("create chat");
    core.workspace
        .rename_chat(CHAT, "Pre-titled")
        .expect("avoid title harness request");

    core.doc_host
        .queue_command(
            CHAT,
            SessionCommandPayload::Run {
                request: RunRequest {
                    prompt: "show me the policy".into(),
                    harness: None,
                    model: None,
                    reasoning: None,
                    model_options: Default::default(),
                    cwd: "~".into(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    auto_approve: true,
                    attachments: Vec::new(),
                    resume: None,
                    worktree: None,
                    execution_ceiling: None,
                    mcp: None,
                },
                message_id: "prompt-1".into(),
            },
        )
        .expect("queue run");
    wait_for_run_to_settle(&core).await;

    let entries = core
        .doc_host
        .open(CHAT)
        .expect("open chat")
        .doc()
        .read_entries()
        .expect("read entries");
    let assistant = entries
        .iter()
        .find(|entry| entry.role == MessageRole::Assistant)
        .expect("pre-stream failure must create an assistant entry");
    assert_eq!(assistant.status, Some(MessageStatus::Complete));
    assert!(assistant.parts.iter().any(|part| {
        matches!(part, MessagePart::Error { message, .. } if message.contains(FAILURE))
    }));
}
