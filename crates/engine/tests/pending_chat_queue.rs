use std::sync::Arc;

use zeron_doc::{SessionCommandEntry, SessionCommandPayload, SessionCommandStatus};
use zeron_engine::{DocHost, DocHostConfig};
use zeron_proto::{HarnessId, RunRequest, SandboxLevel};
use zeron_sync::DocsStore;

fn host(store: Arc<DocsStore>, device_id: &str) -> DocHost {
    DocHost::new(
        store,
        DocHostConfig {
            device_id: device_id.into(),
            default_harness: HarnessId::Mock,
            edge: None,
        },
    )
}

fn run(prompt: &str, message_id: &str) -> SessionCommandPayload {
    SessionCommandPayload::Run {
        request: RunRequest {
            prompt: prompt.into(),
            harness: Some(HarnessId::Mock),
            model: None,
            reasoning: None,
            model_options: Default::default(),
            cwd: "/workspace".into(),
            sandbox: SandboxLevel::WorkspaceWrite,
            auto_approve: false,
            attachments: Vec::new(),
            resume: None,
            worktree: None,
            execution_ceiling: None,
            mcp: None,
        },
        message_id: message_id.into(),
    }
}

#[tokio::test]
async fn pending_chat_queue_is_issuer_scoped_cancelable_and_durable() {
    let dir = tempfile::tempdir().expect("temp store");
    let store = Arc::new(DocsStore::open(dir.path()).expect("open store"));
    let host_a = host(store.clone(), "desktop-a");
    let local_id = host_a
        .queue_command("chat-1", run("local prompt", "message-local"))
        .expect("queue local command");
    let local_second = host_a
        .queue_command("chat-1", run("second prompt", "message-second"))
        .expect("queue second local command");

    let handle = host_a.open("chat-1").expect("open chat");
    handle
        .doc()
        .queue_command(&SessionCommandEntry {
            id: "foreign-command".into(),
            payload: run("foreign prompt", "message-foreign"),
            outside_agent: None,
            issued_by: "desktop-b".into(),
            issued_at: chrono::Utc::now().timestamp_millis(),
            based_on: None,
            expires_at: None,
            status: SessionCommandStatus::Pending,
            resolution: None,
        })
        .expect("queue foreign command");

    let visible = host_a
        .pending_chat_commands("chat-1")
        .expect("list pending queue");
    assert_eq!(visible.len(), 2, "another desktop's row stays private");
    assert_eq!(visible[0].id, local_id);
    assert_eq!(visible[1].id, local_second);
    assert!(
        host_a
            .cancel_pending_chat_command("chat-1", "foreign-command")
            .is_err(),
        "a desktop cannot cancel another issuer's command"
    );

    let reordered = host_a
        .reorder_pending_chat_commands("chat-1", &[local_second.clone(), local_id.clone()])
        .expect("reorder owned pending commands");
    assert_eq!(reordered.len(), 2);
    assert!(matches!(
        &reordered[0].payload,
        SessionCommandPayload::Run { request, .. } if request.prompt == "second prompt"
    ));
    assert!(matches!(
        &reordered[1].payload,
        SessionCommandPayload::Run { request, .. } if request.prompt == "local prompt"
    ));
    host_a
        .cancel_pending_chat_command("chat-1", &reordered[0].id)
        .expect("cancel own pending command");
    host_a
        .cancel_pending_chat_command("chat-1", &reordered[1].id)
        .expect("cancel second reordered command");
    assert!(
        host_a
            .pending_chat_commands("chat-1")
            .expect("list after cancellation")
            .is_empty()
    );
    host_a.shutdown_workers().await;
    drop(host_a);

    let reopened = host(store, "desktop-a");
    let commands = reopened
        .open("chat-1")
        .expect("reopen chat")
        .doc()
        .read_commands()
        .expect("read durable commands");
    let cancelled = commands
        .iter()
        .find(|command| command.id == local_id)
        .expect("cancelled command survives restart");
    assert_eq!(cancelled.status, SessionCommandStatus::Cancelled);
    assert!(reordered.iter().all(|replacement| {
        commands.iter().any(|command| {
            command.id == replacement.id && command.status == SessionCommandStatus::Cancelled
        })
    }));
    reopened.shutdown_workers().await;
}
