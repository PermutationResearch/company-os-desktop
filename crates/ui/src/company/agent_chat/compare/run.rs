//! Two independent, normal brokered conversations. No RPC carries a token,
//! company override, prior transcript, staged file, or implicit approval.
use super::Candidate;
use crate::state::EngineHandle;
use gpui::BackgroundExecutor;
use std::time::Duration;
use zeron_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionMessageEntry,
};
use zeron_proto::{ChatConfig, RunRequest, SandboxLevel};
use zeron_rpc::methods;

fn answer(rows: &[SessionMessageEntry], message_id: &str) -> Option<Result<String, ()>> {
    let start = rows
        .iter()
        .position(|row| row.id == message_id && row.role == MessageRole::User)?;
    for row in &rows[start + 1..] {
        if row.role == MessageRole::User {
            return Some(Err(()));
        }
        if row.role != MessageRole::Assistant || row.status == Some(MessageStatus::Streaming) {
            continue;
        }
        if row.status == Some(MessageStatus::Aborted)
            || row
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::Error { .. }))
        {
            return Some(Err(()));
        }
        if row.status != Some(MessageStatus::Complete) {
            continue;
        }
        let text = row
            .parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !text.trim().is_empty() {
            return Some(Ok(text));
        }
    }
    None
}

#[derive(Clone)]
pub(super) struct TrialIds {
    chat: String,
    message: String,
}

impl TrialIds {
    pub(super) fn new() -> Self {
        Self {
            chat: uuid::Uuid::new_v4().to_string(),
            message: uuid::Uuid::new_v4().to_string(),
        }
    }
}

async fn watch(engine: &EngineHandle, ids: &TrialIds) -> Result<String, ()> {
    let client = engine.client();
    let TrialIds { chat, message } = ids;
    let mut updates = client
        .subscribe_checked(
            methods::WATCH_DOC_MESSAGES,
            serde_json::json!({
                "chatId": chat,
            }),
        )
        .await
        .map_err(|_| ())?;
    let mut rows = Vec::new();
    while let Some(value) = updates.recv().await {
        let update: zeron_doc::TranscriptUpdate = serde_json::from_value(value).map_err(|_| ())?;
        zeron_doc::apply_transcript_frame(&mut rows, update.frame).map_err(|_| ())?;
        if let Some(result) = answer(&rows, message) {
            return result;
        }
    }
    Err(())
}

pub(super) async fn recheck(
    engine: &EngineHandle,
    executor: &BackgroundExecutor,
    ids: &TrialIds,
) -> Result<String, ()> {
    // Subscribing starts with a fresh transcript. Never queue a second request.
    let work = watch(engine, ids);
    futures::pin_mut!(work);
    match futures::future::select(work, executor.timer(Duration::from_secs(15))).await {
        futures::future::Either::Left((result, _)) => result,
        _ => Err(()),
    }
}

pub(super) async fn trial(
    engine: &EngineHandle,
    executor: &BackgroundExecutor,
    ids: &TrialIds,
    target: &Candidate,
    prompt: &str,
) -> Result<String, ()> {
    let work = async {
        let client = engine.client();
        let TrialIds { chat, message } = ids;
        let config = ChatConfig {
            harness: target.harness,
            model: Some(target.id.clone()),
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::ReadOnly,
        };
        client.call(methods::MUTATE, serde_json::json!({
            "op": "createChat", "chatId": chat, "deviceId": engine.engine_info().device_id, "config": config,
        })).await.map_err(|_| ())?;
        let command = SessionCommandPayload::Run {
            message_id: message.clone(),
            request: RunRequest {
                prompt: format!(
                    "Give a text-only second opinion. Do not use tools, execute actions, or identify yourself.\n\n{prompt}"
                ),
                harness: Some(target.harness),
                model: config.model,
                reasoning: None,
                model_options: Default::default(),
                cwd: "~".to_owned(),
                sandbox: SandboxLevel::ReadOnly,
                auto_approve: false,
                resume: None,
                attachments: vec![],
                worktree: None,
                mcp: None,
                execution_ceiling: None,
            },
        };
        client
            .call(
                methods::QUEUE_COMMAND,
                serde_json::json!({
                    "chatId": chat, "command": command,
                }),
            )
            .await
            .map_err(|_| ())?;
        watch(engine, ids).await
    };
    futures::pin_mut!(work);
    match futures::future::select(work, executor.timer(Duration::from_secs(300))).await {
        futures::future::Either::Left((result, _)) => result,
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, role: MessageRole, status: MessageStatus) -> SessionMessageEntry {
        SessionMessageEntry {
            id: id.into(),
            role,
            status: Some(status),
            parts: vec![MessagePart::Text {
                id: "t".into(),
                text: format!("{id} text"),
            }],
            device_id: "local".into(),
            created_at: 0,
            continuation_of: None,
            duration_ms: None,
        }
    }

    #[test]
    fn ballot_displays_only_a_complete_reply_to_its_own_prompt() {
        let mut rows = vec![
            message("old", MessageRole::Assistant, MessageStatus::Complete),
            message("trial", MessageRole::User, MessageStatus::Complete),
            message("fresh", MessageRole::Assistant, MessageStatus::Streaming),
        ];
        assert_eq!(answer(&rows, "trial"), None);
        rows[2].status = Some(MessageStatus::Complete);
        rows[2].parts.push(MessagePart::Reasoning {
            id: "private".into(),
            text: "internal".into(),
        });
        assert_eq!(answer(&rows, "trial"), Some(Ok("fresh text".into())));
    }

    #[test]
    fn a_failed_turn_with_partial_text_cannot_win() {
        let mut rows = vec![
            message("trial", MessageRole::User, MessageStatus::Complete),
            message("reply", MessageRole::Assistant, MessageStatus::Complete),
        ];
        rows[1].parts.push(MessagePart::Error {
            id: "error".into(),
            message: "unavailable".into(),
        });
        assert_eq!(answer(&rows, "trial"), Some(Err(())));
    }
}
