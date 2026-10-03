//! zeron-harness — one interface over coding agents, all driven through the
//! Agent Client Protocol (and a mock for tests).
//!
//! Every production harness is the shared [`AcpHarness`] with a per-agent
//! spec: Claude Code via the org-maintained `claude-agent-acp` adapter, Codex
//! via `codex-acp`, Cursor, Grok Build and Hermes natively, pi via the
//! community `pi-acp` adapter. Decision record:
//! docs/research/acp.md (the bespoke stream-json/app-server adapters this
//! crate used to hold are documented historically in
//! docs/research/harness.md).

use async_trait::async_trait;
use futures::stream::BoxStream;
use tokio::sync::{mpsc, oneshot};
pub use tokio_util::sync::CancellationToken;

use zeron_proto::{
    AgentEvent, HarnessId, Model, ProviderErrorClass, ReasoningLevel, RunRequest, SlashCommand,
    SteeringMode, UserInputAnswer, UserInputQuestion,
};

#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    #[error("harness binary not found: {0}")]
    NotInstalled(String),
    #[error("harness protocol error: {0}")]
    Protocol(String),
    /// A JSON-RPC error object from the provider adapter, with its `code`
    /// preserved. The `message` carries the provider's own wording (rate
    /// limits, billing, auth) — classification matches on it, so `Display`
    /// must keep it verbatim. No HTTP status exists on this wire; adapters
    /// fold provider failures into `code`/`message` however they choose.
    #[error("provider error: {message}")]
    Provider { code: Option<i64>, message: String },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

impl HarnessError {
    /// Classify this failure into the credential-pool vocabulary.
    ///
    /// Message patterns are the primary signal: the adapters
    /// (claude-agent-acp, codex-acp, pi-acp, omp) fold provider failures into
    /// JSON-RPC error text with no reliable code discipline, so the JSON-RPC
    /// `code` only breaks ties. Anything unrecognized is
    /// [`ProviderErrorClass::Other`] and never triggers rotation — a
    /// misclassified success path would burn a healthy account's cooldown.
    pub fn provider_error_class(&self) -> ProviderErrorClass {
        let (code, message) = match self {
            Self::Provider { code, message } => (*code, message.as_str()),
            // Spawn/protocol failures can still carry provider wording (the
            // pre-handshake crash path folds stderr into the message).
            Self::Protocol(message) => (None, message.as_str()),
            _ => return ProviderErrorClass::Other,
        };
        let lower = message.to_ascii_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
        // Billing is checked first: quota wording ("quota exceeded") often
        // also contains "limit", and a billing failure must park the slot
        // rather than spend a retry on it.
        if has(&[
            "credit balance",
            "billing",
            "payment required",
            "insufficient credit",
            "quota exceeded",
            "subscription usage is exhausted",
            "402",
        ]) {
            return ProviderErrorClass::Billing;
        }
        if has(&[
            "rate limit",
            "rate_limit",
            "usage limit reached",
            "too many requests",
            "overloaded",
            "429",
        ]) {
            return ProviderErrorClass::RateLimit;
        }
        if has(&[
            "authentication_error",
            "unauthorized",
            "token expired",
            "oauth token",
            "invalid api key",
            "invalid bearer",
            "401",
        ]) {
            return ProviderErrorClass::AuthExpired;
        }
        match code {
            Some(429) => ProviderErrorClass::RateLimit,
            Some(402) => ProviderErrorClass::Billing,
            Some(401) => ProviderErrorClass::AuthExpired,
            _ => ProviderErrorClass::Other,
        }
    }
}

/// The trust boundary a harness uses for a run.
///
/// This is deliberately a small, explicit vocabulary. A provider CLI being
/// selectable is not evidence that its run is Company OS work; only the
/// broker lane can carry that meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessExecutionLane {
    /// Company OS admits the run and owns its scoped tools, approvals and
    /// receipts before a provider runtime is started.
    CompanyOsBroker,
    /// A local/development process with no Company OS business authority.
    LocalDevelopment,
}

/// A steer prompt pushed into a live run; delivered at the harness's steering boundary.
pub struct SteerMessage {
    pub prompt: String,
    pub message_id: Option<String>,
}

/// Host-side controls handed to a run: input-request bridge + steering mailbox.
pub struct RunControls {
    /// The run sends questions and awaits answers (blocks the agent, mirrors zeron).
    pub request_input: Box<
        dyn Fn(Vec<UserInputQuestion>) -> oneshot::Receiver<Vec<UserInputAnswer>> + Send + Sync,
    >,
    /// Steer prompts consumed at step/turn boundaries.
    pub steering: mpsc::Receiver<SteerMessage>,
    /// Cancel to interrupt the live run: the harness sends its protocol-level
    /// interrupt, then escalates to SIGTERM/SIGKILL on the child after a grace
    /// period. The run's stream ends with `Done { status: Interrupted }`.
    pub interrupt: CancellationToken,
}

