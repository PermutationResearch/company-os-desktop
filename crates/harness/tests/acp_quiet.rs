//! Regression tests for #296: quiet output never relinquishes a pending prompt.
//! The retired env knob stays set so reintroducing its old behavior fails fast.

#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Once;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::{mpsc, oneshot};

use zeron_harness::{AcpHarness, CancellationToken, Harness, RunControls, SteerMessage};
use zeron_proto::{
    AgentEvent, DoneStatus, RunRequest, SandboxLevel, UserInputAnswer, UserInputQuestion,
};

const QUIET_MS: u64 = 1200;

fn init_env() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: set before any harness runs in this test process; all
        // tests in this binary share the one value.
        unsafe { std::env::set_var("ZERON_ACP_QUIET_SETTLE_MS", QUIET_MS.to_string()) };
    });
}

fn fixture_path() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("acp-lifecycle.py");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
    }
    path
}

/// The scripted generic ACP peer whose `scenario:*` prompts drive the
/// silence/dropped-reply cases.
fn fake_acp_path() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake-acp.sh");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
    }
    path
}

fn request(prompt: &str) -> RunRequest {
    RunRequest {
        execution_ceiling: None,
        mcp: None,
        prompt: prompt.into(),
        harness: None,
        model: Some("grok-4.5".into()),
        reasoning: None,
        model_options: serde_json::Map::new(),
        cwd: "/tmp".into(),
        sandbox: SandboxLevel::WorkspaceWrite,
        auto_approve: true,
        attachments: Vec::new(),
        worktree: None,
        resume: None,
    }
}

fn controls() -> (RunControls, mpsc::Sender<SteerMessage>, CancellationToken) {
    let (steer_tx, steer_rx) = mpsc::channel(8);
    let token = CancellationToken::new();
    let controls = RunControls {
        realtime: None,
        execution_lease: None,
        request_input: Box::new(move |questions: Vec<UserInputQuestion>| {
            let (tx, rx) = oneshot::channel();
            let answers: Vec<UserInputAnswer> = questions
                .iter()
                .map(|q| UserInputAnswer {
                    question_id: q.id.clone(),
                    labels: vec!["Yes".into()],
                })
                .collect();
            let _ = tx.send(answers);
            rx
        }),
        steering: steer_rx,
        interrupt: token.clone(),
        turn: Default::default(),
    };
    (controls, steer_tx, token)
}

async fn collect_until_done(
    stream: &mut futures::stream::BoxStream<
        'static,
        Result<AgentEvent, zeron_harness::HarnessError>,
    >,
) -> Vec<AgentEvent> {
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            let event = event.expect("stream event");
            let done = matches!(event, AgentEvent::Done { .. });
            events.push(event);
            if done {
                break;
            }
        }
        events
    })
    .await
    .expect("turn must settle")
}

fn assert_done(events: &[AgentEvent], expected: DoneStatus) {
    let dones: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Done { status, error, .. } => Some((*status, error.as_deref())),
            _ => None,
        })
        .collect();
    assert_eq!(dones.len(), 1, "{events:?}");
    assert_eq!(dones[0].0, expected, "{events:?}");
    if expected != DoneStatus::Errored {
        assert_eq!(dones[0].1, None);
    }
}

async fn run_and_collect(
    harness: AcpHarness,
    prompt: &str,
    timeout: Duration,
) -> Vec<(std::time::Instant, AgentEvent)> {
    let (controls, _steer, _token) = controls();
    // `scenario:*` prompts belong to the scripted fake-acp peer; everything
    // else drives the stateful lifecycle peer.
    let fixture = if prompt.starts_with("scenario:") {
        fake_acp_path()
    } else {
        fixture_path()
    };
    let harness = harness.with_executable(fixture);
    let stream = harness
        .run(request(prompt), controls)
        .await
        .expect("run starts");
    tokio::time::timeout(timeout, async move {
        let mut stream = stream;
        let mut events = Vec::new();
        while let Some(ev) = stream.next().await {
            events.push((std::time::Instant::now(), ev.expect("stream event")));
        }
        events
    })
    .await
    .expect("run finished in time")
}

fn dones(events: &[(std::time::Instant, AgentEvent)]) -> Vec<(DoneStatus, Option<String>)> {
    events
        .iter()
        .filter_map(|(_, e)| match e {
            AgentEvent::Done { status, error, .. } => Some((*status, error.clone())),
            _ => None,
        })
        .collect()
}

