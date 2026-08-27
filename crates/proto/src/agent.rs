//! Agent-side wire types: harness identity, run requests, streaming events, tool calls.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessId {
    /// Company OS' governed ACP boundary. The desktop is a viewport; Company
    /// OS remains authoritative for principals, permissions, work and proof.
    CompanyOs,
    /// OpenRouter's OpenAI-compatible API. Explicitly opt-in and configured
    /// through `OPENROUTER_API_KEY`; direct provider runs never become
    /// Company OS business truth.
    OpenRouter,
    /// A user-selected local OpenAI-compatible endpoint (Ollama, LM Studio,
    /// vLLM, or another `/v1` server), configured with `ZERON_LOCAL_BASE_URL`.
    Local,
    ClaudeCode,
    Codex,
    Cursor,
    /// xAI's Grok Build agent, driven over ACP (`grok agent stdio`).
    Grok,
    /// Nous Research's Hermes Agent, driven over ACP (`hermes acp`).
    Hermes,
    /// The pi coding agent (pi.dev), driven over ACP via the `pi-acp` adapter.
    Pi,
    /// Oh My Pi (omp.sh), driven through its native `omp acp` server.
    Omp,
    /// Test harness; never shown in production pickers.
    Mock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningLevel {
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
    Ultra,
    /// xhigh + harness-specific setting.
    Ultracode,
    /// Prompt-prefix driven (Claude).
    Ultrathink,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxLevel {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SteeringMode {
    /// Steer delivered at the next step boundary within the live turn.
    StepBoundary,
    /// Steer delivered only between turns.
    TurnBoundary,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    pub label: String,
    /// Short tagline rendered under the name in the model picker (11px muted),
    /// mirroring the Electron app's `ModelInfo.description`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub reasoning_levels: Vec<ReasoningLevel>,
    #[serde(default)]
    pub options: Vec<ModelOption>,
    /// Host-local readiness for this exact model + harness composition.
    /// Additive/defaulted so older engines remain selectable rather than
    /// being mistaken for unavailable providers.
    #[serde(default)]
    pub readiness: ModelReadiness,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ModelReadiness {
    #[default]
    Ready,
    LoginRequired {
        message: String,
    },
    QuotaExhausted {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at: Option<String>,
    },
    Unknown {
        message: String,
    },
}

impl ModelReadiness {
    /// Unknown remains selectable: inability to probe must not fabricate an
    /// outage. Login/quota states are authoritative pre-admission refusals.
    pub const fn selectable(&self) -> bool {
        matches!(self, Self::Ready | Self::Unknown { .. })
    }

    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Ready => None,
            Self::LoginRequired { message }
            | Self::QuotaExhausted { message, .. }
            | Self::Unknown { message } => Some(message),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    pub choices: Vec<ModelOptionChoice>,
    pub default_choice: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOptionChoice {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRequest {
    pub prompt: String,
    /// The harness picked at send time. Rides the command plane so
    /// claim-on-first-command (chat row still in flight on the registry
    /// channel) dispatches — and records — the picked harness instead of the
    /// engine default. Additive + serde-defaulted for wire compat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessId>,
    pub model: Option<String>,
    pub reasoning: Option<ReasoningLevel>,
    /// Harness-specific option selections (option id -> choice id), JSON round-tripped.
    #[serde(default)]
    pub model_options: serde_json::Map<String, serde_json::Value>,
    pub cwd: String,
    pub sandbox: SandboxLevel,
    #[serde(default)]
    pub auto_approve: bool,
    /// Harness-native session id to resume, if any.
    pub resume: Option<String>,
    /// Absolute paths of image attachments already staged on the run device
    /// (composer uploads: UploadChunk/UploadCommit → durable path). The same
    /// paths also ride the prompt text as `Attached images (local files …)`
    /// refs (zeron's `withAttachments` transport — that's what persists in the
    /// doc); this field additionally lets a harness inline the bytes as image
    /// content blocks. Additive + serde-defaulted for wire compat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
}

/// The session-scoped singleton id for the live plan/todo chip. ACP plan
/// updates carry no wire id; adapters emit every update under this one id so
/// the fold refreshes the same chip in place. Consumers that de-duplicate
/// tool ids across segment boundaries (the engine's stale-echo filter) must
/// EXEMPT this id — it legitimately reappears in every segment for the whole
/// life of a run.
pub const LIVE_PLAN_TOOL_ID: &str = "acp-plan";

/// A decoded tool invocation, reduced to the fields each kind renders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToolCall {
    Exec {
        command: String,
    },
    ReadFile {
        path: String,
    },
    WriteFile {
        path: String,
        /// Full content; STRIPPED by the render-parts policy before entering the doc.
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<String>,
    },
    EditFile {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        old_string: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        new_string: Option<String>,
    },
    ApplyPatch {
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// Every affected file when a patch payload spans multiple paths.
        /// Additive/defaulted so older stored tool calls remain readable.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        paths: Vec<String>,
    },
    Search {
        pattern: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Glob {
        pattern: String,
    },
    WebFetch {
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
    },
    WebSearch {
        query: String,
    },
    Todo {
        #[serde(default)]
        items: Vec<TodoItem>,
    },
    Mcp {
        server: String,
        tool: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        input: Option<serde_json::Value>,
    },
    /// A SUBAGENT dispatch: the agent handing a slice of work to a nested
    /// agent that runs its own tool loop (Claude's `Task`, cursor-agent's
    /// subagent task, and the same shape under the other ACP adapters).
    ///
    /// Typed rather than left as [`Self::Unknown`] because zeron counts the
    /// ones still running and shows what each is working on — a predicate
    /// that must not be a string match on a display label. `prompt` is the
    /// full delegated brief and is STRIPPED by the render-parts policy like
    /// every other tool payload ([`zeron_doc::sanitize_tool_call`]); the
    /// description and agent type are labels and survive into the doc.
    #[serde(rename_all = "camelCase")]
    Task {
        /// One-line statement of the delegated work.
        description: String,
        /// The named agent persona, when the harness has one ("Explore",
        /// "general-purpose", …).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_type: Option<String>,
        /// Full brief; STRIPPED by the render-parts policy before the doc.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
    },
    Unknown {
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        input: Option<serde_json::Value>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoItem {
    pub text: String,
    pub done: bool,
}

/// A slash command advertised by the agent (ACP `availableCommands`): typed as
/// `/name` at the start of the composer, sent to the agent as prompt text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Placeholder hint for the command's argument, when it takes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_hint: Option<String>,
}

/// A file modification carried inline on a tool result (ACP
/// `ToolCallContent::Diff`). `old_text: None` means a new file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDiff {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<String>,
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputAnswer {
    pub question_id: String,
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DoneStatus {
    Completed,
    Interrupted,
    Errored,
}

/// Why a provider turn failed, when the failure is one the credential-pool
/// engine can act on. Classified from the adapter's JSON-RPC error (code +
/// message patterns — no HTTP status exists on this wire), so it is a best
/// effort: anything unrecognized is `Other` and never triggers rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderErrorClass {
    /// 429-shaped: rate limit / usage limit / overloaded.
    RateLimit,
    /// 402-shaped: billing, quota, or credit exhaustion.
    Billing,
    /// 401-shaped: expired or invalid credential.
    AuthExpired,
    Other,
}

/// The normalized streaming event every harness emits.
///
/// Mirrors zeron's `AgentEvent` tagged enum.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum AgentEvent {
    #[serde(rename_all = "camelCase")]
    SessionStarted {
        harness: HarnessId,
        model: String,
        #[serde(default)]
        tools: Vec<String>,
        cwd: String,
        /// Harness-native session id (used for resume).
        session_id: String,
        assistant_message_id: String,
    },
    TextDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    /// Backend-internal steering boundary marker.
    #[serde(rename_all = "camelCase")]
    AssistantMessageCompleted {
        assistant_message_id: String,
    },
    ToolCall {
        id: String,
        call: ToolCall,
    },
    #[serde(rename_all = "camelCase")]
    ToolResult {
        id: String,
        is_error: bool,
        /// Tool output text, capped by the emitting harness (ACP tool-call
        /// content; claude/codex adapters never populate it). The doc-side
        /// fold applies its own byte cap before anything persists.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        /// Inline file diff for edit-shaped tools (ACP `Diff` content).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<ToolDiff>,
    },
    /// Kept as a harness passthrough (rate-limit probes); never persisted to docs.
    #[serde(rename_all = "camelCase")]
    Usage {
        input_tokens: u64,
        output_tokens: u64,
    },
    /// The agent's CONTEXT-WINDOW occupancy — ACP `usage_update`'s
    /// `used`/`size`: how much of the model's window the prompt it is
    /// currently carrying takes up.
    ///
    /// Deliberately NOT [`Self::Usage`]. Those are per-turn input/output
    /// tokens feeding rate-limit probes; these are a gauge of one number that
    /// grows across a session and resets on compaction. The two were the same
    /// shape on the wire, so the mapping was dropped entirely rather than get
    /// it wrong — this event is that mapping, done separately.
    ///
    /// Live only, never persisted: it describes the prompt at this instant,
    /// which is already stale by the next turn.
    #[serde(rename_all = "camelCase")]
    ContextWindow {
        used_tokens: u64,
        window_tokens: u64,
    },
    /// The agent advertised (or changed) its slash-command set — ACP
    /// `available_commands_update`. The engine caches the latest list per
    /// harness for the composer's `/` popup; never persisted to docs.
    #[serde(rename_all = "camelCase")]
    AvailableCommands {
        commands: Vec<SlashCommand>,
    },
    Error {
        message: String,
    },
    #[serde(rename_all = "camelCase")]
    InputRequested {
        request_id: String,
        questions: Vec<UserInputQuestion>,
    },
    #[serde(rename_all = "camelCase")]
    InputResolved {
        request_id: String,
    },
    #[serde(rename_all = "camelCase")]
    Steered {
        assistant_message_id: Option<String>,
        next_assistant_message_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Done {
        status: DoneStatus,
        result: Option<String>,
        error: Option<String>,
        session_id: Option<String>,
        /// Set only when `status` is `Errored` and the failure classified as
        /// actionable (rate limit / billing / auth). Drives credential-pool
        /// rotation; additive and defaulted so journaled events replay.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_class: Option<ProviderErrorClass>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_event_round_trips() {
        let ev = AgentEvent::ToolCall {
            id: "t1".into(),
            call: ToolCall::Exec {
                command: "cargo test".into(),
            },
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(serde_json::from_str::<AgentEvent>(&json).unwrap(), ev);
    }

    #[test]
    fn old_apply_patch_calls_default_the_additive_paths_list() {
        let old = r#"{"kind":"applyPatch","path":null}"#;
        let call: ToolCall = serde_json::from_str(old).unwrap();
        assert_eq!(
            call,
            ToolCall::ApplyPatch {
                path: None,
                paths: Vec::new(),
            }
        );
    }

    #[test]
    fn run_request_attachments_default_and_round_trip() {
        // Old-wire JSON without the field parses (additive compat)…
        let old = r#"{"prompt":"p","model":null,"reasoning":null,"cwd":".","sandbox":"workspace-write","resume":null}"#;
        let req: RunRequest = serde_json::from_str(old).unwrap();
        assert!(req.attachments.is_empty());
        // …and an empty list serializes away (old readers never see it).
        let json = serde_json::to_value(&req).unwrap();
        assert!(json.get("attachments").is_none());
        // Populated lists round-trip.
        let req = RunRequest {
            attachments: vec!["/tmp/a.png".into()],
            ..req
        };
        let round: RunRequest =
            serde_json::from_value(serde_json::to_value(&req).unwrap()).unwrap();
        assert_eq!(round.attachments, vec!["/tmp/a.png".to_string()]);
    }

    #[test]
    fn task_calls_round_trip_and_keep_their_labels_optional() {
        let call = ToolCall::Task {
            description: "Audit the migration set".into(),
            subagent_type: Some("Explore".into()),
            prompt: Some("read every migration".into()),
        };
        let json = serde_json::to_value(&call).unwrap();
        assert_eq!(json["kind"], "task");
        assert_eq!(json["subagentType"], "Explore");
        assert_eq!(serde_json::from_value::<ToolCall>(json).unwrap(), call);
        // A sanitized (doc-resident) task drops both optional fields entirely.
        let bare = ToolCall::Task {
            description: "Audit the migration set".into(),
            subagent_type: None,
            prompt: None,
        };
        let json = serde_json::to_value(&bare).unwrap();
        assert!(json.get("subagentType").is_none());
        assert!(json.get("prompt").is_none());
        assert_eq!(serde_json::from_value::<ToolCall>(json).unwrap(), bare);
    }

    #[test]
    fn harness_id_uses_kebab_case() {
        assert_eq!(
            serde_json::to_string(&HarnessId::ClaudeCode).unwrap(),
            "\"claude-code\""
        );
        assert_eq!(
            serde_json::to_string(&HarnessId::CompanyOs).unwrap(),
            "\"company-os\""
        );
        assert_eq!(
            serde_json::to_string(&HarnessId::OpenRouter).unwrap(),
            "\"open-router\""
        );
        assert_eq!(
            serde_json::to_string(&HarnessId::Local).unwrap(),
            "\"local\""
        );
        assert_eq!(serde_json::to_string(&HarnessId::Omp).unwrap(), "\"omp\"");
    }

    #[test]
    fn model_readiness_defaults_for_old_catalogs_and_round_trips_quota() {
        let old = r#"{"id":"gpt","label":"GPT","reasoningLevels":[],"options":[]}"#;
        let model: Model = serde_json::from_str(old).unwrap();
        assert_eq!(model.readiness, ModelReadiness::Ready);
        assert!(model.readiness.selectable());

        let readiness = ModelReadiness::QuotaExhausted {
            message: "Codex subscription usage is exhausted".into(),
            retry_at: Some("2026-08-23T03:48:54+00:00".into()),
        };
        let json = serde_json::to_value(&readiness).unwrap();
        assert_eq!(json["status"], "quota_exhausted");
        assert_eq!(
            serde_json::from_value::<ModelReadiness>(json).unwrap(),
            readiness
        );
        assert!(!readiness.selectable());
    }
}