#[async_trait]
pub trait Harness: Send + Sync {
    fn id(&self) -> HarnessId;
    fn display_name(&self) -> &str;
    /// Whether this harness is backed by Company OS authority or is merely a
    /// local/development runtime. The latter can never be promoted by a
    /// prompt or an environment-variable identity handoff.
    fn execution_lane(&self) -> HarnessExecutionLane {
        HarnessExecutionLane::LocalDevelopment
    }
    /// Whether a user-prompted turn has an authoritative completion signal.
    /// Prompted turns with this contract must never be parked merely because
    /// their event stream is temporarily quiet.
    fn authoritative_prompt_end(&self) -> bool {
        false
    }
    fn supports_steering(&self) -> bool;
    fn steering_mode(&self) -> SteeringMode;
    fn reasoning_levels(&self) -> &[ReasoningLevel];
    /// Whether the agent's own CLI is present on this device — the settings
    /// gate for enabling the harness. A filesystem probe, never a spawn.
    /// Defaults to true for harnesses without a CLI to check (mock).
    fn installed(&self) -> bool {
        true
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError>;
    /// Slash commands the agent advertises (ACP `availableCommands`); empty
    /// for harnesses without them. May spawn a short-lived discovery process.
    async fn commands(&self) -> Result<Vec<SlashCommand>, HarnessError> {
        Ok(Vec::new())
    }
    /// Run one (persistent) session; the stream ends with `AgentEvent::Done`.
    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError>;
}

pub mod acp;
pub mod claude;
pub mod codex;
pub mod company_auth;
pub mod compatible;
pub(crate) mod governed_catalog;
pub(crate) mod jsonrpc;
pub mod mock;
pub(crate) mod omp_catalog;
pub mod runtime_policy;
pub mod shell_env;
pub mod skills;

/// Local, credential-free rows for the first paint of the desktop picker.
/// The engine's ListModels response replaces these with verified readiness.
pub fn picker_preview_models(harness: HarnessId) -> Option<Vec<Model>> {
    let rows = match harness {
        HarnessId::ClaudeCode => {
            governed_catalog::governed_static_catalog(claude::catalog::static_models())
        }
        HarnessId::Codex => {
            governed_catalog::governed_static_catalog(codex::catalog::static_models())
        }
        HarnessId::Omp => governed_catalog::catalog_for_harness(
            governed_catalog::GovernedHarness::Omp,
            Vec::new(),
        ),
        _ => return None,
    };
    Some(
        rows.into_iter()
            .map(|mut model| {
                model.readiness = zeron_proto::ModelReadiness::Unknown {
                    message: "Checking model availability…".into(),
                };
                model
            })
            .collect(),
    )
}

/// Bin directories where npm-installed CLIs land under Node version managers.
/// GUI launches never see these on PATH — the managers shape PATH in shell
/// init (fnm's per-shell multishells, nvm's shell function), which a
/// Dock/Finder-launched app never runs.
pub(crate) fn node_version_manager_bins() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut dirs: Vec<PathBuf> = Vec::new();
    // fnm: `aliases/default` is a stable symlink to the active default
    // installation (the multishell PATH entries are ephemeral, per-shell).
    let mut fnm_roots: Vec<PathBuf> = std::env::var_os("FNM_DIR")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    if let Some(home) = &home {
        fnm_roots.push(home.join(".local").join("share").join("fnm"));
        fnm_roots.push(home.join("Library").join("Application Support").join("fnm"));
        fnm_roots.push(home.join(".fnm"));
    }
    for root in fnm_roots {
        dirs.push(root.join("aliases").join("default").join("bin"));
    }
    if let Some(home) = &home {
        // volta / bun keep real shims in a fixed bin dir; pnpm has a global bin.
        dirs.push(home.join(".volta").join("bin"));
        dirs.push(home.join(".bun").join("bin"));
        dirs.push(home.join("Library").join("pnpm"));
        dirs.push(home.join(".local").join("share").join("pnpm"));
        // nvm: every installed version's bin, newest first.
        let nvm = home.join(".nvm").join("versions").join("node");
        if let Ok(entries) = std::fs::read_dir(&nvm) {
            let mut versions: Vec<PathBuf> =
                entries.flatten().map(|e| e.path().join("bin")).collect();
            versions.sort();
            versions.reverse();
            dirs.append(&mut versions);
        }
    }
    dirs
}