/// A dropped prompt response must not be disguised as successful completion
/// merely because the stream went quiet. Without authoritative turn-end
/// evidence, the eventual child exit is surfaced as an error.
#[tokio::test]
async fn generic_dropped_reply_is_not_synthesized_from_silence() {
    init_env();
    let started = std::time::Instant::now();
    let events = run_and_collect(
        AcpHarness::grok(),
        "scenario:quiet-starve",
        Duration::from_secs(20),
    )
    .await;
    let done = dones(&events);
    assert_eq!(done.len(), 1, "{events:?}");
    assert_eq!(done[0].0, DoneStatus::Errored, "{events:?}");
    assert!(done[0].1.is_some(), "{events:?}");
    let done_at = events
        .iter()
        .find(|(_, e)| matches!(e, AgentEvent::Done { .. }))
        .map(|(t, _)| t.duration_since(started))
        .expect("done asserted above");
    // The retired window is 1.2s; the fixture holds the stream open for 8s.
    // A completion near the old window would be the premature-settle bug.
    assert!(
        done_at >= Duration::from_secs(6),
        "Done at {done_at:?} — silence incorrectly acted as turn-end evidence"
    );
}

async fn delayed_turn(scenario: &str) {
    init_env();
    let harness = AcpHarness::grok().with_executable(fixture_path());
    assert!(harness.authoritative_prompt_end());
    let (controls, steer, token) = controls();
    let mut stream = harness.run(request(scenario), controls).await.unwrap();
    let mut early = Vec::new();
    // Observe the scenario before steering. Grok re-sends a prompt cancelled
    // before any progress, so queuing immediately after run() races that path
    // instead of exercising the intended text/tool/usage/reasoning state.
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let event = stream
                .next()
                .await
                .expect("scenario event")
                .expect("stream event");
            let ready = match scenario {
                "open-tool" => matches!(&event, AgentEvent::ToolCall { id, .. } if id == "3"),
                "tools" => matches!(&event, AgentEvent::ToolResult { id, .. } if id == "3"),
                "usage" => matches!(&event, AgentEvent::ContextUsage { .. }),
                "reasoning" => matches!(&event, AgentEvent::ReasoningDelta { .. }),
                "text" => matches!(&event, AgentEvent::TextDelta { text } if text == "working"),
                _ => panic!("unknown scenario: {scenario}"),
            };
            assert!(
                !matches!(event, AgentEvent::Done { .. }),
                "premature Done: {event:?}"
            );
            early.push(event);
            if ready {
                break;
            }
        }
    })
    .await
    .expect("scenario must start before steering");
    // Queue multiple follow-ups while the first prompt remains outstanding.
    steer
        .send(SteerMessage {
            message_id: None,
            prompt: "second".into(),
            attachments: Vec::new(),
            config: None,
        })
        .await
        .unwrap();
    steer
        .send(SteerMessage {
            message_id: None,
            prompt: "third".into(),
            attachments: Vec::new(),
            config: None,
        })
        .await
        .unwrap();
    let mut first = early;
    first.extend(collect_until_done(&mut stream).await);
    assert_done(&first, DoneStatus::Completed);
    let finished = |events: &[AgentEvent]| {
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::TextDelta { text } if text == "finished"))
    };
    let steered = |events: &[AgentEvent]| {
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::Steered { .. }))
            .count()
    };
    let together = |events: &[AgentEvent]| {
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::TextDelta { text } if text == "second\n\nthird"))
    };
    if scenario == "open-tool" {
        // A running tool is never preempted: the prompt keeps its outcome,
        // then both steers continue together as the next prompt.
        assert!(finished(&first), "premature Done: {first:?}");
        let next = collect_until_done(&mut stream).await;
        assert_done(&next, DoneStatus::Completed);
        assert_eq!(steered(&next), 2, "{next:?}");
        assert!(together(&next), "{next:?}");
    } else {
        // Silence is not completion, but steers preempt the generation
        // immediately and continue the same run together — one Done.
        assert!(!finished(&first), "steers must preempt: {first:?}");
        assert_eq!(steered(&first), 2, "{first:?}");
        assert!(together(&first), "{first:?}");
    }
    // A fresh user message after completion also reuses the same session.
    steer
        .send(SteerMessage {
            message_id: None,
            prompt: "fourth".into(),
            attachments: Vec::new(),
            config: None,
        })
        .await
        .unwrap();
    let fourth = collect_until_done(&mut stream).await;
    assert_done(&fourth, DoneStatus::Completed);
    assert!(
        fourth
            .iter()
            .any(|e| matches!(e, AgentEvent::TextDelta { text } if text == "fourth"))
    );
    drop(steer);
    assert!(
        tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .is_none()
    );
    drop(token);
}