/// Compose the child's PATH: the resolved executable's directory first, then
/// our own PATH, then the login-shell PATH snapshot — deduped. npm-shim CLIs
/// are `#!/usr/bin/env node` scripts whose `node` lives beside them in the
/// version manager's bin dir, and the CLIs themselves shell out to tools
/// (git, rg, node) that a GUI/service launch's own PATH may lack.
pub(crate) fn compose_child_path(cmd: &mut tokio::process::Command, exe: &std::path::Path) {
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = exe.parent().filter(|d| !d.as_os_str().is_empty()) {
        paths.push(dir.to_path_buf());
    }
    if let Some(path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&path));
    }
    if let Some(shell_path) = shell_env::login_shell_path() {
        paths.extend(std::env::split_paths(shell_path));
    }
    let mut seen = std::collections::HashSet::new();
    paths.retain(|p| !p.as_os_str().is_empty() && seen.insert(p.clone()));
    if let Ok(joined) = std::env::join_paths(paths) {
        cmd.env("PATH", joined);
    }
}

/// Rolling tail of a child's stderr, shared between the reader task and the
/// crash-message composer: an unexpected exit surfaces "<name> exited
/// unexpectedly (<status>): <last stderr lines>" instead of a bare shrug —
/// the proper background-crash message old zeron showed (user requirement).
#[derive(Clone, Default)]
pub(crate) struct StderrTail(std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>);

impl StderrTail {
    const KEEP_LINES: usize = 6;
    const KEEP_BYTES: usize = 700;

    pub(crate) fn push(&self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let mut tail = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tail.push_back(line.chars().take(Self::KEEP_BYTES).collect());
        while tail.len() > Self::KEEP_LINES {
            tail.pop_front();
        }
    }

    /// The captured tail as one display string, `None` when nothing arrived.
    pub(crate) fn snapshot(&self) -> Option<String> {
        let tail = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if tail.is_empty() {
            return None;
        }
        let mut joined = tail.iter().cloned().collect::<Vec<_>>().join("\n");
        joined.truncate(Self::KEEP_BYTES * 2);
        Some(joined)
    }
}

/// "exit code 137" / "signal 9 (killed)" / "unknown" — the status half of a
/// crash message, from a `try_wait` result after the stream ended.
pub(crate) fn describe_exit(status: Option<std::process::ExitStatus>) -> String {
    let Some(status) = status else {
        return "still running".into();
    };
    if let Some(code) = status.code() {
        return format!("exit code {code}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!("killed by signal {signal}");
        }
    }
    "unknown exit".into()
}

/// The full crash message: status plus the stderr tail when there is one.
pub(crate) fn crash_message(
    name: &str,
    status: Option<std::process::ExitStatus>,
    stderr: &StderrTail,
) -> String {
    if status.is_none() {
        return match stderr.snapshot() {
            Some(tail) => format!(
                "{name} session ended unexpectedly while its process was still running: {tail}"
            ),
            None => {
                format!("{name} session ended unexpectedly while its process was still running")
            }
        };
    }
    let status = describe_exit(status);
    match stderr.snapshot() {
        Some(tail) => format!("{name} exited unexpectedly ({status}): {tail}"),
        None => format!("{name} exited unexpectedly ({status})"),
    }
}

pub use acp::AcpHarness;

// ---------------------------------------------------------------------------
// Child lifecycle (shared by the codex and ACP harnesses)
// ---------------------------------------------------------------------------

/// Reap the child: graceful SIGTERM first, SIGKILL after `kill_grace`.
/// (`kill_on_drop` remains the last-resort backstop.)
pub(crate) async fn shutdown_child(
    child: &mut tokio::process::Child,
    kill_grace: std::time::Duration,
) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    if let Some(pid) = child.id() {
        send_signal(pid, Signal::Term);
        if tokio::time::timeout(kill_grace, child.wait()).await.is_ok() {
            return;
        }
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

#[derive(Clone, Copy)]
pub(crate) enum Signal {
    Term,
    Kill,
}

#[cfg(unix)]
pub(crate) fn send_signal(pid: u32, signal: Signal) {
    let sig = match signal {
        Signal::Term => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    // SAFETY: plain kill(2) on a pid we spawned and have not yet reaped.
    unsafe {
        libc::kill(pid as libc::pid_t, sig);
    }
}

#[cfg(not(unix))]
pub(crate) fn send_signal(_pid: u32, _signal: Signal) {
    // No SIGTERM off unix; `start_kill`/`kill_on_drop` handle termination.
}

#[cfg(test)]
mod provider_error_class_tests {
    use super::*;

    #[test]
    fn picker_previews_show_local_provider_models_while_readiness_is_pending() {
        for harness in [HarnessId::Omp, HarnessId::Codex, HarnessId::ClaudeCode] {
            let rows = picker_preview_models(harness).expect("local catalog");
            assert!(
                !rows.is_empty(),
                "{harness:?} should have immediate choices"
            );
            assert!(
                rows.iter().all(|row| matches!(
                    row.readiness,
                    zeron_proto::ModelReadiness::Unknown { .. }
                )),
                "preview must not claim that a model is ready before the broker checks it"
            );
        }
        assert!(picker_preview_models(HarnessId::CompanyOs).is_none());
    }

    fn provider(message: &str) -> HarnessError {
        HarnessError::Provider {
            code: None,
            message: message.to_owned(),
        }
    }

    #[test]
    fn live_child_failure_does_not_claim_the_process_exited() {
        let stderr = StderrTail::default();

        let message = crash_message("Oh My Pi", None, &stderr);

        assert!(message.contains("process was still running"), "{message}");
        assert!(!message.contains("exited unexpectedly"), "{message}");
    }

    /// Real-world wording from each adapter. Classification is
    /// message-pattern-first, so this corpus is the contract: an adapter
    /// rewording its errors must be caught here, not in production.
    #[test]
    fn classifies_adapter_rate_limit_wording() {
        for message in [
            "session/prompt: rate_limit_error: Number of requests has exceeded your rate limit",
            "session/prompt: Claude AI usage limit reached. Your limit will reset at 3pm",
            "session/prompt: HTTP 429 Too Many Requests",
            "session/prompt: Overloaded",
            "session/prompt: upstream returned 429",
        ] {
            assert_eq!(
                provider(message).provider_error_class(),
                ProviderErrorClass::RateLimit,
                "expected RateLimit for {message:?}"
            );
        }
    }

    #[test]
    fn classifies_adapter_billing_wording() {
        for message in [
            "session/prompt: Your credit balance is too low to access the API",
            "session/prompt: HTTP 402 Payment Required",
            "session/prompt: billing_error: subscription inactive",
            "session/prompt: quota exceeded for this organization",
            "Company OS provider broker: Codex subscription usage is exhausted until 2026-08-23T03:48:54+00:00; no governed provider turn or Company OS MCP call was started",
        ] {
            assert_eq!(
                provider(message).provider_error_class(),
                ProviderErrorClass::Billing,
                "expected Billing for {message:?}"
            );
        }
    }

    #[test]
    fn classifies_adapter_auth_wording() {
        for message in [
            "session/prompt: authentication_error: invalid x-api-key",
            "session/prompt: HTTP 401 Unauthorized",
            "session/prompt: OAuth token has expired",
            "session/prompt: invalid api key provided",
        ] {
            assert_eq!(
                provider(message).provider_error_class(),
                ProviderErrorClass::AuthExpired,
                "expected AuthExpired for {message:?}"
            );
        }
    }

    /// Billing must win over rate-limit when wording contains both — a
    /// quota failure that retries burns the pool budget for nothing.
    #[test]
    fn billing_wins_over_rate_limit_when_both_match() {
        assert_eq!(
            provider("quota exceeded: you have hit your usage limit reached cap")
                .provider_error_class(),
            ProviderErrorClass::Billing
        );
    }

    /// Anything unrecognized must never trigger rotation.
    #[test]
    fn unrecognized_and_non_provider_errors_are_other() {
        for message in [
            "session/prompt: transport closed",
            "session/new: agent exited before responding",
            "tool execution failed: ENOENT",
        ] {
            assert_eq!(
                provider(message).provider_error_class(),
                ProviderErrorClass::Other,
                "expected Other for {message:?}"
            );
        }
        assert_eq!(
            HarnessError::NotInstalled("codex".into()).provider_error_class(),
            ProviderErrorClass::Other
        );
        assert_eq!(
            HarnessError::Io(std::io::Error::other("disk")).provider_error_class(),
            ProviderErrorClass::Other
        );
    }

    /// The JSON-RPC code only breaks ties when the message says nothing.
    #[test]
    fn code_is_the_tiebreaker_when_message_is_opaque() {
        for (code, expected) in [
            (429, ProviderErrorClass::RateLimit),
            (402, ProviderErrorClass::Billing),
            (401, ProviderErrorClass::AuthExpired),
            (-32603, ProviderErrorClass::Other),
        ] {
            let err = HarnessError::Provider {
                code: Some(code),
                message: "internal error".to_owned(),
            };
            assert_eq!(err.provider_error_class(), expected, "code {code}");
        }
    }

    /// Protocol errors carry provider wording on the pre-handshake crash
    /// path, so they classify too.
    #[test]
    fn protocol_errors_still_classify() {
        assert_eq!(
            HarnessError::Protocol("initialize: HTTP 401 Unauthorized".into())
                .provider_error_class(),
            ProviderErrorClass::AuthExpired
        );
    }
}