#[tokio::test]
async fn completed_tools_then_silence_preserves_prompt_and_followups() {
    delayed_turn("tools").await;
}
#[tokio::test]
async fn partial_text_then_silence_preserves_prompt_and_followups() {
    delayed_turn("text").await;
}
#[tokio::test]
async fn usage_is_not_completion() {
    delayed_turn("usage").await;
}
#[tokio::test]
async fn reasoning_then_silence_preserves_prompt() {
    delayed_turn("reasoning").await;
}
#[tokio::test]
async fn open_tools_then_silence_preserves_prompt() {
    delayed_turn("open-tool").await;
}

async fn cancel_quiet(scenario: &str) {
    init_env();
    let (controls, steer, token) = controls();
    let mut stream = AcpHarness::grok()
        .with_executable(fixture_path())
        .run(request(scenario), controls)
        .await
        .unwrap();
    while let Some(e) = stream.next().await {
        if matches!(e.unwrap(), AgentEvent::ToolResult { id, .. } if id == "3") {
            break;
        }
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(QUIET_MS * 2), stream.next())
            .await
            .is_err(),
        "silence must not emit Done"
    );
    steer
        .send(SteerMessage {
            message_id: None,
            prompt: "must not run".into(),
            attachments: Vec::new(),
            config: None,
        })
        .await
        .unwrap();
    token.cancel();
    let events = collect_until_done(&mut stream).await;
    assert_done(&events, DoneStatus::Interrupted);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::TextDelta { .. }))
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn quiet_turn_can_be_cancelled_without_promoting_followup() {
    cancel_quiet("cancel").await;
}
#[tokio::test]
async fn unresponsive_quiet_turn_is_killed_on_cancel() {
    cancel_quiet("wedge").await;
}

#[tokio::test]
async fn missing_response_at_eof_is_error_not_success() {
    init_env();
    let (controls, _steer, _token) = controls();
    let mut stream = AcpHarness::grok()
        .with_executable(fixture_path())
        .run(request("eof"), controls)
        .await
        .unwrap();
    assert_done(&collect_until_done(&mut stream).await, DoneStatus::Errored);
}

#[tokio::test]
async fn protocol_error_keeps_code_and_agent_detail() {
    let (controls, _steer, _token) = controls();
    let mut stream = AcpHarness::grok()
        .with_executable(fixture_path())
        .run(request("error"), controls)
        .await
        .unwrap();
    let events = collect_until_done(&mut stream).await;
    assert_done(&events, DoneStatus::Errored);
    let error = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Done { error, .. } => error.as_deref(),
            _ => None,
        })
        .unwrap();
    for expected in [
        "session/prompt",
        "Invalid request",
        "-32600",
        "A prompt is already running",
        "retryable",
    ] {
        assert!(error.contains(expected), "{error}");
    }
}

/// Silence after completed output is not an ACP completion signal. Generic
/// adapters can spend longer than the diagnostic quiet window reasoning after
/// a tool result, so they must await the authoritative prompt response too.
#[tokio::test]
async fn generic_thinking_silence_never_settles_the_turn() {
    init_env();
    let events = run_and_collect(
        AcpHarness::grok(),
        "scenario:quiet-thinking",
        Duration::from_secs(20),
    )
    .await;
    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None)],
        "{events:?}"
    );
    let finished = events
        .iter()
        .position(|(_, e)| matches!(e, AgentEvent::TextDelta { text } if text == "finished"))
        .unwrap_or_else(|| panic!("post-quiet text must stay in the prompted turn: {events:?}"));
    let done = events
        .iter()
        .position(|(_, e)| matches!(e, AgentEvent::Done { .. }))
        .expect("done asserted above");
    assert!(
        finished < done,
        "generic ACP turns must await their prompt response: {events:?}"
    );
}
